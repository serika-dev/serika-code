//! Antigravity, Google's coding agent, on the user's own Google sign-in.
//!
//! Serika talks to `agy acp`: the Agent Client Protocol, JSON-RPC 2.0 with one message per line
//! over stdio, the way T3 Code does. ACP lets Serika add its own instructions to Antigravity's
//! system prompt, hand it Serika's MCP servers (browser, Pilot, connectors) for one session, and
//! answer every permission request itself, so Antigravity's approvals show up in Serika like any
//! other.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout};

use super::{
    ask_json_lines, capture, clip, command_for, find_cli, first_line, load_usage, now_secs, provider_models, save_usage,
    AgentModel, CliAgent, ProviderStatus, ProviderUsage, RunState, UsageWindowInfo,
};
use crate::agent::{TaskOutcome, TaskRequest};
use crate::config::Config;
use crate::diffutil::unified_diff;
use crate::error::{Error, Result};
use crate::events::{emit, AgentEvent, FileDiff};
use crate::permissions::PermissionMode;
use crate::Runtime;

const KEY: &str = "antigravity";

/// `agy`, or `antigravity` where the installer names it that.
pub(super) fn find_binary(config: &Config) -> Option<PathBuf> {
    find_cli("agy", config.antigravity_path.as_deref()).or_else(|| find_cli("antigravity", None))
}

fn install_hint() -> &'static str {
    if cfg!(windows) {
        "irm https://antigravity.google/cli/install.ps1 | iex"
    } else {
        "curl -fsSL https://antigravity.google/cli/install.sh | bash"
    }
}

fn initialize_params() -> Value {
    json!({
        "protocolVersion": 1,
        "clientInfo": {"name": "serika_code", "title": "Serika Code", "version": crate::client::VERSION},
        // Antigravity reads and writes files and runs commands itself.
        "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false}
    })
}

/// A JSON-RPC error as a sentence, with sign-in trouble spelled out.
fn rpc_error_text(error: &Value) -> String {
    let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
    let message = error.get("message").and_then(Value::as_str).unwrap_or("").trim();
    if code == -32000 || message.starts_with("No browser is available here") || message.to_ascii_lowercase().contains("sign in") {
        return "Antigravity needs you to sign in. Run `agy` in a terminal and sign in with Google, then try again.".into();
    }
    if message.is_empty() {
        format!("Antigravity answered with error {code}")
    } else {
        message.to_string()
    }
}

// ------------------------------------------------------------------ models

/// Models from a `session/new` result: one entry per model family, each taking the thinking
/// levels Antigravity offers, plus "Default" for whatever Antigravity has selected.
pub fn parse_models(result: &Value) -> Vec<AgentModel> {
    let options = result.get("configOptions").and_then(Value::as_array);
    let find = |id: &str| options.and_then(|list| list.iter().find(|c| c["id"] == id || c["category"] == id));
    let levels = find("thought_level");
    let efforts: Vec<String> = levels
        .and_then(|c| c["options"].as_array())
        .map(|list| list.iter().filter_map(|o| o["value"].as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let default_effort = levels.and_then(|c| c["currentValue"].as_str()).map(str::to_string);
    let model = |value: &str, name: &str, description: Option<String>, is_default: bool| AgentModel {
        id: format!("{KEY}/{value}"),
        name: name.to_string(),
        description,
        provider: Some(KEY.to_string()),
        is_default,
        efforts: efforts.clone(),
        default_effort: default_effort.clone(),
    };

    let mut models = Vec::new();
    if let Some(select) = find("model") {
        let rows: Vec<(String, String)> = select["options"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|o| {
                        let value = o["value"].as_str()?.trim();
                        let name = o["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(value);
                        (!value.is_empty()).then(|| (value.to_string(), name.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let current = select["currentValue"].as_str().unwrap_or("");
        let current_name = rows.iter().find(|(v, _)| v == current).map(|(_, n)| n.clone());
        models.push(model(
            "default",
            "Default",
            Some(match current_name {
                Some(name) => format!("{name} · Your current Antigravity model"),
                None => "Your current Antigravity model".to_string(),
            }),
            true,
        ));
        for (value, name) in rows {
            models.push(model(&value, &name, None, false));
        }
        return models;
    }
    // Older runtimes list concrete models only, with the thinking level in the id.
    if let Some(list) = result.pointer("/models/availableModels").and_then(Value::as_array) {
        for item in list {
            let Some(id) = item["modelId"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
            let name = item["name"].as_str().unwrap_or(id);
            models.push(AgentModel {
                id: format!("{KEY}/{id}"),
                name: name.to_string(),
                provider: Some(KEY.to_string()),
                ..AgentModel::default()
            });
        }
    }
    models
}

fn tier_path(data_dir: &Path) -> PathBuf {
    data_dir.join("antigravity-tier.txt")
}

/// Ask `agy acp` for its models. Opening a session sends no prompt, so it costs nothing.
pub(super) async fn discover_models(binary: &Path, data_dir: &Path) -> Result<Vec<AgentModel>> {
    let mut command = command_for(binary);
    command.arg("acp").env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": initialize_params()}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": std::env::temp_dir(), "mcpServers": []}}),
    ];
    let reply = ask_json_lines(command, &requests, Duration::from_secs(40), |v| {
        v.get("method").is_none() && v.get("id").and_then(Value::as_i64) == Some(2)
    })
    .await?;
    if let Some(error) = reply.get("error") {
        return Err(Error::msg(rpc_error_text(error)));
    }
    let result = reply.get("result").cloned().unwrap_or(Value::Null);
    if let Some(tier) = result.pointer("/_meta/antigravity/tier/name").and_then(Value::as_str) {
        let _ = std::fs::write(tier_path(data_dir), tier.trim());
    }
    let models = parse_models(&result);
    if models.is_empty() {
        return Err(Error::msg("Antigravity listed no models"));
    }
    Ok(models)
}

// ------------------------------------------------------------------ status and limits

/// Seconds since 1970 for an RFC 3339 time such as `2026-12-26T19:12:01Z`.
pub fn parse_rfc3339(text: &str) -> Option<i64> {
    let text = text.trim();
    let num = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !matches!(text.as_bytes().get(10), Some(b'T' | b't' | b' ')) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Skip a fraction, then read the offset.
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        rest = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset = match rest {
        "" | "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let hours = rest.get(1..3)?.parse::<i64>().ok()?;
            let minutes = rest.get(4..6).and_then(|m| m.parse::<i64>().ok()).unwrap_or(0);
            sign * (hours * 3600 + minutes * 60)
        }
    };
    // Days since 1970 (Howard Hinnant's days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// `agy usage --json`: each model group has a 5-hour and a weekly window.
pub fn parse_usage(text: &str) -> Option<ProviderUsage> {
    let value: Value = text
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .find_map(|l| serde_json::from_str(l).ok())
        .or_else(|| serde_json::from_str(text.trim()).ok())?;
    if value.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        return None;
    }
    let groups = value.pointer("/command/data/groups")?.as_array()?;
    let mut windows = Vec::new();
    for (g, group) in groups.iter().enumerate() {
        let name = group["name"].as_str().unwrap_or("Models").trim();
        let short = name.strip_suffix(" Models").or_else(|| name.strip_suffix(" models")).unwrap_or(name);
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            let window = bucket["window"].as_str().unwrap_or("");
            let remaining = bucket["remaining_fraction"].as_f64().unwrap_or(1.0).clamp(0.0, 1.0);
            let resets_at = bucket["reset_time"].as_str().and_then(parse_rfc3339).filter(|t| *t > 0);
            let label = match window {
                "5h" => "5-hour",
                "weekly" => "Weekly",
                other => other,
            };
            windows.push((
                (g, if window == "5h" { 0 } else { 1 }),
                UsageWindowInfo {
                    key: bucket["id"].as_str().unwrap_or(window).to_string(),
                    label: format!("{short} · {label}"),
                    used: 1.0 - remaining,
                    resets_at,
                    status: if remaining <= 0.0 { "rejected" } else { "allowed" }.to_string(),
                },
            ));
        }
    }
    windows.sort_by_key(|(order, _)| *order);
    let windows: Vec<UsageWindowInfo> = windows.into_iter().map(|(_, w)| w).collect();
    Some(ProviderUsage {
        limited: windows.iter().any(|w| w.status == "rejected"),
        windows,
        updated_at: now_secs(),
        message: None,
    })
}

pub async fn status(config: &Config, data_dir: &Path, refresh: bool) -> ProviderStatus {
    let agent = CliAgent::Antigravity;
    let mut status = ProviderStatus {
        id: agent.key().to_string(),
        name: agent.label().to_string(),
        installed: false,
        binary: None,
        version: None,
        signed_in: None,
        account: None,
        plan: None,
        detail: "Antigravity is not installed.".to_string(),
        install_hint: install_hint().to_string(),
        login_hint: "agy".to_string(),
        docs_url: "https://antigravity.google".to_string(),
        usage_url: "https://antigravity.google".to_string(),
        usage: load_usage(data_dir, KEY),
        models: agent.fallback_models(),
        models_live: false,
        effort: config.antigravity_effort.clone(),
    };
    let Some(binary) = find_binary(config) else {
        return status;
    };
    status.installed = true;
    status.binary = Some(binary.display().to_string());
    let models = {
        let (binary, config, data_dir) = (binary.clone(), config.clone(), data_dir.to_path_buf());
        tokio::spawn(async move { provider_models(agent, Some(&binary), &config, &data_dir, refresh).await })
    };

    let mut version = command_for(&binary);
    version.arg("--version").env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    if let Some((_, text)) = capture(version, Duration::from_secs(10)).await {
        status.version = text.lines().next().map(|l| l.trim().to_string()).filter(|l| !l.is_empty());
    }

    // The limits double as the sign-in check: only a signed-in account has them.
    let mut usage = command_for(&binary);
    usage.args(["usage", "--json"]).env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    usage.current_dir(std::env::temp_dir());
    match capture(usage, Duration::from_secs(20)).await {
        Some((_, text)) => match parse_usage(&text) {
            Some(limits) => {
                save_usage(data_dir, KEY, &limits);
                status.usage = Some(limits);
                status.signed_in = Some(true);
                status.detail = "Signed in with Google.".to_string();
            }
            None if text.to_ascii_lowercase().contains("sign in") || text.to_ascii_lowercase().contains("log in") => {
                status.signed_in = Some(false);
                status.detail = "Not signed in. Run `agy` in a terminal and sign in with Google.".to_string();
            }
            None => status.detail = "Installed. Could not read the sign-in status.".to_string(),
        },
        None => status.detail = "Installed. The sign-in check timed out.".to_string(),
    }
    if let Ok((models, live)) = models.await {
        status.models = models;
        status.models_live = live;
    }
    if status.signed_in == Some(true) {
        status.plan = std::fs::read_to_string(tier_path(data_dir)).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    }
    status
}

// ------------------------------------------------------------------ permissions

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
    Ask { destructive: bool },
}

/// What Serika does with a permission request, by the chat's permission mode and the kind of
/// tool call (ACP kinds: read, edit, delete, move, search, execute, think, fetch, other).
pub fn decide(mode: PermissionMode, kind: &str) -> Decision {
    let looks = matches!(kind, "read" | "search" | "think" | "fetch");
    let edits = matches!(kind, "edit" | "move");
    if kind == "delete" {
        return if mode == PermissionMode::ReadOnly { Decision::Deny } else { Decision::Ask { destructive: true } };
    }
    match mode {
        PermissionMode::Full => Decision::Allow,
        _ if looks => Decision::Allow,
        PermissionMode::ReadOnly => Decision::Deny,
        PermissionMode::Standard if edits => Decision::Allow,
        PermissionMode::Standard | PermissionMode::Restricted => Decision::Ask { destructive: false },
    }
}

/// Antigravity's own mode for a permission mode. Serika still answers each request itself.
fn mode_value(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly | PermissionMode::Restricted => "default",
        PermissionMode::Standard => "accept-edits",
        PermissionMode::Full => "auto",
    }
}

/// The option to send back: `allow_once` or `reject_once` (never "always", which Antigravity
/// would remember outside Serika).
fn pick_option(options: &[Value], allow: bool) -> Option<String> {
    let kind = if allow { "allow_once" } else { "reject_once" };
    options
        .iter()
        .find(|o| o["kind"] == kind)
        .or_else(|| options.iter().find(|o| o["optionId"] == if allow { "allow" } else { "deny" }))
        .and_then(|o| o["optionId"].as_str().map(str::to_string))
}

/// The tool call's arguments, without the summary Antigravity adds for itself.
fn tool_input(call: &Value) -> Value {
    let mut input = call.get("rawInput").or_else(|| call.get("args")).cloned().unwrap_or(Value::Null);
    if let Some(map) = input.as_object_mut() {
        map.remove("toolSummary");
    }
    input
}

/// True when the call goes to one of Serika's own MCP servers. Serika asks for those itself
/// (Pilot's consent and reviews, connector approvals), so Antigravity need not ask again.
fn calls_serika(call: &Value, servers: &[String]) -> bool {
    let mut words = vec![
        call["name"].as_str().unwrap_or("").to_ascii_lowercase(),
        call["title"].as_str().unwrap_or("").to_ascii_lowercase(),
    ];
    let input = tool_input(call);
    for key in ["ServerName", "serverName", "server", "Server"] {
        if let Some(name) = input.get(key).and_then(Value::as_str) {
            words.push(name.to_ascii_lowercase());
        }
    }
    servers.iter().any(|server| {
        let server = server.to_ascii_lowercase();
        words.iter().any(|w| {
            *w == server
                || w.starts_with(&format!("{server}_"))
                || w.starts_with(&format!("{server}."))
                || w.starts_with(&format!("{server}/"))
                || w.contains(&format!("mcp_{server}_"))
                || w.contains(&format!("mcp__{server}__"))
        })
    })
}

// ------------------------------------------------------------------ the run

/// What `run_cli_agent` prepared for an Antigravity turn.
pub(super) struct Prepared {
    pub binary: PathBuf,
    pub session_id: String,
    pub resume: Option<String>,
    /// The prompt for the resumed Antigravity session (or a new one, without `resume`).
    pub prompt: String,
    /// The prompt with the whole conversation, for when resuming fails.
    pub fresh_prompt: Option<String>,
    pub note: String,
    pub model: String,
    pub effort: Option<String>,
    pub permission: PermissionMode,
    pub images: Vec<PathBuf>,
    pub attachment_dir: Option<PathBuf>,
    pub connector_run: crate::connectors::RunGuard,
}

struct Conn {
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: i64,
}

impl Conn {
    async fn send(&mut self, value: &Value) -> Result<()> {
        self.stdin.write_all(format!("{value}\n").as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }
}

struct Turn<'a> {
    rt: &'a Runtime,
    request: &'a TaskRequest,
    session_id: &'a str,
    permission: PermissionMode,
    /// Serika's MCP servers in this session.
    servers: Vec<String>,
    state: RunState,
    started: HashSet<String>,
    finished: HashSet<String>,
    /// A tool ran since the last text, so the next text starts a new paragraph.
    gap: bool,
}

impl Turn<'_> {
    /// Send a request and handle what Antigravity sends meanwhile, until its answer arrives.
    async fn call(&mut self, conn: &mut Conn, method: &str, params: Value, wait: Option<Duration>) -> Result<Value> {
        let id = conn.next_id;
        conn.next_id += 1;
        conn.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await?;
        let mut deadline = wait.map(|w| tokio::time::Instant::now() + w);
        let mut cancelled = false;
        loop {
            let timer = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            let line = tokio::select! {
                _ = self.request.cancel.cancelled(), if !cancelled => {
                    cancelled = true;
                    if method != "session/prompt" {
                        return Err(Error::Cancelled);
                    }
                    // Ask Antigravity to stop, and give it a moment to wrap up the turn.
                    if let Some(session) = params.get("sessionId") {
                        let _ = conn.send(&json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}})).await;
                    }
                    deadline = Some(tokio::time::Instant::now() + Duration::from_secs(5));
                    continue;
                }
                _ = timer => {
                    return Err(if cancelled { Error::Cancelled } else { Error::msg(format!("Antigravity did not answer {method} in time")) });
                }
                line = conn.lines.next_line() => line,
            };
            let line = match line {
                Ok(Some(line)) => line,
                Ok(None) => return Err(if cancelled { Error::Cancelled } else { Error::msg("Antigravity closed the connection") }),
                Err(err) => return Err(Error::msg(format!("error reading Antigravity: {err}"))),
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(name) = message.get("method").and_then(Value::as_str) {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                match message.get("id").cloned() {
                    Some(request_id) => {
                        let reply = match self.answer(name, &params).await {
                            Ok(result) => json!({"jsonrpc": "2.0", "id": request_id, "result": result}),
                            Err((code, text)) => json!({"jsonrpc": "2.0", "id": request_id, "error": {"code": code, "message": text}}),
                        };
                        conn.send(&reply).await?;
                    }
                    None => self.update(&params),
                }
                continue;
            }
            if message.get("id").and_then(Value::as_i64) != Some(id) {
                continue;
            }
            if cancelled {
                return Err(Error::Cancelled);
            }
            if let Some(error) = message.get("error") {
                return Err(Error::msg(rpc_error_text(error)));
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// A request from Antigravity. Only permission requests are expected.
    async fn answer(&mut self, method: &str, params: &Value) -> std::result::Result<Value, (i64, String)> {
        if method != "session/request_permission" {
            return Err((-32601, format!("Serika Code does not handle {method}")));
        }
        let call = params.get("toolCall").cloned().unwrap_or(Value::Null);
        let options = params["options"].as_array().cloned().unwrap_or_default();
        let cancelled = json!({"outcome": {"outcome": "cancelled"}});
        let call_id = call["toolCallId"].as_str().unwrap_or("");
        // A multiple-choice question rather than an approval: Serika has no way to show it yet.
        if call_id.starts_with("interaction_") {
            emit(&self.request.events, AgentEvent::Status("Antigravity asked a question; it carries on without an answer.".into()));
            return Ok(cancelled);
        }
        let kind = call["kind"].as_str().unwrap_or("other");
        let decision = if calls_serika(&call, &self.servers) { Decision::Allow } else { decide(self.permission, kind) };
        let allow = match decision {
            Decision::Allow => true,
            Decision::Deny => {
                self.state.denials.push(call["title"].as_str().or(call["name"].as_str()).unwrap_or(kind).to_string());
                false
            }
            Decision::Ask { destructive } if self.request.yes && !destructive => true,
            Decision::Ask { destructive } => {
                let title = call["title"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(call["name"].as_str().unwrap_or("a tool"));
                let title = match kind {
                    "execute" => format!("run {}", clip(title, 120)),
                    "delete" => format!("delete {}", clip(title, 120)),
                    "edit" | "move" => format!("change {}", clip(title, 120)),
                    _ => format!("use {}", clip(title, 120)),
                };
                let detail = clip(&serde_json::to_string_pretty(&tool_input(&call)).unwrap_or_default(), 2000);
                let id = uuid::Uuid::new_v4().simple().to_string();
                emit(&self.request.events, AgentEvent::ApprovalRequired {
                    id: id.clone(),
                    title,
                    detail: format!("Antigravity · {}\n{detail}", call["name"].as_str().unwrap_or(kind)),
                    destructive,
                });
                let rx = self.rt.approvals.request(id.clone());
                tokio::select! {
                    _ = self.request.cancel.cancelled() => {
                        self.rt.approvals.resolve(&id, false);
                        return Ok(cancelled);
                    }
                    answer = rx => answer.unwrap_or(false),
                }
            }
        };
        Ok(match pick_option(&options, allow) {
            Some(option) => json!({"outcome": {"outcome": "selected", "optionId": option}}),
            None => cancelled,
        })
    }

    /// A `session/update` notification.
    fn update(&mut self, params: &Value) {
        let Some(update) = params.get("update") else { return };
        let events = &self.request.events;
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                let Some(text) = update.pointer("/content/text").and_then(Value::as_str) else { return };
                if self.gap && !self.state.text.trim().is_empty() {
                    self.state.text.push_str("\n\n");
                    emit(events, AgentEvent::MessageChunk { text: "\n\n".into() });
                }
                self.gap = false;
                self.state.text.push_str(text);
                emit(events, AgentEvent::MessageChunk { text: text.to_string() });
            }
            Some("agent_thought_chunk") => {
                if let Some(text) = update.pointer("/content/text").and_then(Value::as_str) {
                    self.state.reasoning.push_str(text);
                    emit(events, AgentEvent::ReasoningChunk { text: text.to_string() });
                }
            }
            Some("tool_call" | "tool_call_update") => self.tool(update),
            _ => {}
        }
    }

    fn tool(&mut self, update: &Value) {
        let Some(id) = update["toolCallId"].as_str().filter(|i| !i.is_empty()).map(str::to_string) else { return };
        let events = &self.request.events;
        let name = update["name"]
            .as_str()
            .or(update["kind"].as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("tool")
            .to_string();
        if update.get("rawInput").is_some() || update.get("args").is_some() {
            self.state.tools.insert(id.clone(), (name.clone(), tool_input(update)));
        }
        let (name, input) = self.state.tools.get(&id).cloned().unwrap_or((name, Value::Null));
        if self.started.insert(id.clone()) {
            self.gap = true;
            emit(events, AgentEvent::ToolRequested { id: id.clone(), name: name.clone(), arguments: input.to_string() });
            emit(events, AgentEvent::ToolStarted { id: id.clone(), name: name.clone() });
        }
        let status = update["status"].as_str().unwrap_or("");
        if !matches!(status, "completed" | "failed") || !self.finished.insert(id.clone()) {
            return;
        }
        let content = update["content"].as_array().cloned().unwrap_or_default();
        let mut output: String = content
            .iter()
            .filter_map(|c| c.pointer("/content/text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if output.trim().is_empty() {
            output = match update.get("rawOutput") {
                Some(Value::String(text)) => text.clone(),
                Some(raw) => raw.get("output").and_then(Value::as_str).map(str::to_string).unwrap_or_default(),
                None => String::new(),
            };
        }
        let exit_ok = update.pointer("/rawOutput/exit_code").and_then(Value::as_i64).is_none_or(|c| c == 0);
        let ok = status == "completed" && exit_ok;
        emit(events, AgentEvent::ToolOutput { id: id.clone(), stream: clip(&output, 6000) });
        if ok {
            for change in content.iter().filter(|c| c["type"] == "diff") {
                let Some(path) = change["path"].as_str() else { continue };
                let shown = Path::new(path)
                    .strip_prefix(&self.request.project)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| path.replace('\\', "/"));
                let new: String = change["newText"].as_str().unwrap_or("").lines().take(400).collect::<Vec<_>>().join("\n");
                let diff = unified_diff(&shown, change["oldText"].as_str().unwrap_or(""), &new);
                let _ = self.rt.sessions.record_change(self.session_id, &shown, &diff);
                emit(events, AgentEvent::FileChanged(FileDiff { path: shown, diff }));
            }
        }
        let _ = self.rt.sessions.record_tool(&id, self.session_id, &name, &input.to_string(), &clip(&output, 6000), ok);
        let title = update["title"].as_str().unwrap_or("");
        emit(events, AgentEvent::ToolFinished {
            id,
            name,
            ok,
            summary: first_line(if output.trim().is_empty() { title } else { &output }),
        });
    }

    async fn set_option(&mut self, conn: &mut Conn, session: &str, option: &str, value: &str) -> Result<()> {
        self.call(
            conn,
            "session/set_config_option",
            json!({"sessionId": session, "configId": option, "value": value}),
            Some(Duration::from_secs(30)),
        )
        .await
        .map(|_| ())
    }

    async fn drive(&mut self, conn: &mut Conn, project: &Path, p: &Prepared, mcp: Vec<Value>) -> Result<()> {
        let init = self.call(conn, "initialize", initialize_params(), Some(Duration::from_secs(60))).await?;
        let appends = init.pointer("/agentCapabilities/_meta/antigravity/systemPrompt/append").and_then(Value::as_bool) == Some(true);
        let mut meta = json!({"antigravity": {}});
        if appends {
            meta["antigravity"]["systemPrompt"] = json!({"append": p.note});
        }
        if !self.servers.is_empty() {
            // Serika's tools are visible directly, not only through call_mcp_tool.
            meta["antigravity"]["eagerMcpServers"] = json!(self.servers);
        }
        let mut prompt = p.prompt.clone();
        let mut session = None;
        if let Some(id) = &p.resume {
            let params = json!({"sessionId": id, "cwd": project, "mcpServers": mcp, "_meta": meta});
            match self.call(conn, "session/resume", params, Some(Duration::from_secs(60))).await {
                Ok(_) => session = Some(id.clone()),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(err) => {
                    tracing::debug!("Antigravity resume: {err}");
                    if let Some(fresh) = &p.fresh_prompt {
                        prompt = fresh.clone();
                    }
                }
            }
        }
        let session = match session {
            Some(id) => id,
            None => {
                let params = json!({"cwd": project, "mcpServers": mcp, "_meta": meta});
                let result = self.call(conn, "session/new", params, Some(Duration::from_secs(90))).await?;
                result["sessionId"].as_str().map(str::to_string).ok_or_else(|| Error::msg("Antigravity opened no session"))?
            }
        };
        self.state.provider_session = Some(session.clone());
        if !appends {
            prompt = format!("<serika-instructions>\n{}\n</serika-instructions>\n\n{prompt}", p.note);
        }

        if let Err(err) = self.set_option(conn, &session, "mode", mode_value(self.permission)).await {
            if matches!(err, Error::Cancelled) {
                return Err(err);
            }
            tracing::debug!("Antigravity mode: {err}");
        }
        if let Some(model) = CliAgent::Antigravity.model_arg(&p.model) {
            match self.set_option(conn, &session, "model", &model).await {
                Ok(()) => {}
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(err) => return Err(Error::msg(format!("Antigravity cannot use {model} with this Google account: {err}"))),
            }
        }
        if let Some(effort) = &p.effort {
            if let Err(err) = self.set_option(conn, &session, "thought_level", effort).await {
                if matches!(err, Error::Cancelled) {
                    return Err(err);
                }
                emit(&self.request.events, AgentEvent::Status(format!("Antigravity kept its own thinking level ({err})")));
            }
        }

        let mut blocks = vec![json!({"type": "text", "text": prompt})];
        for path in &p.images {
            if let Some(block) = image_block(path) {
                blocks.push(block);
            }
        }
        emit(&self.request.events, AgentEvent::Status("turn 1".into()));
        let result = self.call(conn, "session/prompt", json!({"sessionId": session, "prompt": blocks}), None).await?;
        match result["stopReason"].as_str().unwrap_or("end_turn") {
            "refusal" => {
                self.state.is_error = true;
                self.state.result_text = Some("Antigravity declined this request.".into());
            }
            "max_tokens" | "max_turn_requests" => {
                emit(&self.request.events, AgentEvent::Status("Antigravity stopped at its length limit.".into()));
            }
            _ => {}
        }
        Ok(())
    }
}

/// An image as an ACP content block, when it is small enough to send.
fn image_block(path: &Path) -> Option<Value> {
    let mime = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => return None,
    };
    let bytes = std::fs::read(path).ok().filter(|b| b.len() <= 10 * 1024 * 1024)?;
    Some(json!({"type": "image", "mimeType": mime, "data": base64::engine::general_purpose::STANDARD.encode(bytes)}))
}

impl Runtime {
    /// Serika's MCP endpoint for this session: the browser and Pilot, and the user's
    /// connectors, all through Serika so tokens and approvals stay here.
    fn antigravity_servers(&self, project: &Path, config: &Config, computer: bool, run: &crate::connectors::RunGuard) -> (Vec<Value>, Vec<String>) {
        let Some(endpoint) = self.own_mcp.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return (Vec::new(), Vec::new());
        };
        let header = json!([{"name": "Authorization", "value": format!("Bearer {}", endpoint.token)}]);
        let mut servers = Vec::new();
        let mut names = Vec::new();
        if config.browser_enabled || computer {
            servers.push(json!({"type": "http", "name": crate::mcp_server::SERVER_NAME, "url": endpoint.url, "headers": header}));
            names.push(crate::mcp_server::SERVER_NAME.to_string());
        }
        for entry in crate::connectors::proxied_servers(&self.paths.data_dir, project, KEY) {
            let key = crate::mcp_hub::tool_prefix(&entry.name);
            if key == crate::mcp_server::SERVER_NAME || names.contains(&key) {
                continue;
            }
            let url = crate::connectors::proxy_url(&endpoint.url, &entry.name, &run.id);
            servers.push(json!({"type": "http", "name": key, "url": url, "headers": header}));
            names.push(key);
        }
        (servers, names)
    }

    pub(super) async fn run_antigravity(&self, request: &TaskRequest, project: &Path, config: &Config, p: Prepared) -> Result<TaskOutcome> {
        let (mcp, servers) = self.antigravity_servers(project, config, request.computer, &p.connector_run);
        let mut command = command_for(&p.binary);
        command.arg("acp").env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        if let Some(dir) = &p.attachment_dir {
            command.arg("--add-dir").arg(dir);
        }
        command.current_dir(project).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|err| Error::msg(format!("could not start Antigravity: {err}")))?;
        let stderr_text = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            let sink = stderr_text.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut text = sink.lock().unwrap_or_else(|e| e.into_inner());
                    if text.len() < 8000 {
                        text.push_str(&line);
                        text.push('\n');
                    }
                }
            });
        }
        let stdin = child.stdin.take().ok_or_else(|| Error::msg("could not write to Antigravity"))?;
        let stdout = child.stdout.take().ok_or_else(|| Error::msg("could not read Antigravity"))?;
        let mut conn = Conn { stdin, lines: BufReader::new(stdout).lines(), next_id: 1 };
        let mut turn = Turn {
            rt: self,
            request,
            session_id: &p.session_id,
            permission: p.permission,
            servers,
            state: RunState::default(),
            started: HashSet::new(),
            finished: HashSet::new(),
            gap: false,
        };
        let outcome = turn.drive(&mut conn, project, &p, mcp).await;
        drop(conn);
        let _ = child.kill().await;
        let mut state = turn.state;
        self.persist_cli_turn(&p.session_id, CliAgent::Antigravity, &state)?;
        drop(p.connector_run);

        if !state.denials.is_empty() {
            state.denials.sort();
            state.denials.dedup();
            emit(
                &request.events,
                AgentEvent::Status(format!(
                    "Antigravity needed approval for {}. Use Auto-accept edits or Full access to let it run.",
                    state.denials.join(", ")
                )),
            );
        }
        match outcome {
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(err) => {
                if state.text.trim().is_empty() {
                    let detail = first_line(&stderr_text.lock().unwrap_or_else(|e| e.into_inner()));
                    let message = err.to_string();
                    return Err(Error::msg(if message.contains("closed the connection") && !detail.is_empty() {
                        format!("Antigravity: {detail}")
                    } else {
                        message
                    }));
                }
                emit(&request.events, AgentEvent::Status(format!("Antigravity stopped early: {err}")));
            }
            Ok(()) => {}
        }
        if state.is_error {
            return Err(Error::msg(state.result_text.clone().unwrap_or_else(|| "Antigravity stopped with an error.".into())));
        }
        let summary = state.text.trim().to_string();
        emit(&request.events, AgentEvent::Completed { summary: summary.clone() });
        Ok(TaskOutcome { session_id: p.session_id, summary, finished: true })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_are_families_with_thinking_levels() {
        let result = json!({"configOptions": [
            {"id": "model", "category": "model", "type": "select", "currentValue": "gemini-4-neon", "options": [
                {"value": "gemini-4-neon", "name": "Gemini Neon"}, {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"}]},
            {"id": "thought_level", "category": "thought_level", "type": "select", "currentValue": "high", "options": [
                {"value": "low", "name": "Low"}, {"value": "high", "name": "High"}, {"value": "xhigh", "name": "Extra"}]}
        ]});
        let models = parse_models(&result);
        assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["antigravity/default", "antigravity/gemini-4-neon", "antigravity/claude-opus-5-5"]);
        assert!(models[0].is_default);
        // The default names the model it stands for, the way the picker labels it.
        assert_eq!(models[0].description.as_deref(), Some("Gemini Neon · Your current Antigravity model"));
        assert_eq!(models[1].efforts, ["low", "high", "xhigh"]);
        assert_eq!(models[1].default_effort.as_deref(), Some("high"));
        // An older runtime without config options still lists its models.
        let old = parse_models(&json!({"models": {"availableModels": [{"modelId": "gemini-3.8-flash-high", "name": "Flash (High)"}]}}));
        assert_eq!(old[0].id, "antigravity/gemini-3.8-flash-high");
        assert!(old[0].efforts.is_empty());
    }

    #[test]
    fn limits_come_from_agy_usage() {
        let text = r#"{"conversation_id":"","status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
                {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.75,"reset_time":"2026-12-26T19:12:01Z"},
                {"id":"gemini-5h","window":"5h","remaining_fraction":0.0,"reset_time":"2026-12-20T00:12:01Z"}]},
            {"name":"Claude and GPT models","buckets":[{"id":"3p-5h","window":"5h","remaining_fraction":1}]}]}}}"#;
        let usage = parse_usage(text).unwrap();
        let labels: Vec<_> = usage.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["Gemini · 5-hour", "Gemini · Weekly", "Claude and GPT · 5-hour"]);
        assert_eq!(usage.windows[0].status, "rejected");
        assert!(usage.limited);
        assert!((usage.windows[1].used - 0.25).abs() < 1e-9);
        assert_eq!(usage.windows[1].resets_at, Some(1_798_312_321));
        assert_eq!(usage.windows[2].resets_at, None);
        assert!(parse_usage("Please sign in to see your limits").is_none());
        assert!(parse_usage(r#"{"status":"ERROR"}"#).is_none());
    }

    #[test]
    fn rfc3339_times_read_in_utc() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2026-12-20T00:12:01Z"), Some(1_797_725_521));
        assert_eq!(parse_rfc3339("2026-12-20T01:12:01.123+01:00"), Some(1_797_725_521));
        assert_eq!(parse_rfc3339("2026-12-19T19:12:01-05:00"), Some(1_797_725_521));
        assert_eq!(parse_rfc3339("not a time"), None);
    }

    #[test]
    fn serika_answers_permission_requests_by_mode() {
        use PermissionMode::*;
        assert_eq!(decide(ReadOnly, "read"), Decision::Allow);
        assert_eq!(decide(ReadOnly, "edit"), Decision::Deny);
        assert_eq!(decide(ReadOnly, "execute"), Decision::Deny);
        assert_eq!(decide(Standard, "edit"), Decision::Allow);
        assert_eq!(decide(Standard, "execute"), Decision::Ask { destructive: false });
        assert_eq!(decide(Restricted, "edit"), Decision::Ask { destructive: false });
        assert_eq!(decide(Full, "execute"), Decision::Allow);
        // Deleting always asks, even with full access.
        assert_eq!(decide(Full, "delete"), Decision::Ask { destructive: true });
        assert_eq!(decide(ReadOnly, "delete"), Decision::Deny);
    }

    #[test]
    fn answers_pick_one_time_options_only() {
        let options = vec![
            json!({"optionId": "always", "kind": "allow_always"}),
            json!({"optionId": "allow", "kind": "allow_once"}),
            json!({"optionId": "deny", "kind": "reject_once"}),
        ];
        assert_eq!(pick_option(&options, true).as_deref(), Some("allow"));
        assert_eq!(pick_option(&options, false).as_deref(), Some("deny"));
        assert_eq!(pick_option(&[json!({"optionId": "x", "kind": "allow_always"})], true), None);
    }

    #[test]
    fn serika_tools_are_recognised() {
        let servers = vec!["serika".to_string(), "linear".to_string()];
        assert!(calls_serika(&json!({"name": "mcp_serika_computer_click"}), &servers));
        assert!(calls_serika(&json!({"name": "call_mcp_tool", "rawInput": {"ServerName": "linear", "toolSummary": "x"}}), &servers));
        assert!(!calls_serika(&json!({"name": "run_command", "title": "echo serika"}), &servers));
        assert_eq!(tool_input(&json!({"rawInput": {"CommandLine": "ls", "toolSummary": "List"}})), json!({"CommandLine": "ls"}));
    }
}
