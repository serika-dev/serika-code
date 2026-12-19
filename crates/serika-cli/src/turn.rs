//! One agent turn as the user sees it.
//!
//! `TurnView` takes the runtime's `AgentEvent`s and answers two questions: which lines
//! are final now (they go to scrollback, once), and what the live area under them shows
//! (the reply block still being written, running tools, the thinking line, the spinner).
//! It never touches the terminal, so the whole turn can be driven in tests.

use std::time::{Duration, Instant};

use serde_json::Value;
use serika_runtime::AgentEvent;

use crate::markdown::MdStream;
use crate::render::{self, elapsed, plural, spinner};
use crate::style::{clean, s_accent, s_amber, s_bold, s_faint, s_muted, s_red, s_soft, truncate_str, Line, Style};

struct Thinking {
    since: Instant,
    text: String,
}

struct Running {
    id: String,
    name: String,
    args: Value,
    started: Instant,
    output: Vec<String>,
    partial: String,
    diff: Option<String>,
}

struct Agent {
    id: String,
    name: String,
    activity: String,
}

pub struct TurnView {
    width: usize,
    started: Instant,
    hint: &'static str,
    md: MdStream,
    /// Lines of the current assistant message already committed (the first gets a bullet).
    msg_lines: usize,
    streamed: bool,
    thinking: Option<Thinking>,
    tools: Vec<Running>,
    agents: Vec<Agent>,
    status: String,
    /// Everything the assistant said this turn, for /copy and /compact.
    pub reply: String,
    pub tools_run: usize,
    pub tools_failed: usize,
    pub files: Vec<String>,
    pub usage: Option<String>,
    pub session_id: Option<String>,
    pub failed: Option<String>,
    pub cancelled: bool,
    /// Full output of the tools that ran, for Ctrl+O.
    pub expandable: Vec<(String, Vec<String>)>,
}

const MAX_KEPT_OUTPUT: usize = 2000;

impl TurnView {
    pub fn new(width: usize, hint: &'static str) -> Self {
        Self {
            width,
            started: Instant::now(),
            hint,
            md: MdStream::new(width.saturating_sub(2)),
            msg_lines: 0,
            streamed: false,
            thinking: None,
            tools: Vec::new(),
            agents: Vec::new(),
            status: "Working".into(),
            reply: String::new(),
            tools_run: 0,
            tools_failed: 0,
            files: Vec::new(),
            usage: None,
            session_id: None,
            failed: None,
            cancelled: false,
            expandable: Vec::new(),
        }
    }

    pub fn set_width(&mut self, width: usize) {
        self.width = width;
        self.md.set_width(width.saturating_sub(2));
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }


    /// The pending approval belongs to this tool call, when it is still running.
    pub fn last_tool(&self) -> Option<(&str, &Value)> {
        self.tools.last().map(|t| (t.name.as_str(), &t.args))
    }

    /// Indent reply lines under a bullet that marks the message's first line. `count` is
    /// how many lines of this message are already out; the new count comes back.
    fn decorate(lines: Vec<Line>, mut count: usize) -> (Vec<Line>, usize) {
        let out = lines
            .into_iter()
            .map(|line| {
                let mut out = if count == 0 && !line.is_blank() {
                    Line::styled("● ", s_accent())
                } else {
                    Line::raw("  ")
                };
                if count > 0 || !line.is_blank() {
                    count += 1;
                }
                out.append(line);
                out
            })
            .collect();
        (out, count)
    }

    fn message_lines(&mut self, lines: Vec<Line>) -> Vec<Line> {
        if lines.is_empty() {
            return lines;
        }
        let (out, count) = Self::decorate(lines, self.msg_lines);
        self.msg_lines = count;
        out
    }

    fn end_thinking(&mut self) -> Vec<Line> {
        let Some(t) = self.thinking.take() else { return Vec::new() };
        let took = t.since.elapsed();
        let text = clean(t.text.trim());
        if !text.is_empty() {
            self.expandable.push(("Thinking".into(), text.lines().map(str::to_string).collect()));
        }
        if took < Duration::from_secs(1) {
            return Vec::new();
        }
        vec![Line::styled(format!("✻ Thought for {}", elapsed(took)), s_muted().italic())]
    }

    fn finish_message(&mut self) -> Vec<Line> {
        let lines = self.md.finish();
        let out = self.message_lines(lines);
        let mut out = out;
        if self.msg_lines > 0 {
            out.push(Line::new());
        }
        self.md = MdStream::new(self.width.saturating_sub(2));
        self.msg_lines = 0;
        self.streamed = false;
        out
    }

    /// Feed one event. Returns the lines that are now final.
    pub fn handle(&mut self, event: AgentEvent) -> Vec<Line> {
        let mut out = Vec::new();
        match event {
            AgentEvent::Started { session_id } => self.session_id = Some(session_id),
            AgentEvent::Status(text) => {
                let text = clean(text.trim());
                if let Some(first) = text.lines().next().filter(|l| !l.trim().is_empty()) {
                    let mut chars = first.chars();
                    self.status = match chars.next() {
                        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                        None => String::new(),
                    };
                }
            }
            AgentEvent::ReasoningChunk { text } => match &mut self.thinking {
                Some(t) => t.text.push_str(&text),
                None => self.thinking = Some(Thinking { since: Instant::now(), text }),
            },
            AgentEvent::MessageChunk { text } => {
                out.extend(self.end_thinking());
                self.streamed = true;
                let lines = self.md.push(&text);
                out.extend(self.message_lines(lines));
            }
            AgentEvent::RoundReset => {
                self.md = MdStream::new(self.width.saturating_sub(2));
                self.thinking = None;
                self.streamed = false;
                if self.msg_lines > 0 {
                    out.push(Line::styled("↻ The reply broke off; asking again", s_muted()));
                }
                self.msg_lines = 0;
            }
            AgentEvent::MessageCompleted { text } => {
                out.extend(self.end_thinking());
                if !self.streamed && !text.trim().is_empty() {
                    let lines = self.md.push(&text);
                    out.extend(self.message_lines(lines));
                }
                out.extend(self.finish_message());
                if !text.trim().is_empty() {
                    if !self.reply.is_empty() {
                        self.reply.push_str("\n\n");
                    }
                    self.reply.push_str(text.trim());
                }
            }
            AgentEvent::ToolRequested { id, name, arguments } => {
                out.extend(self.end_thinking());
                out.extend(self.finish_message());
                let args = serde_json::from_str(&arguments).unwrap_or(Value::Null);
                self.tools.push(Running {
                    id,
                    name,
                    args,
                    started: Instant::now(),
                    output: Vec::new(),
                    partial: String::new(),
                    diff: None,
                });
            }
            AgentEvent::ToolStarted { id, .. } => {
                if let Some(t) = self.tools.iter_mut().find(|t| t.id == id) {
                    t.started = Instant::now();
                }
            }
            AgentEvent::ToolOutput { id, stream } => {
                if let Some(t) = self.tools.iter_mut().find(|t| t.id == id) {
                    t.partial.push_str(&clean(&stream.replace("\r\n", "\n")));
                    while let Some(i) = t.partial.find('\n') {
                        let line = t.partial[..i].to_string();
                        t.partial.replace_range(..=i, "");
                        t.output.push(line);
                    }
                    if t.output.len() > MAX_KEPT_OUTPUT {
                        let drop = t.output.len() - MAX_KEPT_OUTPUT;
                        t.output.drain(..drop);
                    }
                }
            }
            AgentEvent::ToolFinished { id, name, ok, summary } => {
                out.extend(self.finish_message());
                let index = self.tools.iter().position(|t| t.id == id);
                let mut tool = match index {
                    Some(i) => self.tools.remove(i),
                    None => Running {
                        id,
                        name: name.clone(),
                        args: Value::Null,
                        started: Instant::now(),
                        output: Vec::new(),
                        partial: String::new(),
                        diff: None,
                    },
                };
                if !tool.partial.is_empty() {
                    let rest = std::mem::take(&mut tool.partial);
                    tool.output.push(rest);
                }
                self.tools_run += 1;
                if !ok {
                    self.tools_failed += 1;
                }
                let cell = render::tool_cell(
                    &render::ToolDone {
                        name: &tool.name,
                        args: &tool.args,
                        ok,
                        summary: &summary,
                        output: &tool.output,
                        diff: tool.diff.as_deref(),
                        took: tool.started.elapsed(),
                    },
                    self.width,
                );
                let full: Vec<String> = if tool.output.is_empty() {
                    clean(&summary).lines().map(str::to_string).collect()
                } else {
                    tool.output.clone()
                };
                if !full.is_empty() {
                    self.expandable.push((cell[0].plain(), full));
                }
                out.extend(cell);
            }
            AgentEvent::FileChanged(diff) => {
                if !self.files.contains(&diff.path) {
                    self.files.push(diff.path.clone());
                }
                let target = self.tools.iter_mut().rev().find(|t| {
                    let p = render::describe(&t.name, &t.args).target;
                    t.diff.is_none() && (p == diff.path || p.replace('\\', "/") == diff.path.replace('\\', "/"))
                });
                match target {
                    Some(t) => t.diff = Some(diff.diff),
                    None => {
                        out.extend(self.finish_message());
                        out.extend(render::edit_cell(&diff.path, &diff.diff, self.width));
                    }
                }
            }
            AgentEvent::UsageUpdated(usage) => {
                let brief = render::usage_brief(&usage);
                if !brief.is_empty() {
                    self.usage = Some(brief);
                }
            }
            AgentEvent::Browser { frame } => self.status = format!("Browsing {}", clean(&frame.url)),
            AgentEvent::Subagent { id, name, status, activity, tools, summary, .. } => match status.as_str() {
                "running" => match self.agents.iter_mut().find(|a| a.id == id) {
                    Some(a) => a.activity = clean(&activity),
                    None => self.agents.push(Agent { id, name: clean(&name), activity: clean(&activity) }),
                },
                done => {
                    self.agents.retain(|a| a.id != id);
                    out.extend(self.finish_message());
                    let (mark, style) = match done {
                        "done" => ("✓", crate::style::s_green()),
                        "cancelled" => ("■", s_amber()),
                        _ => ("✗", s_red()),
                    };
                    let mut line = Line::styled(format!("{mark} "), style);
                    line.push("Sub-agent ", s_bold());
                    line.push(clean(&name), s_soft());
                    line.push(format!("  {done} · {}", plural(tools, "tool", "tools")), s_muted());
                    out.push(line.truncate(self.width));
                    if let Some(first) = clean(&summary).lines().find(|l| !l.trim().is_empty()) {
                        out.push(Line::styled("  └ ", s_faint()).with(truncate_str(first.trim(), self.width.saturating_sub(6)), s_muted()));
                    }
                }
            },
            AgentEvent::Handoff { from, to, messages } => {
                out.extend(self.finish_message());
                let from = if from.is_empty() { "the previous model".to_string() } else { pretty_model(&from) };
                let label = format!(
                    " ⇄ {from} → {} · {} handed over ",
                    pretty_model(&to),
                    plural(messages, "earlier message", "earlier messages")
                );
                let side = self.width.saturating_sub(crate::style::str_width(&label) + 2) / 2;
                let rule = "╌".repeat(side.clamp(2, 30));
                out.push(Line::styled(rule.clone(), s_faint()).with(label, s_soft()).with(rule, s_faint()));
            }
            AgentEvent::ProviderUsage { usage, .. } => {
                if let Some(message) = usage.message {
                    self.status = clean(&message);
                }
            }
            AgentEvent::Failed { message } => {
                out.extend(self.end_thinking());
                out.extend(self.finish_message());
                let red = Style::new().fg(crate::style::RED);
                for (i, text) in clean(message.trim()).lines().enumerate() {
                    let lead = if i == 0 { Line::styled("✗ ", red) } else { Line::raw("  ") };
                    out.extend(crate::style::wrap(&Line::styled(text, red), self.width, &lead, &Line::raw("  ")));
                }
                self.failed = Some(message);
            }
            AgentEvent::Cancelled => self.cancelled = true,
            AgentEvent::Completed { summary } => {
                if self.reply.is_empty() && !summary.trim().is_empty() {
                    self.reply = summary.trim().to_string();
                }
            }
            _ => {}
        }
        out
    }

    /// The turn is over: whatever is still open is final.
    pub fn finish(&mut self) -> Vec<Line> {
        let mut out = self.end_thinking();
        out.extend(self.finish_message());
        for tool in std::mem::take(&mut self.tools) {
            let info = render::describe(&tool.name, &tool.args);
            let mut line = Line::styled("■ ", s_amber());
            line.push(info.done.clone(), s_bold());
            if !info.target.is_empty() {
                line.push(format!(" {}", info.target), Style::new());
            }
            line.push("  interrupted", s_muted());
            out.push(line.truncate(self.width));
        }
        if self.cancelled {
            let mut line = Line::styled("■ ", s_amber());
            line.push("Interrupted", s_bold());
            line.push(" · tell Serika what to do differently", s_muted());
            out.push(line);
            out.push(Line::new());
        } else if self.failed.is_none() && (self.tools_run > 0 || self.elapsed() >= Duration::from_secs(3)) {
            let mut parts = vec![format!("Done in {}", render::took(self.elapsed()))];
            if self.tools_run > 0 {
                let failed = if self.tools_failed > 0 { format!(" ({} failed)", self.tools_failed) } else { String::new() };
                parts.push(format!("{}{failed}", plural(self.tools_run, "tool", "tools")));
            }
            if !self.files.is_empty() {
                parts.push(format!("{} changed", plural(self.files.len(), "file", "files")));
            }
            if let Some(usage) = &self.usage {
                parts.push(usage.clone());
            }
            out.push(Line::styled(format!("  {}", parts.join(" · ")), s_faint()).truncate(self.width));
            out.push(Line::new());
        } else if self.failed.is_some() {
            out.push(Line::new());
        }
        out
    }

    /// The live area. `max_reply` caps the rows of the reply block still being written
    /// (its tail is shown; all of it is printed once the block is done).
    pub fn live(&self, tick: usize, max_reply: usize) -> Vec<Line> {
        let mut lines = Vec::new();
        let md = self.md.live();
        if !md.is_empty() {
            let (mut md, _) = Self::decorate(md, self.msg_lines);
            if md.len() > max_reply {
                md.drain(..md.len() - max_reply);
            }
            lines.extend(md);
        }
        for tool in &self.tools {
            let mut tail: Vec<String> = tool.output.iter().rev().take(3).rev().cloned().collect();
            if !tool.partial.trim().is_empty() {
                tail.push(tool.partial.clone());
            }
            lines.extend(render::running_tool(&tool.name, &tool.args, tool.started.elapsed(), &tail, tick, self.width));
        }
        for agent in &self.agents {
            let mut line = Line::styled(format!("{} ", spinner(tick)), s_accent());
            line.push("Sub-agent ", s_bold());
            line.push(agent.name.clone(), s_soft());
            if !agent.activity.is_empty() {
                line.push(format!("  {}", agent.activity), s_muted());
            }
            lines.push(line.truncate(self.width));
        }
        if self.tools.is_empty() {
            let (label, snippet) = match &self.thinking {
                Some(t) => {
                    let last = t.text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
                    ("Thinking".to_string(), clean(&last))
                }
                None => (self.status.clone(), String::new()),
            };
            let mut line = Line::styled(format!("{} ", spinner(tick)), s_accent());
            line.push(format!("{label}…"), s_soft().bold());
            line.push(format!(" ({} · {})", elapsed(self.elapsed()), self.hint), s_muted());
            if !snippet.is_empty() {
                let room = self.width.saturating_sub(line.width() + 4);
                if room > 10 {
                    line.push(format!("  {}", truncate_str(&snippet, room)), s_faint().italic());
                }
            }
            lines.push(line.truncate(self.width));
        }
        lines
    }
}

/// A readable name for a model id when no catalog name is at hand.
pub fn pretty_model(id: &str) -> String {
    if let Some(rest) = id.strip_prefix("claude-code/") {
        return format!("Claude Code {rest}");
    }
    if let Some(rest) = id.strip_prefix("codex/") {
        return format!("Codex {rest}");
    }
    if let Some(rest) = id.strip_prefix("antigravity/") {
        return format!("Antigravity {rest}");
    }
    id.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serika_runtime::FileDiff;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.plain().trim_end().to_string()).collect()
    }

    fn chunk(text: &str) -> AgentEvent {
        AgentEvent::MessageChunk { text: text.into() }
    }

    #[test]
    fn streams_a_reply_with_a_bullet_and_commits_blocks() {
        let mut v = TurnView::new(60, "esc to interrupt");
        assert!(v.handle(chunk("Hello **there**")).is_empty());
        let live = plain(&v.live(0, 10));
        assert_eq!(live[0], "● Hello there");
        assert!(live[1].contains("Working…"));
        let out = v.handle(chunk(".\n\nNext"));
        assert_eq!(plain(&out), vec!["● Hello there."]);
        let out = v.handle(AgentEvent::MessageCompleted { text: "Hello **there**.\n\nNext".into() });
        assert_eq!(plain(&out), vec!["", "  Next", ""]);
        assert_eq!(v.reply, "Hello **there**.\n\nNext");
    }

    #[test]
    fn tools_run_live_then_commit_with_their_diff() {
        let mut v = TurnView::new(80, "esc to interrupt");
        v.handle(AgentEvent::ToolRequested {
            id: "1".into(),
            name: "replace_in_file".into(),
            arguments: r#"{"path":"src/a.rs","search":"a","replace":"b"}"#.into(),
        });
        let live = plain(&v.live(1, 10));
        assert_eq!(live, vec!["⠙ Editing src/a.rs"]);
        let out = v.handle(AgentEvent::FileChanged(FileDiff { path: "src/a.rs".into(), diff: "@@ -1 +1 @@\n-a\n+b\n".into() }));
        assert!(out.is_empty());
        let out = v.handle(AgentEvent::ToolFinished { id: "1".into(), name: "replace_in_file".into(), ok: true, summary: "updated".into() });
        let text = plain(&out);
        assert_eq!(text[0], "✓ Edited src/a.rs  +1 −1");
        assert_eq!(text[2], "     1 +b");
        assert_eq!(v.files, vec!["src/a.rs".to_string()]);

        v.handle(AgentEvent::ToolRequested { id: "2".into(), name: "run_command".into(), arguments: r#"{"command":"cargo test"}"#.into() });
        v.handle(AgentEvent::ToolOutput { id: "2".into(), stream: "running 3 tests\n\x1b[32mok\x1b[0m\n".into() });
        let live = plain(&v.live(0, 10));
        assert_eq!(live[0], "⠋ Running cargo test");
        assert_eq!(live[2], "  │ ok");
        let out = v.handle(AgentEvent::ToolFinished { id: "2".into(), name: "run_command".into(), ok: true, summary: "exit 0\nrunning 3 tests\nok".into() });
        assert_eq!(plain(&out)[0], "✓ Ran cargo test");
        assert_eq!(v.tools_run, 2);
        assert_eq!(v.expandable.last().unwrap().1, vec!["running 3 tests".to_string(), "ok".to_string()]);
    }

    #[test]
    fn thinking_is_one_live_line_not_the_whole_text() {
        let mut v = TurnView::new(80, "esc to interrupt");
        v.handle(AgentEvent::ReasoningChunk { text: "first idea\nsecond idea".into() });
        let live = plain(&v.live(0, 10));
        assert_eq!(live.len(), 1);
        assert!(live[0].starts_with("⠋ Thinking… (0s · esc to interrupt)"));
        assert!(live[0].ends_with("second idea"));
        // Short thinking leaves no line behind.
        let out = v.handle(chunk("Answer\n"));
        assert!(plain(&out).iter().all(|l| !l.contains("Thought")));
    }

    #[test]
    fn failures_and_interruptions_are_shown() {
        let mut v = TurnView::new(80, "esc");
        v.handle(AgentEvent::ToolRequested { id: "1".into(), name: "read_file".into(), arguments: r#"{"path":"x"}"#.into() });
        v.handle(AgentEvent::Cancelled);
        let text = plain(&v.finish());
        assert_eq!(text[0], "■ Read x  interrupted");
        assert!(text[1].starts_with("■ Interrupted"));
        let mut v = TurnView::new(80, "esc");
        let out = v.handle(AgentEvent::Failed { message: "no network".into() });
        assert_eq!(plain(&out), vec!["✗ no network"]);
        assert_eq!(v.failed.as_deref(), Some("no network"));
    }

    #[test]
    fn non_streamed_messages_are_rendered_whole() {
        let mut v = TurnView::new(80, "esc");
        let out = v.handle(AgentEvent::MessageCompleted { text: "# Done\n\n- a\n- b".into() });
        assert_eq!(plain(&out), vec!["● Done", "", "  • a", "  • b", ""]);
    }

    #[test]
    fn round_reset_discards_the_unfinished_block() {
        let mut v = TurnView::new(80, "esc");
        v.handle(chunk("half a sen"));
        let out = v.handle(AgentEvent::RoundReset);
        assert!(out.is_empty());
        assert_eq!(plain(&v.live(0, 10)).len(), 1);
    }
}
