//! Completion for the prompt: slash commands and `@path` file mentions.

use std::path::{Path, PathBuf};

pub struct Command {
    pub name: &'static str,
    pub args: &'static str,
    pub help: &'static str,
    /// Runs as soon as it is picked from the menu (nothing to type after it).
    pub instant: bool,
}

const fn cmd(name: &'static str, args: &'static str, help: &'static str, instant: bool) -> Command {
    Command { name, args, help, instant }
}

pub const COMMANDS: &[Command] = &[
    cmd("/model", "[id]", "switch model, even mid-chat", true),
    cmd("/permissions", "[mode]", "what Serika may do without asking", true),
    cmd("/new", "", "start a fresh conversation", true),
    cmd("/clear", "", "clear the screen and start fresh", true),
    cmd("/resume", "[id]", "continue a saved conversation", true),
    cmd("/compact", "", "summarise the chat and continue from the summary", true),
    cmd("/undo", "", "take back the last message and its file changes", true),
    cmd("/retry", "", "ask again for a new reply to your last message", true),
    cmd("/diff", "", "show uncommitted changes", true),
    cmd("/review", "[focus]", "ask Serika to review your changes", false),
    cmd("/usage", "", "your Serika and subscription limits", true),
    cmd("/status", "", "model, folder, permissions, account, session", true),
    cmd("/provider", "", "Claude Code and Codex: sign-in, models, limits", true),
    cmd("/effort", "[level]", "reasoning effort for Claude Code and Codex", true),
    cmd("/copy", "", "copy the last reply to the clipboard", true),
    cmd("/export", "[file]", "save this conversation as Markdown", false),
    cmd("/rename", "<title>", "rename this conversation", false),
    cmd("/stats", "", "messages, tools, files changed, models used", true),
    cmd("/init", "", "write SERIKA.md with notes about this project", true),
    cmd("/attach", "<path>", "attach a file or image to the next message", false),
    cmd("/queue", "[clear]", "messages waiting to be sent", true),
    cmd("/expand", "", "full output of the last tools (Ctrl+O)", true),
    cmd("/browser", "<url|on|off|close>", "open a page in Serika's browser", false),
    cmd("/theme", "[name]", "violet, ocean, sunset, forest, mono", true),
    cmd("/doctor", "", "check the install and connection", true),
    cmd("/login", "", "sign in to Serika", true),
    cmd("/logout", "", "sign out of Serika", true),
    cmd("/help", "", "commands and keys", true),
    cmd("/exit", "", "leave Serika Code", true),
];

/// Other names a command answers to.
pub fn canonical(name: &str) -> &str {
    match name {
        "/quit" | "/q" => "/exit",
        "/models" => "/model",
        "/sessions" => "/resume",
        "/approvals" => "/permissions",
        "/providers" => "/provider",
        "/?" => "/help",
        other => other,
    }
}

pub fn find(name: &str) -> Option<&'static Command> {
    let name = canonical(name);
    COMMANDS.iter().find(|c| c.name == name)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: String,
    pub detail: String,
    /// Text that replaces the token being completed.
    pub insert: String,
    /// Character positions in `label` that matched, for highlighting.
    pub hits: Vec<usize>,
}

/// Commands for a `/query` typed at the start of the prompt.
pub fn commands(query: &str) -> Vec<Item> {
    let q = query.trim_start_matches('/').to_ascii_lowercase();
    let mut scored: Vec<(i64, usize, &Command, Vec<usize>)> = COMMANDS
        .iter()
        .enumerate()
        .filter_map(|(order, c)| {
            let name = &c.name[1..];
            if q.is_empty() {
                return Some((0, order, c, Vec::new()));
            }
            if name.starts_with(&q) {
                return Some((10_000 - name.len() as i64, order, c, (1..=q.chars().count()).collect()));
            }
            fuzzy(&q, name).map(|(score, hits)| (score, order, c, hits.into_iter().map(|h| h + 1).collect()))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .map(|(_, _, c, hits)| Item {
            label: c.name.to_string(),
            detail: if c.args.is_empty() { c.help.to_string() } else { format!("{}  {}", c.args, c.help) },
            insert: c.name.to_string(),
            hits,
        })
        .collect()
}

/// Subsequence match of `query` in `text` (both compared case-insensitively). Higher is
/// better: consecutive runs, matches at word starts, and short texts score more.
pub fn fuzzy(query: &str, text: &str) -> Option<(i64, Vec<usize>)> {
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    let t: Vec<char> = text.chars().collect();
    let lower: Vec<char> = t.iter().map(|c| c.to_ascii_lowercase()).collect();
    let q: Vec<char> = query.chars().map(|c| c.to_ascii_lowercase()).collect();
    let mut hits = Vec::with_capacity(q.len());
    let mut score: i64 = 0;
    let mut ti = 0;
    let mut last: Option<usize> = None;
    for qc in &q {
        let mut found = None;
        while ti < lower.len() {
            if lower[ti] == *qc {
                found = Some(ti);
                ti += 1;
                break;
            }
            ti += 1;
        }
        let at = found?;
        let boundary = at == 0 || matches!(t[at - 1], '/' | '\\' | '_' | '-' | '.' | ' ') || (t[at].is_uppercase() && t[at - 1].is_lowercase());
        score += 10;
        if boundary {
            score += 25;
        }
        if last.is_some_and(|l| l + 1 == at) {
            score += 30;
        } else if let Some(l) = last {
            score -= (at - l) as i64;
        }
        hits.push(at);
        last = Some(at);
    }
    score -= t.len() as i64 / 4;
    Some((score, hits))
}

/// Project files for `@` mentions, listed once on first use.
pub struct FileIndex {
    files: Vec<String>,
}

impl FileIndex {
    pub fn load(project: &Path, exclusions: &[String]) -> Self {
        let mut files: Vec<String> = serika_runtime::workspace::list_files(project, exclusions, Some(12))
            .map(|list| list.into_iter().take(50_000).map(|f| f.relative.replace('\\', "/")).collect())
            .unwrap_or_default();
        // Folders are worth mentioning too.
        let mut dirs: Vec<String> = Vec::new();
        for f in &files {
            let mut path = f.as_str();
            while let Some((parent, _)) = path.rsplit_once('/') {
                dirs.push(format!("{parent}/"));
                path = parent;
            }
        }
        dirs.sort();
        dirs.dedup();
        files.extend(dirs);
        Self { files }
    }

    #[cfg(test)]
    pub fn from_list(files: &[&str]) -> Self {
        Self { files: files.iter().map(|s| s.to_string()).collect() }
    }

    /// Best matches for the text after `@`. The file name counts more than its folders.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Item> {
        let mut scored: Vec<(i64, &String, Vec<usize>)> = Vec::new();
        for path in &self.files {
            if query.is_empty() {
                if !path.contains('/') || path.ends_with('/') && path.matches('/').count() == 1 {
                    scored.push((-(path.len() as i64), path, Vec::new()));
                }
                continue;
            }
            let trimmed = path.trim_end_matches('/');
            let name_at = trimmed.rfind('/').map(|i| i + 1).unwrap_or(0);
            let name = &trimmed[name_at..];
            let name_offset = trimmed[..name_at].chars().count();
            let in_name = fuzzy(query, name).map(|(s, h)| (s + 40, h.into_iter().map(|i| i + name_offset).collect::<Vec<_>>()));
            let whole = fuzzy(query, path);
            let best = match (in_name, whole) {
                (Some(a), Some(b)) => Some(if a.0 >= b.0 { a } else { b }),
                (a, b) => a.or(b),
            };
            if let Some((mut score, hits)) = best {
                if name.eq_ignore_ascii_case(query) {
                    score += 100;
                }
                scored.push((score, path, hits));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.len().cmp(&b.1.len())).then(a.1.cmp(b.1)));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, path, hits)| Item {
                label: path.clone(),
                detail: String::new(),
                insert: format!("@{}", quote_path(path)),
                hits,
            })
            .collect()
    }
}

/// Paths with spaces are quoted so they stay one mention.
pub fn quote_path(path: &str) -> String {
    if path.contains(' ') {
        format!("\"{path}\"")
    } else {
        path.to_string()
    }
}

/// Files named with `@path` in a message, resolved inside the project.
pub fn mentioned_files(project: &Path, text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('@') {
        let before_ok = at == 0 || rest[..at].ends_with(|c: char| c.is_whitespace() || c == '(');
        let after = &rest[at + 1..];
        let (token, len) = if let Some(inner) = after.strip_prefix('"') {
            match inner.find('"') {
                Some(end) => (inner[..end].to_string(), end + 2),
                None => (String::new(), 1),
            }
        } else {
            let end = after.find(|c: char| c.is_whitespace() || c == ',' || c == ')' || c == ';').unwrap_or(after.len());
            (after[..end].trim_end_matches(['.', ':', '!', '?']).to_string(), end)
        };
        if before_ok && !token.is_empty() {
            let path = project.join(&token);
            if path.is_file() && !out.contains(&path) {
                out.push(path);
            }
        }
        rest = &after[len.min(after.len())..];
    }
    // Absolute image paths dropped into the terminal count too.
    for raw in text.split_whitespace() {
        let token = raw.trim_matches(|c| c == '"' || c == '\'');
        let path = PathBuf::from(token);
        let image = matches!(
            path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
            Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
        );
        if image && path.is_absolute() && path.is_file() && !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_menu_prefers_prefix_then_fuzzy() {
        let items = commands("/mo");
        assert_eq!(items[0].label, "/model");
        let items = commands("/rsm");
        assert_eq!(items[0].label, "/resume");
        assert!(commands("/zzz").is_empty());
        assert_eq!(commands("/").len(), COMMANDS.len());
        assert_eq!(find("/quit").map(|c| c.name), Some("/exit"));
        assert_eq!(find("/sessions").map(|c| c.name), Some("/resume"));
    }

    #[test]
    fn fuzzy_rewards_runs_and_word_starts() {
        let (a, _) = fuzzy("main", "src/main.rs").unwrap();
        let (b, _) = fuzzy("main", "src/my_animation.rs").unwrap();
        assert!(a > b);
        assert!(fuzzy("xyz", "src/main.rs").is_none());
        assert_eq!(fuzzy("mr", "main.rs").unwrap().1, vec![0, 5]);
    }

    #[test]
    fn file_search_ranks_names_first() {
        let index = FileIndex::from_list(&["src/chat.rs", "docs/chatting/guide.md", "src/main.rs", "my dir/a b.txt"]);
        let hits = index.search("chat", 5);
        assert_eq!(hits[0].label, "src/chat.rs");
        assert_eq!(hits[0].insert, "@src/chat.rs");
        let hits = index.search("a b", 5);
        assert_eq!(hits[0].insert, "@\"my dir/a b.txt\"");
    }

    #[test]
    fn finds_mentioned_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "x").unwrap();
        std::fs::create_dir(dir.path().join("sp ace")).unwrap();
        std::fs::write(dir.path().join("sp ace").join("b.md"), "y").unwrap();
        let found = mentioned_files(dir.path(), "look at @a.rs, and @\"sp ace/b.md\" but not me@a.rs or @missing.rs");
        assert_eq!(found, vec![dir.path().join("a.rs"), dir.path().join("sp ace/b.md")]);
    }
}
