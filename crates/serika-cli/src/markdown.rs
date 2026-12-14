//! Markdown to styled terminal lines, and a streaming front-end for replies that
//! arrive a few tokens at a time.
//!
//! `render` handles a complete document with pulldown-cmark: headings, paragraphs,
//! nested lists and task lists, quotes, tables, rules, links, inline styles, and fenced
//! code with syntax highlighting.
//!
//! `MdStream` splits a growing reply into blocks. A block that cannot change any more
//! (a paragraph followed by a blank line, a finished heading, each line of a code fence)
//! is committed once and goes to scrollback; only the block still being written is drawn
//! live and redrawn as tokens arrive. Nothing already printed is ever printed again.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::highlight;
use crate::style::{self, clean, hard_wrap, s_faint, s_muted, wrap, Line, Span, Style};

fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS
}

/// Render a complete Markdown document at `width` columns.
pub fn render(src: &str, width: usize) -> Vec<Line> {
    let mut r = Renderer::new(width.max(20));
    for event in Parser::new_ext(src, options()) {
        r.event(event);
    }
    r.finish()
}

enum Container {
    Quote,
    List { next: Option<u64> },
    Item { marker: Span, used: bool },
}

struct Table {
    aligns: Vec<Alignment>,
    rows: Vec<Vec<Line>>,
    row: Vec<Line>,
    cell: Line,
    head_rows: usize,
}

struct Renderer {
    width: usize,
    out: Vec<Line>,
    inline: Line,
    styles: Vec<Style>,
    containers: Vec<Container>,
    links: Vec<(usize, String)>,
    code: Option<(String, String)>,
    html: bool,
    table: Option<Table>,
    heading: Option<HeadingLevel>,
}

fn inline_code() -> Style {
    Style::new().fg(style::soft())
}

fn quote_bar() -> Style {
    Style::new().fg(style::accent()).muted()
}

impl Renderer {
    fn new(width: usize) -> Self {
        Self {
            width,
            out: Vec::new(),
            inline: Line::new(),
            styles: Vec::new(),
            containers: Vec::new(),
            links: Vec::new(),
            code: None,
            html: false,
            table: None,
            heading: None,
        }
    }

    fn style(&self) -> Style {
        self.styles.iter().fold(Style::new(), |acc, s| acc.patch(*s))
    }

    fn target(&mut self) -> &mut Line {
        match &mut self.table {
            Some(table) => &mut table.cell,
            None => &mut self.inline,
        }
    }

    fn push_text(&mut self, text: &str, style: Style) {
        let text = clean(text);
        self.target().push(text, style);
    }

    fn in_item(&self) -> bool {
        self.containers.iter().any(|c| matches!(c, Container::Item { .. }))
    }

    fn blank_line(&self) -> Line {
        let mut line = Line::new();
        let quotes = self.containers.iter().filter(|c| matches!(c, Container::Quote)).count();
        for i in 0..quotes {
            line.push(if i + 1 == quotes { "│" } else { "│ " }, quote_bar());
        }
        line
    }

    /// A new block starts: finish loose inline text and leave a blank line between
    /// blocks (lists stay compact).
    fn block_start(&mut self) {
        self.flush_inline();
        if self.out.is_empty() || self.in_item() {
            return;
        }
        let blank = self.blank_line();
        if self.out.last() != Some(&blank) {
            self.out.push(blank);
        }
    }

    fn prefixes(&mut self) -> (Line, Line) {
        let mut first = Line::new();
        let mut rest = Line::new();
        for c in self.containers.iter_mut() {
            match c {
                Container::Quote => {
                    first.push("│ ", quote_bar());
                    rest.push("│ ", quote_bar());
                }
                Container::Item { marker, used } => {
                    let w = marker.width();
                    if *used {
                        first.push(" ".repeat(w), Style::new());
                    } else {
                        first.push(marker.text.clone(), marker.style);
                        *used = true;
                    }
                    rest.push(" ".repeat(w), Style::new());
                }
                Container::List { .. } => {}
            }
        }
        (first, rest)
    }

    fn heading_style(level: HeadingLevel) -> Style {
        match level {
            HeadingLevel::H1 => Style::new().bold().fg(style::accent()),
            HeadingLevel::H2 => Style::new().bold().fg(style::soft()),
            _ => Style::new().bold(),
        }
    }

    fn flush_inline(&mut self) {
        if self.inline.spans.is_empty() {
            return;
        }
        let mut line = std::mem::take(&mut self.inline);
        // Trailing soft breaks and spaces do not make a row.
        while let Some(last) = line.spans.last_mut() {
            let trimmed = last.text.trim_end().len();
            if trimmed == 0 {
                line.spans.pop();
            } else {
                last.text.truncate(trimmed);
                break;
            }
        }
        if line.spans.is_empty() {
            return;
        }
        if let Some(level) = self.heading {
            line = line.based_on(Self::heading_style(level));
        }
        let (first, rest) = self.prefixes();
        self.out.extend(wrap(&line, self.width, &first, &rest));
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                if let Some((_, body)) = &mut self.code {
                    body.push_str(&text);
                } else if self.html {
                    self.html_lines(&text);
                } else {
                    let style = self.style();
                    self.push_text(&text, style);
                }
            }
            Event::Code(text) => {
                let style = self.style().patch(inline_code());
                self.push_text(&text, style);
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                let style = self.style().patch(inline_code());
                self.push_text(&text, style);
            }
            Event::Html(text) => self.html_lines(&text),
            Event::InlineHtml(text) => {
                let tag = text.trim().to_ascii_lowercase();
                if tag == "<br>" || tag == "<br/>" || tag == "<br />" {
                    self.target().push("\n", Style::new());
                } else {
                    let style = self.style().patch(s_muted());
                    self.push_text(&text, style);
                }
            }
            Event::FootnoteReference(name) => {
                let style = s_muted();
                self.push_text(&format!("[^{name}]"), style);
            }
            Event::SoftBreak => {
                let style = self.style();
                self.target().push(" ", style);
            }
            Event::HardBreak => {
                self.target().push("\n", Style::new());
            }
            Event::Rule => {
                self.block_start();
                let (first, _) = self.prefixes();
                let w = self.width.saturating_sub(first.width()).min(48);
                let mut line = first;
                line.push("─".repeat(w), s_faint());
                self.out.push(line);
            }
            Event::TaskListMarker(done) => {
                if let Some(Container::Item { marker, .. }) = self.containers.last_mut() {
                    *marker = if done {
                        Span::styled("✓ ", style::s_green())
                    } else {
                        Span::styled("☐ ", s_muted())
                    };
                }
            }
        }
    }

    fn html_lines(&mut self, text: &str) {
        let text = clean(text);
        for raw in text.lines() {
            if raw.trim().is_empty() {
                continue;
            }
            let (first, rest) = self.prefixes();
            self.out.extend(wrap(&Line::styled(raw, s_muted()), self.width, &first, &rest));
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.block_start(),
            Tag::Heading { level, .. } => {
                self.block_start();
                self.heading = Some(level);
            }
            Tag::BlockQuote(_) => {
                self.block_start();
                self.containers.push(Container::Quote);
            }
            Tag::CodeBlock(kind) => {
                self.block_start();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::HtmlBlock => {
                self.block_start();
                self.html = true;
            }
            Tag::List(start) => {
                if self.in_item() {
                    self.flush_inline();
                } else {
                    self.block_start();
                }
                self.containers.push(Container::List { next: start });
            }
            Tag::Item => {
                self.flush_inline();
                let depth = self.containers.iter().filter(|c| matches!(c, Container::List { .. })).count();
                let marker = match self.containers.iter_mut().rev().find(|c| matches!(c, Container::List { .. })) {
                    Some(Container::List { next: Some(n) }) => {
                        let text = format!("{n}. ");
                        *n += 1;
                        Span::styled(text, Style::new().fg(style::soft()))
                    }
                    _ => {
                        let bullet = ["• ", "◦ ", "▪ "][depth.saturating_sub(1) % 3];
                        Span::styled(bullet, Style::new().fg(style::accent()))
                    }
                };
                self.containers.push(Container::Item { marker, used: false });
            }
            Tag::Table(aligns) => {
                self.block_start();
                self.table = Some(Table { aligns, rows: Vec::new(), row: Vec::new(), cell: Line::new(), head_rows: 0 });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(t) = &mut self.table {
                    t.cell = Line::new();
                }
            }
            Tag::Emphasis => self.styles.push(Style::new().italic()),
            Tag::Strong => self.styles.push(Style::new().bold()),
            Tag::Strikethrough => self.styles.push(Style::new().strike().muted()),
            Tag::Link { dest_url, .. } => {
                let at = self.target().plain().len();
                self.links.push((at, dest_url.to_string()));
                self.styles.push(Style::new().underline().fg(style::soft()));
            }
            Tag::Image { .. } => {
                self.push_text("[image: ", s_muted());
                self.styles.push(s_muted());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.flush_inline(),
            TagEnd::Heading(_) => {
                self.flush_inline();
                self.heading = None;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_inline();
                self.containers.pop();
            }
            TagEnd::CodeBlock => {
                if let Some((lang, body)) = self.code.take() {
                    self.code_lines(&lang, &body);
                }
            }
            TagEnd::HtmlBlock => self.html = false,
            TagEnd::List(_) => {
                self.flush_inline();
                self.containers.pop();
            }
            TagEnd::Item => {
                self.flush_inline();
                // An item with no text at all still shows its marker.
                if let Some(Container::Item { used: false, .. }) = self.containers.last() {
                    let (first, _) = self.prefixes();
                    self.out.push(first);
                }
                self.containers.pop();
            }
            TagEnd::TableCell => {
                if let Some(t) = &mut self.table {
                    let cell = std::mem::take(&mut t.cell);
                    t.row.push(cell);
                }
            }
            TagEnd::TableHead => {
                if let Some(t) = &mut self.table {
                    let row = std::mem::take(&mut t.row);
                    t.rows.push(row);
                    t.head_rows = t.rows.len();
                }
            }
            TagEnd::TableRow => {
                if let Some(t) = &mut self.table {
                    let row = std::mem::take(&mut t.row);
                    t.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.table_lines(t);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link => {
                self.styles.pop();
                if let Some((at, url)) = self.links.pop() {
                    let text = self.target().plain();
                    let label = text.get(at..).unwrap_or("").to_string();
                    let shown = url.trim_start_matches("mailto:");
                    if !url.is_empty() && !url.starts_with('#') && label.trim() != shown && label.trim() != url {
                        self.push_text(&format!(" ({url})"), s_muted());
                    }
                }
            }
            TagEnd::Image => {
                self.styles.pop();
                self.push_text("]", s_muted());
            }
            _ => {}
        }
    }

    fn code_lines(&mut self, lang: &str, body: &str) {
        let body = clean(body);
        let kind = highlight::lang(lang);
        let mut state = highlight::State::default();
        let (first, rest) = self.prefixes();
        let mut lead = first;
        lead.push("  ", Style::new());
        let mut cont = rest;
        cont.push("  ", Style::new());
        for (i, src) in body.lines().enumerate() {
            let spans = highlight::line(src, kind, &mut state);
            let p = if i == 0 { lead.clone() } else { cont.clone() };
            self.out.extend(hard_wrap(&Line::from_spans(spans), self.width, &p, &cont));
        }
    }

    fn table_lines(&mut self, table: Table) {
        let cols = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let mut widths = vec![1usize; cols];
        for row in &table.rows {
            for (c, cell) in row.iter().enumerate() {
                widths[c] = widths[c].max(cell.width());
            }
        }
        let (first, rest) = self.prefixes();
        let avail = self.width.saturating_sub(rest.width() + 3 * (cols - 1)).max(cols * 3);
        while widths.iter().sum::<usize>() > avail {
            let (i, w) = widths.iter().enumerate().max_by_key(|(_, w)| **w).map(|(i, w)| (i, *w)).unwrap_or((0, 0));
            if w <= 3 {
                break;
            }
            widths[i] -= 1;
        }
        let sep = s_faint();
        let mut lines = Vec::new();
        for (r, row) in table.rows.iter().enumerate() {
            let mut line = Line::new();
            for (c, width) in widths.iter().enumerate() {
                if c > 0 {
                    line.push(" │ ", sep);
                }
                let cell = row.get(c).cloned().unwrap_or_default().truncate(*width);
                let cell = if r < table.head_rows { cell.based_on(Style::new().bold()) } else { cell };
                let pad = width.saturating_sub(cell.width());
                let (left, right) = match table.aligns.get(c) {
                    Some(Alignment::Right) => (pad, 0),
                    Some(Alignment::Center) => (pad / 2, pad - pad / 2),
                    _ => (0, pad),
                };
                line.push(" ".repeat(left), Style::new());
                line.append(cell);
                if c + 1 < cols {
                    line.push(" ".repeat(right), Style::new());
                }
            }
            lines.push(line);
            if r + 1 == table.head_rows {
                let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
                lines.push(Line::styled(rule.join("─┼─"), sep));
            }
        }
        for (i, line) in lines.into_iter().enumerate() {
            let mut out = if i == 0 { first.clone() } else { rest.clone() };
            out.append(line);
            self.out.push(out);
        }
    }

    fn finish(mut self) -> Vec<Line> {
        self.flush_inline();
        if let Some((lang, body)) = self.code.take() {
            self.code_lines(&lang, &body);
        }
        while self.out.last().is_some_and(Line::is_blank) {
            self.out.pop();
        }
        self.out
    }
}

// ------------------------------------------------------------------ hidden tool markup

const TOOL_TAGS: &[&str] = &[
    "tool", "invoke", "tool_call", "function_calls", "list_dir", "list_files", "read_file", "search_text", "grep",
    "ripgrep", "search_files", "find_files", "glob", "write_file", "replace_in_file", "apply_patch", "delete_file",
    "move_file", "run_command", "command_output", "command_stop", "git_status", "git_diff", "git_log", "git_commit", "browser_open",
    "browser_snapshot", "browser_click", "browser_type", "browser_press", "browser_scroll", "browser_back",
    "browser_new_tab", "browser_switch_tab", "delegate_task", "use_skill", "web_search", "websearch",
];

const TOOL_FENCES: &[&str] = &["serika-tool", "serika_tool", "tool_call", "tool"];

/// The closing marker when `line` opens a tool-call block the model wrote. Those blocks
/// run as tool cells; their raw text is not part of the reply.
fn tool_block_open(trimmed: &str) -> Option<String> {
    if trimmed.starts_with("<|tool_call:start|>") {
        return Some("<|tool_call:end|>".into());
    }
    let rest = trimmed.strip_prefix('<')?;
    let end = rest.find(|c: char| c == '>' || c == ' ' || c == '/').unwrap_or(rest.len());
    let tag = &rest[..end];
    if TOOL_TAGS.contains(&tag) && rest[end..].starts_with([' ', '>']) {
        // `<tool …>` needs a name; a bare tool-named tag is a call too.
        return Some(format!("</{tag}>"));
    }
    None
}

/// A line that may be the start of tool markup that has not fully arrived yet.
fn maybe_tool_prefix(partial: &str) -> bool {
    let t = partial.trim_start();
    if t.is_empty() {
        return false;
    }
    if let Some(rest) = t.strip_prefix('<') {
        let word: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '|' || *c == ':').collect();
        if rest.len() == word.len() {
            return word.is_empty() || TOOL_TAGS.iter().any(|tag| tag.starts_with(word.as_str())) || "|tool_call:start|>".starts_with(word.as_str());
        }
        return tool_block_open(t).is_some();
    }
    if let Some(rest) = t.strip_prefix("```") {
        return TOOL_FENCES.iter().any(|f| f.starts_with(rest.trim()) || rest.trim().starts_with(f));
    }
    t.chars().all(|c| c == '`')
}

fn fence_open(trimmed: &str) -> Option<(char, usize, String)> {
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|c| *c == ch).count();
    if len < 3 {
        return None;
    }
    let info = trimmed[len..].trim();
    if ch == '`' && info.contains('`') {
        return None;
    }
    Some((ch, len, info.to_string()))
}

fn fence_closes(trimmed: &str, ch: char, len: usize) -> bool {
    let n = trimmed.chars().take_while(|c| *c == ch).count();
    n >= len && trimmed[n * ch.len_utf8()..].trim().is_empty()
}

fn is_heading(trimmed: &str) -> bool {
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    let rest = &trimmed[hashes..];
    (1..=6).contains(&hashes) && (rest.is_empty() || rest.starts_with(' '))
}

enum Hidden {
    Fence(char, usize),
    Tag(String),
}

struct Fence {
    ch: char,
    len: usize,
    lang: highlight::Lang,
    indent: String,
    state: highlight::State,
}

// ------------------------------------------------------------------ streaming

/// Streams one assistant message: feed text with `push`, print what it returns, draw
/// `live()` under it, and call `finish` when the message ends.
pub struct MdStream {
    width: usize,
    pending: String,
    partial: String,
    fence: Option<Fence>,
    /// A fence inside a list item: it stays in `pending` until it closes.
    pending_fence: Option<(char, usize)>,
    hidden: Option<Hidden>,
    blocks: usize,
}

impl MdStream {
    pub fn new(width: usize) -> Self {
        Self {
            width: width.max(20),
            pending: String::new(),
            partial: String::new(),
            fence: None,
            pending_fence: None,
            hidden: None,
            blocks: 0,
        }
    }

    pub fn set_width(&mut self, width: usize) {
        self.width = width.max(20);
    }


    pub fn push(&mut self, text: &str) -> Vec<Line> {
        self.partial.push_str(&text.replace("\r\n", "\n"));
        let mut out = Vec::new();
        while let Some(i) = self.partial.find('\n') {
            let line: String = self.partial[..i].trim_end_matches('\r').to_string();
            self.partial.replace_range(..=i, "");
            self.line(&line, &mut out);
        }
        // Text has started at the left edge after a blank line: the block above is done.
        if self.fence.is_none()
            && self.hidden.is_none()
            && self.pending_fence.is_none()
            && self.pending.ends_with("\n\n")
            && !self.partial.is_empty()
            && !self.partial.starts_with([' ', '\t'])
        {
            self.flush_pending(&mut out);
        }
        out
    }

    fn separate(&mut self, out: &mut Vec<Line>) {
        if self.blocks > 0 {
            out.push(Line::new());
        }
        self.blocks += 1;
    }

    fn flush_pending(&mut self, out: &mut Vec<Line>) {
        let text = std::mem::take(&mut self.pending);
        if text.trim().is_empty() {
            return;
        }
        let lines = render(&text, self.width);
        if lines.is_empty() {
            return;
        }
        self.separate(out);
        out.extend(lines);
    }

    fn code_line(&mut self, src: &str) -> Vec<Line> {
        let Some(f) = &mut self.fence else { return Vec::new() };
        let src = clean(src);
        let src = src.strip_prefix(f.indent.as_str()).unwrap_or(&src);
        let spans = highlight::line(src, f.lang, &mut f.state);
        let lead = Line::raw(format!("{}  ", f.indent));
        hard_wrap(&Line::from_spans(spans), self.width, &lead, &lead)
    }

    fn line(&mut self, line: &str, out: &mut Vec<Line>) {
        if let Some(hidden) = &self.hidden {
            let done = match hidden {
                Hidden::Fence(ch, len) => fence_closes(line.trim(), *ch, *len),
                Hidden::Tag(close) => line.contains(close.as_str()),
            };
            if done {
                self.hidden = None;
            }
            return;
        }
        if let Some(f) = &self.fence {
            if fence_closes(line.trim(), f.ch, f.len) {
                self.fence = None;
            } else {
                let lines = self.code_line(line);
                out.extend(lines);
            }
            return;
        }
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if let Some((ch, len)) = self.pending_fence {
            if fence_closes(trimmed, ch, len) {
                self.pending_fence = None;
            }
            self.pending.push_str(line);
            self.pending.push('\n');
            return;
        }
        if let Some(close) = tool_block_open(trimmed) {
            if !trimmed.contains(close.as_str()) {
                self.hidden = Some(Hidden::Tag(close));
            }
            return;
        }
        if indent < 4 {
            if let Some((ch, len, info)) = fence_open(trimmed) {
                let lang = info.split_whitespace().next().unwrap_or("").to_string();
                if TOOL_FENCES.contains(&lang.as_str()) {
                    self.hidden = Some(Hidden::Fence(ch, len));
                    return;
                }
                // A fence inside a list item stays part of that block so it keeps the
                // item's indentation.
                if indent == 0 || self.pending.trim().is_empty() {
                    self.flush_pending(out);
                    self.separate(out);
                    self.fence = Some(Fence {
                        ch,
                        len,
                        lang: highlight::lang(&lang),
                        indent: line[..indent].to_string(),
                        state: highlight::State::default(),
                    });
                    return;
                }
                self.pending_fence = Some((ch, len));
                self.pending.push_str(line);
                self.pending.push('\n');
                return;
            }
        }
        if trimmed.is_empty() {
            if !self.pending.is_empty() {
                self.pending.push('\n');
            }
            return;
        }
        if indent < 4 && is_heading(trimmed) {
            self.flush_pending(out);
            self.pending = format!("{line}\n");
            self.flush_pending(out);
            return;
        }
        // A blank line then an unindented line: the block before it is finished.
        if self.pending.ends_with("\n\n") && indent == 0 {
            self.flush_pending(out);
        }
        self.pending.push_str(line);
        self.pending.push('\n');
    }

    /// The block still being written, for the live area.
    pub fn live(&self) -> Vec<Line> {
        if self.hidden.is_some() {
            return self.live_pending();
        }
        if let Some(f) = &self.fence {
            if self.partial.is_empty() {
                return Vec::new();
            }
            let mut state = f.state;
            let src = clean(&self.partial);
            let src = src.strip_prefix(f.indent.as_str()).unwrap_or(&src);
            let spans = highlight::line(src, f.lang, &mut state);
            let lead = Line::raw(format!("{}  ", f.indent));
            return hard_wrap(&Line::from_spans(spans), self.width, &lead, &lead);
        }
        let mut text = self.pending.clone();
        if !maybe_tool_prefix(&self.partial) {
            text.push_str(&self.partial);
        }
        if text.trim().is_empty() {
            return Vec::new();
        }
        let mut lines = render(&text, self.width);
        if self.blocks > 0 && !lines.is_empty() {
            lines.insert(0, Line::new());
        }
        lines
    }

    fn live_pending(&self) -> Vec<Line> {
        if self.pending.trim().is_empty() {
            return Vec::new();
        }
        let mut lines = render(&self.pending, self.width);
        if self.blocks > 0 && !lines.is_empty() {
            lines.insert(0, Line::new());
        }
        lines
    }

    /// The message ended: everything left is final.
    pub fn finish(&mut self) -> Vec<Line> {
        let mut out = Vec::new();
        let rest = std::mem::take(&mut self.partial);
        if !rest.is_empty() && !maybe_tool_prefix(&rest) {
            self.line(&rest, &mut out);
        }
        self.fence = None;
        self.pending_fence = None;
        self.hidden = None;
        self.flush_pending(&mut out);
        out
    }
}

/// For plain output (pipes): the reply's own text, line by line, without tool markup.
#[derive(Default)]
pub struct PlainFilter {
    partial: String,
    hidden: Option<Hidden>,
}

impl PlainFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Complete lines that are part of the reply, each ending in `\n`.
    pub fn push(&mut self, text: &str) -> String {
        self.partial.push_str(&text.replace("\r\n", "\n"));
        let mut out = String::new();
        while let Some(i) = self.partial.find('\n') {
            let line: String = self.partial[..i].to_string();
            self.partial.replace_range(..=i, "");
            if self.keep(&line) {
                out.push_str(&clean(&line));
                out.push('\n');
            }
        }
        out
    }

    fn keep(&mut self, line: &str) -> bool {
        if let Some(hidden) = &self.hidden {
            let done = match hidden {
                Hidden::Fence(ch, len) => fence_closes(line.trim(), *ch, *len),
                Hidden::Tag(close) => line.contains(close.as_str()),
            };
            if done {
                self.hidden = None;
            }
            return false;
        }
        let trimmed = line.trim_start();
        if let Some(close) = tool_block_open(trimmed) {
            if !trimmed.contains(close.as_str()) {
                self.hidden = Some(Hidden::Tag(close));
            }
            return false;
        }
        if let Some((ch, len, info)) = fence_open(trimmed) {
            if TOOL_FENCES.contains(&info.split_whitespace().next().unwrap_or("")) {
                self.hidden = Some(Hidden::Fence(ch, len));
                return false;
            }
        }
        true
    }

    pub fn finish(&mut self) -> String {
        let rest = std::mem::take(&mut self.partial);
        let keep = !rest.is_empty() && self.keep(&rest);
        self.hidden = None;
        if keep {
            format!("{}\n", clean(&rest))
        } else {
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.plain().trim_end().to_string()).collect()
    }

    #[test]
    fn headings_paragraphs_and_inline_styles() {
        let lines = render("# Title\n\nSome **bold** and *it* with `code`.\n", 60);
        assert_eq!(plain(&lines), vec!["Title", "", "Some bold and it with code."]);
        assert!(lines[0].spans[0].style.bold);
        let body = &lines[2];
        assert!(body.spans.iter().any(|s| s.text == "bold" && s.style.bold));
        assert!(body.spans.iter().any(|s| s.text == "it" && s.style.italic));
        assert!(body.spans.iter().any(|s| s.text == "code" && s.style.fg == Some(style::soft())));
    }

    #[test]
    fn nested_and_ordered_lists_and_tasks() {
        let lines = render("- one\n  - inner\n- two\n\n1. first\n2. second\n\n- [x] done\n- [ ] todo\n", 60);
        assert_eq!(
            plain(&lines),
            vec!["• one", "  ◦ inner", "• two", "", "1. first", "2. second", "", "✓ done", "☐ todo"]
        );
    }

    #[test]
    fn list_items_wrap_under_their_text() {
        let lines = render("- alpha beta gamma delta epsilon\n", 20);
        assert_eq!(plain(&lines), vec!["• alpha beta gamma", "  delta epsilon"]);
    }

    #[test]
    fn code_blocks_are_indented_and_highlighted() {
        let lines = render("Run:\n\n```rust\nfn main() {}\n```\n", 60);
        assert_eq!(plain(&lines), vec!["Run:", "", "  fn main() {}"]);
        assert!(lines[2].spans.iter().any(|s| s.text == "fn" && s.style.fg.is_some()));
    }

    #[test]
    fn quotes_links_rules_and_tables() {
        let lines = render("> quoted text\n", 60);
        assert_eq!(plain(&lines), vec!["│ quoted text"]);
        let lines = render("See [docs](https://x.dev) or <https://y.dev>.\n", 80);
        assert_eq!(plain(&lines), vec!["See docs (https://x.dev) or https://y.dev."]);
        let lines = render("---\n", 30);
        assert!(lines[0].plain().starts_with("───"));
        let lines = render("| a | bb |\n|---|---:|\n| 1 | 2 |\n", 60);
        assert_eq!(plain(&lines), vec!["a │ bb", "──┼───", "1 │  2"]);
    }

    #[test]
    fn stream_commits_finished_blocks_only() {
        let mut s = MdStream::new(60);
        assert!(s.push("Hello ").is_empty());
        assert_eq!(plain(&s.live()), vec!["Hello"]);
        assert!(s.push("world.\n").is_empty());
        assert!(s.push("\n").is_empty());
        // The next unindented line closes the paragraph.
        let out = s.push("Second para");
        assert_eq!(plain(&out), vec!["Hello world."]);
        assert_eq!(plain(&s.live()), vec!["", "Second para"]);
        let out = s.finish();
        assert_eq!(plain(&out), vec!["", "Second para"]);
    }

    #[test]
    fn stream_emits_code_lines_as_they_complete() {
        let mut s = MdStream::new(60);
        assert!(s.push("```py\n").is_empty());
        let out = s.push("x = 1\ny = ");
        assert_eq!(plain(&out), vec!["  x = 1"]);
        assert_eq!(plain(&s.live()), vec!["  y ="]);
        let out = s.push("2\n```\nDone.\n");
        assert_eq!(plain(&out), vec!["  y = 2"]);
        assert_eq!(plain(&s.finish()), vec!["", "Done."]);
    }

    #[test]
    fn stream_commits_headings_at_once_and_hides_tool_markup() {
        let mut s = MdStream::new(60);
        let out = s.push("## Plan\n");
        assert_eq!(plain(&out), vec!["Plan"]);
        let out = s.push("Reading it.\n<tool name=\"read_file\">\n{\"path\":\"a\"}\n</tool>\n");
        assert!(out.is_empty());
        s.push("```serika-tool\n{\"name\":\"x\"}\n```\n");
        let mut rest = s.push("<tool_c");
        assert_eq!(plain(&s.live()), vec!["", "Reading it."]);
        rest.extend(s.finish());
        assert_eq!(plain(&rest), vec!["", "Reading it."]);
    }

    #[test]
    fn plain_filter_drops_tool_blocks() {
        let mut f = PlainFilter::new();
        let mut out = f.push("Hi\n```serika-tool\n{}\n```\nthere\n<tool name=\"x\">\nbody\n</tool>\nend");
        out.push_str(&f.finish());
        assert_eq!(out, "Hi\nthere\nend\n");
    }
}
