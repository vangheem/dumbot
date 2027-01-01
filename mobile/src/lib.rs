//! dumBot on a phone (iOS and Android): manages the bots on a dumBot server. There are no
//! local bots here; the app pairs with a server (see `dumbot::remote`) and sends it the same
//! requests the desktop app does (see `dumbot::api`).
//!
//! Screens: connect (pairing), the bot list, a bot (its run, files and schedule), a new bot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use dumbot::api::{self, Backend, Change, Request, SessionAction};
use dumbot::artifacts;
use dumbot::bots::{self, Bot};
use dumbot::opencode::{self, Entry, Queued, Snapshot};
use dumbot::remote::{self, Server};
use dumbot::schedule;
use dumbot::store::{ModelRef, Store};
use rune::{AppSpec, Cx, El, Key, KeyEvent, Link, ScrollSpec, TextEdit, Tx, Waker, col, el, row};
#[cfg(target_os = "ios")]
mod ios;

use rune_kit::{
    Button, ButtonVariant, ControlSize, Kit, Markdown, SegmentedControl, Spinner, TextArea,
    TextInput,
};

type Job = Box<dyn FnOnce(&mut App, &mut Tx) + Send>;

/// How often the server's bots are re-read.
const SCAN_SECS: f64 = 5.0;

/// How long the app waits on a run's transcript before saying so and asking again.
const CHAT_TIMEOUT: f64 = 45.0;

#[derive(Clone, PartialEq)]
enum Screen {
    Bots,
    Bot(String),
    NewBot,
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Run,
    Files,
    Schedule,
    Apps,
}

/// Pairing with a server: the address typed in, and the code to approve once it asked.
struct Connect {
    addr: TextEdit,
    pinned: Option<Server>,
    code: Option<String>,
    busy: bool,
    error: Option<String>,
}

struct App {
    store: Store,
    jobs: (Sender<Job>, Receiver<Job>),
    waker: Option<Waker>,
    /// The paired server; the connect screen shows until there is one.
    backend: Option<Backend>,
    connect: Connect,
    next_pair: f64,
    screen: Screen,
    tab: Tab,
    bots: BTreeMap<String, Bot>,
    /// Whether the server's status has arrived since connecting (until then, `bots` is empty
    /// because it's loading, not because there are none).
    loaded: bool,
    /// Sessions being worked in.
    active: HashSet<String>,
    /// Bots whose run is being started, with the step it's on (by this app or the server).
    starting: BTreeMap<String, String>,
    browser: Option<dumbot::browser::Info>,
    server_error: Option<String>,
    status_inflight: bool,
    next_scan: f64,
    /// Each bot's container state (`running`, `paused`, …).
    states: HashMap<String, String>,
    default_model: Option<ModelRef>,
    /// Whether this app acts as the server's root user (the default model is root's).
    me_root: bool,
    /// The server's models: `provider/id`, name, provider name.
    models: Vec<(String, String, String)>,
    models_loading: bool,
    next_models: f64,
    /// The model picker, when open: for a bot (its slug) or the default model (`None`).
    picker: Option<Option<String>>,
    model_search: TextEdit,
    sched: SchedForm,
    files: Vec<(String, String)>,
    file: Option<String>,
    file_edit: Option<FileEdit>,
    /// The open bot's published apps.
    apps: Vec<artifacts::App>,
    /// The run shown; the bot's latest when unset.
    run: Option<String>,
    chats: HashMap<String, Snapshot>,
    chat_error: Option<String>,
    /// The snapshot request in flight: its number and when it was sent. One older than
    /// `CHAT_TIMEOUT`, or for a bot no longer shown, is given up on.
    chat_inflight: Option<(u64, f64)>,
    chat_seq: u64,
    files_error: Option<String>,
    next_chat_poll: f64,
    /// Messages sent to a run it hasn't taken yet, by session: shown subdued in the
    /// transcript until they land in it.
    pending: HashMap<String, Vec<Queued>>,
    composer: TextEdit,
    /// Answers being filled in on the agent's questions, by `<form id>/<field key>`.
    form_picks: HashMap<String, Vec<String>>,
    form_text: HashMap<String, TextEdit>,
    busy: bool,
    new_name: TextEdit,
    new_purpose: TextEdit,
    /// The new name being typed for the open bot; the screen shows while it is.
    rename: Option<TextEdit>,
    /// The "Run now" prompt being written for a bot: its slug and the guidance.
    run_prompt: Option<(String, TextEdit)>,
    confirm_delete: bool,
    toast: Option<(String, bool)>,
    toast_until: Option<f64>,
}

/// A bot's file currently open in the editor.
struct FileEdit {
    slug: String,
    path: String,
    edit: TextEdit,
    saving: bool,
}

/// The add-a-wake-up form on a bot's Settings tab.
struct SchedForm {
    /// 0 once, 1 weekly, 2 repeating.
    kind: usize,
    /// Once: days from today.
    day: usize,
    /// Once and weekly: `HH:MM`.
    time: TextEdit,
    /// Weekly: Monday first.
    days: [bool; 7],
    /// Repeating: every `every` `unit`s.
    every: TextEdit,
    unit: usize,
    note: TextEdit,
}

impl Default for SchedForm {
    fn default() -> Self {
        SchedForm {
            kind: 0,
            day: 1,
            time: TextEdit::new("09:00"),
            days: [false; 7],
            every: TextEdit::new("6"),
            unit: 1,
            note: TextEdit::new(""),
        }
    }
}

const UNITS: [(&str, i64); 3] = [("minutes", 60), ("hours", 3600), ("days", 86400)];
const DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

fn init() -> App {
    let store = Store::load();
    let addr = store
        .remote
        .as_ref()
        .map_or(String::new(), |r| r.addr.clone());
    App {
        backend: store.remote.clone().map(Backend::Remote),
        store,
        jobs: channel(),
        waker: None,
        connect: Connect {
            addr: TextEdit::new(addr),
            pinned: None,
            code: None,
            busy: false,
            error: None,
        },
        next_pair: 0.0,
        screen: Screen::Bots,
        tab: Tab::Run,
        bots: BTreeMap::new(),
        loaded: false,
        active: HashSet::new(),
        starting: BTreeMap::new(),
        browser: None,
        server_error: None,
        status_inflight: false,
        states: HashMap::new(),
        default_model: None,
        me_root: true,
        models: Vec::new(),
        models_loading: false,
        next_models: 0.0,
        picker: None,
        model_search: TextEdit::new(""),
        sched: SchedForm::default(),
        next_scan: 0.0,
        files: Vec::new(),
        file: None,
        file_edit: None,
        apps: Vec::new(),
        run: None,
        chats: HashMap::new(),
        chat_error: None,
        chat_inflight: None,
        chat_seq: 0,
        files_error: None,
        next_chat_poll: 0.0,
        pending: HashMap::new(),
        composer: TextEdit::new(""),
        form_picks: HashMap::new(),
        form_text: HashMap::new(),
        busy: false,
        new_name: TextEdit::new(""),
        new_purpose: TextEdit::new(""),
        rename: None,
        run_prompt: None,
        confirm_delete: false,
        toast: None,
        toast_until: None,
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
            let job: Job = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
                Ok(out) => Box::new(move |s: &mut App, tx: &mut Tx| done(s, out, tx)),
                Err(_) => Box::new(|s: &mut App, _: &mut Tx| {
                    s.notify("Something went wrong talking to the server.", true)
                }),
            };
            let _ = sender.send(job);
            if let Some(w) = waker {
                w();
            }
        });
    }

    /// Calls the server on a thread; errors become a toast.
    fn call<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        req: Request,
        done: impl FnOnce(&mut App, T, &mut Tx) + Send + 'static,
    ) {
        let Some(backend) = self.backend.clone() else {
            return;
        };
        self.bg(
            move || backend.call::<T>(req),
            |s, res, tx| match res {
                Ok(v) => done(s, v, tx),
                Err(e) => s.notify(format!("{e:#}"), true),
            },
        );
    }

    fn notify(&mut self, msg: impl Into<String>, error: bool) {
        self.toast = Some((msg.into(), error));
        self.toast_until = None;
    }

    fn wake(&self) {
        if let Some(w) = &self.waker {
            w();
        }
    }

    fn selected(&self) -> Option<&str> {
        match &self.screen {
            Screen::Bot(slug) => Some(slug),
            _ => None,
        }
    }

    fn bot(&self) -> Option<&Bot> {
        self.bots.get(self.selected()?)
    }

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

    fn open_bot(&mut self, slug: &str) {
        self.screen = Screen::Bot(slug.to_string());
        self.tab = Tab::Run;
        self.run = None;
        self.file = None;
        self.file_edit = None;
        self.files.clear();
        self.apps.clear();
        self.chat_error = None;
        self.chat_inflight = None;
        self.files_error = None;
        self.composer = TextEdit::new("");
        self.confirm_delete = false;
        self.run_prompt = None;
        self.next_chat_poll = 0.0;
        self.reload_files();
    }

    /// Back one screen; false on the bot list (the system takes it).
    fn back(&mut self) -> bool {
        if self.rename.take().is_some()
            || self.picker.take().is_some()
            || self.file_edit.take().is_some()
        {
            return true;
        }
        if self.confirm_delete {
            self.confirm_delete = false;
            return true;
        }
        if self.screen == Screen::Bots {
            return false;
        }
        self.screen = Screen::Bots;
        true
    }

    fn reload_files(&mut self) {
        let Some(slug) = self.selected().map(str::to_string) else {
            return;
        };
        let Some(backend) = self.backend.clone() else {
            return;
        };
        self.bg(
            move || {
                let files =
                    backend.call::<Vec<(String, String)>>(Request::Files { slug: slug.clone() });
                let apps =
                    backend.call::<Vec<artifacts::App>>(Request::Apps { slug: slug.clone() });
                (slug, files, apps)
            },
            |s, (slug, files, apps), _| {
                if s.selected() != Some(slug.as_str()) {
                    return;
                }
                if let Ok(apps) = apps {
                    s.apps = apps;
                }
                let files = match files {
                    Ok(files) => files,
                    Err(e) => {
                        s.files_error = Some(format!("{e:#}"));
                        return;
                    }
                };
                s.files_error = None;
                {
                    if s.file
                        .as_ref()
                        .is_none_or(|f| !files.iter().any(|x| &x.0 == f))
                    {
                        s.file = files.first().map(|f| f.0.clone());
                    }
                    s.files = files;
                }
            },
        );
    }

    fn edit_file(&mut self, path: String) {
        let Some(slug) = self.selected().map(str::to_string) else {
            return;
        };
        let Some(backend) = self.backend.clone() else {
            return;
        };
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
                    if s.selected() == Some(slug.as_str()) && s.file.as_ref() == Some(&path) {
                        let mut edit = TextEdit::new(content);
                        edit.focused = true;
                        s.file_edit = Some(FileEdit {
                            slug,
                            path,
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
        let Some(backend) = self.backend.clone() else {
            return;
        };
        fe.saving = true;
        let (slug, path, content) = (fe.slug.clone(), fe.path.clone(), fe.edit.text.clone());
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

    // ---- pairing ------------------------------------------------------------------------

    fn try_connect(&mut self) {
        let c = &mut self.connect;
        if c.busy {
            return;
        }
        let addr = c.addr.text.trim();
        if addr.is_empty() {
            c.error = Some("Enter the server's address.".into());
            return;
        }
        let addr = remote::normalize_addr(addr);
        if c.pinned.as_ref().is_some_and(|p| p.addr != addr) {
            c.pinned = None;
            c.code = None;
        }
        // A new address for the server this app was paired with keeps its key.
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
            move || server.pair_as(device_name()),
            |s, res, tx| {
                let c = &mut s.connect;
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

    fn connected(&mut self, server: Server) {
        self.connect.pinned = None;
        self.connect.code = None;
        self.store.remote = Some(server.clone());
        if let Err(e) = self.store.save() {
            self.notify(format!("Couldn't save the server: {e}"), true);
        }
        self.notify(format!("Connected to {}.", server.addr), false);
        self.backend = Some(Backend::Remote(server));
        self.next_scan = 0.0;
        self.wake();
    }

    fn disconnect(&mut self) {
        self.backend = None;
        schedule::set_rule_clock(None);
        self.models.clear();
        self.picker = None;
        self.store.remote = None;
        let _ = self.store.save();
        self.bots.clear();
        self.loaded = false;
        self.active.clear();
        self.starting.clear();
        self.chats.clear();
        self.pending.clear();
        self.browser = None;
        self.server_error = None;
        self.run_prompt = None;
        self.screen = Screen::Bots;
    }

    // ---- runs ---------------------------------------------------------------------------

    fn start_run(&mut self, slug: String, reason: String, message: Option<String>) {
        let Some(backend) = self.backend.clone() else {
            return;
        };
        self.starting.insert(slug.clone(), "Starting".into());
        let (sender, waker, s2) = (self.jobs.0.clone(), self.waker.clone(), slug.clone());
        let step = move |step: &str| {
            let (slug, step) = (s2.clone(), step.to_string());
            let _ = sender.send(Box::new(move |s: &mut App, _: &mut Tx| {
                s.starting.insert(slug, step);
            }));
            if let Some(w) = &waker {
                w();
            }
        };
        let s3 = slug.clone();
        self.bg(
            move || {
                let req = Request::StartRun {
                    slug: s3,
                    reason,
                    notes: Vec::new(),
                    message,
                };
                backend.call_with::<String>(req, &step)
            },
            move |s, res, tx| {
                s.starting.remove(&slug);
                match res {
                    Ok(id) => {
                        s.active.insert(id);
                        s.next_scan = 0.0;
                        if s.selected() == Some(slug.as_str()) {
                            s.run = None;
                            s.next_chat_poll = 0.0;
                        }
                        tx.wake_after(Duration::from_millis(300));
                    }
                    Err(e) => s.notify(format!("Couldn't start {slug}: {e:#}"), true),
                }
            },
        );
    }

    fn run_now(&mut self) {
        if let Some(slug) = self.selected().map(str::to_string) {
            let msg = self.composer.text.trim().to_string();
            self.composer = TextEdit::new("");
            self.start_run(
                slug,
                "started by the user".into(),
                (!msg.is_empty()).then_some(msg),
            );
        }
    }

    /// Opens the "Run now" prompt for the open bot, with any half-typed message already in it.
    fn prompt_run(&mut self) {
        let Some(slug) = self.selected().map(str::to_string) else {
            return;
        };
        let mut edit = self.composer.clone();
        edit.focused = true;
        self.run_prompt = Some((slug, edit));
    }

    /// Starts the run from the "Run now" prompt, the typed guidance becoming the user's
    /// message.
    fn start_prompted_run(&mut self) {
        let Some((slug, edit)) = self.run_prompt.take() else {
            return;
        };
        if let Some(bot) = self.bots.get(&slug)
            && (self.is_running(bot) || self.starting.contains_key(&slug))
        {
            self.notify(
                "This bot already has a run going — wait for it to finish.",
                true,
            );
            return;
        }
        let text = edit.text.trim().to_string();
        self.composer = TextEdit::new("");
        self.start_run(
            slug,
            "started by the user".into(),
            (!text.is_empty()).then_some(text),
        );
    }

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
        let (Some(slug), Some(session)) = (self.selected().map(str::to_string), self.session_id())
        else {
            return;
        };
        let Some(backend) = self.backend.clone() else {
            return;
        };
        let msg = Queued::new(text.clone(), self.chats.get(&session));
        self.pending.entry(session.clone()).or_default().push(msg);
        self.busy = true;
        let done_session = session.clone();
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
                    s.notify(format!("{e:#}"), true);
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
        let (Some(slug), Some(session)) = (self.selected().map(str::to_string), self.session_id())
        else {
            return;
        };
        self.busy = true;
        let Some(backend) = self.backend.clone() else {
            return;
        };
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
                    s.notify(format!("{e:#}"), true);
                }
            },
        );
    }

    fn create_bot(&mut self) {
        let (name, purpose) = (
            self.new_name.text.trim().to_string(),
            self.new_purpose.text.clone(),
        );
        if purpose.trim().is_empty() {
            return self.notify("Describe what the bot is for.", true);
        }
        self.busy = true;
        let req = Request::Create {
            name: name.clone(),
            purpose,
        };
        let Some(backend) = self.backend.clone() else {
            return;
        };
        self.bg(
            move || backend.call::<String>(req),
            move |s, res, _| {
                s.busy = false;
                match res {
                    Ok(slug) => {
                        s.new_name = TextEdit::new("");
                        s.new_purpose = TextEdit::new("");
                        s.bots.entry(slug.clone()).or_insert_with(|| Bot {
                            name,
                            ..Bot::default()
                        });
                        s.open_bot(&slug);
                        s.start_run(
                            slug,
                            "first run. You were just created: read your purpose, work out how \
                             you'll do the job, rewrite AGENTS.md to match, do a first pass of \
                             the work if it makes sense, and decide whether you need a schedule \
                             or should wait for the user."
                                .into(),
                            None,
                        );
                    }
                    Err(e) => s.notify(format!("Couldn't create the bot: {e:#}"), true),
                }
            },
        );
    }

    /// Opens the rename screen for the open bot, with its current name.
    fn open_rename(&mut self) {
        let name = self.bot().map_or(String::new(), |b| b.name.clone());
        let mut edit = TextEdit::new(&name);
        edit.focused = true;
        self.rename = Some(edit);
    }

    /// Renames the open bot to what was typed.
    fn rename_bot(&mut self) {
        let name = self.rename.as_ref().map(|e| e.text.trim().to_string());
        let (Some(name), Some(slug)) = (name, self.selected().map(str::to_string)) else {
            return;
        };
        if name.is_empty() {
            return self.notify("Give the bot a name.", true);
        }
        self.rename = None;
        let req = Request::UpdateBot {
            slug: slug.clone(),
            change: Change::Name(name),
        };
        self.call(req, move |s: &mut App, bot: Bot, _| {
            s.bots.insert(slug, bot);
        });
    }

    fn delete_bot(&mut self) {
        let Some(slug) = self.selected().map(str::to_string) else {
            return;
        };
        self.confirm_delete = false;
        self.screen = Screen::Bots;
        self.bots.remove(&slug);
        self.call(Request::Delete { slug }, |s: &mut App, (), _| {
            s.next_scan = 0.0;
            s.notify("Bot deleted.", false);
        });
    }

    fn remove_wakeup(&mut self, item: schedule::Item) {
        let Some(slug) = self.selected().map(str::to_string) else {
            return;
        };
        let req = Request::UpdateBot {
            slug: slug.clone(),
            change: Change::RemoveWakeup(item),
        };
        self.call(req, move |s: &mut App, bot: Bot, _| {
            s.bots.insert(slug, bot);
        });
    }

    /// Opens the server browser (for a bot's sign-in or 2FA) in the phone's browser, using a
    /// short-lived token minted by the server.
    fn open_server_browser(&mut self) {
        let Some(Backend::Remote(server)) = &self.backend else {
            return;
        };
        let backend = self.backend.clone().unwrap();
        let addr = server.addr.clone();
        self.bg(
            move || backend.call::<String>(Request::BrowserViewToken),
            move |s, res, tx| match res {
                Ok(token) => {
                    if let Err(e) = tx.open_url(&dumbot::view::url(&addr, &token)) {
                        s.notify(format!("Couldn't open the server browser: {e:?}"), true);
                    }
                }
                Err(e) => s.notify(format!("Couldn't reach the server browser: {e:#}"), true),
            },
        );
    }
}

impl App {
    fn add_wakeup(&mut self) {
        let Some(slug) = self.selected().map(str::to_string) else {
            return;
        };
        let now = bots::now();
        let f = &self.sched;
        let time = f.time.text.trim().to_string();
        let valid_time = schedule::local_at(0, &time, now).is_some();
        let sched = match f.kind {
            0 => match schedule::local_at(f.day as i64, &time, now) {
                Some(t) if t > now => schedule::Schedule::At(t),
                Some(_) => return self.notify("That time has already passed.", true),
                None => return self.notify("Enter the time as HH:MM, like 09:30.", true),
            },
            1 => {
                let days: Vec<u8> = (0..7u8).filter(|d| f.days[*d as usize]).collect();
                if days.is_empty() {
                    return self.notify("Pick at least one day.", true);
                }
                if !valid_time {
                    return self.notify("Enter the time as HH:MM, like 09:30.", true);
                }
                schedule::Schedule::Weekly(vec![bots::Rule {
                    days,
                    time,
                    note: None,
                }])
            }
            _ => match f.every.text.trim().parse::<i64>() {
                Ok(n) if n > 0 => schedule::Schedule::Every(n * UNITS[f.unit].1),
                _ => return self.notify("Enter how often, as a whole number.", true),
            },
        };
        let note = Some(f.note.text.trim().to_string()).filter(|n| !n.is_empty());
        let req = Request::UpdateBot {
            slug: slug.clone(),
            change: Change::Schedule {
                schedule: sched,
                note,
                now,
            },
        };
        self.call(req, move |s: &mut App, bot: Bot, _| {
            s.bots.insert(slug, bot);
            s.sched.note = TextEdit::new("");
            s.next_scan = 0.0;
            s.notify("Wake-up added.", false);
        });
    }

    /// Models from a running bot container (they share the server's opencode config). Tried
    /// again a little later while none is up.
    fn load_models(&mut self) {
        let Some(backend) = self.backend.clone() else {
            return;
        };
        self.models_loading = true;
        self.bg(
            move || backend.call::<Vec<(String, String, String)>>(Request::Models),
            |s, res, tx| {
                s.models_loading = false;
                match res {
                    Ok(list) => s.models = list,
                    Err(_) => {
                        s.next_models = tx.clock() + 15.0;
                        tx.wake_after(Duration::from_secs(15));
                    }
                }
            },
        );
    }

    fn model_name(&self, m: Option<&ModelRef>, none: &str) -> String {
        let Some(m) = m else {
            return none.to_string();
        };
        let key = m.key();
        self.models
            .iter()
            .find(|o| o.0 == key)
            .map_or(key, |o| o.1.clone())
    }

    fn open_picker(&mut self, slug: Option<String>) {
        self.picker = Some(slug);
        self.model_search = TextEdit::new("");
        if self.models.is_empty() {
            self.next_models = 0.0;
        }
    }

    /// `""` is the default (for a bot) or opencode's default (for the default model).
    fn choose_model(&mut self, key: &str) {
        let Some(target) = self.picker.take() else {
            return;
        };
        let model = ModelRef::parse(key);
        match target {
            Some(slug) => {
                let req = Request::UpdateBot {
                    slug: slug.clone(),
                    change: Change::Model(model),
                };
                self.call(req, move |s: &mut App, bot: Bot, _| {
                    let effective = bot.model.clone().or_else(|| s.default_model.clone());
                    let session = bot.last_session().map(str::to_string);
                    s.bots.insert(slug.clone(), bot);
                    if let (Some(id), Some(m)) = (session, effective) {
                        s.switch_model(vec![(slug, id)], m);
                    }
                });
            }
            None => {
                self.default_model = model.clone();
                self.call(Request::SetDefaultModel { model }, |s: &mut App, (), _| {
                    // Bots on the default model switch their latest run too.
                    let Some(m) = s.default_model.clone() else {
                        return;
                    };
                    let sessions = s
                        .bots
                        .iter()
                        .filter(|(_, b)| b.model.is_none())
                        .filter_map(|(slug, b)| Some((slug.clone(), b.last_session()?.to_string())))
                        .collect();
                    s.switch_model(sessions, m);
                });
            }
        }
    }

    /// Switches sessions to `m`, so their next turn already uses it. Only bots whose
    /// container is up: another's next run starts on the bot's model anyway.
    fn switch_model(&mut self, sessions: Vec<(String, String)>, m: ModelRef) {
        let sessions: Vec<_> = sessions
            .into_iter()
            .filter(|(slug, _)| self.states.get(slug).is_some_and(|st| st == "running"))
            .collect();
        let Some(backend) = self.backend.clone().filter(|_| !sessions.is_empty()) else {
            return;
        };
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
                    s.notify(format!("Couldn't switch the run's model: {e:#}"), true);
                }
            },
        );
    }
}

/// What the server lists this app as.
fn device_name() -> &'static str {
    if cfg!(target_os = "ios") {
        "dumBot on iOS"
    } else if cfg!(target_os = "android") {
        "dumBot on Android"
    } else {
        "dumBot mobile"
    }
}

fn setup(s: &mut App, waker: Waker) {
    s.waker = Some(waker);
}

fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    while let Ok(job) = s.jobs.1.try_recv() {
        job(s, tx);
        changed = true;
    }
    let live = rune::tooling::headless_run().is_none();
    if s.connect.code.is_some() && !s.connect.busy && now >= s.next_pair {
        s.try_connect();
    }
    if !s.starting.is_empty() {
        tx.wake_after(Duration::from_millis(500));
    }
    if live
        && s.backend.is_some()
        && s.models.is_empty()
        && !s.models_loading
        && now >= s.next_models
    {
        s.load_models();
    }
    if live
        && now >= s.next_scan
        && !s.status_inflight
        && let Some(backend) = s.backend.clone()
    {
        s.next_scan = now + SCAN_SECS;
        tx.wake_after(Duration::from_secs_f64(SCAN_SECS));
        s.status_inflight = true;
        s.bg(
            move || backend.call::<api::Status>(Request::Status),
            |s, res, _| {
                s.status_inflight = false;
                match res {
                    Ok(st) => {
                        schedule::set_rule_clock(Some(st.rule_clock()));
                        s.server_error = None;
                        s.loaded = true;
                        if st.bots != s.bots {
                            s.bots = st.bots;
                        }
                        s.active = st.active;
                        // Starts this app made keep their own steps.
                        for (slug, step) in st.starting {
                            s.starting.entry(slug).or_insert(step);
                        }
                        s.browser = st.browser;
                        s.states = st.states;
                        s.default_model = st.default_model;
                        s.me_root = st.me.as_ref().is_none_or(|m| m.root);
                        if let Some(slug) = s.selected()
                            && !s.bots.contains_key(slug)
                        {
                            s.screen = Screen::Bots;
                        }
                    }
                    Err(e) => s.server_error = Some(format!("{e:#}")),
                }
            },
        );
    }
    if let Some((_, error)) = &s.toast {
        match s.toast_until {
            None if *error => {}
            None => {
                s.toast_until = Some(now + 4.0);
                tx.wake_after(Duration::from_secs(4));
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
    if live
        && let (Some(slug), Some(id), Some(backend)) = (
            s.selected().map(str::to_string),
            s.session_id(),
            s.backend.clone(),
        )
        && s.chat_inflight
            .is_none_or(|(_, at)| now - at > CHAT_TIMEOUT)
        && now >= s.next_chat_poll
    {
        if s.chat_inflight.is_some() && !s.chats.contains_key(&id) {
            s.chat_error = Some("The server is taking too long to answer; still trying.".into());
        }
        s.chat_seq += 1;
        let seq = s.chat_seq;
        s.chat_inflight = Some((seq, now));
        tx.wake_after(Duration::from_secs_f64(CHAT_TIMEOUT + 1.0));
        let id2 = id.clone();
        s.bg(
            move || backend.call::<Snapshot>(Request::Snapshot { slug, session: id2 }),
            move |s, res, tx| {
                if s.chat_inflight.is_none_or(|(n, _)| n != seq) {
                    // Given up on, or for a bot no longer shown; its result still counts.
                    if let Ok(snap) = res {
                        s.chats.insert(id, snap);
                    }
                    return;
                }
                s.chat_inflight = None;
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
                        s.chat_error = Some(format!("{e:#}"));
                        false
                    }
                };
                let wait = if running { 1.0 } else { 5.0 };
                s.next_chat_poll = tx.clock() + wait;
                tx.wake_after(Duration::from_secs_f64(wait));
            },
        );
    }
    changed
}

/// Android's Back arrives as Escape.
fn on_key(s: &mut App, ev: &KeyEvent, _: &mut Tx) -> bool {
    ev.key == Key::Escape && s.backend.is_some() && s.back()
}

// ---------------------------------------------------------------------------------------- view

fn view(s: &App, cx: &mut Cx<App>) -> El {
    let k = rune_theme_opencode::kit(cx.system_dark()).clone();
    let [top, right, bottom, left] = cx.safe_area();
    let bottom = bottom.max(cx.keyboard_inset());
    let body = match (&s.backend, &s.screen) {
        (None, _) => connect_screen(s, &k),
        (Some(_), _) if s.rename.is_some() => rename_screen(s, &k),
        (Some(_), _) if s.picker.is_some() => model_screen(s, &k),
        (Some(_), _) if s.run_prompt.is_some() => run_prompt_screen(s, &k),
        (Some(_), Screen::Bots) => bots_screen(s, &k),
        (Some(_), Screen::NewBot) => new_bot_screen(s, &k),
        (Some(_), Screen::Bot(slug)) => match s.bots.get(slug) {
            Some(bot) => bot_screen(s, &k, slug, bot),
            None => bots_screen(s, &k),
        },
    };
    let mut root = col()
        .w_full()
        .h_full()
        .pt(top)
        .pr(right)
        .pb(bottom)
        .pl(left)
        .fill(k.c.bg_base)
        .child(body);
    if let Some((msg, err)) = &s.toast {
        root = root.child(toast(&k, msg, *err));
    }
    rune_kit::root(root, Vec::new())
}

fn small(label: &str, v: ButtonVariant) -> Button {
    Button::new(label)
        .variant(v)
        .control_size(ControlSize::Small)
}

/// A screen's header: an optional back button, the title, and actions on the right.
fn header(k: &Kit, title: &str, back: bool, actions: Vec<El>) -> El {
    let mut r = row().w_full().h(52.0).px(12.0).gap(8.0).items_center();
    if back {
        r = r.child(
            small("‹ Bots", ButtonVariant::Ghost)
                .on_press(|s: &mut App| {
                    s.back();
                })
                .build(k),
        );
    }
    r = r.child(
        text(title.to_string())
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    for a in actions {
        r = r.child(a);
    }
    r.border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_muted)
}

fn scroller(child: El) -> El {
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(child)
}

fn text(content: impl Into<String>) -> El {
    rune::text(content)
        .selectable(true)
        .selection_style(rune::SelectionStyle::chromium())
}

fn muted(k: &Kit, t: impl Into<String>) -> El {
    text(t.into()).font(k.ty.ui).color(k.c.text_muted).wrap()
}

fn error_text(k: &Kit, t: impl Into<String>) -> El {
    text(t.into())
        .font(k.ty.small)
        .color(k.c.danger.fg)
        .wrap()
        .selectable(true)
}

fn connect_screen(s: &App, k: &Kit) -> El {
    let c = &s.connect;
    let mut body = col()
        .w_full()
        .padding(20.0)
        .gap(14.0)
        .child(text("dumBot").font(k.ty.body_medium).color(k.c.text_base))
        .child(muted(
            k,
            "Connect to your dumBot server to manage its bots. Install one with \
             `dumbot install-server` on a computer that stays on. The address is host or \
             host:port, or wss://… for a server behind a Cloudflare tunnel.",
        ))
        .child(
            TextInput::new(&c.addr)
                .label("Server address")
                .placeholder("192.168.1.20 or wss://bots.example.com")
                .width(None)
                .on_edit(|s: &mut App| &mut s.connect.addr)
                .on_submit(|s: &mut App, _| s.try_connect())
                .build(k),
        )
        .child(
            Button::new(if c.busy && c.code.is_none() {
                "Connecting…"
            } else {
                "Connect"
            })
            .variant(ButtonVariant::Contrast)
            .disabled(c.busy || c.code.is_some())
            .on_press(|s: &mut App| s.try_connect())
            .build(k),
        );
    if let Some(code) = &c.code {
        let cmd = format!("dumbot server approve {code}");
        body = body.child(
            col()
                .w_full()
                .gap(8.0)
                .padding(12.0)
                .radius(10.0)
                .fill(k.c.layer_01)
                .child(muted(
                    k,
                    "The server doesn't know this phone yet. Ask the server's owner to approve it, or run this on the server:",
                ))
                .child(
                    text(cmd.clone())
                        .font(k.ty.mono)
                        .color(k.c.text_base)
                        .selectable(true)
                        .wrap(),
                )
                .child(
                    small("Copy", ButtonVariant::Outline)
                        .on_press_tx(move |_: &mut App, tx| tx.copy(cmd.clone()))
                        .build(k),
                )
                .child(
                    row()
                        .gap(8.0)
                        .items_center()
                        .child(Spinner::new().build(k))
                        .child(
                            text("Waiting for approval…")
                                .font(k.ty.small)
                                .color(k.c.text_faint),
                        ),
                ),
        );
    }
    if let Some(e) = &c.error {
        body = body.child(error_text(k, e.clone()));
    }
    scroller(body)
}

fn bots_screen(s: &App, k: &Kit) -> El {
    let now = bots::now();
    let new = small("New bot", ButtonVariant::Contrast)
        .on_press(|s: &mut App| s.screen = Screen::NewBot)
        .build(k);
    let mut list = col().w_full().padding(12.0).gap(8.0);
    if let Some(e) = &s.server_error {
        list = list.child(error_text(k, format!("Can't reach the server: {e}")));
    }
    if let Some(b) = &s.browser
        && !b.handoffs.is_empty()
    {
        let what: Vec<&str> = b
            .handoffs
            .iter()
            .map(|h| {
                if h.title.is_empty() {
                    h.url.as_str()
                } else {
                    h.title.as_str()
                }
            })
            .collect();
        list = list.child(
            col()
                .w_full()
                .padding(12.0)
                .gap(8.0)
                .radius(10.0)
                .fill(k.c.warning.bg)
                .child(
                    text(format!(
                        "A bot needs you in the server browser: {}",
                        what.join(", ")
                    ))
                    .font(k.ty.ui)
                    .color(k.c.warning.fg)
                    .wrap(),
                )
                .child(
                    small("Open server browser", ButtonVariant::Contrast)
                        .on_press(|s: &mut App| s.open_server_browser())
                        .build(k),
                ),
        );
    }
    if !s.loaded && s.server_error.is_none() {
        list = list.child(muted(k, "Loading bots…"));
    } else if s.bots.is_empty() && s.server_error.is_none() {
        list = list.child(muted(k, "No bots yet. Tap New bot to make one."));
    }
    for (slug, bot) in &s.bots {
        let status = if let Some(step) = s.starting.get(slug) {
            format!("Starting: {step}")
        } else if s.is_running(bot) {
            "Running".to_string()
        } else {
            schedule::next_line(bot, now)
        };
        let slug2 = slug.clone();
        list = list.child(
            col()
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(4.0)
                .radius(10.0)
                .fill(k.c.layer_01)
                .role("button")
                .label(bot.name.clone())
                .focusable(true)
                .on_press(move |s: &mut App| s.open_bot(&slug2))
                .child(
                    text(bot.name.clone())
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base)
                        .truncate(),
                )
                .child(
                    text(status)
                        .font(k.ty.small)
                        .color(k.c.text_faint)
                        .truncate(),
                )
                .key(format!("bot/{slug}")),
        );
    }
    if s.me_root {
        list = list.child(setting_row(
            k,
            "Default model",
            s.model_name(s.default_model.as_ref(), "opencode default"),
            |s: &mut App| s.open_picker(None),
        ));
    }
    if let Some(b) = &s.browser {
        let value = match (b.handoffs.len(), &b.problem) {
            (n, _) if n > 0 => format!("{n} waiting"),
            (_, Some(p)) => p.clone(),
            _ => "Open".to_string(),
        };
        list = list.child(setting_row(k, "Server browser", value, |s: &mut App| {
            s.open_server_browser()
        }));
    }
    let server = s
        .store
        .remote
        .as_ref()
        .map_or(String::new(), |r| r.addr.clone());
    list = list.child(
        row()
            .w_full()
            .pt(12.0)
            .gap(8.0)
            .items_center()
            .child(
                text(server)
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                small("Disconnect", ButtonVariant::GhostFaint)
                    .on_press(|s: &mut App| s.disconnect())
                    .build(k),
            ),
    );
    col()
        .w_full()
        .h_full()
        .child(header(k, "Bots", false, vec![new]))
        .child(scroller(list))
}

fn new_bot_screen(s: &App, k: &Kit) -> El {
    let body = col()
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .child(muted(
            k,
            "Give it a name and say what it's for. Its first run works out how to do the job, \
             rewrites its own instructions and picks its schedule.",
        ))
        .child(
            TextInput::new(&s.new_name)
                .label("Name")
                .placeholder("Inbox triager")
                .width(None)
                .on_edit(|s: &mut App| &mut s.new_name)
                .build(k),
        )
        .child(
            TextArea::new(&s.new_purpose)
                .label("Purpose")
                .placeholder("Every morning, check my Gmail, archive newsletters and summarize what needs a reply")
                .auto_grow(4, 12)
                .width(None)
                .on_edit(|s: &mut App| &mut s.new_purpose)
                .build(k),
        )
        .child(
            Button::new(if s.busy { "Creating…" } else { "Create and run" })
                .variant(ButtonVariant::Contrast)
                .disabled(s.busy || s.new_purpose.text.trim().is_empty())
                .on_press(|s: &mut App| s.create_bot())
                .build(k),
        );
    col()
        .w_full()
        .h_full()
        .child(header(k, "New bot", true, Vec::new()))
        .child(scroller(body))
}

/// Renames the open bot: the current name, a field for the new one, and Rename.
fn rename_screen(s: &App, k: &Kit) -> El {
    let Some(edit) = &s.rename else {
        return el();
    };
    let body = col()
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .child(
            TextInput::new(edit)
                .label("Name")
                .placeholder("Inbox triager")
                .width(None)
                .on_edit(|s: &mut App| s.rename.as_mut().expect("rename open"))
                .build(k),
        )
        .child(
            Button::new("Rename")
                .variant(ButtonVariant::Contrast)
                .disabled(edit.text.trim().is_empty())
                .on_press(|s: &mut App| s.rename_bot())
                .build(k),
        );
    col()
        .w_full()
        .h_full()
        .child(header(k, "Rename bot", true, Vec::new()))
        .child(scroller(body))
}

/// The "Run now" prompt: what the run should focus on before it starts.
fn run_prompt_screen(s: &App, k: &Kit) -> El {
    let Some((slug, edit)) = &s.run_prompt else {
        return el();
    };
    let name = s.bots.get(slug).map_or(slug.as_str(), |b| b.name.as_str());
    let area = TextArea::new(edit)
        .placeholder("What should this run focus on?")
        .auto_grow(3, 10)
        .width(None)
        .on_edit(|s: &mut App| &mut s.run_prompt.as_mut().expect("run prompt open").1)
        .build(k);
    let body = col()
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .child(muted(
            k,
            "What you type becomes your message to the bot. Leave it empty to start a plain run.",
        ))
        .child(area)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .on_press(|s: &mut App| s.run_prompt = None)
                        .build(k),
                )
                .child(
                    Button::new("Start run")
                        .variant(ButtonVariant::Contrast)
                        .on_press(|s: &mut App| s.start_prompted_run())
                        .build(k),
                ),
        );
    col()
        .w_full()
        .h_full()
        .child(header(k, &format!("Run {name}"), true, Vec::new()))
        .child(scroller(body))
}

fn bot_screen(s: &App, k: &Kit, slug: &str, bot: &Bot) -> El {
    let delete = small("Delete", ButtonVariant::GhostFaint)
        .on_press(|s: &mut App| s.confirm_delete = true)
        .build(k);
    let tabs = SegmentedControl::new(
        &["Run", "Files", "Apps", "Settings"],
        Some(match s.tab {
            Tab::Run => 0,
            Tab::Files => 1,
            Tab::Apps => 2,
            Tab::Schedule => 3,
        }),
    )
    .width(None)
    .on_pick(|s: &mut App, i, _: &mut Tx| {
        s.tab = [Tab::Run, Tab::Files, Tab::Apps, Tab::Schedule][i];
    })
    .build(k);
    let mut screen = col()
        .w_full()
        .h_full()
        .child(header(k, &bot.name, true, vec![delete]))
        .child(row().w_full().px(12.0).py(8.0).child(tabs));
    if s.confirm_delete {
        screen = screen.child(
            col()
                .w_full()
                .mx(12.0)
                .padding(12.0)
                .gap(8.0)
                .radius(10.0)
                .fill(k.c.danger.bg)
                .child(
                    text(format!(
                        "Delete {}? Its folder and runs are removed from the server.",
                        bot.name
                    ))
                    .font(k.ty.ui)
                    .color(k.c.danger.fg)
                    .wrap(),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(
                            small("Delete", ButtonVariant::Danger)
                                .on_press(|s: &mut App| s.delete_bot())
                                .build(k),
                        )
                        .child(
                            small("Cancel", ButtonVariant::Ghost)
                                .on_press(|s: &mut App| s.confirm_delete = false)
                                .build(k),
                        ),
                ),
        );
    }
    match s.tab {
        Tab::Run => screen.child(run_tab(s, k, slug, bot)),
        Tab::Files => screen.child(files_tab(s, k)),
        Tab::Schedule => screen.child(schedule_tab(s, k, slug, bot)),
        Tab::Apps => screen.child(apps_tab(s, k)),
    }
}

fn run_tab(s: &App, k: &Kit, slug: &str, bot: &Bot) -> El {
    let id = s.session_id();
    let snap = id.as_ref().and_then(|id| s.chats.get(id));
    let running = snap.is_some_and(|c| c.running);
    let now = bots::now();
    let mut transcript = col().w_full().gap(10.0).padding(12.0);
    if let Some(r) = id
        .as_ref()
        .and_then(|id| bot.runs.iter().find(|r| &r.session == id))
    {
        let mut line = schedule::when(r.started, now);
        if let Some(u) = snap
            .map(|c| &c.usage)
            .or_else(|| r.usage.as_ref().filter(|u| u.input + u.output > 0))
        {
            line.push_str(&format!(" · {}", usage_line(u)));
        }
        transcript = transcript.child(
            text(line)
                .font(k.ty.small)
                .color(k.c.text_faint)
                .wrap()
                .key("usage"),
        );
    }
    // What this bot has used over all its runs, by model.
    for (key, u) in bot.usage.iter().filter(|(_, u)| u.input + u.output > 0) {
        transcript = transcript.child(
            text(format!("All runs · {}", usage_line(u)))
                .font(k.ty.small)
                .color(k.c.text_faint)
                .wrap()
                .key(format!("usage-total/{key}")),
        );
    }
    if let Some(step) = s.starting.get(slug) {
        transcript = transcript.child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(Spinner::new().build(k))
                .child(
                    text(format!("Starting: {step}"))
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .key("starting"),
        );
    }
    if let Some(e) = s.chat_error.as_ref().filter(|_| snap.is_none()) {
        transcript = transcript.child(error_text(k, format!("Can't read this run: {e}")));
    }
    match snap {
        None if s.starting.contains_key(slug) => {}
        None if id.is_none() => {
            transcript = transcript.child(muted(
                k,
                "This bot hasn't run yet. Run it now, or message it below to start a run with your message.",
            ));
        }
        None => transcript = transcript.child(Spinner::new().build(k)),
        Some(snap) => {
            for (i, e) in snap.entries.iter().enumerate() {
                let e = match e {
                    Entry::User(t) if t.starts_with(bots::RUN_PREFIX) => {
                        let first = t.lines().next().unwrap_or_default();
                        transcript = transcript.child(
                            text(first.trim_start_matches(bots::RUN_PREFIX).to_string())
                                .font(k.ty.small_medium)
                                .color(k.c.text_faint)
                                .wrap()
                                .key(format!("r{i}")),
                        );
                        match t.split_once(bots::MESSAGE_MARK) {
                            Some((_, m)) => Entry::User(m.to_string()),
                            None => continue,
                        }
                    }
                    e => e.clone(),
                };
                transcript = transcript.child(entry(k, &e).key(format!("e{i}")));
            }
            for p in &snap.permissions {
                transcript = transcript.child(permission(k, p));
            }
            for f in &snap.forms {
                transcript = transcript.child(question(s, k, f));
            }
            if running {
                transcript = transcript.child(
                    row()
                        .gap(8.0)
                        .items_center()
                        .child(Spinner::new().build(k))
                        .child(text("Working…").font(k.ty.small).color(k.c.text_faint)),
                );
            }
        }
    }
    // Messages sent that the run hasn't taken yet: subdued until it does.
    if let Some(msgs) = id.as_ref().and_then(|id| s.pending.get(id)) {
        for (i, m) in msgs.iter().enumerate() {
            transcript = transcript.child(queued(k, m, running).key(format!("q{i}")));
        }
    }
    let mut actions = row().w_full().gap(6.0).items_center();
    if bot.runs.len() > 1 {
        actions = actions.child(
            small("Older run", ButtonVariant::Ghost)
                .on_press(|s: &mut App| s.step_run(-1))
                .build(k),
        );
        actions = actions.child(
            small("Newer", ButtonVariant::Ghost)
                .on_press(|s: &mut App| s.step_run(1))
                .build(k),
        );
    }
    actions = actions.child(row().grow(1.0));
    if running {
        actions = actions.child(
            small("Stop", ButtonVariant::Danger)
                .on_press(|s: &mut App| s.session_call(SessionAction::Interrupt))
                .build(k),
        );
    } else {
        actions = actions.child(
            small("Run now", ButtonVariant::Outline)
                .disabled(s.starting.contains_key(slug))
                .on_press(|s: &mut App| s.prompt_run())
                .build(k),
        );
    }
    actions = actions.child(
        small("Send", ButtonVariant::Contrast)
            .disabled(s.busy || s.composer.text.trim().is_empty())
            .on_press(|s: &mut App| s.send_composer())
            .build(k),
    );
    let composer = col()
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_muted)
        .child(
            TextArea::new(&s.composer)
                .placeholder("Message this run…")
                .auto_grow(1, 6)
                .width(None)
                .on_edit(|s: &mut App| &mut s.composer)
                .build(k),
        )
        .child(actions);
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(transcript),
        )
        .child(composer)
}

impl App {
    /// Shows an older (`-1`) or newer (`1`) run of the bot.
    fn step_run(&mut self, by: isize) {
        let Some(bot) = self.bot() else { return };
        let current = self.session_id();
        let i = bot
            .runs
            .iter()
            .position(|r| Some(&r.session) == current.as_ref())
            .unwrap_or(0);
        let j = (i as isize + by).clamp(0, bot.runs.len() as isize - 1) as usize;
        self.run = bot.runs.get(j).map(|r| r.session.clone());
        self.next_chat_poll = 0.0;
    }
}

fn files_tab(s: &App, k: &Kit) -> El {
    let mut names = row().w_full().gap(6.0).flex_wrap();
    for (name, _) in &s.files {
        let n = name.clone();
        let v = if s.file.as_ref() == Some(name) {
            ButtonVariant::Contrast
        } else {
            ButtonVariant::Outline
        };
        names = names.child(
            small(name, v)
                .on_press(move |s: &mut App| {
                    if s.file.as_ref() != Some(&n) {
                        s.file = Some(n.clone());
                        s.file_edit = None;
                    }
                })
                .build(k),
        );
    }
    let editing = s
        .file_edit
        .as_ref()
        .filter(|e| s.selected() == Some(e.slug.as_str()) && s.file.as_ref() == Some(&e.path));
    let mut body = col().w_full().padding(12.0).gap(12.0).child(names);
    match s.files.iter().find(|f| Some(&f.0) == s.file.as_ref()) {
        Some((path, content)) => {
            if let Some(fe) = editing {
                body = body
                    .child(
                        row()
                            .w_full()
                            .gap(8.0)
                            .child(row().grow(1.0))
                            .child(
                                small("Cancel", ButtonVariant::Ghost)
                                    .disabled(fe.saving)
                                    .on_press(|s: &mut App| s.file_edit = None)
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
                            ),
                    )
                    .child(
                        TextArea::new(&fe.edit)
                            .width(None)
                            .rows(16)
                            .disabled(fe.saving)
                            .on_edit(|s: &mut App| {
                                &mut s.file_edit.as_mut().expect("editing file").edit
                            })
                            .build(k),
                    );
            } else {
                if bots::is_editable(path) {
                    let p = path.clone();
                    body = body.child(
                        row().w_full().child(row().grow(1.0)).child(
                            small("Edit", ButtonVariant::Outline)
                                .on_press(move |s: &mut App| s.edit_file(p.clone()))
                                .build(k),
                        ),
                    );
                }
                body = body.child(
                    Markdown::new(content.clone())
                        .selectable(true)
                        .on_link_tx(|_s: &mut App, url, tx| {
                            let _ = tx.open_url(url);
                        })
                        .build(k),
                );
            }
        }
        None if s.files.is_empty() => {
            body = body.child(match &s.files_error {
                Some(e) => error_text(k, format!("Can't read the bot's files: {e}")),
                None => Spinner::new().build(k),
            })
        }
        None => {}
    }
    scroller(body)
}

fn apps_tab(s: &App, k: &Kit) -> El {
    let mut list = col().w_full().gap(10.0);
    if s.apps.is_empty() {
        list = list.child(muted(
            k,
            "No apps yet. The bot publishes pages and apps with `dumbot publish`.",
        ));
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
                .radius(10.0)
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
    scroller(col().w_full().padding(12.0).gap(10.0).child(list))
}

fn schedule_tab(s: &App, k: &Kit, slug: &str, bot: &Bot) -> El {
    let now = bots::now();
    let default = format!(
        "Default ({})",
        s.model_name(s.default_model.as_ref(), "opencode default")
    );
    let slug = slug.to_string();
    let mut list = col()
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .child(setting_row(k, "Name", bot.name.clone(), |s: &mut App| {
            s.open_rename()
        }))
        .child(setting_row(
            k,
            "Model",
            s.model_name(bot.model.as_ref(), &default),
            move |s: &mut App| s.open_picker(Some(slug.clone())),
        ));
    list = list.child(
        text("Schedule")
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
            .key("sched-title"),
    );
    list = list.child(muted(k, schedule::describe(bot, now)));
    let items = schedule::items(bot);
    if items.is_empty() {
        list = list.child(muted(
            k,
            "No wake-ups. The bot runs only when you start it, until it schedules itself.",
        ));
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
                .radius(10.0)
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
    list = list.child(wakeup_form(s, k));
    scroller(list)
}

/// `15.7k in · 33 out · $0.002`.
fn usage_line(u: &opencode::Usage) -> String {
    let n = |v: u64| match v {
        0..1_000 => v.to_string(),
        1_000..1_000_000 => format!("{:.1}k", v as f64 / 1e3),
        _ => format!("{:.2}M", v as f64 / 1e6),
    };
    let mut line = format!(
        "{} in · {} out",
        n(u.input + u.cache_read + u.cache_write),
        n(u.output + u.reasoning)
    );
    if let Some(m) = &u.model {
        line = format!("{} · {line}", m.id);
    }
    if u.cost > 0.0 {
        line.push_str(&format!(" · ${:.3}", u.cost));
    }
    line
}

fn entry(k: &Kit, e: &Entry) -> El {
    match e {
        Entry::User(t) => row().w_full().child(row().grow(1.0)).child(
            col()
                .max_w(300.0)
                .px(12.0)
                .py(8.0)
                .radius(10.0)
                .fill(k.c.bg_accent)
                .child(user_text(k, t, k.c.text_base)),
        ),
        Entry::Text(t) => col().w_full().child(
            Markdown::new(t.clone())
                .selectable(true)
                .on_link_tx(|_s: &mut App, url, tx| {
                    let _ = tx.open_url(url);
                })
                .build(k),
        ),
        Entry::Reasoning(t) => text(t.clone())
            .font(k.ty.small)
            .color(k.c.text_faint)
            .wrap()
            .max_lines(3),
        Entry::Tool {
            name,
            summary,
            status,
        } => {
            let ink = if status == "error" {
                k.c.danger.fg
            } else {
                k.c.text_muted
            };
            row()
                .w_full()
                .gap(6.0)
                .child(text(format!("▸ {name}")).font(k.ty.small_medium).color(ink))
                .child(
                    text(summary.clone())
                        .font(k.ty.mono)
                        .color(k.c.text_faint)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
        }
        Entry::Shell { command, status } => text(format!("$ {command}  ({status})"))
            .font(k.ty.mono)
            .color(k.c.text_muted)
            .truncate(),
        Entry::Error(e) => error_text(k, e.clone()),
    }
}

/// A message the user sent that the run hasn't taken yet: subdued, and marked queued while
/// it works, until it lands in the transcript.
fn queued(k: &Kit, m: &Queued, running: bool) -> El {
    row().w_full().child(row().grow(1.0)).child(
        col()
            .max_w(300.0)
            .px(12.0)
            .py(8.0)
            .gap(4.0)
            .radius(10.0)
            .fill(k.c.layer_01)
            .child(user_text(k, &m.text, k.c.text_muted))
            .child(
                text(if running {
                    "queued until this run finishes"
                } else {
                    "sending…"
                })
                .font(k.ty.small)
                .color(k.c.text_faint),
            ),
    )
}

/// The user's own words in a bubble: bare web addresses become links that open outside the app.
fn user_text(k: &Kit, t: &str, color: rune::Color) -> El {
    let mut e = text(t.to_string())
        .font(k.ty.body)
        .color(color)
        .wrap()
        .selectable(true);
    for (span, url) in opencode::url_spans(t) {
        e = e.link(Link::new(span, url));
    }
    e.on_link(|_s: &mut App, url, tx| {
        let _ = tx.open_url(url);
    })
}

fn permission(k: &Kit, p: &opencode::Permission) -> El {
    let btn = |label: &'static str, decision: &'static str, v: ButtonVariant| {
        let id = p.id.clone();
        small(label, v)
            .on_press(move |s: &mut App| {
                s.session_call(SessionAction::Permission {
                    request: id.clone(),
                    decision: decision.into(),
                })
            })
            .build(k)
    };
    let what = if p.message.is_empty() {
        format!("{}: {}", p.action, p.resources.join(", "))
    } else {
        p.message.clone()
    };
    col()
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(k.c.warning.bg)
        .child(
            text(format!("Permission requested — {what}"))
                .font(k.ty.ui)
                .color(k.c.warning.fg)
                .wrap(),
        )
        .child(
            row()
                .gap(6.0)
                .flex_wrap()
                .child(btn("Allow once", "once", ButtonVariant::Contrast))
                .child(btn("Always", "always", ButtonVariant::Outline))
                .child(btn("Reject", "reject", ButtonVariant::Ghost)),
        )
        .key(format!("perm/{}", p.id))
}

/// A question from the agent: its fields (options to tap, text to type) and Send.
fn question(s: &App, k: &Kit, f: &opencode::Form) -> El {
    let id = |key: &str| format!("{}/{key}", f.id);
    let picks = |key: &str| s.form_picks.get(&id(key)).cloned();
    let typed = |key: &str| {
        s.form_text
            .get(&id(key))
            .map(|t| t.text.clone())
            .unwrap_or_default()
    };
    let title = if f.title.is_empty() {
        "The bot has a question".to_string()
    } else {
        f.title.clone()
    };
    let mut card = col()
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(k.c.warning.bg)
        .child(
            text(title)
                .font(k.ty.ui_medium)
                .color(k.c.warning.fg)
                .wrap(),
        );
    let blank = TextEdit::new("");
    for field in f.shown(&picks, &typed) {
        let fid = id(&field.key);
        let mut label = field.label().to_string();
        if field.required {
            label.push_str(" *");
        }
        card = card.child(text(label).font(k.ty.ui).color(k.c.warning.fg).wrap());
        if !field.description.is_empty() {
            card = card.child(
                text(field.description.clone())
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .wrap(),
            );
        }
        if field.kind == "external" {
            card = card.child(
                text(field.url.clone())
                    .font(k.ty.small)
                    .color(k.c.text_base)
                    .wrap(),
            );
            continue;
        }
        let options: Vec<(String, String)> = if field.kind == "boolean" {
            vec![("true".into(), "Yes".into()), ("false".into(), "No".into())]
        } else {
            field
                .options
                .iter()
                .map(|o| (o.value.clone(), o.label.clone()))
                .collect()
        };
        if !options.is_empty() {
            let picked = field.picked(s.form_picks.get(&fid));
            let mut opts = row().w_full().gap(6.0).flex_wrap();
            for (value, label) in options {
                let on = picked.contains(&value);
                let (field, fid) = (field.clone(), fid.clone());
                opts = opts.child(
                    small(
                        &label,
                        if on {
                            ButtonVariant::Contrast
                        } else {
                            ButtonVariant::Outline
                        },
                    )
                    .on_press(move |s: &mut App| {
                        let p = field.pick(s.form_picks.get(&fid), &value);
                        s.form_picks.insert(fid.clone(), p);
                    })
                    .build(k),
                );
            }
            card = card.child(opts);
        }
        if field.typed() {
            let placeholder = field.hint();
            let fid = fid.clone();
            card = card.child(
                TextInput::new(s.form_text.get(&fid).unwrap_or(&blank))
                    .placeholder(&placeholder)
                    .width(None)
                    .on_edit(move |s: &mut App| {
                        s.form_text
                            .entry(fid.clone())
                            .or_insert_with(|| TextEdit::new(""))
                    })
                    .build(k),
            );
        }
    }
    let (send, dismiss) = (f.clone(), f.id.clone());
    card.child(
        row()
            .gap(6.0)
            .flex_wrap()
            .child(
                small("Send answer", ButtonVariant::Contrast)
                    .disabled(s.busy)
                    .on_press(move |s: &mut App| s.answer_form(&send))
                    .build(k),
            )
            .child(
                small("Dismiss", ButtonVariant::Ghost)
                    .disabled(s.busy)
                    .on_press(move |s: &mut App| {
                        s.session_call(SessionAction::Dismiss {
                            form: dismiss.clone(),
                        })
                    })
                    .build(k),
            ),
    )
    .key(format!("form/{}", f.id))
}

fn toast(k: &Kit, msg: &str, error: bool) -> El {
    let c = if error { &k.c.danger } else { &k.c.success };
    let card = row()
        .key("toast")
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .radius(10.0)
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
        )
        .on_press(|s: &mut App| s.toast = None)
        .pin(None, Some(12.0), Some(24.0), Some(12.0));
    k.elevate(card, &k.elevation.overlay)
}

/// Where this app keeps its key and the server it's paired with: the app's own storage.
fn use_app_storage() {
    let dir = if cfg!(target_os = "android") {
        // The process is named after the package; its private files live under it.
        let cmdline = std::fs::read("/proc/self/cmdline").unwrap_or_default();
        let pkg = String::from_utf8_lossy(cmdline.split(|b| *b == 0).next().unwrap_or_default())
            .to_string();
        Some(std::path::PathBuf::from(format!(
            "/data/data/{pkg}/files/dumbot"
        )))
    } else if cfg!(target_os = "ios") {
        std::env::var_os("HOME")
            .map(|h| std::path::PathBuf::from(h).join("Library/Application Support/dumbot"))
    } else {
        None
    };
    if let Some(dir) = dir
        && std::env::var_os("DUMBOT_DATA_DIR").is_none()
    {
        // SAFETY: at startup, before any other thread reads the environment.
        unsafe { std::env::set_var("DUMBOT_DATA_DIR", dir) };
    }
}

fn demo(s: &mut App) {
    s.loaded = true;
    s.backend = Some(Backend::Remote(Server {
        addr: "home.lan:7457".into(),
        fingerprint: None,
    }));
    s.store.remote = Some(Server {
        addr: "home.lan:7457".into(),
        fingerprint: None,
    });
    let bot = |name: &str| Bot {
        name: name.into(),
        every: Some(6 * 3600),
        every_next: Some(bots::now() + 3600),
        ..Bot::default()
    };
    s.bots.insert("inbox-triager".into(), bot("Inbox triager"));
    s.bots
        .insert("fantasy-football".into(), bot("Fantasy football"));
    s.starting
        .insert("fantasy-football".into(), "Building the bot image".into());
    s.models = vec![
        (
            "anthropic/claude-sonnet-4-5".into(),
            "Claude Sonnet 4.5".into(),
            "Anthropic".into(),
        ),
        ("openai/gpt-5".into(), "GPT-5".into(), "OpenAI".into()),
    ];
    s.default_model = ModelRef::parse("openai/gpt-5");
    if let Some(b) = s.bots.get_mut("inbox-triager") {
        b.model = ModelRef::parse("anthropic/claude-sonnet-4-5");
    }
}

fn spec() -> AppSpec<App> {
    AppSpec {
        scenes: &[
            ("connect", |s: &mut App| {
                s.backend = None;
                s.connect.addr = TextEdit::new("home.lan");
                s.connect.code = Some("ABCD-EFGH".into());
            }),
            ("bots", demo),
            ("new-bot", |s: &mut App| {
                demo(s);
                s.screen = Screen::NewBot;
            }),
            ("settings", |s: &mut App| {
                demo(s);
                s.screen = Screen::Bot("inbox-triager".into());
                s.tab = Tab::Schedule;
            }),
            ("weekly", |s: &mut App| {
                demo(s);
                s.screen = Screen::Bot("inbox-triager".into());
                s.tab = Tab::Schedule;
                s.sched.kind = 1;
                s.sched.days = [true, true, true, true, true, false, false];
            }),
            ("models", |s: &mut App| {
                demo(s);
                s.screen = Screen::Bot("inbox-triager".into());
                s.picker = Some(Some("inbox-triager".into()));
            }),
            ("rename", |s: &mut App| {
                demo(s);
                s.screen = Screen::Bot("inbox-triager".into());
                s.open_rename();
            }),
            ("bot", |s: &mut App| {
                demo(s);
                s.screen = Screen::Bot("inbox-triager".into());
            }),
        ],
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        ..AppSpec::new("dumBot", (390.0, 844.0), init, view)
    }
}

/// Android (through Rune's own host) and the desktop preview. iOS starts from its shell
/// instead (see `ios`).
pub fn start() {
    use_app_storage();
    rune::App::new(spec()).run();
}

rune::android_main!(start);

/// A tappable row: a label, its value and a chevron.
fn setting_row(k: &Kit, label: &str, value: String, press: impl Fn(&mut App) + 'static) -> El {
    row()
        .w_full()
        .px(14.0)
        .py(12.0)
        .gap(8.0)
        .items_center()
        .radius(10.0)
        .fill(k.c.layer_01)
        .role("button")
        .label(format!("{label}: {value}"))
        .focusable(true)
        .on_press(press)
        .child(
            text(label.to_string())
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(row().grow(1.0))
        .child(
            text(value)
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .truncate()
                .min_w(0.0)
                .shrink(),
        )
        .child(text("›").font(k.ty.ui).color(k.c.text_faint))
        .key(format!("setting/{label}"))
}

/// Picks a bot's model or the default model, from the server's models, with a search.
fn model_screen(s: &App, k: &Kit) -> El {
    let Some(target) = &s.picker else {
        return el();
    };
    let (title, none, current) = match target {
        Some(slug) => (
            "Bot model",
            "Default model",
            s.bots.get(slug).and_then(|b| b.model.as_ref()),
        ),
        None => (
            "Default model",
            "opencode default",
            s.default_model.as_ref(),
        ),
    };
    let current = current.map(ModelRef::key).unwrap_or_default();
    let q = s.model_search.text.trim().to_lowercase();
    let mut list = col().w_full().padding(12.0).gap(4.0);
    let option = |key: &str, name: &str, detail: &str| {
        let key2 = key.to_string();
        let on = key == current;
        let mut info = col().grow(1.0).min_w(0.0).gap(2.0).child(
            text(name.to_string())
                .font(if on { k.ty.ui_medium } else { k.ty.ui })
                .color(k.c.text_base)
                .truncate(),
        );
        if !detail.is_empty() {
            info = info.child(
                text(detail.to_string())
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .w_full()
                    .wrap(),
            );
        }
        let mut r = row()
            .w_full()
            .px(12.0)
            .py(10.0)
            .gap(8.0)
            .items_center()
            .radius(8.0)
            .role("button")
            .label(name.to_string())
            .description(detail)
            .focusable(true)
            .on_press(move |s: &mut App| s.choose_model(&key2))
            .child(info);
        if on {
            r = r
                .fill(k.c.layer_01)
                .child(text("✓").font(k.ty.ui_medium).color(k.c.text_base));
        }
        r.key(format!("model/{key}"))
    };
    if q.is_empty() {
        list = list.child(option("", none, ""));
    }
    let mut shown = 0;
    for (key, name, provider) in &s.models {
        if !q.is_empty()
            && ![key, name, provider]
                .iter()
                .any(|t| t.to_lowercase().contains(&q))
        {
            continue;
        }
        shown += 1;
        list = list.child(option(key, name, provider));
    }
    if s.models.is_empty() {
        list = list.child(
            row()
                .gap(8.0)
                .padding(12.0)
                .items_center()
                .child(Spinner::new().build(k))
                .child(muted(
                    k,
                    "Loading models… (a bot's container has to be running)",
                )),
        );
    } else if shown == 0 {
        list = list.child(muted(k, "No models match."));
    }
    let cancel = small("Cancel", ButtonVariant::Ghost)
        .on_press(|s: &mut App| s.picker = None)
        .build(k);
    col()
        .w_full()
        .h_full()
        .child(header(k, title, false, vec![cancel]))
        .child(
            row().w_full().px(12.0).pt(8.0).child(
                TextInput::new(&s.model_search)
                    .placeholder("Search models")
                    .width(None)
                    .on_edit(|s: &mut App| &mut s.model_search)
                    .build(k),
            ),
        )
        .child(scroller(list))
}

fn wakeup_form(s: &App, k: &Kit) -> El {
    let now = bots::now();
    let f = &s.sched;
    let choice = |label: String, on: bool, press: Box<dyn Fn(&mut App)>| {
        small(
            &label,
            if on {
                ButtonVariant::Contrast
            } else {
                ButtonVariant::Outline
            },
        )
        .on_press(move |s: &mut App| press(s))
        .build(k)
    };
    let label = |t: &str| {
        text(t.to_string())
            .font(k.ty.small_medium)
            .color(k.c.text_muted)
    };
    let time = TextInput::new(&f.time)
        .placeholder("HH:MM")
        .width(Some(100.0))
        .on_edit(|s: &mut App| &mut s.sched.time)
        .build(k);
    let mut form = col()
        .w_full()
        .mt(8.0)
        .padding(12.0)
        .gap(10.0)
        .radius(10.0)
        .fill(k.c.layer_01)
        .child(
            text("Add a wake-up")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(
            SegmentedControl::new(&["Once", "Weekly", "Repeating"], Some(f.kind))
                .width(None)
                .on_pick(|s: &mut App, i, _: &mut Tx| s.sched.kind = i)
                .build(k),
        );
    match f.kind {
        0 => {
            let mut days = row().w_full().gap(6.0).flex_wrap();
            for d in 0..7 {
                days = days.child(choice(
                    schedule::day_label(d as i64, now),
                    f.day == d,
                    Box::new(move |s| s.sched.day = d),
                ));
            }
            form = form
                .child(label("Day"))
                .child(days)
                .child(label("Time"))
                .child(time);
        }
        1 => {
            let mut days = row().w_full().gap(6.0).flex_wrap();
            for (d, name) in DAY_NAMES.iter().enumerate() {
                days = days.child(choice(
                    name.to_string(),
                    f.days[d],
                    Box::new(move |s| s.sched.days[d] ^= true),
                ));
            }
            let preset = |l: &'static str, d: [bool; 7]| {
                small(l, ButtonVariant::Ghost)
                    .on_press(move |s: &mut App| s.sched.days = d)
                    .build(k)
            };
            form = form
                .child(label("Days"))
                .child(days)
                .child(
                    row()
                        .gap(4.0)
                        .flex_wrap()
                        .child(preset(
                            "Weekdays",
                            [true, true, true, true, true, false, false],
                        ))
                        .child(preset(
                            "Weekends",
                            [false, false, false, false, false, true, true],
                        ))
                        .child(preset("Every day", [true; 7])),
                )
                .child(label("Time"))
                .child(time)
                .child(muted(
                    k,
                    format!(
                        "Enter days and times in {}. Listed times are local at the next wake-up.",
                        schedule::rule_input_zone()
                    ),
                ));
        }
        _ => {
            let n = TextInput::new(&f.every)
                .width(Some(80.0))
                .on_edit(|s: &mut App| &mut s.sched.every)
                .build(k);
            let unit = SegmentedControl::new(&UNITS.map(|u| u.0), Some(f.unit))
                .width(None)
                .on_pick(|s: &mut App, i, _: &mut Tx| s.sched.unit = i)
                .build(k);
            form = form.child(label("Every")).child(n).child(unit);
        }
    }
    form.child(label("Note"))
        .child(
            TextInput::new(&f.note)
                .placeholder("Optional: what this run should do")
                .width(None)
                .on_edit(|s: &mut App| &mut s.sched.note)
                .on_submit(|s: &mut App, _| s.add_wakeup())
                .build(k),
        )
        .child(
            Button::new("Add wake-up")
                .variant(ButtonVariant::Contrast)
                .on_press(|s: &mut App| s.add_wakeup())
                .build(k),
        )
        .key("wake-form")
}
