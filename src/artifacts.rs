//! Artifacts: what bots publish from `<bot>/artifacts/` (HTML pages with their CSS and
//! scripts, Markdown, images, …) at `/a/<bot>/<path>`, on the server's port or, for bots on
//! this computer, on `127.0.0.1:7458` while the app runs.
//!
//! Every link carries a key for one folder of a bot's artifacts, in its path
//! (`/a/<bot>/<key>/<folder>/…`), so the page's relative links (stylesheets, scripts, other
//! pages in the folder) carry it too, and a link out of the folder doesn't work. Keys are
//! HMACs, so nothing is stored per link: a folder's key comes from its bot's key, which comes
//! from this machine's secret (`artifacts.key` in the data folder). A bot gets its own key (in
//! `artifacts.json`, mounted into its container) and so can make links to its own artifacts
//! only. Deleting `artifacts.key` revokes every link.
//!
//! Pages aren't sandboxed: all bots' pages share the server's origin (and its storage), and
//! a page's scripts can reach anything else served there. `Access-Control-Allow-Origin: *`
//! lets pages served elsewhere `fetch` artifacts too, given a link.

use std::io::Write;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use ring::hmac;
use serde::{Deserialize, Serialize};

use crate::view::{query_param, random_hex, read_head, write_error};
use crate::{bots, store};

const PREFIX: &str = "/a/";
/// Where the app serves the artifacts of bots on this computer.
pub const LOCAL_PORT: u16 = 7458;

/// What a bot's container gets: where its artifacts are served and its key.
#[derive(Serialize, Deserialize)]
pub struct Runtime {
    pub url: String,
    pub key: String,
}

/// The folder bots publish from.
pub fn dir(slug: &str) -> PathBuf {
    bots::dir(slug).join("artifacts")
}

fn secret() -> Result<Vec<u8>> {
    let path = store::data_dir().join("artifacts.key");
    if let Ok(s) = std::fs::read_to_string(&path)
        && s.trim().len() >= 32
    {
        return Ok(s.trim().as_bytes().to_vec());
    }
    let s = random_hex(32)?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?
        .write_all(s.as_bytes())?;
    Ok(s.into_bytes())
}

fn mac(key: &[u8], msg: &str) -> String {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), msg.as_bytes());
    tag.as_ref()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A bot's key, from which the keys of its folders come.
pub fn bot_key(slug: &str) -> Result<String> {
    Ok(mac(&secret()?, &format!("bot:{slug}")))
}

/// The key to `folder` (relative to the bot's artifacts, "" for all of them).
pub fn folder_key(bot_key: &str, folder: &str) -> String {
    mac(bot_key.as_bytes(), folder.trim_matches('/'))
}

/// Where people reach this machine's artifacts: the address set with `dumbot server url`
/// (or `dumbot server tunnel`) on a server, else its host name and port; the app's own
/// listener for bots on this computer.
pub fn base_url() -> String {
    if crate::context::current().is_none() {
        return format!("http://127.0.0.1:{LOCAL_PORT}");
    }
    if let Ok(u) = std::fs::read_to_string(public_url_file())
        && !u.trim().is_empty()
    {
        return u.trim().trim_end_matches('/').to_string();
    }
    let host = crate::container::command_output("hostname", &[]).unwrap_or("localhost".into());
    format!("http://{}:{}", host.trim(), crate::server::listen_port())
}

pub fn public_url_file() -> PathBuf {
    store::data_dir().join("public_url")
}

pub fn runtime(slug: &str) -> Result<Runtime> {
    Ok(Runtime {
        url: base_url(),
        key: bot_key(slug)?,
    })
}

/// What a bot published, shown to the user with links to open it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Published {
    /// Under the bot's artifacts, "" for all of them.
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
}

/// An app listed in a bot's Apps tab: a published file or folder and its link.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct App {
    /// Under the bot's artifacts, "" for all of them.
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub url: String,
}

fn published_path(slug: &str) -> PathBuf {
    bots::dir(slug).join("published.json")
}

pub fn published(slug: &str) -> Vec<Published> {
    std::fs::read(published_path(slug))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

fn save_published(slug: &str, all: &[Published]) -> Result<()> {
    std::fs::write(published_path(slug), serde_json::to_vec_pretty(all)?)?;
    Ok(())
}

/// The link to `rel` (a file or folder under the bot's artifacts), opening its folder.
fn link(rt: &Runtime, slug: &str, rel: &str) -> String {
    let is_dir = dir(slug).join(rel).is_dir();
    let (folder, target) = if is_dir {
        let t = if rel.is_empty() {
            String::new()
        } else {
            format!("{rel}/")
        };
        (rel, t)
    } else {
        (rel.rsplit_once('/').map_or("", |(d, _)| d), rel.to_string())
    };
    format!(
        "{}{PREFIX}{slug}/{}/{}",
        rt.url,
        folder_key(&rt.key, folder),
        encode(&target)
    )
}

/// The bot's published apps, with links to open them.
pub fn apps(slug: &str) -> Vec<App> {
    let Ok(rt) = runtime(slug) else {
        return Vec::new();
    };
    published(slug)
        .into_iter()
        .filter(|p| dir(slug).join(&p.path).exists())
        .map(|p| App {
            url: link(&rt, slug, &p.path),
            path: p.path,
            title: p.title,
        })
        .collect()
}

/// `dumbot publish <bot> <path> [--title TEXT] [--remove]`: lists a file or folder under the
/// bot's `artifacts/` among the bot's apps (so the user finds it in the Apps tab) and
/// prints its link, which opens that file's folder (or that folder) and everything in it.
pub fn publish(args: &[String]) -> Result<()> {
    const USAGE: &str =
        "usage: dumbot publish <bot> <path under artifacts/> [--title TEXT] [--remove]";
    let mut words = Vec::new();
    let mut title = String::new();
    let mut remove = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--title" => title = it.next().ok_or_else(|| anyhow!(USAGE))?.clone(),
            "--remove" => remove = true,
            _ => words.push(a.as_str()),
        }
    }
    let [bot, path] = words[..] else {
        return Err(anyhow!(USAGE));
    };
    let slug = bots::slugify(bot);
    let root = dir(&slug);
    let rel = Path::new(path);
    let rel = rel
        .strip_prefix(&root)
        .or_else(|_| rel.strip_prefix("artifacts"))
        .unwrap_or(rel);
    let rel = rel.to_string_lossy().trim_matches('/').to_string();
    let mut all = published(&slug);
    if remove {
        all.retain(|p| p.path != rel);
        save_published(&slug, &all)?;
        println!("Removed artifacts/{rel} from what you've published (its files are still there).");
        return Ok(());
    }
    let full = root.join(&rel);
    if rel.split('/').any(|s| s == "..") || !full.exists() {
        return Err(anyhow!("{} doesn't exist", full.display()));
    }
    match all.iter_mut().find(|p| p.path == rel) {
        Some(p) if !title.is_empty() => p.title = title,
        Some(_) => {}
        None => all.push(Published {
            path: rel.clone(),
            title,
        }),
    }
    save_published(&slug, &all)?;
    let rt: Runtime = match std::fs::read(store::data_dir().join("artifacts.json")) {
        Ok(raw) => serde_json::from_slice(&raw).context("read artifacts.json")?,
        Err(_) => runtime(&slug)?,
    };
    println!("{}", link(&rt, &slug, &rel));
    Ok(())
}

/// Serves artifacts on `127.0.0.1:LOCAL_PORT` (for the app). Returns if the port is taken.
pub fn serve_local() {
    let listener = match TcpListener::bind(("127.0.0.1", LOCAL_PORT)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("artifacts: can't listen on 127.0.0.1:{LOCAL_PORT}: {e}");
            return;
        }
    };
    for s in listener.incoming().flatten() {
        std::thread::spawn(move || {
            if let Err(e) = handle_http(s) {
                eprintln!("artifacts: {e:#}");
            }
        });
    }
}

/// Peeks a new connection to see whether it's a plain HTTP request for `/a/…`.
pub fn is_request(tcp: &TcpStream) -> Result<bool> {
    tcp.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut buf = [0u8; 64];
    let n = tcp.peek(&mut buf)?;
    let head = std::str::from_utf8(&buf[..n]).unwrap_or("");
    let mut parts = head.split_whitespace();
    Ok(parts
        .next()
        .is_some_and(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_uppercase()))
        && parts.next().is_some_and(|t| t.starts_with(PREFIX)))
}

pub fn handle_http(mut tcp: TcpStream) -> Result<()> {
    tcp.set_read_timeout(Some(Duration::from_secs(30)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(30)))?;
    let (head, extra) = read_head(&mut tcp)?;
    let head = String::from_utf8_lossy(&head);
    let mut parts = head.split("\r\n").next().unwrap_or("").split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return write_error(&mut tcp, "400 Bad Request", "Bad request.");
    };
    let not_found =
        |tcp: &mut TcpStream| write_error(tcp, "404 Not Found", "There's nothing here.");

    let raw_path = target.split('?').next().unwrap_or(target);
    let Some(rest) = raw_path.strip_prefix(PREFIX) else {
        return not_found(&mut tcp);
    };
    let mut it = rest.splitn(3, '/');
    let (raw_slug, key, raw_rel) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next());
    let Some(raw_rel) = raw_rel else {
        return not_found(&mut tcp);
    };
    let slug = decode(raw_slug);
    let rel = decode(raw_rel);
    if slug.is_empty()
        || bots::slugify(&slug) != slug
        || rel.split('/').any(|s| s == ".." || s == ".")
        || rel.contains('\0')
    {
        return not_found(&mut tcp);
    }

    // The key may be for the requested folder or any above it.
    let mut dirs: Vec<&str> = rel.split('/').collect();
    dirs.pop();
    let Ok(bot_key) = bot_key(&slug) else {
        return not_found(&mut tcp);
    };
    if !(0..=dirs.len()).any(|n| {
        same(
            folder_key(&bot_key, &dirs[..n].join("/")).as_bytes(),
            key.as_bytes(),
        )
    }) {
        return write_error(
            &mut tcp,
            "401 Unauthorized",
            "This link isn't valid (anymore), or doesn't open this. Ask the bot for a new one.",
        );
    }

    if let Some((mount, service, after)) = crate::services::find(&slug, &rel) {
        let query = target
            .split_once('?')
            .map_or(String::new(), |(_, q)| format!("?{q}"));
        let prefix = format!("{PREFIX}{raw_slug}/{key}/{}", encode(&mount));
        return crate::services::proxy(
            tcp,
            &slug,
            (&mount, &service),
            &prefix,
            &format!("{}{query}", encode(&after)),
            &head,
            &extra,
        );
    }
    if !matches!(method, "GET" | "HEAD") {
        return write_error(&mut tcp, "405 Method Not Allowed", "Only GET works here.");
    }

    let root = dir(&slug);
    let Ok(root) = root.canonicalize() else {
        return not_found(&mut tcp);
    };
    let Ok(mut file) = root.join(&rel).canonicalize() else {
        return not_found(&mut tcp);
    };
    if !file.starts_with(&root) {
        return not_found(&mut tcp);
    }
    if file.is_dir() {
        if !raw_path.ends_with('/') {
            return redirect(&mut tcp, &format!("{raw_path}/"));
        }
        match ["index.html", "index.htm", "index.md"]
            .iter()
            .map(|i| file.join(i))
            .find(|p| p.is_file())
        {
            Some(index) => file = index,
            None => {
                let body = listing(&file)?;
                return respond(
                    &mut tcp,
                    method,
                    "text/html; charset=utf-8",
                    body.as_bytes(),
                );
            }
        }
    }
    let data = std::fs::read(&file)?;
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext.as_str(), "md" | "markdown") && query_param(target, "raw").is_none() {
        let title = file.file_name().unwrap_or_default().to_string_lossy();
        let body = render_markdown(&title, &String::from_utf8_lossy(&data));
        return respond(
            &mut tcp,
            method,
            "text/html; charset=utf-8",
            body.as_bytes(),
        );
    }
    respond(&mut tcp, method, content_type(&ext), &data)
}

fn respond(tcp: &mut TcpStream, method: &str, ctype: &str, body: &[u8]) -> Result<()> {
    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {ctype}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: private, no-cache\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    tcp.write_all(head.as_bytes())?;
    if method != "HEAD" {
        tcp.write_all(body)?;
    }
    let _ = tcp.shutdown(Shutdown::Both);
    Ok(())
}

fn redirect(tcp: &mut TcpStream, to: &str) -> Result<()> {
    let resp = format!(
        "HTTP/1.1 301 Moved Permanently\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    tcp.write_all(resp.as_bytes())?;
    let _ = tcp.shutdown(Shutdown::Both);
    Ok(())
}

/// Compares in constant time, so a key can't be guessed byte by byte.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn content_type(ext: &str) -> &'static str {
    match ext {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "txt" | "log" | "csv" | "tsv" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const PAGE_STYLE: &str = "body{font:16px/1.6 system-ui,sans-serif;max-width:46rem;margin:2rem auto;padding:0 1rem;color:#222}\
pre,code{font-family:ui-monospace,monospace;font-size:.9em;background:#f4f4f4;border-radius:4px}\
pre{padding:.8rem;overflow:auto}code{padding:.1em .3em}pre code{padding:0;background:none}\
table{border-collapse:collapse}td,th{border:1px solid #ddd;padding:.3rem .6rem}\
img{max-width:100%}blockquote{margin-left:0;padding-left:1rem;border-left:3px solid #ddd;color:#555}\
@media(prefers-color-scheme:dark){body{background:#161616;color:#ddd}pre,code{background:#262626}td,th{border-color:#444}a{color:#8ab4f8}}";

fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <title>{}</title><style>{PAGE_STYLE}</style></head><body>{body}</body></html>",
        escape(title)
    )
}

fn render_markdown(title: &str, md: &str) -> String {
    use pulldown_cmark::{Options, Parser, html};
    let mut out = String::new();
    html::push_html(&mut out, Parser::new_ext(md, Options::all()));
    page(title, &out)
}

fn listing(dir: &Path) -> Result<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (!n.starts_with('.')).then(|| if e.path().is_dir() { n + "/" } else { n })
        })
        .collect();
    names.sort();
    let items: String = names
        .iter()
        .map(|n| format!("<li><a href=\"{}\">{}</a></li>", encode(n), escape(n)))
        .collect();
    let title = dir.file_name().unwrap_or_default().to_string_lossy();
    Ok(page(
        &title,
        &format!("<h1>{}</h1><ul>{items}</ul>", escape(&title)),
    ))
}

fn encode(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    /// A folder's key opens that folder and below, but not its siblings or another bot's.
    #[test]
    fn key_scope() {
        // The data dir is process-wide: hold the shared lock while it's pointed here, so
        // tests running in parallel don't see it.
        let _data_dir = crate::store::DATA_DIR_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!("dumbot-art-{}", std::process::id()));
        // SAFETY: only points the data folder at a temporary one for this test.
        unsafe {
            std::env::set_var("DUMBOT_DATA_DIR", &tmp);
        }
        let slug = "art-bot";
        let root = dir(slug);
        std::fs::create_dir_all(root.join("report/css")).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        std::fs::write(root.join("report/index.html"), "<h1>hi</h1>").unwrap();
        std::fs::write(root.join("report/css/a.css"), "body{}").unwrap();
        std::fs::write(root.join("report/notes.md"), "# Notes\n\n*x*").unwrap();
        std::fs::write(root.join("other/secret.html"), "no").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                if is_request(&s).unwrap_or(false) {
                    let _ = handle_http(s);
                }
            }
        });
        let get = |path: &str| -> String {
            let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
            c.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                .unwrap();
            let mut out = String::new();
            c.read_to_string(&mut out).unwrap();
            out
        };

        let key = folder_key(&bot_key(slug).unwrap(), "report");
        assert!(get("/a/art-bot/nope/report/").starts_with("HTTP/1.1 401"));
        let r = get(&format!("/a/art-bot/{key}/report/"));
        assert!(r.ends_with("<h1>hi</h1>"), "{r}");
        assert!(get(&format!("/a/art-bot/{key}/report/css/a.css")).contains("text/css"));
        assert!(get(&format!("/a/art-bot/{key}/report/notes.md")).contains("<em>x</em>"));
        assert!(get(&format!("/a/art-bot/{key}/other/secret.html")).starts_with("HTTP/1.1 401"));
        assert!(get(&format!("/a/art-bot/{key}/secret.html")).starts_with("HTTP/1.1 401"));
        assert!(
            get(&format!("/a/art-bot/{key}/report/../other/secret.html"))
                .starts_with("HTTP/1.1 404")
        );
        let all = folder_key(&bot_key(slug).unwrap(), "");
        assert!(get(&format!("/a/art-bot/{all}/other/secret.html")).ends_with("no"));
        let other = folder_key(&bot_key("other-bot").unwrap(), "");
        assert!(get(&format!("/a/art-bot/{other}/report/")).starts_with("HTTP/1.1 401"));

        publish(&[
            slug.into(),
            "artifacts/report".into(),
            "--title".into(),
            "Report".into(),
        ])
        .unwrap();
        let list = apps(slug);
        assert_eq!(
            list,
            vec![App {
                path: "report".into(),
                title: "Report".into(),
                url: format!("http://127.0.0.1:{LOCAL_PORT}/a/art-bot/{key}/report/"),
            }]
        );
        publish(&[slug.into(), "report".into(), "--remove".into()]).unwrap();
        assert!(apps(slug).is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
