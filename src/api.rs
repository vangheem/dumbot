//! Everything the app does to bots, as requests: run in-process when bots run on this
//! computer, or sent to a dumBot server (see `remote` and `server`). Either way `handle` does
//! the work, on the machine the bots live on.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bots::{self, Bot, Sandbox};
use crate::context::HostContext;
use crate::opencode::{Client, Snapshot};
use crate::remote::{Reply, Resend, Server};
use crate::schedule::{self, Item, Schedule};
use crate::store::{self, ModelRef, Store};
use crate::users::{self, Actor, BotAccess, User, Users};
use crate::{container, env, mcp};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // short-lived, and mostly sent as JSON
pub enum Request {
    /// Pairing, or checking it.
    Hello {
        #[serde(default)]
        name: String,
    },
    Status,
    Files {
        slug: String,
    },
    /// The bot's published apps, with links to open them.
    Apps {
        slug: String,
    },
    ReadFile {
        slug: String,
        path: String,
    },
    SaveFile {
        slug: String,
        path: String,
        content: String,
    },
    Create {
        name: String,
        purpose: String,
    },
    Delete {
        slug: String,
    },
    UpdateBot {
        slug: String,
        change: Change,
    },
    Instructions,
    SaveInstructions {
        text: String,
    },
    /// Variables' names (values are never sent back).
    Env,
    /// `value: None` removes the variable.
    SetEnv {
        bot: Option<String>,
        name: String,
        value: Option<String>,
    },
    BotMcp,
    /// The MCP servers a bot installed for itself.
    InstalledMcp {
        slug: String,
    },
    SaveBotMcp {
        bot: Option<String>,
        servers: mcp::Servers,
    },
    SetDefaultModel {
        model: Option<ModelRef>,
    },
    StartRun {
        slug: String,
        reason: String,
        notes: Vec<String>,
        message: Option<String>,
    },
    Snapshot {
        slug: String,
        session: String,
    },
    Session {
        slug: String,
        session: String,
        action: SessionAction,
    },
    Models,
    Doctor,
    SyncContext {
        context: HostContext,
    },
    /// Files for a bot to use, into its `files/` (relative path, base64).
    Upload {
        slug: String,
        files: Vec<(String, String)>,
    },
    /// A bot moved here from another computer: its files (relative path, base64), record and
    /// variables.
    Import {
        slug: String,
        bot: Bot,
        files: Vec<(String, String)>,
        env: BTreeMap<String, String>,
    },
    /// A short-lived token to open the server browser's viewer.
    BrowserViewToken,
    /// Adds a user (root only).
    AddUser {
        name: String,
    },
    /// Removes a user: their bots go to root, their apps are unpaired (root only).
    RemoveUser {
        id: String,
    },
    /// Approves a waiting app for a user, creating the user if `user` names no one (root only).
    ApproveClient {
        code: String,
        user: String,
    },
    /// Unpairs an app (root only).
    RevokeClient {
        fingerprint: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Name(String),
    Model(Option<ModelRef>),
    Schedule {
        schedule: Schedule,
        note: Option<String>,
        now: i64,
    },
    RemoveWakeup(Item),
    Sandbox(Sandbox),
    Peers(BTreeSet<String>),
    /// The users the bot is shared with, beyond its owner (owner or root).
    SharedWith(BTreeSet<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAction {
    Prompt {
        text: String,
    },
    Interrupt,
    Permission {
        request: String,
        decision: String,
    },
    /// Answers a question (form) from the agent.
    Answer {
        form: String,
        answer: Value,
    },
    /// Declines to answer it.
    Dismiss {
        form: String,
    },
    SetModel {
        model: ModelRef,
    },
}

/// The bots and what their containers are doing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Status {
    pub bots: BTreeMap<String, Bot>,
    /// Each bot's container state (`running`, `paused`, …).
    pub states: HashMap<String, String>,
    /// Sessions being worked in.
    pub active: HashSet<String>,
    /// Bots whose run is being started here, with the step it's on.
    pub starting: BTreeMap<String, String>,
    pub default_model: Option<ModelRef>,
    /// The server browser, on a server.
    #[serde(default)]
    pub browser: Option<crate::browser::Info>,
    /// The UTC offset (seconds) of the clock bots' weekly rules run on.
    #[serde(default)]
    pub utc_offset: Option<i32>,
    /// The time zone of that clock, when the host reports a name.
    #[serde(default)]
    pub time_zone: Option<String>,
    /// Who this app acts as. Absent from servers before users existed: root.
    #[serde(default)]
    pub me: Option<User>,
    /// The server's users (for sharing a bot).
    #[serde(default)]
    pub users: Vec<User>,
    /// Apps asking to pair (root only).
    #[serde(default)]
    pub pending: Vec<crate::remote::Paired>,
    /// Paired apps (root only).
    #[serde(default)]
    pub clients: Vec<crate::remote::Paired>,
    /// Who owns each bot shown and who it's shared with.
    #[serde(default)]
    pub access: BTreeMap<String, BotAccess>,
}

impl Status {
    pub fn rule_clock(&self) -> schedule::RuleClock {
        schedule::RuleClock {
            utc_offset: self.utc_offset,
            time_zone: self.time_zone.clone(),
        }
    }
}

pub type Step<'a> = &'a (dyn Fn(&str) + Sync);

/// Where the app's bots live.
#[derive(Clone, Debug, PartialEq)]
pub enum Backend {
    Local,
    Remote(Server),
}

impl Backend {
    pub fn is_remote(&self) -> bool {
        matches!(self, Backend::Remote(_))
    }

    pub fn call<T: DeserializeOwned>(&self, req: Request) -> Result<T> {
        self.call_with(req, &|_| {})
    }

    /// `step` hears progress (starting a run).
    pub fn call_with<T: DeserializeOwned>(&self, req: Request, step: Step) -> Result<T> {
        let v = match self {
            Backend::Local => handle(req, &Actor::root(), step)?,
            Backend::Remote(server) => {
                // Starting a run may build the image first, which takes minutes. Requests
                // that only read are sent again when a try is lost to a restarting server
                // or a dropped connection (see `exchange`); ones that act aren't.
                let (timeout, resend) = match req {
                    Request::StartRun { .. } => (Duration::from_secs(30 * 60), Resend::No),
                    Request::Status
                    | Request::Files { .. }
                    | Request::Apps { .. }
                    | Request::Instructions
                    | Request::Env
                    | Request::BotMcp
                    | Request::InstalledMcp { .. }
                    | Request::Snapshot { .. }
                    | Request::Models
                    | Request::Doctor
                    | Request::BrowserViewToken => (Duration::from_secs(60), Resend::Yes),
                    _ => (Duration::from_secs(60), Resend::No),
                };
                match server.call(&serde_json::to_value(&req)?, timeout, resend, step)? {
                    Reply::Ok(v) => v,
                    Reply::Unpaired { .. } => {
                        return Err(anyhow!(
                            "the server no longer knows this app; connect to it again to pair"
                        ));
                    }
                }
            }
        };
        Ok(serde_json::from_value(v)?)
    }
}

// ---- runs in progress ---------------------------------------------------------------------

/// Bots whose run is starting on this machine, with the current step.
static STARTING: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
/// When the app last looked at a bot's runs, so its container isn't paused meanwhile.
static TOUCHED: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

pub fn starting() -> BTreeMap<String, String> {
    STARTING.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn touch(slug: &str) {
    TOUCHED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(slug.into(), Instant::now());
}

/// Whether the app looked at the bot within `within`.
pub fn touched(slug: &str, within: Duration) -> bool {
    TOUCHED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(slug))
        .is_some_and(|t| t.elapsed() < within)
}

/// Starts a run of a bot (see `bots::start_run`), noting it's starting meanwhile.
pub fn start_run(
    slug: &str,
    reason: &str,
    notes: &[String],
    message: Option<&str>,
    step: Step,
) -> Result<String> {
    {
        let mut s = STARTING.lock().unwrap_or_else(|e| e.into_inner());
        if s.contains_key(slug) {
            return Err(anyhow!("{slug} is already starting"));
        }
        s.insert(slug.into(), "Starting".into());
    }
    let res = (|| {
        let bot = bots::load(slug)?;
        let note = |st: &str| {
            if let Some(v) = STARTING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(slug)
            {
                *v = st.to_string();
            }
            step(st);
        };
        bots::start_run(
            slug,
            &bot,
            reason,
            notes,
            message,
            Store::load().model,
            &note,
        )
    })();
    STARTING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(slug);
    touch(slug);
    res
}

/// Which sessions are working, in the running containers.
pub fn active(states: &HashMap<String, String>) -> HashSet<String> {
    let mut active = HashSet::new();
    for (slug, _) in states.iter().filter(|(_, st)| *st == "running") {
        if let Ok(a) = container::client(slug).and_then(|c| c.active_sessions()) {
            active.extend(a);
        }
    }
    active
}

/// The opencode a bot's runs are in: its container (woken if needed), or for runs from
/// before bots ran in containers, this computer's opencode service.
fn bot_client(slug: &str) -> Result<Client> {
    touch(slug);
    match container::state(slug).as_deref() {
        None => Client::connect(),
        Some("paused") => {
            container::resume(slug)?;
            container::client(slug)
        }
        Some("created" | "exited") => container::start_existing(slug),
        Some(_) => container::client(slug),
    }
}

/// Records what finished runs used, on their `Run`s and into the bots' per-model totals.
/// A run with no recorded usage whose session has left the active set has finished: it's
/// fetched once, and the record's presence marks it counted, so this costs one fetch per
/// finished run and nothing at all once caught up. A run too recent to have started
/// working yet is left for the next sweep; one whose session can't be read anymore (a run
/// from before bots had containers) is recorded empty, which stops it being tried again.
pub fn record_usage(
    bots: &mut BTreeMap<String, Bot>,
    states: &HashMap<String, String>,
    active: &HashSet<String>,
) {
    let now = bots::now();
    for (slug, b) in bots.iter_mut() {
        // Leave stopped containers alone until their bot runs or someone opens a run.
        if matches!(
            states.get(slug).map(String::as_str),
            Some("created" | "exited")
        ) {
            continue;
        }
        let mut found = Vec::new();
        for r in b.runs.iter().rev() {
            if r.usage.is_some() {
                break; // the runs below it are recorded too
            }
            if active.contains(&r.session) || now - r.started < 120 {
                continue; // working, or not far enough along to say
            }
            let u = bot_client(slug)
                .and_then(|c| c.snapshot(&r.session))
                .map(|s| s.usage)
                .unwrap_or_default();
            found.push((r.session.clone(), u));
        }
        if found.is_empty() {
            continue;
        }
        let Ok(fresh) = bots::update(slug, |b| {
            for (session, u) in &found {
                b.record_usage(session, u.clone());
            }
        }) else {
            continue;
        };
        *b = fresh;
    }
}

// ---- the work -----------------------------------------------------------------------------

pub fn handle(req: Request, actor: &Actor, step: Step) -> Result<Value> {
    let ok = |v: Value| Ok(v);
    let access = users::Access::load();
    let allow = |slug: &str| -> Result<()> {
        if access.can_use(actor, slug) {
            Ok(())
        } else {
            Err(anyhow!("no bot {slug:?}"))
        }
    };
    let manage = |slug: &str| -> Result<()> {
        if access.can_manage(actor, slug) {
            Ok(())
        } else {
            Err(anyhow!("only the bot's owner can do that"))
        }
    };
    let root = || -> Result<()> {
        if actor.root {
            Ok(())
        } else {
            Err(anyhow!("only the root user can do that"))
        }
    };
    match req {
        Request::Hello { .. } => ok(json!({ "version": env!("CARGO_PKG_VERSION") })),
        Request::Status => {
            let states_all = container::states().unwrap_or_default();
            let mut bots = bots::list();
            bots.retain(|slug, _| access.can_use(actor, slug));
            let states: HashMap<String, String> = states_all
                .into_iter()
                .filter(|(slug, _)| bots.contains_key(slug))
                .collect();
            let active = active(&states);
            record_usage(&mut bots, &states, &active);
            let starting = starting()
                .into_iter()
                .filter(|(slug, _)| bots.contains_key(slug))
                .collect();
            let shown_access = bots
                .keys()
                .map(|slug| (slug.clone(), access.of(slug)))
                .collect();
            let all = Users::load();
            let me = all.get(&actor.id).cloned().or_else(|| {
                actor.root.then(|| User {
                    id: users::ROOT.into(),
                    name: users::ROOT.into(),
                    root: true,
                    created: 0,
                })
            });
            let (clients, pending) = if actor.root {
                let c = crate::remote::Clients::load();
                (c.approved, c.pending)
            } else {
                (Vec::new(), Vec::new())
            };
            to(Status {
                bots,
                states,
                active,
                starting,
                default_model: Store::load().model,
                browser: (crate::context::current().is_some() && crate::browser::supported())
                    .then(crate::browser::info),
                utc_offset: Some(schedule::local_offset()),
                time_zone: container::time_zone(),
                me,
                users: all.users,
                pending,
                clients,
                access: shown_access,
            })
        }
        Request::Files { slug } => {
            allow(&slug)?;
            to(bots::files(&slug))
        }
        Request::Apps { slug } => {
            allow(&slug)?;
            to(crate::artifacts::apps(&slug))
        }
        Request::ReadFile { slug, path } => {
            allow(&slug)?;
            to(bots::read_file(&slug, &path)?)
        }
        Request::SaveFile {
            slug,
            path,
            content,
        } => {
            allow(&slug)?;
            to(bots::save_file(&slug, &path, &content)?)
        }
        Request::Create { name, purpose } => {
            let slug = bots::create(&name, &purpose)?;
            let mut ac = users::Access::load();
            ac.set_owner(&slug, &actor.id);
            ac.save()?;
            to(slug)
        }
        Request::Delete { slug } => {
            manage(&slug)?;
            bots::delete(&slug)?;
            let mut ac = users::Access::load();
            ac.remove(&slug);
            ac.save()?;
            ok(Value::Null)
        }
        Request::UpdateBot { slug, change } => {
            match &change {
                Change::SharedWith(list) => {
                    manage(&slug)?;
                    let all = Users::load();
                    for id in list {
                        if all.get(id).is_none() {
                            return Err(anyhow!("no user {id:?}"));
                        }
                    }
                }
                Change::Sandbox(_) => root()?,
                Change::Peers(peers) => {
                    allow(&slug)?;
                    for peer in peers {
                        allow(peer)?;
                    }
                }
                Change::Name(_)
                | Change::Model(_)
                | Change::Schedule { .. }
                | Change::RemoveWakeup(_) => allow(&slug)?,
            }
            if let Change::Name(n) = &change
                && n.trim().is_empty()
            {
                return Err(anyhow!("give the bot a name"));
            }
            match change {
                Change::SharedWith(list) => {
                    let mut ac = users::Access::load();
                    ac.set_shared(&slug, list);
                    ac.save()?;
                    to(bots::load(&slug)?)
                }
                other => to(bots::update(&slug, |b| match other {
                    Change::Name(n) => b.name = n.trim().into(),
                    Change::Model(m) => b.model = m,
                    Change::Schedule {
                        schedule,
                        note,
                        now,
                    } => schedule::apply(b, schedule, note, now),
                    Change::RemoveWakeup(item) => schedule::remove(b, item),
                    Change::Sandbox(s) => b.sandbox = s,
                    Change::Peers(peers) => b.peers = peers,
                    Change::SharedWith(_) => {}
                })?),
            }
        }
        Request::Instructions => {
            root()?;
            to(store::instructions())
        }
        Request::SaveInstructions { text } => {
            root()?;
            to(store::save_instructions(&text)?)
        }
        Request::Env => {
            let mut e = env::load();
            if !actor.root {
                e.global.clear();
                e.bots.retain(|slug, _| access.can_use(actor, slug));
            }
            for v in e
                .global
                .values_mut()
                .chain(e.bots.values_mut().flatten().map(|x| x.1))
            {
                v.clear();
            }
            to(e)
        }
        Request::SetEnv { bot, name, value } => {
            match &bot {
                None => root()?,
                Some(slug) => allow(slug)?,
            }
            if !env::valid_name(&name) {
                return Err(anyhow!(
                    "names use letters, digits and underscores, and don't start with a digit"
                ));
            }
            let mut e = env::load();
            match value {
                Some(v) => {
                    e.scope(bot.as_deref()).insert(name, v);
                }
                None => {
                    e.scope(bot.as_deref()).remove(&name);
                    if let Some(b) = &bot
                        && e.bots.get(b).is_some_and(|v| v.is_empty())
                    {
                        e.bots.remove(b);
                    }
                }
            }
            e.save()?;
            handle(Request::Env, actor, step)
        }
        Request::BotMcp => {
            let mut m = mcp::load();
            if !actor.root {
                m.global.clear();
                m.bots.retain(|slug, _| access.can_use(actor, slug));
            }
            to(m)
        }
        Request::InstalledMcp { slug } => {
            allow(&slug)?;
            to(mcp::installed(&slug))
        }
        Request::SaveBotMcp { bot, servers } => {
            match &bot {
                None => root()?,
                Some(slug) => allow(slug)?,
            }
            let mut m = mcp::load();
            m.set(bot.as_deref(), servers);
            m.save()?;
            to(m)
        }
        Request::SetDefaultModel { model } => {
            root()?;
            let mut s = Store::load();
            s.model = model;
            to(s.save()?)
        }
        Request::StartRun {
            slug,
            reason,
            notes,
            message,
        } => {
            allow(&slug)?;
            to(start_run(&slug, &reason, &notes, message.as_deref(), step)?)
        }
        Request::Snapshot { slug, session } => {
            allow(&slug)?;
            let snap: Result<Snapshot> = bot_client(&slug).and_then(|c| c.snapshot(&session));
            to(snap.or_else(|e| {
                // A run from before bots ran in containers, whose bot has one now.
                Client::connect()
                    .and_then(|h| h.snapshot(&session))
                    .map_err(|_| anyhow!("can't read this run: {e:#}"))
            })?)
        }
        Request::Session {
            slug,
            session,
            action,
        } => {
            allow(&slug)?;
            let c = bot_client(&slug)?;
            match action {
                SessionAction::Prompt { text } => c.prompt(&session, &text)?,
                SessionAction::Interrupt => c.interrupt(&session)?,
                SessionAction::Permission { request, decision } => {
                    c.reply_permission(&session, &request, &decision)?
                }
                SessionAction::Answer { form, answer } => c.reply_form(&session, &form, answer)?,
                SessionAction::Dismiss { form } => c.cancel_form(&session, &form)?,
                SessionAction::SetModel { model } => c.set_model(&session, &model)?,
            }
            ok(Value::Null)
        }
        Request::Models => {
            let states = container::states().unwrap_or_default();
            for (slug, _) in states
                .iter()
                .filter(|(slug, st)| *st == "running" && access.can_use(actor, slug))
            {
                if let Ok(list) = container::client(slug).and_then(|c| c.models()) {
                    return to(list);
                }
            }
            to(Client::connect()
                .context("no bot container is running yet")?
                .models()?)
        }
        Request::Doctor => {
            let mut bots = bots::list();
            bots.retain(|slug, _| access.can_use(actor, slug));
            to(container::doctor(&bots))
        }
        Request::SyncContext { context } => {
            root()?;
            crate::context::save(&context)?;
            ok(Value::Null)
        }
        Request::Upload { slug, files } => {
            allow(&slug)?;
            let d = bots::dir(&slug);
            if !d.join("bot.json").exists() {
                return Err(anyhow!("no bot {slug:?}"));
            }
            write_files(&d.join(bots::UPLOADS), &files)?;
            ok(Value::Null)
        }
        Request::Import {
            slug,
            mut bot,
            files,
            env: vars,
        } => {
            if slug != bots::slugify(&slug) || slug.is_empty() {
                return Err(anyhow!("{slug:?} isn't a bot's name"));
            }
            let d = bots::dir(&slug);
            if d.exists() {
                return Err(anyhow!("the server already has a bot called {slug}"));
            }
            write_files(&d, &files)?;
            // Its runs are in the old computer's containers.
            bot.runs.clear();
            std::fs::create_dir_all(&d)?;
            bots::save(&slug, &bot)?;
            if !vars.is_empty() {
                let mut e = env::load();
                e.bots.insert(slug.clone(), vars);
                e.save()?;
            }
            let mut ac = users::Access::load();
            ac.set_owner(&slug, &actor.id);
            ac.save()?;
            ok(Value::Null)
        }
        Request::BrowserViewToken => to(crate::view::mint_token()?),
        Request::AddUser { name } => {
            root()?;
            let mut users = Users::load();
            to(users.add(&name)?)
        }
        Request::RemoveUser { id } => {
            root()?;
            let mut users = Users::load();
            users.remove(&id)?;
            let mut ac = users::Access::load();
            ac.reassign(&id, users::ROOT);
            ac.save()?;
            let mut c = crate::remote::Clients::load();
            if c.revoke_user(&id) {
                c.save()?;
            }
            ok(Value::Null)
        }
        Request::ApproveClient { code, user } => {
            root()?;
            let mut users = Users::load();
            let id = match users.find(&user) {
                Some(u) => u.id.clone(),
                None => users.add(&user)?.id,
            };
            let server_fp = crate::remote::Identity::load("server")?.fingerprint();
            crate::remote::Clients::approve(&code, &server_fp, &id)?;
            ok(Value::Null)
        }
        Request::RevokeClient { fingerprint } => {
            root()?;
            let mut c = crate::remote::Clients::load();
            if !c.revoke(&fingerprint) {
                return Err(anyhow!("no paired app with that fingerprint"));
            }
            c.save()?;
            ok(Value::Null)
        }
    }
}

/// Writes `(relative path, base64)` files under `root`, refusing paths that leave it.
fn write_files(root: &Path, files: &[(String, String)]) -> Result<()> {
    for (rel, body) in files {
        if Path::new(rel)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(anyhow!("{rel:?} isn't inside the bot's folder"));
        }
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(p, base64::engine::general_purpose::STANDARD.decode(body)?)?;
    }
    Ok(())
}

/// Most an upload carries (the server reads requests of up to 256 MB, base64 included).
const MAX_UPLOAD: u64 = 128 * 1024 * 1024;

/// Files and folders the user picked, as `(path, base64)`: a file by its name, a folder's
/// files under the folder's name. Skips `.git`, `node_modules` and `.DS_Store`.
pub fn collect_upload(paths: &[std::path::PathBuf]) -> Result<Vec<(String, String)>> {
    fn walk(
        base: &Path,
        at: &Path,
        out: &mut Vec<(String, String)>,
        total: &mut u64,
    ) -> Result<()> {
        let meta = std::fs::metadata(at)?;
        if meta.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(at)?.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                let name = e.file_name();
                if !matches!(name.to_str(), Some(".git" | "node_modules" | ".DS_Store")) {
                    walk(base, &e.path(), out, total)?;
                }
            }
        } else if meta.is_file() {
            *total += meta.len();
            if *total > MAX_UPLOAD {
                return Err(anyhow!("uploads are limited to 128 MB at a time"));
            }
            let rel = at.strip_prefix(base)?.to_string_lossy().into_owned();
            let body = std::fs::read(at).with_context(|| format!("read {}", at.display()))?;
            out.push((rel, base64::engine::general_purpose::STANDARD.encode(body)));
        }
        Ok(())
    }
    let (mut out, mut total) = (Vec::new(), 0);
    for p in paths {
        let base = p.parent().unwrap_or(Path::new("/"));
        walk(base, p, &mut out, &mut total)?;
    }
    if out.is_empty() {
        return Err(anyhow!("there are no files there"));
    }
    Ok(out)
}

fn to(v: impl Serialize) -> Result<Value> {
    Ok(serde_json::to_value(v)?)
}

/// A local bot, ready to send to a server: its folder's files (not its git history) and
/// its own variables.
pub fn export(slug: &str) -> Result<Request> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<(String, String)>) -> Result<()> {
        for e in std::fs::read_dir(at)?.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if name != ".git" {
                    walk(root, &p, out)?;
                }
            } else if p.is_file() && !name.starts_with("bot.json") {
                let rel = p.strip_prefix(root)?.to_string_lossy().into_owned();
                let body = std::fs::read(&p)?;
                out.push((rel, base64::engine::general_purpose::STANDARD.encode(body)));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(&bots::dir(slug), &bots::dir(slug), &mut files)?;
    Ok(Request::Import {
        slug: slug.into(),
        bot: bots::load(slug)?,
        files,
        env: env::load().bots.remove(slug).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip() {
        let r = Request::UpdateBot {
            slug: "x".into(),
            change: Change::Schedule {
                schedule: Schedule::Every(60),
                note: None,
                now: 1,
            },
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["op"], "update_bot");
        let back: Request = serde_json::from_value(v).unwrap();
        assert!(matches!(back, Request::UpdateBot { .. }));
        let r = Request::UpdateBot {
            slug: "x".into(),
            change: Change::Name("Butler".into()),
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["change"]["name"], "Butler");
        let back: Request = serde_json::from_value(v).unwrap();
        assert!(matches!(back, Request::UpdateBot { .. }));
    }

    fn sandbox(f: impl FnOnce()) {
        let _g = crate::store::DATA_DIR_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "dumbot-api-{}-{}",
            std::process::id(),
            crate::view::random_hex(6).unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var("DUMBOT_DATA_DIR").ok();
        // Set while nothing else reads it (the guard serializes these tests).
        unsafe { std::env::set_var("DUMBOT_DATA_DIR", &dir) };
        f();
        match prev {
            Some(v) => unsafe { std::env::set_var("DUMBOT_DATA_DIR", v) },
            None => unsafe { std::env::remove_var("DUMBOT_DATA_DIR") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn users_own_and_share_bots() {
        sandbox(|| {
            let root = Actor::root();
            let mut us = Users::load();
            let alice_user = us.add("Alice").unwrap();
            let bob_user = us.add("Bob").unwrap();
            assert_eq!(alice_user.id, "alice");
            assert!(us.add("alice").is_err());
            let alice = Actor::of(&alice_user);
            let bob = Actor::of(&bob_user);
            let none: Step = &|_| {};

            let alpha: String = serde_json::from_value(
                handle(
                    Request::Create {
                        name: "Alpha".into(),
                        purpose: "Root's.".into(),
                    },
                    &root,
                    none,
                )
                .unwrap(),
            )
            .unwrap();
            let mine: String = serde_json::from_value(
                handle(
                    Request::Create {
                        name: "Alice mine".into(),
                        purpose: "Alice's.".into(),
                    },
                    &alice,
                    none,
                )
                .unwrap(),
            )
            .unwrap();

            let status = |actor: &Actor| -> Status {
                serde_json::from_value(handle(Request::Status, actor, none).unwrap()).unwrap()
            };
            let st = status(&alice);
            assert!(st.bots.contains_key(&mine) && !st.bots.contains_key(&alpha));
            assert_eq!(st.me.as_ref().unwrap().id, "alice");
            assert!(st.pending.is_empty() && st.clients.is_empty());
            assert!(
                handle(
                    Request::ReadFile {
                        slug: alpha.clone(),
                        path: "AGENTS.md".into()
                    },
                    &alice,
                    none
                )
                .is_err()
            );
            assert!(handle(Request::SaveInstructions { text: "x".into() }, &alice, none).is_err());
            assert!(
                handle(
                    Request::UpdateBot {
                        slug: mine.clone(),
                        change: Change::Sandbox(Default::default())
                    },
                    &alice,
                    none
                )
                .is_err()
            );

            // The owner (here root) shares a bot; sharing lets it be used but not managed.
            handle(
                Request::UpdateBot {
                    slug: alpha.clone(),
                    change: Change::SharedWith([alice.id.clone()].into()),
                },
                &root,
                none,
            )
            .unwrap();
            assert!(status(&alice).bots.contains_key(&alpha));
            assert!(status(&bob).bots.is_empty());
            assert!(
                handle(
                    Request::ReadFile {
                        slug: alpha.clone(),
                        path: "AGENTS.md".into()
                    },
                    &alice,
                    none
                )
                .is_ok()
            );
            assert!(
                handle(
                    Request::UpdateBot {
                        slug: alpha.clone(),
                        change: Change::SharedWith(Default::default())
                    },
                    &alice,
                    none
                )
                .is_err()
            );
            assert!(
                handle(
                    Request::Delete {
                        slug: alpha.clone()
                    },
                    &alice,
                    none
                )
                .is_err()
            );

            // Removing a user moves their bots to root and stops sharing any bot with them.
            handle(
                Request::RemoveUser {
                    id: alice.id.clone(),
                },
                &root,
                none,
            )
            .unwrap();
            assert!(status(&alice).bots.is_empty());
            let st = status(&root);
            assert!(st.bots.contains_key(&mine) && st.bots.contains_key(&alpha));
            assert_eq!(st.access[&alpha].shared.len(), 0);
            assert_eq!(st.access[&mine].owner, "root");
        });
    }

    #[test]
    fn approving_an_app_binds_it_to_a_user() {
        sandbox(|| {
            let root = Actor::root();
            let none: Step = &|_| {};
            handle(
                Request::AddUser {
                    name: "Alice".into(),
                },
                &root,
                none,
            )
            .unwrap();
            let sfp = crate::remote::Identity::load("server")
                .unwrap()
                .fingerprint();
            crate::remote::Clients::request("aa11", "Alice's laptop").unwrap();
            let code = crate::remote::pairing_code(&sfp, "aa11");
            // A waiting app is visible to root in Status, with its code derivable from the
            // pinned server key; approving it attaches it to an existing user by name.
            let st: Status =
                serde_json::from_value(handle(Request::Status, &root, none).unwrap()).unwrap();
            assert_eq!(st.pending.len(), 1);
            assert!(
                handle(
                    Request::ApproveClient {
                        code,
                        user: "alice".into()
                    },
                    &root,
                    none
                )
                .is_ok()
            );
            let c = crate::remote::Clients::load();
            let p = c.approved_by("aa11").unwrap();
            assert_eq!(p.user_id(), "alice");
            // An old entry with no user belongs to root.
            let old: crate::remote::Paired =
                serde_json::from_str(r#"{"fingerprint":"bb22","name":"old","since":1}"#).unwrap();
            assert_eq!(old.user_id(), "root");
        });
    }

    /// Against a paired server, with a data dir (`DUMBOT_DATA_DIR`) paired to it
    /// (`dumbot connect`): `cargo test remote_bot -- --ignored --nocapture`. A bot on the
    /// server reads a page with the server browser, on its own.
    #[test]
    #[ignore]
    fn remote_bot_runs_on_the_server() {
        let server = Store::load()
            .remote
            .expect("pair with `dumbot connect` first");
        let b = Backend::Remote(server);
        b.call::<()>(Request::SyncContext {
            context: crate::context::gather(),
        })
        .unwrap();
        let slug: String = b
            .call(Request::Create {
                name: "Remote test".into(),
                purpose: "Use the browse tools to open https://example.com and reply with the \
                          page title. Then stop; don't schedule anything."
                    .into(),
            })
            .unwrap();
        let id: String = b
            .call_with(
                Request::StartRun {
                    slug: slug.clone(),
                    reason: "integration test".into(),
                    notes: vec![],
                    message: None,
                },
                &|s| eprintln!("step: {s}"),
            )
            .unwrap();
        let st: Status = b.call(Request::Status).unwrap();
        assert!(st.bots.contains_key(&slug));
        assert_eq!(st.browser.unwrap().problem, None);
        let started = Instant::now();
        let snap = loop {
            std::thread::sleep(Duration::from_secs(5));
            let snap: Snapshot = b
                .call(Request::Snapshot {
                    slug: slug.clone(),
                    session: id.clone(),
                })
                .unwrap();
            if !snap.running || started.elapsed() > Duration::from_secs(300) {
                break snap;
            }
        };
        for e in &snap.entries {
            eprintln!("{}", format!("{e:?}").chars().take(200).collect::<String>());
        }
        b.call::<()>(Request::Delete { slug }).unwrap();
        use crate::opencode::Entry;
        // Read through the browser (browse tools run inside `execute`), not fetched.
        assert!(
            !snap
                .entries
                .iter()
                .any(|e| matches!(e, Entry::Tool { name, .. } if name == "webfetch"))
        );
        assert!(
            snap.entries
                .iter()
                .any(|e| matches!(e, Entry::Text(t) if t.contains("Example Domain")))
        );
    }

    /// Like `remote_bot_runs_on_the_server`: a bot reads an uploaded file and installs an MCP
    /// server for itself, whose tools its next run uses.
    #[test]
    #[ignore]
    fn remote_bot_uploads_and_installs_mcp() {
        let server = Store::load()
            .remote
            .expect("pair with `dumbot connect` first");
        let b = Backend::Remote(server);
        b.call::<()>(Request::SyncContext {
            context: crate::context::gather(),
        })
        .unwrap();
        let slug: String = b
            .call(Request::Create {
                name: "Mcp test".into(),
                purpose: "Test bot. Do exactly what each run's message says, then stop; never \
                          schedule anything."
                    .into(),
            })
            .unwrap();
        let dir = std::env::temp_dir().join(format!("dumbot-upload-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/secret.txt"), "The word is PELICAN-42.\n").unwrap();
        let files = collect_upload(&[dir.join("docs")]).unwrap();
        b.call::<()>(Request::Upload {
            slug: slug.clone(),
            files,
        })
        .unwrap();
        let listed: Vec<(String, String)> = b.call(Request::Files { slug: slug.clone() }).unwrap();
        assert!(listed.iter().any(|f| f.1.contains("docs/secret.txt")));
        let run = |message: &str| -> Snapshot {
            let id: String = b
                .call(Request::StartRun {
                    slug: slug.clone(),
                    reason: "integration test".into(),
                    notes: vec![],
                    message: Some(message.into()),
                })
                .unwrap();
            let started = Instant::now();
            loop {
                std::thread::sleep(Duration::from_secs(5));
                let snap: Snapshot = b
                    .call(Request::Snapshot {
                        slug: slug.clone(),
                        session: id.clone(),
                    })
                    .unwrap();
                if !snap.running || started.elapsed() > Duration::from_secs(600) {
                    for e in &snap.entries {
                        eprintln!("{}", format!("{e:?}").chars().take(200).collect::<String>());
                    }
                    break snap;
                }
            }
        };
        run(
            "Install the MCP server named `everything` for yourself: it runs with \
             `npx -y @modelcontextprotocol/server-everything`. Then stop.",
        );
        let installed: Vec<(String, String)> =
            b.call(Request::Files { slug: slug.clone() }).unwrap();
        assert!(
            installed
                .iter()
                .any(|f| f.0 == "mcp.json" && f.1.contains("server-everything"))
        );
        let snap = run(
            "Read the word in files/docs/secret.txt, then call the `echo` tool of \
                        your `everything` MCP server with it, and reply with exactly what the \
                        tool returned. Then stop.",
        );
        b.call::<()>(Request::Delete { slug }).unwrap();
        use crate::opencode::Entry;
        // "Echo: …" is what the server's echo tool returns (MCP tools run inside `execute`).
        assert!(
            snap.entries
                .iter()
                .any(|e| matches!(e, Entry::Text(t) if t.contains("Echo: PELICAN-42")))
        );
    }
}
