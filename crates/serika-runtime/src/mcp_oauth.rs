//! OAuth for remote MCP servers, as the MCP authorization spec describes it.
//!
//! * **Discovery.** An unauthenticated request draws a 401 whose `WWW-Authenticate` names the
//!   protected-resource metadata (RFC 9728); without it the well-known locations are tried. The
//!   metadata names the authorization server, whose own metadata (RFC 8414, or OpenID
//!   discovery) gives the endpoints. Servers from before RFC 9728 (2025-03-26) are their own
//!   authorization server, with `/authorize`, `/token` and `/register` as the fallback.
//! * **Registration.** Dynamic client registration (RFC 7591) as a public client on a loopback
//!   redirect, unless the connector brings its own client ID.
//! * **Sign-in.** Authorization code with PKCE (S256), a `state` check and the `resource`
//!   indicator (RFC 8707). The browser comes back to a one-shot listener on 127.0.0.1.
//! * **Tokens.** The access token, refresh token and any client secret live in the system
//!   credential store, never in a file, a log line or the app. Only non-secret facts (client
//!   ID, endpoints, expiry) are kept in `mcp-oauth.json`. A token about to expire is refreshed.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Digest as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::error::{Error, Result};

/// How long the user has to finish signing in in the browser.
const SIGN_IN_WAIT: Duration = Duration::from_secs(300);
/// A token this close to expiry is refreshed before use.
const REFRESH_MARGIN: u64 = 60;
const CLIENT_NAME: &str = "Serika Code";
/// The callback port for clients the user registered themselves: their redirect address is
/// `http://127.0.0.1:33418/callback`.
pub const FIXED_CALLBACK_PORT: u16 = 33418;

/// Settings a connector may bring: a pre-registered client, scopes, a fixed callback port.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Needed when a pre-registered client only accepts one redirect address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_port: Option<u16>,
}

impl OAuthSettings {
    pub fn from_definition(definition: &Value) -> Self {
        definition
            .get("oauth")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }
}

/// What Serika keeps about one server's sign-in outside the credential store.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    /// The MCP server address the grant is for. A server moved elsewhere signs in again.
    pub url: String,
    pub resource: String,
    pub client_id: String,
    pub token_endpoint: String,
    pub authorization_endpoint: String,
    #[serde(default)]
    pub client_auth: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The account or issuer shown in the app ("Signed in to mcp.notion.com").
    #[serde(default)]
    pub issuer: String,
}

/// The endpoints of an authorization server.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuthServer {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub scopes: Vec<String>,
    pub resource: String,
}

// ------------------------------------------------------------------ the credential store
//
// Windows' Credential Manager holds at most 2560 bytes per entry and access tokens (JWTs) can
// be longer, so long values are split across entries.

const CHUNK: usize = 1800;

#[cfg(not(test))]
fn raw_load(name: &str) -> Option<String> {
    crate::credentials::load_secret(name).ok().flatten()
}
#[cfg(not(test))]
fn raw_save(name: &str, value: &str) -> Result<()> {
    crate::credentials::save_secret(name, value)
}
#[cfg(not(test))]
fn raw_clear(name: &str) {
    let _ = crate::credentials::clear_secret(name);
}

#[cfg(test)]
static TEST_VAULT: std::sync::LazyLock<Mutex<HashMap<String, String>>> = std::sync::LazyLock::new(Default::default);
#[cfg(test)]
fn raw_load(name: &str) -> Option<String> {
    TEST_VAULT.lock().unwrap().get(name).cloned()
}
#[cfg(test)]
fn raw_save(name: &str, value: &str) -> Result<()> {
    TEST_VAULT.lock().unwrap().insert(name.to_string(), value.to_string());
    Ok(())
}
#[cfg(test)]
fn raw_clear(name: &str) {
    TEST_VAULT.lock().unwrap().remove(name);
}

/// A secret by name, joined back together when it was split.
pub fn vault_load(name: &str) -> Option<String> {
    let head = raw_load(name)?;
    let Some(count) = head.strip_prefix("chunks:").and_then(|n| n.parse::<usize>().ok()) else {
        return Some(head);
    };
    let mut out = String::new();
    for i in 0..count {
        out.push_str(&raw_load(&format!("{name}#{i}"))?);
    }
    Some(out)
}

/// Save a secret by name; an empty value removes it.
pub fn vault_save(name: &str, value: &str) -> Result<()> {
    vault_clear(name);
    if value.is_empty() {
        return Ok(());
    }
    if value.len() <= CHUNK {
        return raw_save(name, value);
    }
    let chunks: Vec<String> = value
        .chars()
        .collect::<Vec<_>>()
        .chunks(CHUNK)
        .map(|c| c.iter().collect())
        .collect();
    for (i, chunk) in chunks.iter().enumerate() {
        raw_save(&format!("{name}#{i}"), chunk)?;
    }
    raw_save(name, &format!("chunks:{}", chunks.len()))
}

pub fn vault_clear(name: &str) {
    if let Some(count) = raw_load(name).and_then(|h| h.strip_prefix("chunks:").and_then(|n| n.parse::<usize>().ok())) {
        for i in 0..count {
            raw_clear(&format!("{name}#{i}"));
        }
    }
    raw_clear(name);
}

fn key(server: &str) -> String {
    server
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c.to_ascii_lowercase() } else { '_' })
        .collect()
}

fn access_key(server: &str) -> String {
    format!("mcp-oauth-access.{}", key(server))
}
fn refresh_key(server: &str) -> String {
    format!("mcp-oauth-refresh.{}", key(server))
}
fn secret_key(server: &str) -> String {
    format!("mcp-oauth-client.{}", key(server))
}
/// The secret of a client the user registered themselves (kept across sign-outs).
pub fn preset_secret_key(server: &str) -> String {
    format!("mcp-oauth-preset.{}", key(server))
}

// ------------------------------------------------------------------ grants on disk

fn grants_file(data_dir: &Path) -> PathBuf {
    data_dir.join("mcp-oauth.json")
}

static GRANTS_LOCK: Mutex<()> = Mutex::new(());

fn read_grants(data_dir: &Path) -> BTreeMap<String, Grant> {
    std::fs::read_to_string(grants_file(data_dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_grants(data_dir: &Path, grants: &BTreeMap<String, Grant>) -> Result<()> {
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(grants_file(data_dir), serde_json::to_string_pretty(grants)?)?;
    Ok(())
}

pub fn grant(data_dir: &Path, server: &str) -> Option<Grant> {
    let _guard = GRANTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    read_grants(data_dir).remove(&key(server))
}

fn store_grant(data_dir: &Path, server: &str, grant: Option<Grant>) -> Result<()> {
    let _guard = GRANTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut grants = read_grants(data_dir);
    match grant {
        Some(grant) => {
            grants.insert(key(server), grant);
        }
        None => {
            grants.remove(&key(server));
        }
    }
    write_grants(data_dir, &grants)
}

/// True when Serika holds a sign-in for this server at this address.
pub fn signed_in(data_dir: &Path, server: &str, url: &str) -> bool {
    grant(data_dir, server).map(|g| same_url(&g.url, url)).unwrap_or(false) && vault_load(&access_key(server)).is_some()
}

/// Forget the sign-in: the grant and every token.
pub fn sign_out(data_dir: &Path, server: &str) {
    let _ = store_grant(data_dir, server, None);
    vault_clear(&access_key(server));
    vault_clear(&refresh_key(server));
    vault_clear(&secret_key(server));
}

fn same_url(a: &str, b: &str) -> bool {
    a.trim_end_matches('/').eq_ignore_ascii_case(b.trim_end_matches('/'))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ------------------------------------------------------------------ discovery

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("serika-code/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| Error::msg(format!("could not create the HTTP client: {e}")))
}

/// `key="value"` parameters of a `WWW-Authenticate: Bearer ...` header.
pub fn bearer_params(header: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let rest = header.trim();
    let rest = rest.strip_prefix("Bearer").or_else(|| rest.strip_prefix("bearer")).unwrap_or(rest);
    let mut chars = rest.chars().peekable();
    loop {
        while matches!(chars.peek(), Some(c) if *c == ',' || c.is_whitespace()) {
            chars.next();
        }
        let name: String = std::iter::from_fn(|| chars.next_if(|c| *c != '=' && *c != ',' && !c.is_whitespace())).collect();
        if name.is_empty() {
            break;
        }
        if chars.peek() != Some(&'=') {
            continue;
        }
        chars.next();
        let value: String = if chars.peek() == Some(&'"') {
            chars.next();
            let mut value = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        if let Some(next) = chars.next() {
                            value.push(next);
                        }
                    }
                    '"' => break,
                    other => value.push(other),
                }
            }
            value
        } else {
            std::iter::from_fn(|| chars.next_if(|c| *c != ',')).collect::<String>().trim().to_string()
        };
        out.insert(name.to_ascii_lowercase(), value);
    }
    out
}

/// `{origin}/.well-known/{name}{path}`, the RFC 8414 / 9728 path-insertion form.
fn well_known(base: &Url, name: &str, with_path: bool) -> Option<String> {
    let mut url = base.clone();
    let path = base.path().trim_end_matches('/').to_string();
    url.set_query(None);
    url.set_fragment(None);
    url.set_path(&if with_path && !path.is_empty() { format!("/.well-known/{name}{path}") } else { format!("/.well-known/{name}") });
    Some(url.to_string())
}

async fn get_json(client: &reqwest::Client, url: &str) -> Option<Value> {
    let response = client.get(url).header("Accept", "application/json").send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<Value>().await.ok()
}

/// The canonical resource address of an MCP server (RFC 8707): no fragment, no trailing slash.
pub fn canonical_resource(url: &str) -> String {
    match Url::parse(url) {
        Ok(mut parsed) => {
            parsed.set_fragment(None);
            parsed.to_string().trim_end_matches('/').to_string()
        }
        Err(_) => url.trim_end_matches('/').to_string(),
    }
}

/// Works out which authorization server protects `mcp_url` and where its endpoints are.
pub async fn discover(mcp_url: &str) -> Result<AuthServer> {
    let client = client()?;
    let base = Url::parse(mcp_url).map_err(|e| Error::msg(format!("not a valid address ({e})")))?;
    // 1. The 401 challenge names the resource metadata.
    let mut challenge = HashMap::new();
    let probe = client
        .post(mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": crate::mcp::LEGACY_VERSIONS[0], "capabilities": {},
            "clientInfo": {"name": "serika-code", "version": crate::client::VERSION}}}))
        .send()
        .await;
    if let Ok(response) = probe {
        if let Some(header) = response.headers().get("www-authenticate").and_then(|v| v.to_str().ok()) {
            challenge = bearer_params(header);
        }
    }
    // 2. Protected resource metadata, from the challenge or the well-known locations.
    let mut candidates: Vec<String> = challenge.get("resource_metadata").cloned().into_iter().collect();
    candidates.extend(well_known(&base, "oauth-protected-resource", true));
    candidates.extend(well_known(&base, "oauth-protected-resource", false));
    let mut metadata = None;
    for url in candidates {
        if let Some(found) = get_json(&client, &url).await {
            metadata = Some(found);
            break;
        }
    }
    let resource = metadata
        .as_ref()
        .and_then(|m| m.get("resource"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| canonical_resource(mcp_url));
    let mut scopes: Vec<String> = challenge
        .get("scope")
        .map(|s| s.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();
    if scopes.is_empty() {
        scopes = metadata
            .as_ref()
            .and_then(|m| m.get("scopes_supported"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
    }
    let issuer = metadata
        .as_ref()
        .and_then(|m| m.get("authorization_servers"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(str::to_string);
    // 3. The authorization server's metadata.
    let issuer_url = match &issuer {
        Some(text) => Url::parse(text).map_err(|e| Error::msg(format!("the server named an invalid authorization server ({e})")))?,
        None => {
            let mut origin = base.clone();
            origin.set_path("/");
            origin.set_query(None);
            origin
        }
    };
    let has_path = !issuer_url.path().trim_matches('/').is_empty();
    let mut locations = Vec::new();
    if has_path {
        locations.extend(well_known(&issuer_url, "oauth-authorization-server", true));
        locations.extend(well_known(&issuer_url, "openid-configuration", true));
        locations.push(format!("{}/.well-known/openid-configuration", issuer_url.as_str().trim_end_matches('/')));
    } else {
        locations.extend(well_known(&issuer_url, "oauth-authorization-server", false));
        locations.extend(well_known(&issuer_url, "openid-configuration", false));
    }
    let mut server_meta = None;
    for url in locations {
        if let Some(found) = get_json(&client, &url).await {
            if found.get("token_endpoint").is_some() {
                server_meta = Some(found);
                break;
            }
        }
    }
    let origin = issuer_url.origin().ascii_serialization();
    let field = |name: &str| server_meta.as_ref().and_then(|m| m.get(name)).and_then(Value::as_str).map(str::to_string);
    if server_meta.is_none() && metadata.is_none() && challenge.is_empty() {
        return Err(Error::msg("this server does not ask for a sign-in (no OAuth metadata found)"));
    }
    let methods: Vec<String> = server_meta
        .as_ref()
        .and_then(|m| m.get("code_challenge_methods_supported"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if server_meta.is_some() && !methods.is_empty() && !methods.iter().any(|m| m == "S256") {
        return Err(Error::msg("the authorization server does not support PKCE (S256), which MCP requires"));
    }
    if scopes.is_empty() {
        scopes = server_meta
            .as_ref()
            .and_then(|m| m.get("scopes_supported"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        // Asking for every scope a big provider lists is rarely wanted; leave it to the server.
        if scopes.len() > 12 {
            scopes.clear();
        }
    }
    Ok(AuthServer {
        issuer: field("issuer").unwrap_or_else(|| issuer_url.as_str().trim_end_matches('/').to_string()),
        authorization_endpoint: field("authorization_endpoint").unwrap_or_else(|| format!("{origin}/authorize")),
        token_endpoint: field("token_endpoint").unwrap_or_else(|| format!("{origin}/token")),
        registration_endpoint: if server_meta.is_some() { field("registration_endpoint") } else { Some(format!("{origin}/register")) },
        scopes,
        resource,
    })
}

// ------------------------------------------------------------------ registration and sign-in

struct Client {
    id: String,
    secret: Option<String>,
    auth: String,
}

async fn register(server: &AuthServer, redirect: &str, scope: Option<&str>) -> Result<Client> {
    let Some(endpoint) = &server.registration_endpoint else {
        return Err(Error::msg(
            "this service does not let new apps register on their own. Remove it and add it again with a client ID from its developer console.",
        ));
    };
    let mut body = json!({
        "client_name": CLIENT_NAME,
        "client_uri": "https://serika.dev",
        "redirect_uris": [redirect],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    if let Some(scope) = scope {
        body["scope"] = json!(scope);
    }
    let response = client()?
        .post(endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|e| Error::msg(format!("could not register Serika with {}: {e}", server.issuer)))?;
    let status = response.status();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let reason = value
            .get("error_description")
            .or_else(|| value.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("refused");
        return Err(Error::msg(format!("{} refused to register Serika (HTTP {}): {reason}", server.issuer, status.as_u16())));
    }
    let id = value
        .get("client_id")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::msg("the registration answer had no client_id"))?
        .to_string();
    let secret = value.get("client_secret").and_then(Value::as_str).map(str::to_string);
    let auth = value
        .get("token_endpoint_auth_method")
        .and_then(Value::as_str)
        .unwrap_or(if secret.is_some() { "client_secret_post" } else { "none" })
        .to_string();
    Ok(Client { id, secret, auth })
}

fn random_token(bytes: usize) -> String {
    let mut raw = Vec::with_capacity(bytes);
    while raw.len() < bytes {
        raw.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    raw.truncate(bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

/// PKCE: (verifier, S256 challenge).
pub fn pkce_pair() -> (String, String) {
    let verifier = random_token(48);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// Waits for the browser to come back to `listener` with `?code=...&state=...`.
async fn wait_for_code(listener: TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut buf = vec![0u8; 8192];
        let mut used = 0;
        loop {
            let n = stream.read(&mut buf[used..]).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            used += n;
            if buf[..used].windows(4).any(|w| w == b"\r\n\r\n") || used == buf.len() {
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf[..used]).to_string();
        let target = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
        let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else { continue };
        if url.path() != "/callback" {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            continue;
        }
        let params: HashMap<String, String> = url.query_pairs().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let (ok, message) = if params.get("state").map(String::as_str) != Some(state) {
            (false, "This sign-in link is out of date. Start again from Serika Code.".to_string())
        } else if let Some(error) = params.get("error") {
            let detail = params.get("error_description").cloned().unwrap_or_else(|| error.clone());
            (false, format!("The sign-in was not completed: {detail}"))
        } else if params.contains_key("code") {
            (true, "Connected. You can close this tab and go back to Serika Code.".to_string())
        } else {
            (false, "The sign-in answer had no code.".to_string())
        };
        let page = format!(
            "<!doctype html><meta charset=utf-8><title>Serika Code</title><body style=\"font-family:system-ui;background:#0f0f14;color:#eee;display:grid;place-items:center;height:100vh;margin:0\"><div style=\"text-align:center\"><h2>{}</h2><p>{}</p></div>",
            if ok { "Serika Code is connected" } else { "Sign-in did not finish" },
            html_escape(&message)
        );
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
            page.len()
        );
        let _ = stream.write_all(reply.as_bytes()).await;
        let _ = stream.flush().await;
        if params.get("state").map(String::as_str) != Some(state) {
            continue;
        }
        if ok {
            return Ok(params.get("code").cloned().unwrap_or_default());
        }
        return Err(Error::msg(message));
    }
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Everything a finished sign-in or refresh returns.
struct Tokens {
    access: String,
    refresh: Option<String>,
    expires_in: Option<u64>,
    scope: Option<String>,
}

async fn token_request(endpoint: &str, form: Vec<(&str, String)>, client_id: &str, secret: Option<&str>, auth: &str) -> Result<Tokens> {
    let mut form = form;
    let mut request = client()?.post(endpoint).header("Accept", "application/json");
    match (secret, auth) {
        (Some(secret), "client_secret_basic") => {
            request = request.basic_auth(client_id, Some(secret));
        }
        (Some(secret), _) => {
            form.push(("client_id", client_id.to_string()));
            form.push(("client_secret", secret.to_string()));
        }
        (None, _) => form.push(("client_id", client_id.to_string())),
    }
    let response = request
        .form(&form)
        .send()
        .await
        .map_err(|e| Error::msg(format!("could not reach the token endpoint: {e}")))?;
    let status = response.status();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        // Only the error code and description: the body may echo what was sent.
        let error = value.get("error").and_then(Value::as_str).unwrap_or("error");
        let reason = value.get("error_description").and_then(Value::as_str).unwrap_or("");
        return Err(Error::msg(format!("the token request was refused (HTTP {}, {error}) {reason}", status.as_u16()).trim().to_string()));
    }
    let access = value
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| Error::msg("the token answer had no access_token"))?
        .to_string();
    Ok(Tokens {
        access,
        refresh: value.get("refresh_token").and_then(Value::as_str).map(str::to_string),
        expires_in: value.get("expires_in").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))),
        scope: value.get("scope").and_then(Value::as_str).map(str::to_string),
    })
}

/// Sign in to the MCP server `name` at `url`. `open` receives the authorization address to
/// show in the browser; the call returns once the browser comes back (or five minutes pass).
pub async fn sign_in(
    data_dir: &Path,
    name: &str,
    url: &str,
    settings: &OAuthSettings,
    open: impl FnOnce(&str),
) -> Result<Grant> {
    let server = discover(url).await?;
    let port = settings.callback_port.unwrap_or(0);
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| Error::msg(format!("could not listen for the sign-in on 127.0.0.1:{port}: {e}")))?;
    let redirect = format!("http://127.0.0.1:{}/callback", listener.local_addr()?.port());
    let scope = settings.scope.clone().or_else(|| (!server.scopes.is_empty()).then(|| server.scopes.join(" ")));
    let client = match &settings.client_id {
        Some(id) => {
            let secret = vault_load(&preset_secret_key(name));
            let auth = if secret.is_some() { "client_secret_post" } else { "none" };
            Client { id: id.clone(), secret, auth: auth.into() }
        }
        None => register(&server, &redirect, scope.as_deref()).await?,
    };
    let (verifier, challenge) = pkce_pair();
    let state = random_token(24);
    let mut authorize = Url::parse(&server.authorization_endpoint)
        .map_err(|e| Error::msg(format!("the authorization address is invalid ({e})")))?;
    {
        let mut query = authorize.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &client.id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("resource", &server.resource);
        if let Some(scope) = &scope {
            query.append_pair("scope", scope);
        }
    }
    open(authorize.as_str());
    let code = tokio::time::timeout(SIGN_IN_WAIT, wait_for_code(listener, &state))
        .await
        .map_err(|_| Error::msg("the sign-in took longer than five minutes; try again"))??;
    let tokens = token_request(
        &server.token_endpoint,
        vec![
            ("grant_type", "authorization_code".to_string()),
            ("code", code),
            ("redirect_uri", redirect),
            ("code_verifier", verifier),
            ("resource", server.resource.clone()),
        ],
        &client.id,
        client.secret.as_deref(),
        &client.auth,
    )
    .await?;
    let grant = Grant {
        url: url.to_string(),
        resource: server.resource.clone(),
        client_id: client.id.clone(),
        token_endpoint: server.token_endpoint.clone(),
        authorization_endpoint: server.authorization_endpoint.clone(),
        client_auth: client.auth.clone(),
        expires_at: tokens.expires_in.map(|s| now() + s),
        scope: tokens.scope.or(scope),
        issuer: server.issuer.clone(),
    };
    vault_save(&access_key(name), &tokens.access)?;
    match &tokens.refresh {
        Some(refresh) => vault_save(&refresh_key(name), refresh)?,
        None => vault_clear(&refresh_key(name)),
    }
    match &client.secret {
        Some(secret) => vault_save(&secret_key(name), secret)?,
        None => vault_clear(&secret_key(name)),
    }
    store_grant(data_dir, name, Some(grant.clone()))?;
    tracing::info!(server = %name, issuer = %grant.issuer, "MCP server signed in");
    Ok(grant)
}

/// Uses the refresh token. On a refused refresh the sign-in is dropped, so the app asks again.
pub async fn refresh(data_dir: &Path, name: &str) -> Result<String> {
    let grant = grant(data_dir, name).ok_or_else(|| Error::msg("not signed in"))?;
    let Some(refresh) = vault_load(&refresh_key(name)) else {
        return Err(Error::msg("the sign-in expired; sign in again"));
    };
    let secret = vault_load(&secret_key(name));
    let result = token_request(
        &grant.token_endpoint,
        vec![
            ("grant_type", "refresh_token".to_string()),
            ("refresh_token", refresh),
            ("resource", grant.resource.clone()),
        ],
        &grant.client_id,
        secret.as_deref(),
        &grant.client_auth,
    )
    .await;
    let tokens = match result {
        Ok(tokens) => tokens,
        Err(err) => {
            if err.to_string().contains("HTTP 400") || err.to_string().contains("HTTP 401") {
                vault_clear(&access_key(name));
            }
            return Err(Error::msg(format!("the sign-in could not be renewed ({err}); sign in again")));
        }
    };
    vault_save(&access_key(name), &tokens.access)?;
    if let Some(next) = &tokens.refresh {
        vault_save(&refresh_key(name), next)?;
    }
    let mut updated = grant;
    updated.expires_at = tokens.expires_in.map(|s| now() + s);
    if tokens.scope.is_some() {
        updated.scope = tokens.scope;
    }
    store_grant(data_dir, name, Some(updated))?;
    tracing::debug!(server = %name, "MCP access token refreshed");
    Ok(tokens.access)
}

/// A usable access token for `name` at `url`, refreshed when it is about to expire. None when
/// Serika holds no sign-in for this address.
pub async fn access_token(data_dir: &Path, name: &str, url: &str) -> Result<Option<String>> {
    let Some(grant) = grant(data_dir, name).filter(|g| same_url(&g.url, url)) else { return Ok(None) };
    let Some(token) = vault_load(&access_key(name)) else {
        // A refresh token may still be there.
        return if vault_load(&refresh_key(name)).is_some() { refresh(data_dir, name).await.map(Some) } else { Ok(None) };
    };
    match grant.expires_at {
        Some(at) if at <= now() + REFRESH_MARGIN && vault_load(&refresh_key(name)).is_some() => refresh(data_dir, name).await.map(Some),
        _ => Ok(Some(token)),
    }
}

#[cfg(test)]
pub(crate) mod mock {
    //! An OAuth-protected MCP server for tests: protected-resource and authorization-server
    //! metadata, dynamic registration, an authorize endpoint that approves at once, tokens
    //! (with refresh) and a tiny MCP endpoint that wants the bearer token.

    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use serde_json::{json, Value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Default)]
    pub struct State {
        pub clients: Vec<String>,
        pub codes: HashMap<String, (String, String, String)>, // code -> (challenge, redirect, resource)
        pub access: Vec<String>,
        pub refresh: Vec<String>,
        pub issued: usize,
        pub refreshed: usize,
        pub calls: Vec<String>,
        /// Seconds every new access token lives.
        pub ttl: u64,
    }

    pub struct Mock {
        pub base: String,
        pub state: Arc<Mutex<State>>,
    }

    fn parse_form(body: &str) -> HashMap<String, String> {
        reqwest::Url::parse(&format!("http://x/?{body}"))
            .map(|u| u.query_pairs().map(|(k, v)| (k.to_string(), v.to_string())).collect())
            .unwrap_or_default()
    }

    pub async fn start() -> Mock {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        // "preset-1" stands for a client the user registered by hand; its secret is "s3cret".
        let state = Arc::new(Mutex::new(State { ttl: 3600, clients: vec!["preset-1".into()], ..Default::default() }));
        let shared = state.clone();
        let origin = base.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let state = shared.clone();
                let origin = origin.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 8192];
                    let head_end = loop {
                        let n = socket.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                    let mut length = 0;
                    let mut auth = String::new();
                    for line in head.lines() {
                        let lower = line.to_ascii_lowercase();
                        if let Some(v) = lower.strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                        if lower.starts_with("authorization:") {
                            auth = line["authorization:".len()..].trim().to_string();
                        }
                    }
                    while buf.len() < head_end + length {
                        let n = socket.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
                    let mut first = head.lines().next().unwrap_or("").split_whitespace();
                    let method = first.next().unwrap_or("").to_string();
                    let target = first.next().unwrap_or("").to_string();
                    let url = reqwest::Url::parse(&format!("{origin}{target}")).unwrap();
                    let (status, extra, content) = route(&state, &origin, &method, &url, &auth, &body);
                    let reply = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{content}",
                        content.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        Mock { base, state }
    }

    fn route(state: &Mutex<State>, origin: &str, method: &str, url: &reqwest::Url, auth: &str, body: &str) -> (u16, String, String) {
        let mut s = state.lock().unwrap();
        match (method, url.path()) {
            ("GET", "/.well-known/oauth-protected-resource/mcp") => (200, String::new(), json!({
                "resource": format!("{origin}/mcp"), "authorization_servers": [format!("{origin}/")], "scopes_supported": ["read", "write"]
            }).to_string()),
            ("GET", "/.well-known/oauth-authorization-server") => (200, String::new(), json!({
                "issuer": origin, "authorization_endpoint": format!("{origin}/authorize"), "token_endpoint": format!("{origin}/token"),
                "registration_endpoint": format!("{origin}/register"), "code_challenge_methods_supported": ["S256"]
            }).to_string()),
            ("POST", "/register") => {
                let id = format!("client-{}", s.clients.len());
                s.clients.push(id.clone());
                (201, String::new(), json!({"client_id": id, "token_endpoint_auth_method": "none"}).to_string())
            }
            ("GET", "/authorize") => {
                let q: HashMap<String, String> = url.query_pairs().map(|(k, v)| (k.to_string(), v.to_string())).collect();
                assert_eq!(q.get("code_challenge_method").map(String::as_str), Some("S256"));
                assert!(s.clients.contains(q.get("client_id").unwrap()));
                let code = format!("code-{}", s.codes.len() + 1);
                s.codes.insert(code.clone(), (q["code_challenge"].clone(), q["redirect_uri"].clone(), q["resource"].clone()));
                let location = format!("{}?code={code}&state={}", q["redirect_uri"], q["state"]);
                (302, format!("Location: {location}\r\n"), String::new())
            }
            ("POST", "/token") => {
                let f = parse_form(body);
                if f.get("client_id").map(String::as_str) == Some("preset-1") && f.get("client_secret").map(String::as_str) != Some("s3cret") {
                    return (401, String::new(), json!({"error": "invalid_client"}).to_string());
                }
                let ok = match f.get("grant_type").map(String::as_str) {
                    Some("authorization_code") => match s.codes.remove(f.get("code").map(String::as_str).unwrap_or("")) {
                        Some((challenge, redirect, resource)) => {
                            use base64::Engine as _;
                            use sha2::Digest as _;
                            let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD
                                .encode(sha2::Sha256::digest(f.get("code_verifier").cloned().unwrap_or_default().as_bytes()));
                            expected == challenge && Some(&redirect) == f.get("redirect_uri") && Some(&resource) == f.get("resource")
                        }
                        None => false,
                    },
                    Some("refresh_token") => {
                        let ok = s.refresh.contains(f.get("refresh_token").unwrap_or(&String::new()));
                        if ok {
                            s.refreshed += 1;
                        }
                        ok
                    }
                    _ => false,
                };
                if !ok {
                    return (400, String::new(), json!({"error": "invalid_grant"}).to_string());
                }
                s.issued += 1;
                let access = format!("access-{}", s.issued);
                let refresh = format!("refresh-{}", s.issued);
                s.access.push(access.clone());
                s.refresh.push(refresh.clone());
                (200, String::new(), json!({"access_token": access, "refresh_token": refresh, "token_type": "Bearer", "expires_in": s.ttl}).to_string())
            }
            ("POST", "/mcp") => {
                let token = auth.strip_prefix("Bearer ").unwrap_or("");
                if !s.access.iter().any(|a| a == token) {
                    let header = format!("WWW-Authenticate: Bearer resource_metadata=\"{origin}/.well-known/oauth-protected-resource/mcp\", scope=\"read write\"\r\n");
                    return (401, header, json!({"error": "unauthorized"}).to_string());
                }
                let message: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let id = message.get("id").cloned().unwrap_or(Value::Null);
                let method = message.get("method").and_then(Value::as_str).unwrap_or("");
                let result = match method {
                    "server/discover" => json!({"supportedVersions": [crate::mcp::MODERN_VERSION], "capabilities": {"tools": {}},
                        "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "mock-notes", "version": "1"}}, "resultType": "complete"}),
                    "tools/list" => json!({"tools": [
                        {"name": "search_notes", "description": "Find notes", "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}},
                         "annotations": {"readOnlyHint": true}},
                        {"name": "create_note", "description": "Write a note", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}},
                        {"name": "delete_note", "description": "Remove a note", "inputSchema": {"type": "object"},
                         "annotations": {"readOnlyHint": false, "destructiveHint": true}}
                    ], "resultType": "complete"}),
                    "tools/call" => {
                        let name = message.pointer("/params/name").and_then(Value::as_str).unwrap_or("").to_string();
                        s.calls.push(name.clone());
                        json!({"content": [{"type": "text", "text": format!("ran {name}")}], "isError": false, "resultType": "complete"})
                    }
                    _ => return (200, String::new(), json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "no"}}).to_string()),
                };
                (200, String::new(), json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string())
            }
            _ => (404, String::new(), "{}".into()),
        }
    }

    /// Plays the user's browser: follows the authorize address to the loopback callback.
    pub fn browser() -> impl FnOnce(&str) {
        |url: &str| {
            let url = url.to_string();
            tokio::spawn(async move {
                let _ = reqwest::get(&url).await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bearer_challenges() {
        let p = bearer_params(r#"Bearer realm="mcp", resource_metadata="https://x/.well-known/oauth-protected-resource", scope="a b",error=invalid_token"#);
        assert_eq!(p["resource_metadata"], "https://x/.well-known/oauth-protected-resource");
        assert_eq!(p["scope"], "a b");
        assert_eq!(p["error"], "invalid_token");
        assert_eq!(p["realm"], "mcp");
    }

    #[test]
    fn well_known_paths_insert_the_path() {
        let base = Url::parse("https://mcp.example.com/v1/mcp?x=1").unwrap();
        assert_eq!(well_known(&base, "oauth-protected-resource", true).unwrap(), "https://mcp.example.com/.well-known/oauth-protected-resource/v1/mcp");
        assert_eq!(well_known(&base, "oauth-protected-resource", false).unwrap(), "https://mcp.example.com/.well-known/oauth-protected-resource");
        assert_eq!(canonical_resource("https://Mcp.Example.com/mcp/#frag"), "https://mcp.example.com/mcp");
    }

    #[test]
    fn pkce_challenge_is_s256_of_the_verifier() {
        let (verifier, challenge) = pkce_pair();
        assert!(verifier.len() >= 43 && verifier.len() <= 128);
        let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
        assert_ne!(pkce_pair().0, verifier);
    }

    #[test]
    fn long_secrets_are_split_and_joined() {
        let long: String = "x".repeat(5000) + "end";
        vault_save("test-long", &long).unwrap();
        assert_eq!(raw_load("test-long").as_deref(), Some("chunks:3"));
        assert_eq!(vault_load("test-long").as_deref(), Some(long.as_str()));
        vault_clear("test-long");
        assert!(vault_load("test-long").is_none() && raw_load("test-long#0").is_none());
    }

    /// Discovery, registration, PKCE sign-in through the loopback, then refresh.
    #[tokio::test]
    async fn signs_in_and_refreshes_against_a_mock_server() {
        let server = mock::start().await;
        let dir = tempfile::tempdir().unwrap();
        let url = format!("{}/mcp", server.base);

        let found = discover(&url).await.unwrap();
        assert_eq!(found.token_endpoint, format!("{}/token", server.base));
        assert_eq!(found.resource, url);
        assert_eq!(found.scopes, vec!["read", "write"]);

        assert!(access_token(dir.path(), "notes-a", &url).await.unwrap().is_none());
        let grant = sign_in(dir.path(), "notes-a", &url, &OAuthSettings::default(), mock::browser()).await.unwrap();
        assert_eq!(grant.client_id, "client-1");
        assert!(signed_in(dir.path(), "notes-a", &url));
        // The token is in the vault, not in the file.
        let file = std::fs::read_to_string(dir.path().join("mcp-oauth.json")).unwrap();
        assert!(!file.contains("access-1") && !file.contains("refresh-1"));
        assert_eq!(access_token(dir.path(), "notes-a", &url).await.unwrap().as_deref(), Some("access-1"));
        // A grant for another address does not apply.
        assert!(access_token(dir.path(), "notes-a", "https://elsewhere/mcp").await.unwrap().is_none());

        // An expiring token is refreshed before use.
        let mut g = grant.clone();
        g.expires_at = Some(now() + 5);
        store_grant(dir.path(), "notes-a", Some(g)).unwrap();
        assert_eq!(access_token(dir.path(), "notes-a", &url).await.unwrap().as_deref(), Some("access-2"));
        assert_eq!(server.state.lock().unwrap().refreshed, 1);

        sign_out(dir.path(), "notes-a");
        assert!(!signed_in(dir.path(), "notes-a", &url));
        assert!(vault_load(&refresh_key("notes-a")).is_none());
    }

    /// A client the user registered: no registration call, and its secret goes to the token
    /// endpoint from the credential store.
    #[tokio::test]
    async fn signs_in_with_a_client_the_user_registered() {
        let server = mock::start().await;
        let dir = tempfile::tempdir().unwrap();
        let url = format!("{}/mcp", server.base);
        let settings = OAuthSettings { client_id: Some("preset-1".into()), ..Default::default() };
        assert!(sign_in(dir.path(), "preset-a", &url, &settings, mock::browser()).await.is_err());
        vault_save(&preset_secret_key("preset-a"), "s3cret").unwrap();
        let grant = sign_in(dir.path(), "preset-a", &url, &settings, mock::browser()).await.unwrap();
        assert_eq!(grant.client_id, "preset-1");
        assert_eq!(server.state.lock().unwrap().clients, vec!["preset-1"]);
        sign_out(dir.path(), "preset-a");
        // Signing out keeps the user's own client secret.
        assert!(vault_load(&preset_secret_key("preset-a")).is_some());
        vault_clear(&preset_secret_key("preset-a"));
    }

    #[tokio::test]
    async fn a_wrong_state_is_ignored_until_the_right_one_arrives() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let waiter = tokio::spawn(async move { wait_for_code(listener, "good").await });
        let bad = reqwest::get(format!("http://127.0.0.1:{port}/callback?code=evil&state=bad")).await.unwrap().text().await.unwrap();
        assert!(bad.contains("out of date"));
        reqwest::get(format!("http://127.0.0.1:{port}/callback?code=c1&state=good")).await.unwrap();
        assert_eq!(waiter.await.unwrap().unwrap(), "c1");
    }
}
