//! The agent panel on the right of the main window: the run picker, transcript,
//! permission cards, agent questions, and the composer.

use super::*;

use rune::Link;

pub(super) fn agent_panel(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let Some(bot) = s.bot() else {
        return col().w_full().h_full().padding(16.0).center().child(
            text("Pick a bot to see its runs.")
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .wrap(),
        );
    };
    let id = s.session_id();
    let snap = id.as_ref().and_then(|id| s.chats.get(id));
    let running = snap.is_some_and(|c| c.running);
    let now = bots::now();

    // Which run: newest first.
    let runs: Vec<ComboboxOption> = bot
        .runs
        .iter()
        .rev()
        .map(|r| {
            let mut o = ComboboxOption::new(r.session.clone(), schedule::when(r.started, now));
            o.detail = r.reason.chars().take(60).collect();
            if let Some(u) = r.usage.as_ref().filter(|u| u.input + u.output > 0) {
                o.detail
                    .push_str(&format!(" · {} out", tokens(u.output + u.reasoning)));
                if u.cost > 0.0 {
                    o.detail.push_str(&format!(" · ${:.2}", u.cost));
                }
            }
            o
        })
        .collect();
    let picker = Combobox::new("run", &s.run_combo, &runs, |s: &mut App| &mut s.run_combo)
        .label("Run")
        .current(id.as_deref())
        .placeholder("No runs yet")
        .search_placeholder("Search runs")
        .width(260.0)
        .max_height(360.0)
        .disabled(runs.is_empty())
        .on_choose(|s: &mut App, id: &str, _: &mut Tx| {
            s.run = Some(id.to_string());
            s.next_chat_poll = 0.0;
        })
        .build(k, layer);
    let head = row()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .child(text("Run").font(k.ty.small_medium).color(k.c.text_muted))
        .child(picker);

    let mut transcript = col().w_full().gap(10.0).padding(12.0);
    if let Some(u) = snap.map(|c| &c.usage) {
        transcript = transcript.child(
            text(usage_line(s, u))
                .font(k.ty.small)
                .color(k.c.text_faint)
                .wrap()
                .key("usage"),
        );
    }
    let error = s
        .chat_error
        .as_ref()
        .filter(|(failed, _)| snap.is_none() && id.as_ref() == Some(failed));
    if let Some((_, e)) = error {
        let message = format!("Can't read this run: {e}");
        transcript = transcript.child(
            col()
                .gap(4.0)
                .child(
                    text(message.clone())
                        .font(k.ty.small)
                        .color(k.c.danger.fg)
                        .wrap()
                        .selectable(true),
                )
                .child(copy_button(k, message)),
        );
    }
    if let Some(slug) = &s.selected
        && let Some(p) = s.progress.get(slug)
    {
        transcript = transcript.child(progress_view(s, k, p, s.starting.contains(slug)));
    }
    match snap {
        None if s.selected.as_ref().is_some_and(|x| s.starting.contains(x)) => {}
        None if id.is_none() => {
            transcript = transcript.child(
                text("This bot hasn't run yet. Run it now, or message it below to start a run with your message.")
                    .font(k.ty.ui)
                    .color(k.c.text_muted)
                    .wrap(),
            );
        }
        None if error.is_none() => transcript = transcript.child(Spinner::new().build(k)),
        None => {}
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

    let mut options = vec![ComboboxOption::new("", "Default model")];
    options.extend(s.models.iter().cloned());
    let current = known(&options, bot.model.as_ref());
    let model = Combobox::new("bot-model", &s.model_combo, &options, |s: &mut App| {
        &mut s.model_combo
    })
    .label("Model")
    .current(current.as_deref())
    .search_placeholder("Search models")
    .width(240.0)
    .max_height(320.0)
    .placement(rune_kit::Placement::TopStart)
    .disabled(s.models.is_empty())
    .on_choose(|s: &mut App, id: &str, _: &mut Tx| s.choose_bot_model(id))
    .build(k, layer);
    let model_row = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(
            text("Bot model")
                .font(k.ty.small_medium)
                .color(k.c.text_muted),
        )
        .child(model);
    let mut actions = row().gap(6.0).items_center().child(row().grow(1.0));
    if id.is_some() {
        actions = actions.child(
            small("New run", ButtonVariant::Outline)
                .disabled(running)
                .on_press(|s: &mut App| s.prompt_run())
                .build(k),
        );
    }
    if running {
        actions = actions.child(
            small("Stop", ButtonVariant::Danger)
                .on_press(|s: &mut App| s.session_call(SessionAction::Interrupt))
                .build(k),
        );
    }
    actions = actions.child(
        small("Send", ButtonVariant::Contrast)
            .disabled(s.busy || s.composer.text.trim().is_empty())
            .on_press(|s: &mut App| s.send_composer())
            .build(k),
    );
    let mut composer = col()
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_muted)
        .child(model_row);
    // What this bot has used over all its runs, by model.
    for (key, u) in bot.usage.iter().filter(|(_, u)| u.input + u.output > 0) {
        composer = composer.child(
            text(format!("All runs · {}", usage_line(s, u)))
                .font(k.ty.small)
                .color(k.c.text_faint)
                .wrap()
                .key(format!("usage-total/{key}")),
        );
    }
    composer = composer
        .child(
            TextArea::new(&s.composer)
                .placeholder("Message this run… (Enter to send, Shift-Enter for a newline)")
                .auto_grow(3, 12)
                .width(None)
                .on_edit(|s: &mut App| &mut s.composer)
                .on_submit(|s: &mut App, _| s.send_composer())
                .build(k),
        )
        .child(actions);
    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(head)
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

pub(super) fn secs(t: f64) -> String {
    format!("{:.1}s", t.max(0.0))
}

/// A start's steps with how long each took: live while it's starting, then a one-line summary
/// (or the error) above the run.
fn progress_view(s: &App, k: &Kit, p: &Progress, live: bool) -> El {
    let end = p.done.as_ref().map_or(s.clock, |d| d.0);
    let took = |i: usize| p.steps.get(i + 1).map_or(end, |x| x.1) - p.steps[i].1;
    let total = p.steps.first().map_or(0.0, |f| end - f.1);
    if !live {
        let slowest = (0..p.steps.len())
            .max_by(|a, b| took(*a).total_cmp(&took(*b)))
            .map(|i| {
                format!(
                    " (slowest: {} {})",
                    p.steps[i].0.to_lowercase(),
                    secs(took(i))
                )
            })
            .unwrap_or_default();
        return match p.done.as_ref().map(|d| &d.1) {
            Some(Err(e)) => {
                let msg = format!("Start failed after {}: {e}", secs(total));
                col()
                    .w_full()
                    .gap(4.0)
                    .child(
                        text(msg.clone())
                            .font(k.ty.small)
                            .color(k.c.danger.fg)
                            .wrap()
                            .selectable(true),
                    )
                    .child(copy_button(k, msg))
                    .key("progress")
            }
            _ => text(format!("Started in {}{slowest}", secs(total)))
                .font(k.ty.small)
                .color(k.c.text_faint)
                .wrap()
                .key("progress"),
        };
    }
    let mut list = col().w_full().gap(4.0);
    for (i, (step, _)) in p.steps.iter().enumerate() {
        let current = i + 1 == p.steps.len();
        let mut r = row().w_full().gap(8.0).items_center();
        r = if current {
            r.child(Spinner::new().build(k))
        } else {
            r.child(text("✓").font(k.ty.small).color(k.c.text_faint))
        };
        list = list.child(
            r.child(
                text(step.clone())
                    .font(if current {
                        k.ty.small_medium
                    } else {
                        k.ty.small
                    })
                    .color(if current {
                        k.c.text_base
                    } else {
                        k.c.text_muted
                    })
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(text(secs(took(i))).font(k.ty.mono).color(k.c.text_faint))
            .key(format!("step{i}")),
        );
    }
    col()
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .radius(8.0)
        .fill(k.c.layer_01)
        .child(
            text(format!("Starting the run · {}", secs(total)))
                .font(k.ty.small_medium)
                .color(k.c.text_muted),
        )
        .child(list)
        .key("progress")
}

/// `33`, `15.7k`, `2.13M` — token counts as they're shown.
pub(super) fn tokens(v: u64) -> String {
    match v {
        0..1_000 => v.to_string(),
        1_000..1_000_000 => format!("{:.1}k", v as f64 / 1e3),
        _ => format!("{:.2}M", v as f64 / 1e6),
    }
}

/// `Claude Haiku · 15.7k in (15.7k cached) · 33 out · $0.002`.
fn usage_line(s: &App, u: &opencode::Usage) -> String {
    let model = u
        .model
        .as_ref()
        .map_or("model not chosen yet".into(), |m| s.model_name(m));
    let input = u.input + u.cache_read + u.cache_write;
    let cached = u.cache_read + u.cache_write;
    let mut line = format!("{model} · {} in", tokens(input));
    if cached > 0 {
        line.push_str(&format!(" ({} cached)", tokens(cached)));
    }
    line.push_str(&format!(" · {} out", tokens(u.output + u.reasoning)));
    if u.cost > 0.0 {
        line.push_str(&format!(" · ${:.3}", u.cost));
    }
    line
}

fn entry(k: &Kit, e: &Entry) -> El {
    match e {
        Entry::User(t) => row().w_full().child(row().grow(1.0)).child(
            col()
                .max_w(380.0)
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
                        .grow(1.0),
                )
        }
        Entry::Shell { command, status } => text(format!("$ {command}  ({status})"))
            .font(k.ty.mono)
            .color(k.c.text_muted)
            .truncate(),
        Entry::Error(e) => text(e.clone())
            .font(k.ty.small)
            .color(k.c.danger.fg)
            .wrap()
            .selectable(true),
    }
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

/// A message the user sent that the run hasn't taken yet: subdued, and marked queued while
/// it works, until it lands in the transcript.
fn queued(k: &Kit, m: &opencode::Queued, running: bool) -> El {
    row().w_full().child(row().grow(1.0)).child(
        col()
            .max_w(380.0)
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

fn permission(k: &Kit, p: &opencode::Permission) -> El {
    let btn = |label: &'static str, decision: &'static str, v: ButtonVariant| {
        let id = p.id.clone();
        small(label, v)
            .on_press(move |s: &mut App| {
                let id = id.clone();
                s.session_call(SessionAction::Permission {
                    request: id.clone(),
                    decision: decision.into(),
                });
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
