//! Bots on disk. Each is a folder, `~/.local/share/dumbot/bots/<slug>/`, holding:
//!
//! - `AGENTS.md`: the bot's identity and instructions. Runs use the folder as their working
//!   directory, so opencode loads it into every session, and the bot rewrites it as it changes.
//! - `memory/`: any other markdown state the bot keeps.
//! - `.opencode/`: the bot's own skills and subagents, plus dumBot's (see `MANAGED`).
//! - `bot.json`: dumBot's record of the bot's model, schedule and runs. Bots change their
//!   schedule through `dumbot wake`, never by editing it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::messages::Message;
use crate::opencode::Usage;
use crate::store::{self, ModelRef};

/// How many past runs a bot remembers.
const MAX_RUNS: usize = 50;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Bot {
    pub name: String,
    /// Overrides the app's default model.
    #[serde(default)]
    pub model: Option<ModelRef>,
    /// A one-off wake-up, in Unix seconds.
    #[serde(default)]
    pub next_run: Option<i64>,
    /// An interval: wake every this many seconds.
    #[serde(default)]
    pub every: Option<i64>,
    /// The interval's next tick.
    #[serde(default)]
    pub every_next: Option<i64>,
    /// The interval's note.
    #[serde(default)]
    pub every_note: Option<String>,
    /// Weekly wake-ups (`on wed,thu at 19:00`).
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// The last scheduled wake-up (or when the rules last changed): rules fire for times after it.
    #[serde(default)]
    pub last_wake: Option<i64>,
    /// The one-off wake-up's note: what that run should do.
    #[serde(default)]
    pub note: Option<String>,
    /// Oldest first.
    #[serde(default)]
    pub runs: Vec<Run>,
    /// Tokens and cost over everything the bot has run, by `provider/id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub usage: BTreeMap<String, Usage>,
    /// What the bot's container gets besides opencode.
    #[serde(default, skip_serializing_if = "Sandbox::is_empty")]
    pub sandbox: Sandbox,
    /// Bots this bot can message, by slug.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub peers: BTreeSet<String>,
}

/// The optional parts of a bot's container, all opt-in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sandbox {
    /// Tools set up from the host's own (`gh`, `browse`); see `container::TOOLS`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// MCP servers from the host's opencode config, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<String>,
    /// More host folders, mounted read-write at the same path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<String>,
}

impl Sandbox {
    pub fn is_empty(&self) -> bool {
        self == &Sandbox::default()
    }

    pub fn has_tool(&self, id: &str) -> bool {
        self.tools.iter().any(|t| t == id)
    }
}

/// A weekly wake-up: these days at this local time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// 0 is Monday.
    pub days: Vec<u8>,
    /// `HH:MM`, local time.
    pub time: String,
    /// What runs woken by this rule should do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// The opencode session.
    pub session: String,
    pub started: i64,
    pub reason: String,
    /// What it used, recorded once it has finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

impl Bot {
    pub fn due(&self, now: i64) -> bool {
        crate::schedule::next(self, now).is_some_and(|t| t <= now)
    }

    pub fn last_session(&self) -> Option<&str> {
        self.runs.last().map(|r| r.session.as_str())
    }

    /// Notes what a finished run used on the run, and adds it into the per-model totals.
    /// Idempotent: a run that already has its usage stays as it is, so a second sweep
    /// racing the first can't count it twice.
    pub fn record_usage(&mut self, session: &str, usage: Usage) {
        let Some(run) = self.runs.iter_mut().rev().find(|r| r.session == session) else {
            return;
        };
        if run.usage.is_some() {
            return;
        }
        run.usage = Some(usage.clone());
        let Some(key) = usage.model.as_ref().map(|m| m.key()) else {
            return;
        };
        let total = self.usage.entry(key).or_default();
        total.model = usage.model;
        total.input += usage.input;
        total.output += usage.output;
        total.reasoning += usage.reasoning;
        total.cache_read += usage.cache_read;
        total.cache_write += usage.cache_write;
        total.cost += usage.cost;
    }
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn bots_dir() -> PathBuf {
    store::data_dir().join("bots")
}

pub fn dir(slug: &str) -> PathBuf {
    bots_dir().join(slug)
}

fn config_path(slug: &str) -> PathBuf {
    dir(slug).join("bot.json")
}

/// Every bot, by slug.
pub fn list() -> BTreeMap<String, Bot> {
    let Ok(entries) = std::fs::read_dir(bots_dir()) else {
        return BTreeMap::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let slug = e.file_name().to_str()?.to_string();
            Some((slug.clone(), load(&slug).ok()?))
        })
        .collect()
}

pub fn load(slug: &str) -> Result<Bot> {
    let raw = std::fs::read(config_path(slug)).with_context(|| format!("no bot {slug:?}"))?;
    let mut bot: Bot =
        serde_json::from_slice(&raw).with_context(|| format!("read {slug}/bot.json"))?;
    // Before intervals had their own fields, `next_run` held the interval's next tick.
    if bot.every.is_some() && bot.every_next.is_none() {
        bot.every_next = bot.next_run.take().or(Some(now()));
        bot.every_note = bot.note.take();
    }
    Ok(bot)
}

pub fn save(slug: &str, bot: &Bot) -> Result<()> {
    let path = config_path(slug);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(bot)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

/// Holds the bot's lock — the one every schedule change takes — while `f` runs, so writes
/// from `dumbot wake`, `dumbot tell` and the app's can't lose each other. A bot may run
/// several of them at once.
pub fn locked<T>(slug: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let lock = std::fs::File::create(dir(slug).join("bot.json.lock"))
        .with_context(|| format!("no bot {slug:?}"))?;
    lock.lock()?;
    f()
}

/// Re-reads the bot, changes it and writes it back, so changes made meanwhile by
/// `dumbot wake` (from a bot's run) aren't lost.
pub fn update(slug: &str, f: impl FnOnce(&mut Bot)) -> Result<Bot> {
    locked(slug, || {
        let mut bot = load(slug)?;
        f(&mut bot);
        save(slug, &bot)?;
        Ok(bot)
    })
}

pub fn add_run(slug: &str, run: Run) -> Result<Bot> {
    update(slug, |b| {
        b.runs.push(run);
        let extra = b.runs.len().saturating_sub(MAX_RUNS);
        b.runs.drain(..extra);
    })
}

pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Makes a bot's folder with a starting AGENTS.md, returning its slug.
pub fn create(name: &str, purpose: &str) -> Result<String> {
    let name = name.trim();
    let slug = slugify(name);
    if slug.is_empty() {
        return Err(anyhow!("give the bot a name"));
    }
    let d = dir(&slug);
    if d.exists() {
        return Err(anyhow!("there's already a bot called {slug}"));
    }
    std::fs::create_dir_all(d.join("memory")).context("create the bot's folder")?;
    std::fs::write(
        d.join("AGENTS.md"),
        starting_agents_md(name, purpose.trim()),
    )?;
    save(
        &slug,
        &Bot {
            name: name.into(),
            // Most bots work on websites.
            sandbox: Sandbox {
                tools: vec!["browse".into()],
                ..Sandbox::default()
            },
            ..Bot::default()
        },
    )?;
    Ok(slug)
}

fn starting_agents_md(name: &str, purpose: &str) -> String {
    include_str!("prompts/starting-agents.md")
        .replace("{name}", name)
        .replace("{purpose}", purpose)
}

pub fn delete(slug: &str) -> Result<()> {
    let mut env = crate::env::load();
    if env.bots.remove(slug).is_some() {
        env.save()?;
    }
    let mut mcp = crate::mcp::load();
    if mcp.bots.remove(slug).is_some() {
        mcp.save()?;
    }
    crate::container::remove(slug);
    let d = dir(slug);
    std::fs::remove_dir_all(&d).with_context(|| format!("remove {}", d.display()))
}

/// The bot's markdown files as `(relative path, contents)`: AGENTS.md first, then the rest
/// by path, including the skills and subagents it wrote under `.opencode/` (but not dumBot's)
/// and its scripts. "Published", after AGENTS.md, links to what the bot published.
pub fn files(slug: &str) -> Vec<(String, String)> {
    let root = dir(slug);
    let mut out = Vec::new();
    collect(&root, &root, &mut out);
    out.sort_by(|a, b| (a.0 != "AGENTS.md", &a.0).cmp(&(b.0 != "AGENTS.md", &b.0)));
    if let Some(list) = crate::artifacts::published_markdown(slug) {
        let at = usize::from(out.first().is_some_and(|f| f.0 == "AGENTS.md"));
        out.insert(at, ("Published".into(), list));
    }
    if let Some(list) = uploads(&root) {
        out.push((format!("{UPLOADS}/ (uploaded)"), list));
    }
    out
}

/// Whether an entry from [`files`] is a real file in the bot's folder that the user can edit
/// (as opposed to generated listings like "Published" or "files/ (uploaded)").
pub fn is_editable(rel: &str) -> bool {
    rel != "Published" && rel != format!("{UPLOADS}/ (uploaded)") && editable_path(rel).is_ok()
}

fn editable_path(rel: &str) -> Result<()> {
    let mut comps = Path::new(rel).components();
    let Some(first) = comps.next() else {
        return Err(anyhow!("empty path"));
    };
    if !matches!(first, Component::Normal(_)) || comps.any(|c| !matches!(c, Component::Normal(_))) {
        return Err(anyhow!("{rel:?} isn't inside the bot's folder"));
    }
    if first.as_os_str() == ".git"
        || matches!(
            rel,
            "bot.json" | "published.json" | ".opencode/opencode.json"
        )
        || managed(rel)
    {
        return Err(anyhow!("{rel} is managed by dumBot and can't be edited"));
    }
    Ok(())
}

fn resolve_file(slug: &str, rel: &str) -> Result<PathBuf> {
    editable_path(rel)?;
    let root = dir(slug);
    if !root.join("bot.json").exists() {
        return Err(anyhow!("no bot {slug:?}"));
    }
    let root_canon = root
        .canonicalize()
        .with_context(|| format!("read {}", root.display()))?;
    let full = root.join(rel);
    let mut check = full.as_path();
    while !check.exists() {
        check = check
            .parent()
            .ok_or_else(|| anyhow!("{rel:?} isn't inside the bot's folder"))?;
    }
    if !check.canonicalize()?.starts_with(&root_canon) {
        return Err(anyhow!("{rel:?} isn't inside the bot's folder"));
    }
    Ok(full)
}

/// Reads the raw contents of an editable file in a bot's folder.
pub fn read_file(slug: &str, rel: &str) -> Result<String> {
    let path = resolve_file(slug, rel)?;
    std::fs::read_to_string(&path).with_context(|| format!("read {rel}"))
}

/// Writes the raw contents of an editable file in a bot's folder, preserving existing
/// permissions (such as executable scripts).
pub fn save_file(slug: &str, rel: &str, content: &str) -> Result<()> {
    let path = resolve_file(slug, rel)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, content).with_context(|| format!("write {rel}"))
}

/// The files the user uploaded, as a markdown list with sizes.
fn uploads(root: &Path) -> Option<String> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(at) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else if let (Ok(rel), Ok(m)) = (p.strip_prefix(root), e.metadata()) {
                let kb = m.len().div_ceil(1024);
                out.push(format!("- `{}` ({kb} KB)", rel.display()));
            }
        }
    }
    let dir = root.join(UPLOADS);
    let mut lines = Vec::new();
    walk(&dir, &dir, &mut lines);
    (!lines.is_empty()).then(|| {
        format!(
            "# Uploaded files\n\nIn `{UPLOADS}/`, for the bot to use and refer to:\n\n{}",
            lines.join("\n")
        )
    })
}

fn collect(root: &Path, at: &Path, out: &mut Vec<(String, String)>) {
    let Ok(entries) = std::fs::read_dir(at) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            // Uploads are listed together (see `uploads`), not rendered one by one.
            if name != ".git" && path != root.join(UPLOADS) {
                collect(root, &path, out);
            }
        } else if path.extension().is_some_and(|x| x == "md")
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel = rel.to_string_lossy().into_owned();
            if !managed(&rel) {
                let body = std::fs::read_to_string(&path).unwrap_or_default();
                out.push((rel, body));
            }
        } else if let Ok(rel) = path.strip_prefix(root)
            && (rel.starts_with("scripts") || rel == Path::new("mcp.json"))
            && let Ok(body) = std::fs::read_to_string(&path)
        {
            // Scripts show as code.
            let rel = rel.to_string_lossy().into_owned();
            out.push((rel, format!("```\n{}\n```", body.trim_end())));
        }
    }
}

/// Where files the user uploads for the bot go, in its folder.
pub const UPLOADS: &str = "files";

/// The opencode agent every run uses, written into each bot's folder.
pub const AGENT: &str = "dumbot";

/// What dumBot writes into every bot's folder before each run, by path: the bot's agent (its
/// operating loop and permissions), a worker subagent for parallel tasks, and the skill for
/// evolving itself. They're dumBot's, overwritten every run, so they match this version.
const MANAGED: &[(&str, &str)] = &[
    (
        ".opencode/agents/dumbot.md",
        include_str!("prompts/agent.md"),
    ),
    (
        ".opencode/agents/dumbot-worker.md",
        include_str!("prompts/worker.md"),
    ),
    (
        ".opencode/skills/dumbot-evolve/SKILL.md",
        include_str!("prompts/evolve.md"),
    ),
];

fn managed(rel: &str) -> bool {
    MANAGED.iter().any(|(p, _)| *p == rel)
}

/// Readies a bot's folder for a run. opencode only loads a folder's AGENTS.md and
/// `.opencode/` agents and skills when the folder is a project (a git repository), so it
/// gets one; and dumBot's files are (re)written.
pub fn prepare(slug: &str, bot: &Bot) -> Result<()> {
    let d = dir(slug);
    if !d.join(".git").exists() {
        let out = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&d)
            .output()
            .context("run git init in the bot's folder")?;
        if !out.status.success() {
            return Err(anyhow!(
                "git init failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    std::fs::create_dir_all(d.join("memory/work"))?;
    std::fs::create_dir_all(d.join("scripts"))?;
    let dir = d.display().to_string();
    let (user, env) = (user_section(), env_section(slug));
    let peers = crate::messages::peers(slug, bot);
    let peers_section = crate::messages::section(&peers);
    for (rel, template) in MANAGED {
        let path = d.join(rel);
        std::fs::create_dir_all(path.parent().unwrap())?;
        // Sections last, so their text is never scanned for placeholders: the user's is
        // theirs, and the peers' is other bots'.
        let body = template
            .replace("{name}", &bot.name)
            .replace("{dir}", &dir)
            .replace("{data}", &store::data_dir().display().to_string())
            .replace("{exe}", "dumbot")
            .replace("{slug}", slug)
            .replace(
                "{home}",
                &std::env::var("HOME").unwrap_or_else(|_| "~".into()),
            )
            .replace("{env_section}", &env)
            .replace("{peers_section}", &peers_section)
            .replace("{user_section}", &user);
        std::fs::write(path, body)?;
    }
    crate::messages::write_peers(slug, &peers)?;
    // Every shell command in the folder (the run's and its subagents') goes through the
    // container's wrapper, which adds the bot's environment variables; and only the MCP
    // servers the bot opted in to are on.
    std::fs::write(
        d.join(".opencode/opencode.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "$schema": "https://opencode.ai/config.json",
            "shell": "/usr/local/bin/dumbot-shell",
            "mcp": crate::container::mcp_config(slug, bot),
        }))?,
    )?;
    Ok(())
}

fn user_section() -> String {
    let text = store::instructions();
    if text.trim().is_empty() {
        return String::new();
    }
    format!(
        "\n# From the user\n\nThe user's instructions for all their bots:\n\n{}\n",
        text.trim()
    )
}

fn env_section(slug: &str) -> String {
    let names: Vec<String> = crate::env::load()
        .for_bot(slug)
        .into_keys()
        .map(|n| format!("`{n}`"))
        .collect();
    if names.is_empty() {
        return String::new();
    }
    format!(
        "\n# Environment variables\n\nYour shell commands and scripts, and your subagents', \
         have these environment variables: {}. Use them by name (`$NAME`) in commands and \
         scripts. Their values are secret: never print, echo, log or write them anywhere (files, \
         memory, messages), and never copy them into scripts. dumBot hides them in command \
         output as `[$NAME]`.\n",
        names.join(", ")
    )
}

/// The first prompt of a run: why it's running, the notes left for the wake-ups that woke
/// it, the messages waiting for it, and the time. Its first line is shown in place of the
/// whole thing.
pub fn preamble(reason: &str, notes: &[String], messages: &[Message]) -> String {
    let note = if notes.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = notes.iter().map(|n| format!("- {n}")).collect();
        format!("\nNotes you left for this run:\n{}\n", list.join("\n"))
    };
    let messages = if messages.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = messages
            .iter()
            .map(|m| match &m.from {
                Some(from) => format!("- {from}: {}", m.text),
                None => format!("- The user: {}", m.text),
            })
            .collect();
        format!("\nMessages waiting for this run:\n{}\n", list.join("\n"))
    };
    let now = chrono::Local::now().format("%A %Y-%m-%d %H:%M %Z");
    format!("{RUN_PREFIX}{reason}\n{note}{messages}\nIt is now {now}. Begin your run.")
}

/// Starts a run of a bot in a fresh session of the `dumbot` agent in its container, with
/// `message` from the user if any, and returns the session id. The bot's own model wins over
/// `default`. `step` hears what it's doing meanwhile.
pub fn start_run(
    slug: &str,
    bot: &Bot,
    reason: &str,
    notes: &[String],
    message: Option<&str>,
    default: Option<ModelRef>,
    step: crate::container::Step,
) -> Result<String> {
    step("Preparing the bot's folder");
    prepare(slug, bot)?;
    let oc = crate::container::ensure(slug, bot, step)?;
    step("Loading the bot's agent");
    oc.await_agent(&dir(slug), AGENT)?;
    let model = bot.model.clone().or(default);
    let title = format!("{}: {reason}", bot.name);
    step("Creating the session");
    let id = oc.create_session(&title, &dir(slug), AGENT, model.as_ref())?;
    add_run(
        slug,
        Run {
            session: id.clone(),
            started: now(),
            reason: reason.into(),
            usage: None,
        },
    )?;
    let mut text = preamble(reason, notes, &crate::messages::take(slug));
    if let Some(m) = message {
        text = format!("{text}\n\n{MESSAGE_MARK}{m}");
    }
    step("Sending the first prompt");
    oc.prompt(&id, &text)?;
    Ok(id)
}

/// Separates a user's message from the preamble in a run's first prompt.
pub const MESSAGE_MARK: &str = "Message from the user:\n";

pub const RUN_PREFIX: &str = "dumBot run: ";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slugify("  Inbox Zero!  bot "), "inbox-zero-bot");
        assert_eq!(slugify("!!"), "");
    }

    #[test]
    fn recorded_usage_sums_per_model_once() {
        let model = ModelRef {
            provider: "anthropic".into(),
            id: "claude-haiku".into(),
        };
        let used = |cost: f64| Usage {
            model: Some(model.clone()),
            input: 100,
            output: 5,
            cost,
            ..Usage::default()
        };
        let mut bot = Bot {
            runs: vec![Run {
                session: "s1".into(),
                started: 0,
                reason: "test".into(),
                usage: None,
            }],
            ..Bot::default()
        };
        bot.record_usage("s1", used(0.10));
        bot.record_usage("s1", used(9.0)); // a racing sweep's second record
        let total = bot.usage.get("anthropic/claude-haiku").unwrap();
        assert_eq!(total.input, 100);
        assert_eq!(total.output, 5);
        assert!((total.cost - 0.10).abs() < 1e-9);
        assert_eq!(bot.runs[0].usage.as_ref().unwrap().cost, 0.10);
    }

    #[test]
    fn edit_bot_files() {
        let _data_dir = store::DATA_DIR_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!("dumbot-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        // SAFETY: only points the data folder at a temporary one for this test.
        unsafe {
            std::env::set_var("DUMBOT_DATA_DIR", &tmp);
        }

        let slug = create("Edit Test", "Test editing files").unwrap();
        let root = dir(&slug);
        std::fs::create_dir_all(root.join("memory")).unwrap();
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::write(root.join("memory/notes.md"), "# Notes\n").unwrap();
        let script = root.join("scripts/run.sh");
        std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        // Read and save markdown and script files.
        assert!(read_file(&slug, "AGENTS.md").unwrap().contains("Edit Test"));
        save_file(&slug, "memory/notes.md", "# Updated\n\nEdited by user.\n").unwrap();
        assert_eq!(
            read_file(&slug, "memory/notes.md").unwrap(),
            "# Updated\n\nEdited by user.\n"
        );
        assert_eq!(
            read_file(&slug, "scripts/run.sh").unwrap(),
            "#!/bin/sh\necho hi\n"
        );
        save_file(&slug, "scripts/run.sh", "#!/bin/sh\necho bye\n").unwrap();
        assert_eq!(
            read_file(&slug, "scripts/run.sh").unwrap(),
            "#!/bin/sh\necho bye\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&script).unwrap().permissions().mode() & 0o111,
                0o111
            );
        }

        // Reject managed, internal, synthetic, and traversal paths.
        assert!(!is_editable("Published"));
        assert!(!is_editable("files/ (uploaded)"));
        assert!(save_file(&slug, "bot.json", "{}").is_err());
        assert!(save_file(&slug, ".opencode/agents/dumbot.md", "nope").is_err());
        assert!(save_file(&slug, ".git/config", "nope").is_err());
        assert!(save_file(&slug, "../escape.md", "nope").is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
