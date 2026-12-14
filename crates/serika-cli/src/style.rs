//! Styled text for the terminal: colours, spans, lines, wrapping, and the bytes they
//! turn into. Everything the CLI draws is built from these, so rendering stays pure and
//! testable, and plain output (pipes, `NO_COLOR`) is the same text without escapes.

use std::sync::atomic::{AtomicUsize, Ordering};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Style {
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
    pub bold: bool,
    /// Secondary text. A grey foreground when colours are on, faint otherwise.
    pub muted: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

impl Style {
    pub const fn new() -> Self {
        Self { fg: None, bg: None, bold: false, muted: false, italic: false, underline: false, strike: false }
    }
    pub const fn fg(mut self, c: Rgb) -> Self {
        self.fg = Some(c);
        self
    }
    pub const fn bg(mut self, c: Rgb) -> Self {
        self.bg = Some(c);
        self
    }
    pub const fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
    pub const fn muted(mut self) -> Self {
        self.muted = true;
        self
    }
    pub const fn italic(mut self) -> Self {
        self.italic = true;
        self
    }
    pub const fn underline(mut self) -> Self {
        self.underline = true;
        self
    }
    pub const fn strike(mut self) -> Self {
        self.strike = true;
        self
    }
    /// `top` drawn over `self`: its colours win when set, the flags add up.
    pub fn patch(self, top: Style) -> Style {
        Style {
            fg: top.fg.or(self.fg),
            bg: top.bg.or(self.bg),
            bold: self.bold || top.bold,
            muted: self.muted || top.muted,
            italic: self.italic || top.italic,
            underline: self.underline || top.underline,
            strike: self.strike || top.strike,
        }
    }
}

// ------------------------------------------------------------------ palette

pub const GREEN: Rgb = Rgb(74, 222, 128);
pub const RED: Rgb = Rgb(248, 113, 113);
pub const AMBER: Rgb = Rgb(251, 191, 36);
pub const GRAY: Rgb = Rgb(138, 138, 152);
pub const FAINT: Rgb = Rgb(88, 88, 102);
pub const ADD_FG: Rgb = Rgb(134, 239, 172);
pub const ADD_BG: Rgb = Rgb(18, 48, 30);
pub const DEL_FG: Rgb = Rgb(252, 165, 165);
pub const DEL_BG: Rgb = Rgb(58, 20, 26);
pub const USER_BG: Rgb = Rgb(38, 36, 48);

pub struct Theme {
    pub name: &'static str,
    pub accent: Rgb,
    pub soft: Rgb,
}

pub const THEMES: [Theme; 5] = [
    Theme { name: "violet", accent: Rgb(139, 92, 246), soft: Rgb(180, 160, 252) },
    Theme { name: "ocean", accent: Rgb(56, 189, 248), soft: Rgb(125, 211, 252) },
    Theme { name: "sunset", accent: Rgb(251, 146, 60), soft: Rgb(253, 186, 116) },
    Theme { name: "forest", accent: Rgb(52, 211, 153), soft: Rgb(110, 231, 183) },
    Theme { name: "mono", accent: Rgb(212, 212, 216), soft: Rgb(228, 228, 231) },
];

static THEME: AtomicUsize = AtomicUsize::new(0);

pub fn set_theme(name: &str) -> bool {
    match THEMES.iter().position(|t| t.name.eq_ignore_ascii_case(name.trim())) {
        Some(i) => {
            THEME.store(i, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

pub fn theme() -> &'static Theme {
    &THEMES[THEME.load(Ordering::Relaxed).min(THEMES.len() - 1)]
}

pub fn accent() -> Rgb {
    theme().accent
}

pub fn soft() -> Rgb {
    theme().soft
}

// ------------------------------------------------------------------ common styles

pub fn s_accent() -> Style {
    Style::new().fg(accent())
}
pub fn s_soft() -> Style {
    Style::new().fg(soft())
}
pub fn s_muted() -> Style {
    Style::new().muted()
}
pub fn s_faint() -> Style {
    Style::new().fg(FAINT).muted()
}
pub fn s_bold() -> Style {
    Style::new().bold()
}
pub fn s_green() -> Style {
    Style::new().fg(GREEN)
}
pub fn s_red() -> Style {
    Style::new().fg(RED)
}
pub fn s_amber() -> Style {
    Style::new().fg(AMBER)
}

// ------------------------------------------------------------------ spans and lines

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

impl Span {
    pub fn styled(text: impl Into<String>, style: Style) -> Self {
        Self { text: text.into(), style }
    }
    pub fn width(&self) -> usize {
        str_width(&self.text)
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Line {
    pub spans: Vec<Span>,
}

impl Line {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn raw(text: impl Into<String>) -> Self {
        Self::styled(text, Style::new())
    }
    pub fn styled(text: impl Into<String>, style: Style) -> Self {
        let mut line = Self::new();
        line.push(text, style);
        line
    }
    pub fn from_spans(spans: Vec<Span>) -> Self {
        let mut line = Self::new();
        for span in spans {
            line.push(span.text, span.style);
        }
        line
    }
    /// Append text, merging with the last span when the style matches.
    pub fn push(&mut self, text: impl Into<String>, style: Style) -> &mut Self {
        let text = text.into();
        if text.is_empty() {
            return self;
        }
        match self.spans.last_mut() {
            Some(last) if last.style == style => last.text.push_str(&text),
            _ => self.spans.push(Span { text, style }),
        }
        self
    }
    pub fn with(mut self, text: impl Into<String>, style: Style) -> Self {
        self.push(text, style);
        self
    }
    pub fn append(&mut self, other: Line) {
        for span in other.spans {
            self.push(span.text, span.style);
        }
    }
    pub fn width(&self) -> usize {
        self.spans.iter().map(Span::width).sum()
    }
    pub fn plain(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
    pub fn is_blank(&self) -> bool {
        self.spans.iter().all(|s| s.text.trim().is_empty())
    }
    /// Lay `base` under every span (spans keep their own colours).
    pub fn based_on(mut self, base: Style) -> Line {
        for span in &mut self.spans {
            span.style = base.patch(span.style);
        }
        self
    }
    /// Cut to `max` columns, ending in an ellipsis when something was cut.
    pub fn truncate(&self, max: usize) -> Line {
        if self.width() <= max {
            return self.clone();
        }
        let mut out = Line::new();
        let mut used = 0;
        let budget = max.saturating_sub(1);
        let mut last_style = Style::new();
        'outer: for span in &self.spans {
            last_style = span.style;
            let mut piece = String::new();
            for c in span.text.chars() {
                let w = c.width().unwrap_or(0);
                if used + w > budget {
                    out.push(piece, span.style);
                    break 'outer;
                }
                used += w;
                piece.push(c);
            }
            out.push(piece, span.style);
        }
        if max > 0 {
            out.push("…", last_style);
        }
        out
    }
}

/// Display width of plain text (no escapes inside).
pub fn str_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Text from the outside world (tool output, model text, file names) made safe to print:
/// escape sequences and control characters are removed and tabs become spaces, so nothing
/// a command prints can move our cursor or change the terminal's state.
pub fn clean(text: &str) -> String {
    if !text.chars().any(|c| c.is_control() && c != '\n') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek() {
                Some('[') => {
                    chars.next();
                    while let Some(&n) = chars.peek() {
                        chars.next();
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC: up to BEL or ESC \.
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\x07' {
                            break;
                        }
                        if n == '\x1b' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            },
            '\t' => out.push_str("    "),
            '\n' => out.push('\n'),
            '\r' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn truncate_str(text: &str, max: usize) -> String {
    if str_width(text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        used += w;
        out.push(c);
    }
    out.push('…');
    out
}

pub fn truncate_start(text: &str, max: usize) -> String {
    if str_width(text) <= max {
        return text.to_string();
    }
    let mut tail: Vec<char> = Vec::new();
    let mut used = 0;
    for c in text.chars().rev() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        used += w;
        tail.push(c);
    }
    let mut out = String::from("…");
    out.extend(tail.into_iter().rev());
    out
}

// ------------------------------------------------------------------ wrapping

/// A word may span several styles (`code` then `)`): it wraps as one unit.
enum Tok {
    Word(Vec<(String, Style)>),
    Space(String, Style),
    Break,
}

fn push_tok(out: &mut Vec<Tok>, text: String, style: Style, space: bool) {
    if space {
        out.push(Tok::Space(text, style));
    } else if let Some(Tok::Word(parts)) = out.last_mut() {
        parts.push((text, style));
    } else {
        out.push(Tok::Word(vec![(text, style)]));
    }
}

fn tokens(line: &Line) -> Vec<Tok> {
    let mut out = Vec::new();
    for span in &line.spans {
        let mut cur = String::new();
        let mut cur_space = false;
        for c in span.text.chars() {
            if c == '\n' {
                if !cur.is_empty() {
                    push_tok(&mut out, std::mem::take(&mut cur), span.style, cur_space);
                }
                out.push(Tok::Break);
                continue;
            }
            let space = c == ' ';
            if !cur.is_empty() && space != cur_space {
                push_tok(&mut out, std::mem::take(&mut cur), span.style, cur_space);
            }
            cur_space = space;
            cur.push(c);
        }
        if !cur.is_empty() {
            push_tok(&mut out, cur, span.style, cur_space);
        }
    }
    out
}

/// Word-wrap `line` into rows of at most `width` columns. The first row starts with
/// `first`, the others with `rest` (a hanging indent). Words longer than a row are split.
/// A `\n` inside the text forces a break.
pub fn wrap(line: &Line, width: usize, first: &Line, rest: &Line) -> Vec<Line> {
    let avail_first = width.saturating_sub(first.width()).max(4);
    let avail_rest = width.saturating_sub(rest.width()).max(4);
    let mut rows: Vec<Line> = Vec::new();
    let mut cur = Line::new();
    let mut cur_w = 0usize;
    let mut spaces: Vec<(String, Style)> = Vec::new();
    let avail = |rows: &Vec<Line>| if rows.is_empty() { avail_first } else { avail_rest };
    for tok in tokens(line) {
        match tok {
            Tok::Break => {
                rows.push(std::mem::take(&mut cur));
                cur_w = 0;
                spaces.clear();
            }
            Tok::Space(s, st) => {
                // Leading spaces are kept on the very first row only (indentation the
                // author meant); elsewhere a row never starts with blanks.
                if cur_w > 0 || (rows.is_empty() && cur.spans.is_empty()) {
                    spaces.push((s, st));
                }
            }
            Tok::Word(parts) => {
                let w: usize = parts.iter().map(|(s, _)| str_width(s)).sum();
                let sp_w: usize = spaces.iter().map(|(s, _)| str_width(s)).sum();
                let room = avail(&rows);
                if cur_w + sp_w + w <= room {
                    for (s, sst) in spaces.drain(..) {
                        cur.push(s, sst);
                    }
                    for (s, st) in parts {
                        cur.push(s, st);
                    }
                    cur_w += sp_w + w;
                } else if w <= avail_rest && cur_w > 0 {
                    rows.push(std::mem::take(&mut cur));
                    spaces.clear();
                    for (s, st) in parts {
                        cur.push(s, st);
                    }
                    cur_w = w;
                } else {
                    // Split a word that does not fit on any row.
                    if cur_w + sp_w < room {
                        for (s, sst) in spaces.drain(..) {
                            cur.push(s, sst);
                        }
                        cur_w += sp_w;
                    } else {
                        spaces.clear();
                    }
                    for (word, st) in parts {
                        let mut piece = String::new();
                        for c in word.chars() {
                            let cw = c.width().unwrap_or(0);
                            if cur_w + cw > avail(&rows) && cur_w > 0 {
                                cur.push(std::mem::take(&mut piece), st);
                                rows.push(std::mem::take(&mut cur));
                                cur_w = 0;
                            }
                            piece.push(c);
                            cur_w += cw;
                        }
                        cur.push(piece, st);
                    }
                }
            }
        }
    }
    if !cur.spans.is_empty() || rows.is_empty() {
        rows.push(cur);
    }
    rows.into_iter()
        .enumerate()
        .map(|(i, row)| {
            let mut out = if i == 0 { first.clone() } else { rest.clone() };
            out.append(row);
            out
        })
        .collect()
}

/// Break at exactly `width` columns, without looking for spaces (code, command output).
pub fn hard_wrap(line: &Line, width: usize, first: &Line, rest: &Line) -> Vec<Line> {
    let avail_first = width.saturating_sub(first.width()).max(4);
    let avail_rest = width.saturating_sub(rest.width()).max(4);
    let mut rows: Vec<Line> = Vec::new();
    let mut cur = Line::new();
    let mut cur_w = 0;
    for span in &line.spans {
        let mut piece = String::new();
        for c in span.text.chars() {
            let cw = c.width().unwrap_or(0);
            let room = if rows.is_empty() { avail_first } else { avail_rest };
            if cur_w + cw > room {
                cur.push(std::mem::take(&mut piece), span.style);
                rows.push(std::mem::take(&mut cur));
                cur_w = 0;
            }
            piece.push(c);
            cur_w += cw;
        }
        cur.push(piece, span.style);
    }
    rows.push(cur);
    rows.into_iter()
        .enumerate()
        .map(|(i, row)| {
            let mut out = if i == 0 { first.clone() } else { rest.clone() };
            out.append(row);
            out
        })
        .collect()
}

// ------------------------------------------------------------------ encoding

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorLevel {
    None,
    Ansi256,
    TrueColor,
}

/// How styles become bytes. `PLAIN` writes the text and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paint {
    pub colors: ColorLevel,
    pub attrs: bool,
}

impl Paint {
    pub const PLAIN: Paint = Paint { colors: ColorLevel::None, attrs: false };
    #[cfg(test)]
    pub const FULL: Paint = Paint { colors: ColorLevel::TrueColor, attrs: true };

    pub fn is_plain(&self) -> bool {
        self.colors == ColorLevel::None && !self.attrs
    }

    pub fn line(&self, line: &Line) -> String {
        let mut out = String::new();
        for span in &line.spans {
            self.push_span(&mut out, &span.text, span.style);
        }
        out
    }

    pub fn span(&self, text: &str, style: Style) -> String {
        let mut out = String::new();
        self.push_span(&mut out, text, style);
        out
    }

    fn push_span(&self, out: &mut String, text: &str, style: Style) {
        let codes = self.sgr(style);
        if codes.is_empty() {
            out.push_str(text);
        } else {
            out.push_str("\x1b[");
            out.push_str(&codes);
            out.push('m');
            out.push_str(text);
            out.push_str("\x1b[0m");
        }
    }

    fn sgr(&self, style: Style) -> String {
        let mut codes: Vec<String> = Vec::new();
        if self.attrs {
            if style.bold {
                codes.push("1".into());
            }
            if style.italic {
                codes.push("3".into());
            }
            if style.underline {
                codes.push("4".into());
            }
            if style.strike {
                codes.push("9".into());
            }
        }
        let colors = self.colors != ColorLevel::None;
        let fg = style.fg.or(if style.muted && colors { Some(GRAY) } else { None });
        if style.muted && self.attrs && (!colors || (style.fg.is_some() && style.fg != Some(GRAY) && style.fg != Some(FAINT))) {
            codes.push("2".into());
        }
        if colors {
            if let Some(c) = fg {
                codes.push(self.color(38, c));
            }
            if let Some(c) = style.bg {
                codes.push(self.color(48, c));
            }
        }
        codes.join(";")
    }

    fn color(&self, base: u8, Rgb(r, g, b): Rgb) -> String {
        match self.colors {
            ColorLevel::TrueColor => format!("{base};2;{r};{g};{b}"),
            _ => format!("{base};5;{}", ansi256(r, g, b)),
        }
    }
}

/// Nearest xterm-256 colour: the 6x6x6 cube or the grey ramp, whichever is closer.
pub fn ansi256(r: u8, g: u8, b: u8) -> u8 {
    let level = |v: u8| -> u8 {
        if v < 48 {
            0
        } else if v < 115 {
            1
        } else {
            ((v as u16 - 35) / 40) as u8
        }
    };
    let (lr, lg, lb) = (level(r), level(g), level(b));
    let steps = [0u8, 95, 135, 175, 215, 255];
    let cube = (steps[lr as usize], steps[lg as usize], steps[lb as usize]);
    let avg = (r as u16 + g as u16 + b as u16) / 3;
    let gray_idx = if avg > 238 { 23 } else { (avg.saturating_sub(3) / 10).min(23) } as u8;
    let gray = 8 + 10 * gray_idx as u16;
    let dist = |a: (u16, u16, u16)| {
        let d = |x: u16, y: u8| (x as i32 - y as i32).pow(2);
        d(a.0, r) + d(a.1, g) + d(a.2, b)
    };
    let cube_d = dist((cube.0 as u16, cube.1 as u16, cube.2 as u16));
    let gray_d = dist((gray, gray, gray));
    if gray_d < cube_d {
        232 + gray_idx
    } else {
        16 + 36 * lr + 6 * lg + lb
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(Line::plain).collect()
    }

    #[test]
    fn wraps_at_spaces_with_hanging_indent() {
        let line = Line::raw("one two three four five");
        let rows = wrap(&line, 12, &Line::raw("- "), &Line::raw("  "));
        assert_eq!(plain(&rows), vec!["- one two", "  three four", "  five"]);
        for row in &rows {
            assert!(row.width() <= 12);
        }
    }

    #[test]
    fn splits_words_longer_than_a_row_and_honours_breaks() {
        let rows = wrap(&Line::raw("abcdefghij"), 4, &Line::new(), &Line::new());
        assert_eq!(plain(&rows), vec!["abcd", "efgh", "ij"]);
        let rows = wrap(&Line::raw("a\nb"), 20, &Line::new(), &Line::new());
        assert_eq!(plain(&rows), vec!["a", "b"]);
    }

    #[test]
    fn keeps_styles_across_wraps() {
        let mut line = Line::raw("plain ");
        line.push("bold words here", s_bold());
        let rows = wrap(&line, 11, &Line::new(), &Line::new());
        assert_eq!(plain(&rows), vec!["plain bold", "words here"]);
        assert!(rows[1].spans.iter().all(|s| s.style.bold));
    }

    #[test]
    fn touching_spans_wrap_as_one_word() {
        let mut line = Line::raw("see the ");
        line.push("Reviewer", s_bold());
        line.push("), then", Style::new());
        let rows = wrap(&line, 16, &Line::new(), &Line::new());
        assert_eq!(plain(&rows), vec!["see the", "Reviewer), then"]);
    }

    #[test]
    fn plain_paint_has_no_escapes_and_full_paint_does() {
        let line = Line::styled("hi", s_red().bold());
        assert_eq!(Paint::PLAIN.line(&line), "hi");
        let painted = Paint::FULL.line(&line);
        assert!(painted.starts_with("\x1b[1;38;2;248;113;113m"));
        assert!(painted.ends_with("\x1b[0m"));
        let ansi = Paint { colors: ColorLevel::Ansi256, attrs: true }.line(&line);
        assert!(ansi.contains("38;5;"));
    }

    #[test]
    fn cleans_escape_sequences_from_outside_text() {
        assert_eq!(clean("a\x1b[31mred\x1b[0m\tb\x07"), "ared    b");
        assert_eq!(clean("x\x1b]0;title\x07y"), "xy");
        assert_eq!(clean("keep\nlines"), "keep\nlines");
    }

    #[test]
    fn truncates_by_display_width() {
        assert_eq!(truncate_str("abcdef", 4), "abc…");
        assert_eq!(truncate_start("abcdef", 4), "…def");
        let line = Line::raw("hello world").truncate(6);
        assert_eq!(line.plain(), "hello…");
        assert_eq!(Line::raw("日本語テキスト").truncate(7).width(), 7);
    }

    #[test]
    fn maps_to_the_256_palette() {
        assert_eq!(ansi256(0, 0, 0), 16);
        assert_eq!(ansi256(255, 255, 255), 231);
        assert_eq!(ansi256(128, 128, 128), 244);
    }
}
