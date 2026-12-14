//! The prompt's text editor: a multi-line buffer with a cursor, word motions, kill and
//! yank, undo, and persistent history. It only turns keys into edits; drawing and
//! completion live elsewhere, so every behaviour here is unit-tested.

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

/// What a key did.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Not an editing key; the caller decides.
    Ignored,
    /// The text or the cursor changed.
    Edited,
    /// Enter: send this text.
    Submit(String),
}

const HISTORY_FILE: &str = "cli-history.jsonl";
const HISTORY_MAX: usize = 1000;

/// Sent messages, oldest first, stored as one JSON string per line.
pub struct History {
    entries: Vec<String>,
    path: Option<PathBuf>,
}

impl History {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(HISTORY_FILE);
        let entries = std::fs::read_to_string(&path)
            .map(|text| text.lines().filter_map(|l| serde_json::from_str::<String>(l).ok()).collect())
            .unwrap_or_default();
        Self { entries, path: Some(path) }
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        Self { entries: Vec::new(), path: None }
    }

    pub fn push(&mut self, text: &str) {
        if text.trim().is_empty() || self.entries.last().is_some_and(|l| l == text) {
            return;
        }
        self.entries.push(text.to_string());
        if self.entries.len() > HISTORY_MAX {
            let drop = self.entries.len() - HISTORY_MAX;
            self.entries.drain(..drop);
        }
        if let Some(path) = &self.path {
            let body: String = self
                .entries
                .iter()
                .filter_map(|l| serde_json::to_string(l).ok())
                .map(|l| l + "\n")
                .collect();
            let _ = std::fs::write(path, body);
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, i: usize) -> Option<&str> {
        self.entries.get(i).map(String::as_str)
    }
}

pub struct Editor {
    text: String,
    /// Byte offset, always on a char boundary.
    cursor: usize,
    kill: String,
    undo: Vec<(String, usize)>,
    history: History,
    /// Index into history while browsing it with Up/Down.
    browsing: Option<usize>,
    draft: String,
    /// Column kept while moving up and down through lines of different length.
    goal_col: Option<usize>,
}

pub struct Layout {
    pub rows: Vec<String>,
    pub cursor_row: usize,
    pub cursor_col: usize,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Editor {
    pub fn new(history: History) -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            kill: String::new(),
            undo: Vec::new(),
            history,
            browsing: None,
            draft: String::new(),
            goal_col: None,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, text: &str) {
        self.snapshot();
        self.text = text.to_string();
        self.cursor = self.text.len();
        self.browsing = None;
    }

    pub fn clear(&mut self) {
        if !self.text.is_empty() {
            self.snapshot();
        }
        self.text.clear();
        self.cursor = 0;
        self.browsing = None;
        self.goal_col = None;
    }

    /// Take the text for sending and remember it in history.
    pub fn take(&mut self) -> String {
        let text = std::mem::take(&mut self.text);
        self.cursor = 0;
        self.browsing = None;
        self.undo.clear();
        self.history.push(&text);
        text
    }

    pub fn remember(&mut self, text: &str) {
        self.history.push(text);
    }

    /// Replace the bytes `start..self.cursor` (the token being completed) with `with`.
    pub fn replace_before_cursor(&mut self, start: usize, with: &str) {
        self.snapshot();
        let start = start.min(self.cursor);
        self.text.replace_range(start..self.cursor, with);
        self.cursor = start + with.len();
    }

    fn snapshot(&mut self) {
        if self.undo.last().map(|(t, _)| t != &self.text).unwrap_or(true) {
            self.undo.push((self.text.clone(), self.cursor));
            if self.undo.len() > 200 {
                self.undo.remove(0);
            }
        }
    }

    pub fn insert_str(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ");
        let text: String = text.chars().filter(|c| !c.is_control() || *c == '\n').collect();
        if text.is_empty() {
            return;
        }
        self.snapshot();
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
        self.browsing = None;
        self.goal_col = None;
    }

    fn insert_char(&mut self, c: char) {
        // Typing a run of characters undoes as one step.
        let word_break = !is_word(c) || self.undo.is_empty();
        if word_break {
            self.snapshot();
        }
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
        self.browsing = None;
        self.goal_col = None;
    }

    fn prev(&self, at: usize) -> usize {
        self.text[..at].char_indices().next_back().map(|(i, _)| i).unwrap_or(0)
    }

    fn next(&self, at: usize) -> usize {
        self.text[at..].chars().next().map(|c| at + c.len_utf8()).unwrap_or(at)
    }

    fn char_before(&self, at: usize) -> Option<char> {
        self.text[..at].chars().next_back()
    }

    fn word_left(&self) -> usize {
        let mut at = self.cursor;
        while let Some(c) = self.char_before(at) {
            if !c.is_whitespace() {
                break;
            }
            at = self.prev(at);
        }
        let word = self.char_before(at).map(is_word).unwrap_or(false);
        while let Some(c) = self.char_before(at) {
            if c.is_whitespace() || is_word(c) != word {
                break;
            }
            at = self.prev(at);
        }
        at
    }

    fn word_right(&self) -> usize {
        let mut at = self.cursor;
        let chars = |at: usize| self.text[at..].chars().next();
        while let Some(c) = chars(at) {
            if !c.is_whitespace() {
                break;
            }
            at = self.next(at);
        }
        let word = chars(at).map(is_word).unwrap_or(false);
        while let Some(c) = chars(at) {
            if c.is_whitespace() || is_word(c) != word {
                break;
            }
            at = self.next(at);
        }
        at
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map(|i| i + 1).unwrap_or(0)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..].find('\n').map(|i| self.cursor + i).unwrap_or(self.text.len())
    }

    fn column(&self) -> usize {
        self.text[self.line_start()..self.cursor].chars().count()
    }

    fn delete_range(&mut self, a: usize, b: usize, keep: bool) {
        if a == b {
            return;
        }
        self.snapshot();
        let removed: String = self.text.drain(a..b).collect();
        if keep {
            self.kill = removed;
        }
        self.cursor = a;
        self.browsing = None;
        self.goal_col = None;
    }

    fn move_to(&mut self, at: usize) {
        self.cursor = at.min(self.text.len());
        self.goal_col = None;
    }

    /// Up/Down inside multi-line text. Returns false at the first/last line.
    fn move_line(&mut self, down: bool) -> bool {
        let start = self.line_start();
        let end = self.line_end();
        let col = self.goal_col.unwrap_or_else(|| self.column());
        let (from, to) = if down {
            if end >= self.text.len() {
                return false;
            }
            let from = end + 1;
            (from, self.text[from..].find('\n').map(|i| from + i).unwrap_or(self.text.len()))
        } else {
            if start == 0 {
                return false;
            }
            let to = start - 1;
            (self.text[..to].rfind('\n').map(|i| i + 1).unwrap_or(0), to)
        };
        let target = self.text[from..to].char_indices().nth(col).map(|(i, _)| from + i).unwrap_or(to);
        self.cursor = target;
        self.goal_col = Some(col);
        true
    }

    fn history_prev(&mut self) -> bool {
        if self.history.len() == 0 {
            return false;
        }
        let next = match self.browsing {
            None => {
                self.draft = self.text.clone();
                self.history.len() - 1
            }
            Some(0) => return true,
            Some(i) => i - 1,
        };
        self.browsing = Some(next);
        self.text = self.history.get(next).unwrap_or("").to_string();
        self.cursor = self.text.len();
        true
    }

    fn history_next(&mut self) -> bool {
        let Some(i) = self.browsing else { return false };
        if i + 1 < self.history.len() {
            self.browsing = Some(i + 1);
            self.text = self.history.get(i + 1).unwrap_or("").to_string();
        } else {
            self.browsing = None;
            self.text = std::mem::take(&mut self.draft);
        }
        self.cursor = self.text.len();
        true
    }

    pub fn newline(&mut self) {
        self.insert_char('\n');
    }

    pub fn handle(&mut self, key: KeyEvent) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Enter if shift || alt || ctrl => self.newline(),
            KeyCode::Enter => {
                // A trailing backslash continues the message on a new line.
                if self.char_before(self.cursor) == Some('\\') {
                    let at = self.prev(self.cursor);
                    self.snapshot();
                    self.text.replace_range(at..self.cursor, "\n");
                    self.cursor = at + 1;
                    return Outcome::Edited;
                }
                let text = self.take();
                return Outcome::Submit(text);
            }
            KeyCode::Char('j') if ctrl && !alt => self.newline(),
            // AltGr arrives as Ctrl+Alt on Windows: those are characters to type.
            KeyCode::Char(c) if ctrl && alt => self.insert_char(c),
            KeyCode::Char('b') if alt => self.move_to(self.word_left()),
            KeyCode::Char('f') if alt => self.move_to(self.word_right()),
            KeyCode::Char('d') if alt => self.delete_range(self.cursor, self.word_right(), true),
            KeyCode::Char(c) if ctrl => match c {
                'a' => self.move_to(self.line_start()),
                'e' => self.move_to(self.line_end()),
                'b' => self.move_to(self.prev(self.cursor)),
                'f' => self.move_to(self.next(self.cursor)),
                'h' => self.delete_range(self.prev(self.cursor), self.cursor, false),
                'w' => self.delete_range(self.word_left(), self.cursor, true),
                'u' => {
                    let start = self.line_start();
                    // At a line start, join with the line above.
                    let start = if start == self.cursor { self.prev(start) } else { start };
                    self.delete_range(start, self.cursor, true)
                }
                'k' => {
                    let end = self.line_end();
                    let end = if end == self.cursor { self.next(end) } else { end };
                    self.delete_range(self.cursor, end, true)
                }
                'y' => {
                    let kill = self.kill.clone();
                    self.insert_str(&kill);
                }
                'z' | '_' => {
                    if let Some((text, cursor)) = self.undo.pop() {
                        self.text = text;
                        self.cursor = cursor.min(self.text.len());
                    }
                }
                'd' if !self.text.is_empty() => self.delete_range(self.cursor, self.next(self.cursor), false),
                _ => return Outcome::Ignored,
            },
            KeyCode::Char(c) => self.insert_char(c),
            KeyCode::Backspace if ctrl || alt => self.delete_range(self.word_left(), self.cursor, true),
            KeyCode::Backspace => self.delete_range(self.prev(self.cursor), self.cursor, false),
            KeyCode::Delete if ctrl || alt => self.delete_range(self.cursor, self.word_right(), true),
            KeyCode::Delete => self.delete_range(self.cursor, self.next(self.cursor), false),
            KeyCode::Left if ctrl || alt => self.move_to(self.word_left()),
            KeyCode::Right if ctrl || alt => self.move_to(self.word_right()),
            KeyCode::Left => self.move_to(self.prev(self.cursor)),
            KeyCode::Right => self.move_to(self.next(self.cursor)),
            KeyCode::Home if ctrl => self.move_to(0),
            KeyCode::End if ctrl => self.move_to(self.text.len()),
            KeyCode::Home => self.move_to(self.line_start()),
            KeyCode::End => self.move_to(self.line_end()),
            KeyCode::Up => {
                if !self.move_line(false) && !self.history_prev() {
                    return Outcome::Ignored;
                }
            }
            KeyCode::Down => {
                if !self.move_line(true) && !self.history_next() {
                    return Outcome::Ignored;
                }
            }
            _ => return Outcome::Ignored,
        }
        Outcome::Edited
    }

    /// Wrap the text into rows of `width - indent` columns and find the cursor.
    pub fn layout(&self, width: usize) -> Layout {
        let avail = width.max(1);
        let mut rows = Vec::new();
        let mut row = String::new();
        let mut row_w = 0;
        let mut cursor = (0, 0);
        let mut placed = false;
        for (i, ch) in self.text.char_indices() {
            if ch == '\n' {
                if i == self.cursor {
                    cursor = (rows.len(), row_w);
                    placed = true;
                }
                rows.push(std::mem::take(&mut row));
                row_w = 0;
                continue;
            }
            let w = ch.width().unwrap_or(0);
            if row_w + w > avail {
                rows.push(std::mem::take(&mut row));
                row_w = 0;
            }
            if i == self.cursor {
                cursor = (rows.len(), row_w);
                placed = true;
            }
            row.push(ch);
            row_w += w;
        }
        if !placed {
            if row_w >= avail {
                rows.push(std::mem::take(&mut row));
                row_w = 0;
            }
            cursor = (rows.len(), row_w);
        }
        rows.push(row);
        Layout { rows, cursor_row: cursor.0, cursor_col: cursor.1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn mods(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, m)
    }

    fn typed(text: &str) -> Editor {
        let mut e = Editor::new(History::memory());
        for c in text.chars() {
            e.handle(key(KeyCode::Char(c)));
        }
        e
    }

    #[test]
    fn types_moves_and_deletes() {
        let mut e = typed("hello world");
        e.handle(key(KeyCode::Left));
        e.handle(key(KeyCode::Backspace));
        assert_eq!(e.text(), "hello word");
        e.handle(key(KeyCode::Home));
        e.handle(key(KeyCode::Delete));
        assert_eq!(e.text(), "ello word");
        e.handle(mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert_eq!(e.cursor(), e.text().len());
    }

    #[test]
    fn word_motions_and_kills() {
        let mut e = typed("cargo test --all");
        e.handle(mods(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(&e.text()[e.cursor()..], "all");
        e.handle(mods(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(&e.text()[e.cursor()..], "--all");
        e.handle(mods(KeyCode::Right, KeyModifiers::ALT));
        assert_eq!(&e.text()[e.cursor()..], "all");
        e.handle(mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        e.handle(mods(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(e.text(), "cargo test --");
        e.handle(mods(KeyCode::Backspace, KeyModifiers::ALT));
        assert_eq!(e.text(), "cargo test ");
        e.handle(mods(KeyCode::Char('a'), KeyModifiers::CONTROL));
        e.handle(mods(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert_eq!(e.text(), "");
        e.handle(mods(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert_eq!(e.text(), "cargo test ");
        e.handle(mods(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.text(), "");
    }

    #[test]
    fn newlines_and_submit() {
        let mut e = typed("a");
        e.handle(mods(KeyCode::Enter, KeyModifiers::SHIFT));
        e.handle(key(KeyCode::Char('b')));
        e.handle(mods(KeyCode::Enter, KeyModifiers::ALT));
        e.handle(mods(KeyCode::Char('j'), KeyModifiers::CONTROL));
        e.handle(key(KeyCode::Char('c')));
        e.handle(key(KeyCode::Char('\\')));
        assert_eq!(e.handle(key(KeyCode::Enter)), Outcome::Edited);
        e.handle(key(KeyCode::Char('d')));
        assert_eq!(e.text(), "a\nb\n\nc\nd");
        assert_eq!(e.handle(key(KeyCode::Enter)), Outcome::Submit("a\nb\n\nc\nd".into()));
        assert!(e.is_empty());
    }

    #[test]
    fn altgr_characters_are_typed() {
        let mut e = typed("me");
        e.handle(mods(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT));
        assert_eq!(e.text(), "me@");
    }

    #[test]
    fn up_down_move_lines_then_browse_history() {
        let mut e = Editor::new(History::memory());
        e.remember("first");
        e.remember("second");
        e.insert_str("draft");
        assert_eq!(e.handle(key(KeyCode::Up)), Outcome::Edited);
        assert_eq!(e.text(), "second");
        e.handle(key(KeyCode::Up));
        assert_eq!(e.text(), "first");
        e.handle(key(KeyCode::Down));
        e.handle(key(KeyCode::Down));
        assert_eq!(e.text(), "draft");
        assert_eq!(e.handle(key(KeyCode::Down)), Outcome::Ignored);

        let mut e = typed("long line\nab");
        e.handle(key(KeyCode::Up));
        assert_eq!(e.cursor(), 2);
        e.handle(key(KeyCode::End));
        e.handle(key(KeyCode::Down));
        assert_eq!(e.cursor(), e.text().len());
    }

    #[test]
    fn paste_normalises_line_endings_and_tabs() {
        let mut e = Editor::new(History::memory());
        e.insert_str("a\r\nb\tc\x1b");
        assert_eq!(e.text(), "a\nb    c");
    }

    #[test]
    fn layout_wraps_and_places_the_cursor() {
        let e = typed("abcdef");
        let l = e.layout(4);
        assert_eq!(l.rows, vec!["abcd", "ef"]);
        assert_eq!((l.cursor_row, l.cursor_col), (1, 2));
        let e = typed("abcd");
        let l = e.layout(4);
        assert_eq!(l.rows, vec!["abcd", ""]);
        assert_eq!((l.cursor_row, l.cursor_col), (1, 0));
        let mut e = typed("ab\ncd");
        e.handle(key(KeyCode::Up));
        let l = e.layout(10);
        assert_eq!(l.rows, vec!["ab", "cd"]);
        assert_eq!((l.cursor_row, l.cursor_col), (0, 2));
    }

    #[test]
    fn history_persists_as_json_lines() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = History::load(dir.path());
        h.push("one\ntwo");
        h.push("one\ntwo");
        h.push("three");
        let again = History::load(dir.path());
        assert_eq!(again.len(), 2);
        assert_eq!(again.get(0), Some("one\ntwo"));
        let raw = std::fs::read_to_string(dir.path().join(HISTORY_FILE)).unwrap();
        assert_eq!(raw.lines().next(), Some("\"one\\ntwo\""));
    }
}
