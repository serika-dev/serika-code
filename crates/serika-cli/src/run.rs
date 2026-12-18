//! `serika run <task>` (and `serika <task words>`): one turn, then exit.
//!
//! On a colour terminal it draws like the interactive session: the reply streams as
//! Markdown, tools are live lines, approvals are asked inline, Esc interrupts.
//! Anywhere else (a pipe, a file, `NO_COLOR`) the reply's own text goes to stdout as
//! plain text, and progress goes to stderr, so `serika run … > answer.md` is clean.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use serika_runtime::{AgentEvent, Error, PermissionMode, Runtime, TaskOutcome, TaskRequest};
use tokio_util::sync::CancellationToken;

use crate::markdown::PlainFilter;
use crate::render;
use crate::style::{clean, s_green, s_muted, s_red, truncate_str, Line};
use crate::tui::{RawMode, Screen, Term};
use crate::turn::TurnView;

pub struct Task<'p> {
    pub project: &'p Path,
    pub prompt: &'p str,
    pub model: Option<String>,
    pub permission: Option<PermissionMode>,
    pub yes: bool,
    pub session: Option<String>,
}

pub async fn run_once(runtime: &Runtime, task: Task<'_>, term: &Term) -> serika_runtime::Result<i32> {
    if task.prompt.trim().is_empty() {
        return Err(Error::msg("give serika a task, for example: serika \"Explain this project\""));
    }
    if term.stdout_tty && term.color && !term.dumb {
        live(runtime, task, term).await
    } else {
        plain(runtime, task, term).await
    }
}

fn request(task: &Task<'_>, events: serika_runtime::EventSender, cancel: CancellationToken) -> TaskRequest {
    TaskRequest {
        project: task.project.to_path_buf(),
        prompt: task.prompt.to_string(),
        session_id: task.session.clone(),
        model: task.model.clone(),
        permission: task.permission,
        yes: task.yes,
        events,
        cancel,
        attachments: Vec::new(),
        computer: false,
        persona: None,
    }
}

fn exit_code(outcome: serika_runtime::Result<TaskOutcome>, shown: bool, term: &Term) -> i32 {
    match outcome {
        Ok(outcome) if outcome.finished => 0,
        Ok(outcome) => {
            eprintln!("{}", clean(&outcome.summary));
            1
        }
        Err(err) => {
            if !shown && !matches!(err, Error::Cancelled) {
                term.eprint(&[render::error(&format!("serika: {err}"))]);
            }
            err.exit_code()
        }
    }
}

struct Ask {
    id: String,
    title: String,
    detail: String,
    destructive: bool,
    choice: usize,
}

async fn next_key(keys: &mut Option<EventStream>) -> Option<std::io::Result<Event>> {
    match keys {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

async fn live(runtime: &Runtime, task: Task<'_>, term: &Term) -> serika_runtime::Result<i32> {
    let raw = if term.stdin_tty { RawMode::enable().ok() } else { None };
    let mut keys = raw.as_ref().map(|_| EventStream::new());
    let mut screen = Screen::new(term.tui_paint());
    let hint = if raw.is_some() { "esc to interrupt" } else { "ctrl+c to interrupt" };
    let mut view = TurnView::new(screen.width().saturating_sub(1), hint);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let approvals = runtime.approvals.clone();
    let fut = runtime.run_task(request(&task, tx, cancel.clone()));
    tokio::pin!(fut);
    let mut asks: std::collections::VecDeque<Ask> = std::collections::VecDeque::new();
    let mut commit: Vec<Line> = Vec::new();
    let mut tick = 0usize;
    let mut ticker = tokio::time::interval(Duration::from_millis(80));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let stop = |cancel: &CancellationToken| {
        cancel.cancel();
        approvals.deny_all();
    };
    let outcome = loop {
        tokio::select! {
            biased;
            _ = tokio::signal::ctrl_c(), if raw.is_none() => stop(&cancel),
            outcome = &mut fut => {
                while let Ok(event) = rx.try_recv() {
                    if !matches!(event, AgentEvent::ApprovalRequired { .. }) {
                        commit.extend(view.handle(event));
                    }
                }
                break outcome;
            }
            Some(event) = rx.recv() => match event {
                AgentEvent::ApprovalRequired { id, title, detail, destructive } => {
                    if raw.is_some() {
                        let choice = if destructive { 1 } else { 0 };
                        asks.push_back(Ask { id, title, detail, destructive, choice });
                    } else {
                        commit.push(render::warn(&format!("Approval needed to {title} ({}); denied because no keyboard is attached. Use --yes or --permission.", truncate_str(&clean(&detail), 60))));
                        approvals.resolve(&id, false);
                    }
                }
                other => commit.extend(view.handle(other)),
            },
            Some(Ok(event)) = next_key(&mut keys) => {
                if let Event::Key(key) = event {
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    let ctrl_c = key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c');
                    if let Some(ask) = asks.front_mut() {
                        let verdict = match key.code {
                            _ if ctrl_c => Some(false),
                            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Char('1') => Some(true),
                            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Char('2') | KeyCode::Esc => Some(false),
                            KeyCode::Up | KeyCode::Down | KeyCode::Tab => {
                                ask.choice = 1 - ask.choice.min(1);
                                None
                            }
                            KeyCode::Enter => Some(ask.choice == 0),
                            _ => None,
                        };
                        if let Some(allow) = verdict {
                            let ask = asks.pop_front().expect("an approval is open");
                            approvals.resolve(&ask.id, allow);
                            let first = clean(ask.detail.lines().next().unwrap_or(""));
                            commit.push(if allow {
                                Line::styled("✓ ", s_green()).with(format!("Allowed {} {}", ask.title, truncate_str(&first, 60)), s_muted())
                            } else {
                                Line::styled("✗ ", s_red()).with(format!("Denied {} {}", ask.title, truncate_str(&first, 60)), s_muted())
                            });
                            if !allow {
                                stop(&cancel);
                                asks.clear();
                            }
                        }
                    } else if ctrl_c || key.code == KeyCode::Esc {
                        stop(&cancel);
                        view.handle(AgentEvent::Status("Stopping".into()));
                    }
                } else if let Event::Resize(w, h) = event {
                    screen.resize(w, h);
                    view.set_width((w as usize).saturating_sub(1));
                }
            }
            _ = ticker.tick() => tick = tick.wrapping_add(1),
        }
        let width = screen.width().saturating_sub(1);
        let mut bottom = Vec::new();
        if let Some(ask) = asks.front() {
            bottom.push(Line::new());
            bottom.extend(render::approval(
                &render::ApprovalView {
                    title: &ask.title,
                    detail: &ask.detail,
                    destructive: ask.destructive,
                    preview: &[],
                    choice: ask.choice,
                    always: None,
                },
                width,
            ));
        }
        let cap = screen.height().saturating_sub(bottom.len() + 3).max(2);
        let mut live = view.live(tick, cap);
        live.extend(bottom);
        let lines = std::mem::take(&mut commit);
        screen.draw(&lines, &live, None);
    };
    commit.extend(view.finish());
    screen.draw(&commit, &[], None);
    drop(keys);
    drop(raw);
    let shown = view.failed.is_some();
    Ok(exit_code(outcome, shown, term))
}

async fn plain(runtime: &Runtime, task: Task<'_>, term: &Term) -> serika_runtime::Result<i32> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let approvals = runtime.approvals.clone();
    let fut = runtime.run_task(request(&task, tx, cancel.clone()));
    tokio::pin!(fut);
    // Progress lines go to stderr through a turn view; the reply itself is printed raw.
    let mut view = TurnView::new(term.width().saturating_sub(1).max(40), "ctrl+c to interrupt");
    let mut filter = PlainFilter::new();
    let mut streamed = false;
    let mut wrote_any = false;
    let mut stdout = std::io::stdout();
    let handle = |event: AgentEvent,
                      view: &mut TurnView,
                      filter: &mut PlainFilter,
                      streamed: &mut bool,
                      wrote_any: &mut bool,
                      out: &mut std::io::Stdout| {
        match event {
            AgentEvent::MessageChunk { text } => {
                let visible = filter.push(&text);
                if !visible.is_empty() {
                    if !*streamed && *wrote_any {
                        let _ = out.write_all(b"\n");
                    }
                    *streamed = true;
                    *wrote_any = true;
                    let _ = out.write_all(visible.as_bytes());
                    let _ = out.flush();
                }
            }
            AgentEvent::MessageCompleted { text } => {
                let rest = filter.finish();
                if *streamed {
                    let _ = out.write_all(rest.as_bytes());
                } else if !text.trim().is_empty() {
                    if *wrote_any {
                        let _ = out.write_all(b"\n");
                    }
                    let _ = out.write_all(clean(text.trim_end()).as_bytes());
                    let _ = out.write_all(b"\n");
                    *wrote_any = true;
                }
                let _ = out.flush();
                *streamed = false;
            }
            AgentEvent::RoundReset => {
                *filter = PlainFilter::new();
            }
            AgentEvent::Started { session_id } => {
                term.eprint(&[Line::styled(format!("session {session_id}"), s_muted())]);
            }
            AgentEvent::ReasoningChunk { .. } | AgentEvent::Status(_) | AgentEvent::UsageUpdated(_) => {
                view.handle(event);
            }
            AgentEvent::ApprovalRequired { id, title, detail, destructive } => {
                let allow = tokio::task::block_in_place(|| ask_plain(&title, &detail, destructive));
                approvals.resolve(&id, allow);
            }
            other => {
                let lines = view.handle(other);
                term.eprint(&lines);
            }
        }
    };
    let outcome = loop {
        tokio::select! {
            biased;
            _ = tokio::signal::ctrl_c() => {
                cancel.cancel();
                approvals.deny_all();
            }
            outcome = &mut fut => {
                while let Ok(event) = rx.try_recv() {
                    handle(event, &mut view, &mut filter, &mut streamed, &mut wrote_any, &mut stdout);
                }
                break outcome;
            }
            Some(event) = rx.recv() => handle(event, &mut view, &mut filter, &mut streamed, &mut wrote_any, &mut stdout),
        }
    };
    let rest = filter.finish();
    let _ = stdout.write_all(rest.as_bytes());
    let _ = stdout.flush();
    let tail = view.finish();
    // The "done" line is for people watching a terminal, not for logs.
    if term.stderr_tty {
        term.eprint(&tail);
    } else {
        let important: Vec<Line> = tail.into_iter().filter(|l| l.plain().starts_with('■')).collect();
        term.eprint(&important);
    }
    let shown = view.failed.is_some();
    Ok(exit_code(outcome, shown, term))
}

/// Ask on stderr and read the answer from stdin. Denied when nobody can answer.
pub fn ask_plain(title: &str, detail: &str, destructive: bool) -> bool {
    if !std::io::stdin().is_terminal() {
        eprintln!("approval required to {title}: {} (denied: no terminal to ask in)", detail.lines().next().unwrap_or(""));
        return false;
    }
    let kind = if destructive { "This can be destructive. " } else { "" };
    eprint!("{kind}Allow Serika to {title}?\n  {}\n[y/N] ", clean(detail.lines().next().unwrap_or("")));
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}
