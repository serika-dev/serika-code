//! The pieces a session is drawn from: the welcome header, your messages, tool calls,
//! diffs, approval prompts, and help. All of them are pure functions from data to
//! styled lines.

use std::time::Duration;

use serde_json::Value;

use crate::style::{
    self, clean, hard_wrap, s_accent, s_amber, s_bold, s_faint, s_green, s_muted, s_red, s_soft, truncate_str,
    wrap, Line, Style, ADD_BG, ADD_FG, DEL_BG, DEL_FG, USER_BG,
};

pub const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner(tick: usize) -> &'static str {
    SPINNER[tick % SPINNER.len()]
}

/// "4s", "1m 05s", "1h 02m".
pub fn elapsed(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// "0.4s", "12s", "1m 05s".
pub fn took(d: Duration) -> String {
    if d.as_secs() < 10 {
        format!("{:.1}s", d.as_secs_f32())
    } else {
        elapsed(d)
    }
}

pub fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// ------------------------------------------------------------------ notes

pub fn note(text: &str) -> Line {
    Line::styled("• ", s_soft()).with(clean(text), Style::new())
}

pub fn info(text: &str) -> Line {
    Line::styled(clean(text), s_muted())
}

pub fn warn(text: &str) -> Line {
    Line::styled("▲ ", s_amber()).with(clean(text), Style::new())
}

pub fn error(text: &str) -> Line {
    Line::styled("✗ ", s_red()).with(clean(text), s_red())
}

/// A multi-line message wrapped to the width, each row kept as one line.
pub fn wrapped(text: &str, style: Style, width: usize, indent: usize) -> Vec<Line> {
    let pad = Line::raw(" ".repeat(indent));
    clean(text)
        .lines()
        .flat_map(|l| wrap(&Line::styled(l, style), width, &pad, &pad))
        .collect()
}

// ------------------------------------------------------------------ welcome

pub struct Welcome {
    pub version: String,
    pub account: String,
    pub model: String,
    pub provider: String,
    pub folder: String,
    pub branch: Option<String>,
    pub permission: String,
    pub session: Option<String>,
}

pub const TIPS: &[&str] = &[
    "/ for commands · @ to mention files · ! to run a shell command",
    "Shift+Tab changes what Serika may do without asking",
    "Ctrl+P switches model mid-chat; the conversation comes along",
    "Shift+Enter or Alt+Enter adds a line · ↑ ↓ walk your history",
    "Type while Serika works: your message is sent when the reply ends",
    "Esc interrupts a reply · Ctrl+O shows the full output of the last tools",
];

pub fn welcome(info: &Welcome, width: usize, tip: &str) -> Vec<Line> {
    let mut rows: Vec<Line> = Vec::new();
    let mut title = Line::styled("✻ ", s_accent());
    title.push("Serika Code", s_bold());
    title.push(format!("  v{}", info.version), s_muted());
    rows.push(title);
    rows.push(Line::new());
    let mut who = Line::styled(clean(&info.model), s_soft().bold());
    who.push(format!(" · {}", clean(&info.provider)), s_muted());
    rows.push(who);
    rows.push(Line::styled(clean(&info.account), s_muted()));
    let mut place = Line::raw(clean(&info.folder));
    if let Some(branch) = &info.branch {
        place.push("  ⎇ ", s_muted());
        place.push(clean(branch), s_soft());
    }
    rows.push(place);
    let mut mode = Line::raw(info.permission.clone());
    mode.push("  shift+tab to change", s_muted());
    rows.push(mode);
    if let Some(id) = &info.session {
        rows.push(Line::styled(format!("resuming {id}"), s_muted()));
    }
    let mut out = Vec::new();
    let border = s_faint();
    if width >= 44 {
        let inner = width.saturating_sub(5).min(74);
        out.push(Line::styled(format!("╭{}╮", "─".repeat(inner + 2)), border));
        for row in rows {
            let row = row.truncate(inner);
            let pad = inner.saturating_sub(row.width());
            let mut line = Line::styled("│ ", border);
            line.append(row);
            line.push(" ".repeat(pad), Style::new());
            line.push(" │", border);
            out.push(line);
        }
        out.push(Line::styled(format!("╰{}╯", "─".repeat(inner + 2)), border));
    } else {
        for row in rows {
            let mut line = Line::raw(" ");
            line.append(row.truncate(width.saturating_sub(2)));
            out.push(line);
        }
    }
    let mut tip_line = Line::styled("  tip ", s_muted());
    tip_line.push(tip, s_muted());
    out.push(tip_line.truncate(width.saturating_sub(1)));
    out.push(Line::new());
    out
}


// ------------------------------------------------------------------ your messages

pub fn user_message(text: &str, attachments: &[String], width: usize, color: bool) -> Vec<Line> {
    let mut out = Vec::new();
    let body = Style::new().bg(USER_BG);
    let w = width.saturating_sub(1).max(10);
    let text = clean(text);
    let mut first = true;
    for raw in text.lines() {
        let lead = if first { Line::styled("› ", s_accent().bold().bg(USER_BG)) } else { Line::styled("  ", body) };
        let cont = Line::styled("  ", body);
        for row in wrap(&Line::styled(raw, body), w, &lead, &cont) {
            let mut row = row;
            if color {
                let pad = w.saturating_sub(row.width());
                row.push(" ".repeat(pad), body);
            }
            out.push(row);
        }
        first = false;
    }
    if text.trim().is_empty() {
        out.push(Line::styled("› ", s_accent().bold()));
    }
    for name in attachments {
        out.push(Line::styled("  + ", s_muted()).with(clean(name), s_muted()));
    }
    out.push(Line::new());
    out
}

// ------------------------------------------------------------------ tools

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Command,
    Read,
    List,
    Search,
    Edit,
    Delete,
    Move,
    Git,
    Web,
    Browser,
    Agent,
    Other,
}

pub struct ToolInfo {
    pub done: String,
    pub active: String,
    pub target: String,
    pub kind: Kind,
}

fn arg(args: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| args.get(*k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
        .map(|s| clean(s).lines().next().unwrap_or("").to_string())
        .unwrap_or_default()
}

/// What a tool call does, in words: "Ran" / "Running" + "cargo test".
pub fn describe(name: &str, args: &Value) -> ToolInfo {
    let t = |done: &str, active: &str, target: String, kind: Kind| ToolInfo {
        done: done.into(),
        active: active.into(),
        target,
        kind,
    };
    match name {
        "run_command" | "Bash" | "shell" | "bash" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).map(clean).unwrap_or_default();
            // A multi-line script reads as its first line plus a count.
            let mut lines = cmd.lines();
            let first = lines.next().unwrap_or("").trim().to_string();
            let more = lines.count();
            let target = if more > 0 { format!("{first} (+{more} lines)") } else { first };
            t("Ran", "Running", target, Kind::Command)
        }
        "command_output" => {
            let id = arg(args, &["id"]);
            t("Checked", "Checking", if id.is_empty() { "background commands".into() } else { id }, Kind::Command)
        }
        "command_stop" => t("Stopped", "Stopping", arg(args, &["id"]), Kind::Command),
        "read_file" | "Read" | "view" => t("Read", "Reading", arg(args, &["path", "file_path"]), Kind::Read),
        "list_dir" | "list_files" | "LS" => {
            let p = arg(args, &["path"]);
            t("Listed", "Listing", if p.is_empty() { ".".into() } else { p }, Kind::List)
        }
        "search_text" | "grep" | "ripgrep" | "Grep" => {
            let q = arg(args, &["query", "pattern", "regex"]);
            let p = arg(args, &["path", "glob"]);
            let target = if p.is_empty() || p == "." { format!("\"{q}\"") } else { format!("\"{q}\" in {p}") };
            t("Searched", "Searching", target, Kind::Search)
        }
        "search_files" | "find_files" | "glob" | "Glob" => {
            t("Found files", "Finding files", arg(args, &["query", "pattern", "glob"]), Kind::Search)
        }
        "write_file" | "Write" => t("Wrote", "Writing", arg(args, &["path", "file_path"]), Kind::Edit),
        "replace_in_file" | "Edit" | "MultiEdit" | "edit_file" => {
            t("Edited", "Editing", arg(args, &["path", "file_path"]), Kind::Edit)
        }
        "apply_patch" => {
            let mut p = arg(args, &["path"]);
            if p.is_empty() {
                let patch = args.get("patch").and_then(|v| v.as_str()).unwrap_or("");
                p = patch
                    .lines()
                    .find_map(|l| l.strip_prefix("+++ "))
                    .map(|l| l.trim().trim_start_matches("b/").to_string())
                    .unwrap_or_default();
            }
            t("Patched", "Patching", p, Kind::Edit)
        }
        "delete_file" => t("Deleted", "Deleting", arg(args, &["path"]), Kind::Delete),
        "move_file" => t(
            "Moved",
            "Moving",
            format!("{} → {}", arg(args, &["from"]), arg(args, &["to"])),
            Kind::Move,
        ),
        "git_status" => t("Ran", "Running", "git status".into(), Kind::Git),
        "git_diff" => t("Ran", "Running", format!("git diff {}", arg(args, &["path"])).trim().to_string(), Kind::Git),
        "git_log" => t("Ran", "Running", "git log".into(), Kind::Git),
        "git_commit" => t("Committed", "Committing", arg(args, &["message"]), Kind::Git),
        "web_search" | "websearch" | "WebSearch" => {
            t("Searched the web", "Searching the web", format!("\"{}\"", arg(args, &["query", "text"])), Kind::Web)
        }
        "WebFetch" | "web_fetch" => t("Fetched", "Fetching", arg(args, &["url"]), Kind::Web),
        "browser_open" | "browser_new_tab" => t("Opened", "Opening", arg(args, &["url"]), Kind::Browser),
        "browser_snapshot" => t("Read the page", "Reading the page", String::new(), Kind::Browser),
        "browser_click" => t(
            "Clicked",
            "Clicking",
            args.get("id").map(|v| format!("element {v}")).unwrap_or_default(),
            Kind::Browser,
        ),
        "browser_type" => t("Typed", "Typing", format!("\"{}\"", arg(args, &["text"])), Kind::Browser),
        "browser_press" => t("Pressed", "Pressing", arg(args, &["key"]), Kind::Browser),
        "browser_scroll" => t("Scrolled", "Scrolling", arg(args, &["direction"]), Kind::Browser),
        "browser_back" => t("Went back", "Going back", String::new(), Kind::Browser),
        "browser_switch_tab" => t(
            "Switched tab",
            "Switching tab",
            args.get("tab").map(|v| v.to_string()).unwrap_or_default(),
            Kind::Browser,
        ),
        "delegate_task" | "spawn_agent" | "Task" => {
            let who = arg(args, &["name", "agent"]);
            let task = arg(args, &["task", "prompt", "description"]);
            let target = match (who.is_empty(), task.is_empty()) {
                (false, false) => format!("{who}: {task}"),
                (false, true) => who,
                _ => task,
            };
            t("Delegated", "Delegating", target, Kind::Agent)
        }
        "use_skill" => t("Used skill", "Using skill", arg(args, &["name", "skill"]), Kind::Other),
        other => {
            let detail = arg(args, &["path", "query", "url", "name", "command"]);
            let label = clean(other);
            let target = if detail.is_empty() { label } else { format!("{label} {detail}") };
            t("Called", "Calling", target, Kind::Other)
        }
    }
}

fn header(mark: &str, mark_style: Style, info: &ToolInfo, verb: &str, width: usize) -> Line {
    let mut line = Line::styled(format!("{mark} "), mark_style);
    line.push(verb, s_bold());
    if !info.target.is_empty() {
        let target_style = match info.kind {
            Kind::Command | Kind::Git => s_soft(),
            _ => Style::new(),
        };
        line.push(" ", Style::new());
        line.push(info.target.clone(), target_style);
    }
    line.truncate(width)
}

/// A tool call that is still running: one line with a spinner, and the last lines of
/// its output while it streams.
pub fn running_tool(name: &str, args: &Value, since: Duration, tail: &[String], tick: usize, width: usize) -> Vec<Line> {
    let info = describe(name, args);
    let meta = if since.as_secs() >= 1 { format!("  {}", elapsed(since)) } else { String::new() };
    let mut head = header(spinner(tick), s_accent(), &info, &info.active, width.saturating_sub(meta.len() + 1));
    head.push(meta, s_muted());
    let mut out = vec![head];
    for line in tail.iter().rev().take(3).rev() {
        out.push(Line::styled("  │ ", s_faint()).with(truncate_str(line, width.saturating_sub(6)), s_muted()));
    }
    out
}

/// A tool call that finished.
pub struct ToolDone<'a> {
    pub name: &'a str,
    pub args: &'a Value,
    pub ok: bool,
    pub summary: &'a str,
    /// Lines the tool streamed while it ran (command output).
    pub output: &'a [String],
    pub diff: Option<&'a str>,
    pub took: Duration,
}

pub fn tool_cell(t: &ToolDone<'_>, width: usize) -> Vec<Line> {
    let info = describe(t.name, t.args);
    let (mark, mark_style) = if t.ok { ("✓", s_green()) } else { ("✗", s_red()) };
    let summary = clean(t.summary);
    let mut meta: Vec<String> = Vec::new();
    let mut body: Vec<Line> = Vec::new();
    let mut counts: Option<(usize, usize)> = None;
    let summary_lines: Vec<&str> = summary.lines().collect();
    match info.kind {
        Kind::Edit | Kind::Delete if t.ok => {
            if let Some(diff) = t.diff {
                counts = Some(diff_counts(diff));
                body = diff_lines(diff, width, 14);
            }
        }
        Kind::Command | Kind::Git if t.name != "git_commit" || !t.ok => {
            let mut lines: Vec<String> = t.output.iter().map(|l| clean(l)).collect();
            let mut exit = None;
            if lines.is_empty() {
                let mut rest = summary_lines.as_slice();
                if let Some(first) = rest.first() {
                    if let Some(code) = first.strip_prefix("exit ") {
                        exit = code.trim().parse::<i32>().ok();
                        rest = &rest[1..];
                    }
                }
                lines = rest.iter().map(|l| l.to_string()).collect();
            } else if let Some(first) = summary_lines.first() {
                exit = first.strip_prefix("exit ").and_then(|c| c.trim().parse::<i32>().ok());
            }
            if let Some(code) = exit.filter(|c| *c != 0) {
                meta.push(format!("exit {code}"));
            }
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            while lines.first().is_some_and(|l| l.trim().is_empty()) {
                lines.remove(0);
            }
            body = output_tail(&lines, if t.ok { 4 } else { 10 }, t.ok, width);
        }
        Kind::Read if t.ok => {
            let n = summary_lines.len();
            if n > 1 {
                meta.push(plural(n, "line", "lines"));
            }
        }
        Kind::Search | Kind::List if t.ok => {
            let n = summary_lines.iter().filter(|l| !l.trim().is_empty()).count();
            let empty = n == 0 || summary.trim().starts_with("no ");
            meta.push(if empty {
                "nothing found".into()
            } else if info.kind == Kind::List {
                plural(n, "entry", "entries")
            } else {
                plural(n, "match", "matches")
            });
        }
        _ if !t.ok => {
            let lines: Vec<String> = summary_lines.iter().map(|l| l.to_string()).collect();
            body = output_tail(&lines, 6, false, width);
        }
        _ => {
            if let Some(first) = summary_lines.iter().find(|l| !l.trim().is_empty()) {
                if info.kind != Kind::Git {
                    body.push(Line::styled("  └ ", s_faint()).with(truncate_str(first.trim(), width.saturating_sub(6)), s_muted()));
                }
            }
        }
    }
    if t.took.as_millis() >= 1000 {
        meta.push(took(t.took));
    }
    let mut tail = Line::new();
    if let Some((adds, dels)) = counts {
        tail.push(format!("  +{adds}"), s_green());
        tail.push(format!(" −{dels}"), s_red());
    }
    if !meta.is_empty() {
        tail.push(format!("  {}", meta.join(" · ")), s_muted());
    }
    let mut head = header(mark, mark_style, &info, &info.done, width.saturating_sub(tail.width() + 1));
    head.append(tail);
    let mut out = vec![head];
    out.extend(body);
    out
}

fn output_tail(lines: &[String], max: usize, ok: bool, width: usize) -> Vec<Line> {
    let mut out = Vec::new();
    if lines.is_empty() {
        return out;
    }
    let text = if ok { s_muted() } else { Style::new().fg(style::DEL_FG).muted() };
    let hidden = lines.len().saturating_sub(max);
    if hidden > 0 {
        out.push(Line::styled(format!("  │ … {} above · ctrl+o to expand", plural(hidden, "line", "lines")), s_faint()));
    }
    for line in &lines[hidden..] {
        out.push(Line::styled("  │ ", s_faint()).with(truncate_str(line, width.saturating_sub(5)), text));
    }
    out
}

// ------------------------------------------------------------------ diffs

pub fn diff_counts(diff: &str) -> (usize, usize) {
    let mut adds = 0;
    let mut dels = 0;
    for line in diff.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            adds += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            dels += 1;
        }
    }
    (adds, dels)
}

/// The body of a unified diff: line numbers, coloured + and − lines, ⋮ between hunks,
/// cut after `max` lines.
pub fn diff_lines(diff: &str, width: usize, max: usize) -> Vec<Line> {
    let mut out = Vec::new();
    let mut old_no: i64 = 0;
    let mut new_no: i64 = 0;
    let mut shown = 0usize;
    let mut hidden = 0usize;
    let text_w = width.saturating_sub(10).max(10);
    for raw in diff.lines() {
        if raw.starts_with("+++")
            || raw.starts_with("---")
            || raw.starts_with("diff ")
            || raw.starts_with("index ")
            || raw.starts_with("new file")
            || raw.starts_with("deleted file")
            || raw.starts_with("similarity")
            || raw.starts_with("rename ")
            || raw.starts_with("\\ No newline")
        {
            continue;
        }
        if raw.starts_with("@@") {
            let mut parts = raw.split_whitespace().skip(1);
            old_no = parts.next().and_then(|p| p.trim_start_matches('-').split(',').next()?.parse().ok()).unwrap_or(0);
            new_no = parts.next().and_then(|p| p.trim_start_matches('+').split(',').next()?.parse().ok()).unwrap_or(0);
            if shown > 0 && shown < max {
                out.push(Line::styled("       ⋮", s_faint()));
            }
            continue;
        }
        if shown >= max {
            if raw.starts_with('+') || raw.starts_with('-') {
                hidden += 1;
            }
            continue;
        }
        let body = clean(raw.get(1..).unwrap_or(""));
        let (num, sign, style) = if raw.starts_with('+') {
            new_no += 1;
            (new_no - 1, "+", Style::new().fg(ADD_FG).bg(ADD_BG))
        } else if raw.starts_with('-') {
            old_no += 1;
            (old_no - 1, "-", Style::new().fg(DEL_FG).bg(DEL_BG))
        } else {
            old_no += 1;
            new_no += 1;
            (new_no - 1, " ", s_muted())
        };
        shown += 1;
        let mut line = Line::styled(format!("  {num:>4} "), s_faint());
        line.push(format!("{sign}{}", truncate_str(&body, text_w)), style);
        out.push(line);
    }
    if hidden > 0 {
        out.push(Line::styled(format!("       … {} more changed", plural(hidden, "line", "lines")), s_faint()));
    }
    out
}

/// A whole `git diff`: a header per file with its counts, then the hunks.
pub fn full_diff(diff: &str, width: usize) -> Vec<Line> {
    let mut out = Vec::new();
    let mut files: Vec<(String, String)> = Vec::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = rest.split_whitespace().last().map(|p| p.trim_start_matches("b/").to_string()).unwrap_or_default();
            files.push((path, String::new()));
            continue;
        }
        match files.last_mut() {
            Some((_, body)) => {
                body.push_str(line);
                body.push('\n');
            }
            None => files.push((String::new(), format!("{line}\n"))),
        }
    }
    for (path, body) in files {
        let (a, d) = diff_counts(&body);
        if !path.is_empty() {
            let mut head = Line::styled("● ", s_accent());
            head.push(clean(&path), s_bold());
            head.push(format!("  +{a}"), s_green());
            head.push(format!(" −{d}"), s_red());
            out.push(head);
        }
        out.extend(diff_lines(&body, width, 400));
        out.push(Line::new());
    }
    out
}

/// A changed file reported on its own (not attached to a tool line).
pub fn edit_cell(path: &str, diff: &str, width: usize) -> Vec<Line> {
    let (a, d) = diff_counts(diff);
    let mut head = Line::styled("✓ ", s_green());
    head.push("Changed", s_bold());
    head.push(format!(" {}", clean(path)), Style::new());
    head.push(format!("  +{a}"), s_green());
    head.push(format!(" −{d}"), s_red());
    let mut out = vec![head.truncate(width)];
    out.extend(diff_lines(diff, width, 14));
    out
}

// ------------------------------------------------------------------ approvals

pub struct ApprovalView<'a> {
    pub title: &'a str,
    pub detail: &'a str,
    pub destructive: bool,
    pub preview: &'a [Line],
    pub choice: usize,
    /// The "don't ask again" option, when one is offered.
    pub always: Option<&'a str>,
}

/// The options an approval offers, in order.
pub fn approval_options(always: Option<&str>) -> Vec<String> {
    let mut options = vec!["Yes".to_string()];
    if let Some(label) = always {
        options.push(format!("Yes, and don't ask again for {label} this session"));
    }
    options.push("No, and tell Serika what to do differently".to_string());
    options
}

pub fn approval(v: &ApprovalView<'_>, width: usize) -> Vec<Line> {
    let edge = if v.destructive { s_red() } else { s_amber() };
    let mut out = Vec::new();
    let mut title = Line::styled("╭ ", edge);
    if v.destructive {
        title.push("⚠ ", s_red());
    }
    title.push(format!("Allow Serika to {}?", clean(v.title)), s_bold());
    if v.destructive {
        title.push("  this cannot be undone easily", s_red());
    }
    out.push(title.truncate(width));
    let bar = Line::styled("│   ", edge);
    let detail = clean(v.detail);
    let detail_lines: Vec<&str> = detail.lines().collect();
    for line in detail_lines.iter().take(8) {
        out.extend(hard_wrap(&Line::styled(*line, s_soft()), width.saturating_sub(1), &bar, &bar).into_iter().take(3));
    }
    if detail_lines.len() > 8 {
        out.push(bar.clone().with(format!("… {} more", plural(detail_lines.len() - 8, "line", "lines")), s_muted()));
    }
    for line in v.preview {
        let mut row = Line::styled("│ ", edge);
        row.append(line.clone());
        out.push(row.truncate(width.saturating_sub(1)));
    }
    out.push(Line::styled("│", edge));
    for (i, option) in approval_options(v.always).iter().enumerate() {
        let selected = i == v.choice;
        let mut row = Line::styled("│ ", edge);
        if selected {
            row.push("› ", s_accent().bold());
            row.push(format!("{}. {option}", i + 1), s_accent().bold());
        } else {
            row.push(format!("  {}. {option}", i + 1), Style::new());
        }
        out.push(row.truncate(width.saturating_sub(1)));
    }
    let keys = if v.always.is_some() { "y yes · a always · n or esc no · ↑↓ enter" } else { "y yes · n or esc no · ↑↓ enter" };
    out.push(Line::styled("╰ ", edge).with(keys, s_muted()));
    out
}

/// What an edit is about to change, shown inside the approval before it happens.
pub fn edit_preview(project: &std::path::Path, name: &str, args: &Value, width: usize) -> Vec<Line> {
    let path = arg(args, &["path", "file_path"]);
    let s = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let diff = match name {
        "write_file" => {
            let old = serika_runtime::workspace::resolve_inside(project, &path)
                .ok()
                .and_then(|full| std::fs::read_to_string(full).ok())
                .unwrap_or_default();
            serika_runtime::diffutil::unified_diff(&path, &old, s("content"))
        }
        "replace_in_file" => serika_runtime::diffutil::unified_diff(&path, s("search"), s("replace")),
        "apply_patch" => s("patch").to_string(),
        _ => return Vec::new(),
    };
    let lines = diff_lines(&diff, width.saturating_sub(2), 10);
    // A search/replace snippet has no meaningful line numbers.
    if name == "replace_in_file" {
        return lines
            .into_iter()
            .map(|l| {
                let mut spans = l.spans;
                if let Some(first) = spans.first_mut() {
                    if first.text.trim().chars().all(|c| c.is_ascii_digit()) && !first.text.trim().is_empty() {
                        first.text = "  ".into();
                    }
                }
                Line::from_spans(spans)
            })
            .collect();
    }
    lines
}

// ------------------------------------------------------------------ help

pub fn help(width: usize) -> Vec<Line> {
    let mut out = vec![Line::styled("Commands", s_bold())];
    for c in crate::complete::COMMANDS {
        let left = if c.args.is_empty() { c.name.to_string() } else { format!("{} {}", c.name, c.args) };
        let mut line = Line::styled(format!("  {left:<26}"), s_soft());
        line.push(c.help, s_muted());
        out.push(line.truncate(width));
    }
    out.push(Line::new());
    out.push(Line::styled("Keys", s_bold()));
    for (key, help) in [
        ("Enter", "send · while Serika works, queue it for after the reply"),
        ("Shift+Enter · Alt+Enter · Ctrl+J", "new line (or end the line with \\)"),
        ("Tab", "complete a /command or @file"),
        ("↑ ↓", "move between lines, then through your history"),
        ("Ctrl+← → · Alt+B F", "jump by word"),
        ("Ctrl+W · Alt+Backspace", "delete the word before the cursor"),
        ("Ctrl+U · Ctrl+K · Ctrl+Y", "cut to line start · cut to line end · paste it back"),
        ("Ctrl+Z", "undo an edit"),
        ("Esc", "interrupt the reply · close a menu · twice to clear the input"),
        ("Ctrl+C", "clear the input · interrupt · twice to quit"),
        ("Shift+Tab", "cycle permissions"),
        ("Ctrl+P", "switch model"),
        ("Ctrl+O", "full output of the last tools"),
        ("Ctrl+L", "redraw the screen"),
        ("Ctrl+D", "quit on an empty prompt"),
        ("!command", "run a shell command; its output goes with your next message"),
        ("@path", "attach a project file to your message"),
    ] {
        let mut line = Line::styled(format!("  {key:<34}"), s_soft());
        line.push(help, s_muted());
        out.push(line.truncate(width));
    }
    out.push(Line::new());
    out
}

/// "session 4% · week 12% used" from Serika's usage answer; the plan name otherwise.
pub fn usage_brief(usage: &serika_runtime::UsageSnapshot) -> String {
    let Some(plan) = &usage.plan else { return String::new() };
    let pct = |w: &Option<serika_runtime::model::UsageWindow>| {
        w.as_ref().and_then(|w| match (w.used, w.limit) {
            (Some(used), Some(limit)) if limit > 0 => Some(used as f64 * 100.0 / limit as f64),
            _ => None,
        })
    };
    match (pct(&plan.session), pct(&plan.weekly)) {
        (Some(s), Some(w)) => format!("session {} · week {} used", pct_text(s), pct_text(w)),
        (None, Some(w)) => format!("week {} used", pct_text(w)),
        (Some(s), None) => format!("session {} used", pct_text(s)),
        (None, None) => plan.tier.as_ref().and_then(|t| t.name.clone()).unwrap_or_default(),
    }
}

/// Small shares keep a decimal so 0.4% does not read as 0%.
pub fn pct_text(pct: f64) -> String {
    if pct > 0.0 && pct < 10.0 {
        format!("{pct:.1}%")
    } else {
        format!("{pct:.0}%")
    }
}

/// `████░░░░` for a fraction from 0 to 1.
pub fn bar(fraction: f64, width: usize) -> Line {
    let fraction = fraction.clamp(0.0, 1.0);
    let mut filled = (fraction * width as f64).round() as usize;
    if fraction > 0.0 {
        filled = filled.max(1);
    }
    let color = if fraction >= 1.0 {
        s_red()
    } else if fraction >= 0.8 {
        s_amber()
    } else {
        s_soft()
    };
    Line::styled("█".repeat(filled.min(width)), color).with("░".repeat(width - filled.min(width)), s_faint())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.plain()).collect()
    }

    #[test]
    fn tools_read_as_actions() {
        let i = describe("run_command", &json!({"command": "cargo test"}));
        assert_eq!((i.done.as_str(), i.active.as_str(), i.target.as_str()), ("Ran", "Running", "cargo test"));
        assert_eq!(describe("read_file", &json!({"path": "src/a.rs"})).target, "src/a.rs");
        assert_eq!(describe("Read", &json!({"file_path": "b.rs"})).target, "b.rs");
        assert_eq!(describe("search_text", &json!({"query": "fn main", "path": "src"})).target, "\"fn main\" in src");
        assert_eq!(describe("run_command", &json!({"command": "a\nb\nc"})).target, "a (+2 lines)");
        assert_eq!(describe("apply_patch", &json!({"patch": "--- a/x\n+++ b/src/x.rs\n"})).target, "src/x.rs");
        assert_eq!(describe("mcp_tool", &json!({})).done, "Called");
    }

    #[test]
    fn finished_command_shows_a_short_tail() {
        let output: Vec<String> = (1..=7).map(|i| format!("line {i}")).collect();
        let lines = tool_cell(
            &ToolDone {
                name: "run_command",
                args: &json!({"command": "make"}),
                ok: false,
                summary: "exit 2\n",
                output: &output,
                diff: None,
                took: Duration::from_millis(2300),
            },
            80,
        );
        let text = plain(&lines);
        assert_eq!(text[0], "✗ Ran make  exit 2 · 2.3s");
        assert_eq!(text[1], "  │ line 1");
        assert_eq!(text.len(), 8);

        let output: Vec<String> = (1..=9).map(|i| format!("ok {i}")).collect();
        let lines = tool_cell(
            &ToolDone { name: "run_command", args: &json!({"command": "ls"}), ok: true, summary: "exit 0", output: &output, diff: None, took: Duration::ZERO },
            80,
        );
        let text = plain(&lines);
        assert_eq!(text[0], "✓ Ran ls");
        assert!(text[1].contains("5 lines above"));
        assert_eq!(text.last().unwrap(), "  │ ok 9");
    }

    #[test]
    fn edits_show_counts_and_a_compact_diff() {
        let diff = "--- a/x.rs\n+++ b/x.rs\n@@ -1,3 +1,3 @@\n keep\n-old\n+new\n";
        let lines = tool_cell(
            &ToolDone { name: "replace_in_file", args: &json!({"path": "x.rs"}), ok: true, summary: "updated x.rs", output: &[], diff: Some(diff), took: Duration::ZERO },
            80,
        );
        let text = plain(&lines);
        assert_eq!(text[0], "✓ Edited x.rs  +1 −1");
        assert_eq!(text[1], "     1  keep");
        assert_eq!(text[2], "     2 -old");
        assert_eq!(text[3], "     2 +new");
        assert_eq!(lines[3].spans[1].style.bg, Some(ADD_BG));
    }

    #[test]
    fn reads_and_searches_count_results() {
        let lines = tool_cell(
            &ToolDone { name: "read_file", args: &json!({"path": "a.rs"}), ok: true, summary: "1\n2\n3", output: &[], diff: None, took: Duration::ZERO },
            80,
        );
        assert_eq!(plain(&lines), vec!["✓ Read a.rs  3 lines"]);
        let lines = tool_cell(
            &ToolDone { name: "search_text", args: &json!({"query": "x"}), ok: true, summary: "no matches", output: &[], diff: None, took: Duration::ZERO },
            80,
        );
        assert_eq!(plain(&lines), vec!["✓ Searched \"x\"  nothing found"]);
    }

    #[test]
    fn running_tool_line_has_spinner_and_tail() {
        let lines = running_tool("run_command", &json!({"command": "cargo build"}), Duration::from_secs(3), &["Compiling a".into(), "Compiling b".into()], 0, 80);
        let text = plain(&lines);
        assert_eq!(text[0], "⠋ Running cargo build  3s");
        assert_eq!(text[2], "  │ Compiling b");
    }

    #[test]
    fn approval_lists_options_with_selection() {
        let lines = approval(
            &ApprovalView { title: "run a command", detail: "rm -rf build", destructive: false, preview: &[], choice: 1, always: Some("`rm` commands") },
            80,
        );
        let text = plain(&lines);
        assert_eq!(text[0], "╭ Allow Serika to run a command?");
        assert_eq!(text[1], "│   rm -rf build");
        assert!(text.iter().any(|l| l == "│ › 2. Yes, and don't ask again for `rm` commands this session"));
        assert!(text.iter().any(|l| l.starts_with("│   3. No")));
        let lines = approval(&ApprovalView { title: "delete a file", detail: "a", destructive: true, preview: &[], choice: 0, always: None }, 80);
        assert!(plain(&lines).iter().all(|l| !l.contains("always")));
    }

    #[test]
    fn welcome_fits_the_width() {
        let w = Welcome {
            version: "1.0.0".into(),
            account: "alex on Serika".into(),
            model: "Model".into(),
            provider: "Serika Cloud".into(),
            folder: "~/code/app".into(),
            branch: Some("main".into()),
            permission: "Supervised".into(),
            session: None,
        };
        for width in [30, 60, 120] {
            for line in welcome(&w, width, TIPS[0]) {
                assert!(line.width() < width, "{width}: {}", line.plain());
            }
        }
        let text = plain(&welcome(&w, 80, TIPS[0]));
        assert!(text[1].contains("Serika Code  v1.0.0"));
        assert!(text.iter().any(|l| l.contains("~/code/app  ⎇ main")));
    }

    #[test]
    fn full_diff_groups_by_file() {
        let diff = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\ndiff --git a/b.rs b/b.rs\n@@ -3,0 +4 @@\n+z\n";
        let text = plain(&full_diff(diff, 80));
        assert_eq!(text[0], "● a.rs  +1 −1");
        assert!(text.iter().any(|l| l == "● b.rs  +1 −0"));
        assert!(text.iter().any(|l| l == "     4 +z"));
    }
}
