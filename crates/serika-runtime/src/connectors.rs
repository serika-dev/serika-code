//! Connectors: the user's apps (Notion, Linear, Gmail, ...) as remote MCP servers.
//!
//! * A **gallery** of ready connectors. Most sign in with OAuth in the browser
//!   (`mcp_oauth`); a few take a token, which goes to the credential store.
//! * **Custom servers**: a local command, or a remote address with OAuth or a header.
//! * **Risk** of each tool, from its MCP annotations (or, without any, its name): reading is
//!   free, writing or sending asks under the chat's permission mode, deleting always asks.
//! * **Import** of servers set up in Claude Desktop, Claude Code, Cursor, VS Code, Windsurf
//!   or Codex, picked by the user from a list.
//! * **Proxy runs**: Claude Code and Codex reach Serika's connectors through Serika's own MCP
//!   endpoint (`mcp_server`), so tokens never leave Serika and Serika asks for approval.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use serde::Serialize;
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use crate::events::{emit, AgentEvent, ApprovalHub, EventSender};
use crate::mcp::McpTool;
use crate::mcp_hub::{header_secret_name, load_servers, save_server, tool_prefix, ServerEntry};
use crate::permissions::{gate, ActionKind, Gate, PermissionMode};

// ------------------------------------------------------------------ the gallery

/// A ready connector.
#[derive(Debug, Clone, Serialize)]
pub struct CatalogEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub url: &'static str,
    /// "oauth" (sign in in the browser), "client" (sign in with an OAuth client the user
    /// registers, for services without dynamic registration) or "token" (paste a token).
    pub auth: &'static str,
    pub category: &'static str,
    /// Brand color for the tile.
    pub color: &'static str,
    /// Where to create a token ("token") or an OAuth client ("client").
    #[serde(skip_serializing_if = "str::is_empty")]
    pub token_help: &'static str,
}

const fn own_client(id: &'static str, name: &'static str, description: &'static str, url: &'static str, category: &'static str, color: &'static str, help: &'static str) -> CatalogEntry {
    CatalogEntry { id, name, description, url, auth: "client", category, color, token_help: help }
}

const GOOGLE_CLIENTS: &str = "https://console.cloud.google.com/apis/credentials";

const fn oauth(id: &'static str, name: &'static str, description: &'static str, url: &'static str, category: &'static str, color: &'static str) -> CatalogEntry {
    CatalogEntry { id, name, description, url, auth: "oauth", category, color, token_help: "" }
}

pub fn catalog() -> Vec<CatalogEntry> {
    vec![
        CatalogEntry {
            id: "github",
            name: "GitHub",
            description: "Issues, pull requests, code search and Actions",
            url: "https://api.githubcopilot.com/mcp/",
            auth: "token",
            category: "Code",
            color: "#24292f",
            token_help: "https://github.com/settings/personal-access-tokens/new",
        },
        // Google, Slack, Asana and Box sign in only apps registered with them: the user brings
        // an OAuth client (redirect http://127.0.0.1:33418/callback).
        own_client("gmail", "Gmail", "Search, read and draft email", "https://gmailmcp.googleapis.com/mcp/v1", "Google", "#ea4335", GOOGLE_CLIENTS),
        own_client("google-calendar", "Google Calendar", "Events, free time and invitations", "https://calendarmcp.googleapis.com/mcp/v1", "Google", "#1a73e8", GOOGLE_CLIENTS),
        own_client("google-drive", "Google Drive", "Find, read and create files", "https://drivemcp.googleapis.com/mcp/v1", "Google", "#0f9d58", GOOGLE_CLIENTS),
        oauth("notion", "Notion", "Search, read and update pages and databases", "https://mcp.notion.com/mcp", "Docs", "#191919"),
        own_client("slack", "Slack", "Search channels, read threads, send messages", "https://mcp.slack.com/mcp", "Chat", "#4a154b", "https://api.slack.com/apps"),
        oauth("linear", "Linear", "Issues, projects and cycles", "https://mcp.linear.app/mcp", "Projects", "#5e6ad2"),
        oauth("figma", "Figma", "Design context, screenshots and variables", "https://mcp.figma.com/mcp", "Design", "#a259ff"),
        oauth("atlassian", "Atlassian", "Jira and Confluence", "https://mcp.atlassian.com/v2/mcp", "Projects", "#0052cc"),
        own_client("asana", "Asana", "Tasks, projects and goals", "https://mcp.asana.com/v2/mcp", "Projects", "#f06a6a", "https://app.asana.com/0/my-apps"),
        oauth("sentry", "Sentry", "Errors, issues and releases", "https://mcp.sentry.dev/mcp", "Code", "#362d59"),
        oauth("vercel", "Vercel", "Projects, deployments and logs", "https://mcp.vercel.com/", "Code", "#000000"),
        oauth("supabase", "Supabase", "Databases, auth and storage", "https://mcp.supabase.com/mcp", "Code", "#3ecf8e"),
        oauth("cloudflare", "Cloudflare", "Workers, D1 and your account", "https://mcp.cloudflare.com/mcp", "Code", "#f38020"),
        oauth("stripe", "Stripe", "Payments, customers and docs", "https://mcp.stripe.com/", "Business", "#635bff"),
        oauth("hugging-face", "Hugging Face", "Models, datasets, papers and Spaces", "https://huggingface.co/mcp", "AI", "#ffcc4d"),
        oauth("canva", "Canva", "Search, create and export designs", "https://mcp.canva.com/mcp", "Design", "#00c4cc"),
        own_client("box", "Box", "Find and work with Box content", "https://mcp.box.com/", "Docs", "#0061d5", "https://app.box.com/developers/console"),
        oauth("zapier", "Zapier", "Actions across thousands of apps", "https://mcp.zapier.com/api/v1/connect", "Automation", "#ff4f00"),
    ]
}

pub fn catalog_entry(id: &str) -> Option<CatalogEntry> {
    catalog().into_iter().find(|c| c.id == id)
}

fn own_file(data_dir: &Path) -> PathBuf {
    data_dir.join("mcp.json")
}

fn own_names(data_dir: &Path) -> Vec<String> {
    std::fs::read_to_string(own_file(data_dir))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v.get("mcpServers").and_then(Value::as_object).map(|m| m.keys().cloned().collect()))
        .unwrap_or_default()
}

/// `name`, or `name-2`, `name-3`... when Serika already has a server by that name.
fn free_name(data_dir: &Path, name: &str) -> String {
    let taken = own_names(data_dir);
    let clean: String = name
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' })
        .collect();
    let clean = if clean.is_empty() { "server".to_string() } else { clean };
    if !taken.iter().any(|t| t.eq_ignore_ascii_case(&clean)) {
        return clean;
    }
    (2..).map(|n| format!("{clean}-{n}")).find(|c| !taken.iter().any(|t| t.eq_ignore_ascii_case(c))).unwrap_or(clean)
}

fn bearer(token: &str) -> String {
    let token = token.trim();
    if token.to_ascii_lowercase().starts_with("bearer ") {
        token.to_string()
    } else {
        format!("Bearer {token}")
    }
}

/// Add a gallery connector that signs in with the user's own OAuth client. The client secret,
/// if there is one, goes to the credential store. Returns the server's name (sign in next).
pub fn add_with_client(data_dir: &Path, id: &str, client_id: &str, client_secret: Option<&str>) -> crate::Result<String> {
    let entry = catalog_entry(id).ok_or_else(|| crate::Error::msg(format!("there is no connector called {id}")))?;
    let client_id = client_id.trim();
    if client_id.is_empty() {
        return Err(crate::Error::msg(format!("{} needs the client ID of an OAuth app you registered with it", entry.name)));
    }
    let name = free_name(data_dir, entry.id);
    if let Some(secret) = client_secret.map(str::trim).filter(|s| !s.is_empty()) {
        crate::mcp_oauth::vault_save(&crate::mcp_oauth::preset_secret_key(&name), secret)?;
    }
    let definition = json!({"type": "http", "url": entry.url, "connector": entry.id,
        "oauth": {"clientId": client_id, "callbackPort": crate::mcp_oauth::FIXED_CALLBACK_PORT}});
    save_server(data_dir, &name, &definition)?;
    Ok(name)
}

/// Add a gallery connector. Token connectors need `token`; it goes to the credential store.
/// Returns the server's name (OAuth connectors sign in next).
pub fn add_from_catalog(data_dir: &Path, id: &str, token: Option<&str>) -> crate::Result<String> {
    let entry = catalog_entry(id).ok_or_else(|| crate::Error::msg(format!("there is no connector called {id}")))?;
    let name = free_name(data_dir, entry.id);
    let mut definition = json!({"type": "http", "url": entry.url, "connector": entry.id});
    if entry.auth == "token" {
        let token = token.map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| crate::Error::msg(format!("{} needs a token", entry.name)))?;
        crate::mcp_oauth::vault_save(&header_secret_name(&name, "Authorization"), &bearer(token))?;
        definition["secretHeaders"] = json!(["Authorization"]);
    }
    save_server(data_dir, &name, &definition)?;
    Ok(name)
}

/// A custom server from the app's form.
#[derive(Debug, Clone, Default)]
pub struct CustomServer {
    pub name: String,
    /// "stdio" or "remote".
    pub kind: String,
    /// The whole command line, for "stdio".
    pub command: String,
    /// `KEY=VALUE` lines, for "stdio".
    pub env: String,
    pub url: String,
    /// "oauth", "header" or "none", for "remote".
    pub auth: String,
    pub header: String,
    pub value: String,
    pub client_id: String,
}

/// Split a command line into words: spaces separate, quotes group, backslash escapes inside
/// double quotes.
pub fn split_command(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') if matches!(chars.peek(), Some('"') | Some('\\')) => word.push(chars.next().unwrap_or('\\')),
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (None, c) => word.push(c),
        }
    }
    if started || !word.is_empty() {
        words.push(word);
    }
    words
}

pub fn add_custom(data_dir: &Path, spec: &CustomServer) -> crate::Result<String> {
    let name = spec.name.trim();
    if name.is_empty() {
        return Err(crate::Error::msg("give the server a name"));
    }
    if own_names(data_dir).iter().any(|n| n.eq_ignore_ascii_case(name)) {
        return Err(crate::Error::msg(format!("there is already a server called {name}")));
    }
    let definition = if spec.kind == "stdio" {
        let words = split_command(&spec.command);
        let Some((command, args)) = words.split_first() else {
            return Err(crate::Error::msg("enter the command that starts the server"));
        };
        let mut env = Map::new();
        for line in spec.env.lines() {
            if let Some((k, v)) = line.split_once('=') {
                if !k.trim().is_empty() {
                    env.insert(k.trim().to_string(), json!(v.trim()));
                }
            }
        }
        json!({"command": command, "args": args, "env": env})
    } else {
        let url = spec.url.trim();
        let parsed = reqwest::Url::parse(url).map_err(|_| crate::Error::msg("enter the server's full address, starting with https://"))?;
        if !matches!(parsed.scheme(), "https" | "http") {
            return Err(crate::Error::msg("the address must start with https://"));
        }
        let mut definition = json!({"type": if url.trim_end_matches('/').ends_with("/sse") { "sse" } else { "http" }, "url": url});
        match spec.auth.as_str() {
            "header" => {
                let header = if spec.header.trim().is_empty() { "Authorization" } else { spec.header.trim() };
                if spec.value.trim().is_empty() {
                    return Err(crate::Error::msg(format!("enter the value of the {header} header")));
                }
                let value = if header.eq_ignore_ascii_case("authorization") && !spec.value.contains(' ') { bearer(&spec.value) } else { spec.value.trim().to_string() };
                crate::mcp_oauth::vault_save(&header_secret_name(name, header), &value)?;
                definition["secretHeaders"] = json!([header]);
            }
            "oauth" if !spec.client_id.trim().is_empty() => {
                definition["oauth"] = json!({"clientId": spec.client_id.trim(), "callbackPort": crate::mcp_oauth::FIXED_CALLBACK_PORT});
            }
            _ => {}
        }
        definition
    };
    save_server(data_dir, name, &definition)?;
    Ok(name.to_string())
}

// ------------------------------------------------------------------ risk and approval

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    /// Only reads: never asks.
    Read,
    /// Writes, sends or changes something: asks unless the mode allows commands.
    Write,
    /// Deletes or cannot be undone: always asks.
    Destructive,
}

impl Risk {
    pub fn as_str(self) -> &'static str {
        match self {
            Risk::Read => "read",
            Risk::Write => "write",
            Risk::Destructive => "destructive",
        }
    }

    pub fn action(self) -> ActionKind {
        match self {
            Risk::Read => ActionKind::CommandReadOnly,
            Risk::Write => ActionKind::Command,
            Risk::Destructive => ActionKind::CommandDestructive,
        }
    }
}

const READ_VERBS: &[&str] = &[
    "get", "list", "search", "read", "fetch", "find", "query", "describe", "view", "show", "lookup", "whoami", "count", "browse",
    "retrieve", "inspect", "preview", "summarize", "explain", "check", "lookup", "download", "export",
];
const DESTRUCTIVE_VERBS: &[&str] = &["delete", "remove", "destroy", "drop", "purge", "erase", "revoke", "wipe", "truncate", "archive"];

/// The words of a tool name: `get_issue`, `getIssue`, `notion-search`, `jira.getIssue`.
fn name_words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        word.push(c.to_ascii_lowercase());
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// How a tool is gated: its annotations decide; without any, the verb in its name does.
pub fn risk(tool: &McpTool) -> Risk {
    let notes = &tool.annotations;
    let flag = |k: &str| notes.get(k).and_then(Value::as_bool);
    if flag("readOnlyHint") == Some(true) {
        return Risk::Read;
    }
    if flag("destructiveHint") == Some(true) {
        return Risk::Destructive;
    }
    if flag("readOnlyHint") == Some(false) || flag("destructiveHint") == Some(false) {
        return Risk::Write;
    }
    let words = name_words(&tool.name);
    // `notion-search`: the verb comes after a vendor prefix.
    let verb = words
        .iter()
        .find(|w| READ_VERBS.contains(&w.as_str()) || DESTRUCTIVE_VERBS.contains(&w.as_str()) || is_write_verb(w))
        .cloned()
        .unwrap_or_default();
    if DESTRUCTIVE_VERBS.contains(&verb.as_str()) {
        Risk::Destructive
    } else if READ_VERBS.contains(&verb.as_str()) {
        Risk::Read
    } else {
        Risk::Write
    }
}

fn is_write_verb(word: &str) -> bool {
    matches!(
        word,
        "create" | "update" | "send" | "post" | "write" | "add" | "set" | "edit" | "move" | "copy" | "upload" | "reply" | "forward"
            | "comment" | "assign" | "merge" | "close" | "open" | "run" | "execute" | "invite" | "share" | "publish" | "apply" | "label"
            | "respond" | "draft" | "insert" | "modify" | "patch" | "put" | "push" | "trigger" | "deploy" | "cancel" | "pay" | "charge"
    )
}

/// Asks the user, as the permission mode requires, before a connector tool runs.
#[allow(clippy::too_many_arguments)]
pub async fn approve(
    mode: PermissionMode,
    yes: bool,
    events: &EventSender,
    approvals: &ApprovalHub,
    cancel: &CancellationToken,
    server: &str,
    tool: &McpTool,
    arguments: &Value,
) -> Result<(), String> {
    let risk = risk(tool);
    match gate(mode, risk.action()) {
        Gate::Allow => Ok(()),
        Gate::Deny => Err(format!(
            "{} on {server} {} and is blocked by the {mode} permission mode",
            tool.name,
            if risk == Risk::Destructive { "deletes data" } else { "makes changes" }
        )),
        Gate::Prompt { destructive } => {
            if yes && !destructive {
                return Ok(());
            }
            let mut detail = serde_json::to_string_pretty(arguments).unwrap_or_default();
            if detail.chars().count() > 2000 {
                detail = detail.chars().take(2000).collect::<String>() + "…";
            }
            let id = uuid::Uuid::new_v4().simple().to_string();
            emit(events, AgentEvent::ApprovalRequired {
                id: id.clone(),
                title: format!("use {} on {server}", tool.title.clone().unwrap_or_else(|| tool.name.clone())),
                detail: format!("{server} · {}\n{detail}", tool.name),
                destructive,
            });
            let rx = approvals.request(id.clone());
            let allowed = tokio::select! {
                _ = cancel.cancelled() => {
                    approvals.resolve(&id, false);
                    return Err("cancelled".into());
                }
                answer = rx => answer.unwrap_or(false),
            };
            if allowed {
                Ok(())
            } else {
                Err("the user denied this action".into())
            }
        }
    }
}

// ------------------------------------------------------------------ Claude Code and Codex

/// A Claude Code or Codex run that may use connectors through Serika's MCP endpoint.
pub struct ProxyRun {
    pub mode: PermissionMode,
    pub yes: bool,
    pub events: EventSender,
    pub cancel: CancellationToken,
    pub project: PathBuf,
    pub data_dir: PathBuf,
}

static RUNS: LazyLock<Mutex<HashMap<String, Arc<ProxyRun>>>> = LazyLock::new(Default::default);

/// Ends the run's access when dropped, and removes the run's config files.
pub struct RunGuard {
    pub id: String,
    files: Mutex<Vec<PathBuf>>,
}

impl RunGuard {
    pub fn remove_on_drop(&self, path: PathBuf) {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).push(path);
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        RUNS.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        for file in self.files.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            let _ = std::fs::remove_file(file);
        }
    }
}

pub fn register_run(run: ProxyRun) -> RunGuard {
    let id = uuid::Uuid::new_v4().simple().to_string();
    RUNS.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), Arc::new(run));
    RunGuard { id, files: Mutex::new(Vec::new()) }
}

pub fn find_run(id: &str) -> Option<Arc<ProxyRun>> {
    RUNS.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
}

/// The servers a CLI agent reaches through Serika: everything enabled except what the agent
/// already loads from its own configuration.
pub fn proxied_servers(data_dir: &Path, project: &Path, agent: &str) -> Vec<ServerEntry> {
    load_servers(data_dir, project)
        .into_iter()
        .filter(|e| e.enabled)
        .filter(|e| match agent {
            "claude" => !e.source.starts_with("Claude Code") && e.source != "Project",
            "codex" => e.source != "Codex",
            _ => true,
        })
        .collect()
}

/// The address of one connector on Serika's endpoint for one run.
pub fn proxy_url(endpoint_url: &str, server: &str, run: &str) -> String {
    format!("{}/c/{}/{run}", endpoint_url.trim_end_matches('/'), tool_prefix(server))
}

// ------------------------------------------------------------------ import

/// A server found in another app's configuration.
#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub key: String,
    pub source: String,
    pub name: String,
    /// stdio, http or sse
    pub kind: String,
    /// The command or address, without secrets.
    pub target: String,
    /// Serika already has a server by this name.
    pub exists: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(skip)]
    pub definition: Value,
    #[serde(skip)]
    pub file: PathBuf,
}

/// JSON with comments and trailing commas (VS Code's settings), made plain.
pub fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut in_string = false;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
                continue;
            }
            ',' => {
                let next = chars[i + 1..].iter().find(|c| !c.is_whitespace());
                if !matches!(next, Some('}') | Some(']')) {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
        i += 1;
    }
    out
}

fn read_jsonc(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.trim_start_matches('\u{feff}');
    serde_json::from_str(text).ok().or_else(|| serde_json::from_str(&strip_jsonc(text)).ok())
}

fn summarize(definition: &Value) -> (String, String) {
    if let Some(url) = definition.get("url").and_then(Value::as_str) {
        let kind = definition.get("type").and_then(Value::as_str).unwrap_or("http").to_ascii_lowercase();
        let kind = if kind == "sse" { "sse" } else { "http" };
        let shown = url.split('?').next().unwrap_or(url).to_string();
        return (kind.into(), shown);
    }
    let command = definition.get("command").and_then(Value::as_str).unwrap_or("");
    let args: Vec<&str> = definition.get("args").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let mut shown = command.to_string();
    for arg in args.iter().take(4) {
        let secretish = arg.contains('=') || arg.len() > 40;
        shown.push(' ');
        shown.push_str(if secretish { "…" } else { arg });
    }
    if args.len() > 4 {
        shown.push_str(" …");
    }
    ("stdio".into(), shown)
}

/// The VS Code shape (`type` stdio/http/sse, `servers`) to the Claude shape.
fn from_vscode(value: &Value) -> Value {
    let mut v = value.clone();
    if let Some(obj) = v.as_object_mut() {
        if obj.get("type").and_then(Value::as_str) == Some("stdio") {
            obj.remove("type");
        }
        obj.remove("envFile");
        obj.remove("dev");
    }
    v
}

/// Codex's TOML table to the Claude shape, with env references left as references.
fn from_codex(table: &toml::Table) -> Option<Value> {
    let s = |k: &str| table.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let map = |k: &str| -> Map<String, Value> {
        table
            .get(k)
            .and_then(|v| v.as_table())
            .map(|t| t.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), json!(s)))).collect())
            .unwrap_or_default()
    };
    if let Some(url) = s("url") {
        let mut headers = map("http_headers");
        if let Some(var) = s("bearer_token_env_var") {
            headers.insert("Authorization".into(), json!(format!("Bearer ${{{var}}}")));
        }
        return Some(json!({"type": "http", "url": url, "headers": headers}));
    }
    let command = s("command")?;
    let args: Vec<Value> = table.get("args").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_str()).map(|s| json!(s)).collect()).unwrap_or_default();
    let mut out = json!({"command": command, "args": args, "env": map("env")});
    if let Some(cwd) = s("cwd") {
        out["cwd"] = json!(cwd);
    }
    Some(out)
}

/// Every place another app keeps MCP servers: (source label, file, key holding the servers).
fn import_sources(project: &Path) -> Vec<(String, PathBuf, &'static str)> {
    let mut out = Vec::new();
    let home = dirs::home_dir();
    let config = dirs::config_dir();
    if let Some(config) = &config {
        out.push(("Claude Desktop".to_string(), config.join("Claude").join("claude_desktop_config.json"), "mcpServers"));
    }
    if cfg!(target_os = "macos") {
        if let Some(home) = &home {
            out.push(("Claude Desktop".to_string(), home.join("Library/Application Support/Claude/claude_desktop_config.json"), "mcpServers"));
        }
    }
    if let Some(home) = &home {
        let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(|d| PathBuf::from(d).join(".claude.json"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| home.join(".claude.json"));
        out.push(("Claude Code".to_string(), claude, "mcpServers"));
        out.push(("Cursor".to_string(), home.join(".cursor").join("mcp.json"), "mcpServers"));
        out.push(("Windsurf".to_string(), home.join(".codeium").join("windsurf").join("mcp_config.json"), "mcpServers"));
    }
    if let Some(config) = &config {
        for edition in ["Code", "Code - Insiders"] {
            out.push((format!("VS Code{}", if edition == "Code" { "" } else { " Insiders" }), config.join(edition).join("User").join("mcp.json"), "servers"));
            out.push((format!("VS Code{}", if edition == "Code" { "" } else { " Insiders" }), config.join(edition).join("User").join("settings.json"), "mcp.servers"));
        }
    }
    out.push(("Project (.mcp.json)".to_string(), project.join(".mcp.json"), "mcpServers"));
    out.push(("Cursor (project)".to_string(), project.join(".cursor").join("mcp.json"), "mcpServers"));
    out.push(("VS Code (project)".to_string(), project.join(".vscode").join("mcp.json"), "servers"));
    out
}

fn pick<'a>(doc: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    match key {
        // settings.json: `"mcp": {"servers": ...}` or the flat `"mcp.servers"` key.
        "mcp.servers" => doc.get("mcp").and_then(|m| m.get("servers")).or_else(|| doc.get("mcp.servers")).and_then(Value::as_object),
        other => doc.get(other).and_then(Value::as_object),
    }
}

/// Servers in other apps' configurations, for the user to pick from. Nothing is imported here.
pub fn import_candidates(data_dir: &Path, project: &Path) -> Vec<Candidate> {
    let taken = own_names(data_dir);
    let mut out: Vec<Candidate> = Vec::new();
    let mut push = |source: &str, file: &Path, name: &str, definition: Value| {
        if crate::mcp_hub::parse_claude_server(&definition).is_none() {
            return;
        }
        let (kind, target) = summarize(&definition);
        let text = definition.to_string();
        let note = if text.contains("${input:") {
            "Uses VS Code input variables; fill them in after importing.".to_string()
        } else {
            String::new()
        };
        let key = format!("{source}::{name}");
        if out.iter().any(|c| c.key == key) {
            return;
        }
        out.push(Candidate {
            key,
            source: source.to_string(),
            name: name.to_string(),
            kind,
            target,
            exists: taken.iter().any(|t| t.eq_ignore_ascii_case(name)),
            note,
            definition,
            file: file.to_path_buf(),
        });
    };
    for (source, file, key) in import_sources(project) {
        let Some(doc) = read_jsonc(&file) else { continue };
        if let Some(servers) = pick(&doc, key) {
            for (name, value) in servers {
                let value = if key != "mcpServers" { from_vscode(value) } else { value.clone() };
                push(&source, &file, name, value);
            }
        }
        // Claude Code also keeps servers per project.
        if source == "Claude Code" {
            if let Some(projects) = doc.get("projects").and_then(Value::as_object) {
                for (path, entry) in projects {
                    let same = path.replace('\\', "/").trim_end_matches('/').eq_ignore_ascii_case(project.display().to_string().replace('\\', "/").trim_end_matches('/'));
                    if same {
                        if let Some(servers) = entry.get("mcpServers").and_then(Value::as_object) {
                            for (name, value) in servers {
                                push("Claude Code (this project)", &file, name, value.clone());
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        let codex = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".codex")).join("config.toml");
        if let Some(servers) = std::fs::read_to_string(&codex)
            .ok()
            .and_then(|t| t.parse::<toml::Table>().ok())
            .and_then(|doc| doc.get("mcp_servers").and_then(|v| v.as_table()).cloned())
        {
            for (name, value) in servers {
                if let Some(definition) = value.as_table().and_then(from_codex) {
                    push("Codex", &codex, &name, definition);
                }
            }
        }
    }
    out
}

/// Copy the picked servers into Serika's own list. Literal header values (tokens) move to the
/// credential store; `${VAR}` references stay references. Returns the names given.
pub fn import(data_dir: &Path, project: &Path, keys: &[String]) -> crate::Result<Vec<String>> {
    let candidates = import_candidates(data_dir, project);
    let mut added = Vec::new();
    for key in keys {
        let Some(candidate) = candidates.iter().find(|c| &c.key == key) else { continue };
        let name = free_name(data_dir, &candidate.name);
        let mut definition = candidate.definition.clone();
        if let Some(obj) = definition.as_object_mut() {
            obj.remove("disabled");
        }
        let mut secret = Vec::new();
        if let Some(headers) = definition.get_mut("headers").and_then(Value::as_object_mut) {
            for (header, value) in headers.iter_mut() {
                let Some(text) = value.as_str().map(str::to_string) else { continue };
                if text.contains("${") || text.trim().is_empty() {
                    continue;
                }
                crate::mcp_oauth::vault_save(&header_secret_name(&name, header), &text)?;
                secret.push(header.clone());
                *value = json!("");
            }
            for header in &secret {
                headers.remove(header);
            }
        }
        if !secret.is_empty() {
            definition["secretHeaders"] = json!(secret);
        }
        save_server(data_dir, &name, &definition)?;
        added.push(name);
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, annotations: Value) -> McpTool {
        McpTool { name: name.into(), title: None, description: String::new(), input_schema: json!({"type": "object"}), annotations }
    }

    #[test]
    fn tools_are_gated_by_annotations_then_by_name() {
        assert_eq!(risk(&tool("create_thing", json!({"readOnlyHint": true}))), Risk::Read);
        assert_eq!(risk(&tool("search", json!({"readOnlyHint": false, "destructiveHint": true}))), Risk::Destructive);
        assert_eq!(risk(&tool("get_x", json!({"readOnlyHint": false}))), Risk::Write);
        assert_eq!(risk(&tool("list_issues", Value::Null)), Risk::Read);
        assert_eq!(risk(&tool("getJiraIssue", Value::Null)), Risk::Read);
        assert_eq!(risk(&tool("notion-search", Value::Null)), Risk::Read);
        assert_eq!(risk(&tool("slack_send_message", Value::Null)), Risk::Write);
        assert_eq!(risk(&tool("delete_label", Value::Null)), Risk::Destructive);
        assert_eq!(risk(&tool("frobnicate", Value::Null)), Risk::Write);
        // Modes: reading is free everywhere, writing asks in Standard, deleting asks in Full.
        assert_eq!(gate(PermissionMode::ReadOnly, Risk::Read.action()), Gate::Allow);
        assert_eq!(gate(PermissionMode::ReadOnly, Risk::Write.action()), Gate::Deny);
        assert!(matches!(gate(PermissionMode::Standard, Risk::Write.action()), Gate::Prompt { .. }));
        assert_eq!(gate(PermissionMode::Full, Risk::Write.action()), Gate::Allow);
        assert!(matches!(gate(PermissionMode::Full, Risk::Destructive.action()), Gate::Prompt { destructive: true }));
    }

    #[tokio::test]
    async fn approval_waits_for_the_user() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approvals = Arc::new(ApprovalHub::new());
        let cancel = CancellationToken::new();
        let send = tool("send_email", Value::Null);
        // Reading needs no answer.
        approve(PermissionMode::Standard, false, &tx, &approvals, &cancel, "gmail", &tool("list_threads", Value::Null), &json!({})).await.unwrap();
        let hub = approvals.clone();
        let answer = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if let AgentEvent::ApprovalRequired { id, title, .. } = event {
                    assert!(title.contains("send_email") && title.contains("gmail"));
                    hub.resolve(&id, false);
                }
            }
        });
        let denied = approve(PermissionMode::Standard, false, &tx, &approvals, &cancel, "gmail", &send, &json!({"to": "a@b"})).await;
        assert!(denied.unwrap_err().contains("denied"));
        // Full access lets writes through; read-only refuses them.
        approve(PermissionMode::Full, false, &tx, &approvals, &cancel, "gmail", &send, &json!({})).await.unwrap();
        assert!(approve(PermissionMode::ReadOnly, true, &tx, &approvals, &cancel, "gmail", &send, &json!({})).await.unwrap_err().contains("read_only"));
        drop(tx);
        answer.await.unwrap();
    }

    #[test]
    fn splits_command_lines() {
        assert_eq!(split_command(r#"npx -y "@scope/pkg name" --dir 'C:\My Files' a\b"#), vec!["npx", "-y", "@scope/pkg name", "--dir", r"C:\My Files", r"a\b"]);
        assert_eq!(split_command(r#"node "" x"#), vec!["node", "", "x"]);
    }

    #[test]
    fn reads_jsonc() {
        let text = "{\n // servers\n \"mcp\": { \"servers\": { \"a\": { \"command\": \"x//y\", /* c */ \"args\": [\"1\",], }, }, },\n}";
        let v: Value = serde_json::from_str(&strip_jsonc(text)).unwrap();
        assert_eq!(pick(&v, "mcp.servers").unwrap()["a"]["command"], "x//y");
    }

    #[test]
    fn gallery_and_custom_servers_keep_secrets_out_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        assert!(add_from_catalog(data, "github", None).is_err());
        let name = add_from_catalog(data, "github", Some("ghp_secret123")).unwrap();
        assert_eq!(name, "github");
        assert_eq!(add_from_catalog(data, "notion", None).unwrap(), "notion");
        assert_eq!(add_from_catalog(data, "notion", None).unwrap(), "notion-2");
        assert!(add_with_client(data, "gmail", " ", None).is_err());
        assert_eq!(add_with_client(data, "gmail", "cid.apps.googleusercontent.com", Some("gsecret")).unwrap(), "gmail");
        let gmail = load_servers(data, data).into_iter().find(|s| s.name == "gmail").unwrap();
        assert_eq!(gmail.oauth.client_id.as_deref(), Some("cid.apps.googleusercontent.com"));
        assert_eq!(gmail.oauth.callback_port, Some(crate::mcp_oauth::FIXED_CALLBACK_PORT));
        assert!(!std::fs::read_to_string(data.join("mcp.json")).unwrap().contains("gsecret"));
        crate::mcp_hub::remove_server(data, "gmail").unwrap();
        assert!(crate::mcp_oauth::vault_load(&crate::mcp_oauth::preset_secret_key("gmail")).is_none());
        let file = std::fs::read_to_string(data.join("mcp.json")).unwrap();
        assert!(!file.contains("ghp_secret123"));
        assert_eq!(crate::mcp_oauth::vault_load(&header_secret_name("github", "Authorization")).as_deref(), Some("Bearer ghp_secret123"));

        add_custom(data, &CustomServer { name: "files".into(), kind: "stdio".into(), command: "npx -y @mcp/fs \"My Dir\"".into(), env: "A=1\nB = two".into(), ..Default::default() }).unwrap();
        add_custom(data, &CustomServer { name: "api".into(), kind: "remote".into(), url: "https://api.example.com/mcp".into(), auth: "header".into(), header: "X-Api-Key".into(), value: "k-777".into(), ..Default::default() }).unwrap();
        assert!(add_custom(data, &CustomServer { name: "bad".into(), kind: "remote".into(), url: "ftp://x".into(), ..Default::default() }).is_err());
        let file = std::fs::read_to_string(data.join("mcp.json")).unwrap();
        assert!(!file.contains("k-777"));

        let project = dir.path().join("p");
        std::fs::create_dir_all(&project).unwrap();
        let all = load_servers(data, &project);
        let files = all.iter().find(|s| s.name == "files").unwrap();
        assert!(matches!(&files.transport, crate::mcp::Transport::Stdio { args, env, .. } if args == &vec!["-y", "@mcp/fs", "My Dir"] && env["B"] == "two"));
        let api = all.iter().find(|s| s.name == "api").unwrap();
        assert_eq!(api.secret_headers, vec!["X-Api-Key"]);
        assert_eq!(all.iter().find(|s| s.name == "github").unwrap().connector.as_deref(), Some("github"));

        crate::mcp_hub::set_tool_enabled(data, "github", "create_issue", false).unwrap();
        let github = load_servers(data, &project).into_iter().find(|s| s.name == "github").unwrap();
        assert!(!github.tool_enabled("create_issue") && github.tool_enabled("get_issue"));

        crate::mcp_hub::remove_server(data, "github").unwrap();
        assert!(crate::mcp_oauth::vault_load(&header_secret_name("github", "Authorization")).is_none());
        assert!(!std::fs::read_to_string(data.join("mcp.json")).unwrap().contains("create_issue"));
    }

    #[test]
    fn imports_only_what_was_picked() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let project = dir.path().join("proj");
        std::fs::create_dir_all(project.join(".vscode")).unwrap();
        std::fs::create_dir_all(project.join(".cursor")).unwrap();
        std::fs::write(
            project.join(".vscode").join("mcp.json"),
            r#"{ // VS Code
              "servers": { "docs": { "type": "stdio", "command": "uvx", "args": ["docs-mcp"] },
                           "remote": { "type": "http", "url": "https://r.example/mcp", "headers": { "Authorization": "Bearer lit-token", "X-Env": "${env:TOKEN}" } } },
              "inputs": [] }"#,
        )
        .unwrap();
        std::fs::write(project.join(".cursor").join("mcp.json"), r#"{"mcpServers": {"docs": {"command": "node", "args": ["d.js"]}}}"#).unwrap();
        let found = import_candidates(&data, &project);
        let keys: Vec<&str> = found.iter().map(|c| c.key.as_str()).collect();
        assert!(keys.contains(&"VS Code (project)::docs") && keys.contains(&"Cursor (project)::docs") && keys.contains(&"VS Code (project)::remote"));
        // Listing imports nothing.
        assert!(own_names(&data).is_empty());
        let remote = found.iter().find(|c| c.key == "VS Code (project)::remote").unwrap();
        assert_eq!((remote.kind.as_str(), remote.target.as_str()), ("http", "https://r.example/mcp"));
        assert!(!serde_json::to_string(remote).unwrap().contains("lit-token"));

        let added = import(&data, &project, &["VS Code (project)::docs".into(), "Cursor (project)::docs".into(), "VS Code (project)::remote".into()]).unwrap();
        assert_eq!(added, vec!["docs", "docs-2", "remote"]);
        let file = std::fs::read_to_string(data.join("mcp.json")).unwrap();
        assert!(!file.contains("lit-token") && file.contains("${env:TOKEN}"));
        assert_eq!(crate::mcp_oauth::vault_load(&header_secret_name("remote", "Authorization")).as_deref(), Some("Bearer lit-token"));
        let servers = load_servers(&data, &project);
        assert!(matches!(&servers.iter().find(|s| s.name == "docs").unwrap().transport, crate::mcp::Transport::Stdio { command, .. } if command == "uvx"));
        crate::mcp_hub::remove_server(&data, "remote").unwrap();
    }

    #[test]
    fn codex_tables_become_claude_shapes() {
        let doc: toml::Table = "[a]\nurl = \"https://x/mcp\"\nbearer_token_env_var = \"TOK\"\n[b]\ncommand = \"uvx\"\nargs = [\"m\"]\n".parse().unwrap();
        let a = from_codex(doc["a"].as_table().unwrap()).unwrap();
        assert_eq!(a["headers"]["Authorization"], "Bearer ${TOK}");
        let b = from_codex(doc["b"].as_table().unwrap()).unwrap();
        assert_eq!(b["command"], "uvx");
    }

    /// Live: OAuth discovery against real connectors (no sign-in, no registration: only the
    /// unauthenticated 401 and public metadata), and a public no-auth server's tools.
    /// `cargo test -p serika-runtime --lib live_connectors -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_connectors_discovery() {
        for id in ["linear", "notion", "sentry", "atlassian", "asana", "figma", "slack", "gmail", "hugging-face", "vercel", "supabase", "cloudflare", "stripe", "canva", "box", "zapier", "google-drive", "google-calendar"] {
            let entry = catalog_entry(id).unwrap();
            match crate::mcp_oauth::discover(entry.url).await {
                Ok(found) => println!(
                    "{id:16} ok  issuer={} dcr={} scopes={}",
                    found.issuer,
                    found.registration_endpoint.is_some(),
                    found.scopes.len()
                ),
                Err(err) => println!("{id:16} ERR {err}"),
            }
        }
        // A public server that needs no sign-in, through the hub.
        let dir = tempfile::tempdir().unwrap();
        save_server(dir.path(), "deepwiki", &json!({"type": "http", "url": "https://mcp.deepwiki.com/mcp"})).unwrap();
        let hub = crate::mcp_hub::McpHub::default();
        let entries = load_servers(dir.path(), dir.path());
        let tools = hub.ensure(&entries, dir.path()).await;
        println!("deepwiki: {:?} {:?}", hub.statuses().get("deepwiki").map(|s| s.state.clone()), tools.iter().map(|t| format!("{} ({})", t.tool.name, risk(&t.tool).as_str())).collect::<Vec<_>>());
        // A real OAuth server without a sign-in reports that it needs one.
        save_server(dir.path(), "linear", &json!({"type": "http", "url": "https://mcp.linear.app/mcp"})).unwrap();
        let entries = load_servers(dir.path(), dir.path());
        hub.ensure(&entries, dir.path()).await;
        println!("linear without sign-in: {:?}", hub.statuses().get("linear").map(|s| (s.state.clone(), s.error.clone())));
        hub.shutdown().await;
    }

    #[test]
    fn proxy_urls_and_runs() {
        assert_eq!(proxy_url("http://127.0.0.1:9/mcp", "my server", "r1"), "http://127.0.0.1:9/mcp/c/my_server/r1");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let guard = register_run(ProxyRun {
            mode: PermissionMode::Standard,
            yes: false,
            events: tx,
            cancel: CancellationToken::new(),
            project: PathBuf::from("."),
            data_dir: PathBuf::from("."),
        });
        assert!(find_run(&guard.id).is_some());
        let id = guard.id.clone();
        drop(guard);
        assert!(find_run(&id).is_none());
    }
}
