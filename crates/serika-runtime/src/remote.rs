//! Remote sessions: a Serika Code session on this PC, watched and driven from serika.dev
//! (chat-web in a browser, a phone).
//!
//! The app connects out to serika.dev over a WebSocket (`/api/code/remote/desktop`), signed
//! in as the user, so no port opens on the PC. serika.dev relays between this socket and the
//! user's browsers, only within one account. The relay is not trusted: this side decides what
//! is shared and checks every command against its own state ([`Gate`], [`Command::parse`]).
//!
//! What is here has no I/O beyond the socket: the settings file, the protocol, what may leave
//! the PC ([`outbound`], [`pilot_outbound`]) and the checks. The app wires it to its chats
//! (`serika-cli/src/ipc/remote.rs`).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The relay protocol's version, sent in `hello`.
pub const PROTOCOL: u32 = 1;
/// Where the app connects, under the API base.
pub const DESKTOP_PATH: &str = "/api/code/remote/desktop";
/// Tool output sent per event: the end of it, which is what a person watching wants.
pub const TOOL_OUTPUT_CAP: usize = 4 * 1024;
/// A file change sent per event.
pub const DIFF_CAP: usize = 16 * 1024;
/// Tool arguments sent per event.
pub const ARGUMENTS_CAP: usize = 4 * 1024;
/// A message typed on the web.
pub const PROMPT_CAP: usize = 32_000;
const SETTINGS_FILE: &str = "remote.json";

/// What the user chose in Settings › Remote, and which chats they shared. Kept in
/// `remote.json` in the data folder.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteSettings {
    /// This PC, to the relay. Made once, kept.
    pub device_id: String,
    /// The name the web shows for this PC; empty means the computer's name.
    pub device_name: String,
    /// Remote access on at all. Off by default.
    pub enabled: bool,
    /// Every chat that runs while this is on is shared, unless it was unshared by hand.
    pub share_all: bool,
    /// serika.dev may start chats on this PC (in a folder the app already knows).
    pub allow_start: bool,
    /// Chats shared by hand, or by `share_all`.
    pub shared: BTreeSet<String>,
    /// Chats unshared by hand, which `share_all` leaves alone.
    pub unshared: BTreeSet<String>,
}

impl RemoteSettings {
    /// The saved settings, with a device id made and saved the first time.
    pub fn load(data_dir: &Path) -> Self {
        let mut settings: RemoteSettings = std::fs::read_to_string(data_dir.join(SETTINGS_FILE))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        if !valid_device_id(&settings.device_id) {
            settings.device_id = uuid::Uuid::new_v4().simple().to_string();
            let _ = settings.save(data_dir);
        }
        settings
    }

    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let path = data_dir.join(SETTINGS_FILE);
        let temp = data_dir.join(format!("{SETTINGS_FILE}.tmp"));
        std::fs::write(&temp, text)?;
        std::fs::rename(&temp, &path)
    }

    pub fn is_shared(&self, session: &str) -> bool {
        self.shared.contains(session)
    }

    /// Share or unshare one chat by hand.
    pub fn set_shared(&mut self, session: &str, on: bool) {
        if on {
            self.shared.insert(session.to_string());
            self.unshared.remove(session);
        } else {
            self.shared.remove(session);
            self.unshared.insert(session.to_string());
        }
    }

    /// A chat started running. With `share_all` on it is shared, unless it was unshared by
    /// hand. Returns whether this made it shared.
    pub fn on_started(&mut self, session: &str) -> bool {
        if self.share_all && !self.shared.contains(session) && !self.unshared.contains(session) {
            self.shared.insert(session.to_string());
            return true;
        }
        false
    }
}

fn valid_device_id(id: &str) -> bool {
    (8..=100).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// A command from the web, checked for shape. Whether it is allowed is the app's call, with
/// [`Gate`] and the settings.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// The chat's history, and what it is doing now.
    Open { session: String },
    /// A message in a shared chat.
    Send { session: String, prompt: String, model: Option<String> },
    /// The answer to an approval the app showed.
    Approve { approval: String, allow: bool },
    /// Stop a shared chat.
    Stop { session: String },
    /// Stop Serika Pilot.
    PilotStop,
    /// A new chat in a folder the app knows.
    Start { project: String, prompt: String, model: Option<String> },
    /// Copy a serika.dev chat into a new chat in a folder the app knows.
    Continue { chat: String, project: String },
}

impl Command {
    /// The request id and the command, from a `{type: "command", reqId, kind, ...}` frame.
    pub fn parse(frame: &Value) -> Result<(String, Command), String> {
        let req = field(frame, "reqId");
        if req.is_empty() || req.len() > 100 {
            return Err("missing request id".into());
        }
        let session = || id_field(frame, "sessionId");
        let model = || Some(field(frame, "model")).filter(|m| !m.is_empty() && m.len() <= 200);
        let prompt = || {
            let prompt = frame.get("prompt").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if prompt.is_empty() {
                Err("The message is empty.".to_string())
            } else if prompt.chars().count() > PROMPT_CAP {
                Err("That message is too long.".to_string())
            } else {
                Ok(prompt)
            }
        };
        let project = || {
            let project = field(frame, "project");
            if project.is_empty() || project.len() > 1000 {
                Err("Pick a project folder.".to_string())
            } else {
                Ok(project)
            }
        };
        let command = match field(frame, "kind").as_str() {
            "open" => Command::Open { session: session()? },
            "send" => Command::Send { session: session()?, prompt: prompt()?, model: model() },
            "approve" => Command::Approve {
                approval: id_field(frame, "approvalId")?,
                allow: frame.get("allow").and_then(Value::as_bool).ok_or("missing answer")?,
            },
            "stop" => Command::Stop { session: session()? },
            "pilotStop" => Command::PilotStop,
            "start" => Command::Start { project: project()?, prompt: prompt()?, model: model() },
            "continue" => Command::Continue { chat: id_field(frame, "chatId")?, project: project()? },
            other => return Err(format!("unknown command {other:?}")),
        };
        Ok((req, command))
    }
}

fn field(frame: &Value, key: &str) -> String {
    frame.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn id_field(frame: &Value, key: &str) -> Result<String, String> {
    let id = field(frame, key);
    if id.is_empty() || id.len() > 100 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(format!("missing or bad {key}"));
    }
    Ok(id)
}

/// An approval the app is waiting on, as shown to the web.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub session: Option<String>,
    pub title: String,
    pub detail: String,
    pub destructive: bool,
    /// Serika Pilot's (the computer-use pill), not the chat's.
    pub pilot: bool,
    /// Pilot's reason for asking: "consent", "action" or "confirm".
    pub purpose: String,
}

impl Pending {
    pub fn to_json(&self, id: &str) -> Value {
        json!({
            "id": id, "title": self.title, "detail": self.detail, "destructive": self.destructive,
            "pilot": self.pilot, "purpose": self.purpose,
        })
    }
}

/// Approvals the web may answer: only ones the app showed in a shared chat (or Pilot's,
/// while a shared chat drives it). Anything else is refused, whatever the relay sends.
#[derive(Debug, Default)]
pub struct Gate {
    pending: HashMap<String, Pending>,
}

impl Gate {
    pub fn note(&mut self, id: &str, pending: Pending) {
        if !id.is_empty() {
            self.pending.insert(id.to_string(), pending);
        }
    }

    /// The approval was answered (here or on the web), or its chat ended.
    pub fn forget(&mut self, id: &str) -> Option<Pending> {
        self.pending.remove(id)
    }

    /// A chat ended: its approvals are gone with it.
    pub fn forget_session(&mut self, session: &str) {
        self.pending.retain(|_, p| p.session.as_deref() != Some(session));
    }

    /// What the web may see as waiting in this chat.
    pub fn waiting_in(&self, session: &str) -> Vec<Value> {
        let mut list: Vec<(&String, &Pending)> = self
            .pending
            .iter()
            .filter(|(_, p)| p.session.as_deref() == Some(session) || (p.pilot && p.session.is_none()))
            .collect();
        list.sort_by(|a, b| a.0.cmp(b.0));
        list.into_iter().map(|(id, p)| p.to_json(id)).collect()
    }

    /// Whether the web may give this answer. Pilot's one-time "control your computer"
    /// consent can only be given at the PC; the web may still decline it.
    pub fn check(&self, id: &str, allow: bool) -> Result<&Pending, String> {
        let pending = self
            .pending
            .get(id)
            .ok_or_else(|| "That approval is no longer waiting.".to_string())?;
        if allow && pending.pilot && pending.purpose == "consent" {
            return Err("Letting Serika control this computer can only be allowed at the PC.".into());
        }
        Ok(pending)
    }
}

/// What of a chat event may leave the PC, made small enough to relay. `None` for events the
/// web has no use for (browser frames, usage, the run list).
pub fn outbound(value: &Value) -> Option<Value> {
    let kind = value.get("event").and_then(Value::as_str)?;
    let mut out = match kind {
        "started" | "status" | "chunk" | "reasoning" | "reset" | "approval" | "approvalResolved" | "subagent"
        | "completed" | "failed" | "cancelled" | "prompt" => value.clone(),
        "tool" => {
            let mut out = value.clone();
            if let Some(args) = out.get("arguments") {
                let text = if let Some(text) = args.as_str() { text.to_string() } else { args.to_string() };
                if text.len() > ARGUMENTS_CAP {
                    out["arguments"] = json!(head(&text, ARGUMENTS_CAP));
                }
            }
            out
        }
        "toolOutput" => {
            let text = value.get("text").and_then(Value::as_str).unwrap_or("");
            json!({"event": "toolOutput", "id": value.get("id"), "text": tail(text, TOOL_OUTPUT_CAP),
                   "truncated": text.len() > TOOL_OUTPUT_CAP})
        }
        "diff" => {
            let diff = value.get("diff").and_then(Value::as_str).unwrap_or("");
            json!({"event": "diff", "path": value.get("path"), "diff": head(diff, DIFF_CAP),
                   "truncated": diff.len() > DIFF_CAP})
        }
        "handoff" => json!({"event": "handoff", "from": value.get("from"), "to": value.get("to")}),
        _ => return None,
    };
    if let (Some(map), Some(run)) = (out.as_object_mut(), value.get("runId")) {
        map.insert("runId".into(), run.clone());
    }
    Some(out)
}

/// What of a Serika Pilot event may leave the PC: its approvals, and when they close.
/// Screenshots, cursor rings and annotations stay on the PC.
pub fn pilot_outbound(value: &Value) -> Option<Value> {
    match value.get("kind").and_then(Value::as_str)? {
        "approval" => Some(json!({
            "event": "pilot", "kind": "approval", "id": value.get("id"), "title": value.get("title"),
            "detail": value.get("detail"), "destructive": value.get("destructive"), "purpose": value.get("purpose"),
        })),
        "approvalDone" => Some(json!({"event": "pilot", "kind": "approvalDone", "id": value.get("id")})),
        _ => None,
    }
}

fn head(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &text[..cut])
}

fn tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut cut = text.len() - max;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    format!("…{}", &text[cut..])
}

/// Whether two spellings name the same folder: separators, a trailing slash and, on Windows
/// and macOS, letter case do not matter.
pub fn same_folder(a: &str, b: &str) -> bool {
    fn norm(path: &str) -> String {
        let path = path.trim().replace('\\', "/");
        let path = path.trim_end_matches('/').to_string();
        if cfg!(any(windows, target_os = "macos")) {
            path.to_lowercase()
        } else {
            path
        }
    }
    !a.trim().is_empty() && norm(a) == norm(b)
}

/// How long to wait before connecting again after `attempt` failures: 1 s, doubling, at
/// most 30 s.
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1u64.checked_shl(attempt.min(5)).unwrap_or(30).min(30))
}

/// The WebSocket address of the relay under an API base (`https://api.serika.dev`).
pub fn ws_url(api_base: &str) -> String {
    let base = api_base.trim_end_matches('/');
    let base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_string()
    };
    format!("{base}{DESKTOP_PATH}")
}

/// A serika.dev chat (`GET /api/chat/sessions/:id`) as a title and its messages, oldest first:
/// your messages and the replies, each as the version that was showing.
pub fn chat_messages(chat: &Value) -> (String, Vec<(String, String)>) {
    let title = chat.get("title").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let mut list = Vec::new();
    for message in chat.get("messages").and_then(Value::as_array).into_iter().flatten() {
        let role = match message.get("role").and_then(Value::as_str) {
            Some("user") => "user",
            Some("assistant") => "assistant",
            _ => continue,
        };
        let shown = message
            .get("versions")
            .and_then(Value::as_array)
            .and_then(|versions| {
                let index = message.get("activeVersion").and_then(Value::as_u64)? as usize;
                versions.get(index)?.get("content")?.as_str()
            })
            .or_else(|| message.get("content").and_then(Value::as_str))
            .unwrap_or("")
            .trim();
        if !shown.is_empty() {
            list.push((role.to_string(), shown.to_string()));
        }
    }
    (title, list)
}

/// The first message, for the app's hello.
pub fn hello(settings: &RemoteSettings, name: &str, projects: Value, sessions: Value) -> Value {
    json!({
        "type": "hello", "v": PROTOCOL, "deviceId": settings.device_id, "name": name,
        "platform": std::env::consts::OS, "version": env!("CARGO_PKG_VERSION"),
        "allowStart": settings.allow_start, "projects": projects, "sessions": sessions,
    })
}

/// This computer's name, for the web to tell PCs apart.
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Serika Code".to_string())
}

pub type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
pub use tokio_tungstenite::tungstenite::Message;

/// A serika.dev chat of the signed-in user (`GET /api/chat/sessions/:id`).
pub async fn fetch_chat(client: &crate::client::SerikaClient, token: &str, chat: &str) -> Result<Value, ConnectError> {
    let url = format!("{}/api/chat/sessions/{chat}", client.api_base);
    let response = client
        .http()
        .get(url)
        .header("x-auth-token", token)
        .header("x-desktop-app", "true")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|err| ConnectError::Other(format!("Could not reach serika.dev: {err}")))?;
    match response.status().as_u16() {
        401 => Err(ConnectError::Unauthorized),
        404 => Err(ConnectError::Other("That chat is not on serika.dev any more.".into())),
        status if status >= 400 => Err(ConnectError::Other(format!("serika.dev could not open that chat ({status})."))),
        _ => response
            .json::<Value>()
            .await
            .map_err(|err| ConnectError::Other(format!("serika.dev sent a chat this app cannot read: {err}"))),
    }
}

/// Why the relay could not be reached.
#[derive(Debug)]
pub enum ConnectError {
    /// The session token was refused: refresh it, or sign in again.
    Unauthorized,
    Other(String),
}

/// Open the relay socket as the signed-in user.
pub async fn connect(api_base: &str, token: &str, device_id: &str) -> Result<Socket, ConnectError> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    use tokio_tungstenite::tungstenite::Error;
    let mut request = ws_url(api_base)
        .into_client_request()
        .map_err(|err| ConnectError::Other(err.to_string()))?;
    let mut auth = HeaderValue::from_str(token).map_err(|_| ConnectError::Unauthorized)?;
    auth.set_sensitive(true);
    let headers = request.headers_mut();
    headers.insert("x-auth-token", auth);
    headers.insert("x-desktop-app", HeaderValue::from_static("true"));
    headers.insert(
        "x-serika-device",
        HeaderValue::from_str(device_id).map_err(|_| ConnectError::Other("bad device id".into()))?,
    );
    let connect = tokio_tungstenite::connect_async(request);
    match tokio::time::timeout(Duration::from_secs(15), connect).await {
        Err(_) => Err(ConnectError::Other("serika.dev did not answer within 15 seconds.".into())),
        Ok(Ok((socket, _))) => Ok(socket),
        Ok(Err(Error::Http(response))) if response.status().as_u16() == 401 => Err(ConnectError::Unauthorized),
        Ok(Err(Error::Http(response))) => Err(ConnectError::Other(format!(
            "serika.dev refused remote access ({}).",
            response.status().as_u16()
        ))),
        Ok(Err(err)) => Err(ConnectError::Other(format!("Could not reach serika.dev: {err}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_make_a_device_id_once_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let first = RemoteSettings::load(dir.path());
        assert!(valid_device_id(&first.device_id));
        assert!(!first.enabled, "remote access is off until the user turns it on");
        let mut changed = RemoteSettings::load(dir.path());
        assert_eq!(changed.device_id, first.device_id);
        changed.enabled = true;
        changed.set_shared("s1", true);
        changed.save(dir.path()).unwrap();
        let again = RemoteSettings::load(dir.path());
        assert_eq!(again, changed);
        // A damaged file starts over rather than failing.
        std::fs::write(dir.path().join(SETTINGS_FILE), "{not json").unwrap();
        assert!(!RemoteSettings::load(dir.path()).enabled);
    }

    #[test]
    fn share_all_shares_new_chats_but_not_ones_unshared_by_hand() {
        let mut settings = RemoteSettings::default();
        assert!(!settings.on_started("a"), "off: nothing is shared by itself");
        settings.share_all = true;
        assert!(settings.on_started("a"));
        assert!(settings.is_shared("a"));
        assert!(!settings.on_started("a"), "already shared");
        settings.set_shared("a", false);
        assert!(!settings.on_started("a"), "unshared by hand stays unshared");
        assert!(!settings.is_shared("a"));
        settings.set_shared("a", true);
        assert!(settings.is_shared("a"));
    }

    fn frame(value: Value) -> Result<(String, Command), String> {
        Command::parse(&value)
    }

    #[test]
    fn commands_parse_and_bad_ones_are_refused() {
        assert_eq!(
            frame(json!({"reqId": "r1", "kind": "send", "sessionId": "abc", "prompt": "  hi  ", "model": "x/y"})).unwrap(),
            ("r1".into(), Command::Send { session: "abc".into(), prompt: "hi".into(), model: Some("x/y".into()) })
        );
        assert_eq!(
            frame(json!({"reqId": "r", "kind": "approve", "approvalId": "a1", "allow": true})).unwrap().1,
            Command::Approve { approval: "a1".into(), allow: true }
        );
        assert_eq!(frame(json!({"reqId": "r", "kind": "pilotStop"})).unwrap().1, Command::PilotStop);
        assert_eq!(
            frame(json!({"reqId": "r", "kind": "continue", "chatId": "c-1", "project": "C:/code/app"})).unwrap().1,
            Command::Continue { chat: "c-1".into(), project: "C:/code/app".into() }
        );
        // No request id, an unknown kind, a session id that is a path, an empty message,
        // an approval without an answer, a message over the cap.
        assert!(frame(json!({"kind": "stop", "sessionId": "a"})).is_err());
        assert!(frame(json!({"reqId": "r", "kind": "shell"})).is_err());
        assert!(frame(json!({"reqId": "r", "kind": "open", "sessionId": "../../etc"})).is_err());
        assert!(frame(json!({"reqId": "r", "kind": "send", "sessionId": "a", "prompt": "   "})).is_err());
        assert!(frame(json!({"reqId": "r", "kind": "approve", "approvalId": "a1"})).is_err());
        let long = "x".repeat(PROMPT_CAP + 1);
        assert!(frame(json!({"reqId": "r", "kind": "start", "project": "C:/a", "prompt": long})).is_err());
        assert!(frame(json!({"reqId": "r", "kind": "start", "prompt": "go"})).is_err());
    }

    fn pending(session: Option<&str>, pilot: bool, purpose: &str) -> Pending {
        Pending {
            session: session.map(str::to_string),
            title: "t".into(),
            detail: "d".into(),
            destructive: false,
            pilot,
            purpose: purpose.into(),
        }
    }

    #[test]
    fn the_gate_answers_only_approvals_it_showed_and_never_pilot_consent() {
        let mut gate = Gate::default();
        assert!(gate.check("a1", true).is_err(), "an approval nobody showed");
        gate.note("a1", pending(Some("s1"), false, ""));
        gate.note("p1", pending(Some("s1"), true, "consent"));
        gate.note("p2", pending(Some("s1"), true, "action"));
        gate.note("x", pending(Some("s2"), false, ""));
        assert!(gate.check("a1", true).is_ok());
        assert!(gate.check("p1", true).is_err(), "consent is given at the PC");
        assert!(gate.check("p1", false).is_ok(), "but may be declined from the web");
        assert!(gate.check("p2", true).is_ok());
        let waiting: Vec<String> = gate.waiting_in("s1").iter().map(|v| v["id"].as_str().unwrap().to_string()).collect();
        assert_eq!(waiting, ["a1", "p1", "p2"]);
        assert!(gate.forget("a1").is_some());
        assert!(gate.check("a1", true).is_err(), "answered already");
        gate.forget_session("s1");
        assert!(gate.waiting_in("s1").is_empty());
        assert_eq!(gate.waiting_in("s2").len(), 1);
    }

    #[test]
    fn outbound_events_are_filtered_and_capped() {
        assert!(outbound(&json!({"event": "browser", "image": "AAAA"})).is_none(), "screens stay on the PC");
        assert!(outbound(&json!({"event": "usage", "summary": "x"})).is_none());
        assert!(outbound(&json!({"event": "runs", "runs": []})).is_none());
        let chunk = outbound(&json!({"event": "chunk", "text": "hi", "runId": "r"})).unwrap();
        assert_eq!(chunk, json!({"event": "chunk", "text": "hi", "runId": "r"}));

        let big = format!("start{}END", "é".repeat(TOOL_OUTPUT_CAP));
        let out = outbound(&json!({"event": "toolOutput", "id": "t", "text": big, "runId": "r"})).unwrap();
        let text = out["text"].as_str().unwrap();
        assert!(text.ends_with("END") && text.starts_with('…'), "the end of the output is kept");
        assert!(text.len() <= TOOL_OUTPUT_CAP + 4);
        assert_eq!(out["truncated"], true);
        assert_eq!(out["runId"], "r");

        let diff = "+".repeat(DIFF_CAP * 2);
        let out = outbound(&json!({"event": "diff", "path": "a.rs", "diff": diff})).unwrap();
        assert!(out["diff"].as_str().unwrap().len() <= DIFF_CAP + 4);

        let args = json!({"content": "x".repeat(ARGUMENTS_CAP * 2)});
        let out = outbound(&json!({"event": "tool", "phase": "requested", "id": "1", "name": "write", "arguments": args})).unwrap();
        assert!(out["arguments"].as_str().unwrap().len() <= ARGUMENTS_CAP + 4);

        let handoff = outbound(&json!({"event": "handoff", "from": "a", "to": "b", "messages": [1, 2, 3]})).unwrap();
        assert!(handoff.get("messages").is_none());
    }

    #[test]
    fn only_pilot_approvals_leave_the_pc() {
        assert!(pilot_outbound(&json!({"kind": "frame", "image": "AAAA"})).is_none());
        assert!(pilot_outbound(&json!({"kind": "ring", "x": 1})).is_none());
        let out = pilot_outbound(&json!({"kind": "approval", "id": "p1", "title": "Let Pilot click?", "purpose": "action", "secret": 1})).unwrap();
        assert_eq!(out["event"], "pilot");
        assert_eq!(out["id"], "p1");
        assert!(out.get("secret").is_none());
        assert_eq!(pilot_outbound(&json!({"kind": "approvalDone", "id": "p1"})).unwrap()["kind"], "approvalDone");
    }

    #[test]
    fn folders_compare_by_place_not_spelling() {
        assert!(same_folder("C:/code/app", "C:/code/app/"));
        assert!(same_folder("C:\\code\\app", "C:/code/app"));
        assert_eq!(same_folder("C:/Code/App", "c:/code/app"), cfg!(any(windows, target_os = "macos")));
        assert!(!same_folder("C:/code/app", "C:/code/app2"));
        assert!(!same_folder("", ""));
    }

    #[test]
    fn reconnects_back_off_to_thirty_seconds() {
        let waits: Vec<u64> = (0..8).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn the_socket_address_follows_the_api_base() {
        assert_eq!(ws_url("https://api.serika.dev/"), "wss://api.serika.dev/api/code/remote/desktop");
        assert_eq!(ws_url("http://localhost:3500"), "ws://localhost:3500/api/code/remote/desktop");
    }

    #[test]
    fn a_serika_dev_chat_becomes_messages() {
        let chat = json!({
            "title": " Plan the trip ",
            "messages": [
                {"role": "system", "content": "hidden"},
                {"role": "user", "content": "Where to?"},
                {"role": "assistant", "content": "old", "versions": [{"content": "first"}, {"content": "second"}], "activeVersion": 1},
                {"role": "assistant", "content": "  "},
                {"role": "user", "content": "Thanks"},
            ]
        });
        let (title, messages) = chat_messages(&chat);
        assert_eq!(title, "Plan the trip");
        assert_eq!(
            messages,
            vec![
                ("user".to_string(), "Where to?".to_string()),
                ("assistant".to_string(), "second".to_string()),
                ("user".to_string(), "Thanks".to_string()),
            ]
        );
    }
}
