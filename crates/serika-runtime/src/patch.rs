use crate::error::{Error, Result};

/// Apply a unified diff. Each file section is applied independently.
/// A hunk that does not match the current file is rejected, not forced.
pub fn apply_unified_diff(original: &str, patch: &str) -> Result<String> {
    let hunks = parse_hunks(patch)?;
    if hunks.is_empty() {
        return Err(Error::msg("the patch did not contain any hunks"));
    }
    let mut lines = to_lines(original);
    // Apply from the bottom so earlier line numbers stay valid when possible.
    // We still search, because models often get the line numbers slightly wrong.
    for hunk in hunks.into_iter().rev() {
        apply_hunk(&mut lines, &hunk)?;
    }
    Ok(from_lines(&lines, original.ends_with('\n') || original.is_empty()))
}

struct Hunk {
    old: Vec<String>,
    new: Vec<String>,
    hint: usize,
}

fn parse_hunks(patch: &str) -> Result<Vec<Hunk>> {
    let mut hunks = Vec::new();
    let mut current: Option<Hunk> = None;
    // The final newline of the patch is a terminator, not a blank context line.
    let patch = patch.trim_end_matches(['\n', '\r']);
    for raw in patch.split('\n') {
        let line = raw.trim_end_matches('\r');
        if line.starts_with("@@") {
            if let Some(hunk) = current.take() {
                hunks.push(hunk);
            }
            current = Some(Hunk {
                old: Vec::new(),
                new: Vec::new(),
                hint: hint_line(line),
            });
            continue;
        }
        if line.starts_with("---") || line.starts_with("+++") || line.starts_with("diff ") || line.starts_with("index ") {
            continue;
        }
        let Some(hunk) = current.as_mut() else {
            continue;
        };
        if let Some(text) = line.strip_prefix('-') {
            hunk.old.push(text.to_string());
        } else if let Some(text) = line.strip_prefix('+') {
            hunk.new.push(text.to_string());
        } else if let Some(text) = line.strip_prefix(' ') {
            hunk.old.push(text.to_string());
            hunk.new.push(text.to_string());
        } else if line.is_empty() && !hunk.old.is_empty() {
            // A blank context line is represented as " ".
            hunk.old.push(String::new());
            hunk.new.push(String::new());
        }
    }
    if let Some(hunk) = current {
        hunks.push(hunk);
    }
    Ok(hunks)
}

fn hint_line(header: &str) -> usize {
    // @@ -12,3 +12,4 @@
    let Some(start) = header.find('-') else {
        return 0;
    };
    let rest = &header[start + 1..];
    let number: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    number.parse::<usize>().unwrap_or(1).saturating_sub(1)
}

fn apply_hunk(lines: &mut Vec<String>, hunk: &Hunk) -> Result<()> {
    if hunk.old.is_empty() && hunk.new.is_empty() {
        return Err(Error::msg("empty hunk"));
    }
    if hunk.old.is_empty() {
        let at = hunk.hint.min(lines.len());
        for (offset, line) in hunk.new.iter().enumerate() {
            lines.insert(at + offset, line.clone());
        }
        return Ok(());
    }
    let at = find_span(lines, &hunk.old, hunk.hint).ok_or_else(|| {
        Error::msg("patch context did not match the file. Read the file and retry with the current text.")
    })?;
    lines.splice(at..at + hunk.old.len(), hunk.new.iter().cloned());
    Ok(())
}

fn find_span(lines: &[String], needle: &[String], hint: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(hint.min(lines.len()));
    }
    if needle.len() > lines.len() {
        return None;
    }
    // Search outward from the line number in the header, so a context block that
    // appears more than once resolves to the occurrence the patch was written for.
    let last = lines.len() - needle.len();
    let hint = hint.min(last);
    let matches = |start: usize| lines[start..start + needle.len()] == needle[..];
    for distance in 0..=last {
        let below = hint + distance;
        if below <= last && matches(below) {
            return Some(below);
        }
        if distance > 0 && distance <= hint && matches(hint - distance) {
            return Some(hint - distance);
        }
        if below > last && distance > hint {
            break;
        }
    }
    None
}

fn to_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let trimmed = text.strip_suffix('\n').unwrap_or(text);
    trimmed.split('\n').map(str::to_string).collect()
}

fn from_lines(lines: &[String], trailing_newline: bool) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let mut text = lines.join("\n");
    if trailing_newline {
        text.push('\n');
    }
    text
}

/// Exact search/replace. `all` is required when the search text appears more than once.
pub fn replace_exact(original: &str, search: &str, replace: &str, all: bool) -> Result<String> {
    if search.is_empty() {
        return Err(Error::msg("search text is empty. Use write_file to create a file."));
    }
    let count = original.matches(search).count();
    if count == 0 {
        return Err(Error::msg(
            "search text was not found. Read the file and copy the text exactly.",
        ));
    }
    if count > 1 && !all {
        return Err(Error::msg(format!(
            "search text matched {count} places. Include more context, or set all to true."
        )));
    }
    Ok(if all {
        original.replace(search, replace)
    } else {
        original.replacen(search, replace, 1)
    })
}

/// `replace_exact`, forgiving the differences a model cannot see: CRLF against LF line ends and
/// trailing spaces. A unique match found that way is applied (the note says so). When nothing
/// matches, the error shows the lines that come closest, with line numbers, so the model can
/// copy the real text instead of guessing again.
pub fn replace_flexible(original: &str, search: &str, replace: &str, all: bool) -> Result<(String, Option<String>)> {
    match replace_exact(original, search, replace, all) {
        Ok(updated) => return Ok((updated, None)),
        Err(err) if !err.to_string().starts_with("search text was not found") => return Err(err),
        Err(_) => {}
    }
    let crlf = original.contains("\r\n");
    // Same text, the file's own line ends.
    if crlf && !search.contains("\r\n") {
        let search_crlf = search.replace('\n', "\r\n");
        let replace_crlf = replace.replace('\n', "\r\n");
        if let Ok(updated) = replace_exact(original, &search_crlf, &replace_crlf, all) {
            return Ok((updated, None));
        }
    }
    // Line by line, ignoring trailing whitespace.
    let lines: Vec<&str> = original.split_inclusive('\n').collect();
    let wanted: Vec<&str> = search.trim_end_matches(['\n', '\r']).split('\n').map(|l| l.trim_end()).collect();
    if !wanted.is_empty() && wanted.iter().any(|l| !l.is_empty()) {
        let matches: Vec<usize> = (0..lines.len().saturating_sub(wanted.len() - 1))
            .filter(|&start| wanted.iter().enumerate().all(|(k, w)| lines[start + k].trim_end() == *w))
            .collect();
        if matches.len() == 1 || (all && !matches.is_empty()) {
            let newline = if crlf { "\r\n" } else { "\n" };
            let mut replacement = replace.trim_end_matches(['\n', '\r']).replace("\r\n", "\n").replace('\n', newline);
            let mut out = String::new();
            let mut at = 0;
            for &start in &matches {
                if start < at {
                    continue;
                }
                out.push_str(&lines[at..start].concat());
                let last = lines[start + wanted.len() - 1];
                // Keep the line end the replaced block had.
                if last.ends_with('\n') {
                    replacement.push_str(newline);
                }
                out.push_str(&replacement);
                if last.ends_with('\n') {
                    replacement.truncate(replacement.len() - newline.len());
                }
                at = start + wanted.len();
            }
            out.push_str(&lines[at..].concat());
            return Ok((out, Some("matched after ignoring trailing spaces and line endings".into())));
        }
        if matches.len() > 1 {
            return Err(Error::msg(format!(
                "search text matched {} places (ignoring trailing spaces). Include more context, or set all to true.",
                matches.len()
            )));
        }
    }
    Err(Error::msg(format!(
        "search text was not found. Copy it exactly from the file, or read the file again.{}",
        nearest_lines(original, search)
    )))
}

/// The lines of `original` closest to the start of `search`, numbered, for an error message.
fn nearest_lines(original: &str, search: &str) -> String {
    let Some(probe) = search.lines().map(str::trim).find(|l| l.len() >= 3) else {
        return String::new();
    };
    let words: Vec<&str> = probe.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| w.len() > 1).collect();
    let lines: Vec<&str> = original.lines().collect();
    let score = |line: &str| -> usize {
        let line = line.trim();
        if line == probe {
            return 1000;
        }
        if !line.is_empty() && (line.contains(probe) || probe.contains(line)) {
            return 500 + line.len().min(probe.len());
        }
        words.iter().filter(|w| line.contains(**w)).map(|w| w.len()).sum()
    };
    let Some((best, best_score)) = lines.iter().enumerate().map(|(i, l)| (i, score(l))).max_by_key(|&(_, s)| s) else {
        return String::new();
    };
    if best_score < 4 {
        return String::new();
    }
    let from = best.saturating_sub(2);
    let to = (best + 3 + search.lines().count().min(6)).min(lines.len());
    let shown: Vec<String> = (from..to).map(|i| format!("{:>5}| {}", i + 1, lines[i])).collect();
    format!("\nClosest lines in the file:\n{}", shown.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_unique_text_and_rejects_ambiguity() {
        let updated = replace_exact("alpha beta alpha", "beta", "gamma", false).unwrap();
        assert_eq!(updated, "alpha gamma alpha");
        assert!(replace_exact("alpha alpha", "alpha", "b", false).is_err());
        assert_eq!(replace_exact("alpha alpha", "alpha", "b", true).unwrap(), "b b");
    }

    #[test]
    fn applies_a_unified_hunk_with_a_wrong_line_number() {
        let original = "one\ntwo\nthree\n";
        let patch = "--- a/f\n+++ b/f\n@@ -40,1 +40,1 @@\n-two\n+TWO\n";
        let updated = apply_unified_diff(original, patch).unwrap();
        assert_eq!(updated, "one\nTWO\nthree\n");
    }

    #[test]
    fn rejects_a_hunk_that_does_not_match() {
        let original = "one\ntwo\n";
        let patch = "@@ -1,1 +1,1 @@\n-missing\n+nope\n";
        assert!(apply_unified_diff(original, patch).is_err());
    }

    #[test]
    fn repeated_context_resolves_near_the_header_line() {
        let original = "x\nsame\ny\nx\nsame\ny\n";
        let patch = "@@ -5,1 +5,1 @@\n-same\n+changed\n";
        let updated = apply_unified_diff(original, patch).unwrap();
        assert_eq!(updated, "x\nsame\ny\nx\nchanged\ny\n");
    }

    #[test]
    fn applies_two_hunks_and_keeps_blank_context() {
        let original = "a\n\nb\nc\nd\ne\n";
        let patch = "--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@\n a\n\n-b\n+B\n@@ -5,2 +5,2 @@\n d\n-e\n+E\n";
        let updated = apply_unified_diff(original, patch).unwrap();
        assert_eq!(updated, "a\n\nB\nc\nd\nE\n");
    }
    #[test]
    fn forgives_line_endings_and_trailing_spaces() {
        let file = "fn a() {\r\n    let x = 1;  \r\n}\r\n";
        let (updated, note) = replace_flexible(file, "    let x = 1;\n", "    let x = 2;\n", false).unwrap();
        assert_eq!(updated, "fn a() {\r\n    let x = 2;\r\n}\r\n");
        assert!(note.is_some());
        let (exact, note) = replace_flexible("a b c", "b", "B", false).unwrap();
        assert_eq!(exact, "a B c");
        assert!(note.is_none());
    }

    #[test]
    fn a_miss_shows_the_closest_lines() {
        let file = "one\nfn compute(total: u32) -> u32 {\n    total * 2\n}\n";
        let err = replace_flexible(file, "fn compute(total: i32) -> i32 {", "x", false).unwrap_err().to_string();
        assert!(err.contains("Closest lines"), "{err}");
        assert!(err.contains("    2| fn compute(total: u32)"), "{err}");
    }

}
