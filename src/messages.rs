//! Messages between bots (and from you): `dumbot tell <bot> <message>`. A message waits in
//! the bot's `inbox.json` until its next run starts, which is handed everything waiting
//! there. A told bot wakes within half a minute when it's idle; one that's working a run
//! gets the message on the run after.
//!
//! A bot's container can only write its own folder, so `dumbot tell` inside one leaves the
//! message in the bot's `outbox/` for the app or the server — whichever wakes the bots — to
//! move into the target's inbox. On the host, where every folder is reachable, it's
//! delivered at once.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::bots;

/// How soon a told bot wakes, when it has nothing earlier scheduled.
const WAKE_SECS: i64 = 30;
/// Messages longer than this don't belong in a run's first prompt.
const MAX_CHARS: usize = 4000;
const INBOX: &str = "inbox.json";
const OUTBOX: &str = "outbox";

/// A message waiting for a bot's next run. `from` is the sending bot's slug, or none for
/// you.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub text: String,
}

/// The other bots on this machine, written into a bot's `.opencode/peers.json` before each
/// run: it's what `dumbot tell` inside a container can check against.
#[derive(Debug, Serialize, Deserialize)]
pub struct Peer {
    pub slug: String,
    pub name: String,
}

pub fn peers_path(slug: &str) -> PathBuf {
    bots::dir(slug).join(".opencode/peers.json")
}

/// Called from `bots::prepare` before each run.
pub fn write_peers(slug: &str) -> Result<()> {
    let peers: Vec<Peer> = bots::list()
        .into_iter()
        .filter(|(s, _)| s != slug)
        .map(|(s, b)| Peer {
            slug: s,
            name: b.name,
        })
        .collect();
    std::fs::create_dir_all(bots::dir(slug).join(".opencode"))?;
    let path = peers_path(slug);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&peers)?)?;
    std::fs::rename(tmp, &path)?;
    Ok(())
}

/// The "# Other bots" part of a bot's system prompt: who runs beside it, what each is for,
/// and how to message them. Empty when the bot has no peers.
pub fn section(me: &str) -> String {
    let peers: Vec<_> = bots::list().into_iter().filter(|(s, _)| s != me).collect();
    if peers.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n# Other bots\n\nThese bots run on this machine beside you, each in its own folder \
         with its own memory. To ask one for something, or to hand something over, tell it:\n\
         \n    dumbot tell <slug> <message>\n\nThe message is handed to that bot's next run: \
         it wakes within a minute when it's idle, and gets it on the run after the one it's \
         working on when it isn't. Messages to you arrive the same way, at the top of your \
         run; answer with `dumbot tell` too. Keep each message short and self-contained — the \
         other bot knows nothing of this run.\n\n",
    );
    for (slug, b) in &peers {
        out.push_str(&format!("- **{}** (`{slug}`): {}\n", b.name, purpose(slug)));
    }
    out
}

/// The "## Purpose" section of a bot's AGENTS.md, as one line.
fn purpose(slug: &str) -> String {
    let md = std::fs::read_to_string(bots::dir(slug).join("AGENTS.md")).unwrap_or_default();
    let mut text = String::new();
    let mut in_section = false;
    for line in md.lines() {
        let t = line.trim();
        if t.eq_ignore_ascii_case("## purpose") {
            in_section = true;
        } else if in_section && t.starts_with('#') {
            break;
        } else if in_section {
            text.push_str(t);
            text.push(' ');
        }
    }
    let mut line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > 300 {
        line = line.chars().take(300).collect();
        if let Some(i) = line.rfind(' ') {
            line.truncate(i);
        }
        line.push('…');
    }
    if line.is_empty() {
        line = "(no purpose written)".into();
    }
    line
}

/// `dumbot tell <bot> <message>`: from a bot's container the message waits in its outbox;
/// on the host it's delivered at once.
pub fn cli(args: &[String]) -> Result<()> {
    let (bot, rest) = args
        .split_first()
        .ok_or_else(|| anyhow!("usage: dumbot tell <bot> <message>"))?;
    let text = rest.join(" ").trim().to_string();
    if text.is_empty() {
        return Err(anyhow!("say what: dumbot tell {bot} <message>"));
    }
    if text.chars().count() > MAX_CHARS {
        return Err(anyhow!(
            "keep a message under {MAX_CHARS} characters; put the long version somewhere \
             the bot can reach and send the link"
        ));
    }
    let to = bots::slugify(bot);
    if to.is_empty() {
        return Err(anyhow!("give the bot's name: dumbot tell <bot> <message>"));
    }
    match std::env::var("DUMBOT_BOT").ok().filter(|s| !s.is_empty()) {
        // A bot telling itself: a note for its next run, without waking for it.
        Some(me) if me == to => {
            send(&to, Some(&me), &text)?;
            println!("Noted in your inbox; your next run starts with it.");
        }
        // Inside a container, only the bot's own folder is reachable: check the target
        // against the bots dumBot wrote down before this run, and leave the message in
        // the outbox for the app (or the server) to deliver.
        Some(me) => {
            let peers: Vec<Peer> = std::fs::read(peers_path(&me))
                .ok()
                .and_then(|raw| serde_json::from_slice(&raw).ok())
                .unwrap_or_default();
            let Some(name) = peers.iter().find(|p| p.slug == to).map(|p| p.name.clone()) else {
                let have = peers
                    .iter()
                    .map(|p| format!("{} ({})", p.name, p.slug))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(anyhow!(
                    "no bot called {bot:?}{}",
                    if have.is_empty() {
                        " (there are no other bots on this machine)".into()
                    } else {
                        format!("; there are: {have}")
                    }
                ));
            };
            queue(&me, &to, &text)?;
            println!("Told {name}: the message reaches their next run.");
        }
        // On the host every folder is reachable: deliver now.
        None => {
            let b = bots::load(&to).map_err(|_| anyhow!("no bot called {bot:?}"))?;
            deliver_to(&to, None, &text, bots::now())?;
            println!(
                "Told {}: they wake within a minute if they're idle.",
                b.name
            );
        }
    }
    Ok(())
}

/// What a bot's container leaves in its outbox.
#[derive(Serialize, Deserialize)]
struct Outgoing {
    to: String,
    text: String,
}

fn queue(me: &str, to: &str, text: &str) -> Result<()> {
    let dir = bots::dir(me).join(OUTBOX);
    std::fs::create_dir_all(&dir)?;
    let name = format!("{}-{}.json", bots::now(), crate::view::random_hex(6)?);
    let msg = Outgoing {
        to: to.into(),
        text: text.into(),
    };
    let tmp = dir.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(&msg)?)?;
    // Renamed into place, so delivery never reads half a message.
    std::fs::rename(&tmp, dir.join(&name))?;
    Ok(())
}

/// Moves every bot's outbox messages into their targets' inboxes, waking each target soon.
/// The app's scan and the server's tick run this every few seconds, wherever the bots live.
/// A message to a bot that's gone is returned to the sender's inbox instead.
pub fn deliver() -> Result<()> {
    let now = bots::now();
    let mut problems = Vec::new();
    for (from, _) in bots::list() {
        let dir = bots::dir(&from).join(OUTBOX);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".json"))
            .collect();
        names.sort();
        for name in names {
            let path = dir.join(&name);
            let msg = std::fs::read(&path)
                .ok()
                .and_then(|raw| serde_json::from_slice::<Outgoing>(&raw).ok());
            let res = match msg {
                Some(m) if bots::dir(&m.to).join("bot.json").exists() => {
                    deliver_to(&m.to, Some(&from), &m.text, now)
                }
                Some(m) => bounce(&from, &m.to, now),
                // Unreadable: nothing to deliver.
                None => Ok(()),
            };
            // The message is wherever it belongs (or nowhere): drop the outbox copy, so a
            // bad one can't wedge the outbox.
            let _ = std::fs::remove_file(&path);
            if let Err(e) = res {
                problems.push(format!("{name}: {e:#}"));
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(anyhow!("{}", problems.join("; ")))
    }
}

/// Returns an undeliverable message to its sender, so its next run knows it didn't arrive.
fn bounce(from: &str, to: &str, now: i64) -> Result<()> {
    deliver_to(
        from,
        Some("dumbot"),
        &format!("couldn't deliver your message to {to:?}: there's no bot by that name here"),
        now,
    )
}

/// Puts a message in the bot's inbox and brings its next wake-up within `WAKE_SECS`, so an
/// idle bot gets it within a minute. A wake-up already scheduled isn't pushed back, and its
/// note is left alone.
pub fn deliver_to(to: &str, from: Option<&str>, text: &str, now: i64) -> Result<()> {
    bots::locked(to, || {
        append(to, from, text)?;
        let mut b = bots::load(to)?;
        if b.next_run.is_none_or(|t| t > now + WAKE_SECS) {
            b.next_run = Some(now + WAKE_SECS);
        }
        bots::save(to, &b)
    })
}

/// Puts a message in the bot's inbox without waking it.
pub fn send(slug: &str, from: Option<&str>, text: &str) -> Result<()> {
    bots::locked(slug, || append(slug, from, text))
}

fn inbox_path(slug: &str) -> PathBuf {
    bots::dir(slug).join(INBOX)
}

/// The caller holds the bot's lock.
fn append(slug: &str, from: Option<&str>, text: &str) -> Result<()> {
    let mut all = read(slug);
    all.push(Message {
        from: from.map(str::to_string),
        text: text.into(),
    });
    std::fs::write(inbox_path(slug), serde_json::to_vec_pretty(&all)?)
        .with_context(|| format!("write {slug}/{INBOX}"))
}

/// The caller holds the bot's lock.
fn read(slug: &str) -> Vec<Message> {
    let Ok(raw) = std::fs::read(inbox_path(slug)) else {
        return Vec::new();
    };
    match serde_json::from_slice(&raw) {
        Ok(all) => all,
        // Unreadable rather than wedged: set it aside so runs go on.
        Err(_) => {
            let _ = std::fs::rename(
                inbox_path(slug),
                inbox_path(slug).with_extension(format!("bad-{}", bots::now())),
            );
            Vec::new()
        }
    }
}

/// Takes the messages waiting for the bot's next run, leaving its inbox empty.
pub fn take(slug: &str) -> Vec<Message> {
    bots::locked(slug, || {
        let all = read(slug);
        if !all.is_empty() {
            std::fs::write(inbox_path(slug), b"[]")?;
        }
        Ok(all)
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The data dir is process-wide: these tests point it at a scratch folder, so they hold
    /// the shared lock while they run.
    fn sandbox(f: impl FnOnce()) {
        let _g = crate::store::DATA_DIR_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "dumbot-messages-{}-{}",
            std::process::id(),
            crate::view::random_hex(6).unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var("DUMBOT_DATA_DIR").ok();
        let prev_bot = std::env::var("DUMBOT_BOT").ok();
        // Set while nothing else reads them (the guard serializes these tests).
        unsafe { std::env::set_var("DUMBOT_DATA_DIR", &dir) };
        unsafe { std::env::remove_var("DUMBOT_BOT") };
        f();
        for (k, v) in [("DUMBOT_DATA_DIR", prev), ("DUMBOT_BOT", prev_bot)] {
            match v {
                Some(v) => unsafe { std::env::set_var(k, v) },
                None => unsafe { std::env::remove_var(k) },
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_told_message_reaches_its_target() {
        sandbox(|| {
            bots::create("Alpha", "Test bot A.").unwrap();
            bots::create("Beta", "Test bot B.").unwrap();
            // What a bot's container writes, not being able to see Beta's folder.
            queue("alpha", "beta", "please sum up the morning mail").unwrap();
            deliver().unwrap();
            assert!(
                bots::dir("alpha")
                    .join("outbox")
                    .read_dir()
                    .unwrap()
                    .next()
                    .is_none()
            );
            let got = take("beta");
            assert_eq!(
                got,
                vec![Message {
                    from: Some("alpha".into()),
                    text: "please sum up the morning mail".into(),
                }]
            );
            // The told bot wakes soon.
            let now = bots::now();
            assert!(
                bots::load("beta")
                    .unwrap()
                    .next_run
                    .is_some_and(|t| t <= now + 30)
            );
            // And the message was taken.
            assert_eq!(take("beta"), Vec::<Message>::new());
        });
    }

    #[test]
    fn a_message_to_a_bot_that_isnt_there_comes_back() {
        sandbox(|| {
            bots::create("Alpha", "Test bot A.").unwrap();
            queue("alpha", "ghost", "anyone there?").unwrap();
            deliver().unwrap();
            let got = take("alpha");
            assert_eq!(got.len(), 1);
            assert_eq!(got[0].from.as_deref(), Some("dumbot"));
            assert!(got[0].text.contains("ghost"));
        });
    }

    #[test]
    fn a_bot_tells_another_through_its_outbox() {
        sandbox(|| {
            bots::create("Alpha", "Test bot A.").unwrap();
            bots::create("Beta", "Test bot B.").unwrap();
            // What the container looks like to Alpha: it knows only its peers file.
            write_peers("alpha").unwrap();
            unsafe { std::env::set_var("DUMBOT_BOT", "alpha") };
            cli(&["beta".into(), "how many PRs are waiting?".into()]).unwrap();
            // Nothing reached Beta directly: the message waits in Alpha's outbox.
            assert_eq!(take("beta"), Vec::<Message>::new());
            deliver().unwrap();
            assert_eq!(
                take("beta"),
                vec![Message {
                    from: Some("alpha".into()),
                    text: "how many PRs are waiting?".into(),
                }]
            );
            // A name that isn't a bot is refused right there, with the bots listed.
            let err = cli(&["ghost".into(), "hello?".into()]).unwrap_err();
            assert!(format!("{err:#}").contains("Beta (beta)"));
        });
    }

    #[test]
    fn telling_from_the_host_delivers_at_once() {
        sandbox(|| {
            bots::create("Beta", "Test bot B.").unwrap();
            // A bot with no peers gets no section at all.
            assert!(section("beta").is_empty());
            cli(&["beta".into(), "the word is PELICAN".into()]).unwrap();
            let got = take("beta");
            assert_eq!(
                got,
                vec![Message {
                    from: None,
                    text: "the word is PELICAN".into(),
                }]
            );
            let now = bots::now();
            assert!(
                bots::load("beta")
                    .unwrap()
                    .next_run
                    .is_some_and(|t| t <= now + 30)
            );
        });
    }

    #[test]
    fn a_bot_telling_itself_leaves_a_note_without_waking() {
        sandbox(|| {
            bots::create("Beta", "Test bot B.").unwrap();
            unsafe { std::env::set_var("DUMBOT_BOT", "beta") };
            cli(&[
                "beta".into(),
                "next time, check the draft folder first".into(),
            ])
            .unwrap();
            assert_eq!(
                take("beta"),
                vec![Message {
                    from: Some("beta".into()),
                    text: "next time, check the draft folder first".into(),
                }]
            );
            assert_eq!(bots::load("beta").unwrap().next_run, None);
        });
    }

    #[test]
    fn the_peers_section_lists_the_other_bots_and_their_purposes() {
        sandbox(|| {
            bots::create("Alpha", "Sorts the inbox every morning.").unwrap();
            bots::create("Beta", "Watches the PR queue.").unwrap();
            write_peers("alpha").unwrap();
            let for_alpha = section("alpha");
            assert!(for_alpha.contains("Beta"));
            assert!(for_alpha.contains("`beta`"));
            assert!(for_alpha.contains("Watches the PR queue."));
            assert!(!for_alpha.contains("Sorts the inbox"));
            // What the container's `dumbot tell` checks against.
            let peers: Vec<Peer> =
                serde_json::from_slice(&std::fs::read(peers_path("alpha")).unwrap()).unwrap();
            assert_eq!(peers.len(), 1);
            assert_eq!(
                (peers[0].slug.as_str(), peers[0].name.as_str()),
                ("beta", "Beta")
            );
            // A lone bot gets no section at all.
            assert!(!section("beta").contains("Watches the PR queue"));
        });
    }

    #[test]
    fn a_run_starts_with_the_messages_waiting_for_it() {
        let text = crate::bots::preamble(
            "scheduled wake-up",
            &[],
            &[Message {
                from: Some("beta".into()),
                text: "here's what you asked for".into(),
            }],
        );
        assert!(text.contains("Messages waiting for this run"));
        assert!(text.contains("- beta: here's what you asked for"));
        let text = crate::bots::preamble(
            "scheduled wake-up",
            &[],
            &[Message {
                from: None,
                text: "from your user".into(),
            }],
        );
        assert!(text.contains("- The user: from your user"));
    }
}
