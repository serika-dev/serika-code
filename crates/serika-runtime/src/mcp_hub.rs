//! The user's MCP servers: where they are defined, and live connections to them.
//!
//! Servers come from Serika's own `mcp.json` and are imported automatically from wherever the
//! user already set them up: the project's `.mcp.json`, Claude Code (`~/.claude.json`, user
//! and per-project scope), Claude Desktop, and Codex (`~/.codex/config.toml`). Imports are read
//! live, so they stay in sync with those tools. Any server can be switched off in Serika.
//!
//! Serika's own agent sees each tool as `mcp__<server>__<tool>`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::mcp::{Era, McpConnection, McpTool, ToolResult, Transport};

/// One configured server.
#[derive(Debug, Clone, Serialize)]
pub struct ServerEntry {
    pub name: String,
    pub transport: Transport,
    /// "Serika", "Project", "Claude Code", "Claude Code (project)", "Claude Desktop", "Codex".
    pub source: String,
    pub enabled: bool,
    /// Defined in Serika's own file, so Serika may edit or remove it.
    pub editable: bool,
    /// Tools the user switched off for this server.
    pub disabled_tools: Vec<String>,
    /// The gallery connector this server was added from, if any.
    pub connector: Option<String>,
    /// OAuth settings the definition brings (a pre-registered client, scopes).
    pub oauth: crate::mcp_oauth::OAuthSettings,
    /// Headers whose values live in the credential store, not in the file.
    pub secret_headers: Vec<String>,
    /// Serika's data folder, where sign-ins are recorded.
    #[serde(skip)]
    pub data_dir: PathBuf,
}

impl ServerEntry {
    /// The server's address, for remote servers.
    pub fn url(&self) -> Option<&str> {
        match &self.transport {
            Transport::Http { url, .. } | Transport::Sse { url, .. } => Some(url),
            Transport::Stdio { .. } => None,
        }
    }

    pub fn tool_enabled(&self, tool: &str) -> bool {
        !self.disabled_tools.iter().any(|t| t == tool)
    }
}

/// The credential-store name of a secret header of a server.
pub fn header_secret_name(server: &str, header: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c.to_ascii_lowercase() } else { '_' }).collect()
    };
    format!("mcp-header.{}.{}", clean(server), clean(header))
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ServerStatus {
    /// idle, connecting, ready, error, auth (a sign-in is needed)
    pub state: String,
    pub error: Option<String>,
    pub protocol: Option<String>,
    pub era: Option<String>,
    pub server_name: Option<String>,
    pub tools: Vec<ToolInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    /// read, write or destructive: how the tool is gated (see `connectors::risk`).
    pub risk: &'static str,
}

// ------------------------------------------------------------------ configuration

fn serika_file(data_dir: &Path) -> PathBuf {
    data_dir.join("mcp.json")
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// `${VAR}` and `${VAR:-default}`, as Claude Code expands them in MCP configs.
pub fn expand_env(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((n, d)) => (n, Some(d)),
            None => (inner, None),
        };
        match std::env::var(name) {
            Ok(value) if !value.is_empty() => out.push_str(&value),
            _ => out.push_str(default.unwrap_or("")),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(expand_env).collect())
        .unwrap_or_default()
}

fn string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), expand_env(s))))
                .collect()
        })
        .unwrap_or_default()
}

/// A server in the JSON shape Claude Code, Claude Desktop, and `.mcp.json` share.
pub fn parse_claude_server(value: &Value) -> Option<Transport> {
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    let url = value.get("url").and_then(Value::as_str).map(expand_env);
    let headers = string_map(value.get("headers"));
    match (kind.as_str(), url) {
        ("sse", Some(url)) => Some(Transport::Sse { url, headers }),
        ("http" | "streamable-http" | "streamablehttp" | "", Some(url)) => Some(Transport::Http { url, headers }),
        _ => {
            let command = value.get("command").and_then(Value::as_str).map(expand_env)?;
            Some(Transport::Stdio {
                command,
                args: strings(value.get("args")),
                env: string_map(value.get("env")),
                cwd: value.get("cwd").and_then(Value::as_str).map(|c| PathBuf::from(expand_env(c))),
            })
        }
    }
}

/// `[mcp_servers.<name>]` tables from Codex's config.toml. Returns (name, transport, enabled).
pub fn parse_codex(text: &str) -> Vec<(String, Transport, bool)> {
    let Ok(doc) = text.parse::<toml::Table>() else { return Vec::new() };
    let Some(servers) = doc.get("mcp_servers").and_then(|v| v.as_table()) else { return Vec::new() };
    let mut out = Vec::new();
    for (name, value) in servers {
        let Some(table) = value.as_table() else { continue };
        let s = |k: &str| table.get(k).and_then(|v| v.as_str()).map(expand_env);
        let map = |k: &str| -> BTreeMap<String, String> {
            table
                .get(k)
                .and_then(|v| v.as_table())
                .map(|t| t.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), expand_env(s)))).collect())
                .unwrap_or_default()
        };
        let enabled = table.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
        let transport = if let Some(url) = s("url") {
            let mut headers = map("http_headers");
            if let Some(var) = s("bearer_token_env_var") {
                if let Ok(token) = std::env::var(var) {
                    headers.insert("Authorization".into(), format!("Bearer {token}"));
                }
            }
            Transport::Http { url, headers }
        } else if let Some(command) = s("command") {
            let args = table
                .get("args")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str()).map(expand_env).collect())
                .unwrap_or_default();
            Transport::Stdio { command, args, env: map("env"), cwd: s("cwd").map(PathBuf::from) }
        } else {
            continue;
        };
        out.push((name.clone(), transport, enabled));
    }
    out
}

fn same_folder(a: &str, b: &Path) -> bool {
    let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
    norm(a) == norm(&b.display().to_string())
}

fn claude_desktop_file() -> Option<PathBuf> {
    if cfg!(windows) {
        dirs::config_dir().map(|d| d.join("Claude").join("claude_desktop_config.json"))
    } else if cfg!(target_os = "macos") {
        dirs::home_dir().map(|h| h.join("Library/Application Support/Claude/claude_desktop_config.json"))
    } else {
        dirs::config_dir().map(|d| d.join("Claude").join("claude_desktop_config.json"))
    }
}

/// Every MCP server visible from `project`, Serika's own first. A name defined twice keeps the first.
pub fn load_servers(data_dir: &Path, project: &Path) -> Vec<ServerEntry> {
    let own = read_json(&serika_file(data_dir)).unwrap_or_else(|| json!({}));
    let disabled: HashSet<String> = strings(own.get("disabled")).into_iter().map(|n| n.to_ascii_lowercase()).collect();
    let tool_switches = own.get("disabledTools").cloned().unwrap_or_else(|| json!({}));
    let own_servers = own.get("mcpServers").cloned().unwrap_or_else(|| json!({}));
    let mut out: Vec<ServerEntry> = Vec::new();
    let mut add = |name: &str, transport: Transport, source: &str, editable: bool, enabled: bool| {
        if out.iter().any(|s| s.name.eq_ignore_ascii_case(name)) {
            return;
        }
        let enabled = enabled && !disabled.contains(&name.to_ascii_lowercase());
        let definition = if editable { own_servers.get(name).cloned().unwrap_or(Value::Null) } else { Value::Null };
        out.push(ServerEntry {
            name: name.to_string(),
            transport,
            source: source.to_string(),
            enabled,
            editable,
            disabled_tools: strings(tool_switches.get(name)),
            connector: definition.get("connector").and_then(Value::as_str).map(str::to_string),
            oauth: crate::mcp_oauth::OAuthSettings::from_definition(&definition),
            secret_headers: strings(definition.get("secretHeaders")),
            data_dir: data_dir.to_path_buf(),
        });
    };
    let from_map = |map: Option<&Value>, source: &str, editable: bool, add: &mut dyn FnMut(&str, Transport, &str, bool, bool)| {
        if let Some(servers) = map.and_then(Value::as_object) {
            for (name, value) in servers {
                let off = value.get("disabled").and_then(Value::as_bool).unwrap_or(false);
                if let Some(transport) = parse_claude_server(value) {
                    add(name, transport, source, editable, !off);
                }
            }
        }
    };
    from_map(own.get("mcpServers"), "Serika", true, &mut add);
    if let Some(project_file) = read_json(&project.join(".mcp.json")) {
        from_map(project_file.get("mcpServers"), "Project", false, &mut add);
    }
    if let Some(home) = dirs::home_dir() {
        let claude_file = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(|d| PathBuf::from(d).join(".claude.json"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| home.join(".claude.json"));
        if let Some(claude) = read_json(&claude_file) {
            if let Some(projects) = claude.get("projects").and_then(Value::as_object) {
                for (path, entry) in projects {
                    if same_folder(path, project) {
                        from_map(entry.get("mcpServers"), "Claude Code (project)", false, &mut add);
                    }
                }
            }
            from_map(claude.get("mcpServers"), "Claude Code", false, &mut add);
        }
        let codex_home = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".codex"));
        if let Ok(text) = std::fs::read_to_string(codex_home.join("config.toml")) {
            for (name, transport, enabled) in parse_codex(&text) {
                add(&name, transport, "Codex", false, enabled);
            }
        }
    }
    if let Some(desktop) = claude_desktop_file().and_then(|p| read_json(&p)) {
        from_map(desktop.get("mcpServers"), "Claude Desktop", false, &mut add);
    }
    out
}

/// Switch a server on or off in Serika, whatever file defines it.
pub fn set_enabled(data_dir: &Path, name: &str, enabled: bool) -> crate::Result<()> {
    let path = serika_file(data_dir);
    let mut own = read_json(&path).unwrap_or_else(|| json!({}));
    let mut disabled: Vec<String> = strings(own.get("disabled"));
    disabled.retain(|n| !n.eq_ignore_ascii_case(name));
    if !enabled {
        disabled.push(name.to_string());
    }
    own["disabled"] = json!(disabled);
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(path, serde_json::to_string_pretty(&own)?)?;
    Ok(())
}

/// Add or replace a server in Serika's own file. `definition` uses the Claude JSON shape.
pub fn save_server(data_dir: &Path, name: &str, definition: &Value) -> crate::Result<()> {
    let name = name.trim();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') {
        return Err(crate::Error::msg("server names use letters, digits, - _ and ."));
    }
    if parse_claude_server(definition).is_none() {
        return Err(crate::Error::msg("a server needs a \"command\" (local) or a \"url\" (remote)"));
    }
    let path = serika_file(data_dir);
    let mut own = read_json(&path).unwrap_or_else(|| json!({}));
    if !own.get("mcpServers").map(Value::is_object).unwrap_or(false) {
        own["mcpServers"] = json!({});
    }
    own["mcpServers"][name] = definition.clone();
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(path, serde_json::to_string_pretty(&own)?)?;
    Ok(())
}

/// Remove one of Serika's own servers, with its sign-in and stored header secrets.
pub fn remove_server(data_dir: &Path, name: &str) -> crate::Result<()> {
    let path = serika_file(data_dir);
    let mut own = read_json(&path).unwrap_or_else(|| json!({}));
    if let Some(definition) = own.get("mcpServers").and_then(|m| m.get(name)) {
        for header in strings(definition.get("secretHeaders")) {
            crate::mcp_oauth::vault_clear(&header_secret_name(name, &header));
        }
    }
    if let Some(map) = own.get_mut("mcpServers").and_then(Value::as_object_mut) {
        map.remove(name);
    }
    if let Some(map) = own.get_mut("disabledTools").and_then(Value::as_object_mut) {
        map.remove(name);
    }
    crate::mcp_oauth::sign_out(data_dir, name);
    crate::mcp_oauth::vault_clear(&crate::mcp_oauth::preset_secret_key(name));
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(path, serde_json::to_string_pretty(&own)?)?;
    Ok(())
}

/// Switch one tool of a server on or off, whatever file defines the server.
pub fn set_tool_enabled(data_dir: &Path, server: &str, tool: &str, enabled: bool) -> crate::Result<()> {
    let path = serika_file(data_dir);
    let mut own = read_json(&path).unwrap_or_else(|| json!({}));
    if !own.get("disabledTools").map(Value::is_object).unwrap_or(false) {
        own["disabledTools"] = json!({});
    }
    let mut list = strings(own["disabledTools"].get(server));
    list.retain(|t| t != tool);
    if !enabled {
        list.push(tool.to_string());
    }
    if list.is_empty() {
        if let Some(map) = own["disabledTools"].as_object_mut() {
            map.remove(server);
        }
    } else {
        own["disabledTools"][server] = json!(list);
    }
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(path, serde_json::to_string_pretty(&own)?)?;
    Ok(())
}

/// A server in the JSON shape Claude Code reads from `--mcp-config`.
pub fn claude_json(transport: &Transport) -> Value {
    match transport {
        Transport::Stdio { command, args, env, cwd } => {
            let mut v = json!({"type": "stdio", "command": command, "args": args, "env": env});
            if let Some(cwd) = cwd {
                v["cwd"] = json!(cwd);
            }
            v
        }
        Transport::Http { url, headers } => json!({"type": "http", "url": url, "headers": headers}),
        Transport::Sse { url, headers } => json!({"type": "sse", "url": url, "headers": headers}),
    }
}

/// A name the model can use in a tool name: letters, digits, - and _.
pub fn tool_prefix(server: &str) -> String {
    server
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

// ------------------------------------------------------------------ connections

struct Live {
    key: String,
    conn: McpConnection,
    tools: Vec<McpTool>,
    entry: ServerEntry,
    root: PathBuf,
}

#[derive(Default)]
pub struct McpHub {
    live: Mutex<HashMap<String, Arc<Live>>>,
    status: StdMutex<HashMap<String, ServerStatus>>,
    /// Tools switched off, by server, as of the last `ensure`.
    off: StdMutex<HashMap<String, Vec<String>>>,
}

/// Why opening a server failed: it needs a sign-in, or something else went wrong.
enum OpenError {
    Auth(String),
    Other(String),
}

/// True when an MCP error is an HTTP 401/403 from the server.
pub fn is_auth_error(message: &str) -> bool {
    message.contains("HTTP 401") || message.contains("HTTP 403")
}

/// A tool ready for the agent: the server it lives on and its definition.
#[derive(Debug, Clone)]
pub struct AgentTool {
    pub server: String,
    pub tool: McpTool,
}

impl AgentTool {
    pub fn full_name(&self) -> String {
        format!("mcp__{}__{}", tool_prefix(&self.server), self.tool.name)
    }
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

impl McpHub {
    fn set_status(&self, name: &str, status: ServerStatus) {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), status);
    }

    pub fn statuses(&self) -> HashMap<String, ServerStatus> {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Forget a failure or a missing sign-in, so the next `ensure` tries again.
    pub fn clear_status(&self, name: &str) {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).remove(name);
    }

    /// Connect every enabled server (reusing live connections) and return their tools. Servers
    /// not in `entries` (removed, switched off) are disconnected.
    pub async fn ensure(&self, entries: &[ServerEntry], root: &Path) -> Vec<AgentTool> {
        self.ensure_with(entries, root, true).await
    }

    /// Like `ensure`, for some servers only: other connections stay open.
    pub async fn ensure_some(&self, entries: &[ServerEntry], root: &Path) -> Vec<AgentTool> {
        self.ensure_with(entries, root, false).await
    }

    async fn ensure_with(&self, entries: &[ServerEntry], root: &Path, prune: bool) -> Vec<AgentTool> {
        let wanted: Vec<&ServerEntry> = entries.iter().filter(|e| e.enabled).collect();
        // Drop connections whose server is gone, switched off, or redefined.
        if prune {
            let mut live = self.live.lock().await;
            let stale: Vec<String> = live
                .iter()
                .filter(|(name, l)| {
                    !wanted
                        .iter()
                        .any(|e| &e.name == *name && serde_json::to_string(&e.transport).unwrap_or_default() == l.key)
                })
                .map(|(n, _)| n.clone())
                .collect();
            for name in stale {
                if let Some(old) = live.remove(&name) {
                    if let Ok(old) = Arc::try_unwrap(old) {
                        tokio::spawn(async move { old.conn.close().await });
                    }
                }
                self.status.lock().unwrap_or_else(|e| e.into_inner()).remove(&name);
            }
        }
        {
            let mut off = self.off.lock().unwrap_or_else(|e| e.into_inner());
            for entry in &wanted {
                off.insert(entry.name.clone(), entry.disabled_tools.clone());
            }
        }
        let connects = wanted.iter().map(|entry| async move {
            let key = serde_json::to_string(&entry.transport).unwrap_or_default();
            if let Some(existing) = self.live.lock().await.get(&entry.name).cloned() {
                return Some((entry.name.clone(), existing));
            }
            // A server that just failed, or waits for a sign-in, is not retried on every message.
            if self.statuses().get(&entry.name).map(|s| s.state == "error" || s.state == "auth").unwrap_or(false) {
                return None;
            }
            self.set_status(&entry.name, ServerStatus { state: "connecting".into(), ..Default::default() });
            match self.open(entry, root, &key).await {
                Ok(live) => {
                    let live = Arc::new(live);
                    self.live.lock().await.insert(entry.name.clone(), live.clone());
                    Some((entry.name.clone(), live))
                }
                Err(OpenError::Auth(err)) => {
                    self.set_status(&entry.name, ServerStatus { state: "auth".into(), error: Some(err), ..Default::default() });
                    None
                }
                Err(OpenError::Other(err)) => {
                    self.set_status(&entry.name, ServerStatus { state: "error".into(), error: Some(err), ..Default::default() });
                    None
                }
            }
        });
        let ready = futures_util::future::join_all(connects).await;
        let mut tools = Vec::new();
        for (server, live) in ready.into_iter().flatten() {
            let entry = wanted.iter().find(|e| e.name == server);
            for tool in &live.tools {
                if entry.map(|e| e.tool_enabled(&tool.name)).unwrap_or(true) {
                    tools.push(AgentTool { server: server.clone(), tool: tool.clone() });
                }
            }
        }
        tools
    }

    /// The transport with its credentials filled in: header secrets from the credential store
    /// and, for remote servers Serika signed in to, a fresh OAuth access token.
    async fn authorized(entry: &ServerEntry) -> Result<Transport, OpenError> {
        let mut transport = entry.transport.clone();
        let url = entry.url().map(str::to_string);
        if let Transport::Http { headers, .. } | Transport::Sse { headers, .. } = &mut transport {
            for header in &entry.secret_headers {
                if let Some(value) = crate::mcp_oauth::vault_load(&header_secret_name(&entry.name, header)) {
                    headers.insert(header.clone(), value);
                }
            }
            let has_auth = headers.keys().any(|k| k.eq_ignore_ascii_case("authorization") && !headers[k].trim().is_empty());
            if !has_auth {
                if let Some(url) = &url {
                    match crate::mcp_oauth::access_token(&entry.data_dir, &entry.name, url).await {
                        Ok(Some(token)) => {
                            headers.insert("Authorization".into(), format!("Bearer {token}"));
                        }
                        Ok(None) => {}
                        Err(err) => return Err(OpenError::Auth(err.to_string())),
                    }
                }
            }
        }
        Ok(transport)
    }

    async fn open(&self, entry: &ServerEntry, root: &Path, key: &str) -> Result<Live, OpenError> {
        let mut transport = Self::authorized(entry).await?;
        let mut connected = McpConnection::connect(&transport, "serika-code", crate::client::VERSION, Some(root), CONNECT_TIMEOUT).await;
        // An access token the server no longer takes: renew it once and try again.
        if let (Err(err), Some(url)) = (&connected, entry.url()) {
            if is_auth_error(&err.to_string()) && crate::mcp_oauth::signed_in(&entry.data_dir, &entry.name, url) {
                if crate::mcp_oauth::refresh(&entry.data_dir, &entry.name).await.is_ok() {
                    transport = Self::authorized(entry).await?;
                    connected = McpConnection::connect(&transport, "serika-code", crate::client::VERSION, Some(root), CONNECT_TIMEOUT).await;
                }
            }
        }
        let conn = match connected {
            Ok(conn) => conn,
            Err(err) => {
                let text = err.to_string();
                return Err(if entry.url().is_some() && is_auth_error(&text) {
                    OpenError::Auth(format!("{} needs you to sign in.", entry.name))
                } else {
                    OpenError::Other(text)
                });
            }
        };
        let tools = match conn.list_tools().await {
            Ok(tools) => tools,
            Err(err) => {
                let tail = conn.stderr_tail();
                conn.close().await;
                return Err(OpenError::Other(if tail.trim().is_empty() { err.to_string() } else { format!("{err}\n{}", tail.trim()) }));
            }
        };
        self.set_status(&entry.name, ServerStatus {
            state: "ready".into(),
            error: None,
            protocol: Some(conn.protocol_version().to_string()),
            era: Some(match conn.era() { Era::Modern => "modern".into(), Era::Legacy => "legacy".into() }),
            server_name: conn.server_name(),
            tools: tools
                .iter()
                .map(|t| ToolInfo { name: t.name.clone(), description: t.description.clone(), risk: crate::connectors::risk(t).as_str() })
                .collect(),
        });
        Ok(Live { key: key.to_string(), conn, tools, entry: entry.clone(), root: root.to_path_buf() })
    }

    /// The server and definition behind an agent tool name, while it is connected.
    pub async fn lookup(&self, full_name: &str) -> Option<(String, McpTool)> {
        let live = self.live.lock().await;
        for (server, conn) in live.iter() {
            let prefix = format!("mcp__{}__", tool_prefix(server));
            if let Some(tool) = full_name.strip_prefix(&prefix) {
                if let Some(found) = conn.tools.iter().find(|t| t.name == tool) {
                    return Some((server.clone(), found.clone()));
                }
            }
        }
        None
    }

    /// True when the user switched this tool off.
    pub fn is_off(&self, server: &str, tool: &str) -> bool {
        self.off.lock().unwrap_or_else(|e| e.into_inner()).get(server).map(|l| l.iter().any(|t| t == tool)).unwrap_or(false)
    }

    /// Reconnect one server now (after an error, or to refresh its tools).
    pub async fn restart(&self, entries: &[ServerEntry], name: &str, root: &Path) -> ServerStatus {
        if let Some(old) = self.live.lock().await.remove(name) {
            if let Ok(old) = Arc::try_unwrap(old) {
                old.conn.close().await;
            }
        }
        self.status.lock().unwrap_or_else(|e| e.into_inner()).remove(name);
        if let Some(entry) = entries.iter().find(|e| e.name == name) {
            let mut one = entry.clone();
            one.enabled = true;
            self.ensure_some(std::slice::from_ref(&one), root).await;
        }
        self.statuses().get(name).cloned().unwrap_or_default()
    }

    /// Run a tool by its agent name (`mcp__server__tool`). A remote server that rejects an
    /// expired sign-in is reconnected (with a renewed token) and the call tried once more.
    pub async fn call(&self, full_name: &str, arguments: Value, timeout: Duration) -> Result<ToolResult, String> {
        let live: Vec<(String, Arc<Live>)> = self.live.lock().await.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (server, conn) in live {
            let prefix = format!("mcp__{}__", tool_prefix(&server));
            if let Some(tool) = full_name.strip_prefix(&prefix) {
                if conn.tools.iter().any(|t| t.name == tool) {
                    if self.is_off(&server, tool) {
                        return Err(format!("{tool} is switched off for {server} in Settings → Connectors"));
                    }
                    let first = conn.conn.call_tool(tool, arguments.clone(), timeout).await.map_err(|e| e.to_string());
                    let Err(err) = &first else { return first };
                    if !(conn.entry.url().is_some() && is_auth_error(err)) {
                        return first;
                    }
                    let entry = conn.entry.clone();
                    let root = conn.root.clone();
                    self.live.lock().await.remove(&server);
                    let _ = crate::mcp_oauth::refresh(&entry.data_dir, &entry.name).await;
                    match self.open(&entry, &root, &conn.key).await {
                        Ok(fresh) => {
                            let fresh = Arc::new(fresh);
                            self.live.lock().await.insert(server.clone(), fresh.clone());
                            return fresh.conn.call_tool(tool, arguments, timeout).await.map_err(|e| e.to_string());
                        }
                        Err(OpenError::Auth(message)) => {
                            self.set_status(&server, ServerStatus { state: "auth".into(), error: Some(message.clone()), ..Default::default() });
                            return Err(format!("{message} Open Settings → Connectors to sign in again."));
                        }
                        Err(OpenError::Other(message)) => return Err(message),
                    }
                }
            }
        }
        Err(format!("no connected MCP server offers {full_name}"))
    }

    pub async fn shutdown(&self) {
        let all: Vec<Arc<Live>> = self.live.lock().await.drain().map(|(_, v)| v).collect();
        for live in all {
            if let Ok(live) = Arc::try_unwrap(live) {
                live.conn.close().await;
            }
        }
    }
}

/// The part of the system prompt that lists MCP tools, kept within a budget.
pub fn instructions(tools: &[AgentTool]) -> String {
    if tools.is_empty() {
        return String::new();
    }
    let mut out = String::from("MCP tools (from the user's MCP servers). Call them like any other tool, one tag per argument; an argument that is an object or a list is written as JSON inside its tag. Argument schemas:\n");
    let mut used = out.len();
    for tool in tools {
        let schema = tool.tool.input_schema.get("properties").cloned().unwrap_or_else(|| json!({}));
        let mut schema = schema.to_string();
        if schema.len() > 700 {
            schema = schema.chars().take(700).collect::<String>() + "…";
        }
        let description: String = tool.tool.description.chars().take(300).collect();
        let line = format!("- {} {}: {}\n", tool.full_name(), schema, description.replace('\n', " "));
        if used + line.len() > 16_000 {
            out.push_str("- (more tools are available but not listed)\n");
            break;
        }
        used += line.len();
        out.push_str(&line);
    }
    out
}

/// Turn a tool result into the text the model reads.
pub fn result_text(result: &ToolResult) -> String {
    let mut text = result.text.clone();
    if !result.images.is_empty() {
        text.push_str(&format!("\n[{} image(s) returned]", result.images.len()));
    }
    if text.chars().count() > 30_000 {
        text = text.chars().take(30_000).collect::<String>() + "\n… [cut]";
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_and_codex_shapes() {
        std::env::set_var("SERIKA_TEST_TOKEN", "abc");
        let stdio = parse_claude_server(&json!({"command": "npx", "args": ["-y", "pkg"], "env": {"K": "${SERIKA_TEST_TOKEN}"}})).unwrap();
        match stdio {
            Transport::Stdio { command, args, env, .. } => {
                assert_eq!(command, "npx");
                assert_eq!(args, vec!["-y", "pkg"]);
                assert_eq!(env.get("K").map(String::as_str), Some("abc"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(parse_claude_server(&json!({"type": "sse", "url": "https://x/sse"})), Some(Transport::Sse { .. })));
        assert!(matches!(parse_claude_server(&json!({"url": "https://x/mcp"})), Some(Transport::Http { .. })));
        assert_eq!(expand_env("${SERIKA_NOPE_VAR:-dflt}/x"), "dflt/x");

        let codex = parse_codex("[mcp_servers.docs]\ncommand = \"uvx\"\nargs = [\"docs-mcp\"]\n[mcp_servers.remote]\nurl = \"https://r/mcp\"\nenabled = false\n");
        assert_eq!(codex.len(), 2);
        assert!(matches!(&codex[0].1, Transport::Stdio { command, .. } if command == "uvx"));
        assert!(!codex.iter().find(|(n, _, _)| n == "remote").unwrap().2);
    }

    #[test]
    fn serika_servers_save_toggle_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(".mcp.json"), r#"{"mcpServers":{"proj-tool":{"command":"node","args":["s.js"]}}}"#).unwrap();
        save_server(&data, "files", &json!({"command": "npx", "args": ["fs"]})).unwrap();
        assert!(save_server(&data, "bad name", &json!({"command": "x"})).is_err());
        let all = load_servers(&data, &project);
        let files = all.iter().find(|s| s.name == "files").unwrap();
        assert!(files.editable && files.enabled && files.source == "Serika");
        assert_eq!(all.iter().find(|s| s.name == "proj-tool").unwrap().source, "Project");
        set_enabled(&data, "proj-tool", false).unwrap();
        assert!(!load_servers(&data, &project).iter().find(|s| s.name == "proj-tool").unwrap().enabled);
        remove_server(&data, "files").unwrap();
        assert!(!load_servers(&data, &project).iter().any(|s| s.name == "files"));
        assert_eq!(tool_prefix("my server!"), "my_server_");
    }
}
