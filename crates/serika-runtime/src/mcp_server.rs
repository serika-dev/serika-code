//! Serika's own tools as an MCP server, for agents that run in their own process.
//!
//! Claude Code and Codex bring their own tool loop, so they cannot call Serika's browser
//! directly. While the desktop runs, its backend serves the browser tools over Streamable
//! HTTP on 127.0.0.1 with a random bearer token, and passes that endpoint to the CLI. The
//! agent then drives the same browser the user watches in the panel.
//!
//! The server speaks both protocol eras: the stateless 2026-07-28 revision (per-request
//! `_meta`, `server/discover`) and the `initialize` handshake of 2025-11-25 and earlier.
//! It never mints sessions and answers every POST with a single JSON object.
//!
//! The same endpoint also serves the user's connectors to a running Claude Code or Codex
//! chat, one MCP server per connector at `/mcp/c/<connector>/<run>`: tokens stay in Serika,
//! switched-off tools stay hidden, and writes ask for approval in Serika's permission mode.

use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::browser::Frame;
use crate::Runtime;

pub const SERVER_NAME: &str = "serika";
const MODERN: &str = "2026-07-28";
const LEGACY: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Where a running server listens and the token it expects.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub url: String,
    pub token: String,
}

/// Called with every frame the server's browser actions produce, so the panel can follow.
pub type FrameSink = Arc<dyn Fn(Frame) + Send + Sync>;

/// Start the server on a free local port. It runs until the process exits.
pub async fn start(runtime: Arc<Runtime>, on_frame: FrameSink) -> crate::Result<Endpoint> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let expected = format!("Bearer {token}");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let runtime = runtime.clone();
            let on_frame = on_frame.clone();
            let expected = expected.clone();
            tokio::spawn(async move {
                let _ = serve_connection(stream, &runtime, &on_frame, &expected).await;
            });
        }
    });
    Ok(Endpoint { url: format!("http://127.0.0.1:{port}/mcp"), token })
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

async fn read_request(stream: &mut TcpStream) -> std::io::Result<Option<Request>> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > 64 * 1024 {
            return Ok(None);
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("").to_string();
    let path = first.next().unwrap_or("").to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect();
    let length = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0)
        .min(8 * 1024 * 1024);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    Ok(Some(Request { method, path, headers, body }))
}

async fn respond(stream: &mut TcpStream, status: &str, body: Option<&Value>) -> std::io::Result<()> {
    let text = body.map(|b| b.to_string()).unwrap_or_default();
    let content_type = if body.is_some() { "Content-Type: application/json\r\n" } else { "" };
    let head = format!(
        "HTTP/1.1 {status}\r\n{content_type}Content-Length: {}\r\nConnection: close\r\n\r\n",
        text.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(text.as_bytes()).await?;
    stream.flush().await
}

async fn serve_connection(mut stream: TcpStream, runtime: &Runtime, on_frame: &FrameSink, expected: &str) -> std::io::Result<()> {
    let Some(request) = read_request(&mut stream).await? else { return Ok(()) };
    if request.header("authorization") != Some(expected) {
        return respond(&mut stream, "401 Unauthorized", None).await;
    }
    // A browser page must not be able to reach this server (DNS rebinding).
    if let Some(origin) = request.header("origin") {
        if !origin.starts_with("http://127.0.0.1") && !origin.starts_with("http://localhost") {
            return respond(&mut stream, "403 Forbidden", None).await;
        }
    }
    let path = request.path.split('?').next().unwrap_or("");
    // A connector for one Claude Code / Codex run: /mcp/c/<connector>/<run>.
    let connector = match path.strip_prefix("/mcp/c/").and_then(|rest| rest.split_once('/')) {
        Some((server, run)) => match crate::connectors::find_run(run) {
            Some(run) => Some((server.to_string(), run)),
            None => return respond(&mut stream, "404 Not Found", None).await,
        },
        None if path == "/mcp" => None,
        None => return respond(&mut stream, "404 Not Found", None).await,
    };
    match request.method.as_str() {
        "POST" => {}
        "DELETE" => return respond(&mut stream, "200 OK", None).await,
        _ => return respond(&mut stream, "405 Method Not Allowed", None).await,
    }
    let Ok(message) = serde_json::from_slice::<Value>(&request.body) else {
        let error = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}});
        return respond(&mut stream, "400 Bad Request", Some(&error)).await;
    };
    let Some(id) = message.get("id").cloned() else {
        // Notifications (notifications/initialized and the like) need no answer.
        return respond(&mut stream, "202 Accepted", None).await;
    };
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let modern = params
        .pointer("/_meta/io.modelcontextprotocol~1protocolVersion")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(version) = &modern {
        if version != MODERN && !LEGACY.contains(&version.as_str()) {
            let error = json!({"jsonrpc": "2.0", "id": id, "error": {
                "code": -32022, "message": "Unsupported protocol version",
                "data": {"supported": supported(), "requested": version}
            }});
            return respond(&mut stream, "400 Bad Request", Some(&error)).await;
        }
    }
    let handled = match &connector {
        Some((server, run)) => handle_connector(method, &params, runtime, server, run).await,
        None => handle(method, &params, runtime, on_frame).await,
    };
    let reply = match handled {
        Ok(mut result) => {
            if modern.is_some() {
                result["resultType"] = json!("complete");
            }
            json!({"jsonrpc": "2.0", "id": id, "result": result})
        }
        Err((code, text)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": text}}),
    };
    let status = if reply.get("error").and_then(|e| e.get("code")).and_then(Value::as_i64) == Some(-32601) {
        "404 Not Found"
    } else {
        "200 OK"
    };
    respond(&mut stream, status, Some(&reply)).await
}

fn supported() -> Vec<&'static str> {
    std::iter::once(MODERN).chain(LEGACY.iter().copied()).collect()
}

const INSTRUCTIONS: &str = "Serika's browser: a real browser with JavaScript that the user watches live in the Serika Code panel. \
Use browser_open to visit a page, then browser_snapshot for its text and numbered elements; click and type by element number. \
When the user turns on computer control, Serika Pilot tools (computer_*, overlay_*) see the user's screen and use the mouse and keyboard: \
start with computer_screenshot, use pixel coordinates from the latest screenshot, give clicks a label, call computer_confirm before sending, \
submitting, buying or permanently deleting anything, open apps, files and web pages with computer_open, never type passwords \
(computer_pause hands the computer to the user for those), and stop when a result says the user stopped Pilot.";

/// The server's instructions; with Pilot armed (a chat with computer control is running), the
/// whole Pilot guide follows, as Serika's own agent gets it.
fn instructions(runtime: &Runtime) -> String {
    if runtime.computer.is_armed() {
        format!("{INSTRUCTIONS}\n\n{}", crate::computer::instructions(crate::computer::CallStyle::Args))
    } else {
        INSTRUCTIONS.to_string()
    }
}

async fn handle(method: &str, params: &Value, runtime: &Runtime, on_frame: &FrameSink) -> Result<Value, (i64, String)> {
    let info = json!({"name": SERVER_NAME, "title": "Serika Code", "version": crate::client::VERSION});
    match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2025-11-25");
            let version = if LEGACY.contains(&asked) { asked } else { "2025-11-25" };
            Ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": info,
                "instructions": instructions(runtime),
            }))
        }
        "server/discover" => Ok(json!({
            "supportedVersions": supported(),
            "capabilities": {"tools": {}},
            "_meta": {"io.modelcontextprotocol/serverInfo": info},
            "instructions": instructions(runtime),
        })),
        "ping" => Ok(json!({})),
        "tools/list" => {
            // Serika Pilot's tools appear while a chat with computer control on is running
            // (the CLI agent starts, and lists tools, inside that run).
            let mut tools = tool_list();
            if runtime.computer.is_armed() {
                tools.extend(crate::computer::mcp_tools());
            }
            Ok(json!({ "tools": tools }))
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            Ok(call_tool(runtime, on_frame, name, &args).await)
        }
        "resources/list" => Ok(json!({"resources": []})),
        "prompts/list" => Ok(json!({"prompts": []})),
        other => Err((-32601, format!("method not found: {other}"))),
    }
}

/// One of the user's connectors, served to a Claude Code or Codex run.
async fn handle_connector(
    method: &str,
    params: &Value,
    runtime: &Runtime,
    server: &str,
    run: &crate::connectors::ProxyRun,
) -> Result<Value, (i64, String)> {
    let entries = crate::mcp_hub::load_servers(&run.data_dir, &run.project);
    let Some(entry) = entries.into_iter().find(|e| e.enabled && crate::mcp_hub::tool_prefix(&e.name) == server) else {
        return Err((-32001, format!("the connector {server} is not set up or is switched off in Serika")));
    };
    let info = json!({"name": entry.name, "title": entry.name, "version": crate::client::VERSION});
    let note = format!("{} through Serika Code. Serika asks the user before tools that write, send or delete.", entry.name);
    match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2025-11-25");
            let version = if LEGACY.contains(&asked) { asked } else { "2025-11-25" };
            Ok(json!({"protocolVersion": version, "capabilities": {"tools": {"listChanged": false}}, "serverInfo": info, "instructions": note}))
        }
        "server/discover" => Ok(json!({
            "supportedVersions": supported(),
            "capabilities": {"tools": {}},
            "_meta": {"io.modelcontextprotocol/serverInfo": info},
            "instructions": note,
        })),
        "ping" => Ok(json!({})),
        "tools/list" => {
            let tools = runtime.mcp.ensure_some(std::slice::from_ref(&entry), &run.project).await;
            if tools.is_empty() {
                if let Some(status) = runtime.mcp.statuses().get(&entry.name).filter(|s| s.state == "auth" || s.state == "error") {
                    let why = status.error.clone().unwrap_or_else(|| "it could not connect".into());
                    return Err((-32002, format!("{}: {why} (Serika Code → Settings → Connectors)", entry.name)));
                }
            }
            let list: Vec<Value> = tools
                .iter()
                .map(|t| {
                    let mut tool = json!({"name": t.tool.name, "description": t.tool.description, "inputSchema": t.tool.input_schema});
                    if let Some(title) = &t.tool.title {
                        tool["title"] = json!(title);
                    }
                    if !t.tool.annotations.is_null() {
                        tool["annotations"] = t.tool.annotations.clone();
                    }
                    tool
                })
                .collect();
            Ok(json!({ "tools": list }))
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let full = format!("mcp__{server}__{name}");
            let text_error = |message: String| json!({"content": [{"type": "text", "text": message}], "isError": true});
            if runtime.mcp.lookup(&full).await.is_none() {
                runtime.mcp.ensure_some(std::slice::from_ref(&entry), &run.project).await;
            }
            let Some((server_name, tool)) = runtime.mcp.lookup(&full).await else {
                return Ok(text_error(format!("{} has no tool called {name}", entry.name)));
            };
            if !entry.tool_enabled(&tool.name) {
                return Ok(text_error(format!("{name} is switched off for {} in Serika's settings", entry.name)));
            }
            if let Err(reason) = crate::connectors::approve(run.mode, run.yes, &run.events, &runtime.approvals, &run.cancel, &server_name, &tool, &args).await {
                return Ok(text_error(reason));
            }
            match runtime.mcp.call(&full, args, std::time::Duration::from_secs(600)).await {
                Ok(result) => {
                    let mut content = vec![json!({"type": "text", "text": result.text})];
                    for (mime, data) in &result.images {
                        content.push(json!({"type": "image", "data": data, "mimeType": mime}));
                    }
                    Ok(json!({"content": content, "isError": result.is_error}))
                }
                Err(message) => Ok(text_error(message)),
            }
        }
        "resources/list" => Ok(json!({"resources": []})),
        "prompts/list" => Ok(json!({"prompts": []})),
        other => Err((-32601, format!("method not found: {other}"))),
    }
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required})
}

pub fn tool_list() -> Vec<Value> {
    vec![
        json!({"name": "browser_open", "description": "Open a web address (or search for a phrase) in the current tab and return the page snapshot.",
               "inputSchema": schema(json!({"url": {"type": "string", "description": "Address or search phrase"}}), &["url"])}),
        json!({"name": "browser_snapshot", "description": "Text of the current page with numbered interactive elements, plus a screenshot.",
               "inputSchema": schema(json!({}), &[])}),
        json!({"name": "browser_click", "description": "Click element number `id` from the latest snapshot.",
               "inputSchema": schema(json!({"id": {"type": "integer"}}), &["id"])}),
        json!({"name": "browser_type", "description": "Type text into element `id` (or the focused field), optionally pressing Enter.",
               "inputSchema": schema(json!({"id": {"type": "integer"}, "text": {"type": "string"}, "submit": {"type": "boolean"}, "clear": {"type": "boolean"}}), &["text"])}),
        json!({"name": "browser_press", "description": "Press a key: Enter, Tab, Escape, Backspace, ArrowDown, ArrowUp, PageDown, PageUp, Home, End.",
               "inputSchema": schema(json!({"key": {"type": "string"}}), &["key"])}),
        json!({"name": "browser_scroll", "description": "Scroll the page.",
               "inputSchema": schema(json!({"amount": {"type": "integer"}, "direction": {"type": "string", "enum": ["down", "up"]}}), &[])}),
        json!({"name": "browser_back", "description": "Go back one page.", "inputSchema": schema(json!({}), &[])}),
        json!({"name": "browser_new_tab", "description": "Open a new tab, optionally at an address.",
               "inputSchema": schema(json!({"url": {"type": "string"}}), &[])}),
        json!({"name": "browser_switch_tab", "description": "Show another tab by its number in the tab list.",
               "inputSchema": schema(json!({"tab": {"type": "integer"}}), &["tab"])}),
    ]
}

/// Names Claude Code may call without asking: `mcp__serika__browser_*`.
pub fn tool_names() -> Vec<String> {
    tool_list()
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .map(|n| format!("mcp__{SERVER_NAME}__{n}"))
        .collect()
}

/// Serika Pilot's tool names as Claude Code sees them. Serika asks the user itself (consent,
/// reviews, permission modes), so Claude Code does not need to ask again.
pub fn computer_tool_names() -> Vec<String> {
    crate::computer::TOOL_NAMES.iter().map(|n| format!("mcp__{SERVER_NAME}__{n}")).collect()
}

/// A Serika Pilot call over MCP: the screenshot travels as MCP image content.
async fn computer_call(runtime: &Runtime, name: &str, args: &Value) -> Value {
    let outcome = runtime.computer.call(name, args, &runtime.approvals, None, false).await;
    let mut content = vec![json!({"type": "text", "text": outcome.text})];
    if let Some(shot) = &outcome.shot {
        content.push(json!({"type": "image", "data": shot.base64(), "mimeType": "image/jpeg"}));
    }
    // The MCP client got the frame; the Serika loop must not attach it again.
    let _ = runtime.computer.take_frame();
    json!({"content": content, "isError": !outcome.ok})
}

async fn call_tool(runtime: &Runtime, on_frame: &FrameSink, name: &str, args: &Value) -> Value {
    let text_error = |message: String| json!({"content": [{"type": "text", "text": message}], "isError": true});
    if crate::computer::is_tool(name) {
        return computer_call(runtime, name, args).await;
    }
    if !runtime.live_config().browser_enabled {
        return text_error("The browser is turned off in Serika's settings (Settings → Browser).".into());
    }
    let browser = &runtime.browser;
    let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let outcome = match name {
        "browser_open" => browser.open(&s("url")).await,
        "browser_snapshot" => browser.snapshot().await,
        "browser_click" => match args.get("id").and_then(Value::as_u64) {
            Some(id) => browser.click(id as u32).await,
            None => return text_error("browser_click needs a numeric \"id\"".into()),
        },
        "browser_type" => {
            let id = args.get("id").and_then(Value::as_u64).map(|v| v as u32);
            let submit = args.get("submit").and_then(Value::as_bool).unwrap_or(false);
            let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(true);
            browser.type_text(id, &s("text"), submit, clear).await
        }
        "browser_press" => browser.press(&s("key")).await,
        "browser_scroll" => {
            let mut amount = args.get("amount").and_then(Value::as_f64).unwrap_or(600.0);
            if s("direction") == "up" {
                amount = -amount.abs();
            }
            browser.scroll(amount).await
        }
        "browser_back" => browser.back().await,
        "browser_new_tab" => browser.new_tab(args.get("url").and_then(Value::as_str)).await,
        "browser_switch_tab" => {
            let tab = args.get("tab").map(|v| v.to_string().trim_matches('"').to_string()).unwrap_or_default();
            browser.switch_tab(&tab).await
        }
        other => return text_error(format!("unknown tool {other}")),
    };
    match outcome {
        Ok((snapshot, frame)) => {
            let mut text = snapshot.to_model_text();
            if frame.tabs.len() > 1 {
                let list: Vec<String> = frame
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(i, t)| format!("[{}] {}{} {}", i + 1, t.title, if t.active { " (current)" } else { "" }, t.url))
                    .collect();
                text = format!("Open tabs:\n{}\n\n{text}", list.join("\n"));
            }
            let mut content = vec![json!({"type": "text", "text": text})];
            // A picture helps on pages where the text alone is not enough.
            if matches!(name, "browser_snapshot" | "browser_open") {
                if let Some(image) = &frame.image {
                    content.push(json!({"type": "image", "data": image, "mimeType": "image/jpeg"}));
                }
            }
            on_frame(frame);
            json!({"content": content, "isError": false})
        }
        Err(err) => text_error(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computer_tools_are_prefixed_for_claude_code() {
        let names = computer_tool_names();
        assert!(names.contains(&"mcp__serika__computer_screenshot".to_string()));
        assert!(names.contains(&"mcp__serika__computer_confirm".to_string()));
        assert_eq!(names.len(), crate::computer::TOOL_NAMES.len());
    }

    fn test_runtime(dir: &std::path::Path) -> Runtime {
        let paths = crate::paths::AppPaths::under(dir.join("home")).unwrap();
        Runtime::open_with(crate::RuntimeOptions {
            paths,
            config: crate::config::Config::default(),
            secrets: Arc::new(crate::credentials::MemoryStore::new()),
        })
        .unwrap()
    }

    async fn post(endpoint: &Endpoint, body: Value) -> Value {
        reqwest::Client::new()
            .post(&endpoint.url)
            .header("Authorization", format!("Bearer {}", endpoint.token))
            .json(&body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// Pilot's tools are listed only while a chat with computer control on runs, and a call
    /// without consent asks first (here it is refused, since nobody answers).
    #[tokio::test]
    async fn pilot_tools_appear_only_while_armed() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(test_runtime(dir.path()));
        let endpoint = start(runtime.clone(), Arc::new(|_| {})).await.unwrap();
        let list = |v: &Value| -> Vec<String> {
            v["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
        };
        let off = post(&endpoint, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await;
        assert!(!list(&off).contains(&"computer_click".to_string()));
        let cancel = tokio_util::sync::CancellationToken::new();
        let _guard = runtime.computer.arm(crate::PermissionMode::Standard, cancel.clone(), "mcp").unwrap();
        let on = post(&endpoint, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await;
        assert!(list(&on).contains(&"computer_click".to_string()));
        assert!(list(&on).contains(&"overlay_show".to_string()));
        // The consent prompt goes to the app; ending the run answers it with a no.
        let approvals = runtime.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            approvals.approvals.deny_all();
        });
        let call = post(&endpoint, json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "computer_screenshot", "arguments": {}}})).await;
        assert_eq!(call["result"]["isError"], true);
        // Machines without a usable screen (CI) refuse before asking.
        if crate::computer::platform_report()["issues"].as_array().map(|i| i.is_empty()).unwrap_or(true) && cfg!(windows) {
            assert!(call["result"]["content"][0]["text"].as_str().unwrap().contains("did not allow"));
        }
    }

    /// Live: a Claude Code / Codex style client takes a screenshot over MCP and gets MCP image
    /// content. Captures in memory only.
    /// `cargo test -p serika-runtime --lib live_mcp -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_mcp_screenshot_returns_image_content() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(test_runtime(dir.path()));
        let endpoint = start(runtime.clone(), Arc::new(|_| {})).await.unwrap();
        let _guard = runtime
            .computer
            .arm(crate::PermissionMode::ReadOnly, tokio_util::sync::CancellationToken::new(), "mcp live")
            .unwrap();
        runtime.computer.grant_for_test(None);
        let call = post(&endpoint, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "computer_screenshot", "arguments": {}}})).await;
        let content = call["result"]["content"].as_array().unwrap();
        println!("text: {}", content[0]["text"]);
        assert_eq!(call["result"]["isError"], false);
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["mimeType"], "image/jpeg");
        let data = content[1]["data"].as_str().unwrap();
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data).unwrap();
        assert_eq!(&bytes[..2], &[0xFF, 0xD8]);
        println!("image: {} KB JPEG", bytes.len() / 1024);
        // Read-only: looking works, acting is refused.
        let click = post(&endpoint, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "computer_click", "arguments": {"x": 10, "y": 10}}})).await;
        assert_eq!(click["result"]["isError"], true);
        println!("read-only click: {}", click["result"]["content"][0]["text"]);
    }

    /// A connector behind OAuth, served to a Claude Code / Codex run through this endpoint:
    /// tools listed (minus a switched-off one), reads run, writes ask, an expired token renews.
    #[tokio::test]
    async fn serves_an_oauth_connector_to_a_cli_run() {
        let mock = crate::mcp_oauth::mock::start().await;
        let dir = tempfile::tempdir().unwrap();
        let runtime = Arc::new(test_runtime(dir.path()));
        let data = runtime.paths.data_dir.clone();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let url = format!("{}/mcp", mock.base);
        crate::mcp_hub::save_server(&data, "notes-e2e", &json!({"type": "http", "url": url})).unwrap();
        crate::mcp_hub::set_tool_enabled(&data, "notes-e2e", "delete_note", false).unwrap();

        // Before signing in the server asks for it.
        let entries = crate::mcp_hub::load_servers(&data, &project);
        runtime.mcp.ensure(&entries, &project).await;
        assert_eq!(runtime.mcp.statuses()["notes-e2e"].state, "auth");
        crate::mcp_oauth::sign_in(&data, "notes-e2e", &url, &Default::default(), crate::mcp_oauth::mock::browser()).await.unwrap();
        runtime.mcp.clear_status("notes-e2e");

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let run = crate::connectors::register_run(crate::connectors::ProxyRun {
            mode: crate::PermissionMode::Standard,
            yes: false,
            events: tx,
            cancel: tokio_util::sync::CancellationToken::new(),
            project: project.clone(),
            data_dir: data.clone(),
        });
        let endpoint = start(runtime.clone(), Arc::new(|_| {})).await.unwrap();
        let connector = Endpoint { url: crate::connectors::proxy_url(&endpoint.url, "notes-e2e", &run.id), token: endpoint.token.clone() };
        let list = post(&connector, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await;
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["search_notes", "create_note"]);
        assert_eq!(list["result"]["tools"][0]["annotations"]["readOnlyHint"], true);

        // Reading runs without asking.
        let call = |id: u64, name: &str| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": {"q": "x"}}});
        let read = post(&connector, call(2, "search_notes")).await;
        assert_eq!(read["result"]["content"][0]["text"], "ran search_notes");
        // Writing asks; the user allows it.
        let approvals = runtime.clone();
        let answer = tokio::spawn(async move {
            let mut asked = 0;
            while let Some(event) = rx.recv().await {
                if let crate::AgentEvent::ApprovalRequired { id, .. } = event {
                    asked += 1;
                    approvals.approvals.resolve(&id, true);
                }
            }
            asked
        });
        let write = post(&connector, call(3, "create_note")).await;
        assert_eq!(write["result"]["isError"], false, "{write}");
        // A switched-off tool does not run.
        let off = post(&connector, call(4, "delete_note")).await;
        assert_eq!(off["result"]["isError"], true);
        assert_eq!(mock.state.lock().unwrap().calls, vec!["search_notes", "create_note"]);

        // The server stops taking the token: Serika renews it and the call goes through.
        mock.state.lock().unwrap().access.clear();
        let again = post(&connector, call(5, "search_notes")).await;
        assert_eq!(again["result"]["isError"], false, "{again}");
        assert_eq!(mock.state.lock().unwrap().refreshed, 1);

        // A finished run's address stops working.
        let id = run.id.clone();
        drop(run);
        let gone = reqwest::Client::new()
            .post(crate::connectors::proxy_url(&endpoint.url, "notes-e2e", &id))
            .header("Authorization", format!("Bearer {}", endpoint.token))
            .json(&json!({"jsonrpc": "2.0", "id": 6, "method": "tools/list"}))
            .send()
            .await
            .unwrap();
        assert_eq!(gone.status().as_u16(), 404);
        assert_eq!(answer.await.unwrap(), 1);
        crate::mcp_oauth::sign_out(&data, "notes-e2e");
    }

    #[test]
    fn lists_prefixed_browser_tools() {
        let names = tool_names();
        assert!(names.contains(&"mcp__serika__browser_open".to_string()));
        assert_eq!(names.len(), tool_list().len());
        for tool in tool_list() {
            assert_eq!(tool["inputSchema"]["type"], "object");
        }
    }
}
