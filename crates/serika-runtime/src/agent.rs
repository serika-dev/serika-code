use std::path::PathBuf;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::client::ChatTurn;
use crate::context::{self, trim_history};
use crate::credentials::StoredSession;
use crate::error::{Error, Result};
use crate::events::{emit, AgentEvent, EventSender};
use crate::permissions::PermissionMode;
use crate::protocol::{self, extract_reasoning_and_tool_calls};
use crate::tools::{self, ToolContext, ToolOutcome};
use crate::Runtime;

pub struct TaskRequest {
    pub project: PathBuf,
    pub prompt: String,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub permission: Option<PermissionMode>,
    pub yes: bool,
    pub events: EventSender,
    pub cancel: CancellationToken,
    /// Files and images staged by `attachments::stage`.
    pub attachments: Vec<crate::attachments::Attachment>,
    /// Serika Pilot: the user turned on computer control for this chat.
    pub computer: bool,
    /// The serika.dev character the agent plays in this chat (see `persona`): `None` keeps the
    /// one the chat has, `Some(None)` drops it.
    pub persona: Option<Option<crate::persona::Persona>>,
}

pub struct TaskOutcome {
    pub session_id: String,
    pub summary: String,
    pub finished: bool,
}

impl Runtime {
    pub async fn run_task(&self, request: TaskRequest) -> Result<TaskOutcome> {
        if request.prompt.trim().is_empty() && request.attachments.is_empty() {
            return Err(Error::msg("the task is empty"));
        }
        let project = dunce::canonicalize(&request.project).map_err(|_| {
            Error::msg(format!(
                "project does not exist: {}",
                request.project.display()
            ))
        })?;
        if !project.is_dir() {
            return Err(Error::msg("the project path is not a directory"));
        }
        let project_settings = crate::config::ProjectSettings::load(&project)?;
        let permission = request
            .permission
            .or(project_settings.permission)
            .unwrap_or(self.config.permission);
        let mut exclusions = self.config.context_exclusions.clone();
        exclusions.extend(project_settings.extra_exclusions);
        let model = self.resolve_model(request.model.as_deref()).await?;
        // Serika Pilot belongs to this run while it lasts, whichever model drives it; the
        // first action still asks the user. Read-only runs may only look and point.
        let _pilot = if request.computer {
            Some(self.computer.arm(permission, request.cancel.clone(), &request.prompt).map_err(Error::msg)?)
        } else {
            None
        };
        // Claude Code and Codex run their own tool loop on the user's subscription login.
        if let Some(agent) = crate::agents::CliAgent::from_model(&model) {
            return self
                .run_cli_agent(agent, &request, &project, permission, &model)
                .await;
        }
        // Serika's own loop runs a reply's Pilot calls as a batch and looks at the screen once
        // after the last one.
        if request.computer {
            self.computer.set_deferred_frames(true);
        }
        let session_id = self.open_session(&project, &request, &model, permission)?;
        emit(
            &request.events,
            AgentEvent::Started {
                session_id: session_id.clone(),
            },
        );
        emit(
            &request.events,
            AgentEvent::Status(format!("model {model} · {permission}")),
        );
        let mut attachments = request.attachments.clone();
        crate::attachments::load_text(&mut attachments);
        self.prepare_attachments(&mut attachments, &model, &request.events)
            .await?;
        let turn_id = self.sessions.append_user_message(
            &session_id,
            request.prompt.trim(),
            crate::attachments::to_json(&attachments).as_deref(),
        )?;
        if let Ok(stored) = self.sessions.messages(&session_id) {
            if let Some(from) = crate::handoff::previous_model(&stored, turn_id).filter(|m| *m != model) {
                let messages = stored.iter().filter(|m| m.id < turn_id).count();
                emit(&request.events, AgentEvent::Handoff { from, to: model.clone(), messages });
            }
        }

        // Top-level chats may delegate to sub-agents; sub-agents may not delegate further.
        let is_child = self.sessions.parent(&session_id).ok().flatten().is_some();
        // Skills and MCP tools available in this project.
        let skills = crate::skills::discover(&project, &self.paths.data_dir);
        let servers = crate::mcp_hub::load_servers(&self.paths.data_dir, &project);
        let mcp_tools = if servers.iter().any(|s| s.enabled) {
            emit(&request.events, AgentEvent::Status("Connecting MCP servers".into()));
            self.mcp.ensure(&servers, &project).await
        } else {
            Vec::new()
        };
        let extras = [
            crate::project::instructions_prompt(&project),
            crate::skills::instructions(&skills),
            crate::mcp_hub::instructions(&mcp_tools),
            if request.computer {
                crate::computer::instructions(if protocol::prefers_native_tools(&model) {
                    crate::computer::CallStyle::Args
                } else {
                    crate::computer::CallStyle::Tags
                })
            } else {
                String::new()
            },
        ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        // Said first in every round: the model is Serika, on the model the user picked.
        let persona = self.sessions.persona(&session_id).unwrap_or_default();
        let identity = protocol::identity(&model, &model_label(&self.paths.data_dir, &model), persona.as_ref());
        let mut changed = Vec::new();
        let files = context::snapshot(&project, &exclusions).unwrap_or_default();
        let max_rounds = self.config.max_tool_rounds;
        // Tool definitions for models that call tools natively. Only Serika Cloud reads them.
        let client_tools = protocol::native_tool_schemas(
            self.config.browser_enabled,
            !is_child,
            skills.iter().any(|skill| skill.enabled),
        )
        .into_iter()
        .chain(if request.computer { crate::computer::native_schemas() } else { Vec::new() })
        .chain(mcp_tools.iter().map(|tool| {
            serde_json::json!({"type": "function", "function": {
                "name": tool.full_name(),
                "description": tool.tool.description.chars().take(1000).collect::<String>(),
                "parameters": tool.tool.input_schema,
            }})
        }))
        .collect::<Vec<_>>();
        let mut accumulated_reasoning = String::new();
        let mut retried_empty = false;
        // One retry when the provider rejects the request. Tool tokens in an
        // earlier reply are already removed before this call.
        let mut retried_model_error = false;
        // Times the model said it would act and then stopped with no tool call.
        let mut preamble_nudges = 0;
        // Times in a row a Serika reply stopped early (output limit, or the stream died).
        let mut cut_continues = 0;
        // The last round's reply was cut off and this round picks it up mid-sentence.
        // The UI then joins the two without the blank line it puts between rounds.
        let mut continuing = false;
        // Serika Pilot: the latest screenshot (uploaded image URL) rides on the next request
        // only. Older screenshots are not sent again, and none are stored in the session.
        let mut screen_images: Vec<String> = Vec::new();
        // The last frame sent and how it went (a URL or inline data), so an unchanged screen
        // is not uploaded again.
        let mut last_frame: Option<(Vec<u8>, String)> = None;
        let ctx = ToolContext {
            root: &project,
            exclusions: &exclusions,
            max_read_bytes: self.config.max_read_bytes,
            timeout: std::time::Duration::from_secs(self.config.command_timeout_secs),
            mode: permission,
            yes: request.yes,
            events: &request.events,
            cancel: &request.cancel,
            approvals: &self.approvals,
            browser: &self.browser,
            browser_enabled: self.config.browser_enabled,
            skills: &skills,
            mcp: &self.mcp,
            computer: request.computer.then_some(&self.computer),
        };
        // Pilot calls start the moment their closing tag streams in (SERIKA_PILOT_EARLY=0 waits
        // for the whole reply, as before).
        let run_early = request.computer && std::env::var("SERIKA_PILOT_EARLY").map(|v| v != "0").unwrap_or(true);

        for round in 1..=max_rounds {
            if request.cancel.is_cancelled() {
                emit(&request.events, AgentEvent::Cancelled);
                return Err(Error::Cancelled);
            }
            let round_status = if continuing {
                format!("turn {round} continued")
            } else {
                format!("turn {round}")
            };
            continuing = false;
            emit(&request.events, AgentEvent::Status(round_status));
            let stored = self.sessions.messages(&session_id)?;
            let brief = clip_chars(&context::brief(&project, &files, &changed), 12_000);
            let shell_note = crate::shell::agent_note();
            let instructions = format!(
                "{identity}\n\n{}\n\n{shell_note}{}{}\n\nPermission mode: {permission}.\n{brief}",
                protocol::tool_instructions_for(&model),
                if is_child { String::new() } else { format!("\n\n{}", crate::subagents::instructions()) },
                if extras.is_empty() { String::new() } else { format!("\n\n{extras}") }
            );
            let (mut history, message, mut message_images) =
                pack_history(&stored, &instructions, self.config.max_context_chars);
            if request.computer {
                trim_pilot_history(&mut history);
            }
            message_images.extend(screen_images.iter().cloned());
            let (early_tx, mut early_rx) = tokio::sync::mpsc::unbounded_channel::<protocol::ToolCall>();
            let tap = StreamTap::new(run_early.then_some(early_tx));
            let model_call = async {
                let completed = self
                    .complete(
                        &project,
                        &model,
                        &message,
                        &history,
                        &message_images,
                        &client_tools,
                        &request.cancel,
                        &request.events,
                        &tap,
                    )
                    .await;
                tap.close();
                completed
            };
            // Pilot calls that are complete while the reply still streams run meanwhile, in order.
            let early_calls = async {
                let mut ran: Vec<(protocol::ToolCall, ToolOutcome)> = Vec::new();
                while let Some(call) = early_rx.recv().await {
                    if request.cancel.is_cancelled() {
                        break;
                    }
                    let outcome = tools::execute(&call, &ctx).await;
                    let stop = outcome.output == "cancelled";
                    ran.push((call, outcome));
                    if stop {
                        break;
                    }
                }
                ran
            };
            let (completed, ran_early) = tokio::join!(model_call, early_calls);
            // A stream that died after some calls already ran keeps what streamed: those calls
            // happened, and running the round again would do them twice.
            let completed = match completed {
                Err(err) if !ran_early.is_empty() && !matches!(err, Error::Cancelled) => {
                    let (text, native) = tap.streamed();
                    Ok((text, String::new(), true, native))
                }
                other => other,
            };
            let (reply, streamed_reasoning, truncated, native_calls) = match completed {
                Ok(pair) => pair,
                Err(err) if !retried_model_error && retryable_model_error(&err) => {
                    retried_model_error = true;
                    // Whatever streamed before the failure is about to be written again.
                    emit(&request.events, AgentEvent::RoundReset);
                    emit(
                        &request.events,
                        AgentEvent::Status(format!("The model call failed. Trying again. {err}")),
                    );
                    continue;
                }
                Err(err) => return Err(err),
            };
            let (visible, inline_reasoning, mut calls) = extract_reasoning_and_tool_calls(&reply);
            // Calls the model made natively run like the ones it wrote out. History keeps them
            // in the written form, after the reply's text.
            let native_text: String = native_calls
                .iter()
                .filter(|call| !call.name.is_empty())
                .map(|call| format!("\n\n{}", protocol::render_call(call)))
                .collect();
            calls.extend(native_calls);
            let reply = format!("{reply}{native_text}");
            // The calls that already ran are the reply's first calls; the rest run below.
            let already = calls
                .iter()
                .zip(ran_early.iter())
                .take_while(|(call, (ran, _))| *call == ran)
                .count();
            let named_call = calls.iter().any(|call| !call.name.is_empty()) || !ran_early.is_empty();
            // A cut reply is not a finished answer. Keep what arrived and ask
            // the model to go on, instead of ending the turn on a half sentence.
            // The "Continue:" prefix keeps this nudge out of the chat transcript.
            if truncated && !named_call && !reply.trim().is_empty() && cut_continues < 4 {
                cut_continues += 1;
                let stored_text = if visible.is_empty() { &reply } else { &visible };
                self.sessions.append_message_with_reasoning(
                    &session_id,
                    "assistant",
                    stored_text,
                    Some(&streamed_reasoning),
                )?;
                if !visible.is_empty() {
                    emit(
                        &request.events,
                        AgentEvent::MessageCompleted { text: visible.clone() },
                    );
                }
                self.sessions.append_message(
                    &session_id,
                    "user",
                    "Continue:\nThe reply was cut off. Continue from the last word. Do not repeat what is already written. If a tool call was cut off, send that call again in full.",
                )?;
                emit(
                    &request.events,
                    AgentEvent::Status("The reply was cut off. Continuing it.".into()),
                );
                continuing = true;
                continue;
            }
            cut_continues = 0;
            // A model that answers with nothing at all gets one more try before the turn ends.
            if reply.trim().is_empty() && calls.is_empty() && !retried_empty {
                retried_empty = true;
                emit(&request.events, AgentEvent::RoundReset);
                emit(&request.events, AgentEvent::Status("Empty reply, asking again".into()));
                continue;
            }

            let mut round_reasoning = streamed_reasoning.trim().to_string();
            if !inline_reasoning.is_empty() && !round_reasoning.contains(&inline_reasoning) {
                if !round_reasoning.is_empty() {
                    round_reasoning.push_str("\n\n");
                }
                round_reasoning.push_str(&inline_reasoning);
            }

            // Reasoning is only what the model wrote. Nothing is made up to fill the panel.
            if !round_reasoning.is_empty() {
                if !accumulated_reasoning.is_empty() {
                    accumulated_reasoning.push_str("\n\n");
                }
                accumulated_reasoning.push_str(&round_reasoning);
            }

            if calls.is_empty() && ran_early.is_empty() {
                let stored_text = if visible.is_empty() { &reply } else { &visible };
                // "Let me retry" with no tool call used to finish the turn. The work was
                // still ahead, so send the model back in to do it.
                // A reply that is only a plan (a think block, or "I'll create the file") did
                // none of the work. Send the model back in, up to three times.
                let plan_only = visible.trim().is_empty() && (!reply.trim().is_empty() || !streamed_reasoning.trim().is_empty());
                if preamble_nudges < 3 && (plan_only || promises_to_act(stored_text)) {
                    preamble_nudges += 1;
                    self.sessions.append_message_with_reasoning(
                        &session_id,
                        "assistant",
                        stored_text,
                        Some(&accumulated_reasoning),
                    )?;
                    if !visible.is_empty() {
                        emit(
                            &request.events,
                            AgentEvent::MessageCompleted {
                                text: visible.clone(),
                            },
                        );
                    }
                    self.sessions.append_message(
                        &session_id,
                        "user",
                        &continue_nudge(&model, &reply, preamble_nudges - 1),
                    )?;
                    emit(
                        &request.events,
                        AgentEvent::Status("Continuing, the reply did not call a tool".into()),
                    );
                    continue;
                }
                self.sessions.append_message_with_reasoning(
                    &session_id,
                    "assistant",
                    stored_text,
                    Some(&accumulated_reasoning),
                )?;
                if !visible.is_empty() {
                    emit(
                        &request.events,
                        AgentEvent::MessageCompleted {
                            text: visible.clone(),
                        },
                    );
                }
                self.refresh_usage(&request.events).await;
                emit(
                    &request.events,
                    AgentEvent::Completed {
                        summary: visible.clone(),
                    },
                );
                return Ok(TaskOutcome {
                    session_id,
                    summary: visible,
                    finished: true,
                });
            }

            // Tool tokens are not sent back to the model. A later request that
            // repeats <|tool_call:start|> is rejected, and the turn stops.
            // The calls are kept in their tag form; the chat shows them as tool cards.
            let transcript = protocol::sanitize_for_model("assistant", &reply);
            self.sessions.append_message_with_reasoning(
                &session_id,
                "assistant",
                &transcript,
                Some(&round_reasoning),
            )?;
            if !visible.is_empty() {
                emit(
                    &request.events,
                    AgentEvent::MessageCompleted {
                        text: visible.clone(),
                    },
                );
            }
            screen_images.clear();
            let mut packed = String::from("Tool results:\n");
            // Results of the calls that ran while the reply streamed come first, in order.
            for (call, outcome) in &ran_early {
                if outcome.output == "cancelled" {
                    emit(&request.events, AgentEvent::Cancelled);
                    return Err(Error::Cancelled);
                }
                self.sessions.record_tool(
                    &Uuid::new_v4().simple().to_string(),
                    &session_id,
                    &call.name,
                    &call.arguments.to_string(),
                    &clip_chars(&outcome.output, 20_000),
                    outcome.ok,
                )?;
                packed.push_str(&format_result(&call.name, outcome));
            }
            // Sub-agents of this reply start together, then their reports join the results in order.
            let delegated: Vec<protocol::ToolCall> = calls.iter().filter(|c| c.name == "delegate_task").cloned().collect();
            let mut reports = if delegated.is_empty() || is_child {
                Vec::new()
            } else {
                let refs: Vec<&protocol::ToolCall> = delegated.iter().collect();
                self.run_subagents(&session_id, &project, &refs, &request, permission, &model).await
            };
            reports.reverse();
            // Read-only calls next to each other run at the same time; anything that changes
            // files or runs a program runs alone, in the order the model wrote it.
            let mut index = already;
            while index < calls.len() {
                if request.cancel.is_cancelled() {
                    emit(&request.events, AgentEvent::Cancelled);
                    return Err(Error::Cancelled);
                }
                let mut end = index;
                while end < calls.len() && runs_in_parallel(&calls[end].name) {
                    end += 1;
                }
                let batch: Vec<(protocol::ToolCall, ToolOutcome)> = if end > index + 1 {
                    let outcomes = futures_util::future::join_all(
                        calls[index..end].iter().map(|call| tools::execute(call, &ctx)),
                    )
                    .await;
                    let batch = calls[index..end].iter().cloned().zip(outcomes).collect();
                    index = end;
                    batch
                } else {
                let call = calls[index].clone();
                index += 1;
                for path in checkpoint_paths(&call) {
                    let Ok(full) = crate::workspace::resolve_inside(&project, &path) else {
                        continue;
                    };
                    let (existed, bytes) = if full.is_file() {
                        (true, std::fs::read(&full).unwrap_or_default())
                    } else {
                        (false, Vec::new())
                    };
                    let _ =
                        self.sessions
                            .save_snapshot(&session_id, turn_id, &path, existed, &bytes);
                }
                let outcome = if call.name == "delegate_task" {
                    if is_child {
                        ToolOutcome {
                            output: "sub-agents cannot start more sub-agents; do this part yourself".into(),
                            ok: false,
                            diff: None,
                        }
                    } else {
                        reports.pop().unwrap_or(ToolOutcome { output: "the sub-agent did not run".into(), ok: false, diff: None })
                    }
                } else {
                    tools::execute(&call, &ctx).await
                };
                vec![(call, outcome)]
                };
                for (call, outcome) in batch {
                if outcome.output == "cancelled" {
                    emit(&request.events, AgentEvent::Cancelled);
                    return Err(Error::Cancelled);
                }
                let args = call.arguments.to_string();
                self.sessions.record_tool(
                    &Uuid::new_v4().simple().to_string(),
                    &session_id,
                    &call.name,
                    &args,
                    &clip_chars(&outcome.output, 20_000),
                    outcome.ok,
                )?;
                if let Some(diff) = &outcome.diff {
                    self.sessions
                        .record_change(&session_id, &diff.path, &diff.diff)?;
                    if !changed.contains(&diff.path) {
                        changed.push(diff.path.clone());
                    }
                }
                packed.push_str(&format_result(&call.name, &outcome));
                }
            }
            // The screen as the last Pilot action left it goes to the model as an image.
            let mut upload_ms = 0.0;
            let mut inline = false;
            if request.computer {
                let frame = match self.computer.fresh_frame(&request.cancel).await {
                    Ok(frame) => frame,
                    Err(_) if request.cancel.is_cancelled() => {
                        emit(&request.events, AgentEvent::Cancelled);
                        return Err(Error::Cancelled);
                    }
                    Err(err) => {
                        packed.push_str(&format!("(Pilot could not look at the screen after your actions: {err}.)\n"));
                        None
                    }
                };
                if let Some((shot, info)) = frame {
                    if !info.is_empty() {
                        packed.push_str(&format!(
                            "[screen after your actions] {info}\n(The {}x{} screenshot is attached to this message.)\n",
                            shot.width, shot.height
                        ));
                    }
                    let sending = std::time::Instant::now();
                    match self.send_frame(&shot, &mut last_frame, &request.events).await {
                        Ok((image, was_inline)) => {
                            screen_images.push(image);
                            inline = was_inline;
                        }
                        Err(err) => packed.push_str(&format!(
                            "(The screenshot could not be sent to you: {err}. Describe what you need or stop.)\n"
                        )),
                    }
                    upload_ms = crate::computer::ms_since(sending);
                }
                if calls.iter().chain(ran_early.iter().map(|(c, _)| c)).any(|call| crate::computer::is_tool(&call.name)) {
                    let local = self.computer.take_timing();
                    self.report_step(round, &tap, &local, upload_ms, inline);
                }
            }
            self.sessions.append_message(&session_id, "user", &packed)?;
        }

        let summary = format!(
            "Stopped after {max_rounds} tool rounds with the task unfinished. The last tool results are saved in the session."
        );
        emit(
            &request.events,
            AgentEvent::Failed {
                message: summary.clone(),
            },
        );
        Ok(TaskOutcome {
            session_id,
            summary,
            finished: false,
        })
    }

    pub(crate) fn open_session(
        &self,
        project: &std::path::Path,
        request: &TaskRequest,
        model: &str,
        permission: PermissionMode,
    ) -> Result<String> {
        if let Some(id) = &request.session_id {
            let existing = self
                .sessions
                .get(id)?
                .ok_or_else(|| Error::msg("session not found"))?;
            let current = project.to_string_lossy();
            if !same_path(&existing.project_path, &current) {
                return Err(Error::msg(
                    "that session belongs to a different project. Open that project or start a new session.",
                ));
            }
            self.sessions.touch(id)?;
            if existing.model_id != model {
                self.sessions.set_model(id, model)?;
            }
            if let Some(persona) = &request.persona {
                self.sessions.set_persona(id, persona.as_ref())?;
            }
            return Ok(id.clone());
        }
        let id = Uuid::new_v4().simple().to_string();
        let title = title_from(&request.prompt);
        self.sessions
            .create(&id, project, &title, model, permission)?;
        if let Some(Some(persona)) = &request.persona {
            self.sessions.set_persona(&id, Some(persona))?;
        }
        Ok(id)
    }

    async fn resolve_model(&self, requested: Option<&str>) -> Result<String> {
        if let Some(model) = requested.filter(|model| !model.is_empty()) {
            return Ok(model.to_string());
        }
        if let Some(model) = self.config.model.clone().filter(|model| !model.is_empty()) {
            return Ok(model);
        }
        // If no Serika session is signed in and we are on the default API URL, query live provider endpoints or use Local Workspace!
        let has_serika_session = self.secrets.load().ok().flatten().is_some();
        if !has_serika_session && self.config.api_base_url == crate::config::DEFAULT_API_BASE {
            let report =
                crate::providers::discover_all_models(self.client.http(), &self.config).await;
            if let Some(first_api) = report
                .models
                .iter()
                .find(|m| m.provider.as_deref() != Some("local"))
            {
                return Ok(first_api.id.clone());
            }
            if let Some(first_local_llm) = report
                .models
                .iter()
                .find(|m| m.id.starts_with("local/ollama:") || m.id.starts_with("local/server:"))
            {
                return Ok(first_local_llm.id.clone());
            }
            return Ok("local/workspace".to_string());
        }
        match self.client.models().await {
            Ok(catalog) => {
                if catalog.find("openrouter/free").is_some() {
                    return Ok("openrouter/free".to_string());
                }
                catalog
                    .default_coding_model()
                    .ok_or_else(|| Error::msg("Serika returned no chat models"))
            }
            Err(_) if !has_serika_session => Ok("local/workspace".to_string()),
            Err(err) => Err(err),
        }
    }

    async fn complete(
        &self,
        project: &std::path::Path,
        model: &str,
        message: &str,
        history: &[ChatTurn],
        message_images: &[String],
        client_tools: &[serde_json::Value],
        cancel: &CancellationToken,
        events: &EventSender,
        tap: &StreamTap,
    ) -> Result<(String, String, bool, Vec<protocol::ToolCall>)> {
        use crate::providers::{
            complete_anthropic, complete_gemini, complete_local, complete_openai, ProviderKind,
        };

        let mut reasoning_buf = String::new();

        // A signed-in session sends every non-local model through Serika Cloud,
        // including catalog ids such as `anthropic/…` and `openai/…`. Direct
        // provider SDKs stay available when nobody is signed in.
        let kind = ProviderKind::from_model_id(model);
        let prefer_serika_cloud =
            !matches!(kind, ProviderKind::Local) && self.secrets.load().ok().flatten().is_some();

        if prefer_serika_cloud {
            // Fall through to `SerikaClient::chat` below.
        } else {
            match kind {
                ProviderKind::Local => {
                    let reply = complete_local(
                        self.client.http(),
                        &self.config,
                        model,
                        project,
                        message,
                        history,
                        cancel,
                        |chunk| {
                            emit(
                                events,
                                AgentEvent::MessageChunk {
                                    text: chunk.to_string(),
                                },
                            )
                        },
                        |chunk| {
                            reasoning_buf.push_str(chunk);
                            emit(
                                events,
                                AgentEvent::ReasoningChunk {
                                    text: chunk.to_string(),
                                },
                            );
                        },
                    )
                    .await?;
                    return Ok((reply, reasoning_buf, false, Vec::new()));
                }
                ProviderKind::OpenAi => {
                    let reply = complete_openai(
                        self.client.http(),
                        &self.config,
                        model,
                        message,
                        history,
                        cancel,
                        |chunk| {
                            emit(
                                events,
                                AgentEvent::MessageChunk {
                                    text: chunk.to_string(),
                                },
                            )
                        },
                        |chunk| {
                            reasoning_buf.push_str(chunk);
                            emit(
                                events,
                                AgentEvent::ReasoningChunk {
                                    text: chunk.to_string(),
                                },
                            );
                        },
                    )
                    .await?;
                    return Ok((reply, reasoning_buf, false, Vec::new()));
                }
                ProviderKind::Anthropic => {
                    let reply = complete_anthropic(
                        self.client.http(),
                        &self.config,
                        model,
                        message,
                        history,
                        cancel,
                        |chunk| {
                            emit(
                                events,
                                AgentEvent::MessageChunk {
                                    text: chunk.to_string(),
                                },
                            )
                        },
                        |chunk| {
                            reasoning_buf.push_str(chunk);
                            emit(
                                events,
                                AgentEvent::ReasoningChunk {
                                    text: chunk.to_string(),
                                },
                            );
                        },
                    )
                    .await?;
                    return Ok((reply, reasoning_buf, false, Vec::new()));
                }
                ProviderKind::Gemini => {
                    let reply = complete_gemini(
                        self.client.http(),
                        &self.config,
                        model,
                        message,
                        history,
                        cancel,
                        |chunk| {
                            emit(
                                events,
                                AgentEvent::MessageChunk {
                                    text: chunk.to_string(),
                                },
                            )
                        },
                        |chunk| {
                            reasoning_buf.push_str(chunk);
                            emit(
                                events,
                                AgentEvent::ReasoningChunk {
                                    text: chunk.to_string(),
                                },
                            );
                        },
                    )
                    .await?;
                    return Ok((reply, reasoning_buf, false, Vec::new()));
                }
                ProviderKind::Serika => {}
            }
        }

        let Some(mut session) = self.secrets.load()? else {
            // If pointing at default API and not signed in, fall back to API-free local workspace agent
            if self.config.api_base_url == crate::config::DEFAULT_API_BASE {
                let reply = complete_local(
                    self.client.http(),
                    &self.config,
                    "local/workspace",
                    project,
                    message,
                    history,
                    cancel,
                    |chunk| {
                        emit(
                            events,
                            AgentEvent::MessageChunk {
                                text: chunk.to_string(),
                            },
                        )
                    },
                    |chunk| {
                        reasoning_buf.push_str(chunk);
                        emit(
                            events,
                            AgentEvent::ReasoningChunk {
                                text: chunk.to_string(),
                            },
                        );
                    },
                )
                .await?;
                return Ok((reply, reasoning_buf, false, Vec::new()));
            }
            return Err(Error::AuthRequired);
        };
        let mut refreshed = false;
        loop {
            reasoning_buf.clear();
            let result = self
                .client
                .chat_with_hooks(
                    &session.token,
                    model,
                    message,
                    history,
                    message_images,
                    client_tools,
                    self.config.stream,
                    cancel,
                    |chunk| {
                        emit(
                            events,
                            AgentEvent::MessageChunk {
                                text: chunk.to_string(),
                            },
                        )
                    },
                    |chunk| {
                        tap.token();
                        reasoning_buf.push_str(chunk);
                        emit(
                            events,
                            AgentEvent::ReasoningChunk {
                                text: chunk.to_string(),
                            },
                        );
                    },
                    |raw| tap.raw(raw),
                    |calls| tap.native(calls),
                )
                .await;
            match result {
                Err(Error::Auth(_)) if !refreshed => {
                    refreshed = true;
                    session = refresh_session(&self.client, session).await?;
                    self.secrets.save(&session)?;
                }
                Ok(reply) => return Ok((reply.text, reasoning_buf, reply.truncated, reply.tool_calls)),
                Err(err) => return Err(err),
            }
        }
    }

    /// Check what a Serika model can take and upload the images. Text files travel inline.
    pub(crate) async fn prepare_attachments(
        &self,
        attachments: &mut [crate::attachments::Attachment],
        model: &str,
        events: &EventSender,
    ) -> Result<()> {
        use crate::attachments::AttachmentKind;
        if attachments.is_empty() {
            return Ok(());
        }
        if let Some(other) = attachments.iter().find(|a| a.kind == AttachmentKind::File) {
            return Err(Error::msg(format!(
                "{} cannot be sent to Serika models. Images and text or code files work; pick Claude Code or Codex to use other files.",
                other.name
            )));
        }
        let images: Vec<usize> = attachments
            .iter()
            .enumerate()
            .filter(|(_, a)| a.kind == AttachmentKind::Image && a.url.is_none())
            .map(|(i, _)| i)
            .collect();
        if images.is_empty() {
            return Ok(());
        }
        let Some(mut session) = self.secrets.load().ok().flatten() else {
            return Err(Error::msg("Sign in to send images to Serika models."));
        };
        let _ = model;
        for (n, index) in images.iter().enumerate() {
            emit(
                events,
                AgentEvent::Status(format!("uploading image {} of {}", n + 1, images.len())),
            );
            let url = match self.client.upload_image(&session.token, &attachments[*index]).await {
                Err(Error::Auth(_)) => {
                    session = refresh_session(&self.client, session).await?;
                    self.secrets.save(&session)?;
                    self.client.upload_image(&session.token, &attachments[*index]).await?
                }
                other => other?,
            };
            attachments[*index].url = Some(url);
        }
        Ok(())
    }

    /// A Pilot frame as the next request carries it: inline (a data URL) when the server takes
    /// that, else uploaded. The same frame as last time reuses what was sent. Returns the image
    /// and whether it went inline.
    async fn send_frame(
        &self,
        shot: &crate::computer::Shot,
        last: &mut Option<(Vec<u8>, String)>,
        events: &EventSender,
    ) -> Result<(String, bool)> {
        if let Some((jpeg, image)) = last.as_ref() {
            if *jpeg == shot.jpeg {
                return Ok((image.clone(), image.starts_with("data:")));
            }
        }
        let inline = inline_frames_enabled()
            && self.client.supports(crate::client::FEATURE_INLINE_IMAGES) == Some(true);
        let image = if inline {
            format!("data:image/jpeg;base64,{}", shot.base64())
        } else {
            emit(events, AgentEvent::Status("Sending the screen to the model".into()));
            self.upload_frame(shot).await?
        };
        *last = Some((shot.jpeg.clone(), image.clone()));
        Ok((image, inline))
    }

    /// Upload a Serika Pilot screenshot from memory so a Serika model can see it.
    async fn upload_frame(&self, shot: &crate::computer::Shot) -> Result<String> {
        let Some(mut session) = self.secrets.load()? else {
            return Err(Error::msg("sign in to Serika so its models can see the screen"));
        };
        match self.client.upload_image_bytes(&session.token, "screen.jpg", shot.jpeg.clone()).await {
            Err(Error::Auth(_)) => {
                session = refresh_session(&self.client, session).await?;
                self.secrets.save(&session)?;
                self.client.upload_image_bytes(&session.token, "screen.jpg", shot.jpeg.clone()).await
            }
            other => other,
        }
    }

    /// One Pilot step's timing: to the desktop (the pill shows it) and, with
    /// `SERIKA_PILOT_TIMING=1`, to stderr and the log.
    fn report_step(&self, round: u32, tap: &StreamTap, local: &crate::computer::StepTiming, upload_ms: f64, inline: bool) {
        let ms = |at: Option<std::time::Instant>| at.map(|t| (t - tap.started).as_secs_f64() * 1000.0);
        let done = ms(*lock(&tap.done)).unwrap_or(0.0);
        let value = serde_json::json!({
            "round": round,
            "stepMs": crate::computer::ms_since(tap.started).round(),
            "modelFirstMs": ms(*lock(&tap.first_token)).map(f64::round),
            "modelCallMs": ms(*lock(&tap.first_call)).unwrap_or(done).round(),
            "modelDoneMs": done.round(),
            "actionMs": local.action_ms.round(),
            "settleMs": local.settle_ms.round(),
            "captureMs": local.capture_ms.round(),
            "encodeMs": local.encode_ms.round(),
            "frames": local.frames,
            "frameBytes": local.frame_bytes,
            "uploadMs": upload_ms.round(),
            "inline": inline,
            "early": *lock(&tap.early_ran),
        });
        if crate::computer::timing_logged() {
            eprintln!("[pilot timing] {value}");
            tracing::info!(target: "pilot_timing", "{value}");
        }
        self.computer.emit_timing(value);
    }

    async fn refresh_usage(&self, events: &EventSender) {
        let Ok(Some(session)) = self.secrets.load() else {
            return;
        };
        if let Ok(usage) = self.client.usage(&session.token).await {
            emit(events, AgentEvent::UsageUpdated(usage));
        }
    }
}

/// `SERIKA_PILOT_INLINE=0` always uploads Pilot frames, even to a server that takes them inline.
fn inline_frames_enabled() -> bool {
    std::env::var("SERIKA_PILOT_INLINE").map(|v| v != "0").unwrap_or(true)
}

/// Older Pilot results in the history no longer have their screenshot (only the newest frame
/// is ever sent), so their "screenshot is attached" lines would mislead, and the long
/// coordinate preamble repeats in every one. A result is rewritten once, when it moves into
/// the history, and stays the same after that, so a cached prompt prefix stays valid.
pub(crate) fn trim_pilot_history(history: &mut [ChatTurn]) {
    for turn in history.iter_mut() {
        if turn.role != "user" || !turn.content.starts_with("Tool results:") || !turn.content.contains("Screenshot ") {
            continue;
        }
        turn.content = trim_pilot_result(&turn.content);
    }
}

fn trim_pilot_result(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("(The ") && trimmed.ends_with("screenshot is attached to this message.)") {
            continue;
        }
        let mut line = line.to_string();
        if let Some(at) = line.find("Screenshot ") {
            if let Some(rel) = line[at..].find(": x and y in every computer tool are pixels in this image.") {
                let size = line[at + "Screenshot ".len()..at + rel].to_string();
                let end = at + rel + ": x and y in every computer tool are pixels in this image.".len();
                line.replace_range(at..end, &format!("(Screenshot {size}, no longer attached.)"));
            }
        }
        out.push_str(&line);
        out.push('\n');
    }
    if !text.ends_with('\n') {
        out.pop();
    }
    out
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Watches a reply while it streams: when the first token came, when the first tool call was
/// complete, and (when `early` is set) Serika Pilot calls that are complete before the reply
/// ends, which start at once instead of waiting for the rest of the reply.
pub(crate) struct StreamTap {
    started: std::time::Instant,
    first_token: std::sync::Mutex<Option<std::time::Instant>>,
    first_call: std::sync::Mutex<Option<std::time::Instant>>,
    done: std::sync::Mutex<Option<std::time::Instant>>,
    /// Everything that streamed, so calls that already ran survive a stream that dies.
    text: std::sync::Mutex<String>,
    native: std::sync::Mutex<Vec<protocol::ToolCall>>,
    detector: std::sync::Mutex<protocol::SettledCalls>,
    early: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<protocol::ToolCall>>>,
    /// A call that is not Pilot's came first: the rest of the reply waits for its end, in order.
    blocked: std::sync::atomic::AtomicBool,
    /// Calls handed over to run early.
    early_ran: std::sync::Mutex<usize>,
}

impl StreamTap {
    pub(crate) fn new(early: Option<tokio::sync::mpsc::UnboundedSender<protocol::ToolCall>>) -> Self {
        Self {
            started: std::time::Instant::now(),
            first_token: Default::default(),
            first_call: Default::default(),
            done: Default::default(),
            text: Default::default(),
            native: Default::default(),
            detector: Default::default(),
            early: std::sync::Mutex::new(early),
            blocked: Default::default(),
            early_ran: Default::default(),
        }
    }

    fn token(&self) {
        lock(&self.first_token).get_or_insert_with(std::time::Instant::now);
    }

    pub(crate) fn raw(&self, text: &str) {
        self.token();
        lock(&self.text).push_str(text);
        let settled = lock(&self.detector).feed(text);
        for call in settled {
            self.offer(call);
        }
    }

    pub(crate) fn native(&self, calls: &[protocol::ToolCall]) {
        self.token();
        lock(&self.native).extend(calls.iter().cloned());
        for call in calls {
            self.offer(call.clone());
        }
    }

    fn offer(&self, call: protocol::ToolCall) {
        use std::sync::atomic::Ordering;
        lock(&self.first_call).get_or_insert_with(std::time::Instant::now);
        if self.blocked.load(Ordering::Relaxed) {
            return;
        }
        if call.name.is_empty() || !crate::computer::is_tool(&call.name) {
            self.blocked.store(true, Ordering::Relaxed);
            return;
        }
        if let Some(tx) = lock(&self.early).as_ref() {
            if tx.send(call).is_ok() {
                *lock(&self.early_ran) += 1;
            }
        }
    }

    /// The reply ended: nothing more runs early.
    pub(crate) fn close(&self) {
        lock(&self.done).get_or_insert_with(std::time::Instant::now);
        lock(&self.early).take();
    }

    fn streamed(&self) -> (String, Vec<protocol::ToolCall>) {
        (lock(&self.text).clone(), lock(&self.native).clone())
    }
}

async fn refresh_session(
    client: &crate::client::SerikaClient,
    mut session: StoredSession,
) -> Result<StoredSession> {
    match client.refresh(&session.refresh_token).await {
        Ok((token, refresh)) => {
            session.token = token;
            session.refresh_token = refresh;
            Ok(session)
        }
        Err(_) => Err(Error::Auth("the session expired. Sign in again.".into())),
    }
}

/// The text a model sees for one stored message: text files are inlined, images travel as URLs.
fn message_parts(message: &crate::sessions::StoredMessage) -> (String, Vec<String>) {
    let attachments = crate::attachments::parse_json(message.attachments.as_deref());
    if attachments.is_empty() {
        return (message.content.clone(), Vec::new());
    }
    let images = attachments
        .iter()
        .filter(|a| a.kind == crate::attachments::AttachmentKind::Image)
        .filter_map(|a| a.url.clone())
        .collect();
    (crate::attachments::with_files(&message.content, &attachments), images)
}

/// The catalog name of a model ("Claude Opus 5.5") from the model list the app saved last, or
/// "" when it is not there.
pub(crate) fn model_label(data_dir: &std::path::Path, model: &str) -> String {
    catalog_entry(data_dir, model)
        .map(|m| {
            let name = m["name"].as_str().unwrap_or("").trim();
            // "Mistral Nemo (openrouter)": the route is not part of the model's name.
            let route = format!(" ({})", m["provider"].as_str().unwrap_or(""));
            name.strip_suffix(route.as_str()).unwrap_or(name).to_string()
        })
        .unwrap_or_default()
}

/// A model's entry in the model list the app saved last (Serika's models and the Claude Code
/// and Codex ones).
pub(crate) fn catalog_entry(data_dir: &std::path::Path, model: &str) -> Option<serde_json::Value> {
    let cache = std::fs::read_to_string(data_dir.join("models-cache.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())?;
    let serika = ["free", "premium"].into_iter().filter_map(|k| cache[k].as_array()).flatten();
    let providers = cache["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["models"].as_array())
        .flatten();
    serika.chain(providers).find(|m| m["id"].as_str() == Some(model)).cloned()
}

fn pack_history(
    messages: &[crate::sessions::StoredMessage],
    instructions: &str,
    max_chars: usize,
) -> (Vec<ChatTurn>, String, Vec<String>) {
    let (current, current_images) = messages
        .last()
        .map(message_parts)
        .unwrap_or_default();
    let mut turns = vec![ChatTurn {
        role: "system".into(),
        content: instructions.to_string(),
        attachments: Vec::new(),
    }];
    let prior = messages.len().saturating_sub(1);
    for message in &messages[..prior] {
        let role = if message.role == "assistant" {
            "assistant"
        } else {
            "user"
        };
        let (content, images) = message_parts(message);
        turns.push(ChatTurn {
            role: role.to_string(),
            content,
            attachments: images,
        });
    }
    (trim_history(turns, max_chars), current, current_images)
}

/// True when the reply announces more work and then stops, instead of doing it or
/// asking the user something. "Let me know" is a finished answer, not a promise.
fn retryable_model_error(err: &Error) -> bool {
    matches!(
        err,
        Error::Message(_) | Error::Api { .. } | Error::Http(_) | Error::Io(_) | Error::Json(_)
    )
}

fn continue_nudge(model: &str, reply: &str, attempt: usize) -> String {
    if protocol::prefers_native_tools(model) {
        return "Continue:\nNothing ran. Send the tool call in this reply. Replace the sample tool and the sample path with the ones this task needs:\n\n<|tool_call:start|>read_file\n<|tool_arg:start|>path<|tool_arg:value|>src/lib.rs<|tool_arg:end|>\n<|tool_call:end|>".to_string();
    }
    // Name the tool the model said it would use, so the example is the call it meant to make.
    let lower = reply.to_ascii_lowercase();
    let intended = ["write_file", "replace_in_file", "run_command", "read_file", "list_dir", "search_text", "web_search", "apply_patch"]
        .into_iter()
        .find(|tool| lower.contains(tool));
    let example = match intended {
        Some("write_file") | None => "<tool name=\"write_file\">\n<path>the/file/path.ext</path>\n<content>\nthe complete file text\n</content>\n</tool>",
        Some("run_command") => "<tool name=\"run_command\">\n<command>the command</command>\n</tool>",
        Some("replace_in_file") => "<tool name=\"replace_in_file\">\n<path>the/file/path.ext</path>\n<search>exact text from the file</search>\n<replace>new text</replace>\n</tool>",
        Some("list_dir") => "<tool name=\"list_dir\">\n<path>.</path>\n</tool>",
        Some("search_text") => "<tool name=\"search_text\">\n<query>what to find</query>\n</tool>",
        Some("web_search") => "<tool name=\"web_search\">\n<query>what to look up</query>\n</tool>",
        Some("apply_patch") => "<tool name=\"apply_patch\">\n<patch>unified diff</patch>\n</tool>",
        Some(_) => "<tool name=\"read_file\">\n<path>the/file/path.ext</path>\n</tool>",
    };
    let lead = if attempt == 0 {
        "Your reply only described the plan; nothing ran."
    } else {
        "Still nothing ran: a plan or a think block does not call a tool."
    };
    format!(
        "Continue:\n{lead} Do the next step now by writing the tool block itself, with the real values, in this reply. For example:\n\n{example}\n\nDo not restate the plan."
    )
}

fn promises_to_act(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains('?') || trimmed.chars().count() > 900 {
        return false;
    }
    if trimmed.ends_with(':') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase().replace("let me know", "");
    lower.contains("let me ")
        || lower.contains("i'll ")
        || lower.contains("i will ")
        || lower.contains("i'm going to")
        || lower.contains("i am going to")
}

fn format_result(name: &str, outcome: &ToolOutcome) -> String {
    format!(
        "[{name}] {}\n{}\n\n",
        if outcome.ok { "ok" } else { "failed" },
        clip_ends(&outcome.output, 4_000, 10_000)
    )
}

/// The start and the end of a long result: a log's errors and a test run's summary are at the
/// end, and cutting only the tail threw them away.
fn clip_ends(text: &str, head: usize, tail: usize) -> String {
    let chars = text.chars().count();
    if chars <= head + tail + 100 {
        return text.to_string();
    }
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(chars - tail).collect();
    format!("{start}\n… ({} characters skipped) …\n{end}", chars - head - tail)
}

/// Tools that only read, so several can run at once.
fn runs_in_parallel(name: &str) -> bool {
    matches!(
        name,
        "read_file" | "list_dir" | "list_files" | "search_text" | "grep" | "ripgrep" | "search_files" | "find_files"
            | "glob" | "git_status" | "git_diff" | "git_log" | "web_search" | "websearch" | "command_output" | "use_skill"
    )
}

fn checkpoint_paths(call: &crate::protocol::ToolCall) -> Vec<String> {
    let mut paths = Vec::new();
    for key in ["path", "from", "to"] {
        if let Some(path) = call.arguments.get(key).and_then(|value| value.as_str()) {
            if !path.is_empty() {
                paths.push(path.to_string());
            }
        }
    }
    if call.name == "apply_patch" {
        if let Some(patch) = call.arguments.get("patch").and_then(|value| value.as_str()) {
            for line in patch.lines() {
                if let Some(rest) = line.strip_prefix("+++ b/") {
                    let path = rest.trim();
                    if !path.is_empty() && path != "/dev/null" {
                        paths.push(path.to_string());
                    }
                }
            }
        }
    }
    paths
}

fn title_from(prompt: &str) -> String {
    let line = prompt
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("New session");
    let mut title = line.trim().chars().take(80).collect::<String>();
    if line.trim().chars().count() > 80 {
        title.push('…');
    }
    title
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect::<String>() + "…"
}

fn same_path(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.replace('/', "\\")
            .eq_ignore_ascii_case(&b.replace('/', "\\"))
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::{MemoryStore, SecretStore, StoredSession};
    use crate::paths::AppPaths;
    use crate::RuntimeOptions;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn model_label_comes_from_the_saved_catalog() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(model_label(dir.path(), "anthropic/claude-opus-5.5"), "");
        std::fs::write(
            dir.path().join("models-cache.json"),
            r#"{"free":[{"id":"mistralai/mistral-nemo","name":"Mistral Nemo (openrouter)","provider":"openrouter"}],
                "premium":[{"id":"anthropic/claude-opus-5.5","name":"Claude Opus 5.5","provider":"anthropic"}],
                "providers":[{"id":"openai","models":[{"id":"openai:gpt-6","name":"GPT-6","provider":"openai"}]}]}"#,
        )
        .unwrap();
        assert_eq!(model_label(dir.path(), "anthropic/claude-opus-5.5"), "Claude Opus 5.5");
        assert_eq!(model_label(dir.path(), "mistralai/mistral-nemo"), "Mistral Nemo");
        assert_eq!(model_label(dir.path(), "openai:gpt-6"), "GPT-6");
        assert_eq!(model_label(dir.path(), "someone/else"), "");
    }
    #[tokio::test]
    async fn serikas_own_loop_plays_the_chats_persona() {
        let bodies = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = bodies.clone();
        let (base, _task) = crate::testsupport::spawn(move |request| {
            if request.path.ends_with("/api/chat/usage") {
                return crate::testsupport::Response {
                    status: 200,
                    content_type: "application/json",
                    body: r#"{"totalMessages":1,"dailyMessages":1,"plan":{"tier":{"key":"free","name":"Free"},"weekly":{"limit":10000,"used":1,"remaining":9999}}}"#.into(),
                };
            }
            seen.lock().unwrap().push(request.body.clone());
            crate::testsupport::Response {
                status: 200,
                content_type: "text/event-stream",
                body: "data: {\"content\":\"Done, nya.\"}\n\ndata: [DONE]\n\n".into(),
            }
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path().join("home")).unwrap();
        let mut config = crate::config::Config::default();
        config.api_base_url = base.clone();
        config.accounts_base_url = base;
        config.model = Some("deepseek/deepseek-v4.1-flash".into());
        let secrets = Arc::new(MemoryStore::new());
        secrets
            .save(&StoredSession {
                token: "t".into(),
                refresh_token: "r".into(),
                user_id: "u".into(),
                username: "noa".into(),
                email: "noa@example.com".into(),
                is_premium: false,
            })
            .unwrap();
        let runtime = Runtime::open_with(RuntimeOptions { paths, config, secrets }).unwrap();
        let mika = crate::persona::Persona { id: "c1".into(), name: "Mika".into(), personality: "Smug.".into(), ..Default::default() };
        let (rt, project) = (&runtime, dir.path().to_path_buf());
        let run = move |session: Option<String>, persona: Option<Option<crate::persona::Persona>>| {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            rt.run_task(TaskRequest {
                project: project.clone(),
                prompt: "Say hi".into(),
                session_id: session,
                model: None,
                permission: Some(PermissionMode::ReadOnly),
                yes: true,
                events: tx,
                cancel: CancellationToken::new(),
                attachments: Vec::new(),
                computer: false,
                persona,
            })
        };
        let first = run(None, Some(Some(mika.clone()))).await.unwrap();
        assert_eq!(runtime.sessions.persona(&first.session_id).unwrap(), Some(mika));
        // A run that says nothing about the persona (the CLI) keeps the chat's.
        run(Some(first.session_id.clone()), None).await.unwrap();
        run(Some(first.session_id.clone()), Some(None)).await.unwrap();
        let bodies = bodies.lock().unwrap();
        assert_eq!(bodies.len(), 3);
        for body in &bodies[..2] {
            assert!(body.contains("## Your character: Mika"), "{body}");
            assert!(body.contains("Serika Code's agent playing Mika, running on deepseek/deepseek-v4.1-flash"));
            assert!(body.contains("Permission mode: read_only"));
        }
        assert!(!bodies[2].contains("Your character"));
        assert!(bodies[2].contains("You are Serika"));
    }

    #[tokio::test]
    async fn edits_a_file_reviews_the_diff_and_resumes() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let (base, _task) = crate::testsupport::spawn(move |request| {
            if request.path.ends_with("/api/chat/usage") {
                return crate::testsupport::Response {
                    status: 200,
                    content_type: "application/json",
                    body: r#"{"totalMessages":1,"dailyMessages":1,"plan":{"tier":{"key":"free","name":"Free"},"weekly":{"limit":10000,"used":1,"remaining":9999}}}"#.into(),
                };
            }
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let content = match n {
                0 => "```serika-tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"hello.txt\"}}\n```",
                1 => "```serika-tool\n{\"name\":\"replace_in_file\",\"arguments\":{\"path\":\"hello.txt\",\"search\":\"hello\",\"replace\":\"hello world\"}}\n```",
                _ => "Updated hello.txt. The file now contains hello world.",
            };
            crate::testsupport::Response {
                status: 200,
                content_type: "text/event-stream",
                body: format!("data: {{\"content\":{}}}\n\ndata: [DONE]\n\n", serde_json::to_string(content).unwrap()),
            }
        })
        .await;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello.txt"), "hello\n").unwrap();
        let paths = AppPaths::under(dir.path().join("home")).unwrap();
        let mut config = crate::config::Config::default();
        config.api_base_url = base.clone();
        config.accounts_base_url = base;
        config.model = Some("deepseek/deepseek-v4.1-flash".into());
        let secrets = Arc::new(MemoryStore::new());
        secrets
            .save(&StoredSession {
                token: "test-token".into(),
                refresh_token: "test-refresh".into(),
                user_id: "u".into(),
                username: "noa".into(),
                email: "noa@example.com".into(),
                is_premium: false,
            })
            .unwrap();
        let runtime = Runtime::open_with(RuntimeOptions {
            paths,
            config,
            secrets,
        })
        .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome = runtime
            .run_task(TaskRequest {
                project: dir.path().to_path_buf(),
                prompt: "Change hello.txt to say hello world".into(),
                session_id: None,
                model: None,
                permission: Some(PermissionMode::Full),
                yes: true,
                events: tx,
                cancel: CancellationToken::new(),
                attachments: Vec::new(),
                computer: false,
                persona: None,
            })
            .await
            .unwrap();
        let body = std::fs::read_to_string(dir.path().join("hello.txt")).unwrap();
        assert_eq!(body, "hello world\n");
        assert!(outcome.finished);
        assert!(outcome.summary.contains("hello world"));
        let changes = runtime.sessions.changes(&outcome.session_id).unwrap();
        assert!(!changes.is_empty());
        assert!(changes[0].1.contains("+hello world") || changes[0].1.contains("hello world"));
        let messages = runtime.sessions.messages(&outcome.session_id).unwrap();
        assert!(messages.len() >= 4);

        let (tx2, _rx2) = tokio::sync::mpsc::unbounded_channel();
        let _ = rx.recv().await;
        let again = runtime
            .run_task(TaskRequest {
                project: dunce::canonicalize(dir.path()).unwrap(),
                prompt: "What does the file say now?".into(),
                session_id: Some(outcome.session_id.clone()),
                model: Some("deepseek/deepseek-v4.1-flash".into()),
                permission: Some(PermissionMode::ReadOnly),
                yes: true,
                events: tx2,
                cancel: CancellationToken::new(),
                attachments: Vec::new(),
                computer: false,
                persona: None,
            })
            .await
            .unwrap();
        assert_eq!(again.session_id, outcome.session_id);
        assert!(hits.load(Ordering::SeqCst) >= 4);
    }

    #[tokio::test]
    async fn refreshes_token_on_401_and_surfaces_usage_limit_429() {
        let step = Arc::new(AtomicUsize::new(0));
        let counter = step.clone();
        let (base, _task) = crate::testsupport::spawn(move |request| {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            if request.path.ends_with("/api/auth/refresh") {
                return crate::testsupport::Response {
                    status: 200,
                    content_type: "application/json",
                    body: r#"{"token":"fresh-token","refreshToken":"fresh-refresh"}"#.into(),
                };
            }
            if n == 0 {
                return crate::testsupport::Response {
                    status: 401,
                    content_type: "application/json",
                    body: r#"{"error":"expired"}"#.into(),
                };
            }
            crate::testsupport::Response {
                status: 429,
                content_type: "application/json",
                body: r#"{"error":"You've used this week's free allowance.","code":"WEEKLY_LIMIT_REACHED","limitReached":true,"limit":10000,"used":10000,"resetsAt":"2026-11-06T00:00:00.000Z"}"#.into(),
            }
        })
        .await;

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path().join("home")).unwrap();
        let mut config = crate::config::Config::default();
        config.api_base_url = base.clone();
        config.accounts_base_url = base;
        config.model = Some("deepseek/deepseek-v4.1-flash".into());
        let secrets = Arc::new(MemoryStore::new());
        secrets
            .save(&StoredSession {
                token: "stale-token".into(),
                refresh_token: "old-refresh".into(),
                user_id: "u".into(),
                username: "noa".into(),
                email: "noa@example.com".into(),
                is_premium: false,
            })
            .unwrap();
        let runtime = Runtime::open_with(RuntimeOptions {
            paths,
            config,
            secrets: secrets.clone(),
        })
        .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let err = runtime
            .run_task(TaskRequest {
                project: dir.path().to_path_buf(),
                prompt: "Run a task".into(),
                session_id: None,
                model: None,
                permission: Some(PermissionMode::ReadOnly),
                yes: true,
                events: tx,
                cancel: CancellationToken::new(),
                attachments: Vec::new(),
                computer: false,
                persona: None,
            })
            .await
            .err()
            .unwrap();
        assert!(matches!(err, Error::UsageLimit(_)));
        assert_eq!(err.exit_code(), 2);
        let saved = secrets.load().unwrap().unwrap();
        assert_eq!(saved.token, "fresh-token");
        assert_eq!(saved.refresh_token, "fresh-refresh");
    }

    /// Live (captures the screen in memory, never clicks): a Serika model calls
    /// computer_screenshot, the user allows Pilot, the frame is uploaded from memory, and the next
    /// model request carries it as an image attachment.
    /// `cargo test -p serika-runtime --lib live_serika_model -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_serika_model_sees_the_screen() {
        let chats = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let uploads = Arc::new(AtomicUsize::new(0));
        let (seen, uploaded) = (chats.clone(), uploads.clone());
        let (base, _task) = crate::testsupport::spawn(move |request| {
            if request.path.ends_with("/api/chat/usage") {
                return crate::testsupport::Response { status: 200, content_type: "application/json", body: "{}".into() };
            }
            if request.path.ends_with("/api/chat/attachments") {
                uploaded.fetch_add(1, Ordering::SeqCst);
                assert!(request.body.contains("screen.jpg"));
                return crate::testsupport::Response {
                    status: 200,
                    content_type: "application/json",
                    body: r#"{"url":"https://cdn.example/screen-1.jpg"}"#.into(),
                };
            }
            let n = {
                let mut list = seen.lock().unwrap();
                list.push(request.body.clone());
                list.len()
            };
            let content = if n == 1 {
                "<tool name=\"computer_screenshot\">\n</tool>"
            } else {
                "I can see your screen."
            };
            crate::testsupport::Response {
                status: 200,
                content_type: "text/event-stream",
                body: format!("data: {{\"content\":{}}}\n\ndata: [DONE]\n\n", serde_json::to_string(content).unwrap()),
            }
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path().join("home")).unwrap();
        let mut config = crate::config::Config::default();
        config.api_base_url = base.clone();
        config.accounts_base_url = base;
        config.model = Some("google/gemini-3-flash".into());
        let secrets = Arc::new(MemoryStore::new());
        secrets
            .save(&StoredSession {
                token: "t".into(),
                refresh_token: "r".into(),
                user_id: "u".into(),
                username: "noa".into(),
                email: "noa@example.com".into(),
                is_premium: false,
            })
            .unwrap();
        let runtime = Arc::new(Runtime::open_with(RuntimeOptions { paths, config, secrets }).unwrap());
        // The user presses "Allow control" in the Pilot bar.
        let answer = runtime.clone();
        runtime.computer.set_listener(Arc::new(move |event: serde_json::Value| {
            if event["kind"] == "approval" {
                let id = event["id"].as_str().unwrap_or("").to_string();
                let hub = answer.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    hub.approvals.resolve(&id, true);
                });
            }
        }));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome = runtime
            .run_task(TaskRequest {
                project: dir.path().to_path_buf(),
                prompt: "What is on my screen?".into(),
                session_id: None,
                model: None,
                permission: Some(PermissionMode::Standard),
                yes: false,
                events: tx,
                cancel: CancellationToken::new(),
                attachments: Vec::new(),
                computer: true,
                persona: None,
            })
            .await
            .unwrap();
        assert!(outcome.finished, "{}", outcome.summary);
        assert_eq!(uploads.load(Ordering::SeqCst), 1);
        let bodies = chats.lock().unwrap().clone();
        assert_eq!(bodies.len(), 2);
        let first: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
        let second: serde_json::Value = serde_json::from_str(&bodies[1]).unwrap();
        // Pilot's tools and instructions were offered, and the screenshot rode on the next request.
        let tools: Vec<String> = first["clientTools"].as_array().unwrap().iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_string()).collect();
        assert!(tools.contains(&"computer_click".to_string()));
        assert!(first["conversationHistory"][0]["content"].as_str().unwrap().contains("Serika Pilot"));
        assert_eq!(second["attachments"][0]["url"], "https://cdn.example/screen-1.jpg");
        assert!(second["message"].as_str().unwrap().contains("screenshot is attached"));
        println!("tool results message: {}", second["message"]);
        // Nothing of the screen is stored in the session.
        let stored = runtime.sessions.messages(&outcome.session_id).unwrap();
        assert!(stored.iter().all(|m| m.attachments.is_none()));
        // The run ended, so Pilot let go of the computer.
        assert!(!runtime.computer.is_armed());
    }

    /// Runs a scripted Pilot task against a loopback model server and returns every step's
    /// timing event. Input is dry (every wait happens, nothing is sent), the screen is
    /// captured in memory, and the "uploads" go to 127.0.0.1 only.
    async fn pilot_bench(advertise_inline: bool, script: Vec<&'static str>) -> Vec<serde_json::Value> {
        let script = Arc::new(script);
        let chats = Arc::new(AtomicUsize::new(0));
        let seen = chats.clone();
        let headers: &'static str = if advertise_inline { "X-Serika-Features: inline-images\r\n" } else { "" };
        let (base, _task) = crate::testsupport::spawn_with_headers(headers, move |request| {
            if request.path.ends_with("/api/chat/usage") {
                return crate::testsupport::Response { status: 200, content_type: "application/json", body: "{}".into() };
            }
            if request.path.ends_with("/api/chat/attachments") {
                return crate::testsupport::Response {
                    status: 200,
                    content_type: "application/json",
                    body: r#"{"url":"https://cdn.example/screen.jpg"}"#.into(),
                };
            }
            let n = seen.fetch_add(1, Ordering::SeqCst);
            let content = script.get(n).copied().unwrap_or("Done.");
            crate::testsupport::Response {
                status: 200,
                content_type: "text/event-stream",
                body: format!("data: {{\"content\":{}}}\n\ndata: [DONE]\n\n", serde_json::to_string(content).unwrap()),
            }
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path().join("home")).unwrap();
        let mut config = crate::config::Config::default();
        config.api_base_url = base.clone();
        config.accounts_base_url = base;
        config.model = Some("google/gemini-3-flash".into());
        let secrets = Arc::new(MemoryStore::new());
        secrets
            .save(&StoredSession {
                token: "t".into(),
                refresh_token: "r".into(),
                user_id: "u".into(),
                username: "noa".into(),
                email: "noa@example.com".into(),
                is_premium: false,
            })
            .unwrap();
        let runtime = Arc::new(Runtime::open_with(RuntimeOptions { paths, config, secrets }).unwrap());
        runtime.computer.set_dry_input(true);
        runtime.computer.set_excluded(true);
        let timings = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (answer, sink) = (runtime.clone(), timings.clone());
        runtime.computer.set_listener(Arc::new(move |event: serde_json::Value| {
            if event["kind"] == "approval" {
                let id = event["id"].as_str().unwrap_or("").to_string();
                let hub = answer.clone();
                std::thread::spawn(move || hub.approvals.resolve(&id, true));
            }
            if event["kind"] == "timing" {
                sink.lock().unwrap().push(event);
            }
        }));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome = runtime
            .run_task(TaskRequest {
                project: dir.path().to_path_buf(),
                prompt: "Pilot benchmark".into(),
                session_id: None,
                model: None,
                permission: Some(PermissionMode::Standard),
                yes: true,
                events: tx,
                cancel: CancellationToken::new(),
                attachments: Vec::new(),
                computer: true,
                persona: None,
            })
            .await
            .unwrap();
        assert!(outcome.finished, "{}", outcome.summary);
        let out = timings.lock().unwrap().clone();
        out
    }

    fn bench_summary(label: &str, steps: &[serde_json::Value]) {
        let keys = ["stepMs", "modelDoneMs", "actionMs", "settleMs", "captureMs", "encodeMs", "uploadMs", "frames", "frameBytes"];
        println!("\n== {label}: {} steps (round 1, with the one-time consent wait, left out of the mean) ==", steps.len());
        for step in steps {
            println!("{step}");
        }
        let rest: Vec<&serde_json::Value> = steps.iter().skip(1).collect();
        if rest.is_empty() {
            return;
        }
        let mean = |key: &str| rest.iter().map(|s| s[key].as_f64().unwrap_or(0.0)).sum::<f64>() / rest.len() as f64;
        let line: Vec<String> = keys.iter().map(|k| format!("{k}={:.0}", mean(k))).collect();
        println!("mean of steps 2..: {}", line.join(" "));
    }

    /// The scripted task: look, then click, type, press Enter, scroll and hover, one per reply.
    const BENCH_ONE_PER_REPLY: &[&str] = &[
        "<tool name=\"computer_screenshot\">\n</tool>",
        "<tool name=\"computer_click\">\n<x>300</x>\n<y>300</y>\n<label>Search box</label>\n</tool>",
        "<tool name=\"computer_type\">\n<text>hello world</text>\n<label>Search box</label>\n</tool>",
        "<tool name=\"computer_key\">\n<keys>enter</keys>\n</tool>",
        "<tool name=\"computer_scroll\">\n<x>600</x>\n<y>400</y>\n<dy>3</dy>\n</tool>",
        "<tool name=\"computer_move\">\n<x>900</x>\n<y>500</y>\n<label>Menu</label>\n</tool>",
        "Done.",
    ];

    /// Timing benchmark for one Pilot step, model latency excluded (loopback server).
    /// `cargo test -p serika-runtime --lib pilot_step_timing_bench -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn pilot_step_timing_bench() {
        let steps = pilot_bench(false, BENCH_ONE_PER_REPLY.to_vec()).await;
        bench_summary("one action per reply, upload path", &steps);
        let steps = pilot_bench(true, BENCH_ONE_PER_REPLY.to_vec()).await;
        bench_summary("one action per reply, inline images advertised", &steps);
        let batched = vec![
            BENCH_ONE_PER_REPLY[0],
            "<tool name=\"computer_click\">\n<x>300</x>\n<y>300</y>\n<label>Search box</label>\n</tool>\n<tool name=\"computer_type\">\n<text>hello world</text>\n</tool>\n<tool name=\"computer_key\">\n<keys>enter</keys>\n</tool>",
            "Done.",
        ];
        let steps = pilot_bench(true, batched).await;
        bench_summary("click + type + Enter in one reply, inline", &steps);
    }

    /// Live: the real model latency Pilot waits on, with the signed-in session. Two uploads of
    /// a synthetic 1440x900 frame (never the screen), then two tiny chats with a fast model:
    /// one with the frame, one without. With `SERIKA_PROBE_MODEL` to pick the model.
    /// `cargo test --release -p serika-runtime --lib live_api_latency_probe -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_api_latency_probe() {
        use crate::credentials::KeyringStore;
        let paths = AppPaths::resolve().unwrap();
        let mut config = crate::config::Config::load_or_create(&paths).unwrap();
        config.apply_env_overrides();
        let store = KeyringStore;
        let Some(mut session) = store.load().unwrap() else {
            println!("not signed in; skipped");
            return;
        };
        let client = crate::client::SerikaClient::new(&config.api_base_url, &config.accounts_base_url).unwrap();
        let wanted = std::env::var("SERIKA_PROBE_MODEL").unwrap_or_else(|_| "google/gemini-2.5-flash-lite".into());
        let catalog = client.models().await.unwrap();
        let model = if catalog.find(&wanted).is_some() {
            wanted
        } else {
            let flash: Vec<String> = catalog.all().map(|m| m.id.clone()).filter(|id| id.contains("flash")).collect();
            println!("{wanted} is not in the catalog; flash models: {flash:?}");
            flash.first().cloned().expect("a flash model")
        };
        // A synthetic "screen": light background, a title bar, gray rows of "text", a big blue box.
        let (w, h) = (1440u32, 900u32);
        let mut rgb = vec![245u8; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 3) as usize;
                let px: [u8; 3] = if y < 40 {
                    [40, 44, 52]
                } else if (500..900).contains(&x) && (200..600).contains(&y) {
                    [30, 90, 220]
                } else if y % 28 < 10 && x % 180 < 150 && x > 60 && (x * 7 + y * 13) % 11 < 8 {
                    [120, 120, 128]
                } else {
                    [245, 245, 247]
                };
                rgb[i..i + 3].copy_from_slice(&px);
            }
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 72)
            .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        println!("model {model}; synthetic frame {} KB", jpeg.len() / 1024);
        let mut url = String::new();
        for i in 0..2 {
            let t = std::time::Instant::now();
            let result = match client.upload_image_bytes(&session.token, "screen.jpg", jpeg.clone()).await {
                Err(Error::Auth(_)) => {
                    session = refresh_session(&client, session.clone()).await.unwrap();
                    store.save(&session).unwrap();
                    client.upload_image_bytes(&session.token, "screen.jpg", jpeg.clone()).await
                }
                other => other,
            };
            url = result.unwrap();
            println!("upload {i}: {:.0} ms", crate::computer::ms_since(t));
        }
        println!("server features after upload: inline-images = {:?}", client.supports(crate::client::FEATURE_INLINE_IMAGES));
        for (label, images) in [("with the frame", vec![url.clone()]), ("text only", Vec::new())] {
            let t = std::time::Instant::now();
            let first = std::sync::Mutex::new(None::<f64>);
            let reply = client
                .chat_with_hooks(
                    &session.token,
                    &model,
                    "Answer in one word: what colour is the big box in the image? If there is no image, answer OK.",
                    &[],
                    &images,
                    &[],
                    true,
                    &CancellationToken::new(),
                    |_| {},
                    |_| {},
                    |_| {
                        first.lock().unwrap().get_or_insert(crate::computer::ms_since(t));
                    },
                    |_| {},
                )
                .await
                .unwrap();
            println!(
                "chat {label}: first token {:.0} ms, done {:.0} ms, reply {:?}",
                first.lock().unwrap().unwrap_or(-1.0),
                crate::computer::ms_since(t),
                reply.text.trim()
            );
        }
    }

    #[test]
    fn old_pilot_results_lose_their_stale_screenshot_lines() {
        let result = "Tool results:\n[computer_click] ok\nClicked at (10, 20). Screenshot 1280x720: x and y in every computer tool are pixels in this image. Mouse pointer at (10, 20).\n(The 1280x720 screenshot is attached to this message.)\n\n";
        let mut history = vec![
            ChatTurn { role: "user".into(), content: result.into(), attachments: Vec::new() },
            ChatTurn { role: "assistant".into(), content: "Screenshot 1280x720: x and y in every computer tool are pixels in this image.".into(), attachments: Vec::new() },
        ];
        trim_pilot_history(&mut history);
        let trimmed = &history[0].content;
        assert!(!trimmed.contains("is attached"), "{trimmed}");
        assert!(trimmed.contains("Clicked at (10, 20). (Screenshot 1280x720, no longer attached.) Mouse pointer"), "{trimmed}");
        assert!(trimmed.ends_with("\n\n"));
        // Only tool results are touched, and a second pass changes nothing (stable prefix).
        assert!(history[1].content.contains("x and y in every"));
        let once = history[0].content.clone();
        trim_pilot_history(&mut history);
        assert_eq!(history[0].content, once);
    }

    #[test]
    fn the_tap_hands_over_pilot_calls_in_order_until_another_tool_comes() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tap = StreamTap::new(Some(tx));
        tap.raw("<tool name=\"computer_click\">\n<x>1</x>\n<y>2</y>\n</tool>\n<tool name=\"computer_type\">\n<text>a</text>\n");
        assert_eq!(rx.try_recv().unwrap().name, "computer_click");
        assert!(rx.try_recv().is_err(), "the type call is not complete yet");
        tap.raw("</tool>\n<tool name=\"read_file\">\n<path>a</path>\n</tool>\n<tool name=\"computer_key\">\n<keys>enter</keys>\n</tool>");
        assert_eq!(rx.try_recv().unwrap().name, "computer_type");
        // read_file is not Pilot's: it and everything after it wait for the end of the reply.
        assert!(rx.try_recv().is_err());
        tap.close();
        assert!(lock(&tap.first_call).is_some() && lock(&tap.first_token).is_some());
        assert_eq!(*lock(&tap.early_ran), 2);
    }

    /// A Pilot call runs while the rest of the reply is still streaming: the overlay_clear
    /// event comes before the server finishes the reply.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pilot_call_runs_before_the_reply_ends() {
        let started = std::time::Instant::now();
        let ends = Arc::new(std::sync::Mutex::new(None::<std::time::Duration>));
        let chats = Arc::new(AtomicUsize::new(0));
        let (seen, ended) = (chats.clone(), ends.clone());
        let (base, _task) = crate::testsupport::spawn_streaming("", move |request| {
            use crate::testsupport::Chunk;
            if request.path.ends_with("/api/chat/usage") {
                return (200, "application/json", vec![Chunk { delay_ms: 0, body: "{}".into() }]);
            }
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                let call = serde_json::to_string("<tool name=\"overlay_clear\">\n</tool>\nAnd some more words after it.").unwrap();
                return (200, "text/event-stream", vec![
                    Chunk { delay_ms: 0, body: format!("data: {{\"content\":{call}}}\n\n") },
                    Chunk { delay_ms: 1800, body: "data: [DONE]\n\n".into() },
                ]);
            }
            *ended.lock().unwrap() = Some(started.elapsed());
            (200, "text/event-stream", vec![Chunk { delay_ms: 0, body: "data: {\"content\":\"Done.\"}\n\ndata: [DONE]\n\n".into() }])
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path().join("home")).unwrap();
        let mut config = crate::config::Config::default();
        config.api_base_url = base.clone();
        config.accounts_base_url = base;
        config.model = Some("google/gemini-3-flash".into());
        let secrets = Arc::new(MemoryStore::new());
        secrets
            .save(&StoredSession {
                token: "t".into(),
                refresh_token: "r".into(),
                user_id: "u".into(),
                username: "noa".into(),
                email: "noa@example.com".into(),
                is_premium: false,
            })
            .unwrap();
        let runtime = Arc::new(Runtime::open_with(RuntimeOptions { paths, config, secrets }).unwrap());
        runtime.computer.set_dry_input(true);
        let cleared = Arc::new(std::sync::Mutex::new(None::<std::time::Duration>));
        let (answer, first_clear) = (runtime.clone(), cleared.clone());
        runtime.computer.set_listener(Arc::new(move |event: serde_json::Value| {
            if event["kind"] == "approval" {
                let id = event["id"].as_str().unwrap_or("").to_string();
                let hub = answer.clone();
                std::thread::spawn(move || hub.approvals.resolve(&id, true));
            }
            if event["kind"] == "overlayClear" {
                first_clear.lock().unwrap().get_or_insert(started.elapsed());
            }
        }));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome = runtime
            .run_task(TaskRequest {
                project: dir.path().to_path_buf(),
                prompt: "clear the drawing".into(),
                session_id: None,
                model: None,
                permission: Some(PermissionMode::Standard),
                yes: true,
                events: tx,
                cancel: CancellationToken::new(),
                attachments: Vec::new(),
                computer: true,
                persona: None,
            })
            .await
            .unwrap();
        assert!(outcome.finished, "{}", outcome.summary);
        assert_eq!(chats.load(Ordering::SeqCst), 2, "the call ran once, and its result went back once");
        let cleared = cleared.lock().unwrap().expect("overlay_clear ran");
        let reply_end = ends.lock().unwrap().expect("second request");
        assert!(cleared + std::time::Duration::from_millis(500) < reply_end, "ran at {cleared:?}, reply ended at {reply_end:?}");
        // The result is stored once.
        let stored = runtime.sessions.messages(&outcome.session_id).unwrap();
        let results: Vec<_> = stored.iter().filter(|m| m.content.starts_with("Tool results:")).collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].content.matches("[overlay_clear]").count(), 1, "{}", results[0].content);
    }

    #[test]
    fn a_promise_is_not_a_finished_answer() {
        assert!(promises_to_act("The tool block got cut off. Let me retry it."));
        assert!(promises_to_act("I'll split the HTML into two writes. First the head and body:"));
        assert!(promises_to_act(
            "The tool works. The issue was the length. Let me append the rest of the content in chunks.\n\nLet me append the script part to the existing file:"
        ));
        assert!(!promises_to_act("Which do you prefer?"));
        assert!(!promises_to_act("Wrote index.html. Drag to rotate the fish."));
        assert!(!promises_to_act("Wrote index.html. Let me know if you want a different color."));
    }

    #[tokio::test]
    async fn a_promise_without_a_tool_does_not_end_the_turn() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let (base, _task) = crate::testsupport::spawn(move |request| {
            if request.path.ends_with("/api/chat/usage") {
                return crate::testsupport::Response {
                    status: 200,
                    content_type: "application/json",
                    body: r#"{"totalMessages":1,"dailyMessages":1,"plan":{"tier":{"key":"free","name":"Free"},"weekly":{"limit":10000,"used":1,"remaining":9999}}}"#.into(),
                };
            }
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let content = match n {
                0 => "The tool block got cut off. Let me retry it.",
                1 => "```serika-tool\n{\"name\":\"write_file\",\"arguments\":{\"path\":\"hello.txt\",\"content\":\"hello from the retry\\n\"}}\n```",
                _ => "Wrote hello.txt.",
            };
            crate::testsupport::Response {
                status: 200,
                content_type: "text/event-stream",
                body: format!(
                    "data: {{\"content\":{}}}\n\ndata: [DONE]\n\n",
                    serde_json::to_string(content).unwrap()
                ),
            }
        })
        .await;

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path().join("home")).unwrap();
        let mut config = crate::config::Config::default();
        config.api_base_url = base.clone();
        config.accounts_base_url = base;
        config.model = Some("upstage/solar-mini4".into());
        let secrets = Arc::new(MemoryStore::new());
        secrets
            .save(&StoredSession {
                token: "test-token".into(),
                refresh_token: "test-refresh".into(),
                user_id: "u".into(),
                username: "noa".into(),
                email: "noa@example.com".into(),
                is_premium: false,
            })
            .unwrap();
        let runtime = Runtime::open_with(RuntimeOptions {
            paths,
            config,
            secrets,
        })
        .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome = runtime
            .run_task(TaskRequest {
                project: dir.path().to_path_buf(),
                prompt: "make a file".into(),
                session_id: None,
                model: None,
                permission: Some(PermissionMode::Full),
                yes: true,
                events: tx,
                cancel: CancellationToken::new(),
                attachments: Vec::new(),
                computer: false,
                persona: None,
            })
            .await
            .unwrap();
        assert!(outcome.finished);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
            "hello from the retry\n"
        );
        assert!(hits.load(Ordering::SeqCst) >= 3);
    }
}
