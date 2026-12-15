//! Services: programs a bot runs in its container, published under its artifacts, so a page
//! can talk to its own little backend (`fetch("api/items")` from `artifacts/todo/` reaches
//! the service mounted at `todo/api`). Requests to `/a/<bot>/<key>/<mount>/…` are proxied, with
//! the mount stripped, to `127.0.0.1:<port>` inside the bot's container, through
//! `docker exec … socat`, which works the same whatever the container's network.
//!
//! A service is registered in the bot's `services.json` with the command that starts it. When
//! a request comes and nothing listens on its port (the container was recreated, or the
//! service died), dumBot starts it, resuming or starting the container first. Its output goes
//! to `services/<name>.log` in the bot's folder.
//!
//! Every docker call on the way is bounded, so a request whose service can't be reached
//! fails with a 502 saying why instead of hanging forever; and while a proxied connection is
//! open its bot's container is kept up, so a quiet one (a page's WebSocket) isn't paused
//! under it.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::{bots, container};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Service {
    pub port: u16,
    /// Run with the bot's shell (and environment variables) in its folder.
    pub command: String,
}

fn path(slug: &str) -> std::path::PathBuf {
    bots::dir(slug).join("services.json")
}

/// A bot's services, by mount (a path under its artifacts, like `todo/api`).
pub fn load(slug: &str) -> BTreeMap<String, Service> {
    std::fs::read(path(slug))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

fn save(slug: &str, all: &BTreeMap<String, Service>) -> Result<()> {
    std::fs::write(path(slug), serde_json::to_vec_pretty(all)?)?;
    Ok(())
}

/// The service whose mount `rel` is in, and the path after the mount (starting with `/`).
pub fn find(slug: &str, rel: &str) -> Option<(String, Service, String)> {
    find_in(load(slug), rel)
}

fn find_in(all: BTreeMap<String, Service>, rel: &str) -> Option<(String, Service, String)> {
    all.into_iter()
        .filter_map(|(mount, s)| {
            let after = if rel == mount {
                "/".to_string()
            } else {
                format!("/{}", rel.strip_prefix(&format!("{mount}/"))?)
            };
            Some((mount, s, after))
        })
        .max_by_key(|(m, _, _)| m.len())
}

/// `dumbot serve <bot> …`: registers, removes or lists a bot's services.
pub fn cli(args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: dumbot serve <bot> <mount> --port PORT -- <command…>\n       \
                         dumbot serve <bot> <mount> off\n       dumbot serve <bot>";
    let bot = args.first().ok_or_else(|| anyhow!(USAGE))?;
    let slug = bots::slugify(bot);
    let mut all = load(&slug);
    let Some(mount) = args.get(1) else {
        for (m, s) in &all {
            println!("{m}  port {}  {}", s.port, s.command);
        }
        return Ok(());
    };
    let mount = mount
        .trim_start_matches("artifacts/")
        .trim_matches('/')
        .to_string();
    if mount.is_empty()
        || mount
            .split('/')
            .any(|s| s == ".." || s == "." || s.is_empty())
    {
        return Err(anyhow!(
            "the mount is a path under artifacts/, like todo/api"
        ));
    }
    if args.get(2).map(String::as_str) == Some("off") {
        all.remove(&mount);
        save(&slug, &all)?;
        println!("Removed {mount}.");
        return Ok(());
    }
    let port = args
        .iter()
        .position(|a| a == "--port")
        .and_then(|i| args.get(i + 1))
        .and_then(|p| p.parse::<u16>().ok())
        .ok_or_else(|| anyhow!(USAGE))?;
    let command = args
        .iter()
        .position(|a| a == "--")
        .map(|i| args[i + 1..].join(" "))
        .filter(|c| !c.trim().is_empty())
        .ok_or_else(|| anyhow!(USAGE))?;
    all.insert(mount.clone(), Service { port, command });
    save(&slug, &all)?;
    let folder = mount.rsplit_once('/').map_or("", |(d, _)| d);
    let target = if folder.is_empty() {
        "artifacts".to_string()
    } else {
        format!("artifacts/{folder}")
    };
    std::fs::create_dir_all(crate::artifacts::dir(&slug).join(folder))?;
    print!("Registered {mount}, and published its folder: ");
    crate::artifacts::publish(&[slug.clone(), target])?;
    Ok(())
}

static SERVED: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);
/// The last start attempt of each service, by `slug:port`.
static STARTED: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

/// How long a start attempt gets before the next request may try again.
const START_WINDOW: Duration = Duration::from_secs(20);

/// Whether one of the bot's services was used within `within`, so its container stays up.
pub fn served(slug: &str, within: Duration) -> bool {
    SERVED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(slug))
        .is_some_and(|t| t.elapsed() < within)
}

fn mark(slug: &str) {
    SERVED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(slug.into(), Instant::now());
}

/// Claims a start attempt if no attempt is still within the window. Requests that wait
/// for an existing attempt leave its retry deadline unchanged.
fn first_start(slug: &str, port: u16) -> bool {
    let key = format!("{slug}:{port}");
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    let all = started.get_or_insert_with(HashMap::new);
    if all.get(&key).is_some_and(|t| t.elapsed() < START_WINDOW) {
        return false;
    }
    all.insert(key, Instant::now());
    true
}

/// Gets the container up and the service listening, starting it if it isn't. Every docker
/// call is bounded, so this can fail (and the request gets a 502 saying why) but not hang
/// forever; and nothing is locked while waiting, so a service that's slow to start delays
/// only requests to that same service, not another bot's page.
fn ensure(slug: &str, mount: &str, s: &Service) -> Result<()> {
    container::wake(slug)?;
    if container::listening(slug, s.port) {
        return Ok(());
    }
    let log = format!("services/{}.log", mount.replace('/', "-"));
    if first_start(slug, s.port) {
        std::fs::create_dir_all(bots::dir(slug).join("services"))?;
        container::exec_detached(slug, &format!("{} >> {log} 2>&1", s.command))?;
    }
    let until = Instant::now() + START_WINDOW;
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(250));
        if container::listening(slug, s.port) {
            return Ok(());
        }
    }
    Err(anyhow!(
        "it didn't start listening on port {} (see {log} in the bot's folder)",
        s.port
    ))
}

/// Proxies one request (`head` and whatever body came with it in `extra`) to the service.
pub fn proxy(
    mut tcp: TcpStream,
    slug: &str,
    (mount, s): (&str, &Service),
    prefix: &str,
    upstream_target: &str,
    head: &str,
    extra: &[u8],
) -> Result<()> {
    mark(slug);
    if let Err(e) = ensure(slug, mount, s) {
        return crate::view::write_error(
            &mut tcp,
            "502 Bad Gateway",
            &format!("This bot's service isn't running: {e:#}"),
        );
    }
    let mut lines = head.split("\r\n");
    let mut parts = lines.next().unwrap_or("").split_whitespace();
    let (method, version) = (
        parts.next().unwrap_or("GET"),
        parts.nth(1).unwrap_or("HTTP/1.1"),
    );
    let headers: Vec<(&str, &str)> = lines
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect();
    let upgrade = crate::view::header_val(&headers, "upgrade").is_some();
    let mut req = format!("{method} {upstream_target} {version}\r\n");
    for (k, v) in &headers {
        if !upgrade
            && (k.eq_ignore_ascii_case("connection") || k.eq_ignore_ascii_case("keep-alive"))
        {
            continue;
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!("X-Forwarded-Prefix: {prefix}\r\n"));
    if !upgrade {
        req.push_str("Connection: close\r\n");
    }
    req.push_str("\r\n");

    let mut child = container::bridge(slug, s.port)?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    stdin.write_all(req.as_bytes())?;
    stdin.write_all(extra)?;
    tcp.set_read_timeout(None)?;
    tcp.set_write_timeout(None)?;
    let mut from_client = tcp.try_clone()?;
    // The connection being open keeps the bot's container in use: a page's WebSocket can sit
    // quiet past the scheduler's idle pause, so its usage mark is kept fresh while it lives.
    let live = AtomicBool::new(true);
    std::thread::scope(|sc| {
        sc.spawn(move || {
            // On Linux, splicing an idle socket into the pipe can block Docker from
            // reading the request already queued there. Use buffered reads instead.
            let from_client: &mut dyn std::io::Read = &mut from_client;
            let _ = std::io::copy(from_client, &mut stdin);
        });
        sc.spawn(|| {
            let mut since = Duration::ZERO;
            while live.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(250));
                since += Duration::from_millis(250);
                if since >= Duration::from_secs(20) {
                    since = Duration::ZERO;
                    mark(slug);
                }
            }
        });
        let _ = std::io::copy(&mut stdout, &mut tcp);
        live.store(false, Ordering::Relaxed);
        let _ = tcp.shutdown(Shutdown::Both);
    });
    let _ = child.kill();
    let _ = child.wait();
    mark(slug);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At most one start attempt per service within the window: requests arriving while one
    /// is starting wait for it instead of piling on duplicate starts, and another service
    /// (another port) still gets its own.
    #[test]
    fn starts_once_per_window() {
        assert!(first_start("gate-test", 1));
        assert!(!first_start("gate-test", 1));
        assert!(first_start("gate-test", 2));
        assert!(first_start("gate-test-other", 1));
    }

    #[test]
    fn waiting_requests_do_not_extend_the_retry_window() {
        let key = "retry-test:1";
        let attempt = Instant::now() - START_WINDOW / 2;
        let record_attempt = |at| {
            STARTED
                .lock()
                .unwrap()
                .get_or_insert_with(HashMap::new)
                .insert(key.into(), at);
        };
        record_attempt(attempt);
        assert!(!first_start("retry-test", 1));
        assert!(!first_start("retry-test", 1));
        assert_eq!(STARTED.lock().unwrap().as_ref().unwrap()[key], attempt);

        record_attempt(Instant::now() - START_WINDOW);
        assert!(first_start("retry-test", 1));
        assert!(!first_start("retry-test", 1));
    }

    #[test]
    fn finds_longest_mount() {
        let s = |port| Service {
            port,
            command: "x".into(),
        };
        let all = BTreeMap::from([("todo".into(), s(1)), ("todo/api".into(), s(2))]);
        let port = |rel: &str| find_in(all.clone(), rel).map(|(_, s, after)| (s.port, after));
        assert_eq!(port("todo/api/items"), Some((2, "/items".into())));
        assert_eq!(port("todo/api"), Some((2, "/".into())));
        assert_eq!(port("todo/apix"), Some((1, "/apix".into())));
        assert_eq!(port("todo/x/y"), Some((1, "/x/y".into())));
        assert_eq!(port("other"), None);
    }
}
