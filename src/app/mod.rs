//! dumBot: bots on the left, the selected bot's markdown in the middle, and its opencode runs
//! on the right. Bots wake on their own schedules while the app runs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use rune::{AppSpec, Chrome, Cx, El, KeyEvent, ScrollSpec, TextEdit, Tx, Waker, col, el, row};
use rune_kit::shell::{
    self, PaneState, Sidebar, SidebarRow, SidebarSection, SidebarToggle, SplitView, Toolbar,
};
use rune_kit::{
    Button, ButtonVariant, Combobox, ComboboxOption, ComboboxState, ControlSize, Dialog,
    IconButton, IconButtonVariant, Kit, Markdown, Menu, MenuItem, SegmentedControl, Select,
    SelectAppearance, Spinner, TextArea, TextInput,
};

use crate::api::{self, Backend, Change, Request, SessionAction};
use crate::bots::{self, Bot, Run};
use crate::opencode::{Entry, Snapshot};
use crate::remote::{self, Server};
use crate::store::{ModelRef, Store};
use crate::{appbundle, artifacts, container, env, mcp, opencode, schedule, update, users};

mod agent;
mod dialogs;

use self::agent::{agent_panel, secs};
use self::dialogs::dialogs;

type Job = Box<dyn FnOnce(&mut App, &mut Tx) + Send>;

/// How often bots' folders are re-read and running sessions checked, so schedules set by
/// `dumbot wake` and file changes show up.
const SCAN_SECS: f64 = 5.0;

enum Confirm {
    InstallApp,
    Update,
    Delete(String),
    /// Move these local bots to the server just connected to.
    MoveBots(Vec<String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Files,
    Schedule,
    Apps,
}

/// The "Add a wake-up" form.
struct SchedForm {
    /// 0 once, 1 weekly, 2 repeating.
    kind: usize,
    /// Once: days from today.
    day: usize,
    /// Once and weekly: `HH:MM`.
    time: String,
    /// Weekly: Monday first.
    days: [bool; 7],
    /// Repeating: every `every` `unit`s (0 minutes, 1 hours, 2 days).
    every: TextEdit,
    unit: usize,
    note: TextEdit,
}

impl Default for SchedForm {
    fn default() -> Self {
        SchedForm {
            kind: 0,
            day: 1,
            time: "09:00".into(),
            days: [false; 7],
            every: TextEdit::new("6"),
            unit: 1,
            note: TextEdit::new(""),
        }
    }
}

const UNITS: [(&str, i64); 3] = [("minutes", 60), ("hours", 3600), ("days", 86400)];
const DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// The environment variables dialog: global (`bot` none) or one bot's. Values are typed in
/// and never shown again.
struct EnvEdit {
    bot: Option<String>,
    env: env::Env,
    name: TextEdit,
    value: TextEdit,
}

impl EnvEdit {
    fn open(bot: Option<String>, env: env::Env) -> EnvEdit {
        let mut name = TextEdit::new("");
        name.focused = true;
        EnvEdit {
            bot,
            env,
            name,
            value: TextEdit::new(""),
        }
    }
}

/// The Server dialog: where bots run, and pairing with a server.
struct ConnectEdit {
    addr: TextEdit,
    /// The server being paired with, pinned to the certificate it showed.
    pinned: Option<Server>,
    /// The code to approve on the server, once it asked for one.
    code: Option<String>,
    busy: bool,
    error: Option<String>,
}

/// The Users dialog (root only): users, paired apps, and apps waiting to pair.
struct UsersEdit {
    name: TextEdit,
    /// The user to approve each waiting app for, by fingerprint (a new or existing user).
    approve: BTreeMap<String, TextEdit>,
    error: Option<String>,
}

/// Sharing a bot with other users.
#[derive(Clone)]
struct SharingEdit {
    slug: String,
    shared: BTreeSet<String>,
}

/// The MCP dialog: bot-only servers for every bot (`bot` none) or one bot, and the form to
/// add or change one. Changes are saved as they're made.
struct McpEdit {
    bot: Option<String>,
    servers: mcp::Servers,
    /// For a bot: the names of every bot's servers, and the servers it installed itself.
    global: Vec<String>,
    installed: mcp::Servers,
    /// The server the form edits; a new one when unset.
    editing: Option<String>,
    name: TextEdit,
    remote: bool,
    target: TextEdit,
    extra: TextEdit,
}

impl McpEdit {
    fn set_form(&mut self, f: mcp::Form, editing: Option<String>) {
        self.editing = editing;
        self.name = TextEdit::new(f.name);
        self.remote = f.remote;
        self.target = TextEdit::new(f.target);
        self.extra = TextEdit::new(f.extra);
    }
}

/// A bot start's lifecycle: each step and when it began, then when it ended and how.
#[derive(Clone, Default)]
struct Progress {
    steps: Vec<(String, f64)>,
    done: Option<(f64, Result<(), String>)>,
}

/// The container settings dialog: the bot's sandbox, being edited.
struct SandboxEdit {
    slug: String,
    sandbox: bots::Sandbox,
    mounts: TextEdit,
    /// The host's MCP servers, with why each may not work in a container.
    servers: Vec<(String, Option<String>)>,
}

/// A bot's file currently open in the inline editor.
struct FileEdit {
    slug: String,
    path: String,
    original: String,
    edit: TextEdit,
    saving: bool,
}

impl FileEdit {
    fn dirty(&self) -> bool {
        self.edit.text != self.original
    }
}

/// How long an idle container stays unpaused, in seconds.
const PAUSE_AFTER_SECS: f64 = 60.0;
/// How often issues are checked, in seconds.
const DOCTOR_SECS: f64 = 60.0;
/// How often a server is sent this computer's opencode config and logins, in seconds.
const CONTEXT_PUSH_SECS: f64 = 600.0;

struct App {
    store: Store,
    jobs: (Sender<Job>, Receiver<Job>),
    waker: Option<Waker>,
    /// Where bots live: this computer, or a dumBot server.
    backend: Backend,
    /// The default model for bots (the server's, when connected to one).
    default_model: Option<ModelRef>,
    /// Bots the server is starting runs of (scheduled ones), with the step each is on.
    server_starting: BTreeMap<String, String>,
    /// Why the server can't be reached, if it can't.
    server_error: Option<String>,
    connect: Option<ConnectEdit>,
    next_pair: f64,
    next_context_push: f64,
    /// Who this app acts as on the server (root on a server without users), the server's
    /// users, its paired apps and apps waiting to pair, and who owns each bot shown.
    me: Option<users::User>,
    status_seen: bool,
    users: Vec<users::User>,
    waiting: Vec<remote::Paired>,
    clients: Vec<remote::Paired>,
    access: BTreeMap<String, users::BotAccess>,
    seen_waiting: HashSet<String>,
    users_edit: Option<UsersEdit>,
    sharing_edit: Option<SharingEdit>,
    mcp_edit: Option<McpEdit>,
    /// The server browser (connected to a server), and the handoffs already announced.
    server_browser: Option<crate::browser::Info>,
    seen_handoffs: HashSet<u64>,
    /// The bot's ••• menu is open.
    bot_menu: bool,
    /// The upload dialog is open (for the selected bot).
    upload_open: bool,
    moving: bool,
    next_models: f64,
    /// Each bot's container state (`running`, `paused`, …), from the last scan.
    containers: HashMap<String, String>,
    /// When each bot last had a reason to keep its container unpaused (app clock).
    last_busy: HashMap<String, f64>,
    /// The steps of each bot's latest start, with when each began (app clock).
    progress: HashMap<String, Progress>,
    issues: Vec<container::Issue>,
    issues_inflight: bool,
    next_doctor: f64,
    show_issues: bool,
    sandbox_edit: Option<SandboxEdit>,
    peers_edit: Option<(String, BTreeSet<String>)>,
    /// Why the shown run can't be read.
    chat_error: Option<(String, String)>,
    /// The app clock at the last poll, for elapsed times in views.
    clock: f64,
    sidebar: PaneState,
    inspector: PaneState,
    bots: BTreeMap<String, Bot>,
    selected: Option<String>,
    /// The selected bot's markdown files and the one shown.
    files: Vec<(String, String)>,
    file: Option<String>,
    file_edit: Option<FileEdit>,
    /// The selected bot's published apps.
    apps: Vec<artifacts::App>,
    /// Sessions the agent is working in.
    active: HashSet<String>,
    active_inflight: bool,
    /// Bots whose run is being started.
    starting: HashSet<String>,
    next_scan: f64,
    /// The run shown in the agent panel; the bot's latest when unset.
    run: Option<String>,
    run_combo: ComboboxState,
    chats: HashMap<String, Snapshot>,
    chat_inflight: bool,
    next_chat_poll: f64,
    /// Messages sent to a run it hasn't taken yet, by session: shown subdued in the
    /// transcript until they land in it.
    pending: HashMap<String, Vec<opencode::Queued>>,
    composer: TextEdit,
    /// Answers being filled in on the agent's questions, by `<form id>/<field key>`.
    form_picks: HashMap<String, Vec<String>>,
    form_text: HashMap<String, TextEdit>,
    models: Vec<ComboboxOption>,
    models_loading: bool,
    model_combo: ComboboxState,
    default_combo: ComboboxState,
    busy: bool,
    confirm: Option<Confirm>,
    new_bot: Option<(TextEdit, TextEdit)>,
    /// The bot being renamed and the name being typed, by slug.
    rename: Option<(String, TextEdit)>,
    /// The "Run now" dialog: the bot's slug and the guidance being typed.
    new_run: Option<(String, TextEdit)>,
    tab: Tab,
    sched: SchedForm,
    day_combo: ComboboxState,
    time_combo: ComboboxState,
    /// The instructions for all bots, being edited.
    instructions: Option<TextEdit>,
    env_edit: Option<EnvEdit>,
    toast: Option<(String, bool)>,
    toast_until: Option<f64>,
    update: Option<String>,
    update_hidden: bool,
    updating: bool,
    next_update_check: f64,
}

fn init() -> App {
    let store = Store::load();
    App {
        backend: store.remote.clone().map_or(Backend::Local, Backend::Remote),
        default_model: store.model.clone(),
        store,
        jobs: channel(),
        waker: None,
        server_starting: BTreeMap::new(),
        server_error: None,
        connect: None,
        next_pair: 0.0,
        next_context_push: 0.0,
        me: None,
        status_seen: false,
        users: Vec::new(),
        waiting: Vec::new(),
        clients: Vec::new(),
        access: BTreeMap::new(),
        seen_waiting: HashSet::new(),
        users_edit: None,
        sharing_edit: None,
        mcp_edit: None,
        server_browser: None,
        seen_handoffs: HashSet::new(),
        bot_menu: false,
        upload_open: false,
        moving: false,
        next_models: 0.0,
        containers: HashMap::new(),
        last_busy: HashMap::new(),
        progress: HashMap::new(),
        issues: Vec::new(),
        issues_inflight: false,
        next_doctor: 0.0,
        show_issues: false,
        sandbox_edit: None,
        peers_edit: None,
        chat_error: None,
        clock: 0.0,
        sidebar: PaneState::new(280.0).range(200.0, 480.0),
        inspector: PaneState::new(480.0).range(320.0, 900.0),
        bots: BTreeMap::new(),
        selected: None,
        files: Vec::new(),
        file: None,
        file_edit: None,
        apps: Vec::new(),
        active: HashSet::new(),
        active_inflight: false,
        starting: HashSet::new(),
        next_scan: 0.0,
        run: None,
        run_combo: ComboboxState::default(),
        chats: HashMap::new(),
        chat_inflight: false,
        next_chat_poll: 0.0,
        pending: HashMap::new(),
        composer: TextEdit::new(""),
        form_picks: HashMap::new(),
        form_text: HashMap::new(),
        models: Vec::new(),
        models_loading: false,
        model_combo: ComboboxState::default(),
        default_combo: ComboboxState::default(),
        busy: false,
        confirm: None,
        new_bot: None,
        rename: None,
        new_run: None,
        tab: Tab::Files,
        sched: SchedForm::default(),
        day_combo: ComboboxState::default(),
        time_combo: ComboboxState::default(),
        instructions: None,
        env_edit: None,
        toast: None,
        toast_until: None,
        update: None,
        update_hidden: false,
        updating: false,
        next_update_check: 0.0,
    }
}

impl App {
    /// Runs `work` on a thread and `done` with its result on the UI thread.
    fn bg<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut App, T, &mut Tx) + Send + 'static,
    ) {
        let (sender, waker) = (self.jobs.0.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let out = work();
            let _ = sender.send(Box::new(move |s: &mut App, tx: &mut Tx| done(s, out, tx)));
            if let Some(w) = waker {
                w();
            }
        });
    }

    fn notify(&mut self, msg: impl Into<String>, error: bool) {
        self.toast = Some((msg.into(), error));
        self.toast_until = None;
    }

    fn save(&mut self) {
        if let Err(e) = self.store.save() {
            self.notify(format!("Couldn't save settings: {e}"), true);
        }
    }

    fn bot(&self) -> Option<&Bot> {
        self.bots.get(self.selected.as_ref()?)
    }

    /// The run shown in the agent panel.
    fn session_id(&self) -> Option<String> {
        let bot = self.bot()?;
        self.run
            .clone()
            .filter(|id| bot.runs.iter().any(|r| &r.session == id))
            .or_else(|| bot.last_session().map(str::to_string))
    }

    fn is_running(&self, bot: &Bot) -> bool {
        bot.last_session()
            .is_some_and(|id| self.active.contains(id))
    }

    fn wake(&self) {
        if let Some(w) = &self.waker {
            w();
        }
    }

    /// Whether a bot's run is being started, here or by the server.
    fn is_starting(&self, slug: &str) -> bool {
        self.starting.contains(slug) || self.server_starting.contains_key(slug)
    }

    /// Whether this app acts as the root user (a server from before users existed: yes).
    fn is_root(&self) -> bool {
        self.me.as_ref().is_none_or(|m| m.root)
    }

    fn me_id(&self) -> &str {
        self.me.as_ref().map_or(users::ROOT, |m| m.id.as_str())
    }

    fn user_name(&self, id: &str) -> String {
        self.users
            .iter()
            .find(|u| u.id == id)
            .map_or_else(|| id.to_string(), |u| u.name.clone())
    }

    /// Whether this app can change who a bot is shared with, or delete it: its owner or root.
    fn can_manage(&self, slug: &str) -> bool {
        self.is_root()
            || self
                .access
                .get(slug)
                .is_none_or(|a| a.owner == self.me_id())
    }

    /// The pairing code for a waiting app, from the pinned server key and the app's key.
    fn waiting_code(&self, fingerprint: &str) -> String {
        match &self.backend {
            Backend::Remote(s) => {
                remote::pairing_code(s.fingerprint.as_deref().unwrap_or_default(), fingerprint)
            }
            Backend::Local => String::new(),
        }
    }

    /// Changes a bot where it lives, returning it as changed.
    fn update_bot(&mut self, slug: &str, change: Change) -> Option<Bot> {
        let req = Request::UpdateBot {
            slug: slug.into(),
            change,
        };
        match self.backend.call::<Bot>(req) {
            Ok(b) => {
                self.bots.insert(slug.into(), b.clone());
                Some(b)
            }
            Err(e) => {
                self.notify(format!("{e:#}"), true);
                None
            }
        }
    }

    /// A function a background start reports its steps through.
    fn stepper(&self, slug: &str) -> impl Fn(&str) + Send + Sync + 'static {
        let (sender, waker, slug) = (self.jobs.0.clone(), self.waker.clone(), slug.to_string());
        move |step: &str| {
            let (slug, step) = (slug.clone(), step.to_string());
            let _ = sender.send(Box::new(move |s: &mut App, tx: &mut Tx| {
                let at = tx.clock();
                s.progress.entry(slug).or_default().steps.push((step, at));
            }));
            if let Some(w) = &waker {
                w();
            }
        }
    }

    /// Pauses containers that have had nothing to do for a while: no working run, not
    /// starting, not the selected bot (whose runs are on screen).
    fn pause_idle(&mut self, now: f64) {
        let mut idle = Vec::new();
        for (slug, st) in &self.containers {
            let busy = self.selected.as_deref() == Some(slug.as_str())
                || self.starting.contains(slug)
                || crate::services::served(
                    slug,
                    std::time::Duration::from_secs_f64(PAUSE_AFTER_SECS),
                )
                || self
                    .bots
                    .get(slug)
                    .is_some_and(|b| b.runs.iter().any(|r| self.active.contains(&r.session)));
            let last = self.last_busy.entry(slug.clone()).or_insert(now);
            if busy || st != "running" {
                *last = now;
            } else if now - *last > PAUSE_AFTER_SECS {
                idle.push(slug.clone());
            }
        }
        for slug in idle {
            self.containers.insert(slug.clone(), "paused".into());
            self.bg(move || container::pause(&slug), |_, _, _| {});
        }
    }

    fn select(&mut self, slug: &str) {
        self.chat_error = None;
        self.selected = Some(slug.to_string());
        self.run = None;
        self.file = None;
        self.file_edit = None;
        self.composer = TextEdit::new("");
        self.next_chat_poll = 0.0;
        self.reload_files();
    }

    fn reload_files(&mut self) {
        let Some(slug) = self.selected.clone() else {
            self.files.clear();
            self.apps.clear();
            return;
        };
        let backend = self.backend.clone();
        self.bg(
            move || {
                let files =
                    backend.call::<Vec<(String, String)>>(Request::Files { slug: slug.clone() });
                let apps =
                    backend.call::<Vec<artifacts::App>>(Request::Apps { slug: slug.clone() });
                (slug, files, apps)
            },
            |s, (slug, files, apps), _| {
                if s.selected.as_ref() != Some(&slug) {
                    return;
                }
                if let Ok(files) = files {
                    s.set_files(files);
                }
                if let Ok(apps) = apps {
                    s.apps = apps;
                }
            },
        );
    }

    fn set_files(&mut self, files: Vec<(String, String)>) {
        if files != self.files {
            self.files = files;
        }
        if self
            .file
            .as_ref()
            .is_none_or(|f| !self.files.iter().any(|x| &x.0 == f))
        {
            self.file = self.files.first().map(|f| f.0.clone());
        }
    }

    fn edit_file(&mut self, path: String) {
        let Some(slug) = self.selected.clone() else {
            return;
        };
        let backend = self.backend.clone();
        self.bg(
            move || {
                let res = backend.call::<String>(Request::ReadFile {
                    slug: slug.clone(),
                    path: path.clone(),
                });
                (slug, path, res)
            },
            |s, (slug, path, res), _| match res {
                Ok(content) => {
                    if s.selected.as_ref() == Some(&slug) && s.file.as_ref() == Some(&path) {
                        let mut edit = TextEdit::new(content.clone());
                        edit.focused = true;
                        s.file_edit = Some(FileEdit {
                            slug,
                            path,
                            original: content,
                            edit,
                            saving: false,
                        });
                    }
                }
                Err(e) => s.notify(format!("Couldn't open {path}: {e:#}"), true),
            },
        );
    }

    fn save_file(&mut self) {
        let Some(fe) = &mut self.file_edit else {
            return;
        };
        if fe.saving {
            return;
        }
        fe.saving = true;
        let (slug, path, content) = (fe.slug.clone(), fe.path.clone(), fe.edit.text.clone());
        let backend = self.backend.clone();
        self.bg(
            move || {
                let res = backend.call::<()>(Request::SaveFile {
                    slug: slug.clone(),
                    path: path.clone(),
                    content,
                });
                (slug, path, res)
            },
            |s, (slug, path, res), _| match res {
                Ok(()) => {
                    if s.file_edit
                        .as_ref()
                        .is_some_and(|e| e.slug == slug && e.path == path)
                    {
                        s.file_edit = None;
                    }
                    s.reload_files();
                    s.notify(format!("Saved {path}"), false);
                }
                Err(e) => {
                    if let Some(fe) = &mut s.file_edit
                        && fe.slug == slug
                        && fe.path == path
                    {
                        fe.saving = false;
                    }
                    s.notify(format!("Couldn't save {path}: {e:#}"), true);
                }
            },
        );
    }

    fn cancel_file_edit(&mut self) {
        self.file_edit = None;
    }

    /// Re-reads every bot: at once from disk, or soon from the server.
    fn reload_bots(&mut self) {
        if self.backend.is_remote() {
            self.next_scan = 0.0;
            return self.wake();
        }
        self.apply_bots(bots::list());
    }

    fn apply_bots(&mut self, bots: BTreeMap<String, Bot>) {
        if bots != self.bots {
            self.bots = bots;
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|s| !self.bots.contains_key(s))
        {
            self.selected = None;
        }
        self.reload_files();
    }

    /// Wakes the bots that are due. A bot whose last run is still working waits for it.
    fn wake_due(&mut self) {
        let now = bots::now();
        let due: Vec<String> = self
            .bots
            .iter()
            .filter(|(slug, b)| b.due(now) && !self.starting.contains(*slug) && !self.is_running(b))
            .map(|(slug, _)| slug.clone())
            .collect();
        for slug in due {
            // Take the wake-up off the schedule first, so it can't fire twice.
            let mut notes = Vec::new();
            let res = bots::update(&slug, |b| notes = schedule::fired(b, now));
            match res {
                Ok(bot) => {
                    self.bots.insert(slug.clone(), bot);
                    self.start_run(slug, "scheduled wake-up".into(), notes, None);
                }
                Err(e) => self.notify(format!("Couldn't wake {slug}: {e:#}"), true),
            }
        }
    }

    /// Starts a new run of a bot in a fresh session, with `message` from the user if any.
    fn start_run(
        &mut self,
        slug: String,
        reason: String,
        notes: Vec<String>,
        message: Option<String>,
    ) {
        if !self.bots.contains_key(&slug) {
            return;
        }
        self.starting.insert(slug.clone());
        self.progress.insert(slug.clone(), Progress::default());
        let s2 = slug.clone();
        let step = self.stepper(&slug);
        let backend = self.backend.clone();
        self.bg(
            move || -> anyhow::Result<String> {
                let req = Request::StartRun {
                    slug: s2,
                    reason,
                    notes,
                    message,
                };
                backend.call_with(req, &step)
            },
            move |s, res, tx| {
                s.starting.remove(&slug);
                s.last_busy.insert(slug.clone(), tx.clock());
                s.next_doctor = 0.0;
                if let Some(p) = s.progress.get_mut(&slug) {
                    let how = res.as_ref().map(|_| ()).map_err(|e| format!("{e:#}"));
                    p.done = Some((tx.clock(), how));
                }
                match res {
                    Ok(id) => {
                        s.active.insert(id);
                        s.reload_bots();
                        if s.selected.as_ref() == Some(&slug) {
                            s.run = None;
                            s.next_chat_poll = 0.0;
                            tx.wake_after(Duration::from_millis(300));
                        }
                    }
                    Err(e) => s.notify(format!("Couldn't start {slug}: {e:#}"), true),
                }
            },
        );
    }

    fn run_now(&mut self) {
        if let Some(slug) = self.selected.clone() {
            let msg = self.composer.text.trim().to_string();
            self.composer = TextEdit::new("");
            self.start_run(
                slug,
                "started by the user".into(),
                Vec::new(),
                (!msg.is_empty()).then_some(msg),
            );
        }
    }

    /// Opens the "Run now" dialog for the selected bot, with any half-typed chat message
    /// already in it.
    fn prompt_run(&mut self) {
        if let Some(slug) = self.selected.clone() {
            let mut edit = self.composer.clone();
            edit.focused = true;
            self.new_run = Some((slug, edit));
        }
    }

    /// Starts the run configured in the "Run now" dialog, the typed guidance becoming the
    /// user's message. A run may have started since the dialog opened: a wake-up due while
    /// it was open isn't held back for it.
    fn start_new_run(&mut self) {
        let Some((slug, guidance)) = self
            .new_run
            .as_ref()
            .map(|(slug, edit)| (slug.clone(), edit.text.trim().to_string()))
        else {
            return;
        };
        let taken = self
            .bots
            .get(&slug)
            .is_some_and(|b| self.is_running(b) || self.is_starting(&slug));
        if taken {
            self.notify(
                "This bot already has a run going — wait for it to finish.",
                true,
            );
            return;
        }
        self.new_run = None;
        self.composer = TextEdit::new("");
        self.start_run(
            slug,
            "started by the user".into(),
            Vec::new(),
            (!guidance.is_empty()).then_some(guidance),
        );
    }

    /// Sends the composer to the shown run, or starts a run with it when there is none.
    fn send_composer(&mut self) {
        let text = self.composer.text.trim().to_string();
        if text.is_empty() || self.busy {
            return;
        }
        if self.session_id().is_none() {
            return self.run_now();
        }
        self.composer = TextEdit::new("");
        self.send_prompt(text);
    }

    /// Sends `text` to the shown run, and shows it subdued until the run takes it: a working
    /// run holds it in opencode's queue, so it only lands in the transcript when it finishes.
    fn send_prompt(&mut self, text: String) {
        let (Some(slug), Some(session)) = (self.selected.clone(), self.session_id()) else {
            return;
        };
        let msg = opencode::Queued::new(text.clone(), self.chats.get(&session));
        self.pending.entry(session.clone()).or_default().push(msg);
        self.busy = true;
        let done_session = session.clone();
        let backend = self.backend.clone();
        self.bg(
            move || {
                backend.call::<()>(Request::Session {
                    slug,
                    session,
                    action: SessionAction::Prompt { text },
                })
            },
            move |s, res, tx| {
                s.busy = false;
                s.next_chat_poll = 0.0;
                s.next_scan = 0.0;
                tx.wake_after(Duration::from_millis(300));
                if let Err(e) = res {
                    // It never reached the run: take it back off the queue.
                    s.unqueue(&done_session);
                    s.notify(e.to_string(), true);
                }
            },
        );
    }

    /// Takes the newest message queued on `session` back: sending it failed.
    fn unqueue(&mut self, session: &str) {
        if let Some(q) = self.pending.get_mut(session) {
            q.pop();
            if q.is_empty() {
                self.pending.remove(session);
            }
        }
    }

    /// Sends the answer to the agent's question `form`, or says what's missing.
    fn answer_form(&mut self, form: &opencode::Form) {
        let prefix = format!("{}/", form.id);
        let answer = form.answer(
            &|key| self.form_picks.get(&format!("{prefix}{key}")).cloned(),
            &|key| {
                self.form_text
                    .get(&format!("{prefix}{key}"))
                    .map(|t| t.text.clone())
                    .unwrap_or_default()
            },
        );
        match answer {
            Ok(answer) => {
                self.form_picks.retain(|k, _| !k.starts_with(&prefix));
                self.form_text.retain(|k, _| !k.starts_with(&prefix));
                self.session_call(SessionAction::Answer {
                    form: form.id.clone(),
                    answer: answer.into(),
                });
            }
            Err(e) => self.notify(e, true),
        }
    }

    fn session_call(&mut self, action: SessionAction) {
        let (Some(slug), Some(session)) = (self.selected.clone(), self.session_id()) else {
            return;
        };
        let backend = self.backend.clone();
        self.bg(
            move || {
                backend.call::<()>(Request::Session {
                    slug,
                    session,
                    action,
                })
            },
            |s, res, tx| {
                s.busy = false;
                s.next_chat_poll = 0.0;
                s.next_scan = 0.0;
                tx.wake_after(Duration::from_millis(300));
                if let Err(e) = res {
                    s.notify(e.to_string(), true);
                }
            },
        );
    }

    /// Models from a running container (they share the host's opencode config), or the
    /// host's opencode service. Tried again a little later while neither is up.
    fn load_models(&mut self) {
        self.models_loading = true;
        let backend = self.backend.clone();
        self.bg(
            move || backend.call::<Vec<(String, String, String)>>(Request::Models),
            |s, res, tx| {
                s.models_loading = false;
                match res {
                    Ok(list) => {
                        s.models = list
                            .into_iter()
                            .map(|(id, name, provider)| {
                                let mut o = ComboboxOption::new(id, name);
                                o.detail = provider;
                                o
                            })
                            .collect();
                    }
                    Err(_) => {
                        s.next_models = tx.clock() + 15.0;
                        tx.wake_after(Duration::from_secs(15));
                    }
                }
            },
        );
    }

    fn model_name(&self, m: &ModelRef) -> String {
        let key = m.key();
        self.models
            .iter()
            .find(|o| o.id == key)
            .map_or(key, |o| o.label.clone())
    }

    fn choose_default_model(&mut self, key: &str) {
        self.default_model = ModelRef::parse(key);
        if self.backend.is_remote() {
            let (backend, model) = (self.backend.clone(), self.default_model.clone());
            self.bg(
                move || backend.call::<()>(Request::SetDefaultModel { model }),
                |s, res, _| {
                    if let Err(e) = res {
                        s.notify(format!("Couldn't save the default model: {e:#}"), true);
                    }
                },
            );
        } else {
            self.store.model = self.default_model.clone();
            self.save();
        }
        // Bots on the default model switch their latest run too.
        let Some(m) = self.default_model.clone() else {
            return;
        };
        let sessions: Vec<(String, String)> = self
            .bots
            .iter()
            .filter(|(_, b)| b.model.is_none())
            .filter_map(|(slug, b)| Some((slug.clone(), b.last_session()?.to_string())))
            .collect();
        self.switch_model(sessions, m);
    }

    /// Switches sessions to `m`, so their next turn (a message, or the rest of a working
    /// run) already uses it.
    /// Only containers that are up: a paused or missing one's run isn't going anywhere, and
    /// its next run starts on the bot's model anyway.
    fn switch_model(&mut self, sessions: Vec<(String, String)>, m: ModelRef) {
        let sessions: Vec<_> = sessions
            .into_iter()
            .filter(|(slug, _)| self.containers.get(slug).is_some_and(|st| st == "running"))
            .collect();
        if sessions.is_empty() {
            return;
        }
        let backend = self.backend.clone();
        self.bg(
            move || {
                sessions.into_iter().try_for_each(|(slug, session)| {
                    backend.call::<()>(Request::Session {
                        slug,
                        session,
                        action: SessionAction::SetModel { model: m.clone() },
                    })
                })
            },
            |s, res, _| {
                s.next_chat_poll = 0.0;
                if let Err(e) = res {
                    s.notify(format!("Couldn't switch the run's model: {e}"), true);
                }
            },
        );
    }

    /// `""` goes back to the default model.
    fn choose_bot_model(&mut self, key: &str) {
        let Some(slug) = self.selected.clone() else {
            return;
        };
        let model = ModelRef::parse(key);
        if let Some(b) = self.update_bot(&slug, Change::Model(model)) {
            let effective = b.model.clone().or_else(|| self.default_model.clone());
            if let (Some(id), Some(m)) = (b.last_session(), effective) {
                self.switch_model(vec![(slug, id.to_string())], m);
            }
        }
    }

    /// Opens the rename dialog for the selected bot, with its current name.
    fn open_rename(&mut self) {
        let Some(slug) = self.selected.clone() else {
            return;
        };
        let name = self
            .bots
            .get(&slug)
            .map_or(String::new(), |b| b.name.clone());
        let mut edit = TextEdit::new(&name);
        edit.focused = true;
        self.rename = Some((slug, edit));
    }

    /// Renames the bot in the open dialog.
    fn rename_bot(&mut self) {
        let Some((slug, name)) = self
            .rename
            .as_ref()
            .map(|(slug, edit)| (slug.clone(), edit.text.trim().to_string()))
        else {
            return;
        };
        if name.is_empty() {
            return self.notify("Give the bot a name.", true);
        }
        if self.update_bot(&slug, Change::Name(name)).is_some() {
            self.rename = None;
        }
    }

    fn create_bot(&mut self) {
        let Some((name, purpose)) = self
            .new_bot
            .as_ref()
            .map(|(n, p)| (n.text.clone(), p.text.clone()))
        else {
            return;
        };
        if purpose.trim().is_empty() {
            return self.notify("Describe what the bot is for.", true);
        }
        let req = Request::Create {
            name: name.clone(),
            purpose,
        };
        match self.backend.call::<String>(req) {
            Ok(slug) => {
                self.new_bot = None;
                self.reload_bots();
                // Known at once, so its run can start before the next scan.
                self.bots.entry(slug.clone()).or_insert_with(|| Bot {
                    name: name.trim().into(),
                    ..Bot::default()
                });
                self.select(&slug);
                self.start_run(
                    slug,
                    "first run. You were just created: read your purpose, work out how you'll \
                     do the job, rewrite AGENTS.md to match, do a first pass of the work if it \
                     makes sense, and decide whether you need a schedule or should wait for \
                     the user."
                        .into(),
                    Vec::new(),
                    None,
                );
            }
            Err(e) => self.notify(format!("{e:#}"), true),
        }
    }

    fn add_wakeup(&mut self) {
        let Some(slug) = self.selected.clone() else {
            return;
        };
        let now = bots::now();
        let f = &self.sched;
        let sched = match f.kind {
            0 => match schedule::local_at(f.day as i64, &f.time, now) {
                Some(t) if t > now => schedule::Schedule::At(t),
                _ => return self.notify("That time has already passed.", true),
            },
            1 => {
                let days: Vec<u8> = (0..7u8).filter(|d| f.days[*d as usize]).collect();
                if days.is_empty() {
                    return self.notify("Pick at least one day.", true);
                }
                schedule::Schedule::Weekly(vec![bots::Rule {
                    days,
                    time: f.time.clone(),
                    note: None,
                }])
            }
            _ => match f.every.text.trim().parse::<i64>() {
                Ok(n) if n > 0 => schedule::Schedule::Every(n * UNITS[f.unit].1),
                _ => return self.notify("Enter how often, as a whole number.", true),
            },
        };
        let note = Some(f.note.text.trim().to_string()).filter(|n| !n.is_empty());
        let change = Change::Schedule {
            schedule: sched,
            note,
            now,
        };
        if self.update_bot(&slug, change).is_some() {
            self.sched.note = TextEdit::new("");
            self.next_scan = 0.0;
        }
    }

    fn remove_wakeup(&mut self, item: schedule::Item) {
        let Some(slug) = self.selected.clone() else {
            return;
        };
        self.update_bot(&slug, Change::RemoveWakeup(item));
    }

    fn save_instructions(&mut self) {
        let Some(t) = self.instructions.take() else {
            return;
        };
        match self.backend.call::<()>(Request::SaveInstructions {
            text: t.text.clone(),
        }) {
            Ok(()) => self.notify("Saved. Bots follow it from their next run.", false),
            Err(e) => self.notify(format!("Couldn't save: {e:#}"), true),
        }
    }

    fn open_instructions(&mut self) {
        match self.backend.call::<String>(Request::Instructions) {
            Ok(text) => {
                let mut t = TextEdit::new(text);
                t.focused = true;
                self.instructions = Some(t);
            }
            Err(e) => self.notify(format!("{e:#}"), true),
        }
    }

    /// `None` for the global variables.
    fn open_env(&mut self, bot: Option<String>) {
        match self.backend.call::<env::Env>(Request::Env) {
            Ok(e) => self.env_edit = Some(EnvEdit::open(bot, e)),
            Err(e) => self.notify(format!("{e:#}"), true),
        }
    }

    fn add_env(&mut self) {
        let Some(e) = &self.env_edit else { return };
        let name = e.name.text.trim().to_string();
        if !env::valid_name(&name) {
            return self.notify(
                "Names use letters, digits and underscores, and don't start with a digit.",
                true,
            );
        }
        if e.value.text.is_empty() {
            return self.notify("Enter a value.", true);
        }
        let value = Some(e.value.text.clone());
        self.set_env(name, value);
    }

    fn remove_env(&mut self, name: &str) {
        self.set_env(name.to_string(), None);
    }

    fn set_env(&mut self, name: String, value: Option<String>) {
        let Some(e) = &self.env_edit else { return };
        let req = Request::SetEnv {
            bot: e.bot.clone(),
            name,
            value,
        };
        match self.backend.call::<env::Env>(req) {
            Ok(fresh) => {
                if let Some(e) = &mut self.env_edit {
                    e.env = fresh;
                    e.name = TextEdit::new("");
                    e.name.focused = true;
                    e.value = TextEdit::new("");
                }
            }
            Err(err) => self.notify(format!("Couldn't save: {err:#}"), true),
        }
    }

    /// `None` for every bot's servers.
    fn open_mcp(&mut self, bot: Option<String>) {
        let all = match self.backend.call::<mcp::BotMcp>(Request::BotMcp) {
            Ok(m) => m,
            Err(e) => return self.notify(format!("{e:#}"), true),
        };
        let installed = match &bot {
            Some(slug) => match self
                .backend
                .call::<mcp::Servers>(Request::InstalledMcp { slug: slug.clone() })
            {
                Ok(m) => m,
                Err(e) => return self.notify(format!("{e:#}"), true),
            },
            None => mcp::Servers::new(),
        };
        let servers = match &bot {
            Some(slug) => all.bots.get(slug).cloned().unwrap_or_default(),
            None => all.global.clone(),
        };
        let mut e = McpEdit {
            global: if bot.is_some() {
                all.global.keys().cloned().collect()
            } else {
                Vec::new()
            },
            bot,
            servers,
            installed,
            editing: None,
            name: TextEdit::new(""),
            remote: true,
            target: TextEdit::new(""),
            extra: TextEdit::new(""),
        };
        e.set_form(
            mcp::Form {
                remote: true,
                ..Default::default()
            },
            None,
        );
        self.mcp_edit = Some(e);
    }

    /// Adds the form's server, or saves the one being edited.
    fn save_mcp_form(&mut self) {
        let Some(e) = &self.mcp_edit else { return };
        let form = mcp::Form {
            name: e.name.text.clone(),
            remote: e.remote,
            target: e.target.text.clone(),
            extra: e.extra.text.clone(),
        };
        let base = e.editing.as_ref().and_then(|n| e.servers.get(n));
        let (name, server) = match form.server(base) {
            Ok(x) => x,
            Err(err) => return self.notify(format!("{err:#}"), true),
        };
        if e.editing.as_deref() != Some(name.as_str()) && e.servers.contains_key(&name) {
            return self.notify(format!("There's already a server called {name}."), true);
        }
        let mut servers = e.servers.clone();
        if let Some(old) = &e.editing {
            servers.remove(old);
        }
        servers.insert(name, server);
        self.save_mcp(servers);
    }

    fn remove_mcp(&mut self, name: &str) {
        let Some(e) = &self.mcp_edit else { return };
        let mut servers = e.servers.clone();
        servers.remove(name);
        self.save_mcp(servers);
    }

    fn save_mcp(&mut self, servers: mcp::Servers) {
        let Some(e) = &self.mcp_edit else { return };
        let req = Request::SaveBotMcp {
            bot: e.bot.clone(),
            servers: servers.clone(),
        };
        match self.backend.call::<mcp::BotMcp>(req) {
            Ok(_) => {
                if let Some(e) = &mut self.mcp_edit {
                    e.servers = servers;
                    e.set_form(
                        mcp::Form {
                            remote: true,
                            ..Default::default()
                        },
                        None,
                    );
                }
            }
            Err(err) => self.notify(format!("Couldn't save: {err:#}"), true),
        }
    }

    fn open_sandbox(&mut self) {
        let Some(slug) = self.selected.clone() else {
            return;
        };
        let sandbox = self
            .bots
            .get(&slug)
            .map(|b| b.sandbox.clone())
            .unwrap_or_default();
        let mut servers: Vec<(String, Option<String>)> = container::host_mcp()
            .into_iter()
            .filter(|(name, _)| name != "browse")
            .map(|(name, v)| (name, container::mcp_caveat(&v)))
            .collect();
        // Opted-in servers since removed from the config still show, to be turned off.
        for m in &sandbox.mcp {
            if !servers.iter().any(|(n, _)| n == m) {
                servers.push((m.clone(), Some("isn't in your opencode config".into())));
            }
        }
        self.sandbox_edit = Some(SandboxEdit {
            slug,
            mounts: TextEdit::new(sandbox.mounts.join("\n")),
            sandbox,
            servers,
        });
    }

    fn open_peers(&mut self) {
        if let Some(slug) = &self.selected
            && let Some(bot) = self.bots.get(slug)
        {
            self.peers_edit = Some((slug.clone(), bot.peers.clone()));
        }
    }

    fn save_peers(&mut self) {
        if let Some((slug, peers)) = self.peers_edit.clone()
            && self.update_bot(&slug, Change::Peers(peers)).is_some()
        {
            self.peers_edit = None;
        }
    }

    fn open_users(&mut self) {
        let approve = self
            .waiting
            .iter()
            .map(|p| (p.fingerprint.clone(), TextEdit::new("")))
            .collect();
        let mut name = TextEdit::new("");
        name.focused = true;
        self.users_edit = Some(UsersEdit {
            name,
            approve,
            error: None,
        });
    }

    fn add_user(&mut self) {
        let Some(e) = &mut self.users_edit else {
            return;
        };
        let name = e.name.text.trim().to_string();
        if name.is_empty() {
            e.error = Some("Give the user a name.".into());
            return;
        }
        e.error = None;
        let backend = self.backend.clone();
        self.bg(
            move || backend.call::<users::User>(Request::AddUser { name }),
            |s, res, _| {
                let Some(e) = &mut s.users_edit else { return };
                match res {
                    Ok(u) => {
                        if !s.users.iter().any(|x| x.id == u.id) {
                            s.users.push(u);
                        }
                        e.name = TextEdit::new("");
                        e.name.focused = true;
                        e.error = None;
                    }
                    Err(err) => e.error = Some(format!("{err:#}")),
                }
            },
        );
    }

    fn remove_user(&mut self, id: String) {
        let target = id.clone();
        let backend = self.backend.clone();
        self.bg(
            move || backend.call::<()>(Request::RemoveUser { id }),
            move |s, res, _| match res {
                Ok(()) => {
                    s.users.retain(|u| u.id != target);
                    s.access.retain(|_, a| a.owner != target);
                    for a in s.access.values_mut() {
                        a.shared.remove(&target);
                    }
                    if let Some(e) = &mut s.users_edit {
                        e.error = None;
                    }
                }
                Err(err) => {
                    if let Some(e) = &mut s.users_edit {
                        e.error = Some(format!("{err:#}"));
                    }
                }
            },
        );
    }

    fn approve_client(&mut self, fingerprint: String) {
        let Some(e) = &mut self.users_edit else {
            return;
        };
        let name = e
            .approve
            .get(&fingerprint)
            .map(|t| t.text.trim().to_string())
            .unwrap_or_default();
        if name.is_empty() {
            e.error = Some("Type the user's name (a new one, or an existing user's).".into());
            return;
        }
        e.error = None;
        let code = self.waiting_code(&fingerprint);
        let fp = fingerprint.clone();
        let backend = self.backend.clone();
        self.bg(
            move || backend.call::<()>(Request::ApproveClient { code, user: name }),
            move |s, res, _| {
                let Some(e) = &mut s.users_edit else { return };
                match res {
                    Ok(()) => {
                        s.waiting.retain(|p| p.fingerprint != fp);
                        e.approve.remove(&fp);
                        e.error = None;
                        s.notify("Approved the app; it is connected now.", false);
                    }
                    Err(err) => e.error = Some(format!("{err:#}")),
                }
            },
        );
    }

    fn revoke_client(&mut self, fingerprint: String) {
        let backend = self.backend.clone();
        self.bg(
            move || backend.call::<()>(Request::RevokeClient { fingerprint }),
            |s, res, _| {
                if let Err(err) = res
                    && let Some(e) = &mut s.users_edit
                {
                    e.error = Some(format!("{err:#}"));
                }
            },
        );
    }

    fn open_sharing(&mut self) {
        let Some(slug) = self.selected.clone() else {
            return;
        };
        let shared = self
            .access
            .get(&slug)
            .map(|a| a.shared.clone())
            .unwrap_or_default();
        self.sharing_edit = Some(SharingEdit { slug, shared });
    }

    fn toggle_shared(&mut self, id: &str) {
        if let Some(e) = &mut self.sharing_edit
            && !e.shared.remove(id)
        {
            e.shared.insert(id.into());
        }
    }

    fn save_sharing(&mut self) {
        let Some(e) = self.sharing_edit.clone() else {
            return;
        };
        if self
            .update_bot(&e.slug, Change::SharedWith(e.shared.clone()))
            .is_none()
        {
            return;
        }
        let entry = self.access.entry(e.slug.clone()).or_default();
        if entry.owner.is_empty() {
            entry.owner = users::ROOT.into();
        }
        entry.shared = e.shared;
        self.sharing_edit = None;
        self.notify("Saved who this bot is shared with.", false);
    }

    fn save_sandbox(&mut self) {
        let Some(e) = self.sandbox_edit.take() else {
            return;
        };
        let mut sandbox = e.sandbox;
        sandbox.mounts = e
            .mounts
            .text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        if self.update_bot(&e.slug, Change::Sandbox(sandbox)).is_some() {
            self.next_doctor = 0.0;
            self.notify(
                "Saved. The bot's next run uses its new container settings.",
                false,
            );
        }
    }

    fn delete_bot(&mut self, slug: &str) {
        self.confirm = None;
        if let Err(e) = self
            .backend
            .call::<()>(Request::Delete { slug: slug.into() })
        {
            self.notify(format!("{e:#}"), true);
        }
        self.reload_bots();
    }

    /// Asks for files, or a folder, to upload to the selected bot.
    fn pick_upload(&mut self, tx: &mut Tx, folder: bool) {
        let Some(slug) = self.selected.clone() else {
            return;
        };
        let options = rune::FileDialogOptions {
            title: "Upload to the bot".into(),
            ..Default::default()
        };
        if folder {
            tx.open_folder(options, move |s: &mut App, res, _| match res {
                Ok(Some(p)) => s.upload(slug, vec![p]),
                Ok(None) => {}
                Err(e) => s.notify(format!("Couldn't choose a folder: {}", e.0), true),
            });
        } else {
            tx.open_files(options, move |s: &mut App, res, _| match res {
                Ok(Some(paths)) => s.upload(slug, paths),
                Ok(None) => {}
                Err(e) => s.notify(format!("Couldn't choose files: {}", e.0), true),
            });
        }
    }

    /// Copies files and folders into the bot's `files/`, where it lives.
    fn upload(&mut self, slug: String, paths: Vec<std::path::PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.upload_open = false;
        self.busy = true;
        let backend = self.backend.clone();
        self.bg(
            move || {
                let files = api::collect_upload(&paths)?;
                let n = files.len();
                backend.call::<()>(Request::Upload { slug, files })?;
                Ok::<_, anyhow::Error>(n)
            },
            |s, res, _| {
                s.busy = false;
                match res {
                    Ok(n) => {
                        s.reload_files();
                        s.notify(
                            format!(
                                "Uploaded {n} file{} to the bot's files/.",
                                if n == 1 { "" } else { "s" }
                            ),
                            false,
                        );
                    }
                    Err(e) => s.notify(format!("Couldn't upload: {e:#}"), true),
                }
            },
        );
    }

    /// Shows the server browser's state, telling the user when a bot starts waiting on them.
    fn set_server_browser(&mut self, info: Option<crate::browser::Info>) {
        if let Some(i) = &info {
            let new: Vec<&crate::browser::Handoff> = i
                .handoffs
                .iter()
                .filter(|h| !self.seen_handoffs.contains(&h.tab))
                .collect();
            if let Some(h) = new.first() {
                let what = if h.title.is_empty() { &h.url } else { &h.title };
                let msg = format!("A bot needs you in the server browser: {what}");
                notify_desktop(&msg);
                self.notify(
                    format!("{msg}. Open it from Server browser in the sidebar."),
                    false,
                );
            }
            self.seen_handoffs = i.handoffs.iter().map(|h| h.tab).collect();
        }
        self.server_browser = info;
    }

    /// Opens the server browser's viewer in the user's browser.
    fn open_server_browser(&mut self) {
        let Backend::Remote(server) = &self.backend else {
            return;
        };
        let backend = self.backend.clone();
        let addr = server.addr.clone();
        self.bg(
            move || backend.call::<String>(Request::BrowserViewToken),
            move |s, res, tx| match res {
                Ok(token) => {
                    if let Err(e) = tx.open_url(&crate::view::url(&addr, &token)) {
                        s.notify(format!("Couldn't open the server browser: {e:?}"), true);
                    }
                }
                Err(e) => s.notify(format!("Couldn't reach the server browser: {e:#}"), true),
            },
        );
    }

    fn open_connect(&mut self) {
        let addr = match &self.backend {
            Backend::Remote(s) => s.addr.clone(),
            Backend::Local => String::new(),
        };
        let mut addr = TextEdit::new(addr);
        addr.focused = true;
        self.connect = Some(ConnectEdit {
            addr,
            pinned: None,
            code: None,
            busy: false,
            error: None,
        });
    }

    /// Asks the server in the dialog to pair, or whether it has approved this app yet.
    fn try_connect(&mut self) {
        let Some(c) = &mut self.connect else { return };
        if c.busy {
            return;
        }
        let addr = c.addr.text.trim();
        if addr.is_empty() {
            c.error = Some("Enter the server's address.".into());
            return;
        }
        let addr = remote::normalize_addr(addr);
        // A different address starts over.
        if c.pinned.as_ref().is_some_and(|p| p.addr != addr) {
            c.pinned = None;
            c.code = None;
        }
        // A new address for the server this app is paired with keeps its key: the address
        // may change (a tunnel, a new IP), the server may not.
        let known = self
            .store
            .remote
            .as_ref()
            .and_then(|r| r.fingerprint.clone());
        let server = c.pinned.clone().unwrap_or(Server {
            addr,
            fingerprint: known,
        });
        c.busy = true;
        c.error = None;
        self.bg(
            move || server.pair(),
            |s, res, tx| {
                let Some(c) = &mut s.connect else { return };
                c.busy = false;
                match res {
                    Ok((pinned, Some(code))) => {
                        c.pinned = Some(pinned);
                        c.code = Some(code);
                        s.next_pair = tx.clock() + 2.0;
                        tx.wake_after(Duration::from_secs(2));
                    }
                    Ok((pinned, None)) => s.connected(pinned),
                    Err(e) => c.error = Some(format!("{e:#}")),
                }
            },
        );
    }

    /// Paired: bots are the server's from now on. Offers to move this computer's bots there.
    fn connected(&mut self, server: Server) {
        self.connect = None;
        self.store.remote = Some(server.clone());
        self.save();
        let addr = server.addr.clone();
        self.switch_backend(Backend::Remote(server));
        self.notify(format!("Connected to {addr}."), false);
        let local: Vec<String> = bots::list().into_keys().collect();
        if !local.is_empty() {
            self.confirm = Some(Confirm::MoveBots(local));
        }
    }

    fn disconnect(&mut self) {
        self.connect = None;
        schedule::set_rule_clock(None);
        self.store.remote = None;
        self.save();
        self.switch_backend(Backend::Local);
        self.notify("Bots run on this computer again.", false);
    }

    fn switch_backend(&mut self, backend: Backend) {
        self.default_model = match &backend {
            Backend::Local => self.store.model.clone(),
            Backend::Remote(_) => None,
        };
        self.backend = backend;
        self.me = None;
        self.status_seen = false;
        self.users.clear();
        self.waiting.clear();
        self.clients.clear();
        self.access.clear();
        self.seen_waiting.clear();
        self.users_edit = None;
        self.sharing_edit = None;
        self.bots.clear();
        self.selected = None;
        self.files.clear();
        self.file = None;
        self.file_edit = None;
        self.apps.clear();
        self.run = None;
        self.containers.clear();
        self.active.clear();
        self.chats.clear();
        self.pending.clear();
        self.progress.clear();
        self.server_starting.clear();
        self.server_browser = None;
        self.server_error = None;
        self.issues.clear();
        self.models.clear();
        self.next_models = 0.0;
        self.next_scan = 0.0;
        self.next_doctor = 0.0;
        self.next_context_push = 0.0;
        self.wake();
    }

    /// Sends the server what its bots take from this computer (see `context`). Only the root
    /// user's app does: its opencode setup is what every bot on the server uses.
    fn push_context(&mut self) {
        if !self.backend.is_remote() || !self.status_seen || !self.is_root() {
            return;
        }
        let backend = self.backend.clone();
        self.bg(
            move || {
                backend.call::<()>(Request::SyncContext {
                    context: crate::context::gather(),
                })
            },
            |s, res, _| {
                if let Err(e) = res {
                    s.notify(
                        format!("Couldn't send your opencode config to the server: {e:#}"),
                        true,
                    );
                }
            },
        );
    }

    /// Copies local bots to the server, removing each here once the server has it.
    fn move_bots(&mut self, slugs: Vec<String>) {
        self.confirm = None;
        self.moving = true;
        let backend = self.backend.clone();
        self.bg(
            move || {
                let mut moved = 0;
                let mut failed = Vec::new();
                for slug in slugs {
                    let res = api::export(&slug)
                        .and_then(|req| backend.call::<()>(req))
                        .and_then(|_| bots::delete(&slug));
                    match res {
                        Ok(()) => moved += 1,
                        Err(e) => failed.push(format!("{slug}: {e:#}")),
                    }
                }
                (moved, failed)
            },
            |s, (moved, failed), _| {
                s.moving = false;
                s.reload_bots();
                if failed.is_empty() {
                    s.notify(format!("Moved {moved} bot(s) to the server."), false);
                } else {
                    s.notify(
                        format!("Moved {moved}; couldn't move:\n{}", failed.join("\n")),
                        true,
                    );
                }
            },
        );
    }

    fn check_for_update(&mut self) {
        self.bg(update::latest_release, |s, res, _| {
            let Ok(tag) = res else { return };
            let newer = update::is_newer(&tag, update::current());
            let skipped = s.store.skipped_version.as_deref() == Some(tag.as_str());
            s.update = (newer && !skipped).then_some(tag);
        });
    }

    fn run_update(&mut self) {
        let Some(tag) = self.update.clone() else {
            return;
        };
        self.updating = true;
        self.bg(
            move || update::update_self(&tag).and_then(|_| update::relaunch()),
            |s, res, tx| {
                s.updating = false;
                match res {
                    Ok(()) => tx.quit(),
                    Err(e) => {
                        s.confirm = None;
                        s.notify(format!("Update failed: {e:#}"), true);
                    }
                }
            },
        );
    }

    fn install_app(&mut self) {
        self.confirm = None;
        self.bg(appbundle::install, |s, res, _| match res {
            Ok(app) => s.notify(
                format!(
                    "Added {}. Open dumBot from Spotlight or Launchpad.",
                    app.display()
                ),
                false,
            ),
            Err(e) => s.notify(format!("Couldn't add dumbot.app: {e:#}"), true),
        });
    }
}

fn setup(s: &mut App, waker: Waker) {
    s.waker = Some(waker);
    if rune::tooling::headless_run().is_some() {
        return;
    }
    if appbundle::supported()
        && !appbundle::launched_from_app()
        && !appbundle::installed()
        && !s.store.skip_app_prompt
    {
        s.confirm = Some(Confirm::InstallApp);
    }
    s.reload_bots();
    if let Some(slug) = s.bots.keys().next().cloned() {
        s.select(&slug);
    }
}

fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    s.clock = now;
    while let Ok(job) = s.jobs.1.try_recv() {
        job(s, tx);
        changed = true;
    }
    let live = rune::tooling::headless_run().is_none();
    if live && s.models.is_empty() && !s.models_loading && now >= s.next_models {
        s.load_models();
    }
    if live && s.backend.is_remote() && s.status_seen && s.is_root() && now >= s.next_context_push {
        s.next_context_push = now + CONTEXT_PUSH_SECS;
        s.push_context();
    }
    if s.connect
        .as_ref()
        .is_some_and(|c| c.code.is_some() && !c.busy)
        && now >= s.next_pair
    {
        s.try_connect();
    }
    if live && now >= s.next_doctor && !s.issues_inflight {
        s.next_doctor = now + DOCTOR_SECS;
        s.issues_inflight = true;
        let backend = s.backend.clone();
        s.bg(
            move || backend.call::<Vec<container::Issue>>(Request::Doctor),
            |s, res, _| {
                s.issues_inflight = false;
                s.issues = res.unwrap_or_else(|e| {
                    vec![container::Issue {
                        bot: None,
                        problem: format!("Can't reach the dumBot server: {e:#}"),
                        fix: "Check that it's running (`systemctl --user status dumbot` there) \
                              and reachable, or choose Server… to run bots on this computer."
                            .into(),
                        warning: false,
                    }]
                });
            },
        );
    }
    // A start's steps show live elapsed times.
    if !s.starting.is_empty() {
        tx.wake_after(Duration::from_millis(200));
        changed = true;
    }
    // Every few seconds: re-read bots, see which runs are working, and wake the due ones.
    if live && now >= s.next_scan {
        s.next_scan = now + SCAN_SECS;
        tx.wake_after(Duration::from_secs_f64(SCAN_SECS));
        if !s.backend.is_remote() {
            // Move bots' outbox messages into their targets' inboxes before re-reading, so
            // a told bot's wake-up is seen this pass.
            if let Err(e) = crate::messages::deliver() {
                s.notify(format!("Couldn't deliver bots' messages: {e:#}"), true);
            }
            s.reload_bots();
        }
        changed = true;
        if !s.active_inflight {
            s.active_inflight = true;
            let backend = s.backend.clone();
            let asked = backend.clone();
            s.bg(
                move || backend.call::<api::Status>(Request::Status),
                move |s, res, tx| {
                    s.active_inflight = false;
                    if s.backend != asked {
                        return;
                    }
                    let st = match res {
                        Ok(st) => st,
                        Err(e) => {
                            s.server_error = Some(format!("{e:#}"));
                            return;
                        }
                    };
                    s.server_error = None;
                    let rule_clock = st.rule_clock();
                    s.me = st.me;
                    s.status_seen = true;
                    s.users = st.users;
                    s.access = st.access;
                    let new_waiting: Vec<String> = st
                        .pending
                        .iter()
                        .filter(|p| !s.seen_waiting.contains(&p.fingerprint))
                        .map(|p| p.fingerprint.clone())
                        .collect();
                    if !new_waiting.is_empty() {
                        s.seen_waiting.extend(new_waiting);
                        let msg = "An app is asking to pair with this server";
                        notify_desktop(&format!("{msg}. Approve it from Users in the app."));
                        s.notify(
                            format!("{msg}. Open Users in the sidebar to approve it."),
                            false,
                        );
                    }
                    s.waiting = st.pending;
                    if s.backend.is_remote() {
                        schedule::set_rule_clock(Some(rule_clock));
                    }
                    s.clients = st.clients;
                    if let Some(e) = &mut s.users_edit {
                        for p in &s.waiting {
                            e.approve
                                .entry(p.fingerprint.clone())
                                .or_insert_with(|| TextEdit::new(""));
                        }
                        e.approve
                            .retain(|fp, _| s.waiting.iter().any(|p| &p.fingerprint == fp));
                    }
                    s.containers = st.states;
                    s.active = st.active;
                    if s.backend.is_remote() {
                        // The server wakes its bots and pauses its containers itself.
                        s.apply_bots(st.bots);
                        s.server_starting = st.starting;
                        s.default_model = st.default_model;
                        s.set_server_browser(st.browser);
                        if s.selected.is_none()
                            && let Some(slug) = s.bots.keys().next().cloned()
                        {
                            s.select(&slug);
                        }
                    } else {
                        s.wake_due();
                        s.pause_idle(tx.clock());
                    }
                },
            );
        }
    }
    if live && now >= s.next_update_check {
        s.next_update_check = now + update::CHECK_EVERY_SECS;
        tx.wake_after(Duration::from_secs_f64(update::CHECK_EVERY_SECS));
        s.check_for_update();
    }
    if s.toast.is_some() {
        match s.toast_until {
            // Errors stay until dismissed, so they can be read and copied.
            None if s.toast.as_ref().is_some_and(|t| t.1) => {}
            None => {
                let secs = 4.0;
                s.toast_until = Some(now + secs);
                tx.wake_after(Duration::from_secs_f64(secs));
            }
            Some(t) if now >= t => {
                s.toast = None;
                s.toast_until = None;
                changed = true;
            }
            _ => {}
        }
    }
    // Follow the shown run: quickly while it works, slowly otherwise.
    if let (Some(slug), Some(id)) = (s.selected.clone(), s.session_id())
        && !s.chat_inflight
        && now >= s.next_chat_poll
        && !s.starting.contains(&slug)
    {
        s.chat_inflight = true;
        let id2 = id.clone();
        let backend = s.backend.clone();
        s.bg(
            move || backend.call::<Snapshot>(Request::Snapshot { slug, session: id2 }),
            move |s, res, tx| {
                s.chat_inflight = false;
                let running = match res {
                    Ok(snap) => {
                        s.chat_error = None;
                        let running = snap.running;
                        // Messages the run took leave the queue; the rest keep waiting.
                        if let Some(q) = s.pending.get_mut(&id) {
                            q.retain(|m| !m.landed(&snap));
                            if q.is_empty() {
                                s.pending.remove(&id);
                            }
                        }
                        if s.chats.get(&id) != Some(&snap) {
                            s.chats.insert(id, snap);
                            s.reload_files();
                        }
                        running
                    }
                    Err(e) => {
                        s.chat_error = Some((id, format!("{e:#}")));
                        false
                    }
                };
                let wait = if running { 0.8 } else { 5.0 };
                s.next_chat_poll = tx.clock() + wait;
                tx.wake_after(Duration::from_secs_f64(wait));
            },
        );
    }
    changed
}

fn on_key(s: &mut App, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if shell::is_sidebar_toggle(ev) {
        s.sidebar.toggle();
        return true;
    }
    if ev.is_command('i') {
        s.inspector.toggle();
        return true;
    }
    if ev.is_command('n') {
        s.new_bot = Some(new_bot_edits());
        return true;
    }
    if ev.is_command('s') && s.file_edit.is_some() {
        s.save_file();
        return true;
    }
    false
}

fn new_bot_edits() -> (TextEdit, TextEdit) {
    let mut name = TextEdit::new("");
    name.focused = true;
    (name, TextEdit::new(""))
}

// ---------------------------------------------------------------------------------------- view

fn view(s: &App, cx: &mut Cx<App>) -> El {
    let k = rune_theme_opencode::kit(cx.system_dark()).clone();
    let mut layer = Vec::new();
    let title = s.bot().map_or("dumBot".to_string(), |b| b.name.clone());
    let toolbar = Toolbar::new()
        .leading(
            text(title)
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .truncate(),
        )
        .trailing(toolbar_actions(s, &k, &mut layer));
    let split = SplitView::new(main_pane(s, &k, &mut layer))
        .sidebar(
            &s.sidebar,
            |s: &mut App| &mut s.sidebar,
            sidebar(s, &k, &mut layer),
        )
        .inspector(
            &s.inspector,
            |s: &mut App| &mut s.inspector,
            agent_panel(s, &k, &mut layer),
        )
        .toolbar(toolbar)
        .titlebar_inset(cx.titlebar_inset())
        .frame_inset(8.0)
        .toolbar_in_panel()
        .sidebar_toggle(SidebarToggle::new().in_header())
        .reduced_motion(cx.is_reduced_motion())
        .build(&k);
    dialogs(s, &k, &mut layer);
    let mut root = col().w_full().h_full().child(split);
    if let Some((msg, err)) = &s.toast {
        root = root.child(toast(&k, msg, *err));
    }
    rune_kit::root(root, layer)
}

fn toast(k: &Kit, msg: &str, error: bool) -> El {
    let c = if error { &k.c.danger } else { &k.c.success };
    let card = row()
        .key("toast")
        .max_w(420.0)
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .radius(8.0)
        .fill(k.c.layer_01)
        .border(1.0, c.border)
        .child(el().size(8.0, 8.0).radius(4.0).fill(c.icon))
        .child(
            text(msg.to_string())
                .font(k.ty.ui)
                .color(k.c.text_base)
                .wrap()
                .selectable(true)
                .shrink(),
        );
    let card = if error {
        let m = msg.to_string();
        card.max_w(560.0).child(copy_button(k, m)).child(
            small("Dismiss", ButtonVariant::GhostFaint)
                .on_press(|s: &mut App| s.toast = None)
                .build(k),
        )
    } else {
        card.on_press(|s: &mut App| s.toast = None)
    }
    .pin(Some(16.0), None, None, Some(16.0));
    k.elevate(card, &k.elevation.overlay)
}

/// Copies `text` to the clipboard.
fn copy_button(k: &Kit, text: String) -> El {
    small("Copy", ButtonVariant::Ghost)
        .on_press_tx(move |_: &mut App, tx| tx.copy(text.clone()))
        .build(k)
}

fn text(content: impl Into<String>) -> El {
    rune::text(content)
        .selectable(true)
        .selection_style(rune::SelectionStyle::chromium())
}

fn small(label: &str, v: ButtonVariant) -> Button {
    Button::new(label)
        .variant(v)
        .control_size(ControlSize::Small)
}

fn toolbar_actions(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut r = row().gap(6.0).items_center();
    if s.busy || !s.starting.is_empty() {
        r = r.child(Spinner::new().build(k));
    }
    if let Some(bot) = s.bot() {
        let running = s.is_running(bot) || s.selected.as_ref().is_some_and(|x| s.is_starting(x));
        r = r
            .child(
                small("Run now", ButtonVariant::Contrast)
                    .disabled(running)
                    .on_press(|s: &mut App| s.prompt_run())
                    .build(k),
            )
            .child(bot_menu(s, k, layer));
    }
    let open = s.inspector.is_open();
    r.child(
        IconButton::new(&shell::INSPECTOR)
            .variant(IconButtonVariant::GhostMuted)
            .expanded(open)
            .label(if open { "Hide panel" } else { "Show panel" })
            .shortcut("⌘I")
            .on_press(|s: &mut App| s.inspector.toggle())
            .build(k)
            .key("inspector-toggle"),
    )
}

/// On a server: the server browser, which bots use and you open for sign-ins and handoffs.
fn server_browser_row(s: &App, k: &Kit) -> El {
    let Some(b) = &s.server_browser else {
        return el();
    };
    let subtitle = match (b.handoffs.first(), &b.problem) {
        (Some(h), _) => format!(
            "A bot needs you: {}",
            if h.title.is_empty() { &h.url } else { &h.title }
        ),
        (None, Some(p)) => p.clone(),
        (None, None) => "Open it to sign in to sites for your bots".into(),
    };
    let mut row = SidebarRow::new(if b.handoffs.is_empty() {
        "Server browser".to_string()
    } else {
        format!("Server browser ({} waiting)", b.handoffs.len())
    })
    .subtitle(subtitle)
    .height(44.0);
    if !b.handoffs.is_empty() {
        row = row.icon(&rune_kit::glyphs::SPARKLE);
    }
    row.on_select(|s: &mut App, _: &mut Tx| s.open_server_browser())
        .build(k)
        .key("server-browser")
}

/// A system notification, for when the app is in the background (macOS).
fn notify_desktop(msg: &str) {
    if cfg!(target_os = "macos") {
        let script = format!(
            "display notification \"{}\" with title \"dumBot\"",
            msg.replace('\\', "").replace('"', "'")
        );
        let _ = std::process::Command::new("osascript")
            .args(["-e", &script])
            .spawn();
    }
}

/// The bot's ••• menu: settings and uploads.
fn bot_menu(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let trigger = small("•••", ButtonVariant::Ghost)
        .on_press(|s: &mut App| s.bot_menu = !s.bot_menu)
        .build(k)
        .key("bot-menu-trigger");
    let item = |label: &str, f: fn(&mut App)| {
        MenuItem::new(label).on_select(move |s: &mut App| {
            s.bot_menu = false;
            f(s);
        })
    };
    let mut menu = Menu::new("bot-menu")
        .trigger(trigger)
        .open(s.bot_menu)
        .on_close(|s: &mut App| s.bot_menu = false)
        .placement(rune_kit::Placement::BottomEnd)
        .min_width(200.0)
        .item(item("Rename…", |s| s.open_rename()))
        .item(item("Schedule", |s| s.tab = Tab::Schedule))
        .item(item("Environment…", |s| s.open_env(s.selected.clone())))
        .item(item("MCP…", |s| s.open_mcp(s.selected.clone())))
        .item(item("Bot messaging…", |s| s.open_peers()));
    if s.selected.as_deref().is_some_and(|slug| s.can_manage(slug)) {
        menu = menu.item(item("Sharing…", |s| s.open_sharing()));
    }
    if s.is_root() {
        menu = menu.item(item("Container…", |s| s.open_sandbox()));
    }
    menu.separator()
        .item(item("Upload…", |s| s.upload_open = true))
        .build(k, layer)
}

fn model_picker(s: &App, k: &Kit, layer: &mut Vec<El>, bot: Option<&Bot>) -> El {
    let (key, label, default, configured) = match bot {
        Some(bot) => ("bot-model", "Model", "Default model", bot.model.as_ref()),
        None => (
            "default-model",
            "Default model",
            "opencode default",
            s.default_model.as_ref(),
        ),
    };
    let current = configured.map_or(String::new(), ModelRef::key);
    let disabled = s.models.is_empty();
    let selected = s.models.iter().find(|o| o.id == current);
    let value = configured
        .map(|model| selected.map_or(model.id.as_str(), |o| o.label.as_str()))
        .or((!disabled).then_some(default));
    let provider = configured
        .or(s.default_model.as_ref())
        .map(|model| model.provider.as_str())
        .unwrap_or_default();
    let trigger = Select::new::<&str>(format!("{key}-value"), &[])
        .label(label)
        .current(value)
        .placeholder(if disabled && bot.is_none() {
            "Loading models…"
        } else {
            default
        })
        .appearance(SelectAppearance::Field)
        .width(240.0)
        .disabled(disabled)
        .trigger(k)
        .description(provider);

    let mut options = vec![ComboboxOption::new("", default)];
    options.extend(s.models.iter().cloned().map(|mut option| {
        // Give the provider the first slot when the window is too narrow for both labels.
        if !option.detail.is_empty() {
            std::mem::swap(&mut option.label, &mut option.detail);
        }
        option
    }));
    // Estimate space for the longest row, including its padding and selection mark.
    // Rune fits the popover to the window when less space is available.
    let width = options.iter().fold(280.0_f32, |width, option| {
        width
            .max((option.label.chars().count() + option.detail.chars().count()) as f32 * 8.0 + 56.0)
    });
    let combo = if bot.is_some() {
        Combobox::new(key, &s.model_combo, &options, |s: &mut App| {
            &mut s.model_combo
        })
        .max_height(320.0)
        .on_choose(|s, id, _| s.choose_bot_model(id))
    } else {
        Combobox::new(key, &s.default_combo, &options, |s: &mut App| {
            &mut s.default_combo
        })
        .max_height(360.0)
        .on_choose(|s, id, _| s.choose_default_model(id))
    };
    let field = combo
        .label(label)
        .current((configured.is_none() || selected.is_some()).then_some(current.as_str()))
        .search_placeholder("Search models")
        .trigger(trigger)
        .width(width)
        .placement(rune_kit::Placement::TopStart)
        .disabled(disabled)
        .build(k, layer);
    let mut picker = col().w(240.0).gap(2.0).child(field);
    if !provider.is_empty() {
        picker = picker.child(
            text(provider)
                .w_full()
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap()
                .a11y_hidden(),
        );
    }
    picker
}

fn sidebar(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let now = bots::now();
    let mut rows = Vec::new();
    for (slug, bot) in &s.bots {
        let status = if s.starting.contains(slug) {
            match s.progress.get(slug).and_then(|p| p.steps.last()) {
                Some((step, at)) => format!("{step}… {}", secs(s.clock - at)),
                None => "Starting…".to_string(),
            }
        } else if let Some(step) = s.server_starting.get(slug) {
            format!("{step}…")
        } else if s.is_running(bot) {
            "Running…".to_string()
        } else {
            schedule::next_line(bot, now)
        };
        let open = slug.clone();
        rows.push(
            SidebarRow::new(bot.name.clone())
                .subtitle(status)
                .height(44.0)
                .selected(s.selected.as_ref() == Some(slug))
                .on_select(move |s: &mut App, _| s.select(&open))
                .build(k)
                .key(format!("bot/{slug}")),
        );
    }
    let mut sb = Sidebar::new()
        .label("Bots")
        .header(
            SidebarRow::new("New bot")
                .icon(&rune_kit::glyphs::SPARKLE)
                .height(32.0)
                .on_select(|s: &mut App, _| s.new_bot = Some(new_bot_edits()))
                .build(k)
                .key("new-bot"),
        )
        .section(
            SidebarSection::new("Bots")
                .key("bots")
                .count(s.bots.len())
                .rows(rows),
        );
    let mut footer = col().w_full();
    if !s.issues.is_empty() {
        let problems = s.issues.iter().filter(|i| !i.warning).count();
        let label = match (problems, s.issues.len() - problems) {
            (0, w) => format!("{w} warning{}", if w == 1 { "" } else { "s" }),
            (p, _) => format!("{p} problem{} running bots", if p == 1 { "" } else { "s" }),
        };
        footer = footer.child(
            SidebarRow::new(label)
                .icon(&rune_kit::glyphs::SPARKLE)
                .height(36.0)
                .on_select(|s: &mut App, _| s.show_issues = true)
                .build(k)
                .key("issues"),
        );
    }
    if let (Some(tag), false) = (&s.update, s.update_hidden) {
        footer = footer.child(
            SidebarRow::new(format!("Update available: {tag}"))
                .icon(&rune_kit::glyphs::SPARKLE)
                .height(36.0)
                .on_select(|s: &mut App, _| s.confirm = Some(Confirm::Update))
                .build(k)
                .key("update-available"),
        );
    }
    if s.is_root() {
        let model = model_picker(s, k, layer, None);
        footer = footer.child(
            col()
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(6.0)
                .child(
                    text("Default model")
                        .font(k.ty.small_medium)
                        .color(k.c.text_muted),
                )
                .child(model),
        );
        footer = footer.child(
            SidebarRow::new("Instructions")
                .height(32.0)
                .on_select(|s: &mut App, _| s.open_instructions())
                .build(k)
                .key("instructions"),
        );
        footer = footer.child(
            SidebarRow::new("Environment variables")
                .height(32.0)
                .on_select(|s: &mut App, _| s.open_env(None))
                .build(k)
                .key("environment"),
        );
    }
    footer = footer.child(server_browser_row(s, k));
    if s.is_root() {
        footer = footer.child(
            SidebarRow::new("MCP")
                .height(32.0)
                .on_select(|s: &mut App, _| s.open_mcp(None))
                .build(k)
                .key("bot-mcp"),
        );
    }
    if s.backend.is_remote() && s.is_root() {
        let subtitle = if s.waiting.is_empty() {
            "Users and paired apps".to_string()
        } else {
            format!("{} waiting to pair", s.waiting.len())
        };
        footer = footer.child(
            SidebarRow::new("Users")
                .subtitle(subtitle)
                .height(44.0)
                .on_select(|s: &mut App, _| s.open_users())
                .build(k)
                .key("users"),
        );
    }
    footer = footer.child(
        SidebarRow::new(match (&s.backend, &s.server_error) {
            (Backend::Local, _) => "Bots run on this computer".to_string(),
            (Backend::Remote(r), None) => format!("Bots run on {}", r.addr),
            (Backend::Remote(r), Some(_)) => format!("Can't reach {}", r.addr),
        })
        .subtitle("Server…")
        .height(44.0)
        .on_select(|s: &mut App, _| s.open_connect())
        .build(k)
        .key("server"),
    );
    sb = sb.footer(footer);
    sb.build(k)
}

fn main_pane(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let (Some(slug), Some(bot)) = (s.selected.clone(), s.bot()) else {
        let msg = if s.bots.is_empty() {
            "Create a bot to get started (⌘N). Describe what it's for; it writes its own instructions and decides when to run. With opencode Browse (opencode.ai/product/browse) set up, bots can use your browser, logged in as you: most useful bots need it."
        } else {
            "Pick a bot."
        };
        return col().w_full().h_full().center().padding(24.0).child(
            text(msg)
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .wrap()
                .max_w(460.0),
        );
    };
    let now = bots::now();
    let mut head = col().w_full().px(16.0).py(12.0).gap(4.0).child(
        text(schedule::describe(bot, now))
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
            .wrap(),
    );
    let model = bot.model.as_ref().map_or_else(
        || {
            format!(
                "default ({})",
                s.default_model
                    .as_ref()
                    .map_or("opencode default".into(), |m| s.model_name(m))
            )
        },
        |m| s.model_name(m),
    );
    let owner = if s.backend.is_remote() {
        let id = s
            .access
            .get(&slug)
            .map_or(users::ROOT, |a| a.owner.as_str());
        format!(" · owner: {}", s.user_name(id))
    } else {
        String::new()
    };
    head = head.child(
        text(format!(
            "{} · model: {model} · {} runs{owner}",
            match &s.backend {
                Backend::Local => bots::dir(&slug).display().to_string(),
                Backend::Remote(r) => format!("on {}", r.addr),
            },
            bot.runs.len()
        ))
        .font(k.ty.small)
        .color(k.c.text_faint)
        .truncate(),
    );

    let mut items = col().w_full().gap(2.0);
    for (path, _) in &s.files {
        let selected = s.file.as_ref() == Some(path);
        let p = path.clone();
        items = items.child(
            row()
                .w_full()
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .fill(if selected {
                    k.c.bg_accent
                } else {
                    k.c.layer_01.alpha(0.0)
                })
                .cursor(rune::Cursor::Pointer)
                .child(
                    text(path.clone())
                        .font(if selected {
                            k.ty.small_medium
                        } else {
                            k.ty.small
                        })
                        .color(k.c.text_base)
                        .truncate(),
                )
                .on_press(move |s: &mut App| {
                    if s.file.as_ref() != Some(&p) {
                        s.file = Some(p.clone());
                        s.file_edit = None;
                    }
                })
                .key(format!("file/{path}")),
        );
    }
    let list = col()
        .w(220.0)
        .h_full()
        .border_sides([0.0, 1.0, 0.0, 0.0], k.c.border_muted)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(items.padding(8.0));
    let editing = s
        .file_edit
        .as_ref()
        .filter(|e| Some(&e.slug) == s.selected.as_ref() && Some(&e.path) == s.file.as_ref());
    let body = s
        .file
        .as_ref()
        .and_then(|f| s.files.iter().find(|x| &x.0 == f))
        .map_or(String::new(), |f| f.1.clone());
    let mut viewer = col().grow(1.0).h_full().min_w(0.0).min_h(0.0);
    if let Some(path) = &s.file {
        let mut bar = row()
            .w_full()
            .px(20.0)
            .py(8.0)
            .gap(8.0)
            .items_center()
            .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_muted)
            .child(
                text(path.clone())
                    .font(k.ty.small_medium)
                    .color(k.c.text_muted)
                    .truncate(),
            );
        if editing.is_some_and(FileEdit::dirty) {
            bar = bar.child(text("· unsaved").font(k.ty.small).color(k.c.text_faint));
        }
        bar = bar.child(row().grow(1.0));
        if let Some(fe) = editing {
            bar = bar
                .child(
                    small("Cancel", ButtonVariant::Ghost)
                        .disabled(fe.saving)
                        .on_press(|s: &mut App| s.cancel_file_edit())
                        .build(k),
                )
                .child(
                    small(
                        if fe.saving { "Saving…" } else { "Save" },
                        ButtonVariant::Contrast,
                    )
                    .disabled(fe.saving)
                    .on_press(|s: &mut App| s.save_file())
                    .build(k),
                );
        } else if bots::is_editable(path) {
            let p = path.clone();
            bar = bar.child(
                small("Edit", ButtonVariant::Outline)
                    .on_press(move |s: &mut App| s.edit_file(p.clone()))
                    .build(k),
            );
        }
        viewer = viewer.child(bar);
    }
    let content = if let Some(fe) = editing {
        col().w_full().padding(16.0).child(
            TextArea::new(&fe.edit)
                .plain()
                .width(None)
                .rows(24)
                .line_home_end(true)
                .disabled(fe.saving)
                .on_edit(|s: &mut App| &mut s.file_edit.as_mut().expect("editing file").edit)
                .build(k),
        )
    } else {
        col().w_full().padding(20.0).child(
            Markdown::new(body)
                .selectable(true)
                .on_link_tx(|_s: &mut App, url, tx| {
                    let _ = tx.open_url(url);
                })
                .build(k),
        )
    };
    let viewer = viewer.child(
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(content),
    );
    let drop_slug = slug.clone();
    let deletable = s.can_manage(&slug);
    let delete = small("Delete bot", ButtonVariant::GhostFaint)
        .on_press(move |s: &mut App| s.confirm = Some(Confirm::Delete(slug.clone())))
        .build(k);
    let mut actions = row().padding(12.0);
    if deletable {
        actions = actions.child(delete);
    }
    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(
            row()
                .w_full()
                .items_start()
                .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_muted)
                .child(head.grow(1.0).min_w(0.0))
                .child(actions),
        )
        .child(
            row()
                .w_full()
                .px(16.0)
                .py(8.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_muted)
                .child(
                    SegmentedControl::new(
                        &[
                            "Files".to_string(),
                            format!("Schedule ({})", schedule::items(bot).len()),
                            "Apps".to_string(),
                        ],
                        Some(match s.tab {
                            Tab::Files => 0,
                            Tab::Schedule => 1,
                            Tab::Apps => 2,
                        }),
                    )
                    .width(Some(340.0))
                    .on_pick(|s: &mut App, i, _: &mut Tx| {
                        s.tab = match i {
                            0 => Tab::Files,
                            1 => Tab::Schedule,
                            _ => Tab::Apps,
                        }
                    })
                    .build(k),
                ),
        )
        .on_drop_files(
            move |s: &mut App, paths: &[std::path::PathBuf], _: &mut Tx| {
                s.upload(drop_slug.clone(), paths.to_vec())
            },
        )
        .child(match s.tab {
            Tab::Files => row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(list)
                .child(viewer),
            Tab::Schedule => schedule_pane(s, k, layer, bot),
            Tab::Apps => apps_pane(s, k),
        })
}

/// The bot's published apps, with links to open them.
fn apps_pane(s: &App, k: &Kit) -> El {
    let heading = |t: &str| {
        text(t.to_string())
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
    };
    let mut list = col().w_full().gap(8.0);
    if s.apps.is_empty() {
        list = list.child(
            text("No apps yet. The bot publishes pages and apps with `dumbot publish`.")
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .wrap(),
        );
    }
    for (i, app) in s.apps.iter().enumerate() {
        let path = format!("artifacts/{}", app.path);
        let title = if app.title.is_empty() {
            path.clone()
        } else {
            app.title.clone()
        };
        let mut info = col()
            .grow(1.0)
            .min_w(0.0)
            .gap(2.0)
            .child(text(title).font(k.ty.ui_medium).color(k.c.text_base).wrap());
        if !app.title.is_empty() {
            info = info.child(text(path).font(k.ty.small).color(k.c.text_faint).wrap());
        }
        let url = app.url.clone();
        list = list.child(
            row()
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(12.0)
                .items_center()
                .radius(8.0)
                .fill(k.c.layer_01)
                .child(info)
                .child(
                    small("Open", ButtonVariant::Outline)
                        .on_press_tx(move |_: &mut App, tx| {
                            let _ = tx.open_url(&url);
                        })
                        .build(k),
                )
                .key(format!("app/{i}")),
        );
    }
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .w_full()
                .max_w(720.0)
                .padding(20.0)
                .gap(16.0)
                .child(heading("Apps"))
                .child(
                    text("Pages and apps the bot publishes, ready to open in your browser.")
                        .font(k.ty.small)
                        .color(k.c.text_faint)
                        .wrap(),
                )
                .child(list),
        )
}

/// The bot's wake-ups, one item each, and the form to add one.
fn schedule_pane(s: &App, k: &Kit, layer: &mut Vec<El>, bot: &Bot) -> El {
    let now = bots::now();
    let heading = |t: &str| {
        text(t.to_string())
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
    };
    let card = || {
        col()
            .w_full()
            .padding(12.0)
            .gap(6.0)
            .radius(8.0)
            .border(1.0, k.c.border_muted)
    };

    let mut list = col().w_full().gap(8.0);
    let items = schedule::items(bot);
    if items.is_empty() {
        list = list.child(
            text("No wake-ups. The bot runs only when you start it, until it schedules itself.")
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .wrap(),
        );
    }
    for (i, item) in items.into_iter().enumerate() {
        let (kind, at, note) = schedule::item(bot, item, now);
        let mut info = col()
            .grow(1.0)
            .min_w(0.0)
            .gap(2.0)
            .child(text(kind).font(k.ty.ui_medium).color(k.c.text_base).wrap())
            .child(text(at).font(k.ty.small).color(k.c.text_faint).wrap());
        if let Some(n) = note {
            info = info.child(text(n).font(k.ty.small).color(k.c.text_muted).wrap());
        }
        list = list.child(
            row()
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(12.0)
                .items_center()
                .radius(8.0)
                .fill(k.c.layer_01)
                .child(info)
                .child(
                    small("Remove", ButtonVariant::GhostFaint)
                        .on_press(move |s: &mut App| s.remove_wakeup(item))
                        .build(k),
                )
                .key(format!("wake/{i}")),
        );
    }

    let f = &s.sched;
    let kind = SegmentedControl::new(&["Once", "Weekly", "Repeating"], Some(f.kind))
        .width(Some(300.0))
        .on_pick(|s: &mut App, i, _: &mut Tx| s.sched.kind = i)
        .build(k);
    let field = |label: &str, control: El| {
        row()
            .w_full()
            .gap(12.0)
            .items_center()
            .child(
                text(label.to_string())
                    .font(k.ty.small_medium)
                    .color(k.c.text_muted)
                    .w(70.0),
            )
            .child(control)
    };
    let times: Vec<ComboboxOption> = (0..96)
        .map(|q| {
            let t = format!("{:02}:{:02}", q / 4, q % 4 * 15);
            ComboboxOption::new(t.clone(), t)
        })
        .collect();
    let time = Combobox::new("wake-time", &s.time_combo, &times, |s: &mut App| {
        &mut s.time_combo
    })
    .label("Time")
    .current(Some(f.time.as_str()))
    .search_placeholder("e.g. 19:30")
    .width(140.0)
    .max_height(280.0)
    .on_choose(|s: &mut App, id: &str, _: &mut Tx| s.sched.time = id.to_string())
    .build(k, layer);
    let mut form = card().gap(12.0).child(heading("Add a wake-up")).child(kind);
    match f.kind {
        0 => {
            let days: Vec<ComboboxOption> = (0..14)
                .map(|d| ComboboxOption::new(d.to_string(), schedule::day_label(d, now)))
                .collect();
            let day = Combobox::new("wake-day", &s.day_combo, &days, |s: &mut App| {
                &mut s.day_combo
            })
            .label("Day")
            .current(Some(f.day.to_string().as_str()))
            .width(200.0)
            .max_height(280.0)
            .on_choose(|s: &mut App, id: &str, _: &mut Tx| s.sched.day = id.parse().unwrap_or(0))
            .build(k, layer);
            form = form.child(field("Day", day)).child(field("Time", time));
        }
        1 => {
            let mut toggles = row().gap(4.0);
            for (d, name) in DAY_NAMES.iter().enumerate() {
                toggles = toggles.child(
                    small(
                        name,
                        if f.days[d] {
                            ButtonVariant::Contrast
                        } else {
                            ButtonVariant::Outline
                        },
                    )
                    .on_press(move |s: &mut App| s.sched.days[d] ^= true)
                    .build(k),
                );
            }
            let preset = |label: &'static str, days: [bool; 7]| {
                small(label, ButtonVariant::Ghost)
                    .on_press(move |s: &mut App| s.sched.days = days)
                    .build(k)
            };
            let presets = row()
                .gap(4.0)
                .child(preset(
                    "Weekdays",
                    [true, true, true, true, true, false, false],
                ))
                .child(preset(
                    "Weekends",
                    [false, false, false, false, false, true, true],
                ))
                .child(preset("Every day", [true; 7]));
            form = form
                .child(field("Days", toggles))
                .child(field("", presets))
                .child(field("Time", time))
                .child(
                    text(format!(
                        "Enter days and times in {}. Listed times are local at the next wake-up.",
                        schedule::rule_input_zone()
                    ))
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .wrap(),
                );
        }
        _ => {
            let n = TextInput::new(&f.every)
                .width(Some(80.0))
                .on_edit(|s: &mut App| &mut s.sched.every)
                .on_submit(|s: &mut App, _| s.add_wakeup())
                .build(k);
            let unit = SegmentedControl::new(&UNITS.map(|u| u.0), Some(f.unit))
                .width(Some(260.0))
                .on_pick(|s: &mut App, i, _: &mut Tx| s.sched.unit = i)
                .build(k);
            form = form.child(field(
                "Every",
                row().gap(8.0).items_center().child(n).child(unit),
            ));
        }
    }
    let note = TextInput::new(&f.note)
        .placeholder("Optional: what this run should do")
        .width(None)
        .on_edit(|s: &mut App| &mut s.sched.note)
        .on_submit(|s: &mut App, _| s.add_wakeup())
        .build(k);
    form = form.child(field("Note", note.grow(1.0))).child(
        row().w_full().child(row().grow(1.0)).child(
            Button::new("Add wake-up")
                .variant(ButtonVariant::Contrast)
                .on_press(|s: &mut App| s.add_wakeup())
                .build(k),
        ),
    );

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .w_full()
                .max_w(720.0)
                .padding(20.0)
                .gap(16.0)
                .child(heading("Wake-ups"))
                .child(
                    text(format!(
                        "{}. Bots also schedule themselves with `dumbot wake` as they work.",
                        schedule::next_line(bot, now)
                    ))
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .wrap(),
                )
                .child(list)
                .child(form),
        )
}

/// Headless-only sample data (`--scene demo`).
fn demo(s: &mut App) {
    let now = bots::now();
    let bot = |name: &str, next: Option<i64>, every: Option<i64>| Bot {
        name: name.into(),
        next_run: next,
        every_next: every.map(|e| now + e),
        every,
        ..Bot::default()
    };
    let mut inbox = bot("Inbox triager", Some(now + 7200), Some(7200));
    inbox.note = Some("Check whether Dana replied about the lease.".into());
    inbox.runs = vec![Run {
        session: "ses_demo".into(),
        started: now - 600,
        reason: "scheduled wake-up".into(),
        usage: None,
    }];
    s.bots.insert("inbox-triager".into(), inbox);
    let mut ff = bot("Fantasy football", None, None);
    for (r, note) in [
        ("on wed,thu at 19:00", Some("Pre-lock lineup check")),
        ("on sat at 09:00", None),
        ("on sun at 11:30", Some("Final lineup before kickoff")),
    ] {
        let note = note.map(str::to_string);
        schedule::apply(&mut ff, schedule::parse(r, now).unwrap(), note, now);
    }
    ff.next_run = Some(now + 3 * 3600);
    ff.note = Some("Verify the waiver claims went through".into());
    s.bots.insert("fantasy-football".into(), ff);
    s.bots
        .insert("weekly-review".into(), bot("Weekly review", None, None));
    s.selected = Some("inbox-triager".into());
    s.files = vec![
        (
            "AGENTS.md".into(),
            "# Inbox triager\n\n## Purpose\n\nKeep my Gmail inbox under control.\n\n## How I work\n\n- Open Gmail with the browse tools.\n- Archive newsletters; label receipts.\n- Summarize what needs a reply in `memory/today.md`.\n- Wake every 2h during the day.".into(),
        ),
        ("memory/seen.md".into(), "# Seen\n\n- 2026-11-24: 41 threads".into()),
        ("memory/today.md".into(), "# Needs a reply\n\n1. Dana: lease renewal".into()),
    ];
    s.file = Some("AGENTS.md".into());
    s.models = ["Claude Opus", "Claude Haiku", "GPT-6", "Gemini 4"]
        .iter()
        .map(|n| {
            let mut o = ComboboxOption::new(format!("demo/{n}"), *n);
            o.detail = "demo".into();
            o
        })
        .collect();
    s.chats.insert(
        "ses_demo".into(),
        Snapshot {
            entries: vec![
                Entry::User(format!("{}scheduled wake-up\n\n…", bots::RUN_PREFIX)),
                Entry::Tool { name: "browse_navigate".into(), summary: "https://mail.google.com".into(), status: "completed".into() },
                Entry::Text("Archived 12 newsletters. One new thread needs a reply; added it to `memory/today.md`.".into()),
                Entry::Shell { command: "dumbot wake inbox-triager in 2h".into(), status: "completed".into() },
            ],
            running: false,
            permissions: Vec::new(),
            forms: Vec::new(),
            usage: opencode::Usage {
                model: Some(ModelRef::parse("demo/Claude Haiku").unwrap()),
                input: 1_204,
                output: 2_310,
                cache_read: 48_200,
                cost: 0.041,
                ..Default::default()
            },
        },
    );
}

pub fn main() {
    std::thread::spawn(crate::artifacts::serve_local);
    let _ = rune::set_app_icon(include_bytes!("../../assets/icon.png").to_vec());
    let spec = AppSpec {
        scenes: &[
            ("demo", demo),
            ("new-bot", |s: &mut App| {
                demo(s);
                s.new_bot = Some(new_bot_edits());
            }),
            ("empty", |_: &mut App| {}),
            ("starting", |s: &mut App| {
                demo(s);
                s.clock = 10.0;
                s.starting.insert("inbox-triager".into());
                s.progress.insert(
                    "inbox-triager".into(),
                    Progress {
                        steps: vec![
                            ("Preparing the bot's folder".into(), 1.0),
                            ("Checking Docker".into(), 1.1),
                            (
                                "Building the bot image: [stage-3 5/8] RUN curl …".into(),
                                1.4,
                            ),
                        ],
                        done: None,
                    },
                );
                s.issues = vec![container::Issue {
                    bot: Some("inbox-triager".into()),
                    problem: "Uses the GitHub CLI, but it isn't logged in on this computer.".into(),
                    fix: "Run `gh auth login`.".into(),
                    warning: true,
                }];
            }),
            ("container", |s: &mut App| {
                demo(s);
                s.sandbox_edit = Some(SandboxEdit {
                    slug: "inbox-triager".into(),
                    sandbox: bots::Sandbox {
                        tools: vec!["gh".into()],
                        mcp: vec!["sentry".into()],
                        mounts: vec![],
                    },
                    mounts: TextEdit::new("~/projects/notes"),
                    servers: vec![
                        ("sentry".into(), None),
                        (
                            "railway".into(),
                            Some("runs `railway` inside the container, which has only the image's programs, not your computer's".into()),
                        ),
                    ],
                });
            }),
            ("queued", |s: &mut App| {
                demo(s);
                let id = "ses_demo".to_string();
                if let Some(c) = s.chats.get_mut(&id) {
                    c.running = true;
                }
                let snap = s.chats.get(&id);
                s.pending.insert(
                    id,
                    vec![
                        opencode::Queued::new("Also check the spam folder.".into(), snap),
                        opencode::Queued::new("And CC me on the reply.".into(), snap),
                    ],
                );
            }),
            ("environment", |s: &mut App| {
                demo(s);
                let mut e = EnvEdit::open(Some("inbox-triager".into()), env::Env::default());
                e.env.global.insert("API_TOKEN".into(), "x".into());
                e.env.global.insert("SERVICE_URL".into(), "x".into());
                e.env
                    .scope(Some("inbox-triager"))
                    .insert("GMAIL_LABEL".into(), "x".into());
                e.env
                    .scope(Some("inbox-triager"))
                    .insert("SERVICE_URL".into(), "y".into());
                e.value = TextEdit::new("x".repeat(400));
                s.env_edit = Some(e);
            }),
            ("server", |s: &mut App| {
                demo(s);
                s.connect = Some(ConnectEdit {
                    addr: TextEdit::new("192.168.86.36"),
                    pinned: Some(Server {
                        addr: "192.168.86.36:7457".into(),
                        fingerprint: Some(
                            "415049c3b42b285f90c47104df3f812c5c81365ac588ff090c6b840e3a3ef8db"
                                .into(),
                        ),
                    }),
                    code: Some("JM9X-4G3W".into()),
                    busy: false,
                    error: None,
                });
            }),
            ("move-bots", |s: &mut App| {
                demo(s);
                s.backend = Backend::Remote(Server {
                    addr: "192.168.86.36:7457".into(),
                    fingerprint: None,
                });
                s.confirm = Some(Confirm::MoveBots(vec![
                    "inbox-triager".into(),
                    "fantasy-football".into(),
                ]));
            }),
            ("bot-mcp", |s: &mut App| {
                demo(s);
                s.mcp_edit = Some(McpEdit {
                    bot: Some("inbox-triager".into()),
                    servers: mcp::Servers::from([
                        (
                            "gmail".into(),
                            serde_json::json!({ "type": "remote", "url": "https://gmail.example/mcp", "headers": { "Authorization": "Bearer {env:GMAIL_TOKEN}" } }),
                        ),
                        (
                            "files".into(),
                            serde_json::json!({ "type": "local", "command": ["npx", "-y", "@modelcontextprotocol/server-filesystem", "files"] }),
                        ),
                    ]),
                    global: vec!["gotify".into()],
                    installed: mcp::Servers::from([(
                        "everything".into(),
                        serde_json::json!({ "type": "local", "command": ["npx", "-y", "@modelcontextprotocol/server-everything"] }),
                    )]),
                    editing: Some("gmail".into()),
                    name: TextEdit::new("gmail"),
                    remote: true,
                    target: TextEdit::new("https://gmail.example/mcp"),
                    extra: TextEdit::new("Authorization: Bearer {env:GMAIL_TOKEN}"),
                });
            }),
            ("server-browser", |s: &mut App| {
                demo(s);
                s.backend = Backend::Remote(Server {
                    addr: "wss://dumbot.example.com".into(),
                    fingerprint: None,
                });
                s.server_browser = Some(crate::browser::Info {
                    problem: None,
                    handoffs: vec![crate::browser::Handoff {
                        tab: 1,
                        url: "https://accounts.google.com/".into(),
                        title: "Sign in - Google Accounts".into(),
                        since: String::new(),
                    }],
                });
            }),
            ("bot-menu", |s: &mut App| {
                demo(s);
                s.bot_menu = true;
            }),
            ("rename", |s: &mut App| {
                demo(s);
                let mut edit = TextEdit::new("Inbox zero");
                edit.focused = true;
                s.rename = Some(("inbox-triager".into(), edit));
            }),
            ("upload", |s: &mut App| {
                demo(s);
                s.upload_open = true;
            }),
            ("instructions", |s: &mut App| {
                demo(s);
                s.instructions = Some(TextEdit::new("I'm in US Eastern time."));
            }),
            ("weekly", |s: &mut App| {
                demo(s);
                s.selected = Some("fantasy-football".into());
                s.tab = Tab::Schedule;
                s.sched.kind = 1;
                s.sched.days = [false, false, false, false, false, true, true];
                s.sched.time = "10:00".into();
            }),
            ("schedule-once", |s: &mut App| {
                demo(s);
                s.tab = Tab::Schedule;
                s.time_combo.step(rune_kit::ComboboxEvent::Toggle {
                    current: Some("09:00"),
                });
            }),
            ("default-model", |s: &mut App| {
                demo(s);
                s.default_combo
                    .step(rune_kit::ComboboxEvent::Toggle { current: None });
            }),
        ],
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        min_size: Some((900.0, 560.0)),
        ..AppSpec::new("dumBot", (1440.0, 900.0), init, view)
    };
    let chrome = Chrome {
        full_size_content: true,
        traffic_lights: Some((16.0, 25.0)),
        drag_regions: true,
    };
    rune::App::new(spec).chrome(chrome).modifier_keys().run();
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use crate::opencode::Client;

    /// Hits the local opencode service: `cargo test -- --ignored`. Creates a bot in a temp
    /// data dir and opens a session in its folder, as a run does, without prompting a model.
    #[test]
    #[ignore]
    fn starts_a_session_in_a_bots_folder() {
        let tmp = std::env::temp_dir().join(format!("dumbot-it-{}", std::process::id()));
        // SAFETY: the only test that touches the environment.
        unsafe { std::env::set_var("XDG_DATA_HOME", &tmp) };
        let slug = bots::create("Live test", "Do nothing.").unwrap();
        assert!(bots::list().contains_key(&slug));
        assert!(bots::preamble("test", &[], &[]).starts_with(bots::RUN_PREFIX));
        bots::prepare(&slug, &bots::load(&slug).unwrap()).unwrap();
        assert!(bots::dir(&slug).join(".git").exists());
        assert_eq!(bots::files(&slug)[0].0, "AGENTS.md");
        let oc = Client::connect().unwrap();
        let id = oc
            .create_session("dumbot live test", &bots::dir(&slug), bots::AGENT, None)
            .unwrap();
        bots::add_run(
            &slug,
            Run {
                session: id.clone(),
                started: bots::now(),
                reason: "test".into(),
                usage: None,
            },
        )
        .unwrap();
        assert_eq!(bots::load(&slug).unwrap().last_session(), Some(id.as_str()));
        oc.active_sessions().unwrap();
        oc.snapshot(&id).unwrap();
        std::fs::remove_dir_all(tmp).unwrap();
    }
}
