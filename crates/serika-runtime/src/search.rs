//! Web search through [OpenSERP](https://github.com/karust/openserp).
//!
//! The agent calls `web_search`. This talks to a running server when one is
//! reachable, and otherwise runs the `openserp` program. The program is taken
//! from `OPENSERP_BIN`, from beside `serika`, from the app data folder, or from
//! `PATH`. The first search downloads the official release into the app data
//! folder when none of those exist.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::{Error, Result};
use crate::paths::AppPaths;

const DEFAULT_BASE: &str = "http://127.0.0.1:7000";
const RELEASES: &str = "https://api.github.com/repos/karust/openserp/releases/latest";
const PAGE_CHARS: usize = 3_500;
const TOTAL_CHARS: usize = 14_000;

#[derive(Debug, Clone)]
pub struct SearchRequest {
    pub query: String,
    pub engine: String,
    pub limit: u32,
    pub extract: u32,
    pub site: Option<String>,
    pub lang: Option<String>,
}

pub fn request_from(args: &Value) -> std::result::Result<SearchRequest, String> {
    let query = ["query", "text", "q"]
        .iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string();
    if query.is_empty() {
        return Err("web_search needs a \"query\"".into());
    }
    if query.chars().count() > 500 {
        return Err("web_search query is too long".into());
    }
    let engine = normalize_engine(args.get("engine").and_then(Value::as_str).unwrap_or("google"));
    let limit = number_arg(args, "limit").unwrap_or(8).clamp(1, 10);
    let extract = number_arg(args, "extract").unwrap_or(1).clamp(0, 2);
    let site = optional_text(args, "site");
    let lang = optional_text(args, "lang");
    Ok(SearchRequest {
        query,
        engine,
        limit,
        extract,
        site,
        lang,
    })
}

pub fn normalize_engine(engine: &str) -> String {
    match engine.trim().to_ascii_lowercase().as_str() {
        "" | "google" => "google".into(),
        "bing" => "bing".into(),
        "yandex" => "yandex".into(),
        "baidu" => "baidu".into(),
        "duck" | "ddg" | "duckduckgo" => "duckduckgo".into(),
        "ecosia" => "ecosia".into(),
        "mega" | "any" => "mega".into(),
        other => {
            if other.chars().all(|c| c.is_ascii_alphanumeric()) && other.len() <= 20 {
                other.to_string()
            } else {
                "google".into()
            }
        }
    }
}

fn number_arg(args: &Value, key: &str) -> Option<u32> {
    match args.get(key)? {
        Value::Number(number) => number.as_u64().map(|n| n as u32),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn optional_text(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// HTTP path OpenSERP serves for this engine. DuckDuckGo's path is `duck`.
pub fn http_engine(engine: &str) -> &str {
    match engine {
        "duckduckgo" => "duck",
        "mega" => "mega",
        other => other,
    }
}

pub fn http_url(base: &str, request: &SearchRequest) -> std::result::Result<String, String> {
    let base = base.trim().trim_end_matches('/');
    let path = if request.engine == "mega" {
        format!("{base}/mega/search")
    } else {
        format!("{base}/{}/search", http_engine(&request.engine))
    };
    let mut url = reqwest::Url::parse(&path).map_err(|err| format!("OpenSERP address is not a URL: {err}"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("text", &request.query);
        pairs.append_pair("limit", &request.limit.to_string());
        pairs.append_pair("extract", &request.extract.to_string());
        pairs.append_pair("format", "json");
        if request.engine == "mega" {
            pairs.append_pair("mode", "any");
        }
        if let Some(site) = &request.site {
            pairs.append_pair("site", site);
        }
        if let Some(lang) = &request.lang {
            pairs.append_pair("lang", lang);
        }
    }
    Ok(url.to_string())
}

pub fn cli_args(request: &SearchRequest) -> Vec<String> {
    let mut args = vec![
        "search".into(),
        request.engine.clone(),
        request.query.clone(),
        "--limit".into(),
        request.limit.to_string(),
        "--extract".into(),
        request.extract.to_string(),
        "--format".into(),
        "json".into(),
        "--log_level".into(),
        "error".into(),
    ];
    if let Some(site) = &request.site {
        args.push("--site".into());
        args.push(site.clone());
    }
    if let Some(lang) = &request.lang {
        args.push("--lang".into());
        args.push(lang.clone());
    }
    args
}

/// Turn an OpenSERP JSON envelope into the text the model reads.
pub fn render_results(body: &str) -> std::result::Result<String, String> {
    let value: Value = serde_json::from_str(body).map_err(|err| format!("OpenSERP did not return JSON: {err}"))?;
    if let Some(message) = value.get("error").and_then(error_text) {
        return Err(message);
    }
    if let Some(message) = value.get("message").and_then(Value::as_str) {
        if value.get("results").is_none() && !message.trim().is_empty() {
            return Err(message.trim().to_string());
        }
    }
    let Some(results) = value.get("results").and_then(Value::as_array) else {
        return Err("OpenSERP returned no results".into());
    };
    let query = value
        .pointer("/query/text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let mut out = String::new();
    if !query.is_empty() {
        out.push_str("Search: ");
        out.push_str(query);
        out.push('\n');
    }
    if let Some(summary) = first_feature(value.get("serp_features")) {
        out.push_str("Summary: ");
        out.push_str(&summary);
        out.push_str("\n\n");
    } else if !out.is_empty() {
        out.push('\n');
    }
    let mut shown = 0u32;
    for item in results {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("organic");
        if kind != "organic" && kind != "answer" {
            continue;
        }
        let title = item.get("title").and_then(Value::as_str).unwrap_or("").trim();
        let url = item.get("url").and_then(Value::as_str).unwrap_or("").trim();
        if title.is_empty() && url.is_empty() {
            continue;
        }
        shown += 1;
        let rank = item.get("rank").and_then(Value::as_u64).unwrap_or(shown as u64);
        out.push_str(&format!("{rank}. {title}\n"));
        if !url.is_empty() {
            out.push_str(url);
            out.push('\n');
        }
        if let Some(snippet) = item.get("snippet").and_then(Value::as_str) {
            let snippet = snippet.trim();
            if !snippet.is_empty() {
                out.push_str(snippet);
                out.push('\n');
            }
        }
        if let Some(extracted) = item.get("extracted") {
            if let Some(error) = extracted.get("error").and_then(error_text) {
                out.push_str("Page: ");
                out.push_str(&error);
                out.push('\n');
            } else if let Some(content) = extracted.get("content").and_then(Value::as_str) {
                let content = clip_chars(content.trim(), PAGE_CHARS);
                if !content.is_empty() {
                    out.push_str("Page:\n");
                    out.push_str(&content);
                    out.push('\n');
                }
            }
        }
        out.push('\n');
        if out.chars().count() >= TOTAL_CHARS {
            out.push_str("… more results omitted\n");
            break;
        }
    }
    if shown == 0 {
        return Err("OpenSERP returned no organic results".into());
    }
    Ok(clip_chars(out.trim(), TOTAL_CHARS))
}

fn error_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Value::Object(map) => map
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| map.get("error").and_then(Value::as_str))
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

fn first_feature(value: Option<&Value>) -> Option<String> {
    let list = value?.as_array()?;
    for item in list {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "ai_summary" && kind != "answer_box" && kind != "featured_snippet" {
            continue;
        }
        let text = item.get("text").and_then(Value::as_str).unwrap_or("").trim();
        if !text.is_empty() {
            return Some(clip_chars(text, 800));
        }
    }
    None
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

pub fn release_asset<'a>(names: &'a [&'a str], os: &str, arch: &str) -> Option<&'a str> {
    let prefix = format!("openserp-{os}-{arch}-");
    names.iter().copied().find(|name| name.starts_with(&prefix) && name.ends_with(".tgz"))
}

pub fn host_target() -> (&'static str, &'static str) {
    let os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "x86_64") {
        "amd64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "386"
    };
    (os, arch)
}

fn binary_name() -> &'static str {
    if cfg!(windows) { "openserp.exe" } else { "openserp" }
}

fn install_hint() -> String {
    "Web search needs OpenSERP. Install the openserp program from https://github.com/karust/openserp/releases and put it on PATH, or run `openserp serve` so http://127.0.0.1:7000 answers. Set OPENSERP_URL if it listens somewhere else, or OPENSERP_BIN to the program.".into()
}

fn configured_base() -> Option<String> {
    std::env::var("OPENSERP_URL")
        .or_else(|_| std::env::var("OPENSERP_BASE_URL"))
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
}

pub async fn run(args: &Value, cancel: &CancellationToken, timeout: Duration) -> Result<String> {
    let request = request_from(args).map_err(Error::msg)?;
    if let Some(base) = configured_base() {
        return http_search(&base, &request, cancel, timeout).await;
    }
    if server_up(DEFAULT_BASE, cancel).await {
        return http_search(DEFAULT_BASE, &request, cancel, timeout).await;
    }
    let program = ensure_program(cancel).await?;
    cli_search(&program, &request, cancel, timeout).await
}

async fn server_up(base: &str, cancel: &CancellationToken) -> bool {
    let Ok(client) = http_client(Duration::from_millis(800)) else {
        return false;
    };
    let url = format!("{base}/health");
    let request = client.get(url);
    let response = tokio::select! {
        _ = cancel.cancelled() => return false,
        response = request.send() => response,
    };
    matches!(response, Ok(response) if response.status().is_success())
}

async fn http_search(
    base: &str,
    request: &SearchRequest,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<String> {
    let url = http_url(base, request).map_err(Error::msg)?;
    let client = http_client(timeout)?;
    let call = client.get(&url);
    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(Error::Cancelled),
        response = call.send() => response.map_err(|err| Error::msg(format!("OpenSERP did not answer at {base}: {err}")))?,
    };
    let status = response.status();
    let body = response.text().await.map_err(|err| Error::msg(format!("OpenSERP response was unreadable: {err}")))?;
    if !status.is_success() {
        let detail = render_results(&body).err().unwrap_or_else(|| body.chars().take(400).collect());
        return Err(Error::msg(format!("OpenSERP returned {status}: {detail}")));
    }
    render_results(&body).map_err(Error::msg)
}

async fn cli_search(
    program: &Path,
    request: &SearchRequest,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<String> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(cli_args(request))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let child = command.spawn().map_err(|err| {
        Error::msg(format!(
            "could not start OpenSERP ({}): {err}. {}",
            program.display(),
            install_hint()
        ))
    })?;
    // Dropping the wait kills the process (`kill_on_drop`). That covers cancel and timeout.
    let finished = tokio::select! {
        _ = cancel.cancelled() => return Err(Error::Cancelled),
        _ = tokio::time::sleep(timeout) => return Err(Error::msg("OpenSERP search timed out")),
        finished = child.wait_with_output() => finished,
    };
    let output = finished.map_err(|err| Error::msg(format!("OpenSERP search failed: {err}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stdout.trim().is_empty() {
        let detail = stderr.trim();
        let detail = if detail.is_empty() {
            format!("exit {}", output.status.code().unwrap_or(-1))
        } else {
            clip_chars(detail, 600)
        };
        return Err(Error::msg(format!("OpenSERP search failed: {detail}")));
    }
    render_results(stdout.trim()).map_err(Error::msg)
}

fn http_client(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5).min(timeout))
        .timeout(timeout)
        .build()
        .map_err(|err| Error::msg(format!("could not start the search client: {err}")))
}

async fn ensure_program(cancel: &CancellationToken) -> Result<PathBuf> {
    if let Some(path) = explicit_program() {
        if path.is_file() {
            return Ok(path);
        }
        return Err(Error::msg(format!(
            "OPENSERP_BIN is {} and that file is missing. {}",
            path.display(),
            install_hint()
        )));
    }
    for path in local_programs() {
        if path.is_file() {
            return Ok(path);
        }
    }
    if which_openserp() {
        return Ok(PathBuf::from(binary_name()));
    }
    if std::env::var("SERIKA_OPENSERP")
        .map(|value| matches!(value.trim(), "0" | "off" | "false"))
        .unwrap_or(false)
    {
        return Err(Error::msg(install_hint()));
    }
    download_program(cancel).await
}

fn explicit_program() -> Option<PathBuf> {
    std::env::var_os("OPENSERP_BIN").map(PathBuf::from).filter(|path| !path.as_os_str().is_empty())
}

fn local_programs() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            paths.push(dir.join(binary_name()));
        }
    }
    if let Ok(app) = AppPaths::resolve() {
        paths.push(app.data_dir.join("openserp").join(binary_name()));
    }
    paths
}

fn which_openserp() -> bool {
    let finder = if cfg!(windows) { "where.exe" } else { "which" };
    std::process::Command::new(finder)
        .arg(if cfg!(windows) { "openserp.exe" } else { "openserp" })
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

async fn download_program(cancel: &CancellationToken) -> Result<PathBuf> {
    let app = AppPaths::resolve()?;
    let dest_dir = app.data_dir.join("openserp");
    let dest = dest_dir.join(binary_name());
    if dest.is_file() {
        return Ok(dest);
    }
    let client = http_client(Duration::from_secs(60))?;
    let release = tokio::select! {
        _ = cancel.cancelled() => return Err(Error::Cancelled),
        release = client.get(RELEASES).header("user-agent", "serika-code").send() => {
            release.map_err(|err| Error::msg(format!("could not reach the OpenSERP releases: {err}. {}", install_hint())))?
        }
    };
    if !release.status().is_success() {
        return Err(Error::msg(install_hint()));
    }
    let release: Value = release
        .json()
        .await
        .map_err(|err| Error::msg(format!("OpenSERP release list was unreadable: {err}")))?;
    let names: Vec<&str> = release
        .get("assets")
        .and_then(Value::as_array)
        .map(|assets| {
            assets
                .iter()
                .filter_map(|asset| asset.get("name").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let (os, arch) = host_target();
    let Some(name) = release_asset(&names, os, arch) else {
        return Err(Error::msg(install_hint()));
    };
    let url = release
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|assets| {
            assets.iter().find_map(|asset| {
                (asset.get("name").and_then(Value::as_str) == Some(name))
                    .then(|| asset.get("browser_download_url").and_then(Value::as_str).map(str::to_string))
                    .flatten()
            })
        })
        .ok_or_else(|| Error::msg(install_hint()))?;
    if !url.starts_with("https://github.com/karust/openserp/releases/download/") {
        return Err(Error::msg(install_hint()));
    }
    let bytes = tokio::select! {
        _ = cancel.cancelled() => return Err(Error::Cancelled),
        bytes = client.get(&url).header("user-agent", "serika-code").send() => {
            let response = bytes.map_err(|err| Error::msg(format!("could not download OpenSERP: {err}")))?;
            response.bytes().await.map_err(|err| Error::msg(format!("OpenSERP download stopped: {err}")))?
        }
    };
    std::fs::create_dir_all(&dest_dir)?;
    let archive = dest_dir.join(name);
    std::fs::write(&archive, &bytes)?;
    let status = std::process::Command::new("tar")
        .args(["-xzf", &archive.to_string_lossy(), "-C", &dest_dir.to_string_lossy()])
        .status()
        .map_err(|err| Error::msg(format!("could not unpack OpenSERP ({err}). {}", install_hint())))?;
    let _ = std::fs::remove_file(&archive);
    if !status.success() {
        return Err(Error::msg(install_hint()));
    }
    if !dest.is_file() {
        if let Some(found) = find_binary(&dest_dir) {
            if found != dest {
                std::fs::rename(&found, &dest).map_err(|err| Error::msg(format!("could not place OpenSERP: {err}")))?;
            }
        }
    }
    if dest.is_file() {
        Ok(dest)
    } else {
        Err(Error::msg(install_hint()))
    }
}

fn find_binary(dir: &Path) -> Option<PathBuf> {
    let name = binary_name();
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().and_then(|n| n.to_str()) == Some(name) {
            return Some(path);
        }
        if path.is_dir() {
            if let Some(found) = find_binary(&path) {
                return Some(found);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builds_google_and_mega_urls() {
        let request = request_from(&json!({"query": "rust async drop", "limit": 5, "extract": 1})).unwrap();
        let url = http_url("http://127.0.0.1:7000/", &request).unwrap();
        assert!(url.starts_with("http://127.0.0.1:7000/google/search?"));
        assert!(url.contains("text=rust+async+drop") || url.contains("text=rust%20async%20drop"));
        assert!(url.contains("limit=5"));
        assert!(url.contains("extract=1"));
        let mega = request_from(&json!({"query": "openserp", "engine": "any"})).unwrap();
        let url = http_url("http://127.0.0.1:7000", &mega).unwrap();
        assert!(url.contains("/mega/search?"));
        assert!(url.contains("mode=any"));
    }

    #[test]
    fn formats_organic_pages_and_skips_ads() {
        let body = r#"{
            "query": {"text": "mcp servers"},
            "serp_features": [{"type": "ai_summary", "text": "MCP connects tools to apps."}],
            "results": [
                {"rank": 1, "type": "ad", "title": "Buy MCP", "url": "https://ads.example", "snippet": "no"},
                {"rank": 1, "type": "organic", "title": "What is MCP", "url": "https://example.com/mcp", "snippet": "A protocol.",
                 "extracted": {"content": "MCP is a protocol for tools."}},
                {"rank": 2, "type": "organic", "title": "Docs", "url": "https://example.com/docs", "snippet": "Read this."}
            ]
        }"#;
        let text = render_results(body).unwrap();
        assert!(text.contains("Search: mcp servers"));
        assert!(text.contains("Summary: MCP connects tools to apps."));
        assert!(text.contains("https://example.com/mcp"));
        assert!(text.contains("MCP is a protocol for tools."));
        assert!(!text.contains("Buy MCP"));
        assert!(text.contains("https://example.com/docs"));
    }

    #[test]
    fn picks_the_matching_release() {
        let names = [
            "openserp-windows-amd64-0.8.19.tgz",
            "openserp-linux-arm64-0.8.19.tgz",
            "openserp-darwin-arm64-0.8.19.tgz",
        ];
        assert_eq!(
            release_asset(&names, "windows", "amd64"),
            Some("openserp-windows-amd64-0.8.19.tgz")
        );
        assert_eq!(release_asset(&names, "darwin", "amd64"), None);
    }

    #[test]
    fn rejects_a_blank_query() {
        let err = request_from(&json!({})).unwrap_err();
        assert!(err.contains("query"));
    }
}
