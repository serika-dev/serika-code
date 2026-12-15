use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::credentials::StoredSession;
use crate::error::{Error, Result};
use crate::model::{AccountProfile, ModelCatalog, UsageLimitBody, UsageSnapshot};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub struct SerikaClient {
    http: reqwest::Client,
    pub api_base: String,
    pub accounts_base: String,
    /// What the server said it supports (`x-serika-features`), once a chat response came back.
    /// None until then. Older servers send no header: then it is an empty list.
    features: std::sync::Arc<std::sync::RwLock<Option<Vec<String>>>>,
}

/// The server takes screenshots inline in the chat request (`inlineImages`), so Serika
/// Pilot can skip the separate upload round trip.
pub const FEATURE_INLINE_IMAGES: &str = "inline-images";

#[derive(Debug, Clone)]
pub struct ChatTurn {
    pub role: String,
    pub content: String,
    /// Server URLs of images attached to this turn.
    pub attachments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SseItem {
    Content(String),
    /// Native tool calls the model made, streamed back for this app to run.
    ToolCalls(Vec<crate::protocol::ToolCall>),
    Reasoning(String),
    /// The provider stopped because it hit its output limit.
    Limit,
    /// A desktop run id. The body can be reattached when Cloudflare closes it.
    Run(String),
    /// The run is gone.
    Idle,
    /// An SSE comment or keepalive. It keeps the connection up and carries no text.
    Ping,
    Done,
    Error(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatReply {
    pub text: String,
    /// Tools the model called natively (see `protocol::native_tool_schemas`).
    pub tool_calls: Vec<crate::protocol::ToolCall>,
    /// The reply stopped early: the provider hit its output limit, or the
    /// stream went quiet or closed before it finished.
    pub truncated: bool,
}

#[derive(Debug)]
pub enum LoginOutcome {
    SignedIn(StoredSession),
    NeedsSecondFactor { message: String },
}

impl SerikaClient {
    pub fn new(api_base: impl Into<String>, accounts_base: impl Into<String>) -> Result<Self> {
        // Drop idle connections before the server (or a proxy) closes them, so the next
        // message never starts on a dead socket.
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(20))
            .build()?;
        Ok(Self {
            http,
            api_base: api_base.into().trim_end_matches('/').to_string(),
            accounts_base: accounts_base.into().trim_end_matches('/').to_string(),
            features: Default::default(),
        })
    }

    /// Whether the server supports `feature`: None while unknown (no chat response yet).
    pub fn supports(&self, feature: &str) -> Option<bool> {
        let known = self.features.read().unwrap_or_else(|e| e.into_inner());
        known.as_ref().map(|list| list.iter().any(|f| f == feature))
    }

    /// Remember the features a Serika API response advertised.
    fn learn_features(&self, headers: &reqwest::header::HeaderMap) {
        let list = parse_features(headers.get("x-serika-features").and_then(|v| v.to_str().ok()).unwrap_or(""));
        *self.features.write().unwrap_or_else(|e| e.into_inner()) = Some(list);
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub async fn models(&self) -> Result<ModelCatalog> {
        let value = self.get_json(&self.api("/api/chat/models"), None).await?;
        Ok(serde_json::from_value(value)?)
    }

    pub async fn usage(&self, token: &str) -> Result<UsageSnapshot> {
        let value = self
            .get_json(&self.api("/api/chat/usage"), Some(token))
            .await?;
        Ok(serde_json::from_value(value)?)
    }

    pub async fn account(&self, token: &str) -> Result<AccountProfile> {
        let value = self
            .get_json(&self.accounts("/api/user/me"), Some(token))
            .await?;
        AccountProfile::from_value(&value)
            .ok_or_else(|| Error::msg("account response was missing a user"))
    }

    /// Download a public https resource, such as an account avatar. Caps the body at 2 MB.
    pub async fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let allowed = url.starts_with("https://")
            || url.starts_with("http://127.0.0.1")
            || url.starts_with("http://localhost");
        if !allowed {
            return Err(Error::msg("refusing to download a non-https URL"));
        }
        let response = self
            .http
            .get(url)
            .timeout(Duration::from_secs(20))
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::msg(format!("download failed ({status})")));
        }
        let bytes = response.bytes().await?;
        if bytes.len() > 2_000_000 {
            return Err(Error::msg("download is larger than 2 MB"));
        }
        Ok(bytes.to_vec())
    }

    pub async fn login_password(
        &self,
        email: &str,
        password: &str,
        two_factor: Option<&str>,
    ) -> Result<LoginOutcome> {
        let mut body = json!({
            "email": email,
            "password": password,
            "rememberMe": true,
            "productId": "serika-code",
        });
        if let Some(code) = two_factor {
            body["twoFactorCode"] = json!(code);
        }
        self.finish_login(self.post_auth("/api/auth/login", body).await?)
    }

    pub async fn register(
        &self,
        username: &str,
        email: &str,
        password: &str,
        date_of_birth: &str,
    ) -> Result<LoginOutcome> {
        let body = json!({
            "username": username,
            "email": email,
            "password": password,
            "dateOfBirth": date_of_birth,
            "rememberMe": true,
            "productId": "serika-code",
        });
        self.finish_login(self.post_auth("/api/auth/register", body).await?)
    }

    /// Public artwork behind the accounts sign-in screen: `(artist, image url)`.
    pub async fn random_auth_background(&self) -> Result<(String, String)> {
        let value = self
            .get_json(&self.accounts("/api/auth/random-bg"), None)
            .await?;
        let data = value.get("data").unwrap_or(&value);
        let url = data
            .get("url")
            .and_then(|item| item.as_str())
            .filter(|url| url.starts_with("https://"))
            .ok_or_else(|| Error::msg("auth background had no image"))?;
        let artist = data
            .get("tags")
            .and_then(|tags| tags.as_array())
            .and_then(|tags| {
                tags.iter().find_map(|tag| {
                    let kind = tag.get("type").and_then(|item| item.as_str())?;
                    if kind == "artist" {
                        tag.get("name").and_then(|item| item.as_str()).map(str::to_string)
                    } else {
                        None
                    }
                })
            })
            .or_else(|| {
                data.get("user")
                    .and_then(|user| user.get("username"))
                    .and_then(|item| item.as_str())
                    .map(str::to_string)
            })
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Unknown artist".to_string());
        Ok((artist, url.to_string()))
    }

    pub async fn request_magic_link(&self, email: &str) -> Result<String> {
        let value = self
            .post_auth("/api/auth/magic-link", json!({ "email": email }))
            .await?;
        if let Some(message) = value.get("error").and_then(value_message) {
            return Err(Error::Auth(message));
        }
        Ok(value
            .get("message")
            .and_then(|item| item.as_str())
            .unwrap_or("If an account with email sign-in exists for this address, a link was sent.")
            .to_string())
    }

    pub async fn consume_magic_link(
        &self,
        token: &str,
        two_factor: Option<&str>,
    ) -> Result<LoginOutcome> {
        let mut body = json!({ "token": token, "rememberMe": true });
        if let Some(code) = two_factor {
            body["twoFactorCode"] = json!(code);
        }
        self.finish_login(self.post_auth("/api/auth/magic-link/consume", body).await?)
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<(String, String)> {
        let value = self
            .post_auth(
                "/api/auth/refresh",
                json!({ "refreshToken": refresh_token }),
            )
            .await?;
        let token = value
            .get("token")
            .and_then(|item| item.as_str())
            .ok_or_else(|| Error::Auth(message_of(&value)))?
            .to_string();
        let refresh = value
            .get("refreshToken")
            .and_then(|item| item.as_str())
            .unwrap_or(refresh_token)
            .to_string();
        Ok((token, refresh))
    }

    /// `POST /api/auth/logout` revokes the session stored in the `auth_token` cookie.
    /// The route does not read `x-auth-token`, so the cookie is how a native client targets one session.
    pub async fn logout(&self, token: &str) -> Result<()> {
        let url = self.accounts("/api/auth/logout");
        let response = self
            .http
            .post(url)
            .headers(common_headers(Some(token)))
            .header("cookie", format!("auth_token={token}"))
            .timeout(Duration::from_secs(20))
            .send()
            .await?;
        let status = response.status();
        if status.is_success() || status.as_u16() == 401 {
            return Ok(());
        }
        let text = response.text().await.unwrap_or_default();
        Err(Error::Auth(redact(&text)))
    }

    /// Upload one image the way the web app does. Returns the URL the server will serve it from.
    pub async fn upload_image(&self, token: &str, file: &crate::attachments::Attachment) -> Result<String> {
        let bytes = tokio::fs::read(&file.path).await?;
        self.upload_image_bytes(token, &file.name, bytes).await
    }

    /// Upload an image that only exists in memory (Serika Pilot's screenshots never touch disk).
    pub async fn upload_image_bytes(&self, token: &str, name: &str, bytes: Vec<u8>) -> Result<String> {
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(name.to_string())
            .mime_str(crate::attachments::mime_for(name))
            .map_err(|err| Error::msg(err.to_string()))?;
        let form = reqwest::multipart::Form::new().part("file", part);
        let response = self
            .http
            .post(self.api("/api/chat/attachments"))
            .headers(common_headers(Some(token)))
            .multipart(form)
            .timeout(Duration::from_secs(120))
            .send()
            .await?;
        let status = response.status();
        if status.is_success() {
            self.learn_features(response.headers());
        }
        let text = response.text().await.unwrap_or_default();
        if matches!(status.as_u16(), 404 | 405 | 501) {
            return Err(Error::msg("Image uploads are not available on this Serika server yet."));
        }
        if !status.is_success() {
            return Err(error_from_status(status.as_u16(), &text));
        }
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        value
            .get("url")
            .and_then(|url| url.as_str())
            .map(str::to_string)
            .ok_or_else(|| Error::msg("the server did not return an image address"))
    }

    pub async fn chat(
        &self,
        token: &str,
        model_id: &str,
        message: &str,
        history: &[ChatTurn],
        attachments: &[String],
        stream: bool,
        cancel: &CancellationToken,
        on_content: impl FnMut(&str),
        on_reasoning: impl FnMut(&str),
    ) -> Result<ChatReply> {
        self.chat_with_tools(token, model_id, message, history, attachments, &[], stream, cancel, on_content, on_reasoning)
            .await
    }

    /// `chat_with_hooks` without the raw-text and native-call hooks.
    #[allow(clippy::too_many_arguments)]
    pub async fn chat_with_tools(
        &self,
        token: &str,
        model_id: &str,
        message: &str,
        history: &[ChatTurn],
        attachments: &[String],
        client_tools: &[Value],
        stream: bool,
        cancel: &CancellationToken,
        on_content: impl FnMut(&str),
        on_reasoning: impl FnMut(&str),
    ) -> Result<ChatReply> {
        self.chat_with_hooks(
            token, model_id, message, history, attachments, client_tools, stream, cancel, on_content, on_reasoning,
            |_| {}, |_| {},
        )
        .await
    }

    /// `chat`, offering the model this app's tools (`clientTools`). A model that calls one
    /// natively gets the call back in `ChatReply::tool_calls`.
    ///
    /// `on_raw` gets every piece of reply text as it arrives, think blocks and tool tags
    /// included (the agent loop runs a Pilot call as soon as its closing tag is in), and
    /// `on_calls` gets native tool calls the moment their event arrives.
    ///
    /// An attachment that is a `data:` URL travels inline (`inlineImages`); only send those
    /// when [`Self::supports`] says the server takes them ([`FEATURE_INLINE_IMAGES`]).
    #[allow(clippy::too_many_arguments)]
    pub async fn chat_with_hooks(
        &self,
        token: &str,
        model_id: &str,
        message: &str,
        history: &[ChatTurn],
        attachments: &[String],
        client_tools: &[Value],
        stream: bool,
        cancel: &CancellationToken,
        mut on_content: impl FnMut(&str),
        mut on_reasoning: impl FnMut(&str),
        mut on_raw: impl FnMut(&str),
        mut on_calls: impl FnMut(&[crate::protocol::ToolCall]),
    ) -> Result<ChatReply> {
        let image_list = |urls: &[String]| -> Vec<Value> {
            urls.iter().map(|url| json!({ "url": url, "type": "image" })).collect()
        };
        let history_json: Vec<Value> = history
            .iter()
            .map(|turn| {
                let mut item = json!({ "role": turn.role, "content": turn.content });
                if !turn.attachments.is_empty() {
                    item["attachments"] = Value::Array(image_list(&turn.attachments));
                }
                item
            })
            .collect();
        // Temporary chats are still metered by usageMeter.assertCanChat. They are not
        // stored in the user's chat.serika.dev history. mcp is disabled because those
        // connectors run on the server; local tools are executed by this process.
        let mut body = json!({
            "message": message,
            "modelID": model_id,
            "stream": stream,
            "temporary": true,
            "conversationHistory": history_json,
            "webSearch": false,
            "deepResearch": false,
            "mcp": false,
            "imageRequest": false,
        });
        let (inline, hosted): (Vec<String>, Vec<String>) =
            attachments.iter().cloned().partition(|url| url.starts_with("data:"));
        if !hosted.is_empty() {
            body["attachments"] = Value::Array(image_list(&hosted));
        }
        if !inline.is_empty() {
            body["inlineImages"] =
                Value::Array(inline.iter().map(|data| json!({ "data": data, "type": "image" })).collect());
        }
        if !client_tools.is_empty() {
            body["clientTools"] = Value::Array(client_tools.to_vec());
        }
        let url = self.api("/api/chat/message");
        let mut request = self
            .http
            .post(url)
            .headers(stream_headers(Some(token)))
            .json(&body);
        // A streamed reply has no deadline: it lasts as long as the model writes, and a dead
        // stream is caught by the quiet check below. Only a one-piece answer gets a cap.
        if !stream {
            request = request.timeout(Duration::from_secs(600));
        }
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            response = send_retrying(request) => response?,
        };
        let status = response.status();
        if status.is_success() {
            self.learn_features(response.headers());
        }
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(error_from_status(status.as_u16(), &text));
        }
        // Cloudflare's free plan closes a proxied response around 100 seconds.
        // A desktop run id lets us drop this socket and attach again, instead of
        // waiting on dots until that timeout kills the reply.
        const CF_BUDGET: Duration = Duration::from_secs(85);
        let mut pending_bytes = Vec::new();
        let mut buffer = String::new();
        let mut full = String::new();
        let mut splitter = crate::protocol::ThinkStreamSplitter::new();
        let mut truncated = false;
        let mut saw_sse = false;
        let mut run_id: Option<String> = None;
        let mut after: u64 = 0;
        let mut first = Some(response);
        let mut polls = 0u32;
        // The server pings an open stream every few seconds (a `: ping` comment). Once we
        // have seen one, a stream that goes quiet for much longer than that is dead, and is
        // given up on quickly instead of after minutes.
        let mut server_pings = false;
        let mut native_calls: Vec<crate::protocol::ToolCall> = Vec::new();
        loop {
            let current = if let Some(opened) = first.take() {
                opened
            } else {
                let Some(id) = run_id.clone() else {
                    truncated = true;
                    break;
                };
                polls += 1;
                if polls > 20 {
                    truncated = true;
                    break;
                }
                match self.open_run(token, &id, after, cancel).await {
                    Ok(opened) => opened,
                    Err(_) if full.trim().is_empty() => {
                        return Err(Error::msg("Serika closed the reply before any text arrived."));
                    }
                    Err(_) => {
                        truncated = true;
                        break;
                    }
                }
            };
            let mut incoming = current.bytes_stream();
            buffer.clear();
            pending_bytes.clear();
            let mut heard = tokio::time::Instant::now();
            let opened_at = heard;
            let mut frames = 0u64;
            let mut resume = false;
            let mut stop = false;
            loop {
                let quiet = if !stream {
                    Duration::from_secs(600)
                } else if server_pings {
                    Duration::from_secs(45)
                } else if full.is_empty() {
                    Duration::from_secs(180)
                } else {
                    Duration::from_secs(75)
                };
                // A pinged stream is not closed by Cloudflare, so it is never dropped on purpose.
                let budget = run_id.is_some() && stream && !server_pings;
                let next = tokio::select! {
                    _ = cancel.cancelled() => return Err(Error::Cancelled),
                    _ = tokio::time::sleep_until(heard + quiet) => {
                        if run_id.is_some() && stream {
                            resume = true;
                        } else if full.trim().is_empty() {
                            return Err(Error::msg("Serika stopped sending the reply before any text arrived."));
                        } else {
                            truncated = true;
                        }
                        break;
                    }
                    _ = tokio::time::sleep_until(opened_at + CF_BUDGET), if budget => {
                        resume = true;
                        break;
                    }
                    chunk = incoming.next() => chunk,
                };
                let Some(chunk) = next else {
                    if run_id.is_some() && stream && frames > 0 {
                        resume = true;
                    } else if frames == 0 && run_id.is_some() {
                        truncated = true;
                    }
                    break;
                };
                let bytes = match chunk {
                    Ok(bytes) => bytes,
                    Err(_) if run_id.is_some() && stream => {
                        resume = true;
                        break;
                    }
                    Err(_) if !full.trim().is_empty() => {
                        truncated = true;
                        break;
                    }
                    Err(err) => return Err(err.into()),
                };
                heard = tokio::time::Instant::now();
                trace_stream(&bytes);
                pending_bytes.extend_from_slice(&bytes);
                append_utf8(&mut pending_bytes, &mut buffer);
                let drained = take_sse(&mut buffer);
                // `after` counts stored frames only. A keepalive comment is not
                // stored, and one frame can carry both text and a length stop.
                frames += u64::try_from(drained.items.len()).unwrap_or(0);
                after += drained.cursor;
                server_pings |= drained.comments > 0;
                for item in drained.items {
                    match item {
                        SseItem::Content(text) => {
                            saw_sse = true;
                            on_raw(&text);
                            full.push_str(&text);
                            splitter.feed(&text, &mut on_content, &mut on_reasoning);
                        }
                        SseItem::Reasoning(text) => {
                            saw_sse = true;
                            on_reasoning(&text);
                        }
                        SseItem::Run(id) => run_id = Some(id),
                        SseItem::ToolCalls(calls) => {
                            on_calls(&calls);
                            native_calls.extend(calls);
                        }
                        SseItem::Ping => {}
                        SseItem::Idle => {
                            truncated = true;
                            stop = true;
                            break;
                        }
                        SseItem::Limit => truncated = true,
                        SseItem::Done => {
                            splitter.flush(&mut on_content, &mut on_reasoning);
                            return Ok(ChatReply { text: full, tool_calls: native_calls, truncated });
                        }
                        SseItem::Error(message) => {
                            if full.trim().is_empty() {
                                return Err(Error::msg(message));
                            }
                            truncated = true;
                            stop = true;
                            break;
                        }
                    }
                }
                if stop {
                    break;
                }
            }
            if !resume || !stream {
                break;
            }
        }
        if !pending_bytes.is_empty() {
            buffer.push_str(&String::from_utf8_lossy(&pending_bytes));
        }
        splitter.flush(&mut on_content, &mut on_reasoning);
        if !saw_sse && !buffer.trim().is_empty() {
            if let Ok(value) = serde_json::from_str::<Value>(&buffer) {
                if value.get("error").is_some() {
                    return Err(Error::msg(message_of(&value)));
                }
                for r_key in ["reasoning", "reasoning_content", "thinking", "thought"] {
                    if let Some(r_txt) = value.get(r_key).and_then(|item| item.as_str()) {
                        if !r_txt.trim().is_empty() {
                            on_reasoning(r_txt);
                            break;
                        }
                    }
                }
                if let Some(content) = value.get("content").and_then(|item| item.as_str()) {
                    let mut json_splitter = crate::protocol::ThinkStreamSplitter::new();
                    json_splitter.feed(content, &mut on_content, &mut on_reasoning);
                    json_splitter.flush(&mut on_content, &mut on_reasoning);
                    return Ok(ChatReply {
                        text: content.to_string(),
                        tool_calls: Vec::new(),
                        truncated: is_length_stop(&value),
                    });
                }
            }
        }
        if full.trim().is_empty() && native_calls.is_empty() {
            return Err(Error::msg("Serika closed the reply before any text arrived."));
        }
        // [DONE] already returned above. Reaching here after SSE text means
        // the stream closed or went quiet first.
        Ok(ChatReply {
            text: full,
            truncated: (truncated || saw_sse) && native_calls.is_empty(),
            tool_calls: native_calls,
        })
    }

    /// Reattach to a desktop run after Cloudflare closes the first stream.
    async fn open_run(
        &self,
        token: &str,
        run_id: &str,
        after: u64,
        cancel: &CancellationToken,
    ) -> Result<reqwest::Response> {
        let url = self.api(&format!("/api/chat/runs/{run_id}/live?after={after}"));
        let request = self
            .http
            .get(url)
            .headers(stream_headers(Some(token)))
            .timeout(Duration::from_secs(100));
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            response = send_retrying(request) => response?,
        };
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(error_from_status(status.as_u16(), &text));
        }
        Ok(response)
    }

    fn api(&self, path: &str) -> String {
        format!("{}{}", self.api_base, path)
    }

    fn accounts(&self, path: &str) -> String {
        format!("{}{}", self.accounts_base, path)
    }

    async fn get_json(&self, url: &str, token: Option<&str>) -> Result<Value> {
        let response = send_retrying(
            self.http
                .get(url)
                .headers(common_headers(token))
                .timeout(Duration::from_secs(30)),
        )
        .await?;
        decode_json(response).await
    }

    async fn post_auth(&self, path: &str, body: Value) -> Result<Value> {
        let response = send_retrying(
            self.http
                .post(self.accounts(path))
                .headers(common_headers(None))
                .json(&body)
                .timeout(Duration::from_secs(30)),
        )
        .await?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::String(text.clone()));
        if status.as_u16() == 403
            && value.get("code").and_then(|c| c.as_str()) == Some("TWO_FACTOR_REQUIRED")
        {
            return Ok(value);
        }
        if !status.is_success() {
            return Err(error_from_status(status.as_u16(), &text));
        }
        Ok(value)
    }

    fn finish_login(&self, value: Value) -> Result<LoginOutcome> {
        if value.get("code").and_then(|code| code.as_str()) == Some("TWO_FACTOR_REQUIRED") {
            return Ok(LoginOutcome::NeedsSecondFactor {
                message: message_of(&value),
            });
        }
        let token = value
            .get("token")
            .and_then(|item| item.as_str())
            .unwrap_or("");
        let refresh = value
            .get("refreshToken")
            .and_then(|item| item.as_str())
            .unwrap_or("");
        let profile = value.get("user").and_then(AccountProfile::from_value);
        if token.is_empty() || refresh.is_empty() || profile.is_none() {
            return Err(Error::Auth(message_of(&value)));
        }
        let profile = profile.unwrap();
        Ok(LoginOutcome::SignedIn(StoredSession {
            token: token.to_string(),
            refresh_token: refresh.to_string(),
            user_id: profile.id,
            username: profile.username,
            email: profile.email,
            is_premium: profile.is_premium,
        }))
    }
}

/// `SERIKA_TRACE_STREAM=1` appends every raw byte of a reply stream to
/// `serika-stream.log` in the temp folder, to see exactly what the server sent.
/// `SERIKA_TRACE_STREAM=<path>` writes there instead. Off by default.
fn trace_stream(bytes: &[u8]) {
    let Ok(target) = std::env::var("SERIKA_TRACE_STREAM") else { return };
    if target.is_empty() || target == "0" {
        return;
    }
    let path = if target == "1" {
        std::env::temp_dir().join("serika-stream.log")
    } else {
        std::path::PathBuf::from(target)
    };
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(bytes);
    }
}

/// Send a request, trying again when the connection itself fails (a socket the server already
/// closed, a dropped packet). Timeouts and HTTP errors are never retried.
async fn send_retrying(builder: reqwest::RequestBuilder) -> std::result::Result<reqwest::Response, reqwest::Error> {
    let mut attempt = 0u64;
    loop {
        let Some(this_try) = builder.try_clone() else {
            return builder.send().await;
        };
        match this_try.send().await {
            Ok(response) => return Ok(response),
            Err(err) if crate::error::is_transient(&err) && attempt < 2 => {
                attempt += 1;
                tracing::debug!("retrying after a connection error: {err}");
                tokio::time::sleep(Duration::from_millis(300 * attempt)).await;
            }
            Err(err) => return Err(err),
        }
    }
}

/// SSE must not be gzip-buffered. Identity makes each token leave the proxy as it is written.
/// `inline-images, other` to a list of feature names.
pub fn parse_features(header: &str) -> Vec<String> {
    header
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|f| f.trim().to_ascii_lowercase())
        .filter(|f| !f.is_empty())
        .collect()
}

fn stream_headers(token: Option<&str>) -> reqwest::header::HeaderMap {
    let mut headers = common_headers(token);
    headers.insert(
        reqwest::header::ACCEPT_ENCODING,
        reqwest::header::HeaderValue::from_static("identity"),
    );
    headers
}

fn common_headers(token: Option<&str>) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        format!("serika-code/{VERSION}")
            .parse()
            .unwrap_or(reqwest::header::HeaderValue::from_static("serika-code")),
    );
    headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("application/json, text/event-stream"),
    );
    // The API's IP limiter exempts native desktop clients. This does not change usage quotas.
    headers.insert(
        "x-desktop-app",
        reqwest::header::HeaderValue::from_static("true"),
    );
    if let Some(token) = token {
        if let Ok(value) = reqwest::header::HeaderValue::from_str(token) {
            headers.insert("x-auth-token", value);
        }
    }
    headers
}

async fn decode_json(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(error_from_status(status.as_u16(), &text));
    }
    serde_json::from_str(&text)
        .map_err(|err| Error::msg(format!("invalid JSON from Serika ({err})")))
}

pub fn error_from_status(status: u16, text: &str) -> Error {
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    if status == 429 {
        if let Ok(limit) = serde_json::from_value::<UsageLimitBody>(value.clone()) {
            if limit.limit_reached == Some(true) || limit.code.is_some() || limit.error.is_some() {
                return Error::UsageLimit(limit);
            }
        }
        return Error::RateLimited(message_of(&value).if_empty(text));
    }
    if status == 401 {
        return Error::Auth(message_of(&value).if_empty("authentication failed"));
    }
    Error::Api {
        status,
        message: redact(&message_of(&value).if_empty(text)),
        code: value
            .get("code")
            .and_then(|code| code.as_str())
            .map(str::to_string),
    }
}

fn message_of(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return redact(text);
    }
    if let Some(text) = value.get("error").and_then(value_message) {
        return text;
    }
    for key in ["error_description", "details", "message", "msg"] {
        if let Some(text) = value.get(key).and_then(|item| item.as_str()) {
            return redact(text);
        }
    }
    "request failed".to_string()
}

fn value_message(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(redact(text)),
        Value::Object(map) => map
            .get("message")
            .and_then(|item| item.as_str())
            .map(redact),
        _ => None,
    }
}

trait IfEmpty {
    fn if_empty(self, fallback: &str) -> String;
}

impl IfEmpty for String {
    fn if_empty(self, fallback: &str) -> String {
        if self.trim().is_empty() || self == "request failed" {
            let fallback = fallback.trim();
            if fallback.is_empty() {
                self
            } else {
                redact(fallback)
            }
        } else {
            self
        }
    }
}

pub fn redact(text: &str) -> String {
    let mut out = String::new();
    for token in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        if looks_like_secret(token) {
            out.push_str("[redacted]");
        } else {
            out.push_str(token);
        }
    }
    if out.chars().count() > 500 {
        out.truncate(500);
        out.push('…');
    }
    out
}

fn looks_like_secret(token: &str) -> bool {
    let token = token.trim_matches(|ch| matches!(ch, '"' | '\'' | ',' | ';'));
    token.starts_with("sk-")
        || token.starts_with("ghp_")
        || token.starts_with("gho_")
        || token.matches('.').count() == 2 && token.len() > 40
}

/// Decode `pending` into `text`, keeping a trailing incomplete UTF-8 sequence
/// so a token split across packets is not turned into a replacement character.
fn append_utf8(pending: &mut Vec<u8>, text: &mut String) {
    loop {
        if pending.is_empty() {
            return;
        }
        match std::str::from_utf8(pending) {
            Ok(chunk) => {
                text.push_str(chunk);
                pending.clear();
                return;
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if valid > 0 {
                    text.push_str(std::str::from_utf8(&pending[..valid]).unwrap());
                    pending.drain(..valid);
                }
                match err.error_len() {
                    Some(len) => {
                        let skip = len.max(1).min(pending.len());
                        pending.drain(..skip);
                        text.push('\u{FFFD}');
                    }
                    None => return,
                }
            }
        }
    }
}

struct Drained {
    items: Vec<SseItem>,
    /// Comment-only frames (`: ping`): the server's keepalive.
    comments: u64,
    /// Frames a run log would keep. Comment keepalives are delivered and then
    /// left out, so a reconnect does not skip the text that followed them.
    cursor: u64,
}

/// Pull complete SSE events out of `buffer`, leaving a partial event in place.
pub fn drain_sse(buffer: &mut String) -> Vec<SseItem> {
    take_sse(buffer).items
}

fn take_sse(buffer: &mut String) -> Drained {
    // SSE allows CRLF and lone CR line ends. A proxy can rewrite them, so normalise
    // before looking for the blank line that ends an event.
    if buffer.contains('\r') {
        *buffer = buffer.replace("\r\n", "\n");
        // A lone CR at the very end may be the first half of a CRLF still in flight.
        let keep_cr = buffer.ends_with('\r');
        if keep_cr {
            buffer.pop();
        }
        *buffer = buffer.replace('\r', "\n");
        if keep_cr {
            buffer.push('\r');
        }
    }
    let mut items = Vec::new();
    let mut cursor = 0u64;
    let mut comments = 0u64;
    while let Some(index) = buffer.find("\n\n") {
        let raw = buffer[..index].to_string();
        buffer.replace_range(..index + 2, "");
        // The run log on the server keeps every write that is not a comment, one
        // frame per write: text, typed events (`sources`, `image`), an empty
        // `finish_reason` frame. `after` must count exactly those, or a reattach
        // replays a frame we already showed and the reply repeats itself.
        let stored = raw
            .lines()
            .any(|line| !line.trim().is_empty() && !line.trim_start().starts_with(':'));
        if stored {
            cursor += 1;
        } else if raw.lines().any(|line| line.trim_start().starts_with(':')) {
            comments += 1;
        }
        let before = items.len();
        parse_sse_events(&raw, &mut items);
        if items.len() == before {
            items.push(SseItem::Ping);
        }
    }
    Drained { items, cursor, comments }
}

fn parse_sse_events(raw: &str, out: &mut Vec<SseItem>) {
    let mut data = String::new();
    for line in raw.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.trim_start());
        }
    }
    let data = data.trim();
    if data.is_empty() {
        return;
    }
    if data == "[DONE]" {
        out.push(SseItem::Done);
        return;
    }
    if data == "[ERROR]" {
        out.push(SseItem::Error("AI generation failed".into()));
        return;
    }
    let Some(value) = serde_json::from_str::<Value>(data).ok() else {
        return;
    };
    if value.get("type").and_then(Value::as_str) == Some("run") {
        if let Some(id) = value.get("runID").and_then(Value::as_str).filter(|id| !id.is_empty()) {
            out.push(SseItem::Run(id.to_string()));
        }
        return;
    }
    if value.get("type").and_then(Value::as_str) == Some("tool_calls") {
        let calls: Vec<crate::protocol::ToolCall> = value
            .get("calls")
            .and_then(Value::as_array)
            .map(|calls| {
                calls
                    .iter()
                    .filter_map(|call| {
                        let name = call.get("name").and_then(Value::as_str)?;
                        let arguments = match call.get("arguments") {
                            Some(Value::String(text)) => text.clone(),
                            Some(other) => other.to_string(),
                            None => "{}".to_string(),
                        };
                        Some(crate::protocol::native_call(name, &arguments))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !calls.is_empty() {
            out.push(SseItem::ToolCalls(calls));
        }
        return;
    }
    if value.get("type").and_then(Value::as_str) == Some("idle") {
        out.push(SseItem::Idle);
        return;
    }
    if let Some(message) = value.get("error").and_then(value_message) {
        let details = value
            .get("details")
            .and_then(|item| item.as_str())
            .unwrap_or("");
        if details.is_empty() {
            out.push(SseItem::Error(message));
        } else {
            out.push(SseItem::Error(format!("{message}: {details}")));
        }
        return;
    }
    for r_key in ["reasoning", "reasoning_content", "thinking", "thought"] {
        if let Some(r_txt) = value.get(r_key).and_then(|item| item.as_str()) {
            if !r_txt.is_empty() {
                out.push(SseItem::Reasoning(r_txt.to_string()));
                break;
            }
        }
    }
    let content = value
        .get("content")
        .and_then(|item| item.as_str())
        .unwrap_or("");
    if !content.is_empty() {
        out.push(SseItem::Content(content.to_string()));
    }
    if is_length_stop(&value) {
        out.push(SseItem::Limit);
    }
}

fn is_length_stop(value: &Value) -> bool {
    matches!(
        value.get("finish_reason").and_then(Value::as_str),
        Some("length") | Some("max_tokens") | Some("MAX_TOKENS")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_survives_split_chunks_and_redacts_tokens() {
        let mut buffer = String::new();
        buffer.push_str("data: {\"content\":\"hel");
        assert!(drain_sse(&mut buffer).is_empty());
        buffer.push_str("lo\"}\n\ndata: {\"reasoning\":\"think\"}\n\ndata: [DONE]\n\n");
        let items = drain_sse(&mut buffer);
        assert_eq!(
            items,
            vec![
                SseItem::Content("hello".into()),
                SseItem::Reasoning("think".into()),
                SseItem::Done,
            ]
        );
        let err = error_from_status(
            429,
            r#"{"error":"You've used this week's free allowance.","code":"WEEKLY_LIMIT_REACHED","limitReached":true,"limit":10000,"used":10000}"#,
        );
        assert!(matches!(err, Error::UsageLimit(_)));
        assert!(
            redact("header eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.signature tail")
                .contains("[redacted]")
        );
        assert!(!redact("normal sentence").contains("[redacted]"));
    }

    #[tokio::test]
    async fn chat_stream_against_a_local_server() {
        let (base, _task) = crate::testsupport::spawn(|request| {
            assert!(request.body.contains("temporary"));
            assert!(request.body.contains("\"mcp\":false"));
            assert!(request.body.contains("\"stream\":true"));
            crate::testsupport::Response {
                status: 200,
                content_type: "text/event-stream",
                body: "data: {\"content\":\"Hello\"}\n\ndata: {\"content\":\" there\"}\n\ndata: [DONE]\n\n".into(),
            }
        })
        .await;
        let client = SerikaClient::new(base, "http://127.0.0.1:1").unwrap();
        let mut seen = String::new();
        let full = client
            .chat(
                "token",
                "deepseek/deepseek-v4.1-flash",
                "hi",
                &[],
                &[],
                true,
                &CancellationToken::new(),
                |chunk| seen.push_str(chunk),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(full.text, "Hello there");
        assert!(!full.truncated);
        assert_eq!(seen, full.text);
    }

    #[test]
    fn a_length_stop_is_a_cut_reply() {
        let mut buffer = "data: {\"content\":\"partial\"}\n\ndata: {\"content\":\"\",\"finish_reason\":\"length\"}\n\ndata: [DONE]\n\n".to_string();
        let items = drain_sse(&mut buffer);
        assert_eq!(
            items,
            vec![
                SseItem::Content("partial".into()),
                SseItem::Limit,
                SseItem::Done,
            ]
        );
        let mut commented = ": ping\n\ndata: {\"content\":\"Hi\"}\n\ndata: [DONE]\n\n".to_string();
        assert_eq!(
            drain_sse(&mut commented),
            vec![SseItem::Ping, SseItem::Content("Hi".into()), SseItem::Done]
        );
        // One stored frame, even though it is both text and a length stop.
        // The ping is not a stored frame.
        let mut mixed = "data: {\"content\":\"partial\",\"finish_reason\":\"length\"}\n\n: ping\n\n".to_string();
        let drained = take_sse(&mut mixed);
        assert_eq!(drained.cursor, 1);
        assert_eq!(
            drained.items,
            vec![SseItem::Content("partial".into()), SseItem::Limit, SseItem::Ping]
        );
    }

    #[test]
    fn typed_and_empty_frames_count_toward_the_reattach_cursor() {
        // The server stores these; skipping them in `after` would replay text.
        let mut buffer = concat!(
            "data: {\"type\":\"run\",\"runID\":\"r1\"}\n\n",
            "data: {\"content\":\"Hi\"}\n\n",
            ": ping\n\n",
            "data: {\"type\":\"sources\",\"sources\":[]}\n\n",
            "data: {\"content\":\"\",\"finish_reason\":\"stop\"}\n\n",
        )
        .to_string();
        let drained = take_sse(&mut buffer);
        assert_eq!(drained.cursor, 4);
        assert_eq!(drained.comments, 1);
        assert!(buffer.is_empty());
    }

    #[tokio::test]
    async fn a_native_tool_call_comes_back_with_the_reply() {
        let (base, _task) = crate::testsupport::spawn(|_request| crate::testsupport::Response {
            status: 200,
            content_type: "text/event-stream",
            body: concat!(
                ": open\n\n",
                "data: {\"type\":\"tool_calls\",\"calls\":[{\"id\":\"c1\",\"name\":\"write_file\",\"arguments\":\"{\\\"path\\\":\\\"fish.py\\\",\\\"content\\\":\\\"print(1)\\\\n\\\"}\"}]}\n\n",
                "data: {\"content\":\"\",\"finish_reason\":\"tool_calls\"}\n\n",
                "data: [DONE]\n\n",
            )
            .into(),
        })
        .await;
        let client = SerikaClient::new(base, "http://127.0.0.1:1").unwrap();
        let tools = crate::protocol::native_tool_schemas(false, false, false);
        let reply = client
            .chat_with_tools("token", "m", "hi", &[], &[], &tools, true, &CancellationToken::new(), |_| {}, |_| {})
            .await
            .unwrap();
        assert!(reply.text.is_empty());
        assert!(!reply.truncated);
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(reply.tool_calls[0].name, "write_file");
        assert_eq!(reply.tool_calls[0].arguments["path"], "fish.py");
        assert_eq!(reply.tool_calls[0].arguments["content"], "print(1)\n");
    }

    #[test]
    fn crlf_frames_are_split() {
        let mut buffer = "data: {\"content\":\"a\"}\r\n\r\ndata: {\"content\":\"b\"}\r".to_string();
        assert_eq!(drain_sse(&mut buffer), vec![SseItem::Content("a".into())]);
        buffer.push_str("\n\r\n");
        assert_eq!(drain_sse(&mut buffer), vec![SseItem::Content("b".into())]);
    }

    #[tokio::test]
    async fn a_cloudflare_cutoff_is_polled() {
        let (base, _task) = crate::testsupport::spawn(|request| {
            if request.path.contains("/runs/r1/live") {
                assert!(request.path.contains("after=2"));
                return crate::testsupport::Response {
                    status: 200,
                    content_type: "text/event-stream",
                    body: "data: {\"content\":\" there\"}\n\ndata: [DONE]\n\n".into(),
                };
            }
            crate::testsupport::Response {
                status: 200,
                content_type: "text/event-stream",
                body: "data: {\"type\":\"run\",\"runID\":\"r1\"}\n\ndata: {\"content\":\"Hello\"}\n\n".into(),
            }
        })
        .await;
        let client = SerikaClient::new(base, "http://127.0.0.1:1").unwrap();
        let mut seen = String::new();
        let reply = client
            .chat(
                "token",
                "deepseek/deepseek-v4.1-flash",
                "hi",
                &[],
                &[],
                true,
                &CancellationToken::new(),
                |chunk| seen.push_str(chunk),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(reply.text, "Hello there");
        assert!(!reply.truncated);
        assert_eq!(seen, "Hello there");
    }

    #[test]
    fn a_utf8_token_split_across_packets_stays_intact() {
        let mut pending = Vec::new();
        let mut text = String::new();
        let snowman = "☃".as_bytes();
        pending.extend_from_slice(&snowman[..1]);
        append_utf8(&mut pending, &mut text);
        assert!(text.is_empty());
        assert_eq!(pending.len(), 1);
        pending.extend_from_slice(&snowman[1..]);
        append_utf8(&mut pending, &mut text);
        assert_eq!(text, "☃");
        assert!(pending.is_empty());
    }

    #[tokio::test]
    async fn a_stream_that_closes_early_is_truncated() {
        let (base, _task) = crate::testsupport::spawn(|_request| crate::testsupport::Response {
            status: 200,
            content_type: "text/event-stream",
            body: "data: {\"content\":\"Hello\"}\n\n".into(),
        })
        .await;
        let client = SerikaClient::new(base, "http://127.0.0.1:1").unwrap();
        let reply = client
            .chat(
                "token",
                "deepseek/deepseek-v4.1-flash",
                "hi",
                &[],
                &[],
                true,
                &CancellationToken::new(),
                |_| {},
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(reply.text, "Hello");
        assert!(reply.truncated);
    }

    #[test]
    fn feature_header_parses() {
        assert_eq!(parse_features("inline-images, Other"), vec!["inline-images".to_string(), "other".to_string()]);
        assert!(parse_features("").is_empty());
    }

    /// Inline frames go in `inlineImages`, hosted ones in `attachments`; the client learns from
    /// the response header whether the server takes inline frames.
    #[tokio::test]
    async fn inline_images_and_feature_detection() {
        let bodies = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = bodies.clone();
        let (new_server, _a) = crate::testsupport::spawn_with_headers("X-Serika-Features: inline-images\r\n", move |request| {
            seen.lock().unwrap().push(request.body);
            crate::testsupport::Response { status: 200, content_type: "text/event-stream", body: "data: {\"content\":\"ok\"}\n\ndata: [DONE]\n\n".into() }
        })
        .await;
        let client = SerikaClient::new(&new_server, &new_server).unwrap();
        assert_eq!(client.supports(FEATURE_INLINE_IMAGES), None);
        let images = vec!["https://cdn.example/a.webp".to_string(), "data:image/jpeg;base64,/9j/AAAA".to_string()];
        client
            .chat("t", "m", "look", &[], &images, true, &CancellationToken::new(), |_| {}, |_| {})
            .await
            .unwrap();
        assert_eq!(client.supports(FEATURE_INLINE_IMAGES), Some(true));
        let body: Value = serde_json::from_str(&bodies.lock().unwrap()[0]).unwrap();
        assert_eq!(body["attachments"].as_array().unwrap().len(), 1);
        assert_eq!(body["attachments"][0]["url"], "https://cdn.example/a.webp");
        assert_eq!(body["inlineImages"][0]["data"], "data:image/jpeg;base64,/9j/AAAA");

        // An older server sends no header: inline frames are not supported there.
        let (old_server, _b) = crate::testsupport::spawn(|_| crate::testsupport::Response {
            status: 200,
            content_type: "text/event-stream",
            body: "data: {\"content\":\"ok\"}\n\ndata: [DONE]\n\n".into(),
        })
        .await;
        let old = SerikaClient::new(&old_server, &old_server).unwrap();
        old.chat("t", "m", "hi", &[], &[], true, &CancellationToken::new(), |_| {}, |_| {}).await.unwrap();
        assert_eq!(old.supports(FEATURE_INLINE_IMAGES), Some(false));
    }
}
