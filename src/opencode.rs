//! A small client for the shared opencode background service (the one the TUI uses), so
//! sessions dumBot creates can also be opened with `opencode -s <id>`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use serde_json::{Value, json};

use crate::store::ModelRef;

#[derive(Clone)]
pub struct Client {
    url: String,
    auth: String,
    agent: ureq::Agent,
}

/// One rendered entry of a session transcript.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Entry {
    User(String),
    Text(String),
    Reasoning(String),
    Tool {
        name: String,
        summary: String,
        status: String,
    },
    Shell {
        command: String,
        status: String,
    },
    Error(String),
}

/// Bare web addresses in an entry's text: the byte span each one covers, and the URL to open
/// for it (a `www.…` without a scheme opens as `https://…`). The scan stops at whitespace and
/// at brackets and quotes, and leaves off a trailing `,` `.` `;` `:` `!` `?` that reads as
/// punctuation rather than part of the address. The apps turn the spans into clickable links.
pub fn url_spans(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    const STOP: &str = "()[]{}<>\"'`|";
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &text[i..];
        let scheme = ["https://", "http://"]
            .iter()
            .find(|m| {
                rest.get(..m.len())
                    .is_some_and(|r| r.eq_ignore_ascii_case(m))
            })
            .map(|m| m.len());
        let bare = scheme.is_none()
            && rest.starts_with("www.")
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric());
        if scheme.is_none() && !bare {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let mut end = i;
        for (p, ch) in text[i..].char_indices() {
            if ch.is_whitespace() || STOP.contains(ch) {
                break;
            }
            end = i + p + ch.len_utf8();
        }
        let body = text[i..end].trim_end_matches(|c| ",.;:!?".contains(c));
        // `www.` alone is a word; an address needs something after its scheme.
        let ok = if bare {
            body.get(4..).is_some_and(|rest| rest.contains('.'))
        } else {
            body.len() > scheme.unwrap_or(0)
        };
        if ok {
            let url = if bare {
                format!("https://{body}")
            } else {
                body.to_string()
            };
            spans.push((i..i + body.len(), url));
            i += body.len();
        } else {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    spans
}

#[cfg(test)]
mod url_tests {
    use super::url_spans;

    #[test]
    fn finds_addresses_in_prose() {
        let t = "See https://Example.com/a?b=1, plus www.foo.co/x. and http://x.io#y) ok";
        let spans = url_spans(t);
        assert_eq!(spans[0].1, "https://Example.com/a?b=1");
        assert_eq!(spans[1].1, "https://www.foo.co/x");
        assert_eq!(&t[spans[1].0.clone()], "www.foo.co/x");
        assert_eq!(spans[2].1, "http://x.io#y");
        let bare = "no link here, www alone is too.";
        assert!(url_spans(bare).is_empty());
    }
}

/// A message the user sent to a run that hasn't taken it yet. A working run holds it in
/// opencode's queue, so it only lands in the transcript when the run finishes; the apps
/// show it subdued until then.
#[derive(Debug, Clone, PartialEq)]
pub struct Queued {
    pub text: String,
    /// How many user messages this text was in the transcript when it was queued, so a
    /// repeat of an earlier message only counts as landed when a new copy appears.
    seen: usize,
}

impl Queued {
    pub fn new(text: String, snap: Option<&Snapshot>) -> Queued {
        Queued {
            seen: snap.map(|s| s.user_count(&text)).unwrap_or(0),
            text,
        }
    }

    /// Whether the run has taken the message: a new copy is in the transcript.
    pub fn landed(&self, snap: &Snapshot) -> bool {
        snap.user_count(&self.text) > self.seen
    }
}

impl Snapshot {
    /// How many user messages in the transcript say exactly `text`.
    fn user_count(&self, text: &str) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e, Entry::User(t) if t == text))
            .count()
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Permission {
    pub id: String,
    pub action: String,
    pub resources: Vec<String>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub entries: Vec<Entry>,
    pub running: bool,
    pub permissions: Vec<Permission>,
    /// Questions the agent is waiting on (opencode's forms).
    #[serde(default)]
    pub forms: Vec<Form>,
    pub usage: Usage,
}

/// A question from the agent: one or more fields to answer, as opencode sends them.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Form {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub fields: Vec<FormField>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FormField {
    pub key: String,
    /// `string`, `number`, `integer`, `boolean`, `multiselect` or `external` (a link to open).
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub description: String,
    pub placeholder: String,
    pub required: bool,
    pub hidden: bool,
    pub options: Vec<FormOption>,
    /// Whether an answer of one's own is allowed besides the options.
    pub custom: bool,
    pub default: Value,
    pub url: String,
    /// Shown only when every condition holds for the answers above it.
    pub when: Vec<FormWhen>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FormOption {
    pub value: String,
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FormWhen {
    pub key: String,
    /// `eq` or `neq`.
    pub op: String,
    pub value: Value,
}

impl FormField {
    pub fn label(&self) -> &str {
        if self.title.is_empty() {
            &self.key
        } else {
            &self.title
        }
    }

    /// Whether to show it, given the answers to the fields above it.
    pub fn visible(&self, answers: &serde_json::Map<String, Value>) -> bool {
        !self.hidden
            && self.when.iter().all(|w| {
                let v = answers.get(&w.key).unwrap_or(&Value::Null);
                (v == &w.value) == (w.op != "neq")
            })
    }

    /// The options picked: `picks` (what the user chose) when there is one, else the
    /// default's. Booleans pick `"true"` or `"false"`.
    pub fn picked(&self, picks: Option<&Vec<String>>) -> Vec<String> {
        if let Some(p) = picks {
            return p.clone();
        }
        match &self.default {
            Value::String(s) => vec![s.clone()],
            Value::Bool(b) => vec![b.to_string()],
            Value::Array(a) => a
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    }
    /// The picks after tapping option `value`: toggled in a multiselect, else the only one.
    pub fn pick(&self, picks: Option<&Vec<String>>, value: &str) -> Vec<String> {
        if self.kind != "multiselect" {
            return vec![value.to_string()];
        }
        let mut p = self.picked(picks);
        match p.iter().position(|x| x == value) {
            Some(i) => {
                p.remove(i);
            }
            None => p.push(value.to_string()),
        }
        p
    }

    /// Whether it takes typed text: free text, a number, or an answer of one's own.
    pub fn typed(&self) -> bool {
        match self.kind.as_str() {
            "number" | "integer" => true,
            "string" => self.options.is_empty() || self.custom,
            "multiselect" => self.custom,
            _ => false,
        }
    }

    /// The typed text's placeholder.
    pub fn hint(&self) -> String {
        if !self.placeholder.is_empty() {
            return self.placeholder.clone();
        }
        if !self.options.is_empty() {
            return "Or your own answer".into();
        }
        match &self.default {
            Value::Null => String::new(),
            Value::String(d) => d.clone(),
            d => d.to_string(),
        }
    }
}

impl Form {
    /// The fields to show, given what's been picked and typed so far.
    pub fn shown(
        &self,
        picks: &dyn Fn(&str) -> Option<Vec<String>>,
        typed: &dyn Fn(&str) -> String,
    ) -> Vec<&FormField> {
        let so_far = self.collect(picks, typed, false).unwrap_or_default();
        self.fields
            .iter()
            .filter(|f| f.kind == "external" || f.visible(&so_far))
            .collect()
    }

    /// The answer to send, from what's picked (`picks`, by field key) and typed (`typed`), or
    /// what's still missing.
    pub fn answer(
        &self,
        picks: &dyn Fn(&str) -> Option<Vec<String>>,
        typed: &dyn Fn(&str) -> String,
    ) -> Result<serde_json::Map<String, Value>, String> {
        self.collect(picks, typed, true)
    }

    /// `strict`: fail on a missing or malformed answer; otherwise leave it out.
    fn collect(
        &self,
        picks: &dyn Fn(&str) -> Option<Vec<String>>,
        typed: &dyn Fn(&str) -> String,
        strict: bool,
    ) -> Result<serde_json::Map<String, Value>, String> {
        let mut out = serde_json::Map::new();
        for f in &self.fields {
            if f.kind == "external" {
                continue;
            }
            if f.hidden {
                if !f.default.is_null() {
                    out.insert(f.key.clone(), f.default.clone());
                }
                continue;
            }
            if !f.visible(&out) {
                continue;
            }
            let picked = f.picked(picks(&f.key).as_ref());
            let own = typed(&f.key).trim().to_string();
            let value = match f.kind.as_str() {
                "boolean" => picked.first().map(|p| Value::Bool(p == "true")),
                "multiselect" => {
                    let mut all = picked;
                    if f.custom && !own.is_empty() {
                        all.push(own);
                    }
                    (!all.is_empty()).then(|| json!(all))
                }
                "number" | "integer" => {
                    let parsed = if own.is_empty() {
                        Ok((!f.default.is_null()).then(|| f.default.clone()))
                    } else if f.kind == "integer" {
                        own.parse::<i64>()
                            .map(|n| Some(json!(n)))
                            .map_err(|_| format!("{} needs a whole number", f.label()))
                    } else {
                        own.parse::<f64>()
                            .map(|n| Some(json!(n)))
                            .map_err(|_| format!("{} needs a number", f.label()))
                    };
                    match parsed {
                        Ok(v) => v,
                        Err(e) if strict => return Err(e),
                        Err(_) => None,
                    }
                }
                _ if !own.is_empty() && (f.options.is_empty() || f.custom) => Some(json!(own)),
                _ => picked.into_iter().next().map(Value::String),
            };
            match value {
                Some(v) => {
                    out.insert(f.key.clone(), v);
                }
                None if f.required && strict => {
                    return Err(format!("{} needs an answer", f.label()));
                }
                None => {}
            }
        }
        Ok(out)
    }
}

/// A session's model and what it has used so far.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    pub model: Option<ModelRef>,
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost: f64,
}

/// `messages` newest first. A session that was never given a model has none of its own, so
/// its newest reply's model shows what it's actually using.
fn usage(info: &Value, messages: &Value) -> Usage {
    let t = &info["tokens"];
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let model_ref = |m: &Value| match (m["providerID"].as_str(), m["id"].as_str()) {
        (Some(provider), Some(id)) => Some(ModelRef {
            provider: provider.into(),
            id: id.into(),
        }),
        _ => None,
    };
    let replied = messages
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["type"] == "assistant")
        .find_map(|m| model_ref(&m["model"]));
    Usage {
        model: model_ref(&info["model"]).or(replied),
        input: n(&t["input"]),
        output: n(&t["output"]),
        reasoning: n(&t["reasoning"]),
        cache_read: n(&t["cache"]["read"]),
        cache_write: n(&t["cache"]["write"]),
        cost: info["cost"].as_f64().unwrap_or(0.0),
    }
}

fn service_file() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"))
        .join("opencode/service.json")
}

impl Client {
    /// Finds the background service, starting it when it isn't registered or healthy.
    pub fn connect() -> Result<Client> {
        if let Ok(c) = Self::from_file()
            && c.get("/api/info").is_ok()
        {
            return Ok(c);
        }
        let status = Command::new("opencode")
            .args(["service", "start"])
            .status()
            .context("run `opencode service start`")?;
        if !status.success() {
            return Err(anyhow!("`opencode service start` failed"));
        }
        let c = Self::from_file()?;
        c.get("/api/info")?;
        Ok(c)
    }

    /// A server at `url` (a bot's container) that wants `password`.
    pub fn new(url: &str, password: &str) -> Client {
        let auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"))
        );
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(30))
            .build();
        Client {
            url: url.trim_end_matches('/').to_string(),
            auth,
            agent,
        }
    }

    /// Whether the server answers.
    pub fn healthy(&self) -> bool {
        self.agent
            .get(&format!("{}/api/info", self.url))
            .set("Authorization", &self.auth)
            .timeout(Duration::from_secs(2))
            .call()
            .is_ok()
    }

    fn from_file() -> Result<Client> {
        let raw = std::fs::read(service_file()).context("opencode service is not registered")?;
        let v: Value = serde_json::from_slice(&raw)?;
        let url = v["url"]
            .as_str()
            .ok_or_else(|| anyhow!("service.json has no url"))?
            .trim_end_matches('/')
            .to_string();
        Ok(Client::new(&url, v["password"].as_str().unwrap_or("")))
    }

    fn get(&self, path: &str) -> Result<Value> {
        let r = self
            .agent
            .get(&format!("{}{path}", self.url))
            .set("Authorization", &self.auth)
            .call();
        Ok(map_err(r)?.into_json()?)
    }

    fn post(&self, path: &str, body: Value) -> Result<Value> {
        let r = self
            .agent
            .post(&format!("{}{path}", self.url))
            .set("Authorization", &self.auth)
            .send_json(body);
        // Some endpoints (switching a session's model) answer with no body.
        let text = map_err(r)?.into_string()?;
        if text.trim().is_empty() {
            Ok(Value::Null)
        } else {
            Ok(serde_json::from_str(&text)?)
        }
    }

    pub fn create_session(
        &self,
        title: &str,
        dir: &Path,
        agent: &str,
        model: Option<&ModelRef>,
    ) -> Result<String> {
        let mut body = json!({ "title": title, "agent": agent, "location": { "directory": dir } });
        if let Some(m) = model {
            body["model"] = json!({ "id": m.id, "providerID": m.provider });
        }
        let v = self.post("/api/session", body)?;
        v["data"]["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("session create returned no id"))
    }

    /// Waits (a few seconds at most) until opencode sees `dir` as its own project with
    /// `agent` in it. A folder opencode first saw before it was a git repository stays in
    /// opencode's "global" project for a moment, where the folder's agents don't exist.
    pub fn await_agent(&self, dir: &Path, agent: &str) -> Result<()> {
        let dir_q = format!(
            "location%5Bdirectory%5D={}",
            urlencode(&dir.display().to_string())
        );
        for _ in 0..20 {
            let ok = self.get(&format!("/api/agent?{dir_q}")).is_ok_and(|v| {
                v["data"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x["id"] == agent))
            });
            if ok {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err(anyhow!(
            "opencode doesn't see the {agent} agent in {}",
            dir.display()
        ))
    }

    pub fn set_model(&self, id: &str, m: &ModelRef) -> Result<()> {
        self.post(
            &format!("/api/session/{id}/model"),
            json!({ "model": { "id": m.id, "providerID": m.provider } }),
        )?;
        Ok(())
    }

    /// Enabled models as `(provider/id, name, provider)`, sorted by provider then name.
    /// Stored integration credentials (providers' and MCP servers' logins), secrets included.
    pub fn credentials(&self) -> Result<Vec<Value>> {
        Ok(self.get("/api/credential")?["data"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    /// Stores `entry` (as `credentials` lists it) under the same id, replacing any there.
    pub fn put_credential(&self, entry: &Value, replace: bool) -> Result<()> {
        let id = entry["id"].as_str().unwrap_or_default();
        if replace {
            let r = self
                .agent
                .delete(&format!("{}/api/credential/{id}", self.url))
                .set("Authorization", &self.auth)
                .call();
            map_err(r)?;
        }
        self.post(
            "/api/credential",
            json!({
                "id": id,
                "integrationID": entry["integrationID"],
                "label": entry["label"],
                "value": entry["value"],
                "activate": entry["active"].as_bool().unwrap_or(true),
            }),
        )?;
        Ok(())
    }

    pub fn models(&self) -> Result<Vec<(String, String, String)>> {
        let v = self.get("/api/model")?;
        let mut out: Vec<_> = v["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| {
                m["enabled"].as_bool().unwrap_or(true) && m["status"].as_str() != Some("deprecated")
            })
            .filter_map(|m| {
                let (id, provider) = (m["id"].as_str()?, m["providerID"].as_str()?);
                let name = m["name"].as_str().unwrap_or(id);
                Some((
                    format!("{provider}/{id}"),
                    name.to_string(),
                    provider.to_string(),
                ))
            })
            .collect();
        out.sort_by(|a, b| (&a.2, &a.1).cmp(&(&b.2, &b.1)));
        Ok(out)
    }

    pub fn prompt(&self, id: &str, text: &str) -> Result<()> {
        self.post(
            &format!("/api/session/{id}/prompt"),
            json!({ "text": text }),
        )?;
        Ok(())
    }

    pub fn interrupt(&self, id: &str) -> Result<()> {
        self.post(&format!("/api/session/{id}/interrupt"), json!({}))?;
        Ok(())
    }

    pub fn reply_permission(&self, id: &str, request: &str, decision: &str) -> Result<()> {
        self.post(
            &format!("/api/session/{id}/permission/{request}/reply"),
            json!({ "decision": decision }),
        )?;
        Ok(())
    }

    pub fn reply_form(&self, id: &str, form: &str, answer: Value) -> Result<()> {
        self.post(
            &format!("/api/session/{id}/form/{form}/reply"),
            json!({ "answer": answer }),
        )?;
        Ok(())
    }

    pub fn cancel_form(&self, id: &str, form: &str) -> Result<()> {
        let r = self
            .agent
            .delete(&format!("{}/api/session/{id}/form/{form}", self.url))
            .set("Authorization", &self.auth)
            .call();
        map_err(r)?;
        Ok(())
    }

    /// Ids of the sessions being worked in right now, counting a session as working while
    /// any of its subagents are (it goes idle while it waits for their reports).
    pub fn active_sessions(&self) -> Result<std::collections::HashSet<String>> {
        let v = self.get("/api/session/active")?;
        let mut out: std::collections::HashSet<String> = v["data"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for id in out.clone() {
            let mut at = id;
            // Up through parents: a subagent's own subagent keeps the run working too.
            while let Ok(info) = self.get(&format!("/api/session/{at}")) {
                match info["data"]["parentID"].as_str() {
                    Some(parent) if out.insert(parent.to_string()) => at = parent.to_string(),
                    _ => break,
                }
            }
        }
        Ok(out)
    }

    pub fn snapshot(&self, id: &str) -> Result<Snapshot> {
        let messages = self.get(&format!("/api/session/{id}/message?order=desc&limit=200"))?;
        let active = self.active_sessions()?;
        let info = self.get(&format!("/api/session/{id}"))?;
        let permissions = self
            .get(&format!("/api/session/{id}/permission"))
            .unwrap_or(Value::Null);
        let forms = self
            .get(&format!("/api/session/{id}/form"))
            .unwrap_or(Value::Null);
        Ok(Snapshot {
            forms: forms["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| serde_json::from_value(f.clone()).ok())
                .collect(),
            entries: messages["data"]
                .as_array()
                .map(|m| m.iter().rev().flat_map(entries).collect())
                .unwrap_or_default(),
            running: active.contains(id),
            usage: usage(&info["data"], &messages["data"]),
            permissions: permissions["data"]
                .as_array()
                .map(|p| {
                    p.iter()
                        .map(|p| Permission {
                            id: p["id"].as_str().unwrap_or("").into(),
                            action: p["action"].as_str().unwrap_or("").into(),
                            resources: p["resources"]
                                .as_array()
                                .map(|r| {
                                    r.iter()
                                        .filter_map(|x| x.as_str().map(str::to_string))
                                        .collect()
                                })
                                .unwrap_or_default(),
                            message: p["message"].as_str().unwrap_or("").into(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn map_err(r: Result<ureq::Response, ureq::Error>) -> Result<ureq::Response> {
    match r {
        Ok(r) => Ok(r),
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            let msg = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_string))
                .unwrap_or(body);
            Err(anyhow!("opencode {code}: {msg}"))
        }
        Err(e) => Err(anyhow!("opencode: {e}")),
    }
}

fn entries(m: &Value) -> Vec<Entry> {
    let mut out = Vec::new();
    match m["type"].as_str().unwrap_or("") {
        "user" => out.push(Entry::User(m["text"].as_str().unwrap_or("").into())),
        "shell" => out.push(Entry::Shell {
            command: m["command"].as_str().unwrap_or("").into(),
            status: m["status"].as_str().unwrap_or("").into(),
        }),
        "assistant" => {
            for c in m["content"].as_array().into_iter().flatten() {
                match c["type"].as_str().unwrap_or("") {
                    "text" => out.push(Entry::Text(c["text"].as_str().unwrap_or("").into())),
                    "reasoning" => {
                        let t = c["text"].as_str().unwrap_or("").trim();
                        if !t.is_empty() {
                            out.push(Entry::Reasoning(t.into()));
                        }
                    }
                    "tool" => out.push(Entry::Tool {
                        name: c["name"].as_str().unwrap_or("tool").into(),
                        summary: tool_summary(&c["state"]["input"]),
                        status: c["state"]["status"].as_str().unwrap_or("").into(),
                    }),
                    _ => {}
                }
            }
            if let Some(e) = m["error"]["message"].as_str() {
                out.push(Entry::Error(e.into()));
            }
        }
        _ => {}
    }
    out
}

/// The most telling input of a tool call: a command, a path or a pattern.
fn tool_summary(input: &Value) -> String {
    for key in [
        "command",
        "description",
        "filePath",
        "path",
        "pattern",
        "url",
        "query",
    ] {
        if let Some(s) = input[key].as_str() {
            let line = s.lines().next().unwrap_or("");
            return if line.chars().count() > 120 {
                format!("{}…", line.chars().take(120).collect::<String>())
            } else {
                line.into()
            };
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_message_lands_only_when_a_new_copy_appears() {
        let snap = |texts: &[&str]| Snapshot {
            entries: texts.iter().map(|t| Entry::User((*t).into())).collect(),
            ..Snapshot::default()
        };
        let empty = snap(&[]);
        let msg = Queued::new("continue".into(), Some(&empty));
        assert!(!msg.landed(&empty));
        // A copy that was already in the transcript when queued doesn't land it.
        let had_one = snap(&["continue"]);
        assert!(!Queued::new("continue".into(), Some(&had_one)).landed(&had_one));
        // The flushed copy does.
        assert!(msg.landed(&had_one));
        // And a second copy lands one queued against the first.
        let again = Queued::new("continue".into(), Some(&had_one));
        assert!(again.landed(&snap(&["continue", "continue"])));
    }

    #[test]
    fn answers_a_form_as_opencode_sends_it() {
        let form: Form = serde_json::from_value(json!({
            "id": "frm_1",
            "sessionID": "ses_1",
            "title": "Deploy?",
            "fields": [
                { "key": "env", "type": "string", "required": true,
                  "options": [{ "value": "prod", "label": "Production" },
                              { "value": "staging", "label": "Staging" }] },
                { "key": "why", "type": "string", "required": true,
                  "when": [{ "key": "env", "op": "eq", "value": "prod" }] },
                { "key": "notify", "type": "boolean", "default": true },
                { "key": "regions", "type": "multiselect", "custom": true,
                  "options": [{ "value": "us", "label": "US" }, { "value": "eu", "label": "EU" }] },
                { "key": "replicas", "type": "integer" },
                { "key": "docs", "type": "external", "url": "https://example.com" }
            ]
        }))
        .unwrap();
        let none = |_: &str| None;
        let empty = |_: &str| String::new();
        assert_eq!(
            form.answer(&none, &empty),
            Err("env needs an answer".into())
        );
        // `why` only shows (and is only required) for production.
        let staging = |k: &str| (k == "env").then(|| vec!["staging".to_string()]);
        assert_eq!(form.shown(&staging, &empty).len(), 5);
        assert_eq!(
            Value::Object(form.answer(&staging, &empty).unwrap()),
            json!({ "env": "staging", "notify": true })
        );
        let prod = |k: &str| match k {
            "env" => Some(vec!["prod".to_string()]),
            "regions" => Some(form.fields[3].pick(None, "eu")),
            _ => None,
        };
        let typed = |k: &str| match k {
            "why" => "hotfix".to_string(),
            "regions" => "ap".to_string(),
            "replicas" => "3".to_string(),
            _ => String::new(),
        };
        assert_eq!(form.shown(&prod, &typed).len(), 6);
        assert_eq!(
            Value::Object(form.answer(&prod, &typed).unwrap()),
            json!({ "env": "prod", "why": "hotfix", "notify": true,
                    "regions": ["eu", "ap"], "replicas": 3 })
        );
        let bad = |k: &str| {
            if k == "replicas" {
                "lots".into()
            } else {
                typed(k)
            }
        };
        assert_eq!(
            form.answer(&prod, &bad),
            Err("replicas needs a whole number".into())
        );
    }
}
