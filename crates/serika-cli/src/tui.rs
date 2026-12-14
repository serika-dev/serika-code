//! The terminal: what it can do, raw mode, and the inline screen.
//!
//! The session never takes over the screen. Finished output is printed normally, so it
//! lands in the terminal's own scrollback and stays there after Serika exits. Under it
//! sits a small live area (the reply being written, running tools, the prompt, the
//! footer) that is redrawn in place: the cursor goes back to the top of the live area,
//! new final lines are written over it, and the live area is drawn again below them.
//! Each frame is a single write wrapped in synchronized-output markers, so terminals
//! that support them never show a half-drawn frame.

use std::io::{IsTerminal, Write};

use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::execute;

use crate::style::{ColorLevel, Line, Paint, Style};

/// What the attached terminal can do.
#[derive(Clone, Copy, Debug)]
pub struct Term {
    pub stdin_tty: bool,
    pub stdout_tty: bool,
    pub stderr_tty: bool,
    /// Colours are allowed (no `--no-color`, no `NO_COLOR`, not a dumb terminal).
    pub color: bool,
    pub level: ColorLevel,
    pub dumb: bool,
}

impl Term {
    pub fn detect(no_color: bool) -> Self {
        let stdin_tty = std::io::stdin().is_terminal();
        let stdout_tty = std::io::stdout().is_terminal();
        let stderr_tty = std::io::stderr().is_terminal();
        let dumb = std::env::var("TERM").map(|t| t == "dumb").unwrap_or(false);
        let no_color_env = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let vt = if stdout_tty || stderr_tty { enable_vt() } else { true };
        let color = !no_color && !no_color_env && !dumb && vt;
        Self { stdin_tty, stdout_tty, stderr_tty, color, level: color_level(), dumb: dumb || !vt }
    }

    /// The full-screen-free interactive UI needs a keyboard and a screen.
    pub fn interactive(&self) -> bool {
        self.stdin_tty && self.stdout_tty && !self.dumb
    }

    /// Styling for the interactive UI. Without colours it still uses bold and faint.
    pub fn tui_paint(&self) -> Paint {
        if self.color {
            Paint { colors: self.level, attrs: true }
        } else {
            Paint { colors: ColorLevel::None, attrs: !self.dumb }
        }
    }

    /// Styling for ordinary output on stdout: none at all unless it is a colour terminal.
    pub fn out_paint(&self) -> Paint {
        if self.color && self.stdout_tty {
            Paint { colors: self.level, attrs: true }
        } else {
            Paint::PLAIN
        }
    }

    pub fn err_paint(&self) -> Paint {
        if self.color && self.stderr_tty {
            Paint { colors: self.level, attrs: true }
        } else {
            Paint::PLAIN
        }
    }

    pub fn width(&self) -> usize {
        crossterm::terminal::size().map(|(w, _)| w as usize).ok().filter(|w| *w > 0).unwrap_or_else(|| {
            std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok()).unwrap_or(100)
        })
    }

    // Small helpers for one-off stdout text in the non-interactive commands.
    pub fn paint(&self, text: &str, style: Style) -> String {
        self.out_paint().span(text, style)
    }
    pub fn bold(&self, text: &str) -> String {
        self.paint(text, crate::style::s_bold())
    }
    pub fn dim(&self, text: &str) -> String {
        self.paint(text, crate::style::s_muted())
    }
    pub fn accent(&self, text: &str) -> String {
        self.paint(text, crate::style::s_soft())
    }
    pub fn green(&self, text: &str) -> String {
        self.paint(text, crate::style::s_green())
    }
    pub fn amber(&self, text: &str) -> String {
        self.paint(text, crate::style::s_amber())
    }


    /// Print lines on stdout with this terminal's styling.
    pub fn print(&self, lines: &[Line]) {
        let paint = self.out_paint();
        let mut out = std::io::stdout().lock();
        for line in lines {
            let _ = writeln!(out, "{}", paint.line(line));
        }
        let _ = out.flush();
    }

    pub fn eprint(&self, lines: &[Line]) {
        let paint = self.err_paint();
        let mut out = std::io::stderr().lock();
        for line in lines {
            let _ = writeln!(out, "{}", paint.line(line));
        }
        let _ = out.flush();
    }
}

fn color_level() -> ColorLevel {
    let env = |k: &str| std::env::var(k).unwrap_or_default().to_ascii_lowercase();
    let colorterm = env("COLORTERM");
    if colorterm.contains("truecolor") || colorterm.contains("24bit") {
        return ColorLevel::TrueColor;
    }
    if cfg!(windows) || std::env::var_os("WT_SESSION").is_some() {
        return ColorLevel::TrueColor;
    }
    let program = env("TERM_PROGRAM");
    if matches!(program.as_str(), "iterm.app" | "vscode" | "wezterm" | "hyper" | "ghostty" | "tabby" | "rio") {
        return ColorLevel::TrueColor;
    }
    let term = env("TERM");
    if term.contains("kitty") || term.contains("alacritty") || term.contains("direct") || term.contains("ghostty") || term.contains("foot") {
        return ColorLevel::TrueColor;
    }
    ColorLevel::Ansi256
}

#[cfg(windows)]
fn enable_vt() -> bool {
    // SAFETY: plain console mode calls on this process's own standard handles.
    unsafe {
        let mut any = false;
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let h = GetStdHandle(which);
            if h == 0 || h == -1 {
                continue;
            }
            let mut mode = 0u32;
            if GetConsoleMode(h, &mut mode) == 0 {
                // Not a console (a pipe or a file): nothing to enable there.
                continue;
            }
            if mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 || SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0 {
                any = true;
            } else {
                return false;
            }
        }
        any || !std::io::stdout().is_terminal()
    }
}

#[cfg(windows)]
extern "system" {
    fn GetStdHandle(n: u32) -> isize;
    fn GetConsoleMode(h: isize, mode: *mut u32) -> i32;
    fn SetConsoleMode(h: isize, mode: u32) -> i32;
}
#[cfg(windows)]
const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
#[cfg(windows)]
const STD_ERROR_HANDLE: u32 = -12i32 as u32;
#[cfg(windows)]
const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

#[cfg(not(windows))]
fn enable_vt() -> bool {
    true
}

// ------------------------------------------------------------------ raw mode

/// Raw keyboard input with bracketed paste, restored on drop (and on panic).
pub struct RawMode {
    #[cfg(not(windows))]
    enhanced: bool,
}

impl RawMode {
    pub fn enable() -> std::io::Result<Self> {
        install_panic_hook();
        crossterm::terminal::enable_raw_mode()?;
        let mut out = std::io::stdout();
        let _ = execute!(out, EnableBracketedPaste);
        #[cfg(not(windows))]
        {
            use crossterm::event::{KeyboardEnhancementFlags, PushKeyboardEnhancementFlags};
            // Lets Shift+Enter arrive as itself and Esc arrive without a delay.
            let enhanced = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
            if enhanced {
                let _ = execute!(out, PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES));
            }
            Ok(Self { enhanced })
        }
        #[cfg(windows)]
        Ok(Self {})
    }

    /// Hand the terminal back for a moment (a sign-in prompt that reads lines).
    pub fn pause(&self) {
        let mut out = std::io::stdout();
        let _ = execute!(out, DisableBracketedPaste);
        let _ = out.write_all(b"\x1b[?25h");
        let _ = out.flush();
        let _ = crossterm::terminal::disable_raw_mode();
    }

    pub fn resume(&self) {
        let _ = crossterm::terminal::enable_raw_mode();
        let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let mut out = std::io::stdout();
        #[cfg(not(windows))]
        if self.enhanced {
            let _ = execute!(out, crossterm::event::PopKeyboardEnhancementFlags);
        }
        let _ = execute!(out, DisableBracketedPaste);
        let _ = out.write_all(b"\x1b[?25h");
        let _ = out.flush();
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

fn install_panic_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = crossterm::terminal::disable_raw_mode();
            let mut out = std::io::stdout();
            let _ = execute!(out, DisableBracketedPaste);
            let _ = out.write_all(b"\x1b[?25h\r\n");
            let _ = out.flush();
            previous(info);
        }));
    });
}

// ------------------------------------------------------------------ the inline screen

pub struct Screen {
    paint: Paint,
    width: usize,
    height: usize,
    /// Display width of each row of the live area drawn last.
    drawn: Vec<usize>,
    /// Where the cursor was left inside the live area.
    cursor_row: usize,
    cursor_col: usize,
    /// The width the last frame was drawn at.
    drawn_width: usize,
    last: Vec<String>,
    last_cursor: Option<(usize, usize)>,
    /// Write synchronized-output markers (terminals that do not know them ignore them).
    sync: bool,
}

impl Screen {
    pub fn new(paint: Paint) -> Self {
        let (w, h) = crossterm::terminal::size().unwrap_or((100, 30));
        Self {
            paint,
            width: (w as usize).max(20),
            height: (h as usize).max(8),
            drawn: Vec::new(),
            cursor_row: 0,
            cursor_col: 0,
            drawn_width: w as usize,
            last: Vec::new(),
            last_cursor: None,
            sync: true,
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }


    pub fn resize(&mut self, w: u16, h: u16) {
        self.width = (w as usize).max(20);
        self.height = (h as usize).max(8);
        // Force a full redraw at the new size.
        self.last.clear();
    }

    /// Rows between the top of the live area and the cursor, as the terminal shows them
    /// now. After the window got narrower, rows of the old frame may have rewrapped.
    fn rows_above_cursor(&self) -> usize {
        if self.drawn_width == 0 || self.width >= self.drawn_width {
            return self.cursor_row;
        }
        let w = self.width.max(1);
        let rows: usize = self.drawn.iter().take(self.cursor_row).map(|dw| (*dw).max(1).div_ceil(w)).sum();
        rows + self.cursor_col / w
    }

    /// Print `commit` (final lines, into scrollback) and draw `live` under them. `cursor`
    /// is a (row, column) inside `live` to show the text cursor at.
    pub fn draw(&mut self, commit: &[Line], live: &[Line], cursor: Option<(usize, usize)>) {
        let frame = self.frame(commit, live, cursor);
        if let Some(bytes) = frame {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(bytes.as_bytes());
            let _ = out.flush();
        }
    }

    /// The bytes of one frame, or None when nothing changed.
    pub fn frame(&mut self, commit: &[Line], live: &[Line], cursor: Option<(usize, usize)>) -> Option<String> {
        let max_w = self.width.saturating_sub(1).max(1);
        // The live area never scrolls the screen: keep its bottom rows.
        let keep = self.height.saturating_sub(1).max(1);
        let skip = live.len().saturating_sub(keep);
        let live = &live[skip..];
        let cursor = cursor.and_then(|(r, c)| r.checked_sub(skip).map(|r| (r, c)));
        let rows: Vec<Line> = live.iter().map(|l| l.truncate(max_w)).collect();
        let encoded: Vec<String> = rows.iter().map(|l| self.paint.line(l)).collect();
        if commit.is_empty() && encoded == self.last && cursor == self.last_cursor {
            return None;
        }
        let mut buf = String::with_capacity(4096);
        if self.sync {
            buf.push_str("\x1b[?2026h");
        }
        buf.push_str("\x1b[?25l\r");
        let up = self.rows_above_cursor();
        if up > 0 {
            buf.push_str(&format!("\x1b[{up}A"));
        }
        for line in commit {
            buf.push_str(&self.paint.line(line));
            buf.push_str("\x1b[K\r\n");
        }
        for (i, line) in encoded.iter().enumerate() {
            buf.push_str(line);
            buf.push_str("\x1b[K");
            if i + 1 < encoded.len() {
                buf.push_str("\r\n");
            }
        }
        buf.push_str("\x1b[J");
        let last_row = encoded.len().saturating_sub(1);
        let last_col = rows.last().map(Line::width).unwrap_or(0);
        match cursor {
            Some((row, col)) if row < encoded.len() => {
                let up = last_row - row;
                if up > 0 {
                    buf.push_str(&format!("\x1b[{up}A"));
                }
                buf.push('\r');
                let col = col.min(max_w);
                if col > 0 {
                    buf.push_str(&format!("\x1b[{col}C"));
                }
                buf.push_str("\x1b[?25h");
                self.cursor_row = row;
                self.cursor_col = col;
            }
            _ => {
                self.cursor_row = last_row;
                self.cursor_col = last_col;
            }
        }
        if self.sync {
            buf.push_str("\x1b[?2026l");
        }
        self.drawn = rows.iter().map(Line::width).collect();
        self.drawn_width = self.width;
        self.last = encoded;
        self.last_cursor = cursor;
        Some(buf)
    }

    /// Erase the live area and leave the cursor where it began (before running
    /// something that prints on its own, or before exiting).
    pub fn clear_live(&mut self) {
        let mut buf = String::from("\r");
        let up = self.rows_above_cursor();
        if up > 0 {
            buf.push_str(&format!("\x1b[{up}A"));
        }
        buf.push_str("\x1b[J\x1b[?25h");
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(buf.as_bytes());
        let _ = out.flush();
        self.forget();
    }

    /// The live area is gone (cleared or the screen was wiped): start a fresh one here.
    pub fn forget(&mut self) {
        self.drawn.clear();
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.last.clear();
        self.last_cursor = None;
    }

    /// Wipe the visible screen (scrollback stays) and start the live area at the top.
    pub fn clear_screen(&mut self, scrollback: bool) {
        let mut out = std::io::stdout().lock();
        let seq: &[u8] = if scrollback { b"\x1b[2J\x1b[3J\x1b[H" } else { b"\x1b[2J\x1b[H" };
        let _ = out.write_all(seq);
        let _ = out.flush();
        self.forget();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(w: usize, h: usize) -> Screen {
        Screen {
            paint: Paint::PLAIN,
            width: w,
            height: h,
            drawn: Vec::new(),
            cursor_row: 0,
            cursor_col: 0,
            drawn_width: w,
            last: Vec::new(),
            last_cursor: None,
            sync: false,
        }
    }

    #[test]
    fn frames_redraw_in_place_and_skip_when_unchanged() {
        let mut s = screen(40, 20);
        let live = vec![Line::raw("status"), Line::raw("> hi")];
        let first = s.frame(&[], &live, Some((1, 4))).unwrap();
        assert_eq!(first, "\x1b[?25l\rstatus\x1b[K\r\n> hi\x1b[K\x1b[J\r\x1b[4C\x1b[?25h");
        assert!(s.frame(&[], &live, Some((1, 4))).is_none());
        // Committing goes back to the live area's top, prints, and redraws below.
        let next = s.frame(&[Line::raw("done")], &live, Some((1, 4))).unwrap();
        assert!(next.starts_with("\x1b[?25l\r\x1b[1Adone\x1b[K\r\nstatus"));
    }

    #[test]
    fn live_rows_are_cut_to_the_width_and_height() {
        let mut s = screen(10, 3);
        let live: Vec<Line> = (0..5).map(|i| Line::raw(format!("row {i} is long"))).collect();
        let bytes = s.frame(&[], &live, None).unwrap();
        assert!(!bytes.contains("row 0"));
        assert!(bytes.contains("row 3 is…"));
        assert_eq!(s.drawn, vec![9, 9]);
    }

    #[test]
    fn narrower_window_counts_rewrapped_rows() {
        let mut s = screen(40, 20);
        let live = vec![Line::raw("x".repeat(30)), Line::raw("y".repeat(30)), Line::raw("> ")];
        s.frame(&[], &live, Some((2, 2)));
        s.resize(20, 20);
        // Each 30-column row now takes two rows.
        assert_eq!(s.rows_above_cursor(), 4);
    }
}
