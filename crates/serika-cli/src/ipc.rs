//! JSON-lines host for the Qt desktop. The CLI stays the only Rust interface.
//!
//! One JSON object per line on stdin, one per line on stdout. Requests carry an
//! `id` and get one response with the same `id`. Chat output is pushed as
//! `event` lines while a task runs, so a slow request never blocks streaming.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};
use serika_runtime::agents::ProviderStatus;
use serika_runtime::attachments::{self, Attachment};
use serika_runtime::browser::Frame;
use serika_runtime::i18n::{self, Key, Locale};
use serika_runtime::model::UsageWindow;
use serika_runtime::{AgentEvent, Config, PermissionMode, Runtime, StoredMessage, TaskRequest, ToolRun};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;

use std::collections::HashMap;

mod connectors;
mod remote;

struct Run {
    cancel: CancellationToken,
    session_id: Option<String>,
    project: PathBuf,
    /// Approvals this run is waiting on, so stopping it answers only its own.
    approvals: Vec<String>,
    waiting: bool,
}

struct Host {
    runtime: Arc<Runtime>,
    project: Mutex<PathBuf>,
    stdout: Mutex<std::io::Stdout>,
    /// Chats running now, by run id. Any number run at once, in any project.
    runs: Mutex<HashMap<String, Run>>,
    providers: Mutex<Option<Vec<ProviderStatus>>>,
    terminals: serika_runtime::terminal::TerminalHost,
    /// Voice control: the local speech model and the microphone (voice.rs).
    voice: serika_runtime::voice::VoiceHost,
    /// Spoken replies and the Fish Audio call (speech.rs).
    speech: serika_runtime::speech::SpeechHost,
    /// Remote sessions: shared chats, watched and driven from serika.dev (ipc/remote.rs).
    remote: Arc<remote::Remote>,
}

/// The project to open first: the folder the app was started in when it is a git checkout,
/// otherwise the most recent project, otherwise the scratch workspace. Install folders and
/// system folders (where a shortcut starts the app) never count.
fn initial_project(runtime: &Runtime) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let lowered = cwd.to_string_lossy().to_ascii_lowercase();
    let system_dir = lowered.contains("programs\\serika code")
        || lowered.contains("program files")
        || lowered.starts_with("/opt/")
        || lowered.starts_with("/usr/")
        || lowered.starts_with("/tmp/.mount_")
        || lowered.contains("appdata\\local")
        || lowered.ends_with("\\bin")
        || lowered.contains("windows\\system32");
    if !system_dir && cwd.join(".git").exists() {
        return cwd;
    }
    if let Ok(recents) = runtime.sessions.recent_projects() {
        if let Some(recent) = recents.into_iter().map(PathBuf::from).find(|p| p.is_dir()) {
            return recent;
        }
    }
    if !system_dir {
        return cwd;
    }
    let scratch = runtime.paths.scratch_dir();
    let _ = std::fs::create_dir_all(&scratch);
    scratch
}

pub async fn serve(runtime: Runtime) -> serika_runtime::Result<i32> {
    let project = initial_project(&runtime);
    let _ = runtime.sessions.remember_project(&project);
    let voice = serika_runtime::voice::VoiceHost::new(runtime.paths.data_dir.clone());
    let host = Arc::new(Host {
        remote: Arc::new(remote::Remote::new(runtime.paths.data_dir.clone())),
        voice,
        speech: serika_runtime::speech::SpeechHost::new(),
        runtime: Arc::new(runtime),
        project: Mutex::new(project),
        stdout: Mutex::new(std::io::stdout()),
        runs: Mutex::new(HashMap::new()),
        providers: Mutex::new(None),
        terminals: Default::default(),
    });
    // Serika's browser as an MCP server, so Claude Code and Codex can drive it too.
    {
        let sink_host = host.clone();
        let on_frame: serika_runtime::mcp_server::FrameSink = Arc::new(move |frame: Frame| {
            let mut value = frame_value(&frame);
            value["event"] = json!("browser");
            value["agent"] = json!(true);
            sink_host.emit(&value);
        });
        match serika_runtime::mcp_server::start(host.runtime.clone(), on_frame).await {
            Ok(endpoint) => *host.runtime.own_mcp.lock().unwrap_or_else(|e| e.into_inner()) = Some(endpoint),
            Err(err) => eprintln!("serika: Serika's MCP server did not start: {err}"),
        }
    }
    watch_browser(&host);
    // Serika Pilot tells the app what to draw (glow, click rings, annotations, the pill).
    {
        let sink_host = host.clone();
        host.runtime.computer.set_listener(Arc::new(move |mut value: Value| {
            value["event"] = json!("pilot");
            sink_host.emit(&value);
        }));
    }
    // Voice control: transcripts, levels and instant commands for the app; "stop" stops Pilot.
    {
        let sink_host = host.clone();
        host.voice.set_listener(Arc::new(move |mut value: Value| {
            // Talking over Serika stops her at once, before the app hears of it.
            if value["kind"] == "barge" {
                sink_host.speech.stop();
            }
            value["event"] = json!("voice");
            sink_host.emit(&value);
        }));
        let sink_host = host.clone();
        host.speech.set_listener(Arc::new(move |mut value: Value| {
            value["event"] = json!("voice");
            sink_host.emit(&value);
        }));
        host.speech.set_voice(host.voice.clone());
        // Serika+ includes Fish Audio voice: speak and call through serika.dev as the signed-in user.
        let runtime = host.runtime.clone();
        host.speech.set_serika(Arc::new(move |refresh| {
            let runtime = runtime.clone();
            Box::pin(async move {
                let token = runtime.session_token(refresh).await.ok()?;
                Some((runtime.client.api_base.clone(), token))
            })
        }));
        let computer = host.runtime.computer.clone();
        host.voice.set_stop_pilot(Arc::new(move || computer.stop("you said stop")));
        host.voice.set_computer(host.runtime.computer.clone());
    }
    serika_runtime::git::warm_up(host.runtime.paths.data_dir.clone());
    host.remote.start(&host);
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|err| serika_runtime::Error::msg(err.to_string()))?
    {
        // Some hosts (Windows PowerShell among them) open the pipe with a byte order mark.
        let line = line.trim_start_matches('\u{feff}');
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(err) => {
                host.emit(&json!({"ok": false, "error": format!("invalid json: {err}")}));
                continue;
            }
        };
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let method = request
            .get("method")
            .and_then(|item| item.as_str())
            .unwrap_or("")
            .to_string();
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        // Mouse, wheel and keys from the browser panel go straight into the browser's ordered
        // input queue, in the order they were read, and are answered at once.
        if let Some(input) = browser_input(&method, &params) {
            host.runtime.browser.send_input(input);
            host.emit(&json!({"id": id, "ok": true, "result": {"ok": true}}));
            continue;
        }
        let host = host.clone();
        tokio::spawn(async move {
            let payload = match handle(host.clone(), &method, params).await {
                Ok(result) => json!({"id": id, "ok": true, "result": result}),
                Err(err) => json!({"id": id, "ok": false, "error": err}),
            };
            host.emit(&payload);
        });
    }
    for run in host.runs.lock().unwrap_or_else(|e| e.into_inner()).values() {
        run.cancel.cancel();
    }
    host.runtime.computer.shutdown();
    host.runtime.approvals.deny_all();
    host.runtime.browser.shutdown().await;
    host.runtime.mcp.shutdown().await;
    // Dev servers and watchers the agent started stop with the app.
    serika_runtime::jobs::stop_all().await;
    host.terminals.close_all().await;
    Ok(0)
}

impl Host {
    fn emit(&self, value: &Value) {
        use std::io::Write;
        if let Ok(mut out) = self.stdout.lock() {
            let _ = writeln!(out, "{value}");
            let _ = out.flush();
        }
        self.remote.observe(self, value);
    }

    fn project(&self) -> PathBuf {
        self.project.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set_project(&self, path: PathBuf) {
        // Store one spelling per folder: `//server/share/x`, `\\server\share\x` and a mapped
        // drive letter are the same place.
        let path = PathBuf::from(resolve_folder(&path.display().to_string()));
        let _ = self.runtime.sessions.remember_project(&path);
        *self.project.lock().unwrap_or_else(|e| e.into_inner()) = path.clone();
        // The project's default git account, if it has one and the repository uses another.
        let book = serika_runtime::git::load_book(&self.runtime.paths.data_dir);
        if let Some(id) = book.defaults.get(&canon_key(&path.display().to_string())).cloned() {
            if let Some(account) = book.accounts.into_iter().find(|a| a.id == id) {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        if serika_runtime::git::identity(&path).await.account != account.id {
                            let _ = serika_runtime::git::apply_account(&path, Some(&account)).await;
                        }
                    });
                }
            }
        }
    }
}

async fn handle(host: Arc<Host>, method: &str, params: Value) -> Result<Value, String> {
    let runtime = host.runtime.clone();
    match method {
        "auth.status" | "account" => account(&runtime).await,
        "auth.login" => {
            let outcome = runtime
                .login_password(
                    &text(&params, "email"),
                    &raw(&params, "password"),
                    optional_text(&params, "twoFactor").as_deref(),
                )
                .await
                .map_err(|err| err.to_string())?;
            let result = login_result(&runtime, outcome).await;
            host.remote.start(&host);
            result
        }
        "auth.register" => {
            let outcome = runtime
                .register(
                    &text(&params, "username"),
                    &text(&params, "email"),
                    &raw(&params, "password"),
                    &text(&params, "dateOfBirth"),
                )
                .await
                .map_err(|err| err.to_string())?;
            let result = login_result(&runtime, outcome).await;
            host.remote.start(&host);
            result
        }
        "auth.magic" => {
            let message = runtime
                .request_magic_link(&text(&params, "email"))
                .await
                .map_err(|err| err.to_string())?;
            Ok(json!({"message": message}))
        }
        "auth.magicConsume" => {
            let outcome = runtime
                .consume_magic_link(
                    &text(&params, "token"),
                    optional_text(&params, "twoFactor").as_deref(),
                )
                .await
                .map_err(|err| err.to_string())?;
            let result = login_result(&runtime, outcome).await;
            host.remote.start(&host);
            result
        }
        "auth.logout" => {
            runtime.logout().await.map_err(|err| err.to_string())?;
            host.remote.signed_out(&host);
            Ok(json!({"signedIn": false}))
        }
        "auth.background" => background(&runtime).await,
        "settings.get" => Ok(settings(&host)),
        "settings.set" => {
            set_setting(&host, &text(&params, "key"), &raw(&params, "value"))?;
            Ok(settings(&host))
        }
        "ui.get" => Ok(ui_prefs(&runtime.paths.data_dir)),
        "ui.set" => {
            set_ui_pref(&runtime.paths.data_dir, &text(&params, "key"), params.get("value"))?;
            Ok(ui_prefs(&runtime.paths.data_dir))
        }
        "i18n" => Ok(dictionary(&text(&params, "locale"))),
        // Answer from the last list at once; a fresh one follows as a "models" event.
        "models" => {
            let cache = runtime.paths.data_dir.join("models-cache.json");
            // `fresh`: the app is re-checking (picker opened, window refocused, timer); skip the
            // saved list so a model changed on the server shows up now.
            let fresh = params.get("fresh").and_then(Value::as_bool).unwrap_or(false);
            let cached = if fresh {
                None
            } else {
                std::fs::read_to_string(&cache).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
            };
            match cached {
                Some(mut value) => {
                    let config = Config::load_or_create(&runtime.paths).unwrap_or_else(|_| runtime.config.clone());
                    value["selected"] = json!(selected_model(&config));
                    value["cached"] = json!(true);
                    static REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !REFRESHING.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        let h = host.clone();
                        tokio::spawn(async move {
                            if let Ok(mut fresh) = models(&h).await {
                                let _ = std::fs::write(h.runtime.paths.data_dir.join("models-cache.json"), fresh.to_string());
                                fresh["event"] = json!("models");
                                h.emit(&fresh);
                            }
                            REFRESHING.store(false, std::sync::atomic::Ordering::SeqCst);
                        });
                    }
                    Ok(value)
                }
                None => {
                    let fresh = models(&host).await?;
                    let _ = std::fs::write(&cache, fresh.to_string());
                    Ok(fresh)
                }
            }
        }
        "providers.status" => {
            let refresh = params.get("refresh").and_then(|v| v.as_bool()).unwrap_or(false);
            let statuses = runtime.provider_statuses(refresh).await;
            let value = providers_json(&statuses);
            *host.providers.lock().unwrap_or_else(|e| e.into_inner()) = Some(statuses);
            Ok(value)
        }
        "providers.probe" => {
            let usage = runtime.probe_claude_usage().await.map_err(|err| err.to_string())?;
            Ok(serde_json::to_value(usage).unwrap_or(Value::Null))
        }
        "projects.list" => Ok(projects(&host)),
        // The project picker: git repositories on this machine that are not projects yet,
        // and the branch each known project is on. Scanned off the async threads, cached.
        "projects.suggest" => {
            let refresh = params.get("refresh").and_then(Value::as_bool).unwrap_or(false);
            let known: Vec<PathBuf> = runtime
                .sessions
                .projects()
                .unwrap_or_default()
                .into_iter()
                .map(|(p, _)| PathBuf::from(p))
                .collect();
            let current = host.project();
            let scratch = runtime.paths.scratch_dir();
            tokio::task::spawn_blocking(move || picker_suggestions(known, current, scratch, refresh))
                .await
                .map_err(|err| err.to_string())
        }
        "projects.createFolder" => {
            let parent = PathBuf::from(text(&params, "parent"));
            let git = params.get("git").and_then(Value::as_bool).unwrap_or(false);
            let path = serika_runtime::discover::create_folder(&parent, &raw(&params, "name"), git)
                .await
                .map_err(|err| err.to_string())?;
            Ok(json!({"path": plain(&path.display().to_string())}))
        }
        // git clone with `cloneProgress` events (same id) while it runs.
        "projects.clone" => {
            let id = text(&params, "id");
            let cancel = CancellationToken::new();
            clone_jobs().lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), cancel.clone());
            let progress_host = host.clone();
            let progress_id = id.clone();
            let result = serika_runtime::discover::clone(
                &text(&params, "url"),
                Path::new(&text(&params, "parent")),
                optional_text(&params, "name").as_deref(),
                cancel,
                move |p| {
                    progress_host.emit(&json!({
                        "event": "cloneProgress", "id": progress_id, "phase": p.phase,
                        "percent": p.percent, "overall": p.overall, "line": p.line,
                    }));
                },
            )
            .await;
            clone_jobs().lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            let path = result.map_err(|err| err.to_string())?;
            Ok(json!({"id": id, "path": plain(&path.display().to_string())}))
        }
        "projects.cloneCancel" => {
            if let Some(token) = clone_jobs().lock().unwrap_or_else(|e| e.into_inner()).get(&text(&params, "id")) {
                token.cancel();
            }
            Ok(json!({}))
        }
        // A project's folder moved or was renamed: its chats and settings follow it.
        "projects.relocate" => {
            let from = text(&params, "from");
            let to = PathBuf::from(resolve_folder(&text(&params, "to")));
            if !to.is_dir() {
                return Err(format!("{} is not a folder", to.display()));
            }
            let from_key = canon_key(&from);
            let to_key = canon_key(&to.display().to_string());
            let mut moved = 0;
            if from_key != to_key {
                for known in spellings_of(&runtime, &from) {
                    moved += runtime.sessions.move_project(Path::new(&known), &to).map_err(|err| err.to_string())?;
                }
                serika_runtime::git::move_default(&runtime.paths.data_dir, &from_key, &to_key).map_err(|err| err.to_string())?;
            }
            if canon_key(&host.project().display().to_string()) == from_key {
                host.set_project(to.clone());
            }
            let mut out = projects(&host);
            out["settings"] = settings(&host);
            out["relocated"] = json!({"from": from, "to": to.display().to_string(), "chats": moved});
            Ok(out)
        }
        "projects.pin" => {
            let pinned = params.get("pinned").and_then(Value::as_bool).unwrap_or(true);
            let path = PathBuf::from(resolve_folder(&text(&params, "path")));
            runtime.sessions.set_project_pinned(&path, pinned).map_err(|err| err.to_string())?;
            Ok(projects(&host))
        }
        "projects.rename" => {
            let path = PathBuf::from(resolve_folder(&text(&params, "path")));
            runtime.sessions.set_project_alias(&path, &text(&params, "name")).map_err(|err| err.to_string())?;
            Ok(projects(&host))
        }
        // The sidebar's folders in the order you put them (`paths`, top first). `pinned`, when
        // given, lists the folders pinned afterwards: dragging a folder into or out of the
        // pinned group pins or unpins it.
        "projects.reorder" => {
            let list = |key: &str| -> Option<Vec<String>> {
                params.get(key).and_then(Value::as_array).map(|items| {
                    items.iter().filter_map(Value::as_str).map(str::to_string).filter(|p| !p.trim().is_empty()).collect()
                })
            };
            let paths = list("paths").unwrap_or_default();
            let known = spellings_by_key(&runtime);
            let mut seen = std::collections::HashSet::new();
            let mut folders: Vec<(String, Vec<String>)> = Vec::new();
            for path in &paths {
                let key = canon_key(path);
                if !seen.insert(key.clone()) {
                    continue;
                }
                let mut spellings = vec![resolve_folder(path), path.clone()];
                spellings.extend(known.get(&key).cloned().unwrap_or_default());
                let mut unique = std::collections::HashSet::new();
                spellings.retain(|s| unique.insert(s.clone()));
                folders.push((key, spellings));
            }
            if let Some(pinned) = list("pinned") {
                let wanted: std::collections::HashSet<String> = pinned.iter().map(|p| canon_key(p)).collect();
                let mut pinned_now: HashMap<String, Vec<String>> = HashMap::new();
                for (path, at, _) in runtime.sessions.project_meta().unwrap_or_default() {
                    if at.is_some() {
                        pinned_now.entry(canon_key(&path)).or_default().push(path);
                    }
                }
                for (key, spellings) in &folders {
                    match (wanted.contains(key), pinned_now.get(key)) {
                        (true, None) => {
                            runtime.sessions.set_project_pinned(Path::new(&spellings[0]), true).map_err(|err| err.to_string())?
                        }
                        (false, Some(stored)) => {
                            for spelling in stored {
                                runtime.sessions.set_project_pinned(Path::new(spelling), false).map_err(|err| err.to_string())?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            let order: Vec<Vec<String>> = folders.into_iter().map(|(_, spellings)| spellings).collect();
            runtime.sessions.set_project_order(&order).map_err(|err| err.to_string())?;
            Ok(projects(&host))
        }
        "projects.remove" | "projects.delete" => {
            let wanted = text(&params, "path");
            let delete_chats = method == "projects.delete";
            let wanted_key = canon_key(&wanted);
            for known in &spellings_of(&runtime, &wanted) {
                let path = PathBuf::from(known);
                if delete_chats {
                    runtime.sessions.delete_project_chats(&path).map_err(|err| err.to_string())?;
                }
                runtime.sessions.forget_project(&path).map_err(|err| err.to_string())?;
            }
            // Removing the folder you are in moves you to the next one (or the scratch folder).
            let current = host.project();
            if canon_key(&current.display().to_string()) == wanted_key {
                let next = runtime
                    .sessions
                    .projects()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(p, _)| PathBuf::from(p))
                    .find(|p| canon_key(&p.display().to_string()) != wanted_key && p.is_dir())
                    .unwrap_or_else(|| {
                        let scratch = runtime.paths.scratch_dir();
                        let _ = std::fs::create_dir_all(&scratch);
                        scratch
                    });
                *host.project.lock().unwrap_or_else(|e| e.into_inner()) = next;
            }
            let mut out = projects(&host);
            out["settings"] = settings(&host);
            Ok(out)
        }
        "project.set" => {
            let path = PathBuf::from(text(&params, "path"));
            if !path.is_dir() {
                return Err(format!("{} is not a folder", path.display()));
            }
            host.set_project(path);
            Ok(settings(&host))
        }
        "sessions.list" => sessions(&host),
        "sessions.open" => open_session(&host, &text(&params, "id")),
        "sessions.children" => {
            let children = runtime
                .sessions
                .children(&text(&params, "id"))
                .map_err(|err| err.to_string())?;
            let list: Vec<Value> = children
                .iter()
                .map(|child| {
                    let messages = runtime.sessions.messages(&child.id).unwrap_or_default();
                    let task = messages
                        .iter()
                        .find(|m| m.role == "user")
                        .map(|m| m.content.split("\n\nYou are a sub-agent").next().unwrap_or("").to_string())
                        .unwrap_or_default();
                    let summary = messages
                        .iter()
                        .rev()
                        .find(|m| m.role == "assistant")
                        .map(|m| serika_runtime::protocol::extract_tool_calls(&m.content).0.trim().to_string())
                        .unwrap_or_default();
                    let tools = runtime.sessions.tool_runs(&child.id).map(|t| t.len()).unwrap_or(0);
                    json!({
                        "id": child.id, "name": child.title, "model": child.model_id, "task": task,
                        "summary": summary, "tools": tools, "status": if summary.is_empty() { "failed" } else { "done" },
                        "updatedAt": child.updated_at,
                    })
                })
                .collect();
            Ok(json!({"agents": list}))
        }
        "sessions.rename" => {
            runtime
                .sessions
                .rename(&text(&params, "id"), &text(&params, "title"))
                .map_err(|err| err.to_string())?;
            Ok(json!({"renamed": true}))
        }
        // Thread inbox: settle (done), pin, snooze until a time, and mark seen.
        "sessions.settle" => {
            let settled = params.get("settled").and_then(Value::as_bool).unwrap_or(true);
            runtime.sessions.set_settled(&text(&params, "id"), settled).map_err(|err| err.to_string())?;
            Ok(json!({"settled": settled}))
        }
        "sessions.pin" => {
            let pinned = params.get("pinned").and_then(Value::as_bool).unwrap_or(true);
            runtime.sessions.set_pinned(&text(&params, "id"), pinned).map_err(|err| err.to_string())?;
            Ok(json!({"pinned": pinned}))
        }
        "sessions.snooze" => {
            let until = params.get("until").and_then(Value::as_i64).filter(|until| *until > 0);
            runtime.sessions.set_snoozed(&text(&params, "id"), until).map_err(|err| err.to_string())?;
            Ok(json!({"snoozedUntil": until}))
        }
        // Chats whose messages mention the query, with a snippet of where.
        "sessions.search" => {
            let hits = runtime.sessions.search(&text(&params, "query"), 60).map_err(|err| err.to_string())?;
            let list: Vec<Value> = hits.into_iter().map(|(id, snippet)| json!({"id": id, "snippet": snippet})).collect();
            Ok(json!({"query": text(&params, "query"), "results": list}))
        }
        // Move a chat to another folder: its next messages run there.
        "sessions.move" => {
            let id = text(&params, "id");
            let to = PathBuf::from(resolve_folder(&text(&params, "project")));
            if !to.is_dir() {
                return Err(format!("{} is not a folder", to.display()));
            }
            runtime.sessions.relocate_project(&id, &to).map_err(|err| err.to_string())?;
            // The chat on screen follows its new folder, so the next message runs there.
            if params.get("active").and_then(Value::as_bool).unwrap_or(false) {
                host.set_project(to.clone());
            }
            let mut out = projects(&host);
            out["moved"] = json!({"id": id, "project": to.display().to_string()});
            Ok(out)
        }
        "sessions.seen" => {
            runtime.sessions.mark_seen(&text(&params, "id")).map_err(|err| err.to_string())?;
            Ok(json!({"seen": true}))
        }
        "sessions.delete" => {
            runtime
                .sessions
                .delete(&text(&params, "id"))
                .map_err(|err| err.to_string())?;
            Ok(json!({"deleted": true}))
        }
        "sessions.rewind" => {
            let id = text(&params, "id");
            let index = number(&params, "index").max(0.0) as usize;
            let message = runtime
                .sessions
                .user_turn_id(&id, index)
                .map_err(|err| err.to_string())?;
            let outcome = runtime
                .sessions
                .rewind(&id, message)
                .map_err(|err| err.to_string())?;
            let files = attachments::parse_json(outcome.attachments.as_deref());
            Ok(json!({
                "prompt": outcome.prompt,
                "attachments": files.iter().map(attachment_ui).collect::<Vec<_>>(),
                "restored": outcome.restored_files,
                "session": open_session(&host, &id)?,
            }))
        }
        "sessions.deleteTurn" => {
            let id = text(&params, "id");
            let index = number(&params, "index").max(0.0) as usize;
            runtime
                .sessions
                .delete_turn(&id, index)
                .map_err(|err| err.to_string())?;
            open_session(&host, &id)
        }
        "sessions.fork" => {
            let id = text(&params, "id");
            let index = number(&params, "index").max(0.0) as usize;
            let new_id = serika_runtime::sessions::new_id();
            runtime
                .sessions
                .fork(&id, index, &new_id)
                .map_err(|err| err.to_string())?;
            open_session(&host, &new_id)
        }
        // serika.dev characters the agent can play: yours, favourites and public ones.
        "persona.list" => {
            let list = runtime.persona_list(&text(&params, "query")).await.map_err(|err| err.to_string())?;
            Ok(json!({"characters": list}))
        }
        // One character in full (personality, greeting, voice), to send with chat.send.
        "persona.get" => {
            let persona = runtime.persona(&text(&params, "id")).await.map_err(|err| err.to_string())?;
            Ok(serde_json::to_value(persona).map_err(|err| err.to_string())?)
        }
        "chat.send" => {
            let run_id = spawn_chat(host, &params)?;
            Ok(json!({"accepted": true, "runId": run_id}))
        }
        "chat.cancel" => {
            // One chat (by run or session id), or every chat when neither is given.
            let run_id = text(&params, "runId");
            let session_id = text(&params, "sessionId");
            let mut runs = host.runs.lock().unwrap_or_else(|e| e.into_inner());
            let mut stopped = 0;
            for (id, run) in runs.iter_mut() {
                let all = run_id.is_empty() && session_id.is_empty();
                let hit = (!run_id.is_empty() && *id == run_id)
                    || (!session_id.is_empty() && run.session_id.as_deref() == Some(session_id.as_str()));
                if all || hit {
                    run.cancel.cancel();
                    for approval in run.approvals.drain(..) {
                        runtime.approvals.resolve(&approval, false);
                    }
                    stopped += 1;
                }
            }
            Ok(json!({"cancelled": stopped}))
        }
        "chat.runs" => Ok(runs_json(&host)),
        "remote.status" => Ok(host.remote.status()),
        "remote.configure" => Ok(host.remote.configure(&host, &params)),
        "remote.share" => {
            let on = params.get("on").and_then(Value::as_bool).unwrap_or(true);
            host.remote.share(&host, &text(&params, "sessionId"), on)
        }
        "git.overview" => {
            let asked = optional_text(&params, "project");
            let project = asked.clone().map(PathBuf::from).unwrap_or_else(|| host.project());
            let overview = serika_runtime::git::overview(&project).await.map_err(|err| err.to_string())?;
            let mut value = serde_json::to_value(overview).unwrap_or(Value::Null);
            // Echo the folder asked about, so the app can drop answers for a project it left.
            value["project"] = json!(asked.unwrap_or_default());
            Ok(value)
        }
        "git.accounts" => {
            // GitHub logins from the GitHub CLI and Git Credential Manager join the list by
            // themselves, in the background; the list you have answers at once.
            let project = optional_text(&params, "project");
            let h = host.clone();
            let p = project.clone();
            tokio::spawn(async move {
                if serika_runtime::git::import_detected(&h.runtime.paths.data_dir).await > 0 {
                    let mut value = git_accounts_json(&h, p);
                    value["event"] = json!("gitAccounts");
                    h.emit(&value);
                }
            });
            Ok(git_accounts_json(&host, project))
        }
        "git.accountSave" => {
            let account: serika_runtime::git::Account = serde_json::from_value(params.get("account").cloned().unwrap_or(Value::Null))
                .map_err(|err| format!("not a git account: {err}"))?;
            serika_runtime::git::save_account(&runtime.paths.data_dir, account).map_err(|err| err.to_string())?;
            Ok(git_accounts_json(&host, optional_text(&params, "project")))
        }
        "git.accountRemove" => {
            serika_runtime::git::remove_account(&runtime.paths.data_dir, &text(&params, "id")).map_err(|err| err.to_string())?;
            Ok(git_accounts_json(&host, optional_text(&params, "project")))
        }
        // Use an account in a project now ("" = your global git settings), and optionally
        // make it that project's default.
        "git.accountUse" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            let id = text(&params, "id");
            let book = serika_runtime::git::load_book(&runtime.paths.data_dir);
            let account = book.accounts.iter().find(|a| a.id == id).cloned();
            if !id.is_empty() && account.is_none() {
                return Err("that git account no longer exists".into());
            }
            serika_runtime::git::apply_account(&project, account.as_ref()).await.map_err(|err| err.to_string())?;
            if params.get("makeDefault").and_then(Value::as_bool).unwrap_or(false) {
                serika_runtime::git::set_default(&runtime.paths.data_dir, &canon_key(&project.display().to_string()), &id)
                    .map_err(|err| err.to_string())?;
            }
            let overview = serika_runtime::git::overview(&project).await.map_err(|err| err.to_string())?;
            let label = account.map(|a| a.label).unwrap_or_else(|| "your global git settings".into());
            Ok(json!({"message": format!("This project now uses {label}."), "overview": overview,
                      "accounts": git_accounts_json(&host, Some(project.display().to_string()))}))
        }
        "git.accountDefault" => {
            let project = text(&params, "project");
            serika_runtime::git::set_default(&runtime.paths.data_dir, &canon_key(&project), &text(&params, "id"))
                .map_err(|err| err.to_string())?;
            Ok(git_accounts_json(&host, Some(project)))
        }
        // Everything the project settings page shows, in one round trip.
        "project.details" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            let (auth, identity, overview) = tokio::join!(
                serika_runtime::git::remote_auth(&project),
                serika_runtime::git::identity(&project),
                serika_runtime::git::overview(&project),
            );
            let overview = overview.unwrap_or_default();
            let skills = serika_runtime::skills::discover(&project, &runtime.paths.data_dir);
            let servers = serika_runtime::mcp_hub::load_servers(&runtime.paths.data_dir, &project);
            Ok(json!({
                "project": project.display().to_string(),
                "exists": project.is_dir(),
                "repo": overview.repo,
                "branch": overview.branch,
                "upstream": overview.upstream,
                "changes": overview.changes.len(),
                "stashes": overview.stashes.len(),
                "lastCommit": overview.history.first(),
                "auth": auth,
                "identity": identity,
                "accounts": git_accounts_json(&host, Some(project.display().to_string())),
                "instructions": serika_runtime::project::instruction_files(&project),
                "skills": skills.iter().filter(|s| s.source.eq_ignore_ascii_case("project")).count(),
                "mcp": servers.iter().filter(|s| s.source.eq_ignore_ascii_case("project")).count(),
            }))
        }
        "project.createInstructions" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            let path = serika_runtime::project::create_agents_md(&project).map_err(|err| err.to_string())?;
            Ok(json!({"path": path.display().to_string()}))
        }
        "git.remoteAuth" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            let auth = serika_runtime::git::remote_auth(&project).await;
            let identity = serika_runtime::git::identity(&project).await;
            Ok(json!({"auth": auth, "identity": identity, "accounts": git_accounts_json(&host, Some(project.display().to_string()))}))
        }
        "git.setLogin" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            serika_runtime::git::set_login(&project, &text(&params, "login")).await.map_err(|err| err.to_string())?;
            let auth = serika_runtime::git::remote_auth(&project).await;
            let identity = serika_runtime::git::identity(&project).await;
            Ok(json!({"auth": auth, "identity": identity, "accounts": git_accounts_json(&host, Some(project.display().to_string()))}))
        }
        "git.branches" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            let list = serika_runtime::git::branches(&project).await.map_err(|err| err.to_string())?;
            Ok(json!({"branches": list}))
        }
        "git.stashDiff" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            let index = number(&params, "index").max(0.0) as usize;
            let files = serika_runtime::git::stash_diff(&project, index).await.map_err(|err| err.to_string())?;
            Ok(json!({"index": index, "files": files}))
        }
        "git.commitDiff" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            let hash = text(&params, "hash");
            let files = serika_runtime::git::commit_diff(&project, &hash).await.map_err(|err| err.to_string())?;
            Ok(json!({"hash": hash, "files": files}))
        }
        "git.fileDiff" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            let path = text(&params, "path");
            let untracked = params.get("untracked").and_then(Value::as_bool).unwrap_or(false);
            let diff = serika_runtime::git::file_diff(&project, &path, untracked).await.map_err(|err| err.to_string())?;
            Ok(json!({"path": path, "diff": diff}))
        }
        "git.conflictFile" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            let file = serika_runtime::git::conflict_file(&project, &text(&params, "path")).await.map_err(|err| err.to_string())?;
            Ok(json!(file))
        }
        "git.action" => {
            let project = optional_text(&params, "project").map(PathBuf::from).unwrap_or_else(|| host.project());
            let index = params.get("index").and_then(Value::as_f64).map(|n| n.max(0.0) as usize);
            let action = text(&params, "action");
            // A stash of only some files carries them in "paths".
            let paths: Vec<String> = params
                .get("paths")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|p| p.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let message = if action == "stash.push" && !paths.is_empty() {
                serika_runtime::git::stash_files(&project, &text(&params, "message"), &paths).await
            } else {
                serika_runtime::git::act(&project, &action, index, &text(&params, "message")).await
            }
            .map_err(|err| err.to_string())?;
            let overview = serika_runtime::git::overview(&project).await.map_err(|err| err.to_string())?;
            Ok(json!({"message": message, "overview": overview}))
        }
        // Voice control (voice.rs): downloads, the microphone, transcripts as `voice` events.
        "voice.status" => Ok(host.voice.status()),
        "voice.devices" => {
            let list = tokio::task::spawn_blocking(serika_runtime::voice::devices).await.map_err(|err| err.to_string())??;
            Ok(json!(list.into_iter().map(|(name, default)| json!({"name": name, "default": default})).collect::<Vec<_>>()))
        }
        "voice.install" => {
            host.voice.install(&text(&params, "model")).await?;
            Ok(host.voice.status())
        }
        "voice.cancelInstall" => {
            host.voice.cancel_install();
            Ok(json!({"ok": true}))
        }
        "voice.remove" => {
            let voice = host.voice.clone();
            let what = text(&params, "what");
            tokio::task::spawn_blocking(move || voice.remove(&what)).await.map_err(|err| err.to_string())??;
            Ok(host.voice.status())
        }
        "voice.start" => {
            let options: serika_runtime::voice::Options = serde_json::from_value(params.clone()).map_err(|err| err.to_string())?;
            let voice = host.voice.clone();
            tokio::task::spawn_blocking(move || voice.start(options)).await.map_err(|err| err.to_string())?
        }
        "voice.stop" => {
            let flush = params.get("flush").and_then(Value::as_bool).unwrap_or(true);
            host.speech.call_stop();
            let voice = host.voice.clone();
            tokio::task::spawn_blocking(move || voice.stop(flush)).await.map_err(|err| err.to_string())?;
            Ok(json!({"ok": true}))
        }
        "voice.configure" => {
            let options: serika_runtime::voice::Options = serde_json::from_value(params.clone()).map_err(|err| err.to_string())?;
            host.voice.configure(options);
            Ok(json!({"ok": true}))
        }
        "voice.warm" => {
            host.voice.warm(&text(&params, "model"), &raw(&params, "language"));
            Ok(json!({"ok": true}))
        }
        // "Hey Serika": after a spoken reply, a follow-up needs no wake phrase for a while.
        "voice.awake" => {
            host.voice.awake(params.get("ms").and_then(Value::as_u64).unwrap_or(8000) as u32);
            Ok(json!({"ok": true}))
        }
        // The Fish Audio phone call (opt-in cloud audio): the microphone streams to Fish Audio,
        // which hears turns and speaks Serika's replies, until `voice.stop`.
        "voice.call" => {
            let voice = host.voice.clone();
            tokio::task::spawn_blocking(move || voice.stop(false)).await.map_err(|err| err.to_string())?;
            let options: serika_runtime::speech::CallOptions = serde_json::from_value(params.clone()).map_err(|err| err.to_string())?;
            host.speech.call_start(options).await
        }
        // Spoken replies (speech.rs). The key is stored, never returned: status says only
        // whether one is set.
        "speech.status" => Ok(host.speech.status()),
        "speech.setKey" => {
            let speech = host.speech.clone();
            let key = zeroize::Zeroizing::new(raw(&params, "key"));
            tokio::task::spawn_blocking(move || speech.set_key(&key)).await.map_err(|err| err.to_string())??;
            Ok(host.speech.status())
        }
        "speech.say" => {
            let request: serika_runtime::speech::SayRequest = serde_json::from_value(params.clone()).map_err(|err| err.to_string())?;
            host.speech.say(request)?;
            Ok(json!({"ok": true}))
        }
        "speech.stop" => {
            host.speech.stop();
            Ok(json!({"ok": true}))
        }
        "speech.localVoices" => Ok(json!(serika_runtime::speech::local_voices().await)),
        // The user's serika.dev voices and the public ones (usable with Serika+ speech and calls).
        "speech.serikaVoices" => host.speech.serika_voices().await,
        "voice.micTest" => {
            let device = raw(&params, "device");
            tokio::task::spawn_blocking(move || serika_runtime::voice::mic_test(&device, 800)).await.map_err(|err| err.to_string())?
        }
        // Serika Pilot: the control pill and the app's overlay windows.
        "pilot.status" => Ok(pilot_status(&runtime)),
        "pilot.permissions" => {
            let report = tokio::task::spawn_blocking(serika_runtime::computer::request_permissions)
                .await
                .map_err(|err| err.to_string())?;
            Ok(json!({"platform": report}))
        }
        "pilot.stop" => {
            let reason = optional_text(&params, "reason").unwrap_or_else(|| "you pressed Stop".into());
            Ok(json!({"stopped": runtime.computer.stop(&reason)}))
        }
        "pilot.resume" => {
            runtime.computer.resume();
            Ok(pilot_status(&runtime))
        }
        "pilot.pause" => {
            runtime.computer.pause_by_user();
            Ok(pilot_status(&runtime))
        }
        "pilot.clearOverlay" => {
            runtime.computer.clear_overlay();
            Ok(json!({"ok": true}))
        }
        "pilot.speed" => {
            runtime.computer.set_speed(params.get("value").and_then(Value::as_f64).unwrap_or(1.0));
            Ok(json!({"ok": true}))
        }
        "pilot.note" => {
            runtime.computer.add_note(&raw(&params, "text"));
            Ok(json!({"ok": true}))
        }
        "pilot.excluded" => {
            runtime.computer.set_excluded(params.get("value").and_then(Value::as_bool).unwrap_or(false));
            Ok(json!({"ok": true}))
        }
        "approval.resolve" => {
            let allow = params.get("allow").and_then(|item| item.as_bool()).unwrap_or(false);
            let found = runtime.approvals.resolve(&text(&params, "id"), allow);
            host.remote.resolved(&text(&params, "id"), allow);
            Ok(json!({"resolved": found}))
        }
        // The panel's own actions answer as soon as the browser is under way; loading
        // progress, the final address and title follow as browserLoad / browserState events.
        "browser.open" => frame_json(runtime.browser.panel_open(&text(&params, "url")).await),
        "browser.back" => frame_json(runtime.browser.panel_history(-1).await),
        "browser.forward" => frame_json(runtime.browser.panel_history(1).await),
        "browser.reload" => frame_json(runtime.browser.panel_reload().await),
        "browser.stop" => frame_json(runtime.browser.panel_stop().await),
        "browser.scaleHint" => {
            runtime.browser.set_scale_hint(number(&params, "scale"));
            Ok(json!({"ok": true}))
        }
        "browser.detect" => {
            let found: Vec<Value> = serika_runtime::browser::installed_browsers()
                .into_iter()
                .map(|(name, path)| json!({"name": name, "path": path.display().to_string()}))
                .collect();
            let detected = runtime.browser.detected_binary();
            Ok(json!({
                "browsers": found,
                "detected": detected.as_ref().map(|p| p.display().to_string()),
                "detectedName": detected.as_ref().map(|p| serika_runtime::browser::browser_name(p)),
                "profile": runtime.browser.profile_path().display().to_string(),
            }))
        }
        "browser.frame" if params.get("meta").and_then(Value::as_bool) == Some(true) => {
            match runtime.browser.frame_meta().await {
                Ok(Some(frame)) => Ok(frame_value(&frame)),
                Ok(None) => Ok(json!({"running": false})),
                Err(err) => Err(err.to_string()),
            }
        }
        "browser.frame" => match runtime.browser.frame_if_running().await {
            Ok(Some(frame)) => Ok(frame_value(&frame)),
            Ok(None) => Ok(json!({"running": false})),
            Err(err) => Err(err.to_string()),
        },
        "browser.newTab" => frame_json(runtime.browser.panel_new_tab(optional_text(&params, "url").as_deref()).await),
        "browser.switchTab" => frame_json(runtime.browser.panel_switch_tab(&text(&params, "id")).await),
        "browser.closeTab" => match runtime.browser.close_tab(&text(&params, "id")).await {
            Ok(Some(frame)) => Ok(frame_value(&frame)),
            Ok(None) => Ok(json!({"running": false})),
            Err(err) => Err(err.to_string()),
        },
        "browser.stream" => {
            let on = params.get("on").and_then(Value::as_bool).unwrap_or(false);
            let sink = on.then(|| {
                let h = host.clone();
                let sink: serika_runtime::browser::ScreenSink = Arc::new(move |image: String, width: u32, height: u32| {
                    h.emit(&json!({"event": "browserImage", "image": image, "width": width, "height": height}));
                });
                sink
            });
            runtime.browser.set_stream(sink).await;
            Ok(json!({"streaming": on}))
        }
        // browser.mouse, browser.scroll and browser.key never get here: see browser_input.
        "browser.copy" => Ok(json!({"text": runtime.browser.selection().await.map_err(|err| err.to_string())?})),
        "browser.selectAll" => {
            runtime.browser.select_all().await.map_err(|err| err.to_string())?;
            Ok(json!({"ok": true}))
        }
        "browser.resize" => {
            let width = number(&params, "width").round().max(0.0) as u32;
            let height = number(&params, "height").round().max(0.0) as u32;
            // Device pixels per CSS pixel: the screen's pixel ratio times the panel's zoom.
            let scale = params.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
            match runtime.browser.resize(width, height, scale).await {
                Ok(Some(frame)) => Ok(frame_value(&frame)),
                Ok(None) => Ok(json!({"unchanged": true})),
                Err(err) => Err(err.to_string()),
            }
        }
        "browser.click" => frame_json(
            runtime
                .browser
                .click_at(number(&params, "x"), number(&params, "y"))
                .await,
        ),
        "browser.wheel" => frame_json(
            runtime
                .browser
                .wheel_at(number(&params, "x"), number(&params, "y"), number(&params, "dy"))
                .await,
        ),
        "browser.input" => frame_json(
            runtime
                .browser
                .input(
                    optional_text(&params, "key").as_deref(),
                    Some(raw(&params, "text").as_str()),
                )
                .await,
        ),
        "browser.close" => {
            runtime.browser.shutdown().await;
            Ok(json!({"closed": true}))
        }
        "terminal.open" => {
            let cwd = optional_text(&params, "cwd").map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| host.project());
            let (id, shell) = host
                .terminals
                .open(&cwd, terminal_sink(&host))
                .await
                .map_err(|err| err.to_string())?;
            Ok(json!({"id": id, "shell": shell, "cwd": plain(&cwd.display().to_string())}))
        }
        "terminal.run" => {
            host.terminals.run(&text(&params, "id"), &raw(&params, "command")).await.map_err(|err| err.to_string())?;
            Ok(json!({"ok": true}))
        }
        "terminal.interrupt" => {
            host.terminals.interrupt(&text(&params, "id"), terminal_sink(&host)).await.map_err(|err| err.to_string())?;
            Ok(json!({"ok": true}))
        }
        "terminal.close" => {
            host.terminals.close(&text(&params, "id")).await;
            Ok(json!({"ok": true}))
        }
        "mcp.list" => Ok(mcp_list(&host)),
        "mcp.connect" => {
            let name = text(&params, "name");
            let project = host.project();
            let entries = serika_runtime::mcp_hub::load_servers(&runtime.paths.data_dir, &project);
            runtime.mcp.restart(&entries, &name, &project).await;
            Ok(mcp_list(&host))
        }
        "mcp.toggle" => {
            let enabled = params.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            serika_runtime::mcp_hub::set_enabled(&runtime.paths.data_dir, &text(&params, "name"), enabled).map_err(|err| err.to_string())?;
            Ok(mcp_list(&host))
        }
        "mcp.save" => {
            let definition = params.get("definition").cloned().unwrap_or(Value::Null);
            let definition = match definition {
                Value::String(text) => serde_json::from_str(&text).map_err(|err| format!("not valid JSON: {err}"))?,
                other => other,
            };
            serika_runtime::mcp_hub::save_server(&runtime.paths.data_dir, &text(&params, "name"), &definition).map_err(|err| err.to_string())?;
            Ok(mcp_list(&host))
        }
        m if m.starts_with("connectors.") => connectors::handle(&host, m, &params).await,
        "mcp.remove" => {
            serika_runtime::mcp_hub::remove_server(&runtime.paths.data_dir, &text(&params, "name")).map_err(|err| err.to_string())?;
            Ok(mcp_list(&host))
        }
        "skills.list" => Ok(skills_list(&host)),
        "skills.toggle" => {
            let enabled = params.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            serika_runtime::skills::set_enabled(&runtime.paths.data_dir, &text(&params, "name"), enabled).map_err(|err| err.to_string())?;
            Ok(skills_list(&host))
        }
        "attachments.add" => {
            let sources: Vec<PathBuf> = params
                .get("paths")
                .and_then(|item| item.as_array())
                .map(|list| list.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect())
                .unwrap_or_default();
            let existing = parse_attachments(&params, "existing");
            let (staged, errors) = attachments::stage(&sources, &attachments_dir(&runtime), &existing);
            Ok(json!({
                "attachments": staged.iter().map(attachment_ui).collect::<Vec<_>>(),
                "errors": errors,
            }))
        }
        "update.check" => {
            let info = serika_runtime::updater::check_for_update()
                .await
                .map_err(|err| err.to_string())?;
            Ok(json!({
                "current": info.current_version,
                "latest": info.latest_version,
                "available": info.update_available,
                "url": info.release_url,
                "notes": info.notes,
            }))
        }
        other => Err(format!("unknown method {other}")),
    }
}

fn terminal_sink(host: &Arc<Host>) -> serika_runtime::terminal::Sink {
    use serika_runtime::terminal::TerminalEvent;
    let h = host.clone();
    Arc::new(move |event: TerminalEvent| {
        let value = match event {
            TerminalEvent::Output { id, text, error } => json!({"event": "terminal", "kind": "output", "id": id, "text": text, "error": error}),
            TerminalEvent::Done { id, code, cwd } => json!({"event": "terminal", "kind": "done", "id": id, "code": code, "cwd": plain(&cwd)}),
            TerminalEvent::Exited { id } => json!({"event": "terminal", "kind": "exit", "id": id}),
        };
        h.emit(&value);
    })
}

/// Every MCP server with where it is defined and how its connection is doing.
fn mcp_list(host: &Host) -> Value {
    let runtime = &host.runtime;
    let entries = serika_runtime::mcp_hub::load_servers(&runtime.paths.data_dir, &host.project());
    let statuses = runtime.mcp.statuses();
    let servers: Vec<Value> = entries
        .iter()
        .map(|entry| {
            let status = statuses.get(&entry.name).cloned().unwrap_or_default();
            // Imported servers cannot be edited here, so their keys and tokens never need to reach the UI.
            let mut definition = serika_runtime::mcp_hub::claude_json(&entry.transport);
            if !entry.editable {
                mask_secrets(&mut definition);
            }
            let (kind, target) = match &entry.transport {
                serika_runtime::mcp::Transport::Stdio { command, .. } => {
                    let args: Vec<String> = definition
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                        .unwrap_or_default();
                    ("stdio", format!("{command} {}", args.join(" ")).trim().to_string())
                }
                serika_runtime::mcp::Transport::Http { .. } => ("http", definition.get("url").and_then(Value::as_str).unwrap_or("").to_string()),
                serika_runtime::mcp::Transport::Sse { .. } => ("sse", definition.get("url").and_then(Value::as_str).unwrap_or("").to_string()),
            };
            let extra = connectors::describe(entry, &status);
            let mut row = json!({
                "name": entry.name, "source": entry.source, "enabled": entry.enabled, "editable": entry.editable,
                "transport": kind, "target": target,
                "definition": definition,
                "state": if status.state.is_empty() { "idle".to_string() } else { status.state },
                "error": status.error, "protocol": status.protocol, "era": status.era,
                "serverName": status.server_name, "tools": status.tools,
            });
            // Connector fields: sign-in, and each tool with its risk and switch.
            if let (Some(row), Value::Object(extra)) = (row.as_object_mut(), extra) {
                row.extend(extra);
            }
            row
        })
        .collect();
    let own = runtime.own_mcp.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|e| e.url.clone());
    json!({"servers": servers, "ownEndpoint": own, "latestVersion": serika_runtime::mcp::MODERN_VERSION,
           "catalog": serika_runtime::connectors::catalog()})
}

/// Hide env values, headers, header-like arguments and secret-looking query parameters.
fn mask_secrets(definition: &mut Value) {
    const HIDDEN: &str = "••••••";
    let secretish = |name: &str| {
        let name = name.to_ascii_lowercase();
        ["key", "token", "secret", "password", "authorization", "auth", "bearer", "cookie"].iter().any(|w| name.contains(w))
    };
    for field in ["env", "headers"] {
        if let Some(map) = definition.get_mut(field).and_then(Value::as_object_mut) {
            for value in map.values_mut() {
                *value = json!(HIDDEN);
            }
        }
    }
    if let Some(args) = definition.get_mut("args").and_then(Value::as_array_mut) {
        let mut after_header = false;
        for arg in args.iter_mut() {
            let Some(text) = arg.as_str().map(str::to_string) else { continue };
            let masked = if after_header {
                Some(match text.split_once(':') {
                    Some((name, _)) => format!("{name}: {HIDDEN}"),
                    None => HIDDEN.to_string(),
                })
            } else if let Some((name, _)) = text.split_once(['=', ':']).filter(|(name, _)| secretish(name) && !name.contains('/')) {
                Some(format!("{name}={HIDDEN}"))
            } else {
                None
            };
            after_header = matches!(text.as_str(), "--header" | "-H" | "--headers");
            if let Some(masked) = masked {
                *arg = json!(masked);
            }
        }
    }
    if let Some(url) = definition.get("url").and_then(Value::as_str).map(str::to_string) {
        if let Some((base, query)) = url.split_once('?') {
            let query: Vec<String> = query
                .split('&')
                .map(|pair| match pair.split_once('=') {
                    Some((name, _)) if secretish(name) => format!("{name}={HIDDEN}"),
                    _ => pair.to_string(),
                })
                .collect();
            definition["url"] = json!(format!("{base}?{}", query.join("&")));
        }
    }
}

/// Git accounts, each project's default (by project key), and the default for `project`.
fn git_accounts_json(host: &Host, project: Option<String>) -> Value {
    let book = serika_runtime::git::load_book(&host.runtime.paths.data_dir);
    let project = project.unwrap_or_else(|| host.project().display().to_string());
    let current = book.defaults.get(&canon_key(&project)).cloned().unwrap_or_default();
    json!({"accounts": book.accounts, "defaults": book.defaults, "projectDefault": current, "projectKey": canon_key(&project)})
}

fn skills_list(host: &Host) -> Value {
    let skills = serika_runtime::skills::discover(&host.project(), &host.runtime.paths.data_dir);
    json!({"skills": skills.iter().map(|s| json!({
        "name": s.name, "description": s.description, "source": s.source,
        "path": plain(&s.dir.display().to_string()), "enabled": s.enabled,
    })).collect::<Vec<_>>()})
}

fn attachments_dir(runtime: &Runtime) -> PathBuf {
    runtime.paths.data_dir.join("attachments")
}

fn file_url(path: &str) -> String {
    format!("file:///{}", plain(path).replace('\\', "/"))
}

fn attachment_ui(item: &Attachment) -> Value {
    json!({
        "name": item.name,
        "kind": item.kind.as_str(),
        "size": item.size,
        "path": item.path,
        "lang": item.lang,
        "fileUrl": file_url(&item.path),
    })
}

fn parse_attachments(params: &Value, key: &str) -> Vec<Attachment> {
    params
        .get(key)
        .and_then(|item| item.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|item| serde_json::from_value::<Attachment>(item.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Panel input that skips the request queue: mouse, wheel and keys, in arrival order.
fn browser_input(method: &str, params: &Value) -> Option<serika_runtime::browser::Input> {
    use serika_runtime::browser::Input;
    let n = |key: &str| number(params, key);
    let mask = |key: &str| number(params, key).max(0.0) as u32;
    match method {
        "browser.mouse" => Some(Input::Mouse {
            kind: text(params, "type"),
            x: n("x"),
            y: n("y"),
            button: text(params, "button"),
            buttons: mask("buttons"),
            clicks: mask("clicks"),
            modifiers: mask("modifiers"),
        }),
        "browser.scroll" => Some(Input::Wheel {
            x: n("x"),
            y: n("y"),
            dx: n("dx"),
            dy: n("dy"),
            modifiers: mask("modifiers"),
        }),
        "browser.key" => Some(Input::Key {
            key: text(params, "key"),
            text: raw(params, "text"),
            modifiers: mask("modifiers"),
        }),
        _ => None,
    }
}

/// Push browser changes to the panel as they happen: loading progress at once, and a fresh
/// address, title, history and tab list shortly after a page commits or a popup opens.
fn watch_browser(host: &Arc<Host>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let weak = Arc::downgrade(host);
    let queued = Arc::new(AtomicBool::new(false));
    let sink: serika_runtime::browser::ChangeSink = Arc::new(move |change: serika_runtime::browser::BrowserChange| {
        let Some(host) = weak.upgrade() else { return };
        if change.kind == "cursor" {
            host.emit(&json!({"event": "browserCursor", "tab": change.tab, "cursor": change.cursor}));
            return;
        }
        host.emit(&json!({"event": "browserLoad", "tab": change.tab, "kind": change.kind,
                          "loading": change.loading, "progress": change.progress}));
        let describes_page = matches!(change.kind.as_str(), "commit" | "url" | "info" | "stop" | "popup" | "closed");
        if !describes_page || queued.swap(true, Ordering::SeqCst) {
            return;
        }
        let queued = queued.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            queued.store(false, Ordering::SeqCst);
            return;
        };
        handle.spawn(async move {
            // Let a burst (commit, title, load) settle into one update.
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            queued.store(false, Ordering::SeqCst);
            if let Ok(Some(frame)) = host.runtime.browser.frame_meta().await {
                let mut value = frame_value(&frame);
                value["event"] = json!("browserState");
                host.emit(&value);
            }
        });
    });
    host.runtime.browser.set_change_sink(Some(sink));
}

fn frame_json(frame: serika_runtime::Result<Frame>) -> Result<Value, String> {
    let frame = frame.map_err(|err| err.to_string())?;
    Ok(frame_value(&frame))
}

fn frame_value(frame: &Frame) -> Value {
    json!({
        "url": frame.url,
        "title": frame.title,
        "image": frame.image,
        "width": frame.width,
        "height": frame.height,
        "canGoBack": frame.can_go_back,
        "canGoForward": frame.can_go_forward,
        "loading": frame.loading,
        "running": true,
        "activeTab": frame.active_tab,
        "tabs": frame.tabs.iter().map(|tab| json!({
            "id": tab.id,
            "title": tab.title,
            "url": tab.url,
            "active": tab.active,
            "favicon": tab.favicon,
            "loading": tab.loading,
        })).collect::<Vec<_>>(),
    })
}

fn number(params: &Value, key: &str) -> f64 {
    params.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0)
}

fn selected_model(config: &Config) -> String {
    config
        .model
        .clone()
        .filter(|model| {
            !model.is_empty() && !model.starts_with("local/") && !model.starts_with("cli/")
        })
        .unwrap_or_else(|| "openrouter/free".to_string())
}

fn project_name(runtime: &Runtime, path: &Path) -> String {
    if runtime.paths.scratch_dir() == path {
        return "Scratch".to_string();
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.display().to_string())
}

fn settings(host: &Host) -> Value {
    let paths = &host.runtime.paths;
    let config = Config::load_or_create(paths).unwrap_or_else(|_| host.runtime.config.clone());
    let project = host.project();
    let browser = host
        .runtime
        .browser
        .detected_binary()
        .map(|p| p.display().to_string());
    json!({
        "locale": config.locale,
        "theme": config.theme,
        "model": selected_model(&config),
        "project": plain(&project.display().to_string()),
        "projectName": project_name(&host.runtime, &project),
        "version": serika_runtime::client::VERSION,
        "permission": config.permission.as_str(),
        "commandTimeout": config.command_timeout_secs,
        "maxToolRounds": config.max_tool_rounds,
        "retentionDays": config.session_retention_days,
        "stream": config.stream,
        "claudePath": config.claude_path.clone().unwrap_or_default(),
        "claudeConfigDir": config.claude_config_dir.clone().unwrap_or_default(),
        "codexPath": config.codex_path.clone().unwrap_or_default(),
        "codexHome": config.codex_home.clone().unwrap_or_default(),
        "claudeEffort": config.claude_effort.clone().unwrap_or_default(),
        "codexEffort": config.codex_effort.clone().unwrap_or_default(),
        "antigravityPath": config.antigravity_path.clone().unwrap_or_default(),
        "antigravityEffort": config.antigravity_effort.clone().unwrap_or_default(),
        "browserPath": config.browser_path.clone().unwrap_or_default(),
        "browserEnabled": config.browser_enabled,
        "browserHome": config.browser_home,
        "browserDetected": browser,
        "browserProfile": host.runtime.browser.profile_path().display().to_string(),
        "configFile": paths.config_file.display().to_string(),
        "dataDir": paths.data_dir.display().to_string(),
        "logsDir": paths.logs_dir.display().to_string(),
        "database": paths.database.display().to_string(),
    })
}

fn set_setting(host: &Host, key: &str, value: &str) -> Result<(), String> {
    const ALLOWED: &[&str] = &[
        "locale",
        "theme",
        "model",
        "permission",
        "command_timeout_secs",
        "max_tool_rounds",
        "session_retention_days",
        "stream",
        "claude_path",
        "claude_config_dir",
        "codex_path",
        "codex_home",
        "claude_effort",
        "codex_effort",
        "antigravity_path",
        "antigravity_effort",
        "browser_path",
        "browser_enabled",
        "browser_home",
    ];
    if !ALLOWED.contains(&key) {
        return Err(format!("setting {key} cannot be changed here"));
    }
    let mut config = Config::load_or_create(&host.runtime.paths).map_err(|err| err.to_string())?;
    config.set_field(key, value).map_err(|err| err.to_string())?;
    config
        .save(&host.runtime.paths.config_file)
        .map_err(|err| err.to_string())?;
    // A browser picked in Settings is used the next time the browser starts, without a restart.
    if key == "browser_path" {
        host.runtime.browser.set_binary(config.browser_path.clone());
    }
    Ok(())
}

fn ui_file(data_dir: &Path) -> PathBuf {
    data_dir.join("ui.json")
}

/// Appearance and behavior preferences that only the interface uses.
fn ui_prefs(data_dir: &Path) -> Value {
    std::fs::read_to_string(ui_file(data_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|value| value.is_object())
        .unwrap_or_else(|| json!({}))
}

fn set_ui_pref(data_dir: &Path, key: &str, value: Option<&Value>) -> Result<(), String> {
    if key.is_empty() || key.len() > 48 {
        return Err("invalid preference name".into());
    }
    // Requests run concurrently; without this two quick writes read the same file and one is lost.
    static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut prefs = ui_prefs(data_dir);
    let map = prefs.as_object_mut().ok_or("preferences are corrupt")?;
    match value {
        Some(Value::Null) | None => {
            map.remove(key);
        }
        Some(value @ (Value::String(_) | Value::Number(_) | Value::Bool(_))) => {
            if map.len() >= 80 && !map.contains_key(key) {
                return Err("too many preferences".into());
            }
            map.insert(key.to_string(), value.clone());
        }
        Some(_) => return Err("preferences hold text, numbers, and switches".into()),
    }
    std::fs::create_dir_all(data_dir).map_err(|err| err.to_string())?;
    std::fs::write(
        ui_file(data_dir),
        serde_json::to_string_pretty(&prefs).map_err(|err| err.to_string())?,
    )
    .map_err(|err| err.to_string())
}

fn dictionary(locale: &str) -> Value {
    let locale = Locale::parse(locale);
    let mut strings = Map::new();
    for key in Key::ALL {
        strings.insert(key.id(), Value::String(i18n::t(locale, *key).to_string()));
    }
    let locales: Vec<Value> = Locale::ALL
        .iter()
        .map(|item| json!({"code": item.code(), "name": item.native_name()}))
        .collect();
    json!({"locale": locale.code(), "strings": strings, "locales": locales})
}

fn permission_mode(host: &Host, params: &Value) -> PermissionMode {
    optional_text(params, "permission")
        .and_then(|value| PermissionMode::parse(&value))
        .unwrap_or(host.runtime.config.permission)
}

fn spawn_chat(host: Arc<Host>, params: &Value) -> Result<String, String> {
    let mut prompt = text(params, "prompt");
    let files = parse_attachments(params, "attachments");
    attachments::verify(&files, &attachments_dir(&host.runtime)).map_err(|err| err.to_string())?;
    if prompt.is_empty() {
        if files.is_empty() {
            return Err("the message is empty".into());
        }
        prompt = "Please take a look at the attached file(s).".to_string();
    }
    let model = optional_text(params, "model");
    let session_id = optional_text(params, "sessionId");
    let plan = text(params, "mode") == "plan";
    let yes = params.get("yes").and_then(|item| item.as_bool()).unwrap_or(false);
    // Serika Pilot, turned on for this chat in the message box.
    let computer = params.get("computer").and_then(|item| item.as_bool()).unwrap_or(false);
    // The serika.dev character the agent plays: absent keeps the chat's, null or {} drops it.
    let persona = params.get("persona").map(serika_runtime::persona::Persona::from_value);
    let typed = prompt.clone();
    let prompt = if plan {
        format!(
            "[PLAN MODE] Inspect the relevant files and produce a clear, step-by-step engineering plan before making edits:\n\n{prompt}"
        )
    } else {
        prompt
    };

    // Each chat runs on its own, so several can run at once (in different projects too);
    // every event carries the run id so the app knows which chat it belongs to.
    let run_id = optional_text(params, "runId").unwrap_or_else(serika_runtime::sessions::new_id);
    host.remote.note_prompt(&run_id, session_id.as_deref(), &typed);
    let project = optional_text(params, "project")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| host.project());
    let cancel = CancellationToken::new();
    host.runs.lock().unwrap_or_else(|e| e.into_inner()).insert(
        run_id.clone(),
        Run { cancel: cancel.clone(), session_id: session_id.clone(), project: project.clone(), approvals: Vec::new(), waiting: false },
    );
    host.emit(&json!({"event": "runs", "runs": runs_json(&host)["runs"]}));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let forward = host.clone();
    let forward_id = run_id.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            let Some(mut value) = event_json(event) else { continue };
            value["runId"] = json!(forward_id);
            let kind = value.get("event").and_then(Value::as_str).unwrap_or("").to_string();
            let mut changed = false;
            if let Some(run) = forward.runs.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&forward_id) {
                match kind.as_str() {
                    "started" => {
                        run.session_id = value.get("sessionId").and_then(Value::as_str).map(str::to_string);
                        changed = true;
                    }
                    "approval" => {
                        if let Some(id) = value.get("id").and_then(Value::as_str) {
                            run.approvals.push(id.to_string());
                        }
                        run.waiting = true;
                        changed = true;
                    }
                    "tool" | "chunk" if run.waiting => {
                        run.waiting = false;
                        changed = true;
                    }
                    _ => {}
                }
                if let Some(id) = &run.session_id {
                    value["sessionId"] = json!(id);
                }
            }
            forward.emit(&value);
            if changed {
                forward.emit(&json!({"event": "runs", "runs": runs_json(&forward)["runs"]}));
            }
        }
    });

    let permission = if plan {
        PermissionMode::ReadOnly
    } else {
        permission_mode(&host, params)
    };
    let request = TaskRequest {
        project,
        prompt,
        session_id,
        model,
        permission: Some(permission),
        yes,
        events: tx,
        cancel,
        attachments: files,
        computer,
        persona,
    };
    let result_id = run_id.clone();
    tokio::spawn(async move {
        let outcome = host.runtime.run_task(request).await;
        // Every chunk the agent sent must reach the app before the result line. Otherwise the
        // app closes the bubble first and the last words of the reply arrive for a run it has
        // already forgotten. The task's sender is gone now; a helper that still holds a clone
        // gets a moment, not forever.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), forwarder).await;
        let run = host.runs.lock().unwrap_or_else(|e| e.into_inner()).remove(&run_id);
        let session = run.and_then(|r| r.session_id);
        match outcome {
            Ok(done) => host.emit(&json!({
                "event": "completed",
                "runId": run_id,
                "sessionId": done.session_id,
                "summary": done.summary,
                "finished": done.finished,
            })),
            Err(serika_runtime::Error::Cancelled) => {
                host.emit(&json!({"event": "cancelled", "runId": run_id, "sessionId": session}))
            }
            Err(err) => host.emit(&json!({"event": "failed", "runId": run_id, "sessionId": session, "message": err.to_string()})),
        }
        host.emit(&json!({"event": "runs", "runs": runs_json(&host)["runs"]}));
    });
    Ok(result_id)
}

/// Serika Pilot's state and what this computer allows (permissions, Wayland, displays).
fn pilot_status(runtime: &Runtime) -> Value {
    let mut state = runtime.computer.snapshot();
    state["platform"] = serika_runtime::computer::platform_report();
    state
}

/// Chats running now: which session, which project, and whether one waits for an approval.
fn runs_json(host: &Host) -> Value {
    let runs = host.runs.lock().unwrap_or_else(|e| e.into_inner());
    let list: Vec<Value> = runs
        .iter()
        .map(|(id, run)| {
            json!({
                "runId": id, "sessionId": run.session_id,
                "project": plain(&run.project.display().to_string()), "waiting": run.waiting,
            })
        })
        .collect();
    json!({"runs": list})
}

fn event_json(event: AgentEvent) -> Option<Value> {
    let value = match event {
        AgentEvent::Started { session_id } => json!({"event": "started", "sessionId": session_id}),
        AgentEvent::Status(text) => json!({"event": "status", "text": text}),
        AgentEvent::MessageChunk { text } => json!({"event": "chunk", "text": text}),
        AgentEvent::ReasoningChunk { text } => json!({"event": "reasoning", "text": text}),
        AgentEvent::RoundReset => json!({"event": "reset"}),
        AgentEvent::ToolRequested { id, name, arguments } => json!({
            "event": "tool", "phase": "requested", "id": id, "name": name, "arguments": arguments
        }),
        AgentEvent::ToolStarted { id, name } => {
            json!({"event": "tool", "phase": "start", "id": id, "name": name})
        }
        AgentEvent::ToolOutput { id, stream } => {
            json!({"event": "toolOutput", "id": id, "text": stream})
        }
        AgentEvent::ToolFinished { id, name, ok, summary } => json!({
            "event": "tool", "phase": "done", "id": id, "name": name, "ok": ok, "summary": summary
        }),
        AgentEvent::ApprovalRequired { id, title, detail, destructive } => json!({
            "event": "approval", "id": id, "title": title, "detail": detail, "destructive": destructive
        }),
        AgentEvent::FileChanged(diff) => {
            json!({"event": "diff", "path": diff.path, "diff": diff.diff})
        }
        AgentEvent::Browser { frame } => {
            let mut value = frame_value(&frame);
            value["event"] = json!("browser");
            value["agent"] = json!(true);
            value
        }
        AgentEvent::Handoff { from, to, messages } => json!({
            "event": "handoff", "from": from, "to": to, "messages": messages
        }),
        AgentEvent::Subagent { id, name, task, model, status, activity, tools, summary } => json!({
            "event": "subagent", "id": id, "name": name, "task": task, "model": model,
            "status": status, "activity": activity, "tools": tools, "summary": summary
        }),
        AgentEvent::ProviderUsage { provider, usage } => json!({
            "event": "providerUsage", "provider": provider,
            "usage": serde_json::to_value(usage).unwrap_or(Value::Null)
        }),
        AgentEvent::UsageUpdated(usage) => json!({"event": "usage", "summary": usage.summary_line()}),
        // The task result line carries completion, failure, and cancellation exactly once.
        AgentEvent::MessageCompleted { .. }
        | AgentEvent::Completed { .. }
        | AgentEvent::Failed { .. }
        | AgentEvent::Cancelled => return None,
    };
    Some(value)
}

async fn login_result(
    runtime: &Runtime,
    outcome: serika_runtime::LoginOutcome,
) -> Result<Value, String> {
    match outcome {
        serika_runtime::LoginOutcome::SignedIn(_) => account(runtime).await,
        serika_runtime::LoginOutcome::NeedsSecondFactor { message } => {
            Ok(json!({"needsSecondFactor": true, "message": message}))
        }
    }
}

/// Share of the window that is used. The exact ratio wins over the API's own percent, which
/// is rounded to a whole number and shows 0 for anything under half a percent.
fn percent(window: Option<&UsageWindow>) -> f64 {
    let Some(window) = window else { return 0.0 };
    match (window.used, window.limit) {
        (Some(used), Some(limit)) if limit > 0 => used as f64 / limit as f64 * 100.0,
        _ => window.percent.unwrap_or(0.0),
    }
    .clamp(0.0, 100.0)
}

async fn account(runtime: &Runtime) -> Result<Value, String> {
    let Some(session) = runtime.signed_in().map_err(|err| err.to_string())? else {
        return Ok(json!({"signedIn": false}));
    };
    // The profile request can fail right after start-up. Retry once, then fall back to the last
    // picture we saw, so the avatar never vanishes because of one bad request.
    let mut profile = runtime.account().await.ok();
    if profile.is_none() {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        profile = runtime.account().await.ok();
    }
    let cache_path = runtime.paths.data_dir.join("account-cache.json");
    let cached: Value = std::fs::read_to_string(&cache_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .filter(|value: &Value| {
            value.get("username").and_then(|u| u.as_str()) == Some(session.username.as_str())
        })
        .unwrap_or(Value::Null);
    let live_avatar = profile
        .as_ref()
        .and_then(|item| item.avatar.clone())
        .and_then(|url| serika_runtime::model::absolute_avatar_url(&url));
    let avatar = live_avatar
        .clone()
        .or_else(|| cached.get("avatar").and_then(|a| a.as_str()).map(str::to_string));
    if let Some(profile) = &profile {
        let _ = std::fs::write(
            &cache_path,
            json!({
                "username": session.username,
                "avatar": live_avatar,
                "displayName": profile.display_name,
            })
            .to_string(),
        );
    }
    let usage = runtime.usage().await.ok();
    let plan_block = usage.as_ref().and_then(|item| item.plan.as_ref());
    let is_premium = profile
        .as_ref()
        .map(|item| item.is_premium)
        .unwrap_or(session.is_premium)
        || plan_block.and_then(|plan| plan.is_premium).unwrap_or(false);
    let plan = plan_block
        .and_then(|plan| plan.tier.as_ref())
        .and_then(|tier| tier.name.clone())
        .filter(|name| !name.trim().is_empty())
        .or_else(|| profile.as_ref().and_then(|item| item.subscription_plan.clone()))
        .unwrap_or_else(|| {
            if is_premium {
                "Serika+".to_string()
            } else {
                String::new()
            }
        });
    let session_window = plan_block.and_then(|plan| plan.session.as_ref());
    let weekly_window = plan_block.and_then(|plan| plan.weekly.as_ref());
    Ok(json!({
        "signedIn": true,
        "username": profile.as_ref().map(|item| item.username.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| session.username.clone()),
        "email": profile.as_ref().map(|item| item.email.clone()).unwrap_or_else(|| session.email.clone()),
        "displayName": profile.as_ref().and_then(|item| item.display_name.clone()),
        "avatar": avatar,
        "isPremium": is_premium,
        "plan": plan,
        "periodEnd": profile.as_ref().and_then(|item| item.subscription_period_end.clone()),
        "sessionPercent": percent(session_window),
        "sessionUsed": session_window.and_then(|item| item.used),
        "sessionLimit": session_window.and_then(|item| item.limit),
        "weeklyUsed": weekly_window.and_then(|item| item.used),
        "weeklyLimit": weekly_window.and_then(|item| item.limit),
        "sessionResetsAt": session_window.and_then(|item| item.resets_at.clone()),
        "weeklyPercent": percent(weekly_window),
        "weeklyResetsAt": weekly_window.and_then(|item| item.resets_at.clone()),
        "usage": usage.as_ref().map(|item| item.summary_line()).unwrap_or_default(),
    }))
}

fn providers_json(statuses: &[ProviderStatus]) -> Value {
    Value::Array(
        statuses
            .iter()
            .map(|status| serde_json::to_value(status).unwrap_or(Value::Null))
            .collect(),
    )
}

async fn models(host: &Host) -> Result<Value, String> {
    let runtime = &host.runtime;
    let catalog = runtime.models().await.map_err(|err| err.to_string())?;
    let config = Config::load_or_create(&runtime.paths).unwrap_or_else(|_| runtime.config.clone());
    let cached = host.providers.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let statuses = match cached {
        Some(list) => list,
        None => {
            let list = runtime.provider_statuses(false).await;
            *host.providers.lock().unwrap_or_else(|e| e.into_inner()) = Some(list.clone());
            list
        }
    };
    Ok(json!({
        "selected": selected_model(&config),
        "free": catalog.free,
        "premium": catalog.premium,
        "providers": providers_json(&statuses),
    }))
}

fn projects(host: &Host) -> Value {
    let runtime = &host.runtime;
    let current = host.project();
    let current_key = canon_key(&current.display().to_string());
    let scratch_key = canon_key(&runtime.paths.scratch_dir().display().to_string());
    let all = runtime.sessions.list(None).unwrap_or_default();

    // Merge every spelling of the same folder into one row.
    struct Row {
        path: String,
        last: i64,
        count: usize,
    }
    let mut order: Vec<String> = Vec::new();
    let mut rows: std::collections::HashMap<String, Row> = std::collections::HashMap::new();
    let mut add = |path: &str, last: i64| {
        let key = canon_key(path);
        let shown = resolve_folder(path);
        let entry = rows.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            Row { path: shown, last: 0, count: 0 }
        });
        entry.last = entry.last.max(last);
    };
    for (path, last) in runtime.sessions.projects().unwrap_or_default() {
        add(&path, last);
    }
    add(&current.display().to_string(), 0);
    for session in &all {
        let key = canon_key(&session.project_path);
        if let Some(row) = rows.get_mut(&key) {
            row.count += 1;
        }
    }
    // Pins and display names, matched to whichever spelling of the folder they were saved under.
    let mut meta: std::collections::HashMap<String, (Option<i64>, Option<String>)> = std::collections::HashMap::new();
    for (path, pinned, alias) in runtime.sessions.project_meta().unwrap_or_default() {
        let entry = meta.entry(canon_key(&path)).or_insert((None, None));
        entry.0 = entry.0.or(pinned);
        entry.1 = entry.1.clone().or(alias);
    }
    // Places you dragged folders to, by whichever spelling they were saved under.
    let mut ranks: HashMap<String, i64> = HashMap::new();
    for (path, rank) in runtime.sessions.project_orders().unwrap_or_default() {
        let entry = ranks.entry(canon_key(&path)).or_insert(rank);
        *entry = (*entry).min(rank);
    }
    let mut list: Vec<(&String, &Row)> = order.iter().filter_map(|k| rows.get(k).map(|r| (k, r))).collect();
    list.sort_by(|a, b| {
        let rank_of = |key: &String, row: &Row| (meta.get(key).and_then(|m| m.0), ranks.get(key).copied(), row.last);
        folder_order(rank_of(a.0, a.1), rank_of(b.0, b.1))
    });
    let present = folders_present(list.iter().map(|(_, row)| row.path.clone()).collect());
    let out: Vec<Value> = list
        .into_iter()
        .map(|(key, row)| {
            let buf = PathBuf::from(&row.path);
            json!({
                "key": key,
                "path": row.path,
                "name": meta.get(key).and_then(|m| m.1.clone()).unwrap_or_else(|| project_name(runtime, &buf)),
                "folderName": project_name(runtime, &buf),
                "alias": meta.get(key).and_then(|m| m.1.clone()),
                "pinned": meta.get(key).and_then(|m| m.0).is_some(),
                "pinnedAt": meta.get(key).and_then(|m| m.0),
                // Its place when you arranged the folders by hand; null if never placed.
                "order": ranks.get(key),
                "exists": present.contains(&row.path),
                "lastUsed": row.last,
                "sessionCount": row.count,
                "current": *key == current_key,
                // The scratch folder is where chats without a project go; it cannot leave the list.
                "scratch": *key == scratch_key,
            })
        })
        .collect();
    json!({"projects": out})
}

/// Sidebar order of two folders, each given as (pinned at, rank, last used). Pinned folders
/// come first. In each group a folder you never placed by hand comes first (a new folder shows
/// on top; pinned ones in the order they were pinned, the rest most recently used first), then
/// the folders you placed, by rank.
fn folder_order(a: (Option<i64>, Option<i64>, i64), b: (Option<i64>, Option<i64>, i64)) -> std::cmp::Ordering {
    let (pinned_a, rank_a, last_a) = a;
    let (pinned_b, rank_b, last_b) = b;
    pinned_b
        .is_some()
        .cmp(&pinned_a.is_some())
        .then(rank_a.is_some().cmp(&rank_b.is_some()))
        .then(rank_a.cmp(&rank_b))
        .then(pinned_a.cmp(&pinned_b))
        .then(last_b.cmp(&last_a))
}

/// Every stored spelling of each folder (projects list and chats), by `canon_key`.
fn spellings_by_key(runtime: &Runtime) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let stored = runtime.sessions.projects().unwrap_or_default().into_iter().map(|(p, _)| p);
    let chats = runtime.sessions.list(None).unwrap_or_default().into_iter().map(|s| s.project_path);
    for path in stored.chain(chats) {
        let spellings = out.entry(canon_key(&path)).or_default();
        if !spellings.contains(&path) {
            spellings.push(path);
        }
    }
    out
}

#[cfg(test)]
mod folder_order_tests {
    use super::*;

    fn sorted(mut folders: Vec<(&'static str, Option<i64>, Option<i64>, i64)>) -> Vec<&'static str> {
        folders.sort_by(|a, b| folder_order((a.1, a.2, a.3), (b.1, b.2, b.3)));
        folders.into_iter().map(|f| f.0).collect()
    }

    #[test]
    fn without_a_hand_made_order_pinned_come_first_then_most_recent() {
        let order = sorted(vec![
            ("old", None, None, 10),
            ("pinned-late", Some(200), None, 1),
            ("new", None, None, 99),
            ("pinned-early", Some(100), None, 5),
        ]);
        assert_eq!(order, vec!["pinned-early", "pinned-late", "new", "old"]);
    }

    #[test]
    fn placed_folders_follow_their_rank_within_their_group() {
        let order = sorted(vec![
            ("c", None, Some(3), 999),
            ("a", None, Some(1), 1),
            ("p2", Some(10), Some(2), 0),
            ("b", None, Some(2), 50),
            ("p1", Some(20), Some(1), 0),
        ]);
        assert_eq!(order, vec!["p1", "p2", "a", "b", "c"], "pinned stay a group on top; rank beats recency");
    }

    #[test]
    fn a_new_folder_shows_on_top_of_the_unpinned_group() {
        let order = sorted(vec![
            ("a", None, Some(1), 1),
            ("pinned", Some(5), Some(1), 1),
            ("brand-new", None, None, 0),
            ("b", None, Some(2), 1),
        ]);
        assert_eq!(order, vec!["pinned", "brand-new", "a", "b"]);
    }

    #[test]
    fn spellings_of_one_folder_share_a_key() {
        // canon_key is what merges `C:\Code\App\`, `c:/code/app` and friends into one row; the
        // order and pin of whichever spelling was saved apply to that row.
        if cfg!(windows) {
            assert_eq!(canon_key(r"C:\Code\App\"), canon_key("c:/code/app"));
            assert_eq!(canon_key(r"\\?\C:\Code\App"), canon_key(r"C:\Code\App"));
        } else {
            assert_eq!(canon_key("/code/app/"), canon_key("/code/app"));
        }
    }
}
/// Clones in progress, by the id the app gave them, so they can be cancelled.
fn clone_jobs() -> &'static Mutex<HashMap<String, CancellationToken>> {
    static JOBS: std::sync::OnceLock<Mutex<HashMap<String, CancellationToken>>> = std::sync::OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Suggested folders for the project picker. Blocking: it reads the disk.
fn picker_suggestions(known: Vec<PathBuf>, current: PathBuf, scratch: PathBuf, refresh: bool) -> Value {
    use serika_runtime::discover;
    let home = discover::home();
    let scratch_key = canon_key(&scratch.display().to_string());
    let mut mine: Vec<PathBuf> = known;
    mine.push(current.clone());
    mine.retain(|p| canon_key(&p.display().to_string()) != scratch_key);
    let defaults = home.as_deref().map(discover::default_roots).unwrap_or_default();
    let mut roots = defaults.clone();
    for parent in discover::parents_of(&mine, home.as_deref()) {
        if !roots.iter().any(|r| discover::key_of(r) == discover::key_of(&parent)) {
            roots.push(parent);
        }
    }
    let mut excluded = mine.clone();
    excluded.push(scratch);
    let repos = discover::suggest(&roots, &excluded, refresh, discover::ScanLimits::default());
    // Local folders only: asking a share that is down could hold this up for half a minute.
    let mut branches = Map::new();
    for path in &mine {
        let text = path.display().to_string();
        if text.starts_with("\\\\") || text.starts_with("//") {
            continue;
        }
        if let Some(branch) = discover::head_branch(path) {
            branches.insert(canon_key(&text), json!(branch));
        }
    }
    let current_parent = current
        .parent()
        .filter(|p| canon_key(&current.display().to_string()) != scratch_key && p.parent().is_some())
        .map(Path::to_path_buf);
    let default_parent = defaults
        .first()
        .cloned()
        .or(current_parent)
        .or_else(|| home.clone())
        .map(|p| plain(&p.display().to_string()))
        .unwrap_or_default();
    json!({
        "repos": repos.into_iter().map(|r| json!({
            "path": plain(&r.path), "name": r.name, "branch": r.branch, "modified": r.modified,
        })).collect::<Vec<_>>(),
        "branches": branches,
        "roots": roots.iter().map(|r| plain(&r.display().to_string())).collect::<Vec<_>>(),
        "defaultParent": default_parent,
        "home": home.map(|h| plain(&h.display().to_string())).unwrap_or_default(),
    })
}

/// Which of these folders are there. Each is looked at on its own thread with a shared deadline,
/// so a network share or mapped drive that does not answer (which can take half a minute to
/// fail) counts as not found instead of holding up the list.
fn folders_present(paths: Vec<String>) -> std::collections::HashSet<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let waiting = paths.len();
    for path in paths {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let found = Path::new(&path).is_dir();
            let _ = tx.send((path, found));
        });
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    let mut out = std::collections::HashSet::new();
    for _ in 0..waiting {
        match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok((path, true)) => {
                out.insert(path);
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    out
}

/// Every way this folder is written down in the list and in chats (it may be more than one).
fn spellings_of(runtime: &Runtime, wanted: &str) -> Vec<String> {
    let key = canon_key(wanted);
    let mut spellings: Vec<String> = runtime
        .sessions
        .projects()
        .unwrap_or_default()
        .into_iter()
        .map(|(p, _)| p)
        .chain(runtime.sessions.list(None).unwrap_or_default().into_iter().map(|s| s.project_path))
        .filter(|p| canon_key(p) == key)
        .collect();
    spellings.push(wanted.to_string());
    spellings.sort();
    spellings.dedup();
    spellings
}

/// Windows can hand back `\\?\C:\...` or `\\?\UNC\server\share`. Show and compare the plain form.
fn plain(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

/// Resolve a folder to one stable spelling. Network paths are only normalized as text: asking
/// the file system about an unreachable share can block for many seconds.
fn resolve_folder(path: &str) -> String {
    static CACHE: std::sync::OnceLock<Mutex<std::collections::HashMap<String, String>>> = std::sync::OnceLock::new();
    let shown = plain(path);
    let normalized = shown.replace('/', "\\");
    let is_network = normalized.starts_with("\\\\");
    if is_network {
        return normalized;
    }
    let cache = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    if let Some(found) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&shown) {
        return found.clone();
    }
    let resolved = std::fs::canonicalize(&shown)
        .map(|found| plain(&found.display().to_string()))
        .unwrap_or(shown.clone());
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(shown, resolved.clone());
    resolved
}

/// One key per folder, whatever way it was written down.
fn canon_key(path: &str) -> String {
    let resolved = resolve_folder(path);
    if cfg!(windows) {
        resolved
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    } else {
        resolved.trim_end_matches('/').to_string()
    }
}

fn sessions(host: &Host) -> Result<Value, String> {
    let list = host
        .runtime
        .sessions
        .list(None)
        .map_err(|err| err.to_string())?;
    let rows: Vec<Value> = list
        .into_iter()
        .map(|item| {
            json!({
                "id": item.id,
                "title": item.title,
                "model": item.model_id,
                "updatedAt": item.updated_at,
                "createdAt": item.created_at,
                "project": plain(&item.project_path),
                "key": canon_key(&item.project_path),
                "settledAt": item.settled_at,
                "pinnedAt": item.pinned_at,
                "snoozedUntil": item.snoozed_until,
                "seenAt": item.seen_at,
                "shared": host.remote.is_shared(&item.id),
            })
        })
        .collect();
    Ok(json!({"sessions": rows, "current": plain(&host.project().display().to_string()), "now": unix_now()}))
}

/// Opening a chat from another folder switches to that folder, so the next message
/// runs where the chat belongs.
fn open_session(host: &Host, id: &str) -> Result<Value, String> {
    let runtime = &host.runtime;
    let summary = runtime
        .sessions
        .get(id)
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "that chat no longer exists".to_string())?;
    // A chat whose folder is gone still opens so it can be read; new messages need the folder.
    let folder = PathBuf::from(&summary.project_path);
    let folder_missing = !folder.is_dir();
    if !folder_missing {
        host.set_project(folder);
    }
    let _ = runtime.sessions.mark_seen(id);
    let messages = runtime.sessions.messages(id).map_err(|err| err.to_string())?;
    let tools = runtime.sessions.tool_runs(id).unwrap_or_default();
    let diffs = runtime.sessions.changes(id).unwrap_or_default();
    Ok(json!({
        "id": id,
        "model": summary.model_id,
        "persona": runtime.sessions.persona(id).ok().flatten().and_then(|p| serde_json::to_value(p).ok()),
        "project": summary.project_path,
        "folderMissing": folder_missing,
        "settings": settings(host),
        "turns": build_turns(&messages, &tools),
        "diffs": diffs
            .into_iter()
            .map(|(path, diff)| json!({"path": path, "diff": diff}))
            .collect::<Vec<_>>(),
    }))
}

/// Tool results are stored as user messages and one reply can span several model
/// rounds. The desktop shows the chat the way the user lived it: their prompts and
/// one assistant turn per prompt, with the tools that ran during that turn.
fn build_turns(messages: &[StoredMessage], tools: &[ToolRun]) -> Vec<Value> {
    let mut turns: Vec<Value> = Vec::new();
    let mut last_model: Option<String> = None;
    // Per assistant turn: how long the visible reply was after each model message.
    // A tool call sits at that length, which is where it ran.
    let mut marks: Vec<Vec<(i64, i64)>> = Vec::new();
    for message in messages {
        if serika_runtime::sessions::is_tool_result(&message.role, &message.content) {
            continue;
        }
        if message.role == "assistant" {
            let (visible, _) = serika_runtime::protocol::extract_tool_calls(&message.content);
            let reasoning = message.reasoning.clone().unwrap_or_default();
            if let Some(last) = turns
                .last_mut()
                .filter(|turn| turn.get("role").and_then(|r| r.as_str()) == Some("assistant"))
            {
                join_field(last, "content", visible.trim());
                join_field(last, "reasoning", reasoning.trim());
                if let Some(slot) = marks.last_mut() {
                    slot.push((message.created_at, content_units(last)));
                }
                continue;
            }
            // A reply from a different model than the previous one marks a switch.
            if let Some(model) = message.model.clone().filter(|m| !m.is_empty()) {
                if let Some(previous) = last_model.as_ref().filter(|p| **p != model) {
                    // Between your message and the reply, as it appeared live.
                    turns.push(json!({"role": "switch", "from": previous, "to": model, "content": ""}));
                }
                last_model = Some(model);
            }
            turns.push(json!({
                "role": "assistant",
                "content": visible.trim(),
                "reasoning": reasoning.trim(),
                "createdAt": message.created_at,
                "model": message.model.clone().unwrap_or_default(),
                "tools": [],
            }));
            marks.push(vec![(message.created_at, utf16_len(visible.trim()))]);
        } else {
            let files = attachments::parse_json(message.attachments.as_deref());
            turns.push(json!({
                "role": message.role,
                "content": message.content,
                "createdAt": message.created_at,
                "attachments": files.iter().map(attachment_ui).collect::<Vec<_>>(),
            }));
        }
    }
    for tool in tools {
        let owner_at = turns.iter().rposition(|turn| {
            turn.get("role").and_then(|r| r.as_str()) == Some("assistant")
                && turn.get("createdAt").and_then(|t| t.as_i64()).unwrap_or(0) <= tool.created_at
        });
        let Some(pos) = owner_at else {
            continue;
        };
        let assistant_index = turns
            .iter()
            .take(pos + 1)
            .filter(|turn| turn.get("role").and_then(|r| r.as_str()) == Some("assistant"))
            .count()
            .saturating_sub(1);
        let at = marks
            .get(assistant_index)
            .and_then(|slot| {
                slot.iter()
                    .rev()
                    .find(|(created, _)| *created <= tool.created_at)
                    .map(|(_, units)| *units)
            })
            .unwrap_or(0);
        if let Some(list) = turns[pos].get_mut("tools").and_then(|t| t.as_array_mut()) {
            list.push(json!({
                "name": tool.name,
                "state": if tool.ok { "ok" } else { "failed" },
                "summary": tool_detail(&tool.arguments),
                "result": first_line(&tool.output),
                "output": clip(&tool.output, 6000),
                "at": at,
            }));
        }
    }
    turns
}

/// UTF-16 code units, matching `QString::size` so a tool lands on the same character the desktop counted.
fn utf16_len(text: &str) -> i64 {
    i64::try_from(text.encode_utf16().count()).unwrap_or(i64::MAX)
}

fn content_units(turn: &Value) -> i64 {
    turn.get("content")
        .and_then(|value| value.as_str())
        .map(utf16_len)
        .unwrap_or(0)
}

fn join_field(turn: &mut Value, field: &str, addition: &str) {
    if addition.is_empty() {
        return;
    }
    let current = turn.get(field).and_then(|v| v.as_str()).unwrap_or("").to_string();
    if current.is_empty() {
        turn[field] = Value::String(addition.to_string());
    } else if !current.contains(addition) {
        turn[field] = Value::String(format!("{current}\n\n{addition}"));
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect::<String>() + "…"
}

fn first_line(text: &str) -> String {
    clip(text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim(), 160)
}

/// The path, command, or query a tool call was about.
fn tool_detail(arguments: &str) -> String {
    let value: Value = serde_json::from_str(arguments).unwrap_or(Value::Null);
    for key in [
        "path", "file_path", "command", "query", "pattern", "url", "from", "text", "key",
    ] {
        if let Some(text) = value.get(key).and_then(|v| v.as_str()) {
            if !text.is_empty() {
                return clip(text, 140);
            }
        }
    }
    if let Some(id) = value.get("id").and_then(|v| v.as_u64()) {
        return format!("element {id}");
    }
    String::new()
}

async fn background(runtime: &Runtime) -> Result<Value, String> {
    match runtime.client.random_auth_background().await {
        Ok((artist, url)) => Ok(json!({"artist": artist, "url": url})),
        Err(_) => Ok(json!({"artist": "", "url": ""})),
    }
}

fn raw(params: &Value, key: &str) -> String {
    params
        .get(key)
        .and_then(|item| item.as_str())
        .unwrap_or("")
        .to_string()
}

fn text(params: &Value, key: &str) -> String {
    raw(params, key).trim().to_string()
}

fn optional_text(params: &Value, key: &str) -> Option<String> {
    let value = text(params, key);
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

