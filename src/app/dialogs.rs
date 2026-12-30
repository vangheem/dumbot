//! The modal dialogs: run now, env vars, container settings and issues, MCP servers,
//! file upload, server connect/pairing, the confirm modals, and the modal scaffolding
//! (modal, cancel, label) they are all built from.

use super::*;

fn env_dialog(s: &App, e: &EnvEdit, k: &Kit, layer: &mut Vec<El>) {
    let mine = e
        .bot
        .as_ref()
        .map_or(&e.env.global, |b| e.env.bots.get(b).unwrap_or(&EMPTY_VARS));
    let mut rows = col().w_full().gap(4.0);
    for name in mine.keys() {
        let n = name.clone();
        rows = rows.child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(
                    text(name.clone())
                        .font(k.ty.mono)
                        .color(k.c.text_base)
                        .grow(1.0),
                )
                .child(text("set").font(k.ty.small).color(k.c.text_faint))
                .child(
                    small("Remove", ButtonVariant::GhostFaint)
                        .on_press(move |s: &mut App| s.remove_env(&n))
                        .build(k),
                )
                .key(format!("env/{name}")),
        );
    }
    if e.bot.is_some() {
        for name in e.env.global.keys().filter(|n| !mine.contains_key(*n)) {
            rows = rows.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(
                        text(name.clone())
                            .font(k.ty.mono)
                            .color(k.c.text_faint)
                            .grow(1.0),
                    )
                    .child(text("global").font(k.ty.small).color(k.c.text_faint))
                    .key(format!("env/global/{name}")),
            );
        }
    }
    if mine.is_empty() && (e.bot.is_none() || e.env.global.is_empty()) {
        rows = rows.child(
            text("No variables yet.")
                .font(k.ty.small)
                .color(k.c.text_faint),
        );
    }
    let name = TextInput::new(&e.name)
        .placeholder("Name, e.g. API_TOKEN")
        .width(None)
        .on_edit(|s: &mut App| &mut s.env_edit.as_mut().expect("dialog open").name)
        .on_submit(|s: &mut App, _| s.add_env())
        .build(k);
    let value = TextInput::new(&e.value)
        .placeholder("Value")
        .secure()
        .width(None)
        .on_edit(|s: &mut App| &mut s.env_edit.as_mut().expect("dialog open").value)
        .on_submit(|s: &mut App, _| s.add_env())
        .build(k);
    let add = small("Add", ButtonVariant::Outline)
        .on_press(|s: &mut App| s.add_env())
        .build(k);
    let done = Button::new("Done")
        .variant(ButtonVariant::Contrast)
        .on_press(close_dialogs)
        .build(k);
    let (title, desc) = match &e.bot {
        None => (
            "Environment variables".to_string(),
            "Every bot's shell commands, scripts and subagents get these. Bots see only the names; values are hidden from them, even in command output. A bot's own variable of the same name wins.",
        ),
        Some(b) => (
            format!(
                "{} environment",
                s.bots.get(b).map_or(b.as_str(), |x| x.name.as_str())
            ),
            "This bot's shell commands, scripts and subagents get these as well as the global ones. Bots see only the names; values are hidden from them, even in command output.",
        ),
    };
    modal(
        "environment",
        &title,
        Some(desc),
        vec![
            rows,
            name,
            value,
            row().w_full().child(row().grow(1.0)).child(add),
        ],
        vec![done],
        k,
        layer,
    );
}

fn toggle_row(
    k: &Kit,
    title: &str,
    about: &str,
    caveat: Option<&str>,
    on: bool,
    flip: impl Fn(&mut App) + 'static,
) -> El {
    let mut info = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(title.to_string())
            .font(k.ty.ui_medium)
            .color(k.c.text_base),
    );
    if !about.is_empty() {
        info = info.child(
            text(about.to_string())
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap(),
        );
    }
    if let Some(c) = caveat {
        info = info.child(
            text(format!("Warning: {c}."))
                .font(k.ty.small)
                .color(k.c.warning.fg)
                .wrap(),
        );
    }
    row().w_full().gap(12.0).items_center().child(info).child(
        small(
            if on { "On" } else { "Off" },
            if on {
                ButtonVariant::Contrast
            } else {
                ButtonVariant::Outline
            },
        )
        .on_press(flip)
        .build(k),
    )
}

fn peers_dialog(s: &App, slug: &str, peers: &BTreeSet<String>, k: &Kit, layer: &mut Vec<El>) {
    let mut body = Vec::new();
    let unavailable = peers.iter().filter(|peer| !s.bots.contains_key(*peer));
    for peer in s.bots.keys().chain(unavailable) {
        if peer == slug {
            continue;
        }
        let (name, about) = s.bots.get(peer).map_or_else(
            || (peer.as_str(), "Bot unavailable"),
            |bot| (bot.name.as_str(), peer.as_str()),
        );
        let id = peer.clone();
        body.push(
            toggle_row(
                k,
                name,
                about,
                None,
                peers.contains(peer),
                move |s: &mut App| {
                    let (_, peers) = s.peers_edit.as_mut().expect("dialog open");
                    if !peers.remove(&id) {
                        peers.insert(id.clone());
                    }
                },
            )
            .key(format!("peer/{peer}")),
        );
    }
    if body.is_empty() {
        body.push(
            text("There are no other bots on this host.")
                .font(k.ty.small)
                .color(k.c.text_faint),
        );
    }
    let save = Button::new("Save")
        .variant(ButtonVariant::Contrast)
        .on_press(|s: &mut App| s.save_peers())
        .build(k);
    let name = s.bots.get(slug).map_or(slug, |b| b.name.as_str());
    modal(
        "bot-messaging",
        &format!("{name} bot messaging"),
        Some(
            "Choose which bots this bot can message. Their names and purposes appear in each new run. To allow replies, enable this bot in the other bot's messaging settings too.",
        ),
        body,
        vec![cancel(k), save],
        k,
        layer,
    );
}

fn sandbox_dialog(s: &App, e: &SandboxEdit, k: &Kit, layer: &mut Vec<El>) {
    let mut body = vec![label(k, "Tools")];
    for t in container::TOOLS {
        let on = e.sandbox.has_tool(t.id);
        let id = t.id;
        body.push(
            toggle_row(k, t.name, t.about, None, on, move |s: &mut App| {
                let tools = &mut s.sandbox_edit.as_mut().expect("dialog open").sandbox.tools;
                if let Some(i) = tools.iter().position(|x| x == id) {
                    tools.remove(i);
                } else {
                    tools.push(id.into());
                }
            })
            .key(format!("tool/{id}")),
        );
    }
    body.push(label(k, "MCP servers from your opencode config"));
    if e.servers.is_empty() {
        body.push(
            text("Your opencode config has no MCP servers.")
                .font(k.ty.small)
                .color(k.c.text_faint),
        );
    }
    for (name, caveat) in &e.servers {
        let on = e.sandbox.mcp.contains(name);
        let n = name.clone();
        body.push(
            toggle_row(k, name, "", caveat.as_deref(), on, move |s: &mut App| {
                let mcp = &mut s.sandbox_edit.as_mut().expect("dialog open").sandbox.mcp;
                if let Some(i) = mcp.iter().position(|x| x == &n) {
                    mcp.remove(i);
                } else {
                    mcp.push(n.clone());
                }
            })
            .key(format!("mcp/{name}")),
        );
    }
    body.push(
        text("This bot's own MCP servers are under ••• › MCP….")
            .font(k.ty.small)
            .color(k.c.text_faint),
    );
    body.push(label(
        k,
        "More folders (read-write, same path; one per line)",
    ));
    body.push(
        TextArea::new(&e.mounts)
            .placeholder("~/projects/notes")
            .auto_grow(2, 8)
            .width(None)
            .on_edit(|s: &mut App| &mut s.sandbox_edit.as_mut().expect("dialog open").mounts)
            .build(k),
    );
    let save = Button::new("Save")
        .variant(ButtonVariant::Contrast)
        .on_press(|s: &mut App| s.save_sandbox())
        .build(k);
    let name = s
        .bots
        .get(&e.slug)
        .map_or(e.slug.as_str(), |b| b.name.as_str());
    modal(
        "sandbox",
        &format!("{name} container"),
        Some(
            "Every run happens in this bot's Docker container, with opencode, its folder and your opencode config. Turn on what else it needs. Changes take effect on its next run.",
        ),
        body,
        vec![cancel(k), save],
        k,
        layer,
    );
}

fn issues_dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let mut body = Vec::new();
    if s.issues.is_empty() {
        body.push(text("No issues.").font(k.ty.ui).color(k.c.text_muted));
    }
    for (i, issue) in s.issues.iter().enumerate() {
        let who = issue.bot.as_ref().map_or("All bots".to_string(), |b| {
            s.bots.get(b).map_or(b.clone(), |x| x.name.clone())
        });
        let tone = if issue.warning {
            k.c.warning.fg
        } else {
            k.c.danger.fg
        };
        body.push(
            col()
                .w_full()
                .gap(4.0)
                .padding(10.0)
                .radius(8.0)
                .fill(k.c.layer_01)
                .child(text(who).font(k.ty.small_medium).color(tone))
                .child(
                    text(issue.problem.clone())
                        .font(k.ty.small)
                        .color(k.c.text_base)
                        .wrap()
                        .selectable(true),
                )
                .child(
                    text(issue.fix.clone())
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap()
                        .selectable(true),
                )
                .child(copy_button(k, format!("{}\n{}", issue.problem, issue.fix)))
                .key(format!("issue/{i}")),
        );
    }
    let recheck = Button::new("Check again")
        .variant(ButtonVariant::Ghost)
        .on_press(|s: &mut App| s.next_doctor = 0.0)
        .build(k);
    let done = Button::new("Done")
        .variant(ButtonVariant::Contrast)
        .on_press(close_dialogs)
        .build(k);
    modal(
        "issues",
        "Running bots",
        Some(
            "What's keeping bots from running, or something they use from working. `dumbot doctor` shows the same.",
        ),
        vec![
            col()
                .w_full()
                .gap(8.0)
                .max_h(480.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .children(body),
        ],
        vec![recheck, done],
        k,
        layer,
    );
}

fn mcp_dialog(s: &App, e: &McpEdit, k: &Kit, layer: &mut Vec<El>) {
    let mut body = Vec::new();
    let row_for = |name: &str, v: &serde_json::Value, actions: Option<El>| {
        let kind = if v["type"] == "local" {
            "Local"
        } else {
            "Remote"
        };
        let mut r = row()
            .w_full()
            .gap(10.0)
            .items_center()
            .px(10.0)
            .py(8.0)
            .radius(8.0)
            .fill(k.c.layer_01)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        row()
                            .gap(8.0)
                            .items_center()
                            .child(
                                text(name.to_string())
                                    .font(k.ty.ui_medium)
                                    .color(k.c.text_base),
                            )
                            .child(text(kind).font(k.ty.small).color(k.c.text_faint)),
                    )
                    .child(
                        text(mcp::summary(v))
                            .font(k.ty.mono)
                            .color(k.c.text_muted)
                            .truncate(),
                    ),
            );
        if let Some(a) = actions {
            r = r.child(a);
        }
        r
    };
    if e.servers.is_empty() {
        body.push(
            text("No servers yet. Add one below.")
                .font(k.ty.small)
                .color(k.c.text_faint),
        );
    }
    for (name, v) in &e.servers {
        let (n1, n2, v1) = (name.clone(), name.clone(), v.clone());
        let actions = row()
            .gap(4.0)
            .child(
                small("Edit", ButtonVariant::Ghost)
                    .on_press(move |s: &mut App| {
                        if let Some(e) = &mut s.mcp_edit {
                            e.set_form(mcp::Form::of(&n1, &v1), Some(n1.clone()));
                        }
                    })
                    .build(k),
            )
            .child(
                small("Remove", ButtonVariant::GhostFaint)
                    .on_press(move |s: &mut App| s.remove_mcp(&n2))
                    .build(k),
            );
        body.push(row_for(name, v, Some(actions)).key(format!("mcp/{name}")));
    }
    if !e.installed.is_empty() {
        body.push(label(k, "Installed by the bot (`dumbot mcp`)"));
        for (name, v) in &e.installed {
            body.push(row_for(name, v, None).key(format!("mcp-installed/{name}")));
        }
    }
    if !e.global.is_empty() {
        body.push(
            text(format!(
                "It also gets every bot's: {}.",
                e.global.join(", ")
            ))
            .font(k.ty.small)
            .color(k.c.text_faint)
            .wrap(),
        );
    }

    // The form.
    let editing = e.editing.clone();
    body.push(label(
        k,
        &match &editing {
            Some(n) => format!("Edit {n}"),
            None => "Add a server".into(),
        },
    ));
    body.push(
        row()
            .w_full()
            .gap(8.0)
            .items_center()
            .child(
                TextInput::new(&e.name)
                    .placeholder("Name, e.g. gmail")
                    .width(Some(200.0))
                    .on_edit(|s: &mut App| &mut s.mcp_edit.as_mut().expect("dialog open").name)
                    .build(k),
            )
            .child(
                SegmentedControl::new(
                    &["Remote".to_string(), "Local".to_string()],
                    Some(!e.remote as usize),
                )
                .width(Some(180.0))
                .on_pick(|s: &mut App, i, _: &mut Tx| {
                    if let Some(e) = &mut s.mcp_edit {
                        e.remote = i == 0;
                    }
                })
                .build(k),
            ),
    );
    body.push(
        TextInput::new(&e.target)
            .placeholder(if e.remote {
                "https://example.com/mcp"
            } else {
                "npx -y @modelcontextprotocol/server-everything"
            })
            .width(None)
            .on_edit(|s: &mut App| &mut s.mcp_edit.as_mut().expect("dialog open").target)
            .on_submit(|s: &mut App, _| s.save_mcp_form())
            .build(k),
    );
    body.push(
        TextArea::new(&e.extra)
            .placeholder(if e.remote {
                "Headers, one per line: Authorization: Bearer {env:API_TOKEN}"
            } else {
                "Environment variables, one per line: API_TOKEN={env:API_TOKEN}"
            })
            .auto_grow(2, 6)
            .width(None)
            .on_edit(|s: &mut App| &mut s.mcp_edit.as_mut().expect("dialog open").extra)
            .build(k),
    );
    let mut form_actions = row().w_full().gap(8.0).child(
        text("{env:NAME} is filled in from your environment variables.")
            .font(k.ty.small)
            .color(k.c.text_faint)
            .grow(1.0),
    );
    if editing.is_some() {
        form_actions = form_actions.child(
            small("Cancel edit", ButtonVariant::Ghost)
                .on_press(|s: &mut App| {
                    if let Some(e) = &mut s.mcp_edit {
                        e.set_form(
                            mcp::Form {
                                remote: true,
                                ..Default::default()
                            },
                            None,
                        );
                    }
                })
                .build(k),
        );
    }
    form_actions = form_actions.child(
        small(
            if editing.is_some() { "Save" } else { "Add" },
            ButtonVariant::Outline,
        )
        .on_press(|s: &mut App| s.save_mcp_form())
        .build(k),
    );
    body.push(form_actions);

    let done = Button::new("Done")
        .variant(ButtonVariant::Contrast)
        .on_press(close_dialogs)
        .build(k);
    let (title, desc) = match &e.bot {
        None => (
            "MCP".to_string(),
            "MCP servers every bot gets, besides the ones from your opencode config each bot turns on under Container…. Local ones run inside each bot's container (which has npx and uvx). Bots get changes from their next run.",
        ),
        Some(b) => (
            format!(
                "{} MCP",
                s.bots.get(b).map_or(b.as_str(), |x| x.name.as_str())
            ),
            "MCP servers only this bot gets. Local ones run inside its container (which has npx and uvx). It gets changes from its next run.",
        ),
    };
    modal(
        "mcp",
        &title,
        Some(desc),
        vec![
            col()
                .w_full()
                .gap(8.0)
                .max_h(560.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .children(body),
        ],
        vec![done],
        k,
        layer,
    );
}

/// Upload files or a folder to the selected bot: choose them, or drop them here.
fn upload_dialog(k: &Kit, layer: &mut Vec<El>) {
    let zone = col()
        .w_full()
        .h(140.0)
        .center()
        .gap(6.0)
        .radius(10.0)
        .border(1.0, k.c.border_muted)
        .fill(k.c.layer_01)
        .child(
            text("Drop files or folders here")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(
            text("They're copied into the bot's files/ folder, wherever it runs.")
                .font(k.ty.small)
                .color(k.c.text_faint),
        )
        .on_drop_files(|s: &mut App, paths: &[std::path::PathBuf], _: &mut Tx| {
            if let Some(slug) = s.selected.clone() {
                s.upload(slug, paths.to_vec());
            }
        });
    let files = Button::new("Choose files…")
        .variant(ButtonVariant::Contrast)
        .on_press_tx(|s: &mut App, tx| s.pick_upload(tx, false))
        .build(k);
    let folder = Button::new("Choose folder…")
        .variant(ButtonVariant::Outline)
        .on_press_tx(|s: &mut App, tx| s.pick_upload(tx, true))
        .build(k);
    modal(
        "upload",
        "Upload",
        Some(
            "Documents, data or references for the bot to use. The bot sees them in files/, and the Files tab lists them.",
        ),
        vec![zone],
        vec![cancel(k), folder, files],
        k,
        layer,
    );
}

fn connect_dialog(s: &App, c: &ConnectEdit, k: &Kit, layer: &mut Vec<El>) {
    let mut body = vec![
        label(k, "Server address"),
        TextInput::new(&c.addr)
            .placeholder("192.168.1.20, myserver:7457 or wss://bots.example.com")
            .width(None)
            .on_edit(|s: &mut App| &mut s.connect.as_mut().expect("dialog open").addr)
            .on_submit(|s: &mut App, _| s.try_connect())
            .build(k),
    ];
    if let Some(code) = &c.code {
        let cmd = format!("dumbot server approve {code}");
        body.push(
            col()
                .w_full()
                .gap(6.0)
                .padding(10.0)
                .radius(8.0)
                .fill(k.c.layer_01)
                .child(
                    text("The server doesn't know this app yet. Ask the server's owner to approve it, or run this on the server:")
                        .font(k.ty.ui)
                        .color(k.c.text_base)
                        .wrap(),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .items_center()
                        .child(
                            text(cmd.clone())
                                .font(k.ty.mono)
                                .color(k.c.text_base)
                                .selectable(true)
                                .grow(1.0),
                        )
                        .child(copy_button(k, cmd)),
                )
                .child(
                    text(format!(
                        "The code comes from both machines' keys, so it only matches if nothing is in between. Server key: {}…",
                        c.pinned
                            .as_ref()
                            .and_then(|p| p.fingerprint.as_deref())
                            .map_or("", |f| &f[..16])
                    ))
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .wrap(),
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
        body.push(
            text(e.clone())
                .font(k.ty.small)
                .color(k.c.danger.fg)
                .wrap()
                .selectable(true),
        );
    }
    let mut actions = Vec::new();
    if s.backend.is_remote() {
        actions.push(
            Button::new("Run bots on this computer")
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut App| s.disconnect())
                .build(k),
        );
    }
    actions.push(cancel(k));
    actions.push(
        Button::new(if c.busy { "Connecting…" } else { "Connect" })
            .variant(ButtonVariant::Contrast)
            .disabled(c.busy || c.code.is_some())
            .on_press(|s: &mut App| s.try_connect())
            .build(k),
    );
    modal(
        "server",
        "Where bots run",
        Some(
            "Bots run on this computer, or on a dumBot server (`dumbot install-server` on that machine). Connected to a server, this app manages its bots, and the server runs them on schedule while the app is closed. The address is host or host:port, or wss://… for a server behind a Cloudflare tunnel (`dumbot server tunnel`). Changing the address keeps the pairing, and only connects to the same server.",
        ),
        body,
        actions,
        k,
        layer,
    );
}

static EMPTY_VARS: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();

/// The "Run now" dialog: a last chance to tell the bot what to focus on before its run.
fn run_dialog(s: &App, slug: &str, edit: &TextEdit, k: &Kit, layer: &mut Vec<El>) {
    let area = TextArea::new(edit)
        .placeholder("What should this run focus on?")
        .auto_grow(3, 10)
        .width(None)
        .on_edit(|s: &mut App| &mut s.new_run.as_mut().expect("dialog open").1)
        .build(k);
    let start = Button::new("Start run")
        .variant(ButtonVariant::Contrast)
        .on_press(|s: &mut App| s.start_new_run())
        .build(k);
    let title = format!("Run {}", s.bots.get(slug).map_or(slug, |b| b.name.as_str()));
    modal(
        "run-now",
        &title,
        Some("What you type becomes your message to the bot. Leave it empty to start a plain run."),
        vec![area],
        vec![cancel(k), start],
        k,
        layer,
    );
}

fn close_dialogs(s: &mut App) {
    s.confirm = None;
    s.new_bot = None;
    s.rename = None;
    s.new_run = None;
    s.instructions = None;
    s.env_edit = None;
    s.show_issues = false;
    s.sandbox_edit = None;
    s.peers_edit = None;
    s.connect = None;
    s.mcp_edit = None;
    s.upload_open = false;
    s.users_edit = None;
    s.sharing_edit = None;
}

fn users_dialog(s: &App, e: &UsersEdit, k: &Kit, layer: &mut Vec<El>) {
    let mut body = vec![label(k, "Users")];
    for u in &s.users {
        let id = u.id.clone();
        let mut line = row().w_full().gap(8.0).items_center().child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(u.name.clone())
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    text(if u.root {
                        format!("{} · root", u.id)
                    } else {
                        u.id.clone()
                    })
                    .font(k.ty.small)
                    .color(k.c.text_faint),
                ),
        );
        if !u.root {
            line = line.child(
                small("Remove", ButtonVariant::GhostFaint)
                    .on_press(move |s: &mut App| s.remove_user(id.clone()))
                    .build(k),
            );
        }
        body.push(line.key(format!("user/{}", u.id)));
    }
    body.push(
        row()
            .w_full()
            .gap(8.0)
            .items_center()
            .child(
                TextInput::new(&e.name)
                    .placeholder("New user's name")
                    .width(None)
                    .on_edit(|s: &mut App| &mut s.users_edit.as_mut().expect("dialog open").name)
                    .on_submit(|s: &mut App, _| s.add_user())
                    .build(k),
            )
            .child(
                small("Add", ButtonVariant::Outline)
                    .on_press(|s: &mut App| s.add_user())
                    .build(k),
            ),
    );
    if !s.waiting.is_empty() {
        body.push(label(k, "Waiting to pair"));
        for p in &s.waiting {
            let fp = p.fingerprint.clone();
            let code = s.waiting_code(&fp);
            let mut card = col()
                .w_full()
                .gap(6.0)
                .padding(10.0)
                .radius(8.0)
                .fill(k.c.layer_01)
                .child(
                    row().w_full().gap(8.0).items_center().child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text(if p.name.is_empty() {
                                    "An app".to_string()
                                } else {
                                    p.name.clone()
                                })
                                .font(k.ty.ui_medium)
                                .color(k.c.text_base),
                            )
                            .child(
                                text(format!("Code: {code}"))
                                    .font(k.ty.mono)
                                    .color(k.c.text_muted),
                            ),
                    ),
                );
            if let Some(t) = e.approve.get(&fp) {
                let edit_fp = fp.clone();
                let submit_fp = fp.clone();
                card = card.child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .items_center()
                        .child(
                            TextInput::new(t)
                                .placeholder("User's name (new, or an existing user's)")
                                .width(None)
                                .on_edit(move |s: &mut App| {
                                    s.users_edit
                                        .as_mut()
                                        .expect("dialog open")
                                        .approve
                                        .get_mut(&edit_fp)
                                        .expect("field")
                                })
                                .on_submit(move |s: &mut App, _| {
                                    s.approve_client(submit_fp.clone())
                                })
                                .build(k),
                        )
                        .child(
                            small("Approve", ButtonVariant::Contrast)
                                .on_press(move |s: &mut App| s.approve_client(fp.clone()))
                                .build(k),
                        ),
                );
            }
            body.push(card.key(format!("waiting/{}", &p.fingerprint[..16])));
        }
    }
    if !s.clients.is_empty() {
        body.push(label(k, "Paired apps"));
        for c in &s.clients {
            let fp = c.fingerprint.clone();
            body.push(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text(if c.name.is_empty() {
                                    c.fingerprint[..16].to_string()
                                } else {
                                    c.name.clone()
                                })
                                .font(k.ty.ui)
                                .color(k.c.text_base),
                            )
                            .child(
                                text(format!(
                                    "{} · {}",
                                    s.user_name(c.user_id()),
                                    c.fingerprint[..16].chars().take(16).collect::<String>()
                                ))
                                .font(k.ty.small)
                                .color(k.c.text_faint),
                            ),
                    )
                    .child(
                        small("Unpair", ButtonVariant::GhostFaint)
                            .on_press(move |s: &mut App| s.revoke_client(fp.clone()))
                            .build(k),
                    ),
            );
        }
    }
    if let Some(err) = &e.error {
        body.push(
            text(err.clone())
                .font(k.ty.small)
                .color(k.c.danger.fg)
                .wrap()
                .selectable(true),
        );
    }
    let done = Button::new("Done")
        .variant(ButtonVariant::Contrast)
        .on_press(close_dialogs)
        .build(k);
    modal(
        "users",
        "Users",
        Some(
            "People who use this server. Each app is paired to one user: root manages users, paired apps and the server's global settings and variables; everyone owns the bots they create, and a bot's owner (or root) can share it with another user.",
        ),
        body,
        vec![done],
        k,
        layer,
    );
}

fn sharing_dialog(s: &App, e: &SharingEdit, k: &Kit, layer: &mut Vec<El>) {
    let owner = s
        .access
        .get(&e.slug)
        .map(|a| a.owner.clone())
        .filter(|o| !o.is_empty())
        .unwrap_or_else(|| users::ROOT.into());
    let mut body = vec![
        label(k, "Owner"),
        text(s.user_name(&owner)).font(k.ty.ui).color(k.c.text_base),
        label(k, "Shared with"),
    ];
    for u in s.users.iter().filter(|u| u.id != owner) {
        let id = u.id.clone();
        body.push(
            toggle_row(
                k,
                &u.name,
                &u.id,
                None,
                e.shared.contains(&u.id),
                move |s: &mut App| s.toggle_shared(&id),
            )
            .key(format!("share/{}", u.id)),
        );
    }
    if s.users.iter().all(|u| u.id == owner) {
        body.push(
            text("There are no other users yet. Add them in Users.")
                .font(k.ty.small)
                .color(k.c.text_faint),
        );
    }
    let save = Button::new("Save")
        .variant(ButtonVariant::Contrast)
        .on_press(|s: &mut App| s.save_sharing())
        .build(k);
    let name = s
        .bots
        .get(&e.slug)
        .map_or(e.slug.as_str(), |b| b.name.as_str());
    modal(
        "sharing",
        &format!("Share {name}"),
        Some(
            "People a bot is shared with can use it: read and edit its files, start its runs, and change its schedule and settings. Only its owner or root can change sharing or delete it.",
        ),
        body,
        vec![cancel(k), save],
        k,
        layer,
    );
}

fn modal(
    key: &str,
    title: &str,
    description: Option<&str>,
    body: Vec<El>,
    actions: Vec<El>,
    k: &Kit,
    layer: &mut Vec<El>,
) {
    let mut footer = row().w_full().gap(8.0).pt(4.0).child(row().grow(1.0));
    for a in actions {
        footer = footer.child(a);
    }
    let mut content = col().w_full().px(16.0).pb(16.0).gap(12.0);
    if let Some(desc) = description {
        content = content.child(
            text(desc.to_string())
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .wrap()
                .mt(-6.0),
        );
    }
    Dialog::new(key, title)
        .open(true)
        .fit()
        .width(500.0)
        .child(content.children(body).child(footer))
        .on_close(close_dialogs)
        .build(k, layer);
}

fn cancel(k: &Kit) -> El {
    Button::new("Cancel")
        .variant(ButtonVariant::Ghost)
        .on_press(close_dialogs)
        .build(k)
}

fn label(k: &Kit, t: &str) -> El {
    text(t.to_string())
        .font(k.ty.small_medium)
        .color(k.c.text_muted)
}

pub(super) fn dialogs(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if let Some(t) = &s.instructions {
        let area = TextArea::new(t)
            .placeholder("What every bot should know: services you run and how to use them, which environment variables hold what, your time zone, house rules…")
            .auto_grow(10, 24)
            .width(None)
            .on_edit(|s: &mut App| s.instructions.as_mut().expect("dialog open"))
            .build(k);
        let save = Button::new("Save")
            .variant(ButtonVariant::Contrast)
            .on_press(|s: &mut App| s.save_instructions())
            .build(k);
        modal(
            "instructions",
            "Instructions",
            Some(
                "Part of every bot's system prompt, and its subagents'. Takes effect from each bot's next run.",
            ),
            vec![area],
            vec![cancel(k), save],
            k,
            layer,
        );
    }
    if let Some((slug, edit)) = &s.new_run {
        run_dialog(s, slug, edit, k, layer);
    }
    if let Some(e) = &s.env_edit {
        env_dialog(s, e, k, layer);
    }
    if let Some(e) = &s.sandbox_edit {
        sandbox_dialog(s, e, k, layer);
    }
    if let Some((slug, peers)) = &s.peers_edit {
        peers_dialog(s, slug, peers, k, layer);
    }
    if s.show_issues {
        issues_dialog(s, k, layer);
    }
    if let Some(c) = &s.connect {
        connect_dialog(s, c, k, layer);
    }
    if let Some(e) = &s.mcp_edit {
        mcp_dialog(s, e, k, layer);
    }
    if s.upload_open {
        upload_dialog(k, layer);
    }
    if let Some((name, purpose)) = &s.new_bot {
        let name = TextInput::new(name)
            .placeholder("Inbox triager")
            .width(None)
            .on_edit(|s: &mut App| &mut s.new_bot.as_mut().expect("dialog open").0)
            .build(k);
        let purpose = TextArea::new(purpose)
            .placeholder("What should it do? e.g. Every morning, check my Gmail in the browser, archive newsletters and write me a summary of what needs a reply.")
            .auto_grow(5, 14)
            .width(None)
            .on_edit(|s: &mut App| &mut s.new_bot.as_mut().expect("dialog open").1)
            .build(k);
        let create = Button::new("Create and run")
            .variant(ButtonVariant::Contrast)
            .on_press(|s: &mut App| s.create_bot())
            .build(k);
        modal(
            "new-bot",
            "New bot",
            Some(
                "It starts with this purpose in its AGENTS.md, then rewrites its own instructions and picks its schedule on its first run. Bots use your browser (logged in as you) through browse, so describe sites by name: \"my ESPN fantasy team\".",
            ),
            vec![label(k, "Name"), name, label(k, "Purpose"), purpose],
            vec![cancel(k), create],
            k,
            layer,
        );
    }
    if let Some((slug, edit)) = &s.rename {
        let name = TextInput::new(edit)
            .placeholder("Inbox triager")
            .width(None)
            .on_edit(|s: &mut App| &mut s.rename.as_mut().expect("dialog open").1)
            .build(k);
        let rename = Button::new("Rename")
            .variant(ButtonVariant::Contrast)
            .on_press(|s: &mut App| s.rename_bot())
            .build(k);
        let title = s.bots.get(slug).map_or("Rename bot", |b| b.name.as_str());
        modal(
            "rename",
            &format!("Rename {title}"),
            Some(
                "Its folder and settings stay as they are; the bot is told the new name on its next run.",
            ),
            vec![label(k, "Name"), name],
            vec![cancel(k), rename],
            k,
            layer,
        );
    }
    match &s.confirm {
        Some(Confirm::MoveBots(slugs)) => {
            let names: Vec<String> = slugs.clone();
            let ok = Button::new(if s.moving {
                "Moving…"
            } else {
                "Move to the server"
            })
            .variant(ButtonVariant::Contrast)
            .disabled(s.moving)
            .on_press(move |s: &mut App| s.move_bots(names.clone()))
            .build(k);
            let keep = Button::new("Keep them here")
                .variant(ButtonVariant::Ghost)
                .on_press(close_dialogs)
                .build(k);
            modal(
                "move-bots",
                &format!(
                    "Move {} bot{} to the server?",
                    slugs.len(),
                    if slugs.len() == 1 { "" } else { "s" }
                ),
                Some(&format!(
                    "This computer has {}. Each one's folder (AGENTS.md, memory, scripts, skills), schedule, settings and own environment variables are copied to the server, then removed here. Run history stays behind. Bots left here don't run while the app is connected to a server.",
                    slugs.join(", ")
                )),
                vec![],
                vec![keep, ok],
                k,
                layer,
            );
        }
        Some(Confirm::Delete(slug)) => {
            let slug = slug.clone();
            let name = s.bots.get(&slug).map_or(slug.clone(), |b| b.name.clone());
            let ok = Button::new("Delete")
                .variant(ButtonVariant::Danger)
                .on_press(move |s: &mut App| s.delete_bot(&slug))
                .build(k);
            modal(
                "delete",
                &format!("Delete {name}?"),
                Some("Its folder, AGENTS.md, memory, container and run history are removed."),
                vec![],
                vec![cancel(k), ok],
                k,
                layer,
            );
        }
        Some(Confirm::InstallApp) => {
            let skip = Button::new("Don't ask again")
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut App| {
                    s.store.skip_app_prompt = true;
                    s.save();
                    s.confirm = None;
                })
                .build(k);
            let ok = Button::new("Add to Applications")
                .variant(ButtonVariant::Contrast)
                .on_press(|s: &mut App| s.install_app())
                .build(k);
            modal(
                "install-app",
                "Add dumBot to Applications?",
                Some(
                    "Creates ~/Applications/dumbot.app so you can open dumBot from Spotlight, Launchpad or the Dock.",
                ),
                vec![],
                vec![skip, cancel(k), ok],
                k,
                layer,
            );
        }
        Some(Confirm::Update) => {
            let Some(tag) = s.update.clone() else { return };
            let notes = format!("https://github.com/{}/releases/tag/{tag}", update::REPO);
            let desc = format!(
                "dumBot {tag} is available (you have v{}).",
                update::current()
            );
            let skip_tag = tag.clone();
            let mut actions = vec![
                Button::new("Skip this version")
                    .variant(ButtonVariant::Ghost)
                    .on_press(move |s: &mut App| {
                        s.store.skipped_version = Some(skip_tag.clone());
                        s.save();
                        s.update = None;
                        s.confirm = None;
                    })
                    .build(k),
                Button::new("Later")
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| {
                        s.update_hidden = true;
                        s.confirm = None;
                    })
                    .build(k),
                Button::new("Release notes")
                    .variant(ButtonVariant::Ghost)
                    .on_press_tx(move |_: &mut App, tx| {
                        let _ = tx.open_url(&notes);
                    })
                    .build(k),
            ];
            {
                actions.push(
                    Button::new(if s.updating {
                        "Updating…"
                    } else {
                        "Update and restart"
                    })
                    .variant(ButtonVariant::Contrast)
                    .disabled(s.updating)
                    .on_press(|s: &mut App| s.run_update())
                    .build(k),
                );
            }
            modal(
                "update",
                "Update available",
                Some(&desc),
                vec![],
                actions,
                k,
                layer,
            );
        }
        None => {}
    }
    if let Some(e) = &s.users_edit {
        users_dialog(s, e, k, layer);
    }
    if let Some(e) = &s.sharing_edit {
        sharing_dialog(s, e, k, layer);
    }
}
