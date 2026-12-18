//! Remote sessions in the app: the socket to serika.dev, what of the chats goes out on it,
//! and the commands that come back. The protocol, the checks and what may leave the PC are
//! in `serika_runtime::remote`; this wires them to the chats `ipc.rs` runs.
//!
//! Every chat event already passes through `Host::emit`; [`Remote::observe`] sees each one
//! there and sends on what belongs to a shared chat. Commands from the web reach the same
//! functions the app's own buttons use: `spawn_chat`, the approval hub, `computer.stop`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use serika_runtime::remote::{self, Command, ConnectError, Gate, Message, Pending, RemoteSettings};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{build_turns, plain, projects, selected_model, spawn_chat, Host};

const PING_EVERY: Duration = Duration::from_secs(25);
/// Nothing from the relay for this long: the connection is gone even if the OS did not say so.
const SILENT_FOR: Duration = Duration::from_secs(80);
/// How long `start` waits for the new chat to have an id.
const START_WAIT: Duration = Duration::from_secs(15);

#[derive(Default)]
struct Live {
    /// "off", "connecting", "connected", "offline" or "signedOut".
    state: &'static str,
    error: Option<String>,
    viewers: u64,
    watched: HashMap<String, u64>,
    /// Each running chat's session, from its events.
    run_session: HashMap<String, String>,
    /// Chats running now, and whether each waits for an approval (from the "runs" event).
    running: HashMap<String, bool>,
    /// What was typed for each run, sent once the run has started.
    prompts: HashMap<String, String>,
    /// Runs the web started: their chats are shared once they have an id.
    remote_runs: HashMap<String, Option<oneshot::Sender<String>>>,
    /// The shared chat Serika Pilot asked from, so Stop there stops Pilot too.
    pilot_session: Option<String>,
}

pub(super) struct Remote {
    data_dir: std::path::PathBuf,
    settings: std::sync::Mutex<RemoteSettings>,
    gate: std::sync::Mutex<Gate>,
    live: std::sync::Mutex<Live>,
    outbox: std::sync::Mutex<Option<mpsc::UnboundedSender<Value>>>,
    /// The connection running now, by generation, so an old one never clears a newer one.
    connection: std::sync::Mutex<Option<(u64, CancellationToken)>>,
    generation: std::sync::atomic::AtomicU64,
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Remote {
    pub(super) fn new(data_dir: std::path::PathBuf) -> Self {
        let settings = RemoteSettings::load(&data_dir);
        Remote {
            data_dir,
            settings: std::sync::Mutex::new(settings),
            gate: Default::default(),
            live: std::sync::Mutex::new(Live { state: "off", ..Default::default() }),
            outbox: Default::default(),
            connection: Default::default(),
            generation: Default::default(),
        }
    }

    pub(super) fn is_shared(&self, session: &str) -> bool {
        lock(&self.settings).is_shared(session)
    }

    fn save(&self, settings: &RemoteSettings) {
        if let Err(err) = settings.save(&self.data_dir) {
            eprintln!("serika: could not save remote settings: {err}");
        }
    }

    fn send(&self, value: Value) {
        if let Some(tx) = lock(&self.outbox).as_ref() {
            let _ = tx.send(value);
        }
    }

    fn device_name(settings: &RemoteSettings) -> String {
        if settings.device_name.trim().is_empty() {
            remote::computer_name()
        } else {
            settings.device_name.trim().to_string()
        }
    }

    /// What Settings › Remote and the indicators show.
    pub(super) fn status(&self) -> Value {
        let settings = lock(&self.settings).clone();
        let live = lock(&self.live);
        json!({
            "enabled": settings.enabled,
            "shareAll": settings.share_all,
            "allowStart": settings.allow_start,
            "deviceName": Self::device_name(&settings),
            "customName": settings.device_name,
            "deviceId": settings.device_id,
            "state": live.state,
            "error": live.error,
            "viewers": live.viewers,
            "watched": live.watched,
            "shared": settings.shared.iter().collect::<Vec<_>>(),
        })
    }

    fn emit_status(&self, host: &Host) {
        let mut status = self.status();
        status["event"] = json!("remote");
        host.emit(&status);
    }

    fn set_state(&self, host: &Host, state: &'static str, error: Option<String>) {
        {
            let mut live = lock(&self.live);
            if live.state == state && live.error == error {
                return;
            }
            live.state = state;
            live.error = error;
            if state != "connected" {
                live.viewers = 0;
                live.watched.clear();
            }
        }
        self.emit_status(host);
    }

    // ── What the chats say ──────────────────────────────────────────────────

    /// The words typed for a run (here or on the web). They open the turn on the web: at once
    /// in a chat that exists, or as soon as a new chat has its id.
    pub(super) fn note_prompt(&self, run_id: &str, session: Option<&str>, prompt: &str) {
        let Some(session) = session else {
            lock(&self.live).prompts.insert(run_id.to_string(), prompt.to_string());
            return;
        };
        lock(&self.live).run_session.insert(run_id.to_string(), session.to_string());
        if self.is_shared(session) {
            let event = json!({"event": "prompt", "text": prompt, "runId": run_id});
            self.send(json!({"type": "event", "sessionId": session, "event": event}));
        }
    }

    /// Every event the app is told about passes here (from `Host::emit`).
    pub(super) fn observe(&self, host: &Host, value: &Value) {
        let Some(kind) = value.get("event").and_then(Value::as_str) else { return };
        match kind {
            "runs" => self.on_runs(host, value),
            "pilot" => self.on_pilot(value),
            "remote" | "browser" | "voice" | "models" | "gitAccounts" | "cloneProgress" => {}
            _ => self.on_chat_event(host, kind, value),
        }
    }

    fn on_runs(&self, host: &Host, value: &Value) {
        let mut running = HashMap::new();
        for run in value.get("runs").and_then(Value::as_array).into_iter().flatten() {
            if let Some(session) = run.get("sessionId").and_then(Value::as_str) {
                running.insert(session.to_string(), run.get("waiting").and_then(Value::as_bool).unwrap_or(false));
            }
        }
        let changed = {
            let mut live = lock(&self.live);
            let changed = live.running != running;
            live.running = running;
            changed
        };
        if changed {
            self.send_sessions(host);
        }
    }

    /// The single shared chat running now, if there is exactly one: Pilot belongs to it.
    fn shared_running(&self) -> Vec<String> {
        // Lock order everywhere: live, then settings.
        let running: Vec<String> = lock(&self.live).running.keys().cloned().collect();
        let settings = lock(&self.settings);
        running.into_iter().filter(|s| settings.is_shared(s)).collect()
    }

    fn on_pilot(&self, value: &Value) {
        let Some(out) = remote::pilot_outbound(value) else { return };
        let running = self.shared_running();
        if running.is_empty() {
            return;
        }
        let session = (running.len() == 1).then(|| running[0].clone());
        let id = value.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        if out["kind"] == "approval" {
            lock(&self.gate).note(
                &id,
                Pending {
                    session: session.clone(),
                    title: value.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                    detail: value.get("detail").and_then(Value::as_str).unwrap_or("").to_string(),
                    destructive: value.get("destructive").and_then(Value::as_bool).unwrap_or(false),
                    pilot: true,
                    purpose: value.get("purpose").and_then(Value::as_str).unwrap_or("").to_string(),
                },
            );
            if session.is_some() {
                lock(&self.live).pilot_session = session.clone();
            }
        } else {
            lock(&self.gate).forget(&id);
        }
        self.send(json!({"type": "event", "sessionId": session, "event": out}));
    }

    fn on_chat_event(&self, host: &Host, kind: &str, value: &Value) {
        let run_id = value.get("runId").and_then(Value::as_str).unwrap_or("").to_string();
        let mut session = value.get("sessionId").and_then(Value::as_str).map(str::to_string);
        let mut newly_shared = false;
        let mut prompt = None;
        {
            let mut live = lock(&self.live);
            if session.is_none() && !run_id.is_empty() {
                session = live.run_session.get(&run_id).cloned();
            }
            if kind == "started" {
                if let Some(id) = &session {
                    live.run_session.insert(run_id.clone(), id.clone());
                    let mut settings = lock(&self.settings);
                    let started_here = live.remote_runs.contains_key(&run_id);
                    if started_here && !settings.is_shared(id) {
                        settings.set_shared(id, true);
                        newly_shared = true;
                    } else if settings.on_started(id) {
                        newly_shared = true;
                    }
                    if newly_shared {
                        self.save(&settings);
                    }
                    if let Some(Some(waiter)) = live.remote_runs.get_mut(&run_id).map(Option::take) {
                        let _ = waiter.send(id.clone());
                    }
                }
                prompt = live.prompts.remove(&run_id);
            }
            if matches!(kind, "completed" | "failed" | "cancelled") {
                live.run_session.remove(&run_id);
                live.prompts.remove(&run_id);
                live.remote_runs.remove(&run_id);
                if live.pilot_session == session {
                    live.pilot_session = None;
                }
            }
        }
        let Some(session) = session else { return };
        if matches!(kind, "completed" | "failed" | "cancelled") {
            lock(&self.gate).forget_session(&session);
        }
        if !self.is_shared(&session) {
            return;
        }
        if kind == "approval" {
            let id = value.get("id").and_then(Value::as_str).unwrap_or("");
            lock(&self.gate).note(
                id,
                Pending {
                    session: Some(session.clone()),
                    title: value.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                    detail: value.get("detail").and_then(Value::as_str).unwrap_or("").to_string(),
                    destructive: value.get("destructive").and_then(Value::as_bool).unwrap_or(false),
                    pilot: false,
                    purpose: String::new(),
                },
            );
        }
        // The prompt opens the turn, so it goes before "started".
        if let Some(text) = prompt {
            let event = json!({"event": "prompt", "text": text, "runId": run_id});
            self.send(json!({"type": "event", "sessionId": session, "event": event}));
        }
        if let Some(out) = remote::outbound(value) {
            self.send(json!({"type": "event", "sessionId": session, "event": out}));
        }
        if newly_shared {
            self.send_sessions(host);
            self.emit_status(host);
            host.emit(&json!({"event": "remoteShared", "sessionId": session}));
        }
    }

    /// An approval was answered in the app: the web's card goes away.
    pub(super) fn resolved(&self, id: &str, allow: bool) {
        let Some(pending) = lock(&self.gate).forget(id) else { return };
        if let Some(session) = pending.session.filter(|s| self.is_shared(s)) {
            let event = json!({"event": "approvalResolved", "id": id, "allow": allow});
            self.send(json!({"type": "event", "sessionId": session, "event": event}));
        }
    }

    // ── Lists for the web ───────────────────────────────────────────────────

    fn sessions_json(&self, host: &Host) -> Value {
        let shared: Vec<String> = lock(&self.settings).shared.iter().cloned().collect();
        let running = lock(&self.live).running.clone();
        let mut list: Vec<Value> = shared
            .iter()
            .filter_map(|id| host.runtime.sessions.get(id).ok().flatten())
            .map(|s| {
                json!({
                    "id": s.id, "title": s.title, "project": plain(&s.project_path),
                    "running": running.contains_key(&s.id),
                    "waiting": running.get(&s.id).copied().unwrap_or(false),
                    "updatedAt": s.updated_at,
                })
            })
            .collect();
        list.sort_by_key(|s| std::cmp::Reverse(s["updatedAt"].as_i64().unwrap_or(0)));
        Value::Array(list)
    }

    fn projects_json(&self, host: &Host) -> Value {
        let rows = projects(host);
        let list: Vec<Value> = rows
            .get("projects")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let path = p.get("path").and_then(Value::as_str)?;
                if !std::path::Path::new(path).is_dir() {
                    return None;
                }
                let name = p
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|n| !n.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| folder_name(path));
                Some(json!({"path": path, "name": name}))
            })
            .collect();
        Value::Array(list)
    }

    fn send_sessions(&self, host: &Host) {
        if lock(&self.outbox).is_some() {
            self.send(json!({"type": "sessions", "sessions": self.sessions_json(host)}));
        }
    }

    fn hello(&self, host: &Host) -> Value {
        let settings = lock(&self.settings).clone();
        remote::hello(&settings, &Self::device_name(&settings), self.projects_json(host), self.sessions_json(host))
    }

    // ── Settings ────────────────────────────────────────────────────────────

    /// Settings › Remote. Turning it on connects; off closes the socket at once.
    pub(super) fn configure(self: &Arc<Self>, host: &Arc<Host>, params: &Value) -> Value {
        let enabled = {
            let mut settings = lock(&self.settings);
            if let Some(on) = params.get("enabled").and_then(Value::as_bool) {
                settings.enabled = on;
            }
            if let Some(on) = params.get("shareAll").and_then(Value::as_bool) {
                settings.share_all = on;
            }
            if let Some(on) = params.get("allowStart").and_then(Value::as_bool) {
                settings.allow_start = on;
            }
            if let Some(name) = params.get("deviceName").and_then(Value::as_str) {
                settings.device_name = name.trim().chars().take(60).collect();
            }
            self.save(&settings);
            settings.enabled
        };
        if enabled {
            self.start(host);
            // Name and "may start chats" reach the web at once.
            if lock(&self.outbox).is_some() {
                self.send(self.hello(host));
            }
        } else {
            self.stop(host);
        }
        self.emit_status(host);
        self.status()
    }

    /// Share or unshare one chat.
    pub(super) fn share(&self, host: &Host, session: &str, on: bool) -> Result<Value, String> {
        if host.runtime.sessions.get(session).map_err(|e| e.to_string())?.is_none() {
            return Err("that chat no longer exists".into());
        }
        {
            let mut settings = lock(&self.settings);
            settings.set_shared(session, on);
            self.save(&settings);
        }
        if !on {
            lock(&self.gate).forget_session(session);
        }
        self.send_sessions(host);
        self.emit_status(host);
        Ok(self.status())
    }

    /// Connect when remote access is on (at launch, and after Settings turns it on).
    pub(super) fn start(self: &Arc<Self>, host: &Arc<Host>) {
        if !lock(&self.settings).enabled {
            return;
        }
        let mut connection = lock(&self.connection);
        if connection.is_some() {
            return;
        }
        let cancel = CancellationToken::new();
        let generation = self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        *connection = Some((generation, cancel.clone()));
        let this = self.clone();
        let host = host.clone();
        tokio::spawn(async move { this.run(host, generation, cancel).await });
    }

    fn stop(&self, host: &Host) {
        if let Some((_, cancel)) = lock(&self.connection).take() {
            cancel.cancel();
        }
        *lock(&self.outbox) = None;
        self.set_state(host, "off", None);
    }

    /// Signed out of serika.dev: nothing to connect as.
    pub(super) fn signed_out(&self, host: &Host) {
        if lock(&self.connection).take().map(|(_, c)| c.cancel()).is_some() {
            *lock(&self.outbox) = None;
            self.set_state(host, "signedOut", Some("Sign in to serika.dev to use remote access.".into()));
        }
    }

    // ── The socket ──────────────────────────────────────────────────────────

    async fn run(self: Arc<Self>, host: Arc<Host>, generation: u64, cancel: CancellationToken) {
        let mut attempt = 0u32;
        while !cancel.is_cancelled() {
            let last_error = lock(&self.live).error.clone();
            self.set_state(&host, "connecting", last_error);
            let device = lock(&self.settings).device_id.clone();
            let api = host.runtime.client.api_base.clone();
            let mut socket = None;
            let mut failure = None;
            for refresh in [false, true] {
                let token = match host.runtime.session_token(refresh).await {
                    Ok(token) => token,
                    Err(_) => {
                        failure = Some(ConnectError::Unauthorized);
                        break;
                    }
                };
                match remote::connect(&api, &token, &device).await {
                    Ok(open) => {
                        socket = Some(open);
                        break;
                    }
                    Err(err) => failure = Some(err),
                }
                if !matches!(failure, Some(ConnectError::Unauthorized)) {
                    break;
                }
            }
            let Some(socket) = socket else {
                match failure {
                    Some(ConnectError::Unauthorized) => {
                        self.set_state(&host, "signedOut", Some("Sign in to serika.dev again to use remote access.".into()));
                        break;
                    }
                    Some(ConnectError::Other(err)) => self.set_state(&host, "offline", Some(err)),
                    None => {}
                }
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(remote::backoff(attempt)) => {}
                }
                attempt = attempt.saturating_add(1);
                continue;
            };
            attempt = 0;
            self.session(&host, socket, &cancel).await;
            *lock(&self.outbox) = None;
            if cancel.is_cancelled() {
                break;
            }
            self.set_state(&host, "offline", Some("The connection to serika.dev dropped. Reconnecting…".into()));
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(remote::backoff(0)) => {}
            }
        }
        // Signed out: the next sign-in starts a new connection. Only this one's record is cleared.
        let mut connection = lock(&self.connection);
        if connection.as_ref().is_some_and(|(g, _)| *g == generation) {
            *connection = None;
        }
    }

    /// One connection, until it drops or remote access is turned off.
    async fn session(self: &Arc<Self>, host: &Arc<Host>, socket: remote::Socket, cancel: &CancellationToken) {
        let (mut sink, mut stream) = socket.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        if sink.send(Message::text(self.hello(host).to_string())).await.is_err() {
            return;
        }
        // Approvals waiting from before the drop are shown again.
        let waiting: Vec<(String, Vec<Value>)> = {
            let shared: Vec<String> = lock(&self.settings).shared.iter().cloned().collect();
            let gate = lock(&self.gate);
            shared.into_iter().map(|s| (s.clone(), gate.waiting_in(&s))).filter(|(_, w)| !w.is_empty()).collect()
        };
        *lock(&self.outbox) = Some(tx.clone());
        self.set_state(host, "connected", None);
        for (session, list) in waiting {
            for approval in list {
                let event = if approval["pilot"] == true {
                    json!({"event": "pilot", "kind": "approval", "id": approval["id"], "title": approval["title"],
                           "detail": approval["detail"], "destructive": approval["destructive"], "purpose": approval["purpose"]})
                } else {
                    json!({"event": "approval", "id": approval["id"], "title": approval["title"],
                           "detail": approval["detail"], "destructive": approval["destructive"]})
                };
                let _ = tx.send(json!({"type": "event", "sessionId": session, "event": event}));
            }
        }
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        let mut heard = Instant::now();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = sink.send(Message::Close(None)).await;
                    return;
                }
                Some(out) = rx.recv() => {
                    if sink.send(Message::text(out.to_string())).await.is_err() {
                        return;
                    }
                }
                _ = ping.tick() => {
                    if heard.elapsed() > SILENT_FOR {
                        return;
                    }
                    if sink.send(Message::text(json!({"type": "ping"}).to_string())).await.is_err() {
                        return;
                    }
                }
                frame = stream.next() => {
                    heard = Instant::now();
                    let text = match frame {
                        Some(Ok(Message::Text(text))) => text.to_string(),
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                        Some(Ok(_)) => continue,
                    };
                    let Ok(frame) = serde_json::from_str::<Value>(&text) else { continue };
                    match frame.get("type").and_then(Value::as_str) {
                        Some("command") => {
                            let this = self.clone();
                            let host = host.clone();
                            let tx = tx.clone();
                            tokio::spawn(async move {
                                let reply = match Command::parse(&frame) {
                                    Ok((req, command)) => {
                                        let answer = this.command(&host, command).await;
                                        reply(&req, answer)
                                    }
                                    Err(err) => {
                                        let req = frame.get("reqId").and_then(Value::as_str).unwrap_or("");
                                        reply(req, Err(err))
                                    }
                                };
                                let _ = tx.send(reply);
                            });
                        }
                        Some("viewers") => {
                            {
                                let mut live = lock(&self.live);
                                live.viewers = frame.get("total").and_then(Value::as_u64).unwrap_or(0);
                                live.watched = frame
                                    .get("sessions")
                                    .and_then(Value::as_object)
                                    .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_u64().unwrap_or(0))).collect())
                                    .unwrap_or_default();
                            }
                            self.emit_status(host);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // ── Commands from the web ───────────────────────────────────────────────

    fn require_shared(&self, session: &str) -> Result<(), String> {
        if self.is_shared(session) {
            Ok(())
        } else {
            Err("That chat is not shared from this PC.".into())
        }
    }

    /// A folder the app already knows, as the app spells it.
    fn known_project(&self, host: &Host, project: &str) -> Result<String, String> {
        if !lock(&self.settings).allow_start {
            return Err("This PC does not let serika.dev start chats. Turn it on in Serika Code › Settings › Remote.".into());
        }
        self.projects_json(host)
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p.get("path").and_then(Value::as_str))
            .find(|path| remote::same_folder(path, project))
            .map(str::to_string)
            .ok_or_else(|| "Serika Code does not know that folder. Open it in the app first.".to_string())
    }

    fn run_of(host: &Host, session: &str) -> Option<String> {
        lock(&host.runs)
            .iter()
            .find(|(_, run)| run.session_id.as_deref() == Some(session))
            .map(|(id, _)| id.clone())
    }

    async fn command(self: &Arc<Self>, host: &Arc<Host>, command: Command) -> Result<Value, String> {
        match command {
            Command::Open { session } => {
                self.require_shared(&session)?;
                let runtime = &host.runtime;
                let summary = runtime
                    .sessions
                    .get(&session)
                    .map_err(|e| e.to_string())?
                    .ok_or("that chat no longer exists")?;
                let messages = runtime.sessions.messages(&session).map_err(|e| e.to_string())?;
                let tools = runtime.sessions.tool_runs(&session).unwrap_or_default();
                let turns: Vec<Value> = build_turns(&messages, &tools)
                    .into_iter()
                    .filter(|t| matches!(t.get("role").and_then(Value::as_str), Some("user" | "assistant")))
                    .collect();
                let run = Self::run_of(host, &session);
                Ok(json!({
                    "session": {"id": summary.id, "title": summary.title, "project": plain(&summary.project_path), "model": summary.model_id},
                    "messages": turns,
                    "running": run.is_some(),
                    "runId": run,
                    "approvals": lock(&self.gate).waiting_in(&session),
                }))
            }
            Command::Send { session, prompt, model } => {
                self.require_shared(&session)?;
                if Self::run_of(host, &session).is_some() {
                    return Err("Serika is still working in that chat. Stop it first, or wait.".into());
                }
                let summary = host
                    .runtime
                    .sessions
                    .get(&session)
                    .map_err(|e| e.to_string())?
                    .ok_or("that chat no longer exists")?;
                if !std::path::Path::new(&summary.project_path).is_dir() {
                    return Err("That chat's folder is gone from this PC.".into());
                }
                let run_id = self.launch(host, &summary.project_path, Some(&session), &prompt, model, None);
                run_id.map(|id| json!({"runId": id}))
            }
            Command::Approve { approval, allow } => {
                let session = {
                    let gate = lock(&self.gate);
                    gate.check(&approval, allow)?.session.clone()
                };
                let found = host.runtime.approvals.resolve(&approval, allow);
                lock(&self.gate).forget(&approval);
                // The app's sheet closes; the web's card too, on every device watching.
                host.emit(&json!({"event": "approvalResolved", "id": approval, "allow": allow, "sessionId": session, "remote": true}));
                Ok(json!({"resolved": found}))
            }
            Command::Stop { session } => {
                self.require_shared(&session)?;
                let mut stopped = 0;
                {
                    let mut runs = lock(&host.runs);
                    for run in runs.values_mut().filter(|r| r.session_id.as_deref() == Some(session.as_str())) {
                        run.cancel.cancel();
                        for approval in run.approvals.drain(..) {
                            host.runtime.approvals.resolve(&approval, false);
                        }
                        stopped += 1;
                    }
                }
                let pilot = lock(&self.live).pilot_session.as_deref() == Some(session.as_str());
                if pilot {
                    host.runtime.computer.stop("stopped from serika.dev");
                }
                host.emit(&json!({"event": "remoteStopped", "sessionId": session}));
                Ok(json!({"stopped": stopped}))
            }
            Command::PilotStop => {
                if self.shared_running().is_empty() {
                    return Err("No shared chat is running.".into());
                }
                Ok(json!({"stopped": host.runtime.computer.stop("stopped from serika.dev")}))
            }
            Command::Start { project, prompt, model } => {
                let project = self.known_project(host, &project)?;
                let (tx, rx) = oneshot::channel();
                let run_id = self.launch(host, &project, None, &prompt, model, Some(tx))?;
                match tokio::time::timeout(START_WAIT, rx).await {
                    Ok(Ok(session)) => Ok(json!({"runId": run_id, "sessionId": session})),
                    _ => Err("The chat started on the PC but did not report back in time. Find it in the list.".into()),
                }
            }
            Command::Continue { chat, project } => {
                let project = self.known_project(host, &project)?;
                let mut fetched = None;
                for refresh in [false, true] {
                    let token = host.runtime.session_token(refresh).await.map_err(|_| "Sign in to serika.dev in Serika Code first.".to_string())?;
                    match remote::fetch_chat(&host.runtime.client, &token, &chat).await {
                        Ok(value) => {
                            fetched = Some(value);
                            break;
                        }
                        Err(ConnectError::Unauthorized) => continue,
                        Err(ConnectError::Other(err)) => return Err(err),
                    }
                }
                let chat_value = fetched.ok_or("serika.dev refused this PC's sign-in. Sign in again in Serika Code.")?;
                let (title, messages) = remote::chat_messages(&chat_value);
                if messages.is_empty() {
                    return Err("That chat has no messages to continue from.".into());
                }
                let runtime = &host.runtime;
                let id = serika_runtime::sessions::new_id();
                let title = if title.is_empty() { "From serika.dev".to_string() } else { title };
                let config = serika_runtime::Config::load_or_create(&runtime.paths).unwrap_or_else(|_| runtime.config.clone());
                runtime
                    .sessions
                    .create(&id, std::path::Path::new(&project), &title, &selected_model(&config), runtime.config.permission)
                    .map_err(|e| e.to_string())?;
                for (role, content) in &messages {
                    runtime.sessions.append_message(&id, role, content).map_err(|e| e.to_string())?;
                }
                {
                    let mut settings = lock(&self.settings);
                    settings.set_shared(&id, true);
                    self.save(&settings);
                }
                host.emit(&json!({"event": "remoteSession", "sessionId": id, "title": title}));
                self.send_sessions(host);
                self.emit_status(host);
                Ok(json!({"sessionId": id}))
            }
        }
    }

    /// Start a chat for the web, the way the app's Send does, and tell the app first so it
    /// shows the chat running.
    fn launch(
        &self,
        host: &Arc<Host>,
        project: &str,
        session: Option<&str>,
        prompt: &str,
        model: Option<String>,
        waiter: Option<oneshot::Sender<String>>,
    ) -> Result<String, String> {
        let run_id = serika_runtime::sessions::new_id();
        lock(&self.live).remote_runs.insert(run_id.clone(), waiter);
        // The chat so far, so the app can show the run in it without opening it.
        let turns = session
            .map(|id| {
                let messages = host.runtime.sessions.messages(id).unwrap_or_default();
                let tools = host.runtime.sessions.tool_runs(id).unwrap_or_default();
                build_turns(&messages, &tools)
            })
            .unwrap_or_default();
        host.emit(&json!({
            "event": "remoteRun", "runId": run_id, "sessionId": session, "project": plain(project), "prompt": prompt,
            "turns": turns,
        }));
        let mut params = json!({"prompt": prompt, "project": project, "runId": run_id});
        if let Some(session) = session {
            params["sessionId"] = json!(session);
        }
        if let Some(model) = model {
            params["model"] = json!(model);
        }
        match spawn_chat(host.clone(), &params) {
            Ok(id) => Ok(id),
            Err(err) => {
                lock(&self.live).remote_runs.remove(&run_id);
                host.emit(&json!({"event": "cancelled", "runId": run_id}));
                Err(err)
            }
        }
    }
}

fn reply(req: &str, answer: Result<Value, String>) -> Value {
    match answer {
        Ok(result) => json!({"type": "reply", "reqId": req, "ok": true, "result": result}),
        Err(error) => json!({"type": "reply", "reqId": req, "ok": false, "error": error}),
    }
}

fn folder_name(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_string()
}
