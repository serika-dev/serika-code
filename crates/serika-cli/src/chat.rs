//! The interactive session: `serika`, `serika chat`, and `serika resume`.
//!
//! One loop listens to the keyboard, the running turn's events, and a spinner clock at
//! the same time, so the prompt stays live while Serika works: you can type (and queue)
//! the next message, answer approvals inline, or press Esc to interrupt.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, Instant};

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use serika_runtime::agents::{self, CliAgent, ProviderUsage};
use serika_runtime::attachments::{self, Attachment, AttachmentKind};
use serika_runtime::providers::ProviderKind;
use serika_runtime::{AgentEvent, Error, EventReceiver, PermissionMode, Runtime, TaskOutcome, TaskRequest};
use tokio_util::sync::CancellationToken;

use crate::complete::{self, FileIndex, Item};
use crate::editor::{Editor, History, Outcome};
use crate::markdown;
use crate::render::{self, plural};
use crate::style::{
    self, clean, s_accent, s_amber, s_bold, s_faint, s_green, s_muted, s_red, s_soft, truncate_start, truncate_str, Line,
    Style,
};
use crate::tui::{RawMode, Screen, Term};
use crate::turn::{pretty_model, TurnView};

type TaskFuture<'a> = Pin<Box<dyn Future<Output = serika_runtime::Result<TaskOutcome>> + 'a>>;

const COMPACT_PROMPT: &str = "Summarise our conversation so far for a fresh session: the goal, decisions made, \
files touched and why, what is done, what is left, and anything I asked you to remember. Be complete but brief. \
Do not use tools.";

const INIT_PROMPT: &str = "Look around this project and write (or update) SERIKA.md in its root: what the project is, \
how it is laid out, how to build, run, and test it, conventions to follow, and pitfalls. Keep it short and factual; \
it is read at the start of every session.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum TurnKind {
    Chat,
    Compact,
}

#[derive(PartialEq, Eq)]
enum End {
    Done,
    Failed,
    Cancelled,
}

struct Turn {
    view: TurnView,
    cancel: CancellationToken,
    kind: TurnKind,
    stopping: bool,
}

struct StartRequest {
    prompt: String,
    files: Vec<Attachment>,
    permission: Option<PermissionMode>,
    kind: TurnKind,
}

struct Approval {
    id: String,
    title: String,
    detail: String,
    destructive: bool,
    preview: Vec<Line>,
    choice: usize,
    always_key: Option<String>,
    always_label: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Allow,
    Always,
    Deny,
}

#[derive(Clone)]
struct PickItem {
    section: String,
    label: String,
    detail: String,
    value: Option<String>,
}

#[derive(Clone, Copy)]
enum PickAction {
    Model,
    Session,
    Permission,
    Theme,
    Effort(&'static str),
}

struct Picker {
    title: String,
    items: Vec<PickItem>,
    selected: usize,
    filter: String,
    action: PickAction,
}

impl Picker {
    fn visible(&self) -> Vec<usize> {
        let q = self.filter.trim();
        if q.is_empty() {
            return (0..self.items.len()).collect();
        }
        let mut scored: Vec<(i64, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let hay = format!("{} {} {}", item.label, item.section, item.value.as_deref().unwrap_or(""));
                complete::fuzzy(q, &hay).map(|(s, _)| (s, i))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, i)| i).collect()
    }

    fn render(&self, width: usize, height: usize) -> Vec<Line> {
        let mut out = Vec::new();
        let mut title = Line::styled(self.title.clone(), s_bold());
        if self.filter.is_empty() {
            title.push("  type to filter", s_faint());
        } else {
            title.push(format!("  {}", self.filter), s_soft());
        }
        out.push(title);
        let visible = self.visible();
        let rows = height.saturating_sub(8).clamp(3, 12);
        let sel = self.selected.min(visible.len().saturating_sub(1));
        let top = sel.saturating_sub(rows.saturating_sub(1));
        let mut last_section = String::new();
        if visible.is_empty() {
            out.push(Line::styled("  nothing matches", s_muted()));
        }
        for (pos, &i) in visible.iter().enumerate().skip(top).take(rows) {
            let item = &self.items[i];
            if item.section != last_section && self.filter.is_empty() {
                out.push(Line::styled(format!("  {}", item.section), s_faint()));
                last_section = item.section.clone();
            }
            let selected = pos == sel;
            let mut line = if selected {
                Line::styled("› ", s_accent().bold()).with(item.label.clone(), s_accent().bold())
            } else {
                Line::raw("  ").with(item.label.clone(), Style::new())
            };
            if !item.detail.is_empty() {
                line.push(format!("  {}", item.detail), s_muted());
            }
            out.push(line.truncate(width.saturating_sub(1)));
        }
        out.push(Line::styled("↑↓ choose · enter select · esc cancel", s_faint()));
        out
    }
}

#[derive(Default)]
struct Menu {
    items: Vec<Item>,
    selected: usize,
    start: usize,
    slash: bool,
    dismissed: Option<String>,
}

pub struct Chat<'a> {
    rt: &'a Runtime,
    project: PathBuf,
    term: Term,
    model: String,
    permission: PermissionMode,
    yes: bool,
    session: Option<String>,
    editor: Editor,
    menu: Menu,
    files: Option<FileIndex>,
    exclusions: Vec<String>,
    queue: VecDeque<String>,
    attachments: Vec<Attachment>,
    carry: Option<String>,
    shell_notes: Vec<String>,
    names: HashMap<String, String>,
    usage_note: String,
    usage_warn: bool,
    context_note: String,
    last_reply: String,
    reply_model: Option<String>,
    expandable: Vec<(String, Vec<String>)>,
    always: HashSet<String>,
    branch: Option<String>,
    ui: Option<Screen>,
    pending: Vec<Line>,
    notice: Option<(String, Instant)>,
    ctrl_c: Option<Instant>,
    esc: Option<Instant>,
    picker: Option<Picker>,
    approval: Option<Approval>,
    approvals: VecDeque<Approval>,
    turn: Option<Turn>,
    start: Option<StartRequest>,
    login: bool,
    exit: bool,
    tick: usize,
}

pub async fn run(
    runtime: &Runtime,
    project: &Path,
    model: Option<String>,
    permission: Option<PermissionMode>,
    yes: bool,
    session: Option<String>,
    term: Term,
) -> serika_runtime::Result<i32> {
    if let Some(theme) = load_prefs(runtime).get("theme").and_then(|t| t.as_str()) {
        style::set_theme(theme);
    }
    let config = runtime.live_config();
    let model = model.or(config.model.clone()).unwrap_or_else(|| "local/workspace".into());
    let tui = term.interactive();
    let mut chat = Chat {
        rt: runtime,
        project: project.to_path_buf(),
        term,
        model,
        permission: permission.unwrap_or(config.permission),
        yes,
        session,
        editor: Editor::new(History::load(&runtime.paths.data_dir)),
        menu: Menu::default(),
        files: None,
        exclusions: config.context_exclusions.clone(),
        queue: VecDeque::new(),
        attachments: Vec::new(),
        carry: None,
        shell_notes: Vec::new(),
        names: HashMap::new(),
        usage_note: String::new(),
        usage_warn: false,
        context_note: String::new(),
        last_reply: String::new(),
        reply_model: None,
        expandable: Vec::new(),
        always: HashSet::new(),
        branch: git_branch(project),
        ui: if tui { Some(Screen::new(term.tui_paint())) } else { None },
        pending: Vec::new(),
        notice: None,
        ctrl_c: None,
        esc: None,
        picker: None,
        approval: None,
        approvals: VecDeque::new(),
        turn: None,
        start: None,
        login: false,
        exit: false,
        tick: 0,
    };
    if let Some(id) = chat.session.clone() {
        if chat.rt.sessions.get(&id)?.is_none() {
            return Err(Error::msg(format!("no saved conversation {id}")));
        }
        chat.reply_model = chat
            .rt
            .sessions
            .messages(&id)
            .ok()
            .and_then(|m| serika_runtime::handoff::previous_model(&m, i64::MAX));
    }
    chat.learn_cached_names();
    if tui {
        chat.run_tui().await
    } else {
        chat.run_plain().await
    }
}

async fn next_key(keys: &mut Option<EventStream>) -> Option<std::io::Result<Event>> {
    match keys {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

async fn recv(rx: &mut Option<EventReceiver>) -> Option<AgentEvent> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

async fn poll_task(task: &mut Option<TaskFuture<'_>>) -> serika_runtime::Result<TaskOutcome> {
    match task {
        Some(f) => f.as_mut().await,
        None => std::future::pending().await,
    }
}

impl<'a> Chat<'a> {
    // ================================================================ loops

    async fn run_tui(&mut self) -> serika_runtime::Result<i32> {
        let raw = RawMode::enable().map_err(|e| Error::msg(format!("could not set up the terminal: {e}")))?;
        let mut keys = Some(EventStream::new());
        let banner = self.banner();
        self.commit(banner);
        if let Some(id) = self.session.clone() {
            self.show_history(&id);
        }
        self.draw();
        // The usage line may need the network; the prompt is already up meanwhile.
        self.refresh_usage(true).await;
        self.refresh_context();
        self.draw();

        let mut task: Option<TaskFuture<'a>> = None;
        let mut rx: Option<EventReceiver> = None;
        let mut ticker = tokio::time::interval(Duration::from_millis(80));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while !self.exit {
            if let Some(req) = self.start.take() {
                let (fut, events) = self.begin_turn(req);
                task = Some(fut);
                rx = Some(events);
                self.draw();
            }
            if self.login {
                self.login = false;
                // The key reader would steal the sign-in prompt's input.
                drop(keys.take());
                self.clear_live();
                raw.pause();
                let result = crate::login(self.rt).await;
                raw.resume();
                if let Some(screen) = &mut self.ui {
                    screen.forget();
                }
                match result {
                    Ok(_) => {
                        self.commit(vec![render::note(&format!("Signed in. {}", self.account_label()))]);
                        self.refresh_usage(true).await;
                    }
                    Err(err) => self.commit(vec![render::error(&format!("Sign-in did not finish: {err}"))]),
                }
                keys = Some(EventStream::new());
                self.draw();
                continue;
            }
            let animating = self.turn.is_some() || self.notice.is_some();
            tokio::select! {
                event = next_key(&mut keys) => match event {
                    Some(Ok(event)) => self.on_terminal(event).await,
                    Some(Err(_)) | None => self.exit = true,
                },
                event = recv(&mut rx) => match event {
                    Some(event) => self.on_agent(event),
                    None => rx = None,
                },
                outcome = poll_task(&mut task) => {
                    task = None;
                    if let Some(mut events) = rx.take() {
                        while let Ok(event) = events.try_recv() {
                            self.on_agent(event);
                        }
                    }
                    let end = self.finish_turn(outcome).await;
                    if end == End::Done {
                        if let Some(next) = self.queue.pop_front() {
                            self.process(next).await;
                        }
                    } else if !self.queue.is_empty() {
                        let n = self.queue.len();
                        self.commit(vec![render::info(&format!(
                            "{} held. Enter on an empty prompt sends the next · /queue clear drops them.",
                            plural(n, "queued message is", "queued messages are")
                        ))]);
                    }
                }
                _ = ticker.tick(), if animating => {
                    self.tick = self.tick.wrapping_add(1);
                    if self.notice.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(4)) {
                        self.notice = None;
                    }
                }
            }
            self.draw();
        }
        if let Some(turn) = &self.turn {
            turn.cancel.cancel();
            self.rt.approvals.deny_all();
        }
        drop(task);
        self.picker = None;
        self.approval = None;
        let mut bye = Line::styled("Bye. ", s_muted());
        if self.session.is_some() {
            bye.push("Pick this chat up again with ", s_muted());
            bye.push("serika resume", s_soft());
        }
        self.clear_live();
        self.commit(vec![bye]);
        self.flush_pending();
        drop(raw);
        Ok(0)
    }

    /// No screen to draw on (output is redirected, or a dumb terminal): read lines,
    /// print plain text.
    async fn run_plain(&mut self) -> serika_runtime::Result<i32> {
        let banner = self.banner();
        self.commit(banner);
        if let Some(id) = self.session.clone() {
            self.show_history(&id);
        }
        self.refresh_usage(true).await;
        loop {
            eprint!("> ");
            let read = tokio::task::spawn_blocking(|| {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).map(|n| (n, line))
            })
            .await
            .map_err(|e| Error::msg(e.to_string()))?;
            let (n, line) = read?;
            if n == 0 {
                break;
            }
            let line = line.trim_end_matches(['\r', '\n']).to_string();
            self.editor.remember(&line);
            if self.login {
                self.login = false;
                if let Err(err) = crate::login(self.rt).await {
                    self.commit(vec![render::error(&format!("Sign-in did not finish: {err}"))]);
                }
            }
            self.process(line).await;
            while let Some(req) = self.start.take() {
                self.run_plain_turn(req).await;
            }
            if self.exit {
                break;
            }
        }
        Ok(0)
    }

    async fn run_plain_turn(&mut self, req: StartRequest) {
        let (mut fut, mut rx) = self.begin_turn(req);
        let outcome = loop {
            tokio::select! {
                biased;
                _ = tokio::signal::ctrl_c() => {
                    if let Some(turn) = &self.turn {
                        turn.cancel.cancel();
                    }
                    self.rt.approvals.deny_all();
                }
                outcome = fut.as_mut() => {
                    while let Ok(event) = rx.try_recv() {
                        self.on_agent(event);
                    }
                    break outcome;
                }
                Some(event) = rx.recv() => {
                    if let AgentEvent::ApprovalRequired { id, title, detail, destructive } = event {
                        let allow = tokio::task::block_in_place(|| crate::run::ask_plain(&title, &detail, destructive));
                        self.rt.approvals.resolve(&id, allow);
                    } else {
                        self.on_agent(event);
                    }
                }
            }
        };
        drop(fut);
        self.finish_turn(outcome).await;
    }

    // ================================================================ output

    fn width(&self) -> usize {
        self.ui
            .as_ref()
            .map(|s| s.width())
            .unwrap_or_else(|| self.term.width())
            .saturating_sub(1)
            .max(20)
    }

    fn commit(&mut self, lines: Vec<Line>) {
        if self.ui.is_some() {
            self.pending.extend(lines);
        } else {
            self.term.print(&lines);
        }
    }

    fn flush_pending(&mut self) {
        if let Some(screen) = &mut self.ui {
            let lines = std::mem::take(&mut self.pending);
            screen.draw(&lines, &[], None);
        }
    }

    fn clear_live(&mut self) {
        self.flush_pending();
        if let Some(screen) = &mut self.ui {
            screen.clear_live();
        }
    }

    fn draw(&mut self) {
        if self.ui.is_none() {
            return;
        }
        let (live, cursor) = self.live();
        let pending = std::mem::take(&mut self.pending);
        if let Some(screen) = &mut self.ui {
            screen.draw(&pending, &live, cursor);
        }
    }

    fn set_notice(&mut self, text: &str) {
        self.notice = Some((text.to_string(), Instant::now()));
    }

    fn live(&self) -> (Vec<Line>, Option<(usize, usize)>) {
        let Some(screen) = &self.ui else { return (Vec::new(), None) };
        let w = screen.width();
        let h = screen.height();
        let mut bottom: Vec<Line> = Vec::new();
        let mut cursor: Option<(usize, usize)> = None;
        if let Some(ap) = &self.approval {
            bottom.extend(render::approval(
                &render::ApprovalView {
                    title: &ap.title,
                    detail: &ap.detail,
                    destructive: ap.destructive,
                    preview: &ap.preview,
                    choice: ap.choice,
                    always: ap.always_label.as_deref(),
                },
                w.saturating_sub(1),
            ));
            if !self.approvals.is_empty() {
                bottom.push(Line::styled(format!("  {} more waiting", plural(self.approvals.len(), "approval", "approvals")), s_faint()));
            }
        } else if let Some(picker) = &self.picker {
            bottom.extend(picker.render(w, h));
        } else {
            for q in self.queue.iter().take(3) {
                let text = q.replace('\n', " ⏎ ");
                bottom.push(Line::styled("  ↳ queued  ", s_faint()).with(truncate_str(&text, w.saturating_sub(16)), s_muted()));
            }
            if self.queue.len() > 3 {
                bottom.push(Line::styled(format!("  ↳ and {} more", self.queue.len() - 3), s_faint()));
            }
            let rule = Line::styled("─".repeat(w.saturating_sub(1)), s_faint());
            bottom.push(rule.clone());
            let layout = self.editor.layout(w.saturating_sub(4).max(8));
            let max_rows = (h / 3).clamp(3, 10);
            let top = (layout.cursor_row + 1).saturating_sub(max_rows);
            let start = bottom.len();
            if self.editor.is_empty() {
                let hint = if self.turn.is_some() {
                    "Type your next message; it is sent when this reply ends"
                } else {
                    "Ask Serika to build, fix, or explain…   / commands · @ files · ! shell"
                };
                bottom.push(Line::styled("› ", s_accent().bold()).with(hint, s_faint()));
            } else {
                for (i, row) in layout.rows.iter().enumerate().skip(top).take(max_rows) {
                    let lead = if i == 0 { Line::styled("› ", s_accent().bold()) } else if i == top && top > 0 { Line::styled("↑ ", s_faint()) } else { Line::raw("  ") };
                    bottom.push(lead.with(row.clone(), Style::new()));
                }
            }
            cursor = Some((start + layout.cursor_row - top, 2 + layout.cursor_col));
            bottom.push(rule);
            bottom.extend(self.menu_lines(w));
        }
        bottom.push(self.footer(w));
        let mut lines = Vec::new();
        if let Some(turn) = &self.turn {
            let cap = h.saturating_sub(bottom.len() + 3).max(2);
            lines.extend(turn.view.live(self.tick, cap));
            lines.push(Line::new());
        }
        let offset = lines.len();
        lines.extend(bottom);
        (lines, cursor.map(|(r, c)| (r + offset, c)))
    }

    fn menu_lines(&self, w: usize) -> Vec<Line> {
        let items = &self.menu.items;
        if items.is_empty() {
            return Vec::new();
        }
        let rows = 8;
        let top = self.menu.selected.saturating_sub(rows - 1);
        let label_w = items.iter().map(|i| style::str_width(&i.label)).max().unwrap_or(0).min(if self.menu.slash { 16 } else { 60 });
        let mut out = Vec::new();
        for (i, item) in items.iter().enumerate().skip(top).take(rows) {
            let selected = i == self.menu.selected;
            let mut line = if selected { Line::styled("› ", s_accent().bold()) } else { Line::raw("  ") };
            let base = if selected { s_accent().bold() } else { Style::new() };
            for (ci, ch) in item.label.chars().enumerate() {
                let style = if item.hits.contains(&ci) { base.patch(Style::new().bold().underline()) } else { base };
                line.push(ch.to_string(), style);
            }
            let pad = label_w.saturating_sub(style::str_width(&item.label));
            if !item.detail.is_empty() {
                line.push(format!("{}  {}", " ".repeat(pad), item.detail), s_muted());
            }
            out.push(line.truncate(w.saturating_sub(1)));
        }
        if items.len() > rows {
            out.push(Line::styled(format!("  {} of {} · tab to complete", self.menu.selected + 1, items.len()), s_faint()));
        }
        out
    }

    fn footer(&self, w: usize) -> Line {
        let mut left = Line::styled(self.model_name(&self.model), s_soft());
        left.push(format!(" · {}", permission_label(self.permission)), s_muted());
        if !self.attachments.is_empty() {
            left.push(format!(" · + {}", plural(self.attachments.len(), "file", "files")), s_muted());
        }
        if !self.shell_notes.is_empty() {
            left.push(format!(" · $ {}", plural(self.shell_notes.len(), "output", "outputs")), s_muted());
        }
        if self.carry.is_some() {
            left.push(" · summary carried", s_muted());
        }
        let mut right = Line::new();
        if let Some((text, _)) = &self.notice {
            right.push(text.clone(), s_amber());
        } else {
            let mut parts: Vec<(String, Style)> = Vec::new();
            if !self.context_note.is_empty() {
                parts.push((self.context_note.clone(), s_muted()));
            }
            if !self.usage_note.is_empty() {
                parts.push((self.usage_note.clone(), if self.usage_warn { s_amber() } else { s_muted() }));
            }
            let mut place = pretty_path(&self.project);
            if let Some(branch) = &self.branch {
                place.push_str(&format!(" ⎇ {branch}"));
            }
            parts.push((place, s_faint()));
            // Drop from the left of the right side until it all fits.
            while !parts.is_empty() {
                let width: usize = parts.iter().map(|(t, _)| style::str_width(t) + 3).sum();
                if left.width() + width < w.saturating_sub(2) || parts.len() == 1 {
                    break;
                }
                parts.remove(0);
            }
            for (i, (text, st)) in parts.into_iter().enumerate() {
                if i > 0 {
                    right.push(" · ", s_faint());
                }
                right.push(text, st);
            }
        }
        let room = w.saturating_sub(1);
        let right = if left.width() + right.width() + 2 > room {
            Line::styled(truncate_start(&right.plain(), room.saturating_sub(left.width() + 2)), s_faint())
        } else {
            right
        };
        let pad = room.saturating_sub(left.width() + right.width());
        let mut line = left;
        line.push(" ".repeat(pad), Style::new());
        line.append(right);
        line.truncate(room)
    }

    // ================================================================ input

    async fn on_terminal(&mut self, event: Event) {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key).await,
            Event::Paste(text) => {
                if let Some(picker) = &mut self.picker {
                    picker.filter.push_str(text.lines().next().unwrap_or(""));
                    picker.selected = 0;
                } else if self.approval.is_none() {
                    self.editor.insert_str(&text);
                    self.refresh_menu();
                }
            }
            Event::Resize(w, h) => {
                if let Some(screen) = &mut self.ui {
                    screen.resize(w, h);
                }
                let width = self.width();
                if let Some(turn) = &mut self.turn {
                    turn.view.set_width(width);
                }
            }
            _ => {}
        }
    }

    async fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && !alt && matches!(key.code, KeyCode::Char('c')) {
            self.on_ctrl_c();
            return;
        }
        if self.approval.is_some() {
            self.approval_key(key);
            return;
        }
        if self.picker.is_some() {
            self.picker_key(key).await;
            return;
        }
        let menu_open = !self.menu.items.is_empty();
        match key.code {
            KeyCode::Esc => self.on_esc(),
            KeyCode::BackTab => self.cycle_permission(),
            KeyCode::Char('l') if ctrl && !alt => {
                if let Some(screen) = &mut self.ui {
                    screen.clear_screen(false);
                }
            }
            KeyCode::Char('o') if ctrl && !alt => self.expand(),
            KeyCode::Char('p') if ctrl && !alt => self.choose_model("").await,
            KeyCode::Char('t') if ctrl && !alt => self.cycle_permission(),
            KeyCode::Char('d') if ctrl && !alt && self.editor.is_empty() => {
                if self.turn.is_none() {
                    self.exit = true;
                }
            }
            KeyCode::Up if menu_open => {
                let n = self.menu.items.len();
                self.menu.selected = (self.menu.selected + n - 1) % n;
            }
            KeyCode::Down if menu_open => {
                self.menu.selected = (self.menu.selected + 1) % self.menu.items.len();
            }
            KeyCode::Tab if menu_open => self.accept_menu(false).await,
            KeyCode::Enter if menu_open && !key.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL) => {
                self.accept_menu(true).await
            }
            KeyCode::Tab => {}
            _ => match self.editor.handle(key) {
                Outcome::Submit(text) => {
                    self.menu = Menu::default();
                    self.submit(text).await;
                }
                Outcome::Edited => {
                    self.esc = None;
                    self.refresh_menu();
                }
                Outcome::Ignored => {}
            },
        }
    }

    fn on_ctrl_c(&mut self) {
        if self.approval.is_some() {
            self.decide(Decision::Deny);
            return;
        }
        if self.picker.take().is_some() {
            return;
        }
        if !self.editor.is_empty() {
            self.editor.clear();
            self.refresh_menu();
            return;
        }
        if self.ctrl_c.is_some_and(|t| t.elapsed() < Duration::from_millis(1500)) {
            self.exit = true;
            return;
        }
        self.ctrl_c = Some(Instant::now());
        if self.turn.is_some() {
            self.interrupt();
            self.set_notice("Interrupting · Ctrl+C again to quit");
        } else {
            self.set_notice("Press Ctrl+C again to quit");
        }
    }

    fn on_esc(&mut self) {
        if !self.menu.items.is_empty() {
            self.menu.dismissed = Some(self.editor.text().to_string());
            self.menu.items.clear();
            return;
        }
        if self.turn.is_some() {
            self.interrupt();
            return;
        }
        if !self.editor.is_empty() {
            if self.esc.is_some_and(|t| t.elapsed() < Duration::from_millis(800)) {
                self.editor.clear();
                self.esc = None;
                self.refresh_menu();
            } else {
                self.esc = Some(Instant::now());
                self.set_notice("Esc again to clear the prompt");
            }
        }
    }

    fn interrupt(&mut self) {
        if let Some(turn) = &mut self.turn {
            if !turn.stopping {
                turn.stopping = true;
                turn.cancel.cancel();
                turn.view.handle(AgentEvent::Status("Stopping".into()));
            }
        }
        self.rt.approvals.deny_all();
        self.approval = None;
        self.approvals.clear();
    }

    fn refresh_menu(&mut self) {
        let text = self.editor.text().to_string();
        if self.menu.dismissed.as_deref() == Some(text.as_str()) {
            self.menu.items.clear();
            return;
        }
        self.menu.dismissed = None;
        let cur = self.editor.cursor();
        let before = &text[..cur];
        let previous: Vec<String> = self.menu.items.iter().map(|i| i.insert.clone()).collect();
        let (items, start, slash) = if before.starts_with('/') && !before.contains(char::is_whitespace) && !before.starts_with("//") {
            (complete::commands(before), 0, true)
        } else {
            let start = before.char_indices().rev().find(|(_, c)| c.is_whitespace()).map(|(i, c)| i + c.len_utf8()).unwrap_or(0);
            let token = &before[start..];
            match token.strip_prefix('@') {
                Some(query) => {
                    if self.files.is_none() {
                        self.files = Some(FileIndex::load(&self.project, &self.exclusions));
                    }
                    let query = query.trim_start_matches('"');
                    let items = self.files.as_ref().map(|f| f.search(query, 50)).unwrap_or_default();
                    (items, start, false)
                }
                None => (Vec::new(), 0, false),
            }
        };
        // A command typed out in full needs no menu.
        let exact = slash && items.len() == 1 && items[0].insert == before;
        self.menu.items = if exact { Vec::new() } else { items };
        self.menu.start = start;
        self.menu.slash = slash;
        if previous != self.menu.items.iter().map(|i| i.insert.clone()).collect::<Vec<_>>() {
            self.menu.selected = 0;
        }
        self.menu.selected = self.menu.selected.min(self.menu.items.len().saturating_sub(1));
    }

    async fn accept_menu(&mut self, enter: bool) {
        let Some(item) = self.menu.items.get(self.menu.selected).cloned() else { return };
        let slash = self.menu.slash;
        let folder = item.insert.ends_with('/') || item.insert.ends_with("/\"");
        let insert = if folder && !slash { item.insert.clone() } else { format!("{} ", item.insert) };
        self.editor.replace_before_cursor(self.menu.start, &insert);
        self.menu = Menu::default();
        if slash && enter && complete::find(&item.insert).is_some_and(|c| c.instant) {
            let text = self.editor.take();
            self.submit(text).await;
            return;
        }
        self.refresh_menu();
    }

    async fn submit(&mut self, text: String) {
        if self.turn.is_some() {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return;
            }
            let first = trimmed.split_whitespace().next().unwrap_or("");
            if complete::canonical(first) == "/exit" {
                self.exit = true;
                return;
            }
            self.queue.push_back(text);
            return;
        }
        self.process(text).await;
    }

    /// Handle one message from the prompt: a command, a shell line, or a chat message.
    async fn process(&mut self, text: String) {
        let mut text = text;
        if text.trim().is_empty() {
            match self.queue.pop_front() {
                Some(next) => text = next,
                None => return,
            }
        }
        let trimmed = text.trim().to_string();
        if let Some(command) = trimmed.strip_prefix('!') {
            self.shell(command.trim()).await;
            return;
        }
        if trimmed.starts_with('/') && !trimmed.starts_with("//") {
            self.command(&trimmed).await;
            return;
        }
        let files = std::mem::take(&mut self.attachments);
        self.send(text.trim_end().to_string(), files).await;
    }

    // ================================================================ approvals

    fn on_approval(&mut self, id: String, title: String, detail: String, destructive: bool) {
        let (always_key, always_label) = if destructive { (None, None) } else { always_for(&title, &detail) };
        if let Some(key) = &always_key {
            if self.always.contains(key) {
                self.rt.approvals.resolve(&id, true);
                let first = clean(detail.lines().next().unwrap_or(""));
                self.commit(vec![Line::styled("✓ ", s_green())
                    .with(format!("Allowed {title}"), s_muted())
                    .with(format!(" {}", truncate_str(&first, 60)), s_faint())
                    .with("  (always, this session)", s_faint())]);
                return;
            }
        }
        let width = self.width().saturating_sub(4);
        let preview = match self.turn.as_ref().and_then(|t| t.view.last_tool()) {
            Some((name, args)) => render::edit_preview(&self.project, name, args, width),
            None => Vec::new(),
        };
        let options = render::approval_options(always_label.as_deref()).len();
        let approval = Approval {
            id,
            title,
            detail,
            destructive,
            preview,
            choice: if destructive { options - 1 } else { 0 },
            always_key,
            always_label,
        };
        if self.approval.is_none() {
            self.approval = Some(approval);
        } else {
            self.approvals.push_back(approval);
        }
    }

    fn approval_key(&mut self, key: KeyEvent) {
        let Some(ap) = &mut self.approval else { return };
        let options = render::approval_options(ap.always_label.as_deref()).len();
        let has_always = ap.always_label.is_some();
        match key.code {
            KeyCode::Up | KeyCode::BackTab => ap.choice = (ap.choice + options - 1) % options,
            KeyCode::Down | KeyCode::Tab => ap.choice = (ap.choice + 1) % options,
            KeyCode::Char('y') | KeyCode::Char('Y') => self.decide(Decision::Allow),
            KeyCode::Char('a') | KeyCode::Char('A') if has_always => self.decide(Decision::Always),
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => self.decide(Decision::Deny),
            KeyCode::Char(c @ '1'..='3') => {
                let i = c as usize - '1' as usize;
                if i < options {
                    ap.choice = i;
                    let d = choice_decision(i, options, has_always);
                    self.decide(d);
                }
            }
            KeyCode::Enter => {
                let d = choice_decision(ap.choice, options, has_always);
                self.decide(d);
            }
            _ => {}
        }
    }

    fn decide(&mut self, decision: Decision) {
        let Some(ap) = self.approval.take() else { return };
        let allow = decision != Decision::Deny;
        if decision == Decision::Always {
            if let Some(key) = &ap.always_key {
                self.always.insert(key.clone());
            }
        }
        self.rt.approvals.resolve(&ap.id, allow);
        let first = clean(ap.detail.lines().next().unwrap_or(""));
        let line = if allow {
            let mut l = Line::styled("✓ ", s_green()).with(format!("Allowed {}", ap.title), s_muted());
            l.push(format!(" {}", truncate_str(&first, 60)), s_faint());
            if decision == Decision::Always {
                l.push(format!("  (and {} from now on)", ap.always_label.unwrap_or_default()), s_faint());
            }
            l
        } else {
            Line::styled("✗ ", s_red()).with(format!("Denied {}", ap.title), s_muted()).with(format!(" {}", truncate_str(&first, 60)), s_faint())
        };
        self.commit(vec![line]);
        if allow {
            self.approval = self.approvals.pop_front();
        } else {
            // "No" stops the turn so you can say what to do instead.
            self.interrupt();
        }
    }

    // ================================================================ pickers

    fn open_picker(&mut self, picker: Picker) {
        if self.ui.is_some() {
            self.picker = Some(picker);
            return;
        }
        let mut lines = vec![Line::styled(picker.title.clone(), s_bold())];
        for item in &picker.items {
            let value = item.value.clone().unwrap_or_default();
            lines.push(Line::raw(format!("  {:<36} {}  {}", value, item.label, item.detail)));
        }
        let usage = match picker.action {
            PickAction::Model => "/model <id>",
            PickAction::Session => "/resume <id>",
            PickAction::Permission => "/permissions <mode>",
            PickAction::Theme => "/theme <name>",
            PickAction::Effort(_) => "/effort <level>",
        };
        lines.push(render::info(&format!("Choose with {usage}")));
        self.commit(lines);
    }

    async fn picker_key(&mut self, key: KeyEvent) {
        let Some(picker) = &mut self.picker else { return };
        let visible = picker.visible();
        match key.code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Up => {
                if !visible.is_empty() {
                    picker.selected = (picker.selected + visible.len() - 1) % visible.len();
                }
            }
            KeyCode::Down | KeyCode::Tab => {
                if !visible.is_empty() {
                    picker.selected = (picker.selected + 1) % visible.len();
                }
            }
            KeyCode::PageUp => picker.selected = picker.selected.saturating_sub(8),
            KeyCode::PageDown => picker.selected = (picker.selected + 8).min(visible.len().saturating_sub(1)),
            KeyCode::Backspace => {
                picker.filter.pop();
                picker.selected = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                picker.filter.push(c);
                picker.selected = 0;
            }
            KeyCode::Enter => {
                let Some(&index) = visible.get(picker.selected) else { return };
                let item = picker.items[index].clone();
                let action = picker.action;
                self.picker = None;
                self.picked(action, item).await;
            }
            _ => {}
        }
    }

    async fn picked(&mut self, action: PickAction, item: PickItem) {
        match (action, item.value) {
            (PickAction::Model, Some(id)) => self.set_model(id),
            (PickAction::Model, None) => {
                self.commit(vec![render::note(&format!("{}: run `{}` in a terminal, then /provider to check.", item.label, item.detail))])
            }
            (PickAction::Session, Some(id)) => self.resume(&id),
            (PickAction::Permission, Some(mode)) => {
                if let Some(mode) = PermissionMode::parse(&mode) {
                    self.set_permission(mode);
                }
            }
            (PickAction::Theme, Some(name)) => self.set_theme(&name),
            (PickAction::Effort(key), Some(value)) => self.save_effort(key, &value),
            _ => {}
        }
    }

    // ================================================================ turns

    fn begin_turn(&mut self, req: StartRequest) -> (TaskFuture<'a>, EventReceiver) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let rt: &'a Runtime = self.rt;
        let future = rt.run_task(TaskRequest {
            project: self.project.clone(),
            prompt: req.prompt,
            session_id: self.session.clone(),
            model: Some(self.model.clone()),
            permission: Some(req.permission.unwrap_or(self.permission)),
            yes: self.yes,
            events: tx,
            cancel: cancel.clone(),
            attachments: req.files,
            computer: false,
            persona: None,
        });
        let hint = if self.ui.is_some() { "esc to interrupt" } else { "ctrl+c to interrupt" };
        self.turn = Some(Turn { view: TurnView::new(self.width(), hint), cancel, kind: req.kind, stopping: false });
        self.ctrl_c = None;
        (Box::pin(future), rx)
    }

    fn start_turn(&mut self, prompt: String, files: Vec<Attachment>, permission: Option<PermissionMode>, kind: TurnKind) {
        self.start = Some(StartRequest { prompt, files, permission, kind });
    }

    fn on_agent(&mut self, event: AgentEvent) {
        if let AgentEvent::ApprovalRequired { id, title, detail, destructive } = event {
            if self.turn.as_ref().is_some_and(|t| t.stopping) {
                self.rt.approvals.resolve(&id, false);
                return;
            }
            self.on_approval(id, title, detail, destructive);
            return;
        }
        if let AgentEvent::Started { session_id } = &event {
            self.session = Some(session_id.clone());
        }
        let Some(turn) = &mut self.turn else { return };
        let lines = turn.view.handle(event);
        if self.ui.is_none() {
            self.term.print(&lines);
        } else {
            self.pending.extend(lines);
        }
    }

    async fn finish_turn(&mut self, outcome: serika_runtime::Result<TaskOutcome>) -> End {
        let Some(mut turn) = self.turn.take() else { return End::Failed };
        let mut lines = turn.view.finish();
        let end = match &outcome {
            Ok(_) if turn.view.cancelled => End::Cancelled,
            Ok(_) if turn.view.failed.is_some() => End::Failed,
            Ok(_) => End::Done,
            Err(Error::Cancelled) => {
                if !turn.view.cancelled {
                    lines.push(Line::styled("■ ", s_amber()).with("Interrupted", s_bold()).with(" · tell Serika what to do differently", s_muted()));
                    lines.push(Line::new());
                }
                End::Cancelled
            }
            Err(err) => {
                if turn.view.failed.is_none() {
                    lines.extend(render::wrapped(&format!("✗ {err}"), Style::new().fg(style::RED), self.width(), 0));
                }
                if matches!(err, Error::AuthRequired | Error::Auth(_)) {
                    lines.push(render::info("Sign in with /login, or pick a local or subscription model with /model."));
                }
                lines.push(Line::new());
                End::Failed
            }
        };
        if let Ok(outcome) = &outcome {
            self.session = Some(outcome.session_id.clone());
            if !outcome.finished && end == End::Done && !outcome.summary.trim().is_empty() {
                lines.insert(0, render::warn(outcome.summary.lines().next().unwrap_or("")));
            }
        }
        self.commit(lines);
        if !turn.view.reply.trim().is_empty() {
            self.last_reply = turn.view.reply.clone();
        }
        if end == End::Done {
            self.reply_model = Some(self.model.clone());
        }
        if !turn.view.expandable.is_empty() {
            self.expandable = std::mem::take(&mut turn.view.expandable);
        }
        if turn.kind == TurnKind::Compact {
            if end == End::Done && !turn.view.reply.trim().is_empty() {
                self.carry = Some(turn.view.reply.clone());
                self.session = None;
                self.commit(vec![render::note("Compacted. Your next message starts a new conversation that carries this summary.")]);
            } else {
                self.commit(vec![render::error("Could not compact; the conversation is unchanged.")]);
            }
        }
        self.approval = None;
        self.approvals.clear();
        if let Some(usage) = turn.view.usage.clone() {
            if matches!(ProviderKind::from_model_id(&self.model), ProviderKind::Serika) {
                self.usage_warn = usage.contains("100%");
                self.usage_note = usage;
            }
        }
        self.refresh_usage(false).await;
        self.refresh_context();
        self.branch = git_branch(&self.project);
        // A long turn rings the bell so you notice it finished.
        if self.ui.is_some() && turn.view.elapsed() > Duration::from_secs(20) && load_prefs(self.rt).get("bell") != Some(&serde_json::Value::Bool(false)) {
            use std::io::Write;
            let _ = std::io::stdout().write_all(b"\x07");
        }
        end
    }

    // ================================================================ sending

    fn stage(&mut self, paths: &[PathBuf], existing: &[Attachment]) -> Vec<Attachment> {
        if paths.is_empty() {
            return Vec::new();
        }
        let dir = self.rt.paths.data_dir.join("attachments");
        let (staged, errors) = attachments::stage(paths, &dir, existing);
        let lines: Vec<Line> = errors.iter().map(|e| render::error(e)).collect();
        self.commit(lines);
        staged
    }

    async fn send(&mut self, text: String, mut files: Vec<Attachment>) {
        let mentioned = complete::mentioned_files(&self.project, &text);
        let staged = self.stage(&mentioned, &files);
        files.extend(staged);
        let labels: Vec<String> = files
            .iter()
            .map(|a| match a.kind {
                AttachmentKind::Image => format!("{} (image)", a.name),
                _ => a.name.clone(),
            })
            .collect();
        let cell = render::user_message(&text, &labels, self.width(), self.term.color && self.ui.is_some());
        self.commit(cell);
        let mut prompt = text;
        if !self.shell_notes.is_empty() {
            let notes = std::mem::take(&mut self.shell_notes).join("\n\n");
            prompt = format!("Output of commands I ran in my terminal:\n```\n{notes}\n```\n\n{prompt}");
        }
        if let Some(context) = self.carry.take() {
            prompt = format!("Context from earlier in this conversation (summary):\n{context}\n\n---\n\n{prompt}");
        }
        self.start_turn(prompt, files, None, TurnKind::Chat);
    }

    /// `!command`: run it in the project, show the output, keep it for the next message.
    async fn shell(&mut self, command: &str) {
        if command.is_empty() {
            self.commit(vec![render::note("Type a command after !, for example !git status")]);
            return;
        }
        self.commit(render::user_message(&format!("!{command}"), &[], self.width(), self.term.color && self.ui.is_some()));
        self.set_notice(&format!("Running {}", truncate_str(command, 40)));
        self.draw();
        let started = Instant::now();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ran = serika_runtime::shell::run_command(command, &self.project, Duration::from_secs(120), &CancellationToken::new(), &tx, "bang").await;
        self.notice = None;
        let (ok, code, text) = match ran {
            Ok(output) => (output.exit_code == 0, output.exit_code, output.output),
            Err(err) => {
                self.commit(vec![render::error(&format!("could not run it: {err}"))]);
                return;
            }
        };
        let args = serde_json::json!({ "command": command });
        let output: Vec<String> = clean(&text).lines().map(str::to_string).collect();
        let summary = format!("exit {code}");
        let mut lines = render::tool_cell(
            &render::ToolDone { name: "run_command", args: &args, ok, summary: &summary, output: &output, diff: None, took: started.elapsed() },
            self.width(),
        );
        lines.push(render::info("This output goes along with your next message."));
        lines.push(Line::new());
        self.expandable = vec![(lines[0].plain(), output)];
        self.commit(lines);
        let clipped: String = text.chars().take(8_000).collect();
        self.shell_notes.push(format!("$ {command}  (exit {code}, {:.1}s)\n{}", started.elapsed().as_secs_f32(), clipped.trim_end()));
    }

    // ================================================================ commands

    async fn command(&mut self, line: &str) {
        let (name, arg) = match line.split_once(char::is_whitespace) {
            Some((name, rest)) => (name.to_ascii_lowercase(), rest.trim().to_string()),
            None => (line.to_ascii_lowercase(), String::new()),
        };
        let w = self.width();
        let name = complete::canonical(&name).to_string();
        match name.as_str() {
            "/exit" => self.exit = true,
            "/help" => self.commit(render::help(w)),
            "/new" => {
                self.session = None;
                self.carry = None;
                self.context_note.clear();
                self.commit(vec![render::note("Started a fresh conversation."), Line::new()]);
            }
            "/clear" => {
                self.session = None;
                self.carry = None;
                self.context_note.clear();
                self.pending.clear();
                if let Some(screen) = &mut self.ui {
                    screen.clear_screen(true);
                }
                let banner = self.banner();
                self.commit(banner);
            }
            "/status" => self.status(),
            "/model" => self.choose_model(&arg).await,
            "/provider" => self.providers().await,
            "/permissions" => self.choose_permission(&arg),
            "/effort" => self.choose_effort(&arg),
            "/usage" => self.usage().await,
            "/resume" => self.choose_session(&arg),
            "/compact" => {
                if self.session.is_none() {
                    self.commit(vec![render::note("Nothing to compact yet.")]);
                } else {
                    self.commit(vec![render::note("Summarising the conversation…")]);
                    self.start_turn(COMPACT_PROMPT.to_string(), Vec::new(), Some(PermissionMode::ReadOnly), TurnKind::Compact);
                }
            }
            "/diff" => match serika_runtime::gitinfo::diff(&self.project, None).await {
                Ok(diff) if diff.trim().is_empty() => self.commit(vec![render::note("No uncommitted changes.")]),
                Ok(diff) if diff.contains("not a git") => self.commit(vec![render::note(diff.trim())]),
                Ok(diff) => self.commit(render::full_diff(&diff, w)),
                Err(err) => self.commit(vec![render::error(&err.to_string())]),
            },
            "/review" => self.review(&arg).await,
            "/browser" => self.browser(&arg).await,
            "/attach" => {
                let paths: Vec<PathBuf> = shell_words(&arg)
                    .into_iter()
                    .map(|p| {
                        let path = PathBuf::from(&p);
                        if path.is_absolute() {
                            path
                        } else {
                            self.project.join(p)
                        }
                    })
                    .collect();
                if paths.is_empty() {
                    self.commit(vec![render::note("Usage: /attach <path> [more paths]")]);
                } else {
                    let existing = self.attachments.clone();
                    let staged = self.stage(&paths, &existing);
                    let lines: Vec<Line> = staged.iter().map(|a| render::note(&format!("+ {} goes with your next message", a.name))).collect();
                    self.commit(lines);
                    self.attachments.extend(staged);
                }
            }
            "/queue" => {
                if arg == "clear" {
                    self.queue.clear();
                    self.commit(vec![render::note("Queue cleared.")]);
                } else if self.queue.is_empty() {
                    self.commit(vec![render::note("Nothing queued. Type while a reply runs and press Enter to queue.")]);
                } else {
                    let mut lines: Vec<Line> = self
                        .queue
                        .iter()
                        .enumerate()
                        .map(|(i, q)| Line::styled(format!("  {}. ", i + 1), s_soft()).with(truncate_str(&q.replace('\n', " ⏎ "), w.saturating_sub(8)), Style::new()))
                        .collect();
                    lines.push(render::info("Enter on an empty prompt sends the next · /queue clear drops them."));
                    self.commit(lines);
                }
            }
            "/expand" => self.expand(),
            "/undo" => self.undo(false).await,
            "/retry" => self.undo(true).await,
            "/copy" => {
                if self.last_reply.trim().is_empty() {
                    self.commit(vec![render::note("No reply to copy yet.")]);
                } else if copy_to_clipboard(&self.last_reply) {
                    let n = self.last_reply.chars().count();
                    self.commit(vec![render::note(&format!("Copied the last reply ({n} characters)."))]);
                } else {
                    self.commit(vec![render::error("Could not reach the clipboard.")]);
                }
            }
            "/export" => self.export(&arg),
            "/rename" => match self.session.clone() {
                Some(id) if !arg.is_empty() => match self.rt.sessions.rename(&id, &arg) {
                    Ok(()) => self.commit(vec![render::note(&format!("Renamed to “{arg}”."))]),
                    Err(err) => self.commit(vec![render::error(&err.to_string())]),
                },
                Some(_) => self.commit(vec![render::note("Usage: /rename <title>")]),
                None => self.commit(vec![render::note("Nothing to rename yet.")]),
            },
            "/stats" => self.stats(),
            "/init" => self.send(INIT_PROMPT.to_string(), Vec::new()).await,
            "/theme" => self.choose_theme(&arg),
            "/doctor" => {
                self.set_notice("Checking…");
                self.draw();
                self.notice = None;
                match self.rt.doctor().await {
                    Ok(report) => {
                        let lines = crate::doctor_lines(&report);
                        self.commit(lines);
                    }
                    Err(err) => self.commit(vec![render::error(&err.to_string())]),
                }
            }
            "/login" => self.login = true,
            "/logout" => match self.rt.logout().await {
                Ok(()) => self.commit(vec![render::note("Signed out of Serika.")]),
                Err(err) => self.commit(vec![render::error(&err.to_string())]),
            },
            other => {
                let close = complete::commands(other).into_iter().next().map(|i| format!(" Did you mean {}?", i.label)).unwrap_or_default();
                self.commit(vec![render::error(&format!("Unknown command {other}.{close} /help lists them."))]);
            }
        }
    }

    fn expand(&mut self) {
        if self.expandable.is_empty() {
            self.commit(vec![render::info("No tool output to expand yet.")]);
            return;
        }
        let w = self.width();
        let mut lines = Vec::new();
        for (header, body) in self.expandable.clone() {
            lines.push(Line::styled(header, s_bold()));
            for l in body {
                lines.push(Line::styled("  │ ", s_faint()).with(truncate_str(&l, w.saturating_sub(5)), s_muted()));
            }
        }
        lines.push(Line::new());
        self.commit(lines);
    }

    async fn review(&mut self, arg: &str) {
        let status = serika_runtime::gitinfo::status(&self.project).await.unwrap_or_default();
        let diff = serika_runtime::gitinfo::diff(&self.project, None).await.unwrap_or_default();
        if diff.trim().is_empty() || diff.contains("not a git") {
            self.commit(vec![render::note("No uncommitted changes to review.")]);
            return;
        }
        let mut lines: Vec<Line> = clean(&status).lines().map(|l| Line::styled(l.to_string(), s_muted())).collect();
        lines.push(Line::new());
        lines.extend(render::full_diff(&diff, self.width()));
        self.commit(lines);
        let focus = if arg.is_empty() {
            "Review the current git diff. Point out bugs and missing tests. Do not edit files.".to_string()
        } else {
            format!("Review the current git diff with this focus: {arg}. Do not edit files.")
        };
        let cell = render::user_message(&format!("/review {arg}").trim().to_string(), &[], self.width(), self.term.color && self.ui.is_some());
        self.commit(cell);
        self.start_turn(focus, Vec::new(), Some(PermissionMode::ReadOnly), TurnKind::Chat);
    }

    async fn undo(&mut self, retry: bool) {
        let Some(id) = self.session.clone() else {
            self.commit(vec![render::note("Nothing to undo yet.")]);
            return;
        };
        let turns = match self.rt.sessions.user_turns(&id) {
            Ok(t) => t,
            Err(err) => return self.commit(vec![render::error(&err.to_string())]),
        };
        let Some((message, _)) = turns.last().copied() else {
            self.commit(vec![render::note("Nothing to undo yet.")]);
            return;
        };
        let outcome = match self.rt.sessions.rewind(&id, message) {
            Ok(o) => o,
            Err(err) => return self.commit(vec![render::error(&err.to_string())]),
        };
        let files = attachments::parse_json(outcome.attachments.as_deref());
        let restored = if outcome.restored_files > 0 { format!(", {} restored", plural(outcome.restored_files, "file", "files")) } else { String::new() };
        if retry {
            self.commit(vec![render::note(&format!("Asking again{restored}…"))]);
            self.send(outcome.prompt, files).await;
        } else {
            self.commit(vec![render::note(&format!("Took back your last message{restored}. It is back in the prompt to edit."))]);
            self.editor.set(&outcome.prompt);
            self.attachments = files;
        }
        self.refresh_context();
    }

    fn export(&mut self, arg: &str) {
        let Some(id) = self.session.clone() else {
            self.commit(vec![render::note("Nothing to export yet.")]);
            return;
        };
        let title = self.rt.sessions.get(&id).ok().flatten().map(|s| s.title).unwrap_or_else(|| "Serika chat".into());
        let mut md = format!("# {title}\n\n");
        for message in self.rt.sessions.messages(&id).unwrap_or_default() {
            if serika_runtime::sessions::is_tool_result(&message.role, &message.content) {
                continue;
            }
            let (text, _) = serika_runtime::protocol::extract_tool_calls(&message.content);
            if text.trim().is_empty() {
                continue;
            }
            let who = if message.role == "user" {
                "You".to_string()
            } else {
                message.model.as_deref().map(|m| format!("Serika · {}", self.model_name(m))).unwrap_or_else(|| "Serika".into())
            };
            md.push_str(&format!("**{who}**\n\n{}\n\n---\n\n", text.trim()));
        }
        let path = if arg.is_empty() {
            let slug: String = title
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .split('-')
                .filter(|s| !s.is_empty())
                .take(8)
                .collect::<Vec<_>>()
                .join("-");
            self.project.join(format!("serika-{}.md", if slug.is_empty() { "chat".into() } else { slug }))
        } else {
            let p = PathBuf::from(arg);
            if p.is_absolute() {
                p
            } else {
                self.project.join(p)
            }
        };
        match std::fs::write(&path, md) {
            Ok(()) => self.commit(vec![render::note(&format!("Saved {}", pretty_path(&path)))]),
            Err(err) => self.commit(vec![render::error(&format!("could not save {}: {err}", path.display()))]),
        }
    }

    fn stats(&mut self) {
        let Some(id) = self.session.clone() else {
            self.commit(vec![render::note("No conversation yet.")]);
            return;
        };
        let s = &self.rt.sessions;
        let messages = s.messages(&id).unwrap_or_default();
        let turns = s.user_turns(&id).map(|t| t.len()).unwrap_or(0);
        let tools = s.tool_runs(&id).unwrap_or_default();
        let failed = tools.iter().filter(|t| !t.ok).count();
        let changes = s.changes(&id).unwrap_or_default();
        let mut files: Vec<&str> = changes.iter().map(|(p, _)| p.as_str()).collect();
        files.sort();
        files.dedup();
        let mut models: Vec<String> = Vec::new();
        for m in messages.iter().filter(|m| m.role == "assistant") {
            if let Some(model) = &m.model {
                let name = self.model_name(model);
                if !models.contains(&name) {
                    models.push(name);
                }
            }
        }
        let started = messages.first().map(|m| m.created_at).unwrap_or_else(now_secs);
        let rows = [
            ("messages", format!("{turns} from you · {} stored in total", messages.len())),
            ("tools", format!("{} run{}", tools.len(), if failed > 0 { format!(" · {failed} failed") } else { String::new() })),
            (
                "files",
                if files.is_empty() {
                    "none changed".into()
                } else {
                    format!("{} changed: {}", files.len(), files.iter().take(6).copied().collect::<Vec<_>>().join(", "))
                },
            ),
            ("models", if models.is_empty() { "-".into() } else { models.join(" → ") }),
            ("started", format!("{} ago", countdown(now_secs() - started))),
        ];
        let mut lines: Vec<Line> = rows.into_iter().map(|(k, v)| Line::styled(format!("  {k:<10}"), s_muted()).with(v, Style::new())).collect();
        lines.push(Line::new());
        self.commit(lines);
    }

    fn status(&mut self) {
        let rows = [
            ("model", format!("{} ({})", self.model_name(&self.model), self.model)),
            ("provider", self.provider_label(&self.model)),
            ("folder", pretty_path(&self.project)),
            ("branch", self.branch.clone().unwrap_or_else(|| "-".into())),
            ("permissions", permission_label(self.permission).to_string()),
            ("account", self.account_label()),
            ("session", self.session.clone().unwrap_or_else(|| "new".into())),
            ("context", if self.context_note.is_empty() { "-".into() } else { self.context_note.clone() }),
            ("theme", style::theme().name.to_string()),
        ];
        let mut lines: Vec<Line> = rows.into_iter().map(|(k, v)| Line::styled(format!("  {k:<12}"), s_muted()).with(clean(&v), Style::new())).collect();
        lines.push(Line::new());
        self.commit(lines);
    }

    // ================================================================ settings

    fn save_config(&mut self, key: &str, value: &str) -> bool {
        let mut config = self.rt.live_config();
        match config.set_field(key, value).and_then(|_| config.save(&self.rt.paths.config_file)) {
            Ok(()) => true,
            Err(err) => {
                self.commit(vec![render::error(&format!("could not save {key}: {err}"))]);
                false
            }
        }
    }

    fn cycle_permission(&mut self) {
        let next = match self.permission {
            PermissionMode::Restricted => PermissionMode::Standard,
            PermissionMode::Standard => PermissionMode::Full,
            PermissionMode::Full => PermissionMode::ReadOnly,
            PermissionMode::ReadOnly => PermissionMode::Restricted,
        };
        self.permission = next;
        self.save_config("permission", next.as_str());
        self.set_notice(&format!("{} · {}", permission_label(next), permission_help(next)));
    }

    fn set_permission(&mut self, mode: PermissionMode) {
        self.permission = mode;
        if self.save_config("permission", mode.as_str()) {
            self.commit(vec![render::note(&format!("Permissions: {} · {}", permission_label(mode), permission_help(mode)))]);
        }
    }

    fn choose_permission(&mut self, arg: &str) {
        let modes = [PermissionMode::Restricted, PermissionMode::Standard, PermissionMode::Full, PermissionMode::ReadOnly];
        if !arg.is_empty() {
            let found = PermissionMode::parse(arg).or_else(|| modes.iter().copied().find(|m| permission_label(*m).eq_ignore_ascii_case(arg)));
            match found {
                Some(mode) => self.set_permission(mode),
                None => self.commit(vec![render::error("Use read_only, standard, restricted, or full.")]),
            }
            return;
        }
        let items = modes
            .iter()
            .map(|m| PickItem {
                section: "Permissions".into(),
                label: permission_label(*m).into(),
                detail: permission_help(*m).into(),
                value: Some(m.as_str().into()),
            })
            .collect();
        let selected = modes.iter().position(|m| *m == self.permission).unwrap_or(0);
        self.open_picker(Picker { title: "What may Serika do without asking?".into(), items, selected, filter: String::new(), action: PickAction::Permission });
    }

    fn set_theme(&mut self, name: &str) {
        if style::set_theme(name) {
            let mut prefs = load_prefs(self.rt);
            prefs["theme"] = serde_json::Value::String(style::theme().name.into());
            let _ = std::fs::write(prefs_path(self.rt), prefs.to_string());
            self.commit(vec![render::note(&format!("Theme: {}", style::theme().name))]);
        } else {
            let names: Vec<&str> = style::THEMES.iter().map(|t| t.name).collect();
            self.commit(vec![render::error(&format!("Themes: {}", names.join(", ")))]);
        }
    }

    fn choose_theme(&mut self, arg: &str) {
        if !arg.is_empty() {
            self.set_theme(arg);
            return;
        }
        let items = style::THEMES
            .iter()
            .map(|t| PickItem { section: "Themes".into(), label: t.name.into(), detail: String::new(), value: Some(t.name.into()) })
            .collect();
        let selected = style::THEMES.iter().position(|t| t.name == style::theme().name).unwrap_or(0);
        self.open_picker(Picker { title: "Theme".into(), items, selected, filter: String::new(), action: PickAction::Theme });
    }

    fn choose_effort(&mut self, arg: &str) {
        let Some(agent) = CliAgent::from_model(&self.model) else {
            self.commit(vec![render::note("Effort applies to Claude Code and Codex models. Pick one with /model.")]);
            return;
        };
        let wanted = match agent.model_arg(&self.model) {
            Some(_) => self.model.clone(),
            None => format!("{}/default", agent.provider_id()),
        };
        let efforts = agents::cached_models(&self.rt.paths.data_dir, agent).into_iter().find(|m| m.id == wanted).map(|m| m.efforts).unwrap_or_default();
        if efforts.is_empty() {
            self.commit(vec![render::note("This model has no effort setting.")]);
            return;
        }
        let key = match agent {
            CliAgent::Claude => "claude_effort",
            CliAgent::Codex => "codex_effort",
            CliAgent::Antigravity => "antigravity_effort",
        };
        if !arg.is_empty() {
            let value = arg.to_ascii_lowercase();
            if value != "default" && !efforts.contains(&value) {
                self.commit(vec![render::error(&format!("This model accepts {}.", efforts.join(", ")))]);
                return;
            }
            self.save_effort(key, &value);
            return;
        }
        let mut options = vec!["default".to_string()];
        options.extend(efforts);
        let items = options
            .iter()
            .map(|e| PickItem { section: "Reasoning effort".into(), label: e.clone(), detail: String::new(), value: Some(e.clone()) })
            .collect();
        self.open_picker(Picker { title: "Reasoning effort".into(), items, selected: 0, filter: String::new(), action: PickAction::Effort(key) });
    }

    fn save_effort(&mut self, key: &str, value: &str) {
        if self.save_config(key, value) {
            self.commit(vec![render::note(&format!("Effort: {value}"))]);
        }
    }

    fn set_model(&mut self, id: String) {
        self.model = id.clone();
        if self.save_config("model", &id) {
            self.commit(vec![render::note(&format!("Model: {} · {}", self.model_name(&id), self.provider_label(&id)))]);
        }
        // The conversation stays: the next reply comes from the new model, which gets the
        // earlier messages handed over.
        if self.session.is_some() && self.reply_model.as_deref().is_some_and(|m| m != id) {
            self.commit(vec![render::info("The conversation continues; the new model gets the earlier messages as context.")]);
        }
        self.usage_note.clear();
        self.usage_warn = false;
    }

    async fn choose_model(&mut self, arg: &str) {
        if !arg.is_empty() {
            self.set_model(arg.to_string());
            return;
        }
        self.set_notice("Loading models…");
        self.draw();
        let rt = self.rt;
        let signed_in = rt.signed_in().ok().flatten().is_some();
        let serika = async {
            if signed_in {
                tokio::time::timeout(Duration::from_secs(8), rt.models()).await.ok().and_then(|r| r.ok())
            } else {
                None
            }
        };
        let local = tokio::time::timeout(Duration::from_secs(6), serika_runtime::providers::discover_all_models(rt.client.http(), &rt.config));
        let (catalog, statuses, discovered) = tokio::join!(serika, rt.provider_statuses(false), local);
        self.notice = None;
        let mut items: Vec<PickItem> = Vec::new();
        if let Some(catalog) = &catalog {
            for (section, list) in [("Serika · included", &catalog.free), ("Serika · Serika+", &catalog.premium)] {
                for m in list {
                    let mult = m.usage_multiplier.filter(|x| *x > 1.0).map(|x| format!("{x}x · ")).unwrap_or_default();
                    items.push(PickItem {
                        section: section.into(),
                        label: m.name.clone(),
                        detail: format!("{mult}{}", m.description.clone().unwrap_or_else(|| m.id.clone())),
                        value: Some(m.id.clone()),
                    });
                    self.names.insert(m.id.clone(), m.name.clone());
                }
            }
        } else {
            items.push(PickItem { section: "Serika".into(), label: "Sign in to use Serika models".into(), detail: "/login".into(), value: None });
        }
        for status in &statuses {
            let section = format!("{} · {}", status.name, status.plan.clone().unwrap_or_else(|| "subscription".into()));
            if status.installed && status.signed_in == Some(true) {
                let limited = status.usage.as_ref().is_some_and(usage_limited);
                for m in &status.models {
                    let efforts = if m.efforts.is_empty() { String::new() } else { format!(" · effort {}", m.efforts.join("/")) };
                    let warn = if limited { "limit reached · " } else { "" };
                    items.push(PickItem {
                        section: section.clone(),
                        label: m.name.clone(),
                        detail: format!("{warn}{}{efforts}", m.description.clone().unwrap_or_default()),
                        value: Some(m.id.clone()),
                    });
                    self.names.insert(m.id.clone(), m.name.clone());
                }
            } else {
                let hint = if status.installed { status.login_hint.clone() } else { status.install_hint.clone() };
                items.push(PickItem { section, label: format!("Set up {}", status.name), detail: hint, value: None });
            }
        }
        if let Ok(report) = discovered {
            for m in report.models {
                let section = if m.provider.as_deref() == Some("local") { "Local" } else { "API keys" };
                items.push(PickItem { section: section.into(), label: m.name.clone(), detail: m.id.clone(), value: Some(m.id.clone()) });
            }
        }
        let selected = items.iter().position(|i| i.value.as_deref() == Some(self.model.as_str())).unwrap_or(0);
        self.open_picker(Picker { title: "Choose a model".into(), items, selected, filter: String::new(), action: PickAction::Model });
    }

    async fn providers(&mut self) {
        self.set_notice("Checking Claude Code and Codex…");
        self.draw();
        let statuses = self.rt.provider_statuses(true).await;
        self.notice = None;
        let mut lines = Vec::new();
        for status in &statuses {
            let (state, st) = if !status.installed {
                ("not installed", s_muted())
            } else if status.signed_in == Some(true) {
                ("connected", s_green())
            } else {
                ("sign-in needed", s_amber())
            };
            let mut head = Line::styled(status.name.clone(), s_bold()).with(format!("  {state}"), st);
            if status.usage.as_ref().is_some_and(usage_limited) {
                head.push("  limit reached", s_amber());
            }
            lines.push(head);
            let row = |k: &str, v: String| Line::styled(format!("  {k:<10}"), s_muted()).with(clean(&v), Style::new());
            if let Some(account) = &status.account {
                lines.push(row("account", format!("{account}{}", status.plan.as_ref().map(|p| format!(" · {p}")).unwrap_or_default())));
            }
            if let Some(version) = &status.version {
                lines.push(row("version", version.clone()));
            }
            if status.installed {
                let names: Vec<&str> = status.models.iter().map(|m| m.name.as_str()).take(8).collect();
                lines.push(row("models", format!("{}{}", names.join(", "), if status.models_live { "" } else { " (built-in list)" })));
            } else {
                lines.push(row("install", status.install_hint.clone()));
            }
            if status.installed && status.signed_in != Some(true) {
                lines.push(row("sign in", status.login_hint.clone()));
            }
            if let Some(usage) = &status.usage {
                lines.extend(usage_windows(usage));
            }
            lines.push(Line::new());
        }
        self.commit(lines);
        self.learn_cached_names();
    }

    async fn usage(&mut self) {
        self.set_notice("Asking Serika…");
        self.draw();
        let answer = tokio::time::timeout(Duration::from_secs(6), self.rt.usage()).await;
        self.notice = None;
        let mut lines = Vec::new();
        match answer {
            Ok(Ok(snapshot)) => {
                lines.push(Line::styled("Serika", s_bold()).with(format!("  {}", clean(&snapshot.summary_line())), s_muted()));
                if let Some(plan) = &snapshot.plan {
                    for (label, window) in [("session", &plan.session), ("weekly", &plan.weekly)] {
                        if let Some(w) = window {
                            if let (Some(used), Some(limit)) = (w.used, w.limit) {
                                let fraction = if limit > 0 { used as f64 / limit as f64 } else { 0.0 };
                                let mut line = Line::styled(format!("  {label:<10}"), s_muted());
                                line.append(render::bar(fraction, 24));
                                line.push(format!(" {}", render::pct_text(fraction * 100.0)), Style::new());
                                line.push(
                                    format!("  {} of {} tokens{}", compact(used), compact(limit), w.resets_at.as_ref().map(|r| format!(" · resets {r}")).unwrap_or_default()),
                                    s_muted(),
                                );
                                lines.push(line);
                            }
                        }
                    }
                    if let Some(offer) = plan.reset_offer.as_ref().and_then(|o| o.url.clone()) {
                        lines.push(render::info(&format!("  weekly reset: {offer}")));
                    }
                }
            }
            Ok(Err(err)) => lines.push(Line::styled("Serika", s_bold()).with(format!("  {err}"), s_muted())),
            Err(_) => lines.push(Line::styled("Serika", s_bold()).with("  no answer", s_muted())),
        }
        for agent in [CliAgent::Claude, CliAgent::Codex, CliAgent::Antigravity] {
            if let Some(usage) = agents::load_usage(&self.rt.paths.data_dir, agent.key()) {
                lines.push(Line::new());
                lines.push(Line::styled(agent.label(), s_bold()).with(format!("  updated {} ago", countdown(now_secs() - usage.updated_at)), s_muted()));
                lines.extend(usage_windows(&usage));
            }
        }
        lines.push(Line::new());
        self.commit(lines);
        self.refresh_usage(true).await;
    }

    fn choose_session(&mut self, arg: &str) {
        if !arg.is_empty() {
            self.resume(arg);
            return;
        }
        let list = self.rt.sessions.list(Some(&self.project)).unwrap_or_default();
        if list.is_empty() {
            self.commit(vec![render::note("No saved conversations in this folder yet.")]);
            return;
        }
        let now = now_secs();
        let items = list
            .iter()
            .map(|s| PickItem {
                section: "Conversations in this folder".into(),
                label: clean(&s.title),
                detail: format!("{} ago · {}", countdown(now - s.updated_at), self.model_name(&s.model_id)),
                value: Some(s.id.clone()),
            })
            .collect();
        self.open_picker(Picker { title: "Resume a conversation".into(), items, selected: 0, filter: String::new(), action: PickAction::Session });
    }

    fn resume(&mut self, id: &str) {
        let summary = match self.rt.sessions.get(id) {
            Ok(Some(s)) => s,
            Ok(None) => return self.commit(vec![render::error(&format!("No conversation {id}."))]),
            Err(err) => return self.commit(vec![render::error(&err.to_string())]),
        };
        self.session = Some(id.to_string());
        self.model = summary.model_id.clone();
        self.carry = None;
        self.reply_model = Some(summary.model_id.clone());
        let mut head = Line::styled("● ", s_accent()).with(clean(&summary.title), s_bold());
        head.push(format!("  {}", self.model_name(&summary.model_id)), s_muted());
        self.commit(vec![Line::new(), head]);
        self.show_history(id);
        self.refresh_context();
    }

    /// The end of a saved conversation, so you know where you left off.
    fn show_history(&mut self, id: &str) {
        let w = self.width();
        let messages = self.rt.sessions.messages(id).unwrap_or_default();
        let visible: Vec<(String, String)> = messages
            .iter()
            .filter(|m| !serika_runtime::sessions::is_tool_result(&m.role, &m.content))
            .filter(|m| !(m.role == "user" && m.content.starts_with("Continue:")))
            .map(|m| (m.role.clone(), serika_runtime::protocol::extract_tool_calls(&m.content).0))
            .filter(|(_, text)| !text.trim().is_empty())
            .collect();
        let mut lines = Vec::new();
        let skipped = visible.len().saturating_sub(6);
        if skipped > 0 {
            lines.push(render::info(&format!("… {} earlier", plural(skipped, "message", "messages"))));
        }
        for (role, text) in visible.iter().skip(skipped) {
            if role == "user" {
                let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                lines.push(Line::styled("› ", s_accent()).with(truncate_str(&clean(first), w.saturating_sub(4)), s_muted()));
            } else {
                let body = markdown::render(text, w.saturating_sub(2));
                let total = body.len();
                for (i, line) in body.into_iter().take(10).enumerate() {
                    let mut l = if i == 0 { Line::styled("● ", s_accent()) } else { Line::raw("  ") };
                    l.append(line);
                    lines.push(l);
                }
                if total > 10 {
                    lines.push(Line::styled(format!("  … {} more", plural(total - 10, "line", "lines")), s_faint()));
                }
            }
        }
        if !lines.is_empty() {
            lines.push(Line::new());
        }
        lines.push(render::note("Resumed. Your next message continues this conversation."));
        lines.push(Line::new());
        self.commit(lines);
    }

    async fn browser(&mut self, arg: &str) {
        match arg {
            "" => self.commit(vec![render::note("Usage: /browser <url or search> · /browser on|off · /browser close")]),
            "on" | "off" => {
                if self.save_config("browser_enabled", if arg == "on" { "true" } else { "false" }) {
                    self.commit(vec![render::note(&format!("Serika's browser is {arg}."))]);
                }
            }
            "close" => {
                self.rt.browser.shutdown().await;
                self.commit(vec![render::note("Browser closed.")]);
            }
            target => {
                self.set_notice(&format!("Opening {}", truncate_str(target, 40)));
                self.draw();
                let opened = self.rt.browser.open(target).await;
                self.notice = None;
                match opened {
                    Ok((snapshot, frame)) => {
                        let w = self.width();
                        let mut lines = vec![Line::styled(clean(&frame.title), s_bold()).with(format!("  {}", clean(&frame.url)), s_muted())];
                        for line in snapshot.text.lines().filter(|l| !l.trim().is_empty()).take(14) {
                            lines.push(Line::styled("  │ ", s_faint()).with(truncate_str(&clean(line.trim()), w.saturating_sub(5)), s_muted()));
                        }
                        lines.push(render::info(&format!("{} links and fields · ask Serika to use this page, or /browser close", snapshot.elements.len())));
                        lines.push(Line::new());
                        self.commit(lines);
                    }
                    Err(err) => self.commit(vec![render::error(&err.to_string())]),
                }
            }
        }
    }

    // ================================================================ facts

    fn banner(&self) -> Vec<Line> {
        let info = render::Welcome {
            version: serika_runtime::client::VERSION.to_string(),
            account: self.account_label(),
            model: self.model_name(&self.model),
            provider: self.provider_label(&self.model),
            folder: pretty_path(&self.project),
            branch: self.branch.clone(),
            permission: permission_label(self.permission).to_string(),
            session: self.session.clone(),
        };
        let tip = render::TIPS[(now_secs() as usize / 7) % render::TIPS.len()];
        if self.ui.is_none() && !self.term.color {
            // Plain text without the box.
            let mut lines = vec![Line::raw(format!("Serika Code {}", info.version))];
            lines.push(Line::raw(format!("model: {} ({})", info.model, info.provider)));
            lines.push(Line::raw(format!("folder: {}{}", info.folder, info.branch.as_ref().map(|b| format!(" on {b}")).unwrap_or_default())));
            lines.push(Line::raw(format!("permissions: {}", info.permission)));
            lines.push(Line::raw(format!("account: {}", info.account)));
            lines.push(Line::raw("Type a task, /help for commands, /exit to leave."));
            return lines;
        }
        render::welcome(&info, self.width() + 1, tip)
    }

    fn provider_label(&self, model: &str) -> String {
        match CliAgent::from_model(model) {
            Some(CliAgent::Claude) => "Claude Code · your subscription".into(),
            Some(CliAgent::Codex) => "Codex · your subscription".into(),
            Some(CliAgent::Antigravity) => "Antigravity · your Google sign-in".into(),
            None => match ProviderKind::from_model_id(model) {
                ProviderKind::Local => "local".into(),
                ProviderKind::Serika => "Serika Cloud".into(),
                other => format!("{} API", other.label()),
            },
        }
    }

    fn model_name(&self, model: &str) -> String {
        if let Some(name) = self.names.get(model) {
            return name.clone();
        }
        match CliAgent::from_model(model) {
            Some(agent) => {
                let rest = agent.model_arg(model).unwrap_or_else(|| "default".into());
                format!("{} {}", agent.label(), rest)
            }
            None => pretty_model(model),
        }
    }

    fn learn_cached_names(&mut self) {
        for agent in [CliAgent::Claude, CliAgent::Codex, CliAgent::Antigravity] {
            for m in agents::cached_models(&self.rt.paths.data_dir, agent) {
                let name = if m.name.starts_with("Default") { format!("{} (default)", agent.label()) } else { m.name.clone() };
                self.names.insert(m.id, name);
            }
        }
    }

    fn account_label(&self) -> String {
        let serika = self
            .rt
            .signed_in()
            .ok()
            .flatten()
            .map(|s| format!("{} on Serika", s.username))
            .unwrap_or_else(|| "not signed in to Serika · /login".into());
        match CliAgent::from_model(&self.model) {
            Some(agent) => format!("{} login · {serika}", agent.label()),
            None => serika,
        }
    }

    /// How full the conversation is, against the context budget the runtime packs to.
    fn refresh_context(&mut self) {
        self.context_note = match &self.session {
            Some(id) => {
                let chars: usize = self.rt.sessions.messages(id).map(|m| m.iter().map(|m| m.content.len()).sum()).unwrap_or(0);
                let max = self.rt.config.max_context_chars.max(1);
                let pct = chars as f64 * 100.0 / max as f64;
                if chars == 0 {
                    String::new()
                } else {
                    format!("context {}", render::pct_text(pct.min(999.0)))
                }
            }
            None => String::new(),
        };
    }

    /// One short note about the limit that matters for the current model. `network`
    /// allows asking Serika (a few seconds at most).
    async fn refresh_usage(&mut self, network: bool) {
        let now = now_secs();
        match CliAgent::from_model(&self.model) {
            Some(agent) => {
                let usage = agents::load_usage(&self.rt.paths.data_dir, agent.key());
                let (note, warn) = match usage {
                    Some(usage) => {
                        let blocked = usage.windows.iter().find(|w| (w.status == "rejected" || w.used >= 1.0) && w.resets_at.map(|r| r > now).unwrap_or(true));
                        match blocked {
                            Some(w) => (
                                format!("{} limit reached{}", w.label, w.resets_at.map(|r| format!(" · resets in {}", countdown(r - now))).unwrap_or_default()),
                                true,
                            ),
                            None => (
                                usage
                                    .windows
                                    .iter()
                                    .take(2)
                                    .map(|w| format!("{} {}", short_window(&w.key), render::pct_text(window_used(w, now) * 100.0)))
                                    .collect::<Vec<_>>()
                                    .join(" · "),
                                false,
                            ),
                        }
                    }
                    None => (String::new(), false),
                };
                self.usage_note = note;
                self.usage_warn = warn;
            }
            None if network && matches!(ProviderKind::from_model_id(&self.model), ProviderKind::Serika) => {
                if let Ok(Ok(snapshot)) = tokio::time::timeout(Duration::from_secs(3), self.rt.usage()).await {
                    let brief = render::usage_brief(&snapshot);
                    self.usage_warn = brief.contains("100%");
                    self.usage_note = brief;
                }
            }
            None if !matches!(ProviderKind::from_model_id(&self.model), ProviderKind::Serika) => {
                self.usage_note.clear();
                self.usage_warn = false;
            }
            None => {}
        }
    }
}

fn choice_decision(choice: usize, options: usize, has_always: bool) -> Decision {
    if choice + 1 >= options {
        Decision::Deny
    } else if choice == 1 && has_always {
        Decision::Always
    } else {
        Decision::Allow
    }
}

/// The "don't ask again" scope for an approval: one program for commands, all edits
/// for file changes, the action itself otherwise.
fn always_for(title: &str, detail: &str) -> (Option<String>, Option<String>) {
    match title {
        "run a command" => {
            let mut words = detail.split_whitespace().map(|w| w.trim_matches(|c| c == '"' || c == '\''));
            let Some(program) = words.next().filter(|p| !p.is_empty()) else { return (None, None) };
            let program = program.rsplit(['/', '\\']).next().unwrap_or(program).trim_end_matches(".exe").to_ascii_lowercase();
            // Tools whose subcommand is the real action get scoped to it.
            let scoped = matches!(program.as_str(), "git" | "cargo" | "npm" | "pnpm" | "yarn" | "bun" | "go" | "dotnet" | "docker" | "kubectl" | "uv" | "pip" | "python" | "python3" | "make");
            let sub = words.next().filter(|s| scoped && !s.starts_with('-') && s.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == ':'));
            let name = match sub {
                Some(sub) => format!("{program} {sub}"),
                None => program,
            };
            (Some(format!("cmd:{name}")), Some(format!("`{name}` commands")))
        }
        "write a file" | "edit a file" | "apply a patch" | "move a file" => (Some("edits".into()), Some("file edits".into())),
        other => (Some(format!("action:{other}")), Some(format!("\"{other}\""))),
    }
}

pub fn permission_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "Read-only",
        PermissionMode::Standard => "Auto-accept edits",
        PermissionMode::Restricted => "Supervised",
        PermissionMode::Full => "Full access",
    }
}

fn permission_help(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Restricted => "asks before every edit and command",
        PermissionMode::Standard => "edits and dev commands run, risky ones ask",
        PermissionMode::Full => "runs without asking, except destructive actions",
        PermissionMode::ReadOnly => "can look around, cannot change anything",
    }
}

fn git_branch(project: &Path) -> Option<String> {
    let mut dir = Some(project);
    while let Some(d) = dir {
        let git = d.join(".git");
        if let Ok(text) = std::fs::read_to_string(git.join("HEAD")) {
            let text = text.trim();
            return Some(match text.strip_prefix("ref: refs/heads/") {
                Some(name) => name.to_string(),
                None => text.chars().take(7).collect(),
            });
        }
        if git.is_file() {
            // A worktree: `.git` names the real git dir.
            let pointer = std::fs::read_to_string(&git).ok()?;
            let gitdir = pointer.trim().strip_prefix("gitdir:")?.trim();
            let head = std::fs::read_to_string(d.join(gitdir).join("HEAD")).ok()?;
            let head = head.trim();
            return Some(head.strip_prefix("ref: refs/heads/").map(str::to_string).unwrap_or_else(|| head.chars().take(7).collect()));
        }
        dir = d.parent();
    }
    None
}

pub fn pretty_path(path: &Path) -> String {
    let full = path.display().to_string();
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let home = home.to_string_lossy().to_string();
        if !home.is_empty() && full.to_ascii_lowercase().starts_with(&home.to_ascii_lowercase()) {
            return format!("~{}", &full[home.len()..]);
        }
    }
    full
}

fn usage_windows(usage: &ProviderUsage) -> Vec<Line> {
    let now = now_secs();
    let mut lines = Vec::new();
    for w in &usage.windows {
        let reset = w.resets_at.filter(|r| *r > now).map(|r| format!(" · resets in {}", countdown(r - now))).unwrap_or_default();
        let live = w.resets_at.map(|r| r > now).unwrap_or(true);
        let used = window_used(w, now);
        let mut line = Line::styled(format!("  {:<10}", short_window(&w.key)), s_muted());
        line.append(render::bar(used, 24));
        line.push(format!(" {}", render::pct_text(used * 100.0)), Style::new());
        line.push(reset, s_muted());
        if w.status == "rejected" && live {
            line.push("  limit reached", s_red());
        }
        lines.push(line);
    }
    if let Some(message) = &usage.message {
        lines.push(Line::styled(format!("  {}", clean(message)), s_amber()));
    }
    lines
}

/// A limit in force now: a rejected or full window whose reset is still ahead.
fn usage_limited(usage: &ProviderUsage) -> bool {
    let now = now_secs();
    usage.windows.iter().any(|w| (w.status == "rejected" || w.used >= 1.0) && w.resets_at.map(|r| r > now).unwrap_or(true))
}

/// Share of a window in use. Once its reset time has passed it starts from zero again.
fn window_used(w: &agents::UsageWindowInfo, now: i64) -> f64 {
    match w.resets_at {
        Some(reset) if reset <= now => 0.0,
        _ => w.used,
    }
}

fn short_window(key: &str) -> String {
    match key {
        "five_hour" => "5h".into(),
        "seven_day" => "week".into(),
        "seven_day_opus" => "week opus".into(),
        "seven_day_sonnet" => "week sonnet".into(),
        other => other.replace('_', " "),
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// "3d 2h", "4h 12m", "9m".
fn countdown(secs: i64) -> String {
    let secs = secs.max(0);
    let (d, h, m) = (secs / 86400, (secs % 86400) / 3600, (secs % 3600) / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{}m", m.max(1))
    }
}

fn compact(n: u64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
        n if n >= 1_000 => format!("{:.0}K", n as f64 / 1e3),
        n => n.to_string(),
    }
}

/// Put text on the system clipboard with the platform's own tool.
fn copy_to_clipboard(text: &str) -> bool {
    use std::io::Write as _;
    let attempts: &[(&str, &[&str])] = if cfg!(windows) {
        &[(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", "[Console]::InputEncoding=[Text.Encoding]::UTF8; Set-Clipboard -Value ([Console]::In.ReadToEnd())"],
        )]
    } else if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else {
        &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"])]
    };
    for (program, args) in attempts {
        let Ok(mut child) = std::process::Command::new(program)
            .args(*args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        if child.wait().map(|s| s.success()).unwrap_or(false) {
            return true;
        }
    }
    false
}

/// Split on spaces, keeping "quoted paths" together.
fn shell_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for c in text.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            (_, c) => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn prefs_path(runtime: &Runtime) -> PathBuf {
    runtime.paths.data_dir.join("cli.json")
}

fn load_prefs(runtime: &Runtime) -> serde_json::Value {
    std::fs::read_to_string(prefs_path(runtime))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_quoted_paths() {
        assert_eq!(shell_words(r#"a "b c" 'd e' f"#), vec!["a", "b c", "d e", "f"]);
    }

    #[test]
    fn formats_numbers_and_times() {
        assert_eq!(compact(45_000_000), "45M");
        assert_eq!(compact(72_400), "72K");
        assert_eq!(countdown(3 * 86400 + 7200), "3d 2h");
        assert_eq!(countdown(30), "1m");
    }

    #[test]
    fn always_scopes_commands_to_their_program() {
        assert_eq!(always_for("run a command", "cargo test --all").0.as_deref(), Some("cmd:cargo test"));
        assert_eq!(always_for("run a command", "ls -la").0.as_deref(), Some("cmd:ls"));
        assert_eq!(always_for("run a command", "C:\\bin\\Node.exe x.js").0.as_deref(), Some("cmd:node"));
        assert_eq!(always_for("edit a file", "a.rs").0, always_for("write a file", "b.rs").0);
        assert_eq!(choice_decision(0, 3, true), Decision::Allow);
        assert_eq!(choice_decision(1, 3, true), Decision::Always);
        assert_eq!(choice_decision(2, 3, true), Decision::Deny);
        assert_eq!(choice_decision(1, 2, false), Decision::Deny);
    }

    #[test]
    fn picker_filters_fuzzily() {
        let items = ["DeepSeek Flash", "Claude Opus", "Gemma"]
            .iter()
            .map(|l| PickItem { section: "s".into(), label: l.to_string(), detail: String::new(), value: Some(l.to_lowercase()) })
            .collect();
        let mut p = Picker { title: "t".into(), items, selected: 0, filter: String::new(), action: PickAction::Model };
        assert_eq!(p.visible(), vec![0, 1, 2]);
        p.filter = "opus".into();
        assert_eq!(p.visible(), vec![1]);
        let text: Vec<String> = p.render(60, 30).iter().map(Line::plain).collect();
        assert!(text.iter().any(|l| l == "› Claude Opus"));
    }

    #[test]
    fn finds_the_branch_from_git_head() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".git").join("HEAD"), "ref: refs/heads/feature/x\n").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        assert_eq!(git_branch(&dir.path().join("sub")).as_deref(), Some("feature/x"));
    }
}
