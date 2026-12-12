//! Seeing the server browser from the app: the server proxies `/view/*` on its own port to
//! noVNC (`browser::VIEW_PORT`, on loopback), authenticated by a short-lived token minted over
//! the paired mTLS connection and exchanged for an `HttpOnly` cookie. That works over a
//! Cloudflare tunnel (`https://<host>/view/...`) or on a LAN (`http://<host>:7457/view/...`),
//! on both desktop and mobile, without a local proxy in the app.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use ring::rand::{SecureRandom, SystemRandom};

const PREFIX: &str = "/view";
const COOKIE_NAME: &str = "dumbot_view";
const TOKEN_TTL: Duration = Duration::from_secs(120);
const SESSION_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_ENTRIES: usize = 128;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const VIEWER_REDIRECT: &str =
    "/view/vnc.html?autoconnect=1&resize=scale&reconnect=1&path=view/websockify";

static TOKENS: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);
static SESSIONS: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

/// The viewer URL for a server at `addr`, carrying a one-time `token` from `mint_token`.
pub fn url(addr: &str, token: &str) -> String {
    format!("{}{PREFIX}/auth?token={token}", http_base(addr))
}

fn http_base(addr: &str) -> String {
    let a = addr.trim().trim_end_matches('/');
    if let Some(rest) = a.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = a.strip_prefix("ws://") {
        format!("http://{rest}")
    } else if a.starts_with("https://") || a.starts_with("http://") {
        a.to_string()
    } else {
        format!("http://{a}")
    }
}

pub(crate) fn random_hex(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| anyhow!("generate random token"))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

fn insert_expiring(store: &Mutex<Option<HashMap<String, Instant>>>, key: String, ttl: Duration) {
    let now = Instant::now();
    let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    map.retain(|_, exp| *exp > now);
    while map.len() >= MAX_ENTRIES {
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, exp)| *exp)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        } else {
            break;
        }
    }
    map.insert(key, now + ttl);
}

/// Mints a one-time token that exchanges for a viewer session cookie.
pub fn mint_token() -> Result<String> {
    let token = random_hex(32)?;
    insert_expiring(&TOKENS, token.clone(), TOKEN_TTL);
    Ok(token)
}

fn exchange_token(token: &str) -> Result<Option<String>> {
    let now = Instant::now();
    let valid = {
        let mut guard = TOKENS.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        map.retain(|_, exp| *exp > now);
        map.remove(token).is_some_and(|exp| exp > now)
    };
    if !valid {
        return Ok(None);
    }
    let session = random_hex(32)?;
    insert_expiring(&SESSIONS, session.clone(), SESSION_TTL);
    Ok(Some(session))
}

fn valid_session(session: &str) -> bool {
    let now = Instant::now();
    let mut guard = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    map.retain(|_, exp| *exp > now);
    if let Some(exp) = map.get_mut(session) {
        *exp = now + SESSION_TTL;
        true
    } else {
        false
    }
}

/// Peeks a new connection on the server port to see whether it's a plain HTTP request for
/// `/view` (leaving the stream untouched for TLS or WebSocket transport otherwise).
pub fn is_view_request(tcp: &TcpStream) -> Result<bool> {
    tcp.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut buf = [0u8; 64];
    let n = tcp.peek(&mut buf)?;
    if n == 0 || buf[0] == 0x16 {
        return Ok(false);
    }
    let head = std::str::from_utf8(&buf[..n]).unwrap_or("");
    let mut parts = head.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Ok(false);
    };
    Ok(matches!(method, "GET" | "HEAD")
        && (target == PREFIX || target.starts_with("/view/") || target.starts_with("/view?")))
}

/// Serves one `/view` HTTP request (or WebSocket upgrade) against the server browser's viewer.
pub fn handle_http(tcp: TcpStream) -> Result<()> {
    handle_http_to(tcp, crate::browser::VIEW_PORT)
}

fn handle_http_to(mut tcp: TcpStream, upstream_port: u16) -> Result<()> {
    tcp.set_read_timeout(Some(Duration::from_secs(30)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(30)))?;

    let (head_bytes, extra) = read_head(&mut tcp)?;
    let head =
        std::str::from_utf8(&head_bytes).map_err(|_| anyhow!("invalid UTF-8 in HTTP request"))?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next().ok_or_else(|| anyhow!("empty HTTP request"))?;
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return write_error(&mut tcp, "400 Bad Request", "Bad request.");
    };
    let headers: Vec<(&str, &str)> = lines
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect();

    let path = target.split('?').next().unwrap_or(target);
    if path == "/view/auth" {
        let session = query_param(target, "token").and_then(|t| exchange_token(t).ok().flatten());
        let Some(session) = session else {
            return write_error(
                &mut tcp,
                "401 Unauthorized",
                "This browser link has expired or was already used. Open the server browser again from dumBot.",
            );
        };
        let secure = if is_https(&headers) { "; Secure" } else { "" };
        let resp = format!(
            "HTTP/1.1 302 Found\r\n\
             Location: {VIEWER_REDIRECT}\r\n\
             Set-Cookie: {COOKIE_NAME}={session}; HttpOnly; SameSite=Lax; Path=/view/; Max-Age={}{secure}\r\n\
             Cache-Control: no-store\r\n\
             Content-Length: 0\r\n\
             Connection: close\r\n\r\n",
            SESSION_TTL.as_secs()
        );
        tcp.write_all(resp.as_bytes())?;
        let _ = tcp.shutdown(Shutdown::Both);
        return Ok(());
    }

    if !cookie_val(&headers, COOKIE_NAME).is_some_and(valid_session) {
        return write_error(
            &mut tcp,
            "401 Unauthorized",
            "This browser session has expired. Open the server browser again from dumBot.",
        );
    }

    let upstream_target = strip_prefix_target(target);
    let is_upgrade =
        header_val(&headers, "upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket"));

    let mut upstream = match TcpStream::connect(("127.0.0.1", upstream_port)) {
        Ok(s) => s,
        Err(_) => {
            return write_error(
                &mut tcp,
                "502 Bad Gateway",
                "The server browser isn't running right now.",
            );
        }
    };
    upstream.set_read_timeout(Some(Duration::from_secs(30)))?;
    upstream.set_write_timeout(Some(Duration::from_secs(30)))?;

    let mut req = format!("{method} {upstream_target} {version}\r\n");
    for (k, v) in &headers {
        if k.eq_ignore_ascii_case("cookie") {
            continue;
        }
        if !is_upgrade
            && (k.eq_ignore_ascii_case("connection") || k.eq_ignore_ascii_case("keep-alive"))
        {
            continue;
        }
        req.push_str(k);
        req.push_str(": ");
        req.push_str(v);
        req.push_str("\r\n");
    }
    if !is_upgrade {
        req.push_str("Connection: close\r\n");
    }
    req.push_str("\r\n");
    upstream.write_all(req.as_bytes())?;
    if !extra.is_empty() {
        upstream.write_all(&extra)?;
    }

    if is_upgrade {
        tcp.set_read_timeout(None)?;
        tcp.set_write_timeout(None)?;
        upstream.set_read_timeout(None)?;
        upstream.set_write_timeout(None)?;
        let mut c_read = tcp.try_clone()?;
        let mut u_write = upstream.try_clone()?;
        std::thread::scope(|s| {
            s.spawn(|| {
                let _ = std::io::copy(&mut c_read, &mut u_write);
                let _ = u_write.shutdown(Shutdown::Both);
            });
            let _ = std::io::copy(&mut upstream, &mut tcp);
            let _ = tcp.shutdown(Shutdown::Both);
        });
    } else {
        let _ = std::io::copy(&mut upstream, &mut tcp);
        let _ = tcp.shutdown(Shutdown::Both);
    }
    Ok(())
}

pub(crate) fn read_head(tcp: &mut TcpStream) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4) {
            let extra = buf.split_off(pos);
            return Ok((buf, extra));
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(anyhow!("HTTP headers too large"));
        }
        let n = tcp.read(&mut chunk)?;
        if n == 0 {
            return Err(anyhow!("connection closed before HTTP headers"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn strip_prefix_target(target: &str) -> String {
    match target.strip_prefix(PREFIX) {
        Some("") | None => "/".to_string(),
        Some(rest) if rest.starts_with('?') => format!("/{rest}"),
        Some(rest) => rest.to_string(),
    }
}

pub(crate) fn header_val<'a>(headers: &[(&'a str, &'a str)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| *v)
}

pub(crate) fn is_https(headers: &[(&str, &str)]) -> bool {
    header_val(headers, "x-forwarded-proto").is_some_and(|v| v.eq_ignore_ascii_case("https"))
        || header_val(headers, "cf-visitor").is_some_and(|v| v.contains("\"https\""))
}

fn cookie_val<'a>(headers: &[(&'a str, &'a str)], name: &str) -> Option<&'a str> {
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("cookie") {
            continue;
        }
        for pair in v.split(';') {
            if let Some((ck, cv)) = pair.trim().split_once('=')
                && ck.trim() == name
            {
                return Some(cv.trim());
            }
        }
    }
    None
}

pub(crate) fn query_param<'a>(target: &'a str, name: &str) -> Option<&'a str> {
    let (_, query) = target.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == name
        {
            return Some(v);
        }
    }
    None
}

pub(crate) fn write_error(tcp: &mut TcpStream, status: &str, message: &str) -> Result<()> {
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <title>dumBot</title><body style=\"font-family:system-ui,sans-serif;max-width:30rem;margin:4rem auto;padding:0 1rem\">\
         <p>{message}</p></body>"
    );
    let resp = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    tcp.write_all(resp.as_bytes())?;
    let _ = tcp.shutdown(Shutdown::Both);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    /// End-to-end check of token → cookie exchange, proxying `/view/*` to an upstream server,
    /// and rejecting unauthenticated or reused-token requests.
    #[test]
    fn token_exchange_and_proxy() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let up_port = upstream.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut s in upstream.incoming().flatten() {
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                let has_cookie = req.to_ascii_lowercase().contains("cookie:");
                let body = format!("upstream:{first}:cookie={has_cookie}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });

        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_port = proxy.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in proxy.incoming().flatten() {
                if is_view_request(&s).unwrap_or(false) {
                    let _ = handle_http_to(s, up_port);
                }
            }
        });

        let send = |raw: &str| -> String {
            let mut c = TcpStream::connect(("127.0.0.1", proxy_port)).unwrap();
            c.write_all(raw.as_bytes()).unwrap();
            let mut out = String::new();
            c.read_to_string(&mut out).unwrap();
            out
        };

        // Unauthenticated request is rejected.
        let r = send("GET /view/vnc.html HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(r.starts_with("HTTP/1.1 401 "), "{r}");

        // Minting a token exchanges it once for a cookie + redirect.
        let token = mint_token().unwrap();
        let r = send(&format!(
            "GET /view/auth?token={token} HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-Proto: https\r\n\r\n"
        ));
        assert!(r.starts_with("HTTP/1.1 302 "), "{r}");
        assert!(r.contains("; Secure"), "{r}");
        let cookie = r
            .lines()
            .find_map(|l| l.strip_prefix("Set-Cookie: "))
            .and_then(|v| v.split(';').next())
            .unwrap()
            .to_string();

        // Reusing the same one-time token fails.
        let r = send(&format!(
            "GET /view/auth?token={token} HTTP/1.1\r\nHost: localhost\r\n\r\n"
        ));
        assert!(r.starts_with("HTTP/1.1 401 "), "{r}");

        // With the cookie, `/view` is stripped and the cookie isn't forwarded upstream.
        let r = send(&format!(
            "GET /view/vnc.html?autoconnect=1 HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\n\r\n"
        ));
        assert!(r.starts_with("HTTP/1.1 200 "), "{r}");
        assert!(
            r.ends_with("upstream:GET /vnc.html?autoconnect=1 HTTP/1.1:cookie=false"),
            "{r}"
        );
    }

    /// Against a paired server (see `api`'s live tests): a handoff in the server browser shows
    /// in the server's status, and a minted token loads the viewer over HTTP/HTTPS.
    #[test]
    #[ignore]
    fn server_browser_view_and_handoffs() {
        use crate::api::{Backend, Request, Status};

        let server = crate::store::Store::load().remote.unwrap();
        let b = Backend::Remote(server.clone());
        let token: String = b.call(Request::BrowserViewToken).unwrap();
        let page = ureq::get(&url(&server.addr, &token))
            .call()
            .unwrap()
            .into_string()
            .unwrap();
        assert!(page.contains("noVNC"));

        let host = std::env::var("DUMBOT_TEST_SSH").unwrap_or("nathan@192.168.86.36".into());
        let sh = move |cmd: &str| {
            std::process::Command::new("ssh")
                .args([host.as_str(), cmd])
                .output()
                .unwrap()
        };
        let tab = String::from_utf8(
            sh("docker exec dumbot-browser browse navigate https://example.com | jq -r .tab")
                .stdout,
        )
        .unwrap();
        let tab = tab.trim().to_string();
        let msg =
            format!(r#"{{"message":"Test: click Continue.","tab":{tab},"timeoutSeconds":20}}"#);
        let sh2 = sh.clone();
        let waiter = std::thread::spawn(move || {
            sh2(&format!(
                "docker exec dumbot-browser browse handoff --json '{msg}'"
            ))
        });
        std::thread::sleep(Duration::from_secs(5));
        let st: Status = b.call(Request::Status).unwrap();
        let h = st.browser.unwrap().handoffs;
        assert!(
            h.iter()
                .any(|h| h.tab.to_string() == tab && h.url.contains("example.com")),
            "{h:?}"
        );
        waiter.join().unwrap();
        let st: Status = b.call(Request::Status).unwrap();
        assert!(st.browser.unwrap().handoffs.is_empty());
    }
}
