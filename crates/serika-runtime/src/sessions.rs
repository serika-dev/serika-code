use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection};

use crate::error::{Error, Result};
use crate::permissions::PermissionMode;

#[derive(Debug, Clone, Default)]
pub struct SessionSummary {
    pub id: String,
    pub project_path: String,
    pub title: String,
    pub model_id: String,
    pub permission: String,
    pub updated_at: i64,
    pub created_at: i64,
    /// When the user settled the thread (dealt with it). Cleared by their next message.
    pub settled_at: Option<i64>,
    /// Pinned threads stay at the top of their project.
    pub pinned_at: Option<i64>,
    /// Hidden until this time (seconds), unless something needs the user first.
    pub snoozed_until: Option<i64>,
    /// When the user last had the thread open; newer activity is unread.
    pub seen_at: Option<i64>,
}

/// About `width` characters of `text` around the first case-insensitive match of `needle`,
/// on one line, with … where it was cut. None when it does not occur.
fn snippet_around(text: &str, needle: &str, width: usize) -> Option<String> {
    let lower: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let chars: Vec<char> = text.chars().collect();
    if lower.len() != chars.len() {
        // A character whose lowercase form is longer; fall back to a plain search.
        let at = text.to_lowercase().find(&needle.to_lowercase())?;
        let start = text[..at.min(text.len())].chars().count();
        return Some(cut(&chars, start, needle.chars().count(), width));
    }
    let wanted: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    let start = (0..lower.len().saturating_sub(wanted.len() - 1)).find(|&i| lower[i..i + wanted.len()] == wanted[..])?;
    Some(cut(&chars, start, wanted.len(), width))
}

fn cut(chars: &[char], start: usize, len: usize, width: usize) -> String {
    let lead = width.saturating_sub(len) / 3;
    let from = start.saturating_sub(lead);
    let to = (from + width).min(chars.len());
    let mut out: String = chars[from..to].iter().collect();
    out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if from > 0 {
        out.insert(0, '…');
    }
    if to < chars.len() {
        out.push('…');
    }
    out
}

const SUMMARY_COLUMNS: &str = "id, project_path, title, model_id, permission, updated_at, created_at, settled_at, pinned_at, snoozed_until, seen_at";

fn summary_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionSummary> {
    Ok(SessionSummary {
        id: row.get(0)?,
        project_path: row.get(1)?,
        title: row.get(2)?,
        model_id: row.get(3)?,
        permission: row.get(4)?,
        updated_at: row.get(5)?,
        created_at: row.get(6)?,
        settled_at: row.get(7)?,
        pinned_at: row.get(8)?,
        snoozed_until: row.get(9)?,
        seen_at: row.get(10)?,
    })
}

#[derive(Debug, Clone)]
pub struct StoredMessage {
    pub id: i64,
    pub role: String,
    pub content: String,
    pub reasoning: Option<String>,
    /// JSON list of `attachments::Attachment` for a user message.
    pub attachments: Option<String>,
    /// The model the chat was using when this message was written.
    pub model: Option<String>,
    pub created_at: i64,
}

pub struct RewindOutcome {
    pub prompt: String,
    /// JSON list of the attachments the rewound message carried.
    pub attachments: Option<String>,
    pub restored_files: usize,
}

/// A fresh chat id, in the same form the agent uses.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Tool results, and a nudge to keep going, travel back to the model as user messages.
/// They are not turns the user wrote.
pub fn is_tool_result(role: &str, content: &str) -> bool {
    role == "user" && (content.starts_with("Tool results:\n") || content.starts_with("Continue:\n"))
}

#[derive(Debug, Clone)]
pub struct ToolRun {
    pub name: String,
    pub arguments: String,
    pub output: String,
    pub ok: bool,
    pub created_at: i64,
}

pub struct SessionStore {
    conn: Mutex<Connection>,
}

impl SessionStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        // The desktop app, the CLI and sub-agents share this file. Wait for another writer to
        // finish instead of failing at once with "database is locked".
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                project_path TEXT NOT NULL,
                title TEXT NOT NULL,
                model_id TEXT NOT NULL,
                permission TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                reasoning TEXT,
                created_at INTEGER NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS tool_runs (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                name TEXT NOT NULL,
                arguments TEXT NOT NULL,
                output TEXT NOT NULL,
                ok INTEGER NOT NULL,
                created_at INTEGER NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS changes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                path TEXT NOT NULL,
                diff TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS projects (
                path TEXT PRIMARY KEY,
                last_opened INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                message_id INTEGER NOT NULL,
                path TEXT NOT NULL,
                existed INTEGER NOT NULL,
                content BLOB,
                UNIQUE(session_id, message_id, path)
             );
             CREATE TABLE IF NOT EXISTS provider_sessions (
                session_id TEXT NOT NULL,
                provider TEXT NOT NULL,
                provider_session TEXT NOT NULL,
                PRIMARY KEY(session_id, provider),
                FOREIGN KEY(session_id) REFERENCES sessions(id) ON DELETE CASCADE
             );
             CREATE INDEX IF NOT EXISTS messages_session ON messages(session_id);
             CREATE INDEX IF NOT EXISTS snapshots_session ON snapshots(session_id, message_id);
             CREATE INDEX IF NOT EXISTS tool_runs_session ON tool_runs(session_id);
             CREATE INDEX IF NOT EXISTS changes_session ON changes(session_id);
             CREATE INDEX IF NOT EXISTS sessions_updated ON sessions(updated_at);",
        )?;
        let _ = conn.execute("ALTER TABLE messages ADD COLUMN reasoning TEXT", []);
        let _ = conn.execute("ALTER TABLE messages ADD COLUMN attachments TEXT", []);
        let _ = conn.execute("ALTER TABLE messages ADD COLUMN model TEXT", []);
        let _ = conn.execute("ALTER TABLE provider_sessions ADD COLUMN synced_through INTEGER", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN parent_id TEXT", []);
        // Thread inbox: settled, pinned, snoozed, and last seen (all unix seconds, NULL when unset).
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN settled_at INTEGER", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN pinned_at INTEGER", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN snoozed_until INTEGER", []);
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN seen_at INTEGER", []);
        // The serika.dev character the agent plays in the chat (JSON, NULL for none).
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN persona TEXT", []);
        // Folders: pinned to the top of the sidebar, and an optional display name.
        let _ = conn.execute("ALTER TABLE projects ADD COLUMN pinned_at INTEGER", []);
        let _ = conn.execute("ALTER TABLE projects ADD COLUMN alias TEXT", []);
        let _ = conn.execute("ALTER TABLE projects ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0", []);
        // Where the folder sits in the sidebar when you arranged them by hand (NULL: never placed).
        let _ = conn.execute("ALTER TABLE projects ADD COLUMN sort_order INTEGER", []);
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn integrity_ok(&self) -> Result<bool> {
        let conn = self.lock();
        let status: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        Ok(status == "ok")
    }

    pub fn purge_expired(&self, retention_days: u32) -> Result<usize> {
        if retention_days == 0 {
            return Ok(0);
        }
        let cutoff = now_secs() - i64::from(retention_days) * 86_400;
        let conn = self.lock();
        let count = conn.execute("DELETE FROM sessions WHERE updated_at < ?1", params![cutoff])?;
        Ok(count)
    }

    pub fn create(
        &self,
        id: &str,
        project: &Path,
        title: &str,
        model_id: &str,
        permission: PermissionMode,
    ) -> Result<()> {
        let now = now_secs();
        let project = project.to_string_lossy().to_string();
        let conn = self.lock();
        conn.execute(
            "INSERT INTO sessions (id, project_path, title, model_id, permission, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![id, project, title, model_id, permission.as_str(), now],
        )?;
        conn.execute(
            "INSERT INTO projects (path, last_opened, hidden) VALUES (?1, ?2, 0)
             ON CONFLICT(path) DO UPDATE SET last_opened = excluded.last_opened, hidden = 0",
            params![project, now],
        )?;
        Ok(())
    }

    pub fn touch(&self, id: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now_secs(), id],
        )?;
        Ok(())
    }

    pub fn rename(&self, id: &str, title: &str) -> Result<()> {
        let conn = self.lock();
        let count = conn.execute(
            "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
            params![title, now_secs(), id],
        )?;
        if count == 0 {
            return Err(Error::msg("session not found"));
        }
        Ok(())
    }

    pub fn relocate_project(&self, id: &str, project: &Path) -> Result<()> {
        let now = now_secs();
        let project = project.to_string_lossy().to_string();
        let conn = self.lock();
        let count = conn.execute(
            "UPDATE sessions SET project_path = ?1, updated_at = ?2 WHERE id = ?3",
            params![project, now, id],
        )?;
        if count == 0 {
            return Err(Error::msg("session not found"));
        }
        conn.execute(
            "INSERT INTO projects (path, last_opened, hidden) VALUES (?1, ?2, 0)
             ON CONFLICT(path) DO UPDATE SET last_opened = excluded.last_opened, hidden = 0",
            params![project, now],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let conn = self.lock();
        let count = conn.execute("DELETE FROM sessions WHERE id = ?1", params![id])?;
        if count == 0 {
            return Err(Error::msg("session not found"));
        }
        // Sub-agent chats go with their parent.
        conn.execute("DELETE FROM sessions WHERE parent_id = ?1", params![id])?;
        Ok(())
    }

    pub fn list(&self, project: Option<&Path>) -> Result<Vec<SessionSummary>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            &format!("SELECT {SUMMARY_COLUMNS} FROM sessions WHERE parent_id IS NULL ORDER BY updated_at DESC LIMIT 400"),
        )?;
        let rows = stmt.query_map([], summary_from_row)?;
        let mut sessions = Vec::new();
        let wanted = project.map(|path| {
            dunce::canonicalize(path)
                .unwrap_or_else(|_| path.to_path_buf())
                .to_string_lossy()
                .to_string()
        });
        for row in rows {
            let row = row?;
            if let Some(wanted) = &wanted {
                let matches = if cfg!(windows) {
                    row.project_path
                        .replace('/', "\\")
                        .eq_ignore_ascii_case(&wanted.replace('/', "\\"))
                } else {
                    &row.project_path == wanted
                };
                if !matches {
                    continue;
                }
            }
            sessions.push(row);
        }
        Ok(sessions)
    }

    /// Settle a thread (the user has dealt with it) or bring it back. Settling also ends a snooze.
    /// The thread keeps its place in time: `updated_at` is not touched.
    pub fn set_settled(&self, id: &str, settled: bool) -> Result<()> {
        let conn = self.lock();
        let count = if settled {
            conn.execute(
                "UPDATE sessions SET settled_at = ?1, snoozed_until = NULL WHERE id = ?2",
                params![now_secs(), id],
            )?
        } else {
            conn.execute("UPDATE sessions SET settled_at = NULL WHERE id = ?1", params![id])?
        };
        if count == 0 {
            return Err(Error::msg("session not found"));
        }
        Ok(())
    }

    pub fn set_pinned(&self, id: &str, pinned: bool) -> Result<()> {
        let conn = self.lock();
        let value = pinned.then(now_secs);
        let count = conn.execute("UPDATE sessions SET pinned_at = ?1 WHERE id = ?2", params![value, id])?;
        if count == 0 {
            return Err(Error::msg("session not found"));
        }
        Ok(())
    }

    /// Hide a thread until `until` (unix seconds), or wake it now with `None`.
    pub fn set_snoozed(&self, id: &str, until: Option<i64>) -> Result<()> {
        let conn = self.lock();
        let count = conn.execute(
            "UPDATE sessions SET snoozed_until = ?1, settled_at = CASE WHEN ?1 IS NULL THEN settled_at ELSE NULL END WHERE id = ?2",
            params![until, id],
        )?;
        if count == 0 {
            return Err(Error::msg("session not found"));
        }
        Ok(())
    }

    /// The user looked at the thread: activity up to now is read.
    pub fn mark_seen(&self, id: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute("UPDATE sessions SET seen_at = ?1 WHERE id = ?2", params![now_secs(), id])?;
        Ok(())
    }

    /// Mark a chat as a sub-agent of another. Sub-agent chats stay out of the chat list.
    pub fn set_parent(&self, id: &str, parent: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute("UPDATE sessions SET parent_id = ?2 WHERE id = ?1", params![id, parent])?;
        Ok(())
    }

    pub fn parent(&self, id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let value: Option<Option<String>> = conn
            .query_row("SELECT parent_id FROM sessions WHERE id = ?1", params![id], |row| row.get(0))
            .ok();
        Ok(value.flatten())
    }

    /// Sub-agent chats a chat started, oldest first.
    pub fn children(&self, parent: &str) -> Result<Vec<SessionSummary>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            &format!("SELECT {SUMMARY_COLUMNS} FROM sessions WHERE parent_id = ?1 ORDER BY created_at ASC"),
        )?;
        let rows = stmt.query_map(params![parent], summary_from_row)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Error::from)
    }

    pub fn get(&self, id: &str) -> Result<Option<SessionSummary>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            &format!("SELECT {SUMMARY_COLUMNS} FROM sessions WHERE id = ?1"),
        )?;
        let mut rows = stmt.query_map(params![id], summary_from_row)?;
        match rows.next() {
            Some(row) => Ok(Some(row?)),
            None => Ok(None),
        }
    }

    /// Tool execution history for one session, oldest first.
    pub fn tool_runs(&self, session_id: &str) -> Result<Vec<ToolRun>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT name, arguments, output, ok, created_at FROM tool_runs
             WHERE session_id = ?1 ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok(ToolRun {
                name: row.get(0)?,
                arguments: row.get(1)?,
                output: row.get(2)?,
                ok: row.get::<_, i64>(3)? != 0,
                created_at: row.get(4)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Error::from)
    }

    /// Remember a project in the recent list without creating a session.
    pub fn remember_project(&self, project: &Path) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO projects (path, last_opened, hidden) VALUES (?1, ?2, 0)
             ON CONFLICT(path) DO UPDATE SET last_opened = excluded.last_opened, hidden = 0",
            params![project.to_string_lossy().to_string(), now_secs()],
        )?;
        Ok(())
    }

    /// Id a subscription CLI (Claude Code, Codex) gave this conversation, used to resume it.
    pub fn provider_session(&self, session_id: &str, provider: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT provider_session FROM provider_sessions WHERE session_id = ?1 AND provider = ?2",
        )?;
        let mut rows = stmt.query_map(params![session_id, provider], |row| row.get(0))?;
        match rows.next() {
            Some(row) => Ok(Some(row?)),
            None => Ok(None),
        }
    }

    pub fn set_provider_session(&self, session_id: &str, provider: &str, value: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO provider_sessions (session_id, provider, provider_session) VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id, provider) DO UPDATE SET provider_session = excluded.provider_session",
            params![session_id, provider, value],
        )?;
        Ok(())
    }

    /// The last message a provider's own session has seen. Later messages came from other models.
    pub fn provider_synced(&self, session_id: &str, provider: &str) -> Result<Option<i64>> {
        let conn = self.lock();
        let value: Option<Option<i64>> = conn
            .query_row(
                "SELECT synced_through FROM provider_sessions WHERE session_id = ?1 AND provider = ?2",
                params![session_id, provider],
                |row| row.get(0),
            )
            .ok();
        Ok(value.flatten())
    }

    pub fn set_provider_synced(&self, session_id: &str, provider: &str, message_id: i64) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE provider_sessions SET synced_through = ?3 WHERE session_id = ?1 AND provider = ?2",
            params![session_id, provider, message_id],
        )?;
        Ok(())
    }

    /// The model a chat continues with. New messages are tagged with it.
    pub fn set_model(&self, session_id: &str, model: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE sessions SET model_id = ?2 WHERE id = ?1",
            params![session_id, model],
        )?;
        Ok(())
    }

    /// The serika.dev character the agent plays in a chat; None drops it.
    pub fn set_persona(&self, session_id: &str, persona: Option<&crate::persona::Persona>) -> Result<()> {
        let value = persona.map(serde_json::to_string).transpose()?;
        let conn = self.lock();
        conn.execute("UPDATE sessions SET persona = ?2 WHERE id = ?1", params![session_id, value])?;
        Ok(())
    }

    /// The character a chat's agent plays, if any.
    pub fn persona(&self, session_id: &str) -> Result<Option<crate::persona::Persona>> {
        let conn = self.lock();
        let raw: Option<String> = conn
            .query_row("SELECT persona FROM sessions WHERE id = ?1", params![session_id], |row| row.get(0))
            .or_else(|err| if matches!(err, rusqlite::Error::QueryReturnedNoRows) { Ok(None) } else { Err(err) })?;
        Ok(raw.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok()).and_then(|v| crate::persona::Persona::from_value(&v)))
    }

    /// The newest message id in a chat.
    pub fn last_message_id(&self, session_id: &str) -> Result<i64> {
        let conn = self.lock();
        Ok(conn.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM messages WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?)
    }

    /// Remove a project from the project list. Its chats stay in the history.
    /// Hide a project from the list. Its chats stay saved; it returns when the folder is opened again.
    /// Pin a folder to the top of the sidebar, or unpin it.
    pub fn set_project_pinned(&self, project: &Path, pinned: bool) -> Result<()> {
        let conn = self.lock();
        let path = project.to_string_lossy().to_string();
        conn.execute(
            "INSERT INTO projects (path, last_opened, hidden) VALUES (?1, ?2, 0) ON CONFLICT(path) DO NOTHING",
            params![path, now_secs()],
        )?;
        conn.execute("UPDATE projects SET pinned_at = ?1 WHERE path = ?2", params![pinned.then(now_secs), path])?;
        Ok(())
    }

    /// A name to show for a folder instead of its folder name; empty clears it.
    pub fn set_project_alias(&self, project: &Path, alias: &str) -> Result<()> {
        let conn = self.lock();
        let path = project.to_string_lossy().to_string();
        let alias = alias.trim();
        conn.execute(
            "INSERT INTO projects (path, last_opened, hidden) VALUES (?1, ?2, 0) ON CONFLICT(path) DO NOTHING",
            params![path, now_secs()],
        )?;
        conn.execute(
            "UPDATE projects SET alias = ?1 WHERE path = ?2",
            params![(!alias.is_empty()).then_some(alias), path],
        )?;
        Ok(())
    }

    /// Pinned time and display name of every folder that has either: (path, pinned_at, alias).
    pub fn project_meta(&self) -> Result<Vec<(String, Option<i64>, Option<String>)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT path, pinned_at, alias FROM projects WHERE pinned_at IS NOT NULL OR alias IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Error::from)
    }

    /// The order you arranged the sidebar's folders in. Each entry is one folder with every
    /// spelling it is stored under (`C:\Code\app`, `c:/code/app`…); it gets rank 1, 2, 3… in
    /// list order. Folders left out lose their place and count as never placed (they show on
    /// top of their group until you move them). Spellings not stored yet are added, visible.
    pub fn set_project_order(&self, folders: &[Vec<String>]) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute("UPDATE projects SET sort_order = NULL WHERE sort_order IS NOT NULL", [])?;
        for (index, spellings) in folders.iter().enumerate() {
            let rank = index as i64 + 1;
            let mut placed = 0;
            for path in spellings {
                placed += tx.execute("UPDATE projects SET sort_order = ?1 WHERE path = ?2", params![rank, path])?;
            }
            if placed == 0 {
                if let Some(path) = spellings.first() {
                    // last_opened 0: placing a folder is not opening it, so "recent" stays honest.
                    tx.execute(
                        "INSERT INTO projects (path, last_opened, hidden, sort_order) VALUES (?1, 0, 0, ?2)
                         ON CONFLICT(path) DO UPDATE SET sort_order = excluded.sort_order",
                        params![path, rank],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// (path, rank) of every folder with a place in the sidebar, lowest rank first.
    pub fn project_orders(&self) -> Result<Vec<(String, i64)>> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT path, sort_order FROM projects WHERE sort_order IS NOT NULL ORDER BY sort_order, path")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Error::from)
    }

    /// Chats whose messages contain `query` (case-insensitive), newest first, each with a short
    /// snippet around the first match. Tool results and the agent's own nudges are skipped.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<(String, String)>> {
        let query = query.trim();
        if query.chars().count() < 2 {
            return Ok(Vec::new());
        }
        let escaped = query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT m.session_id, m.content FROM messages m JOIN sessions s ON s.id = m.session_id
             WHERE s.parent_id IS NULL AND m.content LIKE ?1 ESCAPE '\\'
               AND m.content NOT LIKE 'Tool results:%' AND m.content NOT LIKE 'Continue:%'
             ORDER BY m.id DESC LIMIT 2000",
        )?;
        let rows = stmt.query_map(params![pattern], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        let mut out: Vec<(String, String)> = Vec::new();
        for row in rows {
            let (id, content) = row?;
            if out.iter().any(|(seen, _)| *seen == id) {
                continue;
            }
            // Search what the user sees: tool-call markup and think blocks left out.
            let (visible, _) = crate::protocol::extract_tool_calls(&content);
            if let Some(snippet) = snippet_around(&visible, query, 90) {
                out.push((id, snippet));
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    pub fn forget_project(&self, project: &Path) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO projects (path, last_opened, hidden) VALUES (?1, ?2, 1)
             ON CONFLICT(path) DO UPDATE SET hidden = 1, sort_order = NULL",
            params![project.to_string_lossy().to_string(), now_secs()],
        )?;
        Ok(())
    }

    /// Delete every chat (and its sub-agents) stored for this exact folder spelling.
    pub fn delete_project_chats(&self, project: &Path) -> Result<usize> {
        let conn = self.lock();
        let path = project.to_string_lossy().to_string();
        conn.execute(
            "DELETE FROM sessions WHERE parent_id IN (SELECT id FROM sessions WHERE project_path = ?1)",
            params![path],
        )?;
        Ok(conn.execute("DELETE FROM sessions WHERE project_path = ?1", params![path])?)
    }

    /// A project's folder moved: its chats and sub-agents follow, and rewind writes to the new
    /// place. Claude Code and Codex tie a conversation to its folder, so their links are dropped
    /// and the next message hands the conversation over instead. Returns the chats moved.
    pub fn move_project(&self, from: &Path, to: &Path) -> Result<usize> {
        let mut conn = self.lock();
        let from = from.to_string_lossy().to_string();
        let to = to.to_string_lossy().to_string();
        let tx = conn.transaction()?;
        let chats: i64 = tx.query_row(
            "SELECT COUNT(*) FROM sessions WHERE project_path = ?1 AND parent_id IS NULL",
            params![from],
            |row| row.get(0),
        )?;
        tx.execute(
            "DELETE FROM provider_sessions WHERE session_id IN (SELECT id FROM sessions WHERE project_path = ?1)",
            params![from],
        )?;
        tx.execute(
            "UPDATE snapshots SET path = ?2 || substr(path, length(?1) + 1)
             WHERE substr(path, 1, length(?1)) = ?1 COLLATE NOCASE
               AND session_id IN (SELECT id FROM sessions WHERE project_path = ?1)",
            params![from, to],
        )?;
        tx.execute("UPDATE sessions SET project_path = ?2 WHERE project_path = ?1", params![from, to])?;
        // The folder keeps its place in the sidebar, its pin and its name.
        let (rank, pinned, alias): (Option<i64>, Option<i64>, Option<String>) = tx.query_row(
            "SELECT MAX(sort_order), MAX(pinned_at), MAX(alias) FROM projects WHERE path = ?1",
            params![from],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        tx.execute("DELETE FROM projects WHERE path = ?1", params![from])?;
        tx.execute(
            "INSERT INTO projects (path, last_opened, hidden) VALUES (?1, ?2, 0)
             ON CONFLICT(path) DO UPDATE SET hidden = 0, last_opened = ?2",
            params![to, now_secs()],
        )?;
        tx.execute(
            "UPDATE projects SET sort_order = COALESCE(sort_order, ?2), pinned_at = COALESCE(pinned_at, ?3),
                                 alias = COALESCE(alias, ?4) WHERE path = ?1",
            params![to, rank, pinned, alias],
        )?;
        tx.commit()?;
        Ok(chats as usize)
    }

    /// Every project the app knows, newest first: remembered folders plus folders that have chats.
    pub fn projects(&self) -> Result<Vec<(String, i64)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT path, MAX(seen) FROM (
                SELECT path, last_opened AS seen FROM projects WHERE hidden = 0
                UNION ALL
                SELECT project_path AS path, updated_at AS seen FROM sessions
                WHERE parent_id IS NULL AND project_path NOT IN (SELECT path FROM projects WHERE hidden = 1)
             ) GROUP BY path ORDER BY MAX(seen) DESC LIMIT 80",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Error::from)
    }

    pub fn recent_projects(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT path FROM projects WHERE hidden = 0 ORDER BY last_opened DESC LIMIT 20",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Error::from)
    }

    pub fn append_message(&self, session_id: &str, role: &str, content: &str) -> Result<i64> {
        self.append_message_with_reasoning(session_id, role, content, None)
    }

    /// A user message with the files and images attached to it.
    pub fn append_user_message(
        &self,
        session_id: &str,
        content: &str,
        attachments: Option<&str>,
    ) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO messages (session_id, role, content, attachments, created_at, model)
             VALUES (?1, 'user', ?2, ?3, ?4, (SELECT model_id FROM sessions WHERE id = ?1))",
            params![session_id, content, attachments, now_secs()],
        )?;
        let id = conn.last_insert_rowid();
        // A new message from the user reopens a settled or snoozed thread.
        conn.execute(
            "UPDATE sessions SET updated_at = ?1, seen_at = ?1, settled_at = NULL, snoozed_until = NULL WHERE id = ?2",
            params![now_secs(), session_id],
        )?;
        Ok(id)
    }

    pub fn append_message_with_reasoning(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        reasoning: Option<&str>,
    ) -> Result<i64> {
        let clean_reasoning = reasoning.map(str::trim).filter(|s| !s.is_empty());
        let conn = self.lock();
        conn.execute(
            "INSERT INTO messages (session_id, role, content, reasoning, created_at, model)
             VALUES (?1, ?2, ?3, ?4, ?5, (SELECT model_id FROM sessions WHERE id = ?1))",
            params![session_id, role, content, clean_reasoning, now_secs()],
        )?;
        let id = conn.last_insert_rowid();
        conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now_secs(), session_id],
        )?;
        Ok(id)
    }

    pub fn messages(&self, session_id: &str) -> Result<Vec<StoredMessage>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, role, content, created_at, reasoning, attachments, model FROM messages WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            let role: String = row.get(1)?;
            let raw_content: String = row.get(2)?;
            let db_reasoning: Option<String> = row.get(4)?;
            let (content, reasoning) = if role == "assistant" {
                let (_visible, inline_think, _calls) =
                    crate::protocol::extract_reasoning_and_tool_calls(&raw_content);
                let without_think = crate::protocol::sanitize_for_model("assistant", &raw_content);
                let combined_reasoning = match (
                    db_reasoning.filter(|s| !s.trim().is_empty()),
                    (!inline_think.is_empty()).then_some(inline_think),
                ) {
                    (Some(a), Some(b)) if !a.contains(&b) => Some(format!("{a}\n\n{b}")),
                    (Some(a), _) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                (without_think, combined_reasoning)
            } else {
                (raw_content, db_reasoning)
            };
            Ok(StoredMessage {
                id: row.get(0)?,
                role,
                content,
                reasoning,
                attachments: row.get(5)?,
                model: row.get(6)?,
                created_at: row.get(3)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Error::from)
    }

    /// Keep the first copy of a file for this user turn. Later edits in the same turn do not overwrite it.
    pub fn save_snapshot(
        &self,
        session_id: &str,
        message_id: i64,
        path: &str,
        existed: bool,
        content: &[u8],
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT OR IGNORE INTO snapshots (session_id, message_id, path, existed, content)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id, message_id, path, existed as i32, content],
        )?;
        Ok(())
    }

    /// Ids and times of the messages the user wrote, oldest first. The desktop addresses a
    /// turn by its position in this list, which is the same for a live chat and a reloaded one.
    pub fn user_turns(&self, session_id: &str) -> Result<Vec<(i64, i64)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, content, created_at FROM messages WHERE session_id = ?1 AND role = 'user' ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, content, created_at) = row?;
            if !is_tool_result("user", &content) {
                out.push((id, created_at));
            }
        }
        Ok(out)
    }

    /// Message id of the user's `index`-th turn (0-based).
    pub fn user_turn_id(&self, session_id: &str, index: usize) -> Result<i64> {
        self.user_turns(session_id)?
            .get(index)
            .map(|(id, _)| *id)
            .ok_or_else(|| Error::msg("that message is no longer in this chat"))
    }

    /// Remove one exchange: the user's `index`-th message and the reply to it. Files stay as they are.
    pub fn delete_turn(&self, session_id: &str, index: usize) -> Result<()> {
        let turns = self.user_turns(session_id)?;
        let (start, start_at) = *turns
            .get(index)
            .ok_or_else(|| Error::msg("that message is no longer in this chat"))?;
        let next = turns.get(index + 1).copied();
        let conn = self.lock();
        match next {
            Some((end, end_at)) => {
                conn.execute(
                    "DELETE FROM messages WHERE session_id = ?1 AND id >= ?2 AND id < ?3",
                    params![session_id, start, end],
                )?;
                for table in ["tool_runs", "changes"] {
                    conn.execute(
                        &format!("DELETE FROM {table} WHERE session_id = ?1 AND created_at >= ?2 AND created_at < ?3"),
                        params![session_id, start_at, end_at],
                    )?;
                }
                conn.execute(
                    "DELETE FROM snapshots WHERE session_id = ?1 AND message_id >= ?2 AND message_id < ?3",
                    params![session_id, start, end],
                )?;
            }
            None => {
                conn.execute(
                    "DELETE FROM messages WHERE session_id = ?1 AND id >= ?2",
                    params![session_id, start],
                )?;
                for table in ["tool_runs", "changes"] {
                    conn.execute(
                        &format!("DELETE FROM {table} WHERE session_id = ?1 AND created_at >= ?2"),
                        params![session_id, start_at],
                    )?;
                }
                conn.execute(
                    "DELETE FROM snapshots WHERE session_id = ?1 AND message_id >= ?2",
                    params![session_id, start],
                )?;
            }
        }
        // The provider's own copy of the conversation still has the removed turn.
        conn.execute("DELETE FROM provider_sessions WHERE session_id = ?1", params![session_id])?;
        Ok(())
    }

    /// Copy a chat up to and including the reply to the user's `index`-th message into a new chat.
    pub fn fork(&self, session_id: &str, index: usize, new_id: &str) -> Result<()> {
        let turns = self.user_turns(session_id)?;
        if index >= turns.len() {
            return Err(Error::msg("that message is no longer in this chat"));
        }
        let end = turns.get(index + 1).map(|(id, at)| (*id, *at));
        let conn = self.lock();
        let (project, title, model, permission, persona): (String, String, String, String, Option<String>) = conn.query_row(
            "SELECT project_path, title, model_id, permission, persona FROM sessions WHERE id = ?1",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )?;
        let now = now_secs();
        conn.execute(
            "INSERT INTO sessions (id, project_path, title, model_id, permission, created_at, updated_at, persona)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
            params![new_id, project, format!("{title} (fork)"), model, permission, now, persona],
        )?;
        let (end_id, end_at) = end.unwrap_or((i64::MAX, i64::MAX));
        conn.execute(
            "INSERT INTO messages (session_id, role, content, reasoning, attachments, created_at, model)
             SELECT ?1, role, content, reasoning, attachments, created_at, model FROM messages
             WHERE session_id = ?2 AND id < ?3 ORDER BY id ASC",
            params![new_id, session_id, end_id],
        )?;
        conn.execute(
            "INSERT INTO tool_runs (id, session_id, name, arguments, output, ok, created_at)
             SELECT ?1 || '-' || id, ?1, name, arguments, output, ok, created_at FROM tool_runs
             WHERE session_id = ?2 AND created_at < ?3",
            params![new_id, session_id, end_at],
        )?;
        conn.execute(
            "INSERT INTO changes (session_id, path, diff, created_at)
             SELECT ?1, path, diff, created_at FROM changes WHERE session_id = ?2 AND created_at < ?3",
            params![new_id, session_id, end_at],
        )?;
        Ok(())
    }

    /// Drop this user turn and everything after it, and put edited files back.
    pub fn rewind(&self, session_id: &str, message_id: i64) -> Result<RewindOutcome> {
        let conn = self.lock();
        let (role, prompt, created_at, attachments): (String, String, i64, Option<String>) = conn
            .query_row(
                "SELECT role, content, created_at, attachments FROM messages WHERE session_id = ?1 AND id = ?2",
                params![session_id, message_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(|_| Error::msg("that message is not in this session"))?;
        if role != "user" {
            return Err(Error::msg("rewind starts from a message you sent"));
        }
        let project: String = conn.query_row(
            "SELECT project_path FROM sessions WHERE id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        let root = Path::new(&project);
        let mut stmt = conn.prepare(
            "SELECT path, existed, content FROM snapshots
             WHERE session_id = ?1 AND message_id >= ?2
               AND message_id = (
                 SELECT MIN(message_id) FROM snapshots AS older
                 WHERE older.session_id = snapshots.session_id
                   AND older.path = snapshots.path
                   AND older.message_id >= ?2
               )",
        )?;
        let rows = stmt.query_map(params![session_id, message_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)? != 0,
                row.get::<_, Vec<u8>>(2)?,
            ))
        })?;
        let files = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);
        let mut restored = 0usize;
        for (rel, existed, content) in files {
            let full = crate::workspace::resolve_inside(root, &rel)?;
            if existed {
                if let Some(parent) = full.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&full, content)?;
            } else if full.is_file() {
                std::fs::remove_file(&full)?;
            }
            restored += 1;
        }
        conn.execute(
            "DELETE FROM messages WHERE session_id = ?1 AND id >= ?2",
            params![session_id, message_id],
        )?;
        conn.execute(
            "DELETE FROM snapshots WHERE session_id = ?1 AND message_id >= ?2",
            params![session_id, message_id],
        )?;
        conn.execute(
            "DELETE FROM tool_runs WHERE session_id = ?1 AND created_at >= ?2",
            params![session_id, created_at],
        )?;
        conn.execute(
            "DELETE FROM changes WHERE session_id = ?1 AND created_at >= ?2",
            params![session_id, created_at],
        )?;
        conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now_secs(), session_id],
        )?;
        conn.execute("DELETE FROM provider_sessions WHERE session_id = ?1", params![session_id])?;
        Ok(RewindOutcome {
            prompt,
            attachments,
            restored_files: restored,
        })
    }

    pub fn record_tool(
        &self,
        id: &str,
        session_id: &str,
        name: &str,
        arguments: &str,
        output: &str,
        ok: bool,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO tool_runs (id, session_id, name, arguments, output, ok, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, session_id, name, arguments, output, ok as i32, now_secs()],
        )?;
        Ok(())
    }

    pub fn record_change(&self, session_id: &str, path: &str, diff: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO changes (session_id, path, diff, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![session_id, path, diff, now_secs()],
        )?;
        Ok(())
    }

    pub fn changes(&self, session_id: &str) -> Result<Vec<(String, String)>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT path, diff FROM changes WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Error::from)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|err| err.into_inner())
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_project_keeps_its_chats() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("sessions.db")).unwrap();
        let (old, new) = (Path::new("C:/work/old-name"), Path::new("C:/work/new-name"));
        store.remember_project(old).unwrap();
        store.create("s1", old, "chat", "model", PermissionMode::Standard).unwrap();
        store.set_provider_session("s1", "claude", "abc").unwrap();
        store.create("s2", Path::new("C:/work/other"), "other", "model", PermissionMode::Standard).unwrap();

        assert_eq!(store.move_project(old, new).unwrap(), 1);
        assert_eq!(store.get("s1").unwrap().unwrap().project_path, "C:/work/new-name");
        assert_eq!(store.get("s2").unwrap().unwrap().project_path, "C:/work/other");
        // The old conversation with the CLI belongs to the old folder.
        assert!(store.provider_session("s1", "claude").unwrap().is_none());
        let known: Vec<String> = store.projects().unwrap().into_iter().map(|(p, _)| p).collect();
        assert!(known.contains(&"C:/work/new-name".to_string()), "{known:?}");
        assert!(!known.contains(&"C:/work/old-name".to_string()), "{known:?}");
    }

    #[test]
    fn a_chat_keeps_its_persona_until_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("sessions.db")).unwrap();
        store.create("s1", dir.path(), "chat", "model", PermissionMode::Standard).unwrap();
        assert_eq!(store.persona("s1").unwrap(), None);
        let mika = crate::persona::Persona { id: "c1".into(), name: "Mika".into(), voice: "f1".into(), ..Default::default() };
        store.set_persona("s1", Some(&mika)).unwrap();
        assert_eq!(store.persona("s1").unwrap(), Some(mika));
        store.set_persona("s1", None).unwrap();
        assert_eq!(store.persona("s1").unwrap(), None);
        assert_eq!(store.persona("missing").unwrap(), None);
    }

    #[test]
    fn persists_and_resumes_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.db");
        let store = SessionStore::open(&db).unwrap();
        store
            .create("s1", dir.path(), "Fix auth", "deepseek/deepseek-v4.1-flash", PermissionMode::Standard)
            .unwrap();
        store.append_message("s1", "user", "fix it").unwrap();
        store.append_message("s1", "assistant", "done").unwrap();
        store.record_tool("t1", "s1", "read_file", "{}", "ok", true).unwrap();
        store.record_change("s1", "src/lib.rs", "--- a\n+++ b\n").unwrap();
        let reopened = SessionStore::open(&db).unwrap();
        let messages = reopened.messages("s1").unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].content, "done");
        assert_eq!(reopened.changes("s1").unwrap().len(), 1);
        assert!(reopened.integrity_ok().unwrap());
        reopened.rename("s1", "Renamed").unwrap();
        assert_eq!(reopened.get("s1").unwrap().unwrap().title, "Renamed");
        assert_eq!(reopened.tool_runs("s1").unwrap().len(), 1);
        let turn = reopened.append_message("s1", "user", "change it").unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "two").unwrap();
        reopened.save_snapshot("s1", turn, "a.txt", true, b"one").unwrap();
        let outcome = reopened.rewind("s1", turn).unwrap();
        assert_eq!(outcome.prompt, "change it");
        assert_eq!(outcome.restored_files, 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one");
        assert!(reopened.messages("s1").unwrap().iter().all(|message| message.id < turn));
        reopened.delete("s1").unwrap();
        assert!(reopened.messages("s1").unwrap().is_empty());
        assert!(reopened.tool_runs("s1").unwrap().is_empty());
        assert!(reopened.changes("s1").unwrap().is_empty());
        assert!(reopened.get("s1").unwrap().is_none());
    }

    fn three_turns(store: &SessionStore, dir: &Path) {
        store
            .create("s1", dir, "Chat", "claude-code/opus", PermissionMode::Standard)
            .unwrap();
        for (prompt, reply) in [("one", "first"), ("two", "second"), ("three", "third")] {
            store.append_user_message("s1", prompt, Some("[]")).unwrap();
            store.append_message("s1", "user", "Tool results:\nok").unwrap();
            store.append_message("s1", "assistant", reply).unwrap();
        }
        store.set_provider_session("s1", "claude", "abc").unwrap();
    }

    #[test]
    fn removed_projects_stay_hidden_until_reopened() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("s.db")).unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        store.create("s1", &project, "Chat", "m", PermissionMode::Standard).unwrap();
        let shown = |store: &SessionStore| store.projects().unwrap().iter().any(|(p, _)| Path::new(p) == project);
        assert!(shown(&store));
        store.forget_project(&project).unwrap();
        assert!(!shown(&store), "a project with chats must stay removed");
        store.remember_project(&project).unwrap();
        assert!(shown(&store));
        assert_eq!(store.delete_project_chats(&project).unwrap(), 1);
        assert!(store.get("s1").unwrap().is_none());
    }

    #[test]
    fn user_turns_skip_tool_results() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("s.db")).unwrap();
        three_turns(&store, dir.path());
        let turns = store.user_turns("s1").unwrap();
        assert_eq!(turns.len(), 3);
        let second = store.user_turn_id("s1", 1).unwrap();
        let outcome = store.rewind("s1", second).unwrap();
        assert_eq!(outcome.prompt, "two");
        assert_eq!(outcome.attachments.as_deref(), Some("[]"));
        assert_eq!(store.user_turns("s1").unwrap().len(), 1);
        // The provider's transcript no longer matches, so it is dropped.
        assert_eq!(store.provider_session("s1", "claude").unwrap(), None);
        assert!(store.user_turn_id("s1", 5).is_err());
    }

    #[test]
    fn deletes_one_exchange_in_the_middle() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("s.db")).unwrap();
        three_turns(&store, dir.path());
        store.delete_turn("s1", 1).unwrap();
        let texts: Vec<String> = store
            .messages("s1")
            .unwrap()
            .into_iter()
            .filter(|m| !is_tool_result(&m.role, &m.content))
            .map(|m| m.content)
            .collect();
        assert_eq!(texts, vec!["one", "first", "three", "third"]);
        store.delete_turn("s1", 1).unwrap();
        assert_eq!(store.user_turns("s1").unwrap().len(), 1);
    }

    #[test]
    fn forks_up_to_a_reply() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("s.db")).unwrap();
        three_turns(&store, dir.path());
        store.record_tool("t1", "s1", "read_file", "{}", "ok", true).unwrap();
        store.fork("s1", 1, "s2").unwrap();
        let fork = store.get("s2").unwrap().unwrap();
        assert_eq!(fork.title, "Chat (fork)");
        assert_eq!(fork.model_id, "claude-code/opus");
        let texts: Vec<String> = store
            .messages("s2")
            .unwrap()
            .into_iter()
            .filter(|m| m.role == "assistant")
            .map(|m| m.content)
            .collect();
        assert_eq!(texts, vec!["first", "second"]);
        // The original is untouched.
        assert_eq!(store.user_turns("s1").unwrap().len(), 3);
        assert!(store.fork("s1", 9, "s3").is_err());
    }

    #[test]
    fn threads_settle_pin_snooze_and_reopen_on_a_new_message() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("s.db")).unwrap();
        let id = "t1".to_string();
        store.create(&id, dir.path(), "first", "m", PermissionMode::Standard).unwrap();
        let row = |store: &SessionStore| store.get(&id).unwrap().unwrap();
        assert!(row(&store).settled_at.is_none());

        let before = row(&store).updated_at;
        store.set_settled(&id, true).unwrap();
        assert!(row(&store).settled_at.is_some());
        assert_eq!(row(&store).updated_at, before, "settling keeps the thread's place");

        store.set_pinned(&id, true).unwrap();
        assert!(row(&store).pinned_at.is_some());
        store.set_snoozed(&id, Some(4_102_444_800)).unwrap();
        assert_eq!(row(&store).snoozed_until, Some(4_102_444_800));
        assert!(row(&store).settled_at.is_none(), "snoozing takes it off the settled shelf");

        store.set_settled(&id, true).unwrap();
        assert!(row(&store).snoozed_until.is_none(), "settling ends a snooze");

        // An internal message (tool results) does not reopen it; the user's next message does.
        store.append_message(&id, "user", "Tool results:\nok").unwrap();
        assert!(row(&store).settled_at.is_some());
        store.append_user_message(&id, "one more thing", None).unwrap();
        let after = row(&store);
        assert!(after.settled_at.is_none());
        assert!(after.seen_at.is_some());
        assert!(store.list(None).unwrap().iter().any(|s| s.id == id && s.pinned_at.is_some()));
    }


    #[test]
    fn finds_chats_by_what_was_said_with_a_snippet() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("s.db")).unwrap();
        store.create("a", dir.path(), "Fix login", "m", PermissionMode::Standard).unwrap();
        store.create("b", dir.path(), "Other", "m", PermissionMode::Standard).unwrap();
        store.append_user_message("a", "the OAuth callback returns 500 when the state cookie is missing", None).unwrap();
        store.append_message("a", "user", "Tool results:\n[read_file] ok\noauth here too").unwrap();
        store.append_message("b", "assistant", "Nothing about that.").unwrap();
        let hits = store.search("oauth CALLBACK", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, "a");
        assert!(hits[0].1.contains("OAuth callback"), "{}", hits[0].1);
        assert!(store.search("x", 10).unwrap().is_empty(), "one letter is too short to search");
        assert!(store.search("100%", 10).unwrap().is_empty(), "% is matched literally");
    }

    #[test]
    fn folders_can_be_pinned_and_named() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("s.db")).unwrap();
        let folder = dir.path().join("proj");
        store.set_project_pinned(&folder, true).unwrap();
        store.set_project_alias(&folder, "  Main app ").unwrap();
        let meta = store.project_meta().unwrap();
        assert_eq!(meta.len(), 1);
        assert!(meta[0].1.is_some());
        assert_eq!(meta[0].2.as_deref(), Some("Main app"));
        store.set_project_pinned(&folder, false).unwrap();
        store.set_project_alias(&folder, "").unwrap();
        assert!(store.project_meta().unwrap().is_empty());
    }

    #[test]
    fn folders_keep_the_order_you_put_them_in() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("s.db")).unwrap();
        let path = |name: &str| dir.path().join(name).display().to_string();
        for name in ["a", "b", "c"] {
            store.remember_project(Path::new(&path(name))).unwrap();
        }
        assert!(store.project_orders().unwrap().is_empty(), "nothing is placed until you move a folder");

        store.set_project_order(&[vec![path("c")], vec![path("a")], vec![path("b")]]).unwrap();
        let ranks = store.project_orders().unwrap();
        assert_eq!(ranks, vec![(path("c"), 1), (path("a"), 2), (path("b"), 3)]);

        // A later arrangement replaces the earlier one; a folder left out loses its place.
        store.set_project_order(&[vec![path("b")], vec![path("c")]]).unwrap();
        assert_eq!(store.project_orders().unwrap(), vec![(path("b"), 1), (path("c"), 2)]);

        // Placing a folder does not count as opening it.
        let recent = store.recent_projects().unwrap();
        assert_eq!(recent.len(), 3);

        // Removing a folder forgets its place, so it comes back on top when reopened.
        store.forget_project(Path::new(&path("b"))).unwrap();
        assert_eq!(store.project_orders().unwrap(), vec![(path("c"), 2)]);
    }

    #[test]
    fn every_spelling_of_a_folder_gets_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("s.db")).unwrap();
        // The same folder stored twice (as Windows and a chat once wrote it), plus another.
        store.remember_project(Path::new(r"C:\Code\App")).unwrap();
        store.remember_project(Path::new("c:/code/app")).unwrap();
        store.remember_project(Path::new(r"C:\Code\Other")).unwrap();
        store
            .set_project_order(&[vec![r"C:\Code\Other".into()], vec![r"C:\Code\App".into(), "c:/code/app".into()]])
            .unwrap();
        let ranks = store.project_orders().unwrap();
        assert_eq!(
            ranks,
            vec![(r"C:\Code\Other".to_string(), 1), (r"C:\Code\App".to_string(), 2), ("c:/code/app".to_string(), 2)]
        );

        // A folder not stored yet (known only from its chats) gets a row, not marked as opened.
        store.set_project_order(&[vec![r"E:\new".into()]]).unwrap();
        assert_eq!(store.project_orders().unwrap(), vec![(r"E:\new".to_string(), 1)]);
        assert!(store.projects().unwrap().iter().any(|(p, seen)| p == r"E:\new" && *seen == 0));
    }

    #[test]
    fn a_relocated_folder_keeps_its_place_pin_and_name() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("s.db")).unwrap();
        let from = dir.path().join("old");
        let to = dir.path().join("new");
        store.create("s1", &from, "Chat", "m", PermissionMode::Standard).unwrap();
        store.set_project_pinned(&from, true).unwrap();
        store.set_project_alias(&from, "Main").unwrap();
        store.set_project_order(&[vec![from.display().to_string()]]).unwrap();
        store.move_project(&from, &to).unwrap();
        assert_eq!(store.project_orders().unwrap(), vec![(to.display().to_string(), 1)]);
        let meta = store.project_meta().unwrap();
        assert_eq!(meta.len(), 1);
        assert_eq!(meta[0].0, to.display().to_string());
        assert!(meta[0].1.is_some());
        assert_eq!(meta[0].2.as_deref(), Some("Main"));
    }

}
