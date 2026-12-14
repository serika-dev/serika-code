//! A real browser the agent can drive and the user can watch.
//!
//! Serika starts a headless Chromium-based browser (Edge, Chrome, Brave, Chromium, Vivaldi)
//! and talks to it over the DevTools protocol. Pages run JavaScript, so sign-in flows and
//! single-page apps work. Agent actions return a screenshot and a text snapshot with numbered
//! interactive elements for the model; the desktop panel watches a live screencast rendered
//! at the screen's own pixel density and sends raw input through an ordered queue.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::AsyncBufReadExt;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::error::{Error, Result};

const VIEW_WIDTH: u32 = 1280;
const VIEW_HEIGHT: u32 = 800;
const MAX_TABS: usize = 12;
/// The largest picture the browser renders, in device pixels (a 5K screen).
const MAX_DEVICE_WIDTH: f64 = 5120.0;
const MAX_DEVICE_HEIGHT: f64 = 3200.0;

/// A tab as the browser panel lists it.
#[derive(Debug, Clone, Serialize)]
pub struct TabInfo {
    pub id: String,
    pub title: String,
    pub url: String,
    pub active: bool,
    /// The page's icon, when the tab has been shown.
    pub favicon: String,
    /// The tab's page is still loading.
    pub loading: bool,
}

/// Receives live screencast frames: base64 JPEG, width, height (CSS pixels of the viewport;
/// the picture itself is rendered at the device scale the panel asked for).
pub type ScreenSink = Arc<dyn Fn(String, u32, u32) + Send + Sync>;

/// Receives what changed in the browser without anyone asking: loading progress, a new
/// address or title, a popup, the mouse cursor over the page.
pub type ChangeSink = Arc<dyn Fn(BrowserChange) + Send + Sync>;

#[derive(Debug, Clone, Serialize)]
pub struct BrowserChange {
    /// start, commit, dom, load, stop, url, info, popup, closed, or cursor.
    pub kind: String,
    /// The tab (target id) it happened in.
    pub tab: String,
    pub loading: bool,
    /// Rough page-load progress, 0 to 1.
    pub progress: f64,
    /// CSS cursor under the mouse ("pointer", "text", ...), for kind "cursor".
    pub cursor: String,
}

/// What the browser panel shows after an action.
#[derive(Debug, Clone, Serialize)]
pub struct Frame {
    pub url: String,
    pub title: String,
    /// Base64 JPEG of the viewport.
    pub image: Option<String>,
    pub width: u32,
    pub height: u32,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub loading: bool,
    pub tabs: Vec<TabInfo>,
    pub active_tab: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Element {
    pub id: u32,
    pub tag: String,
    pub kind: Option<String>,
    pub label: String,
    pub href: Option<String>,
    pub placeholder: Option<String>,
}

/// Page text plus numbered elements the model can click or type into.
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub url: String,
    pub title: String,
    pub text: String,
    pub elements: Vec<Element>,
    pub scroll_y: i64,
    pub scroll_height: i64,
}

impl Snapshot {
    pub fn to_model_text(&self) -> String {
        let mut out = format!("URL: {}\nTitle: {}\n", self.url, self.title);
        out.push_str(&format!(
            "Scroll: {} of {} px\n\nInteractive elements (use the number with browser_click / browser_type):\n",
            self.scroll_y, self.scroll_height
        ));
        if self.elements.is_empty() {
            out.push_str("(none visible)\n");
        }
        for el in &self.elements {
            let kind = el.kind.as_deref().map(|k| format!("({k})")).unwrap_or_default();
            let mut line = format!("[{}] {}{} \"{}\"", el.id, el.tag, kind, el.label);
            if let Some(href) = &el.href {
                line.push_str(&format!(" -> {href}"));
            }
            if let Some(ph) = &el.placeholder {
                if !ph.is_empty() && ph != &el.label {
                    line.push_str(&format!(" placeholder=\"{ph}\""));
                }
            }
            out.push_str(&line);
            out.push('\n');
        }
        out.push_str("\nPage text:\n");
        out.push_str(&self.text);
        out
    }
}

/// Input from the browser panel. It goes through one ordered queue, so a fast typist's
/// letters arrive in order and a click never overtakes the mouse move before it.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// kind: move, down, or up. `buttons` is the held-button mask; `modifiers` uses the
    /// DevTools bits (Alt 1, Ctrl 2, Meta/Command 4, Shift 8).
    Mouse { kind: String, x: f64, y: f64, button: String, buttons: u32, clicks: u32, modifiers: u32 },
    Wheel { x: f64, y: f64, dx: f64, dy: f64, modifiers: u32 },
    /// A named key ("enter", "arrowleft", or a letter with Ctrl), and/or typed text.
    Key { key: String, text: String, modifiers: u32 },
}

/// Drop what a slow browser no longer needs: a run of mouse moves becomes its last move, and
/// a run of wheel turns becomes one scroll by their sum. Clicks and keys are never dropped.
pub fn coalesce_input(batch: Vec<Input>) -> Vec<Input> {
    let mut out: Vec<Input> = Vec::with_capacity(batch.len());
    for input in batch {
        let merge = match (out.last(), &input) {
            (
                Some(Input::Mouse { kind: last_kind, buttons: last_buttons, modifiers: last_mods, .. }),
                Input::Mouse { kind, buttons, modifiers, .. },
            ) => last_kind == "move" && kind == "move" && last_buttons == buttons && last_mods == modifiers,
            (Some(Input::Wheel { modifiers: last_mods, .. }), Input::Wheel { modifiers, .. }) => last_mods == modifiers,
            _ => false,
        };
        if !merge {
            out.push(input);
            continue;
        }
        let last = out.last_mut().expect("merge needs a previous input");
        if let (Input::Wheel { x: lx, y: ly, dx: ldx, dy: ldy, .. }, Input::Wheel { x, y, dx, dy, .. }) = (&mut *last, &input) {
            *lx = *x;
            *ly = *y;
            *ldx += *dx;
            *ldy += *dy;
        } else {
            *last = input;
        }
    }
    out
}

/// The viewport every tab renders at: CSS pixels, and the device scale that makes the
/// picture match the screen's pixels (devicePixelRatio times the panel's zoom).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

impl View {
    /// Size of the rendered picture in device pixels.
    pub fn device_size(&self) -> (u32, u32) {
        (
            (self.width as f64 * self.scale).ceil() as u32,
            (self.height as f64 * self.scale).ceil() as u32,
        )
    }

    /// JPEG quality for the screencast: a dense picture compresses well at a lower setting.
    pub fn screencast_quality(&self) -> u32 {
        if self.scale >= 1.75 {
            70
        } else {
            80
        }
    }
}

/// Clamp a requested viewport to what a page can use, and the scale so the picture stays
/// within a 5K screen.
pub fn view_metrics(width: u32, height: u32, scale: f64) -> View {
    let width = width.clamp(320, 3840);
    let height = height.clamp(240, 2400);
    let mut scale = if scale.is_finite() && scale > 0.0 { scale.clamp(0.5, 4.0) } else { 1.0 };
    let fit = (MAX_DEVICE_WIDTH / width as f64).min(MAX_DEVICE_HEIGHT / height as f64);
    if scale > fit {
        scale = fit;
    }
    View {
        width,
        height,
        scale: (scale * 100.0).floor() / 100.0,
    }
}

/// How far along a page load is, from the DevTools event that just arrived.
pub fn load_progress(kind: &str) -> Option<f64> {
    match kind {
        "start" => Some(0.12),
        "commit" => Some(0.45),
        "dom" => Some(0.72),
        "load" => Some(0.9),
        "stop" => Some(1.0),
        _ => None,
    }
}

struct TargetRow {
    id: String,
    kind: String,
    title: String,
    url: String,
    opener: Option<String>,
}

type Pending = Arc<StdMutex<HashMap<u64, oneshot::Sender<Value>>>>;
type Sink = SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, Message>;

struct Cdp {
    sink: Mutex<Sink>,
    pending: Pending,
    events: broadcast::Sender<Value>,
    next: AtomicU64,
}

impl Cdp {
    async fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let sent = self
            .sink
            .lock()
            .await
            .send(Message::Text(message.to_string().into()))
            .await;
        if let Err(err) = sent {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err(Error::msg(format!("browser connection lost: {err}")));
        }
        let response = match tokio::time::timeout(Duration::from_secs(30), rx).await {
            Ok(Ok(response)) => response,
            Ok(Err(_)) => return Err(Error::msg("the browser closed")),
            Err(_) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                return Err(Error::msg(format!("the browser did not answer {method}")));
            }
        };
        if let Some(error) = response.get("error") {
            let text = error.get("message").and_then(|m| m.as_str()).unwrap_or("error");
            return Err(Error::msg(format!("browser: {text} ({method})")));
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }
}

struct Tab {
    target: String,
    session: String,
}

struct Live {
    child: Child,
    cdp: Arc<Cdp>,
    tabs: Vec<Tab>,
    active: usize,
}

impl Live {
    fn session(&self) -> String {
        self.tabs[self.active.min(self.tabs.len().saturating_sub(1))].session.clone()
    }
}

/// State the background tasks (event watcher, input queue) share with the host.
#[derive(Default)]
struct Shared {
    /// DevTools session -> tab (target id).
    sessions: StdMutex<HashMap<String, String>>,
    /// Tabs whose page is loading.
    loading: StdMutex<HashMap<String, bool>>,
    changes: StdMutex<Option<ChangeSink>>,
    /// The cursor last reported, and where the mouse rests over the page.
    cursor: StdMutex<String>,
    hover: StdMutex<Option<(f64, f64)>>,
    probing: AtomicBool,
}

impl Shared {
    fn target_of(&self, session: &str) -> Option<String> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).get(session).cloned()
    }

    fn is_tab(&self, target: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|t| t == target)
    }

    fn is_loading(&self, target: &str) -> bool {
        self.loading
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(target)
            .copied()
            .unwrap_or(false)
    }

    fn set_loading(&self, target: &str, on: bool) {
        self.loading.lock().unwrap_or_else(|e| e.into_inner()).insert(target.to_string(), on);
    }

    fn notify(&self, kind: &str, tab: &str, cursor: &str) {
        let sink = self.changes.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sink) = sink {
            sink(BrowserChange {
                kind: kind.to_string(),
                tab: tab.to_string(),
                loading: self.is_loading(tab),
                progress: load_progress(kind).unwrap_or(if self.is_loading(tab) { 0.5 } else { 1.0 }),
                cursor: cursor.to_string(),
            });
        }
    }
}

pub struct BrowserHost {
    profile_dir: PathBuf,
    binary: StdMutex<Option<String>>,
    live: Arc<Mutex<Option<Live>>>,
    /// Viewport every tab renders at; the panel sets it to its own size and pixel density.
    view: StdMutex<View>,
    /// The browser's user agent without "Headless", which some sites refuse.
    user_agent: StdMutex<Option<String>>,
    /// Where live frames go while the panel is open, and the tab being streamed.
    stream: StdMutex<Option<ScreenSink>>,
    stream_session: StdMutex<Option<String>>,
    stream_gen: Arc<AtomicU64>,
    favicons: StdMutex<HashMap<String, String>>,
    shared: Arc<Shared>,
    input: StdMutex<Option<mpsc::UnboundedSender<Input>>>,
    /// The profile folder the running browser uses (sandboxed browsers get their own).
    active_profile: StdMutex<PathBuf>,
    /// The densest screen the app is on (devicePixelRatio), so a browser the agent starts
    /// before the panel was ever shown still renders sharp frames.
    scale_hint: StdMutex<f64>,
}

/// The pixel density the headless window starts with: the panel's scale or the screen hint,
/// whichever is larger, between 1 and 3.
pub fn launch_device_scale(view_scale: f64, hint: f64) -> f64 {
    let pick = |s: f64| if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let scale = pick(view_scale).max(pick(hint)).clamp(1.0, 3.0);
    (scale * 100.0).round() / 100.0
}

/// The operating system a list of browser locations is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    Mac,
    Linux,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Mac
        } else {
            Os::Linux
        }
    }
}

fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').filter(|c| !c.is_empty()).fold(root.to_path_buf(), |p, c| p.join(c))
}

/// Where Chromium-based browsers install on `os`, best first. `var` reads an environment
/// variable. Nothing here touches the disk.
pub fn browser_candidates(os: Os, var: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    match os {
        Os::Windows => {
            let roots: Vec<PathBuf> = ["ProgramFiles(x86)", "ProgramFiles", "ProgramW6432", "LOCALAPPDATA"]
                .iter()
                .filter_map(|v| var(v))
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .collect();
            // Stable channels first, Edge first: Windows ships it, and earlier versions of
            // Serika used it, so an existing browser profile keeps working.
            for rel in [
                "Microsoft/Edge/Application/msedge.exe",
                "Google/Chrome/Application/chrome.exe",
                "BraveSoftware/Brave-Browser/Application/brave.exe",
                "Vivaldi/Application/vivaldi.exe",
                "Chromium/Application/chrome.exe",
                "Google/Chrome Beta/Application/chrome.exe",
                "Google/Chrome Dev/Application/chrome.exe",
                "Google/Chrome SxS/Application/chrome.exe",
                "Microsoft/Edge Beta/Application/msedge.exe",
                "Microsoft/Edge Dev/Application/msedge.exe",
                "Microsoft/Edge SxS/Application/msedge.exe",
                "BraveSoftware/Brave-Browser-Beta/Application/brave.exe",
                "BraveSoftware/Brave-Browser-Nightly/Application/brave.exe",
            ] {
                for root in &roots {
                    out.push(join(root, rel));
                }
            }
        }
        Os::Mac => {
            let mut roots = vec![PathBuf::from("/Applications")];
            if let Some(home) = var("HOME").filter(|h| !h.is_empty()) {
                roots.push(PathBuf::from(home).join("Applications"));
            }
            for app in [
                "Microsoft Edge",
                "Google Chrome",
                "Chromium",
                "Brave Browser",
                "Vivaldi",
                "Google Chrome Beta",
                "Google Chrome Dev",
                "Google Chrome Canary",
                "Google Chrome for Testing",
                "Microsoft Edge Beta",
                "Microsoft Edge Dev",
                "Microsoft Edge Canary",
                "Brave Browser Beta",
                "Brave Browser Nightly",
            ] {
                for root in &roots {
                    out.push(root.join(format!("{app}.app")).join("Contents").join("MacOS").join(app));
                }
            }
        }
        Os::Linux => {
            let path = var("PATH").unwrap_or_default();
            let mut dirs: Vec<PathBuf> = path.split(':').filter(|d| !d.is_empty()).map(PathBuf::from).collect();
            for fallback in ["/usr/bin", "/usr/local/bin", "/snap/bin"] {
                if !dirs.iter().any(|d| d == Path::new(fallback)) {
                    dirs.push(PathBuf::from(fallback));
                }
            }
            for name in [
                "microsoft-edge",
                "microsoft-edge-stable",
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
                "brave-browser",
                "brave-browser-stable",
                "brave",
                "vivaldi-stable",
                "vivaldi",
                "ungoogled-chromium",
                "chromium-freeworld",
                "google-chrome-beta",
                "google-chrome-unstable",
                "microsoft-edge-beta",
                "microsoft-edge-dev",
            ] {
                for dir in &dirs {
                    out.push(dir.join(name));
                }
            }
            for fixed in [
                "/opt/google/chrome/chrome",
                "/opt/microsoft/msedge/msedge",
                "/opt/brave.com/brave/brave",
                "/opt/vivaldi/vivaldi",
                "/usr/lib/chromium/chromium",
                "/usr/lib/chromium-browser/chromium-browser",
            ] {
                out.push(PathBuf::from(fixed));
            }
            // Flatpak installs, system-wide and per user.
            let mut exports = vec![PathBuf::from("/var/lib/flatpak/exports/bin")];
            if let Some(home) = var("HOME").filter(|h| !h.is_empty()) {
                exports.push(PathBuf::from(home).join(".local/share/flatpak/exports/bin"));
            }
            for id in [
                "com.google.Chrome",
                "org.chromium.Chromium",
                "com.brave.Browser",
                "com.microsoft.Edge",
                "com.vivaldi.Vivaldi",
                "io.github.ungoogled_software.ungoogled_chromium",
            ] {
                for dir in &exports {
                    out.push(dir.join(id));
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(p.clone()));
    out
}

/// A macOS app bundle the user picked ("/Applications/Google Chrome.app") points at the
/// program inside it.
pub fn app_bundle_binary(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".app")?;
    Some(path.join("Contents").join("MacOS").join(stem))
}

fn usable(path: &Path) -> bool {
    path.is_file()
}

/// Locate a Chromium-based browser: the configured path, then common install locations.
pub fn find_browser(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(path) = configured.map(str::trim).filter(|p| !p.is_empty()) {
        let path = PathBuf::from(path);
        if usable(&path) {
            return Some(path);
        }
        if let Some(inner) = app_bundle_binary(&path).filter(|p| usable(p)) {
            return Some(inner);
        }
    }
    let var = |name: &str| std::env::var(name).ok();
    browser_candidates(Os::current(), &var).into_iter().find(|path| usable(path))
}

/// Every browser installed in a known place, for the settings page: (name, path).
pub fn installed_browsers() -> Vec<(String, PathBuf)> {
    let var = |name: &str| std::env::var(name).ok();
    let mut seen = std::collections::HashSet::new();
    browser_candidates(Os::current(), &var)
        .into_iter()
        .filter(|p| usable(p))
        .filter(|p| seen.insert(std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
        .map(|p| (browser_name(&p), p))
        .collect()
}

/// A readable name for a browser program: "Google Chrome Beta", "Microsoft Edge", "Chromium".
pub fn browser_name(path: &Path) -> String {
    let full = path.to_string_lossy().replace('\\', "/");
    let lower = full.to_ascii_lowercase();
    let file = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let base = if file.starts_with("msedge")
        || lower.contains("microsoft edge")
        || lower.contains("microsoft-edge")
        || lower.contains("com.microsoft.edge")
        || lower.contains("/edge/")
    {
        "Microsoft Edge"
    } else if lower.contains("brave") {
        "Brave"
    } else if lower.contains("vivaldi") {
        "Vivaldi"
    } else if lower.contains("ungoogled") {
        "Ungoogled Chromium"
    } else if lower.contains("chromium") {
        "Chromium"
    } else if lower.contains("chrome") {
        "Google Chrome"
    } else {
        return path
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or("Browser")
            .to_string();
    };
    let channel = if lower.contains("sxs") || lower.contains("canary") {
        " Canary"
    } else if lower.contains("for testing") {
        " for Testing"
    } else if lower.contains("beta") {
        " Beta"
    } else if lower.contains("nightly") {
        " Nightly"
    } else if lower.contains("unstable") || lower.contains(" dev.app") || lower.contains(" dev/") || lower.ends_with("-dev") {
        " Dev"
    } else {
        ""
    };
    let mut name = format!("{base}{channel}");
    if lower.contains("/snap/") {
        name.push_str(" (Snap)");
    } else if lower.contains("flatpak") {
        name.push_str(" (Flatpak)");
    }
    name
}

/// The DevTools address a browser prints on start: "DevTools listening on ws://127.0.0.1:9222/devtools/browser/<id>".
pub fn parse_devtools_line(line: &str) -> Option<(String, String)> {
    let rest = &line[line.find("ws://")? + 5..];
    let rest = rest.split_whitespace().next()?;
    let slash = rest.find('/')?;
    let (host, path) = rest.split_at(slash);
    let port = host.rsplit(':').next()?;
    (!port.is_empty() && port.chars().all(|c| c.is_ascii_digit())).then(|| (port.to_string(), path.to_string()))
}

/// Facts about the machine that change how a browser must start on Linux.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LaunchEnv {
    /// Running as root: Chromium refuses to start its sandbox.
    pub root: bool,
    /// Inside a container (Docker, Podman, ...), where the sandbox usually cannot start.
    pub container: bool,
    /// /dev/shm is missing or small (Docker gives 64 MB); pages crash when it fills up.
    pub small_shm: bool,
}

/// Flags every launch uses, plus the ones `os` needs.
pub fn launch_args(os: Os, env: LaunchEnv) -> Vec<String> {
    let mut args: Vec<String> = [
        "--headless=new",
        "--remote-debugging-port=0",
        "--remote-allow-origins=*",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-background-networking",
        "--disable-sync",
        "--hide-scrollbars",
        "--mute-audio",
        // Keep the page painting at full speed, so the panel's picture never stutters.
        "--disable-renderer-backgrounding",
        "--disable-background-timer-throttling",
        "--disable-backgrounding-occluded-windows",
        // No cast discovery (on macOS it asks for local network access) and no translate bar.
        "--disable-features=MediaRouter,DialMediaRouteProvider,Translate",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    match os {
        Os::Linux => {
            // Never wait on GNOME Keyring or KWallet.
            args.push("--password-store=basic".into());
            if env.root || env.container {
                args.push("--no-sandbox".into());
            }
            if env.container || env.small_shm {
                args.push("--disable-dev-shm-usage".into());
            }
        }
        // No keychain prompt for the browser's own cookie key.
        Os::Mac => args.push("--use-mock-keychain".into()),
        Os::Windows => {}
    }
    args
}

/// Whether /dev/shm (from /proc/mounts) is missing or under 512 MB.
pub fn shm_too_small(mounts: &str) -> bool {
    let Some(line) = mounts.lines().find(|l| l.split_whitespace().nth(1) == Some("/dev/shm")) else {
        return true;
    };
    let options = line.split_whitespace().nth(3).unwrap_or("");
    for option in options.split(',') {
        if let Some(size) = option.strip_prefix("size=") {
            let (digits, unit): (String, String) = size.chars().partition(|c| c.is_ascii_digit());
            let Ok(n) = digits.parse::<u64>() else { return false };
            let bytes = match unit.to_ascii_lowercase().as_str() {
                "k" => n * 1024,
                "m" => n * 1024 * 1024,
                "g" => n * 1024 * 1024 * 1024,
                _ => n,
            };
            return bytes < 512 * 1024 * 1024;
        }
    }
    // tmpfs without a size gets half the memory.
    false
}

#[cfg(all(unix, not(target_os = "macos")))]
fn detect_launch_env() -> LaunchEnv {
    let root = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(2).map(|uid| uid == "0"))
        })
        .unwrap_or(false);
    let container = Path::new("/.dockerenv").exists()
        || Path::new("/run/.containerenv").exists()
        || std::env::var_os("container").is_some()
        || std::fs::read_to_string("/proc/1/cgroup")
            .map(|c| c.contains("docker") || c.contains("kubepods") || c.contains("containerd") || c.contains("lxc"))
            .unwrap_or(false);
    let small_shm = std::fs::read_to_string("/proc/mounts").map(|m| shm_too_small(&m)).unwrap_or(false);
    LaunchEnv { root, container, small_shm }
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn detect_launch_env() -> LaunchEnv {
    LaunchEnv::default()
}

/// Snap and Flatpak browsers can only write inside their own folders, so they get a profile
/// there. `script` is the start of the program file, to spot Ubuntu's chromium-browser
/// wrapper that runs the snap.
pub fn sandboxed_profile_dir(binary: &Path, home: &Path, script: &str) -> Option<PathBuf> {
    let text = binary.to_string_lossy().replace('\\', "/");
    let file = binary.file_name()?.to_str()?;
    if text.starts_with("/snap/") {
        return Some(home.join("snap").join(file).join("common").join("serika-browser-profile"));
    }
    if text.contains("/flatpak/exports/bin/") {
        return Some(home.join(".var/app").join(file).join("data").join("serika-browser-profile"));
    }
    if let Some(at) = script.find("/snap/bin/") {
        let name: String = script[at + 10..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if !name.is_empty() {
            return Some(home.join("snap").join(name).join("common").join("serika-browser-profile"));
        }
    }
    None
}

/// Processes (pid, command line) that run a browser on `profile`, other than `own`.
pub fn orphan_pids(rows: &[(u32, String)], profile: &str, own: u32) -> Vec<u32> {
    let flag = format!("--user-data-dir={profile}");
    rows.iter()
        .filter(|(pid, _)| *pid != own)
        .filter(|(_, cmd)| {
            cmd.match_indices(&flag).any(|(at, _)| {
                let after = &cmd[at + flag.len()..];
                after.is_empty() || after.starts_with(' ') || after.starts_with('\0') || after.starts_with('"')
            })
        })
        .map(|(pid, _)| *pid)
        .collect()
}

fn normalize_url(raw: &str) -> Result<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(Error::msg("the address is empty"));
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Ok(raw.to_string());
    }
    if lower == "about:blank" {
        return Ok("about:blank".into());
    }
    let scheme_like = lower
        .split_once(':')
        .map(|(s, rest)| {
            !s.is_empty()
                && s.chars().all(|c| c.is_ascii_alphabetic())
                && !rest.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
                && s != "localhost"
        })
        .unwrap_or(false);
    if lower.contains("://") || scheme_like {
        return Err(Error::msg("only http and https pages can be opened"));
    }
    if !raw.contains(char::is_whitespace) {
        let host = raw.split(['/', '?', '#']).next().unwrap_or("");
        let (name, port) = split_host_port(host);
        let ipv4 = is_ipv4(name);
        let local = name.eq_ignore_ascii_case("localhost")
            || name.to_ascii_lowercase().ends_with(".localhost")
            || name == "[::1]"
            || ipv4;
        if local {
            return Ok(format!("http://{raw}"));
        }
        if let Some(port) = port {
            if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) && !name.is_empty() {
                // A single-word host with a port is a machine on the local network.
                let scheme = if name.contains('.') { "https" } else { "http" };
                return Ok(format!("{scheme}://{raw}"));
            }
        }
        let tld = name.rsplit('.').next().unwrap_or("");
        if name.contains('.') && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic() || c == '-') {
            return Ok(format!("https://{raw}"));
        }
    }
    // A phrase (or a single word) is a search.
    let query: String = raw
        .bytes()
        .flat_map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => vec![b as char],
            b' ' => vec!['+'],
            other => format!("%{other:02X}").chars().collect(),
        })
        .collect();
    Ok(format!("https://duckduckgo.com/?q={query}"))
}

fn split_host_port(host: &str) -> (&str, Option<&str>) {
    if host.starts_with('[') {
        return match host.find(']') {
            Some(end) => (&host[..=end], host[end + 1..].strip_prefix(':')),
            None => (host, None),
        };
    }
    match host.rsplit_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    }
}

fn is_ipv4(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
}

struct KeySpec {
    key: &'static str,
    code: &'static str,
    vk: u32,
    text: Option<&'static str>,
}

fn key_spec(name: &str) -> Option<KeySpec> {
    let spec = match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => KeySpec { key: "Enter", code: "Enter", vk: 13, text: Some("\r") },
        "tab" => KeySpec { key: "Tab", code: "Tab", vk: 9, text: None },
        "escape" | "esc" => KeySpec { key: "Escape", code: "Escape", vk: 27, text: None },
        "backspace" => KeySpec { key: "Backspace", code: "Backspace", vk: 8, text: None },
        "delete" => KeySpec { key: "Delete", code: "Delete", vk: 46, text: None },
        "arrowup" | "up" => KeySpec { key: "ArrowUp", code: "ArrowUp", vk: 38, text: None },
        "arrowdown" | "down" => KeySpec { key: "ArrowDown", code: "ArrowDown", vk: 40, text: None },
        "arrowleft" | "left" => KeySpec { key: "ArrowLeft", code: "ArrowLeft", vk: 37, text: None },
        "arrowright" | "right" => KeySpec { key: "ArrowRight", code: "ArrowRight", vk: 39, text: None },
        "pagedown" => KeySpec { key: "PageDown", code: "PageDown", vk: 34, text: None },
        "pageup" => KeySpec { key: "PageUp", code: "PageUp", vk: 33, text: None },
        "home" => KeySpec { key: "Home", code: "Home", vk: 36, text: None },
        "end" => KeySpec { key: "End", code: "End", vk: 35, text: None },
        "space" => KeySpec { key: " ", code: "Space", vk: 32, text: Some(" ") },
        _ => return None,
    };
    Some(spec)
}

/// The physical key behind a character, for pages that look at `event.code` or `keyCode`.
fn char_codes(c: char) -> (String, u32) {
    if c.is_ascii_alphabetic() {
        let up = c.to_ascii_uppercase();
        (format!("Key{up}"), up as u32)
    } else if c.is_ascii_digit() {
        (format!("Digit{c}"), c as u32)
    } else if c == ' ' {
        ("Space".into(), 32)
    } else {
        (String::new(), 0)
    }
}

/// One step of keyboard input: a DevTools key event, or text inserted as a whole (a paste,
/// or what an input method composed).
#[derive(Debug, Clone, PartialEq)]
pub enum KeyStep {
    Event(Value),
    Insert(String),
}

const CTRL_OR_META: u32 = 2 | 4;

/// On macOS a page only edits on Command shortcuts when the key event names the editing
/// command (elsewhere the page maps the keys itself).
pub fn mac_editing_command(key: &str, modifiers: u32) -> Option<&'static str> {
    if modifiers & 4 == 0 {
        return None;
    }
    let shift = modifiers & 8 != 0;
    match key.to_ascii_lowercase().as_str() {
        "a" => Some("selectAll"),
        "z" if shift => Some("redo"),
        "z" => Some("undo"),
        "y" => Some("redo"),
        "x" => Some("cut"),
        "c" => Some("copy"),
        "v" => Some("paste"),
        _ => None,
    }
}

/// The DevTools events for a key press from the panel.
pub fn key_steps(key: &str, text: &str, modifiers: u32) -> Vec<KeyStep> {
    let mut steps = Vec::new();
    if !key.is_empty() {
        if let Some(spec) = key_spec(key) {
            let typed = spec.text.filter(|_| modifiers & CTRL_OR_META == 0);
            let mut down = json!({
                "type": if typed.is_some() { "keyDown" } else { "rawKeyDown" },
                "key": spec.key, "code": spec.code, "modifiers": modifiers,
                "windowsVirtualKeyCode": spec.vk, "nativeVirtualKeyCode": spec.vk,
            });
            if let Some(text) = typed {
                down["text"] = json!(text);
                down["unmodifiedText"] = json!(text);
            }
            steps.push(KeyStep::Event(down));
            steps.push(KeyStep::Event(json!({
                "type": "keyUp", "key": spec.key, "code": spec.code, "modifiers": modifiers,
                "windowsVirtualKeyCode": spec.vk, "nativeVirtualKeyCode": spec.vk,
            })));
        } else {
            let mut chars = key.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                // A shortcut such as Ctrl+Z: the page sees the key, nothing is typed.
                let (code, vk) = char_codes(c);
                for kind in ["rawKeyDown", "keyUp"] {
                    steps.push(KeyStep::Event(json!({
                        "type": kind, "key": c.to_string(), "code": code, "modifiers": modifiers,
                        "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk,
                    })));
                }
            }
        }
    }
    if !text.is_empty() {
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if !c.is_control() => {
                let (code, vk) = char_codes(c);
                let shift = modifiers & 8;
                steps.push(KeyStep::Event(json!({
                    "type": "keyDown", "key": c.to_string(), "code": code, "text": c.to_string(),
                    "unmodifiedText": c.to_string(), "modifiers": shift,
                    "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk,
                })));
                steps.push(KeyStep::Event(json!({
                    "type": "keyUp", "key": c.to_string(), "code": code, "modifiers": shift,
                    "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk,
                })));
            }
            (Some(_), _) => steps.push(KeyStep::Insert(text.to_string())),
            _ => {}
        }
    }
    steps
}

const SNAPSHOT_JS: &str = r#"(() => {
  const visible = (el) => {
    const r = el.getBoundingClientRect();
    const s = getComputedStyle(el);
    return r.width > 1 && r.height > 1 && s.visibility !== 'hidden' && s.display !== 'none'
      && r.bottom > 0 && r.right > 0 && r.top < innerHeight * 2.5 && r.left < innerWidth;
  };
  document.querySelectorAll('[data-serika-i]').forEach((e) => e.removeAttribute('data-serika-i'));
  const sel = 'a[href],button,input,textarea,select,summary,[role=button],[role=link],[role=tab],[role=menuitem],[role=checkbox],[onclick],[contenteditable=true]';
  const elements = [];
  let n = 1;
  for (const el of document.querySelectorAll(sel)) {
    if (!visible(el)) continue;
    if (n > 90) break;
    el.setAttribute('data-serika-i', String(n));
    const tag = el.tagName.toLowerCase();
    const label = (el.getAttribute('aria-label') || el.innerText || el.value || el.placeholder || el.title || el.alt || '')
      .replace(/\s+/g, ' ').trim().slice(0, 90);
    elements.push({ id: n, tag, kind: el.type || null, label, href: el.href || null, placeholder: el.placeholder || null });
    n++;
  }
  const text = (document.body ? document.body.innerText : '').replace(/\n{3,}/g, '\n\n').trim().slice(0, 7000);
  return JSON.stringify({ url: location.href, title: document.title, text, elements,
    scroll_y: Math.round(scrollY), scroll_height: document.documentElement.scrollHeight });
})()"#;

/// The cursor a real browser would show at (x, y).
fn cursor_script(x: f64, y: f64) -> String {
    format!(
        r#"((x, y) => {{
  const el = document.elementFromPoint(x, y);
  if (!el) return 'default';
  const c = getComputedStyle(el).cursor;
  if (c && c !== 'auto') return c;
  const field = el.closest('input,textarea,[contenteditable=""],[contenteditable=true]');
  if (field) {{
    const t = (field.type || '').toLowerCase();
    if (!['button','submit','checkbox','radio','range','color','file','image','reset'].includes(t)) return 'text';
  }}
  if (el.closest('a[href]')) return 'pointer';
  const r = document.caretRangeFromPoint && document.caretRangeFromPoint(x, y);
  if (r && r.startContainer.nodeType === 3 && /\S/.test(r.startContainer.data)) {{
    const range = document.createRange();
    range.selectNodeContents(r.startContainer);
    for (const b of range.getClientRects())
      if (x >= b.left && x <= b.right && y >= b.top && y <= b.bottom) return 'text';
  }}
  return 'default';
}})({x}, {y})"#
    )
}

async fn dispatch_input(cdp: &Cdp, session: &str, input: &Input) -> Result<()> {
    match input {
        Input::Mouse { kind, x, y, button, buttons, clicks, modifiers } => {
            let event = match kind.as_str() {
                "down" => "mousePressed",
                "up" => "mouseReleased",
                _ => "mouseMoved",
            };
            let button = match button.as_str() {
                "left" | "right" | "middle" => button.as_str(),
                _ => "none",
            };
            let clicks = if kind == "move" { 0 } else { (*clicks).max(1) };
            cdp.call(
                "Input.dispatchMouseEvent",
                json!({"type": event, "x": x, "y": y, "button": button, "buttons": buttons,
                       "clickCount": clicks, "modifiers": modifiers}),
                Some(session),
            )
            .await?;
        }
        Input::Wheel { x, y, dx, dy, modifiers } => {
            cdp.call(
                "Input.dispatchMouseEvent",
                json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy, "modifiers": modifiers}),
                Some(session),
            )
            .await?;
        }
        Input::Key { key, text, modifiers } => {
            let command = (Os::current() == Os::Mac).then(|| mac_editing_command(key, *modifiers)).flatten();
            for step in key_steps(key, text, *modifiers) {
                match step {
                    KeyStep::Event(mut params) => {
                        if let Some(command) = command.filter(|_| params["type"] == "rawKeyDown") {
                            params["commands"] = json!([command]);
                        }
                        cdp.call("Input.dispatchKeyEvent", params, Some(session)).await?;
                    }
                    KeyStep::Insert(text) => {
                        cdp.call("Input.insertText", json!({"text": text}), Some(session)).await?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Sends panel input to the tab in front, in order. While the browser is busy with one event
/// the next ones wait here, and moves and wheel turns that piled up are merged.
async fn input_loop(live: Arc<Mutex<Option<Live>>>, shared: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<Input>) {
    while let Some(first) = rx.recv().await {
        let mut batch = vec![first];
        while batch.len() < 512 {
            match rx.try_recv() {
                Ok(more) => batch.push(more),
                Err(_) => break,
            }
        }
        let batch = coalesce_input(batch);
        let target = {
            let guard = live.lock().await;
            guard
                .as_ref()
                .filter(|l| !l.tabs.is_empty())
                .map(|l| (l.cdp.clone(), l.session()))
        };
        let Some((cdp, session)) = target else { continue };
        let mut hover = None;
        for input in &batch {
            let _ = dispatch_input(&cdp, &session, input).await;
            if let Input::Mouse { kind, x, y, buttons, .. } = input {
                if kind == "move" && *buttons == 0 {
                    hover = Some((*x, *y));
                }
            }
        }
        if let Some(point) = hover {
            *shared.hover.lock().unwrap_or_else(|e| e.into_inner()) = Some(point);
            if !shared.probing.swap(true, Ordering::SeqCst) {
                tokio::spawn(probe_cursor(cdp, session, shared.clone()));
            }
        }
    }
}

/// Ask the page which cursor belongs under the mouse until the mouse rests.
async fn probe_cursor(cdp: Arc<Cdp>, session: String, shared: Arc<Shared>) {
    let mut probed: Option<(f64, f64)> = None;
    loop {
        let point = *shared.hover.lock().unwrap_or_else(|e| e.into_inner());
        let Some((x, y)) = point.filter(|p| Some(*p) != probed) else {
            shared.probing.store(false, Ordering::SeqCst);
            // A move that landed between the check and clearing the flag gets probed too.
            let pending = *shared.hover.lock().unwrap_or_else(|e| e.into_inner());
            if pending.is_some() && pending != probed && !shared.probing.swap(true, Ordering::SeqCst) {
                continue;
            }
            break;
        };
        probed = Some((x, y));
        let started = Instant::now();
        let value = cdp
            .call(
                "Runtime.evaluate",
                json!({"expression": cursor_script(x, y), "returnByValue": true}),
                Some(&session),
            )
            .await
            .ok()
            .and_then(|r| r.get("result").and_then(|r| r.get("value")).and_then(|v| v.as_str()).map(str::to_string));
        if let Some(cursor) = value {
            let changed = {
                let mut last = shared.cursor.lock().unwrap_or_else(|e| e.into_inner());
                let changed = *last != cursor;
                *last = cursor.clone();
                changed
            };
            if changed {
                let tab = shared.target_of(&session).unwrap_or_default();
                shared.notify("cursor", &tab, &cursor);
            }
        }
        // At most ~15 probes a second; the last position is always probed.
        let rest = Duration::from_millis(60).saturating_sub(started.elapsed());
        tokio::time::sleep(rest).await;
    }
}

/// Follows page loads, address and title changes, and popups in every tab, and reports
/// them, so the panel never has to ask.
async fn watch_events(mut events: broadcast::Receiver<Value>, shared: Arc<Shared>) {
    loop {
        let event = match events.recv().await {
            Ok(event) => event,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => break,
        };
        let method = event.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = event.get("params").cloned().unwrap_or(Value::Null);
        let s = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let (kind, tab) = match method {
            "Target.targetInfoChanged" => {
                let info = params.get("targetInfo").cloned().unwrap_or(Value::Null);
                let id = s(&info, "targetId");
                if !shared.is_tab(&id) {
                    continue;
                }
                ("info", id)
            }
            "Target.targetCreated" => {
                let info = params.get("targetInfo").cloned().unwrap_or(Value::Null);
                let opener = s(&info, "openerId");
                if s(&info, "type") != "page" || opener.is_empty() || !shared.is_tab(&opener) {
                    continue;
                }
                ("popup", opener)
            }
            "Target.targetDestroyed" => {
                let id = s(&params, "targetId");
                if !shared.is_tab(&id) {
                    continue;
                }
                ("closed", id)
            }
            _ => {
                let session = event.get("sessionId").and_then(|s| s.as_str()).unwrap_or("");
                let Some(target) = shared.target_of(session) else { continue };
                let main_frame = s(&params, "frameId") == target;
                let kind = match method {
                    "Page.frameStartedLoading" if main_frame => {
                        shared.set_loading(&target, true);
                        "start"
                    }
                    "Page.frameNavigated" => {
                        let frame = params.get("frame").cloned().unwrap_or(Value::Null);
                        if frame.get("parentId").is_some() {
                            continue;
                        }
                        "commit"
                    }
                    "Page.navigatedWithinDocument" if main_frame => "url",
                    "Page.domContentEventFired" => "dom",
                    "Page.loadEventFired" => "load",
                    "Page.frameStoppedLoading" if main_frame => {
                        shared.set_loading(&target, false);
                        "stop"
                    }
                    _ => continue,
                };
                (kind, target)
            }
        };
        shared.notify(kind, &tab, "");
    }
}

impl BrowserHost {
    pub fn new(profile_dir: PathBuf, binary: Option<String>) -> Self {
        Self {
            active_profile: StdMutex::new(profile_dir.clone()),
            profile_dir,
            binary: StdMutex::new(binary),
            live: Arc::new(Mutex::new(None)),
            view: StdMutex::new(View { width: VIEW_WIDTH, height: VIEW_HEIGHT, scale: 1.0 }),
            user_agent: StdMutex::new(None),
            stream: StdMutex::new(None),
            stream_session: StdMutex::new(None),
            stream_gen: Arc::new(AtomicU64::new(0)),
            favicons: StdMutex::new(HashMap::new()),
            shared: Arc::new(Shared::default()),
            input: StdMutex::new(None),
            scale_hint: StdMutex::new(1.0),
        }
    }

    /// The densest screen's devicePixelRatio; used when the browser starts.
    pub fn set_scale_hint(&self, scale: f64) {
        if scale.is_finite() && scale > 0.0 {
            *self.scale_hint.lock().unwrap_or_else(|e| e.into_inner()) = scale;
        }
    }

    fn view(&self) -> View {
        *self.view.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn binary(&self) -> Option<String> {
        self.binary.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Use another browser program (None: find one). Applies the next time the browser starts.
    pub fn set_binary(&self, path: Option<String>) {
        *self.binary.lock().unwrap_or_else(|e| e.into_inner()) = path.filter(|p| !p.trim().is_empty());
    }

    pub fn detected_binary(&self) -> Option<PathBuf> {
        find_browser(self.binary().as_deref())
    }

    /// The profile folder the browser keeps cookies and history in.
    pub fn profile_path(&self) -> PathBuf {
        self.active_profile.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Report loads, address changes, popups and the cursor to `sink` (None stops).
    pub fn set_change_sink(&self, sink: Option<ChangeSink>) {
        *self.shared.changes.lock().unwrap_or_else(|e| e.into_inner()) = sink;
    }

    pub async fn is_running(&self) -> bool {
        self.live.lock().await.is_some()
    }

    pub async fn shutdown(&self) {
        self.stream_gen.fetch_add(1, Ordering::SeqCst);
        *self.stream_session.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(mut live) = self.live.lock().await.take() {
            let _ = tokio::time::timeout(Duration::from_secs(3), live.cdp.call("Browser.close", json!({}), None)).await;
            let _ = live.child.kill().await;
        }
        self.shared.sessions.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.shared.loading.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Stream the active tab to `sink` (None stops). Frames arrive whenever the page changes.
    pub async fn set_stream(&self, sink: Option<ScreenSink>) {
        let starting = sink.is_some();
        *self.stream.lock().unwrap_or_else(|e| e.into_inner()) = sink;
        if starting {
            // Start again with the new sink. (Stopping needs to know which tab streams.)
            *self.stream_session.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        self.sync_stream().await;
    }

    /// Keep the screencast on the tab in front, at the current size.
    async fn sync_stream(&self) {
        let sink = self.stream.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let target = {
            let guard = self.live.lock().await;
            guard.as_ref().filter(|l| !l.tabs.is_empty()).map(|l| (l.cdp.clone(), l.session()))
        };
        let current = self.stream_session.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match (sink, target) {
            (Some(sink), Some((cdp, session))) => {
                if current.as_deref() == Some(session.as_str()) {
                    return;
                }
                if let Some(old) = current {
                    let _ = cdp.call("Page.stopScreencast", json!({}), Some(&old)).await;
                }
                let generation = self.stream_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let gen = self.stream_gen.clone();
                let mut events = cdp.events.subscribe();
                let view = self.view();
                let (max_width, max_height) = view.device_size();
                let started = cdp
                    .call(
                        "Page.startScreencast",
                        json!({"format": "jpeg", "quality": view.screencast_quality(),
                               "maxWidth": max_width, "maxHeight": max_height, "everyNthFrame": 1}),
                        Some(&session),
                    )
                    .await;
                if started.is_err() {
                    return;
                }
                *self.stream_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(session.clone());
                tokio::spawn(async move {
                    loop {
                        let event = match events.recv().await {
                            Ok(event) => event,
                            // A burst of events: keep going, the next frame replaces the lost one.
                            Err(RecvError::Lagged(_)) => continue,
                            Err(RecvError::Closed) => break,
                        };
                        if gen.load(Ordering::SeqCst) != generation {
                            break;
                        }
                        if event.get("method").and_then(|m| m.as_str()) != Some("Page.screencastFrame")
                            || event.get("sessionId").and_then(|s| s.as_str()) != Some(session.as_str())
                        {
                            continue;
                        }
                        let params = event.get("params").cloned().unwrap_or(Value::Null);
                        if let Some(ack) = params.get("sessionId").cloned() {
                            let cdp = cdp.clone();
                            let session = session.clone();
                            tokio::spawn(async move {
                                let _ = cdp.call("Page.screencastFrameAck", json!({"sessionId": ack}), Some(&session)).await;
                            });
                        }
                        let data = params.get("data").and_then(|d| d.as_str()).unwrap_or("").to_string();
                        let meta = params.get("metadata").cloned().unwrap_or(Value::Null);
                        let w = meta.get("deviceWidth").and_then(|v| v.as_f64()).unwrap_or(0.0) as u32;
                        let h = meta.get("deviceHeight").and_then(|v| v.as_f64()).unwrap_or(0.0) as u32;
                        if !data.is_empty() {
                            sink(data, w, h);
                        }
                    }
                });
            }
            (None, Some((cdp, _))) => {
                if let Some(old) = current {
                    self.stream_gen.fetch_add(1, Ordering::SeqCst);
                    let _ = cdp.call("Page.stopScreencast", json!({}), Some(&old)).await;
                    *self.stream_session.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
            }
            _ => {}
        }
    }

    /// Queue input from the panel for the tab in front. Returns at once; events reach the
    /// page in the order they were queued. Does nothing while the browser is closed.
    pub fn send_input(&self, input: Input) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let mut guard = self.input.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().map(|tx| tx.is_closed()).unwrap_or(true) {
            let (tx, rx) = mpsc::unbounded_channel();
            handle.spawn(input_loop(self.live.clone(), self.shared.clone(), rx));
            *guard = Some(tx);
        }
        if let Some(tx) = guard.as_ref() {
            let _ = tx.send(input);
        }
    }

    /// Raw mouse input from the panel: move, down, up. `buttons` is the held-button mask.
    pub async fn mouse(&self, kind: &str, x: f64, y: f64, button: &str, buttons: u32, clicks: u32) -> Result<()> {
        let (cdp, session) = self.live().await?;
        dispatch_input(
            &cdp,
            &session,
            &Input::Mouse {
                kind: kind.to_string(),
                x,
                y,
                button: button.to_string(),
                buttons,
                clicks,
                modifiers: 0,
            },
        )
        .await
    }

    /// The text selected on the page (or in the focused field), for the system clipboard.
    pub async fn selection(&self) -> Result<String> {
        let (cdp, session) = self.live().await?;
        let value = self
            .eval(
                &cdp,
                &session,
                "(() => { const a = document.activeElement; if (a && typeof a.selectionStart === 'number' && a.value !== undefined) return a.value.substring(a.selectionStart, a.selectionEnd); return String(getSelection() || ''); })()",
            )
            .await?;
        Ok(value.as_str().unwrap_or("").to_string())
    }

    /// Select everything in the focused field, or the whole page.
    pub async fn select_all(&self) -> Result<()> {
        let (cdp, session) = self.live().await?;
        let _ = self.eval(&cdp, &session, "document.execCommand('selectAll')").await;
        Ok(())
    }

    /// The connection and the active tab, starting the browser when it is not running.
    async fn live(&self) -> Result<(Arc<Cdp>, String)> {
        let mut guard = self.live.lock().await;
        if let Some(live) = guard.as_mut() {
            if matches!(live.child.try_wait(), Ok(None)) && !live.tabs.is_empty() {
                return Ok((live.cdp.clone(), live.session()));
            }
            *guard = None;
        }
        let live = self.launch().await?;
        let out = (live.cdp.clone(), live.session());
        *guard = Some(live);
        Ok(out)
    }

    async fn apply_metrics(&self, cdp: &Cdp, session: &str) -> Result<()> {
        let view = self.view();
        cdp.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width": view.width, "height": view.height, "deviceScaleFactor": view.scale, "mobile": false}),
            Some(session),
        )
        .await?;
        Ok(())
    }

    /// Attach to a page target and give it the shared viewport.
    async fn attach(&self, cdp: &Cdp, target: &str) -> Result<Tab> {
        let attached = cdp
            .call("Target.attachToTarget", json!({"targetId": target, "flatten": true}), None)
            .await?;
        let session = attached
            .get("sessionId")
            .and_then(|id| id.as_str())
            .map(str::to_string)
            .ok_or_else(|| Error::msg("could not attach to the browser tab"))?;
        self.shared
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session.clone(), target.to_string());
        cdp.call("Page.enable", json!({}), Some(&session)).await?;
        let agent = self.user_agent.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(agent) = agent {
            let _ = cdp
                .call("Emulation.setUserAgentOverride", json!({"userAgent": agent}), Some(&session))
                .await;
        }
        self.apply_metrics(cdp, &session).await?;
        Ok(Tab {
            target: target.to_string(),
            session,
        })
    }

    /// Targets the browser reports.
    async fn targets(cdp: &Cdp) -> Option<Vec<TargetRow>> {
        let list = cdp.call("Target.getTargets", json!({}), None).await.ok()?;
        Some(
            list.get("targetInfos")
                .and_then(|l| l.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|t| {
                            let s = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let id = s("targetId");
                            (!id.is_empty()).then(|| TargetRow {
                                kind: s("type"),
                                title: s("title"),
                                url: s("url"),
                                opener: t.get("openerId").and_then(|v| v.as_str()).map(str::to_string),
                                id,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
        )
    }

    /// Pages opened by one of our tabs (target=_blank links, window.open) become tabs too,
    /// and the newest one is shown. Tabs a page closed itself (window.close) go away.
    async fn adopt_popups(&self) {
        let mut guard = self.live.lock().await;
        let Some(live) = guard.as_mut() else { return };
        let cdp = live.cdp.clone();
        let Some(rows) = Self::targets(&cdp).await else { return };
        let gone: Vec<usize> = live
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| !rows.iter().any(|r| r.id == t.target))
            .map(|(i, _)| i)
            .collect();
        for index in gone.into_iter().rev() {
            if live.tabs.len() <= 1 {
                break;
            }
            let tab = live.tabs.remove(index);
            self.shared.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(&tab.session);
            if live.active > index || live.active >= live.tabs.len() {
                live.active = live.active.saturating_sub(1);
            }
        }
        for row in rows {
            let ours = live.tabs.iter().any(|t| t.target == row.id);
            let from_us = row
                .opener
                .as_ref()
                .map(|o| live.tabs.iter().any(|t| &t.target == o))
                .unwrap_or(false);
            if row.kind != "page" || ours || !from_us || live.tabs.len() >= MAX_TABS {
                continue;
            }
            if let Ok(tab) = self.attach(&cdp, &row.id).await {
                live.tabs.push(tab);
                live.active = live.tabs.len() - 1;
            }
        }
    }

    async fn tab_infos(&self, cdp: &Cdp) -> (Vec<TabInfo>, String) {
        let (ids, active) = {
            let guard = self.live.lock().await;
            match guard.as_ref() {
                Some(live) => (
                    live.tabs.iter().map(|t| t.target.clone()).collect::<Vec<_>>(),
                    live.tabs.get(live.active).map(|t| t.target.clone()).unwrap_or_default(),
                ),
                None => (Vec::new(), String::new()),
            }
        };
        let known = Self::targets(cdp).await.unwrap_or_default();
        let tabs = ids
            .iter()
            .map(|id| {
                let found = known.iter().find(|t| &t.id == id);
                TabInfo {
                    id: id.clone(),
                    title: found.map(|t| t.title.clone()).unwrap_or_default(),
                    url: found.map(|t| t.url.clone()).unwrap_or_default(),
                    active: *id == active,
                    favicon: self.favicons.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned().unwrap_or_default(),
                    loading: self.shared.is_loading(id),
                }
            })
            .collect();
        (tabs, active)
    }

    /// Open a blank tab and put it in front.
    async fn create_tab(&self) -> Result<()> {
        let (cdp, _) = self.live().await?;
        let mut guard = self.live.lock().await;
        let live = guard.as_mut().ok_or_else(|| Error::msg("the browser closed"))?;
        if live.tabs.len() >= MAX_TABS {
            return Err(Error::msg(format!("at most {MAX_TABS} tabs can be open")));
        }
        let created = cdp
            .call("Target.createTarget", json!({"url": "about:blank"}), None)
            .await?;
        let id = created
            .get("targetId")
            .and_then(|id| id.as_str())
            .ok_or_else(|| Error::msg("the browser did not open a tab"))?
            .to_string();
        let tab = self.attach(&cdp, &id).await?;
        live.tabs.push(tab);
        live.active = live.tabs.len() - 1;
        Ok(())
    }

    /// Open a tab, optionally at an address, and show it.
    pub async fn new_tab(&self, url: Option<&str>) -> Result<(Snapshot, Frame)> {
        let target = url
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(normalize_url)
            .transpose()?;
        self.create_tab().await?;
        match target {
            Some(target) => self.open(&target).await,
            None => self.finish().await,
        }
    }

    /// Put a tab in front. `id` is a tab id or its 1-based position.
    async fn activate_tab(&self, id: &str) -> Result<()> {
        let (cdp, _) = self.live().await?;
        let mut guard = self.live.lock().await;
        let live = guard.as_mut().ok_or_else(|| Error::msg("the browser closed"))?;
        let index = live
            .tabs
            .iter()
            .position(|t| t.target == id)
            .or_else(|| id.trim().parse::<usize>().ok().filter(|n| *n >= 1).map(|n| n - 1))
            .filter(|i| *i < live.tabs.len())
            .ok_or_else(|| Error::msg(format!("there is no tab {id}")))?;
        live.active = index;
        let _ = cdp
            .call("Target.activateTarget", json!({"targetId": live.tabs[index].target}), None)
            .await;
        Ok(())
    }

    /// Show another tab. `id` is a tab id or its 1-based position.
    pub async fn switch_tab(&self, id: &str) -> Result<(Snapshot, Frame)> {
        self.activate_tab(id).await?;
        self.finish().await
    }

    /// Close a tab. Closing the last one closes the browser (None).
    pub async fn close_tab(&self, id: &str) -> Result<Option<Frame>> {
        let (cdp, _) = self.live().await?;
        let empty = {
            let mut guard = self.live.lock().await;
            let live = guard.as_mut().ok_or_else(|| Error::msg("the browser closed"))?;
            let index = live
                .tabs
                .iter()
                .position(|t| t.target == id)
                .ok_or_else(|| Error::msg(format!("there is no tab {id}")))?;
            let tab = live.tabs.remove(index);
            self.shared.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(&tab.session);
            let _ = cdp
                .call("Target.closeTarget", json!({"targetId": tab.target}), None)
                .await;
            if live.active > index || live.active >= live.tabs.len() {
                live.active = live.active.saturating_sub(1);
            }
            live.tabs.is_empty()
        };
        if empty {
            self.shutdown().await;
            return Ok(None);
        }
        self.panel_frame().await.map(Some)
    }

    /// Render every tab at the panel's size (CSS pixels) and pixel density (`scale`), so the
    /// picture is sharp on high-DPI screens. Sizes are clamped to what a page can use.
    pub async fn resize(&self, width: u32, height: u32, scale: f64) -> Result<Option<Frame>> {
        let view = view_metrics(width, height, scale);
        if self.view() == view {
            return Ok(None);
        }
        *self.view.lock().unwrap_or_else(|e| e.into_inner()) = view;
        let sessions: Vec<(Arc<Cdp>, String)> = {
            let guard = self.live.lock().await;
            match guard.as_ref() {
                Some(live) => live
                    .tabs
                    .iter()
                    .map(|t| (live.cdp.clone(), t.session.clone()))
                    .collect(),
                None => return Ok(None),
            }
        };
        for (cdp, session) in sessions {
            let _ = self.apply_metrics(&cdp, &session).await;
        }
        // The screencast's frame size follows the viewport: start it again at the new size.
        *self.stream_session.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.panel_frame().await.map(Some)
    }

    /// A new frame when the browser is already open; never starts it.
    pub async fn frame_if_running(&self) -> Result<Option<Frame>> {
        if !self.is_running().await {
            return Ok(None);
        }
        self.frame().await.map(Some)
    }

    async fn launch(&self) -> Result<Live> {
        let binary = find_browser(self.binary().as_deref()).ok_or_else(|| {
            Error::msg(
                "no Chromium-based browser found. Install Google Chrome, Microsoft Edge, Chromium, Brave or Vivaldi, \
                 or set its path in Settings → Browser.",
            )
        })?;
        let home = dirs::home_dir().unwrap_or_default();
        let script = read_script_head(&binary);
        let profile = sandboxed_profile_dir(&binary, &home, &script).unwrap_or_else(|| self.profile_dir.clone());
        *self.active_profile.lock().unwrap_or_else(|e| e.into_inner()) = profile.clone();
        std::fs::create_dir_all(&profile)?;
        let port_file = profile.join("DevToolsActivePort");
        let mut attempt = 0;
        let (child, port, path) = loop {
            attempt += 1;
            let _ = std::fs::remove_file(&port_file);
            let announced: Arc<StdMutex<Option<(String, String)>>> = Arc::new(StdMutex::new(None));
            let mut child = self.spawn_browser(&binary, &profile, announced.clone())?;
            match wait_for_port(&port_file, &mut child, &announced).await {
                PortWait::Ready(port, path) => break (child, port, path),
                // A browser left over from a crashed or killed run still holds the profile:
                // the new one hands over to it and exits. Clear it out and try once more.
                PortWait::Exited if attempt == 1 => {
                    kill_profile_orphans(&profile, &binary).await;
                    tokio::time::sleep(Duration::from_millis(600)).await;
                }
                PortWait::Exited => {
                    return Err(Error::msg(
                        "the browser closed right after starting. Another copy may be using Serika's browser profile; \
                         close it or restart the app.",
                    ))
                }
                PortWait::TimedOut => {
                    let _ = child.kill().await;
                    if attempt == 1 {
                        kill_profile_orphans(&profile, &binary).await;
                        continue;
                    }
                    return Err(Error::msg("the browser did not open its debugging port"));
                }
            }
        };
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}{path}"))
            .await
            .map_err(|err| Error::msg(format!("could not connect to the browser: {err}")))?;
        let (sink, mut stream) = socket.split();
        let pending: Pending = Arc::new(StdMutex::new(HashMap::new()));
        let (events, _) = broadcast::channel(1024);
        let cdp = Arc::new(Cdp {
            sink: Mutex::new(sink),
            pending: pending.clone(),
            events: events.clone(),
            next: AtomicU64::new(1),
        });
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Message::Text(text) = message else { continue };
                let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                    continue;
                };
                if let Some(id) = value.get("id").and_then(|id| id.as_u64()) {
                    let sender = pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    if let Some(sender) = sender {
                        let _ = sender.send(value);
                    }
                } else {
                    let _ = events.send(value);
                }
            }
            // Wake everyone still waiting for an answer.
            pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
        });
        self.shared.sessions.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.shared.loading.lock().unwrap_or_else(|e| e.into_inner()).clear();
        tokio::spawn(watch_events(cdp.events.subscribe(), self.shared.clone()));
        let _ = cdp.call("Target.setDiscoverTargets", json!({"discover": true}), None).await;

        if let Ok(version) = cdp.call("Browser.getVersion", json!({}), None).await {
            if let Some(agent) = version.get("userAgent").and_then(|a| a.as_str()) {
                *self.user_agent.lock().unwrap_or_else(|e| e.into_inner()) = Some(normal_user_agent(agent));
            }
        }
        let targets = cdp.call("Target.getTargets", json!({}), None).await?;
        let page = targets
            .get("targetInfos")
            .and_then(|list| list.as_array())
            .and_then(|list| {
                list.iter()
                    .find(|t| t.get("type").and_then(|k| k.as_str()) == Some("page"))
                    .and_then(|t| t.get("targetId").and_then(|id| id.as_str()).map(str::to_string))
            });
        let target_id = match page {
            Some(id) => id,
            None => cdp
                .call("Target.createTarget", json!({"url": "about:blank"}), None)
                .await?
                .get("targetId")
                .and_then(|id| id.as_str())
                .map(str::to_string)
                .ok_or_else(|| Error::msg("the browser did not open a tab"))?,
        };
        let tab = self.attach(&cdp, &target_id).await?;
        Ok(Live {
            child,
            cdp,
            tabs: vec![tab],
            active: 0,
        })
    }

    fn spawn_browser(&self, binary: &Path, profile: &Path, announced: Arc<StdMutex<Option<(String, String)>>>) -> Result<Child> {
        let mut command = Command::new(binary);
        let view = self.view();
        let scale = launch_device_scale(view.scale, *self.scale_hint.lock().unwrap_or_else(|e| e.into_inner()));
        command
            .args(launch_args(Os::current(), detect_launch_env()))
            .arg(format!("--window-size={},{}", view.width, view.height))
            // The screencast never delivers more pixels than the headless window has, so the
            // window gets the screen's density; pages then render at it through emulation.
            .args((scale > 1.0).then(|| format!("--force-device-scale-factor={scale}")))
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("about:blank")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command
            .spawn()
            .map_err(|err| Error::msg(format!("could not start {}: {err}", binary.display())))?;
        #[cfg(windows)]
        job::adopt(&child);
        // The browser prints its DevTools address; sandboxed browsers (Snap, Flatpak) may not
        // write the port file where we can see it. Keep reading so the pipe never fills.
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(found) = parse_devtools_line(&line) {
                        *announced.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
                    }
                }
            });
        }
        Ok(child)
    }

    async fn eval(&self, cdp: &Cdp, session: &str, expression: &str) -> Result<Value> {
        let result = cdp
            .call(
                "Runtime.evaluate",
                json!({"expression": expression, "returnByValue": true, "awaitPromise": true}),
                Some(session),
            )
            .await?;
        if let Some(exception) = result.get("exceptionDetails") {
            let text = exception
                .get("exception")
                .and_then(|e| e.get("description"))
                .and_then(|d| d.as_str())
                .or_else(|| exception.get("text").and_then(|t| t.as_str()))
                .unwrap_or("script error");
            return Err(Error::msg(format!("page script failed: {text}")));
        }
        Ok(result
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    async fn history(&self, cdp: &Cdp, session: &str) -> (bool, bool) {
        let Ok(history) = cdp.call("Page.getNavigationHistory", json!({}), Some(session)).await
        else {
            return (false, false);
        };
        let index = history.get("currentIndex").and_then(|i| i.as_i64()).unwrap_or(0);
        let count = history
            .get("entries")
            .and_then(|e| e.as_array())
            .map(|e| e.len() as i64)
            .unwrap_or(0);
        (index > 0, index + 1 < count)
    }

    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(450)).await;
    }

    /// A screenshot of what the tab shows, at CSS size (the model gets the same picture on a
    /// high-DPI screen as anywhere else).
    async fn capture(&self, cdp: &Cdp, session: &str) -> Option<String> {
        let view = self.view();
        let mut params = json!({"format": "jpeg", "quality": 60});
        if (view.scale - 1.0).abs() > 0.01 {
            if let Ok(metrics) = cdp.call("Page.getLayoutMetrics", json!({}), Some(session)).await {
                let vv = metrics.get("cssVisualViewport").cloned().unwrap_or(Value::Null);
                let n = |k: &str| vv.get(k).and_then(|v| v.as_f64());
                if let (Some(x), Some(y), Some(w), Some(h)) = (n("pageX"), n("pageY"), n("clientWidth"), n("clientHeight")) {
                    params["clip"] = json!({"x": x, "y": y, "width": w, "height": h, "scale": 1.0 / view.scale});
                }
            }
        }
        cdp.call("Page.captureScreenshot", params, Some(session))
            .await
            .ok()
            .and_then(|shot| shot.get("data").and_then(|d| d.as_str()).map(str::to_string))
    }

    async fn take_frame(&self, cdp: &Cdp, session: &str) -> Result<Frame> {
        self.take_frame_with(cdp, session, true).await
    }

    async fn take_frame_with(&self, cdp: &Cdp, session: &str, capture: bool) -> Result<Frame> {
        let info = self
            .eval(
                cdp,
                session,
                "({url: location.href, title: document.title, loading: document.readyState !== 'complete', \
                  icon: (() => { const l = document.querySelector('link[rel~=\"icon\"], link[rel=\"shortcut icon\"], link[rel=\"apple-touch-icon\"]'); \
                  return l ? l.href : (location.protocol.startsWith('http') ? location.origin + '/favicon.ico' : ''); })()})",
            )
            .await
            .unwrap_or(Value::Null);
        let target = self.shared.target_of(session);
        // Remember the icon of the tab in front for the tab strip.
        if let (Some(icon), Some(target)) = (info.get("icon").and_then(|i| i.as_str()), target.as_ref()) {
            self.favicons.lock().unwrap_or_else(|e| e.into_inner()).insert(target.clone(), icon.to_string());
        }
        let image = if capture { self.capture(cdp, session).await } else { None };
        let (back, forward) = self.history(cdp, session).await;
        let (tabs, active_tab) = self.tab_infos(cdp).await;
        let view = self.view();
        let tracked = target.map(|t| self.shared.is_loading(&t)).unwrap_or(false);
        Ok(Frame {
            url: info.get("url").and_then(|u| u.as_str()).unwrap_or("").to_string(),
            title: info.get("title").and_then(|t| t.as_str()).unwrap_or("").to_string(),
            image,
            width: view.width,
            height: view.height,
            can_go_back: back,
            can_go_forward: forward,
            loading: tracked || info.get("loading").and_then(|l| l.as_bool()).unwrap_or(false),
            tabs,
            active_tab,
        })
    }

    async fn take_snapshot(&self, cdp: &Cdp, session: &str) -> Result<Snapshot> {
        let value = self.eval(cdp, session, SNAPSHOT_JS).await?;
        let text = value
            .as_str()
            .ok_or_else(|| Error::msg("the page did not return a snapshot"))?;
        let parsed: Value = serde_json::from_str(text)?;
        let elements = parsed
            .get("elements")
            .and_then(|e| e.as_array())
            .map(|list| {
                list.iter()
                    .map(|el| Element {
                        id: el.get("id").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                        tag: el.get("tag").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        kind: el.get("kind").and_then(|v| v.as_str()).map(str::to_string),
                        label: el.get("label").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        href: el.get("href").and_then(|v| v.as_str()).map(str::to_string),
                        placeholder: el.get("placeholder").and_then(|v| v.as_str()).map(str::to_string),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Snapshot {
            url: parsed.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            title: parsed.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            text: parsed.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            elements,
            scroll_y: parsed.get("scroll_y").and_then(|v| v.as_i64()).unwrap_or(0),
            scroll_height: parsed.get("scroll_height").and_then(|v| v.as_i64()).unwrap_or(0),
        })
    }

    /// Frame and snapshot after an action that changed the page. A popup the action opened
    /// becomes the active tab first.
    async fn finish(&self) -> Result<(Snapshot, Frame)> {
        self.settle().await;
        self.adopt_popups().await;
        let (cdp, session) = self.live().await?;
        let snapshot = self.take_snapshot(&cdp, &session).await?;
        let frame = self.take_frame(&cdp, &session).await?;
        self.sync_stream().await;
        Ok((snapshot, frame))
    }

    pub async fn open(&self, url: &str) -> Result<(Snapshot, Frame)> {
        let url = normalize_url(url)?;
        let (cdp, session) = self.live().await?;
        let mut events = cdp.events.subscribe();
        let result = cdp
            .call("Page.navigate", json!({"url": url}), Some(&session))
            .await?;
        if let Some(error) = result.get("errorText").and_then(|e| e.as_str()) {
            return Err(Error::msg(format!("could not open {url}: {error}")));
        }
        let wait = async {
            loop {
                match events.recv().await {
                    Ok(event) => {
                        if event.get("method").and_then(|m| m.as_str()) == Some("Page.loadEventFired")
                            && event.get("sessionId").and_then(|s| s.as_str()) == Some(session.as_str())
                        {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(20), wait).await;
        self.finish().await
    }

    pub async fn snapshot(&self) -> Result<(Snapshot, Frame)> {
        let (cdp, session) = self.live().await?;
        let snapshot = self.take_snapshot(&cdp, &session).await?;
        let frame = self.take_frame(&cdp, &session).await?;
        Ok((snapshot, frame))
    }

    pub async fn frame(&self) -> Result<Frame> {
        self.adopt_popups().await;
        let (cdp, session) = self.live().await?;
        let frame = self.take_frame(&cdp, &session).await?;
        self.sync_stream().await;
        Ok(frame)
    }

    /// Address, title, tabs, and history without a screenshot (the screencast carries pictures).
    pub async fn frame_meta(&self) -> Result<Option<Frame>> {
        if !self.is_running().await {
            return Ok(None);
        }
        self.adopt_popups().await;
        self.sync_stream().await;
        let (cdp, session) = self.live().await?;
        let frame = self.take_frame_with(&cdp, &session, false).await?;
        Ok(Some(frame))
    }

    /// What the panel shows after one of its own actions: no page snapshot, no waiting for
    /// the page to settle (load events follow on their own), and no screenshot while the
    /// screencast is delivering pictures.
    pub async fn panel_frame(&self) -> Result<Frame> {
        self.adopt_popups().await;
        self.sync_stream().await;
        let (cdp, session) = self.live().await?;
        // The panel shows a page only through its live picture, which starts as soon as it
        // sees one; a screenshot here would cost 100-500 ms at high pixel density.
        self.take_frame_with(&cdp, &session, false).await
    }

    /// The panel's address bar: start loading `url` and answer as soon as it is under way.
    pub async fn panel_open(&self, url: &str) -> Result<Frame> {
        let url = normalize_url(url)?;
        let (cdp, session) = self.live().await?;
        let result = cdp
            .call("Page.navigate", json!({"url": url}), Some(&session))
            .await?;
        if let Some(error) = result.get("errorText").and_then(|e| e.as_str()).filter(|e| !e.is_empty()) {
            return Err(Error::msg(format!("could not open {url}: {error}")));
        }
        self.panel_frame().await
    }

    pub async fn panel_new_tab(&self, url: Option<&str>) -> Result<Frame> {
        let target = url
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(normalize_url)
            .transpose()?;
        self.create_tab().await?;
        match target {
            Some(target) => self.panel_open(&target).await,
            None => self.panel_frame().await,
        }
    }

    pub async fn panel_switch_tab(&self, id: &str) -> Result<Frame> {
        self.activate_tab(id).await?;
        self.panel_frame().await
    }

    pub async fn panel_history(&self, step: i64) -> Result<Frame> {
        self.navigate_history(step).await?;
        self.panel_frame().await
    }

    pub async fn panel_reload(&self) -> Result<Frame> {
        let (cdp, session) = self.live().await?;
        cdp.call("Page.reload", json!({}), Some(&session)).await?;
        self.panel_frame().await
    }

    /// Stop loading the page in front.
    pub async fn panel_stop(&self) -> Result<Frame> {
        let (cdp, session) = self.live().await?;
        cdp.call("Page.stopLoading", json!({}), Some(&session)).await?;
        if let Some(target) = self.shared.target_of(&session) {
            self.shared.set_loading(&target, false);
            self.shared.notify("stop", &target, "");
        }
        self.panel_frame().await
    }

    async fn element_center(&self, cdp: &Cdp, session: &str, id: u32) -> Result<(f64, f64)> {
        let script = format!(
            "(() => {{ const el = document.querySelector('[data-serika-i=\"{id}\"]'); if (!el) return null; \
             el.scrollIntoView({{block: 'center', inline: 'center'}}); const r = el.getBoundingClientRect(); \
             return [r.left + r.width / 2, r.top + r.height / 2]; }})()"
        );
        let value = self.eval(cdp, session, &script).await?;
        let point = value
            .as_array()
            .and_then(|p| Some((p.first()?.as_f64()?, p.get(1)?.as_f64()?)))
            .ok_or_else(|| {
                Error::msg(format!(
                    "element {id} is not on the page. Call browser_snapshot to get fresh numbers."
                ))
            })?;
        Ok(point)
    }

    async fn mouse_click(&self, cdp: &Cdp, session: &str, x: f64, y: f64) -> Result<()> {
        for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
            cdp.call(
                "Input.dispatchMouseEvent",
                json!({"type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1}),
                Some(session),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn click(&self, id: u32) -> Result<(Snapshot, Frame)> {
        let (cdp, session) = self.live().await?;
        let (x, y) = self.element_center(&cdp, &session, id).await?;
        self.mouse_click(&cdp, &session, x, y).await?;
        self.finish().await
    }

    pub async fn click_at(&self, x: f64, y: f64) -> Result<Frame> {
        let (cdp, session) = self.live().await?;
        self.mouse_click(&cdp, &session, x, y).await?;
        self.settle().await;
        self.frame().await
    }

    pub async fn type_text(&self, id: Option<u32>, text: &str, submit: bool, clear: bool) -> Result<(Snapshot, Frame)> {
        let (cdp, session) = self.live().await?;
        if let Some(id) = id {
            let (x, y) = self.element_center(&cdp, &session, id).await?;
            self.mouse_click(&cdp, &session, x, y).await?;
            if clear {
                let _ = self
                    .eval(
                        &cdp,
                        &session,
                        "(() => { const el = document.activeElement; if (el && 'value' in el) { el.select(); } })()",
                    )
                    .await;
            }
        }
        cdp.call("Input.insertText", json!({"text": text}), Some(&session)).await?;
        if submit {
            self.press_key_raw(&cdp, &session, "enter").await?;
        }
        self.finish().await
    }

    async fn press_key_raw(&self, cdp: &Cdp, session: &str, name: &str) -> Result<()> {
        let spec = key_spec(name).ok_or_else(|| Error::msg(format!("unknown key \"{name}\"")))?;
        let mut down = json!({
            "type": if spec.text.is_some() { "keyDown" } else { "rawKeyDown" },
            "key": spec.key, "code": spec.code,
            "windowsVirtualKeyCode": spec.vk, "nativeVirtualKeyCode": spec.vk,
        });
        if let Some(text) = spec.text {
            down["text"] = json!(text);
        }
        cdp.call("Input.dispatchKeyEvent", down, Some(session)).await?;
        cdp.call(
            "Input.dispatchKeyEvent",
            json!({"type": "keyUp", "key": spec.key, "code": spec.code,
                   "windowsVirtualKeyCode": spec.vk, "nativeVirtualKeyCode": spec.vk}),
            Some(session),
        )
        .await?;
        Ok(())
    }

    pub async fn press(&self, name: &str) -> Result<(Snapshot, Frame)> {
        let (cdp, session) = self.live().await?;
        self.press_key_raw(&cdp, &session, name).await?;
        self.finish().await
    }

    /// Keyboard input from the browser panel when it has no live picture: a key name or
    /// literal text, then a screenshot.
    pub async fn input(&self, key: Option<&str>, text: Option<&str>) -> Result<Frame> {
        let (cdp, session) = self.live().await?;
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            cdp.call("Input.insertText", json!({"text": text}), Some(&session)).await?;
        }
        if let Some(key) = key.filter(|k| !k.is_empty()) {
            self.press_key_raw(&cdp, &session, key).await?;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        self.take_frame(&cdp, &session).await
    }

    pub async fn scroll(&self, delta_y: f64) -> Result<(Snapshot, Frame)> {
        let (cdp, session) = self.live().await?;
        let view = self.view();
        self.wheel_raw(&cdp, &session, view.width as f64 / 2.0, view.height as f64 / 2.0, delta_y)
            .await?;
        self.finish().await
    }

    async fn wheel_raw(&self, cdp: &Cdp, session: &str, x: f64, y: f64, delta_y: f64) -> Result<()> {
        cdp.call(
            "Input.dispatchMouseEvent",
            json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": 0, "deltaY": delta_y}),
            Some(session),
        )
        .await?;
        Ok(())
    }

    /// Scroll without waiting for a picture (the screencast shows the result).
    pub async fn scroll_by(&self, x: f64, y: f64, delta_y: f64) -> Result<()> {
        let (cdp, session) = self.live().await?;
        self.wheel_raw(&cdp, &session, x, y, delta_y).await
    }

    pub async fn wheel_at(&self, x: f64, y: f64, delta_y: f64) -> Result<Frame> {
        let (cdp, session) = self.live().await?;
        self.wheel_raw(&cdp, &session, x, y, delta_y).await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.take_frame(&cdp, &session).await
    }

    async fn navigate_history(&self, step: i64) -> Result<()> {
        let (cdp, session) = self.live().await?;
        let history = cdp
            .call("Page.getNavigationHistory", json!({}), Some(&session))
            .await?;
        let index = history.get("currentIndex").and_then(|i| i.as_i64()).unwrap_or(0) + step;
        let entry = history
            .get("entries")
            .and_then(|e| e.as_array())
            .and_then(|e| e.get(usize::try_from(index).ok()?))
            .and_then(|e| e.get("id").and_then(|id| id.as_i64()))
            .ok_or_else(|| Error::msg("there is no page in that direction"))?;
        cdp.call("Page.navigateToHistoryEntry", json!({"entryId": entry}), Some(&session))
            .await?;
        Ok(())
    }

    pub async fn back(&self) -> Result<(Snapshot, Frame)> {
        self.navigate_history(-1).await?;
        self.finish().await
    }

    pub async fn forward(&self) -> Result<(Snapshot, Frame)> {
        self.navigate_history(1).await?;
        self.finish().await
    }

    pub async fn reload(&self) -> Result<(Snapshot, Frame)> {
        let (cdp, session) = self.live().await?;
        cdp.call("Page.reload", json!({}), Some(&session)).await?;
        tokio::time::sleep(Duration::from_millis(900)).await;
        self.finish().await
    }
}

/// "HeadlessChrome/131" → "Chrome/131", "HeadlessEdg/131" → "Edg/131".
fn normal_user_agent(agent: &str) -> String {
    agent.replace("HeadlessChrome", "Chrome").replace("HeadlessEdg", "Edg").replace("Headless", "")
}

/// The first bytes of a launcher script (Ubuntu's chromium-browser runs the snap).
fn read_script_head(binary: &Path) -> String {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(binary) else { return String::new() };
    let mut head = Vec::new();
    let _ = file.take(4096).read_to_end(&mut head);
    if head.starts_with(b"#!") {
        String::from_utf8_lossy(&head).into_owned()
    } else {
        String::new()
    }
}

enum PortWait {
    Ready(String, String),
    Exited,
    TimedOut,
}

/// Wait for the browser to announce its DevTools endpoint (in the port file or on stderr),
/// or to exit early.
async fn wait_for_port(port_file: &Path, child: &mut Child, announced: &StdMutex<Option<(String, String)>>) -> PortWait {
    for _ in 0..240 {
        if let Some(found) = announced.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return PortWait::Ready(found.0, found.1);
        }
        if let Ok(text) = std::fs::read_to_string(port_file) {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                return PortWait::Ready(port.trim().to_string(), path.trim().to_string());
            }
        }
        if matches!(child.try_wait(), Ok(Some(_))) {
            // A launcher script (Snap, Flatpak) may hand over and exit: give the real
            // browser a moment to announce itself.
            tokio::time::sleep(Duration::from_millis(300)).await;
            if let Some(found) = announced.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return PortWait::Ready(found.0, found.1);
            }
            return PortWait::Exited;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    PortWait::TimedOut
}

/// Stop browsers that still use our profile after the app that started them is gone.
async fn kill_profile_orphans(profile: &Path, binary: &Path) {
    let marker = profile.display().to_string();
    #[cfg(windows)]
    {
        let mut names: Vec<String> = ["msedge.exe", "chrome.exe", "brave.exe", "vivaldi.exe"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        if let Some(name) = binary.file_name().and_then(|n| n.to_str()) {
            if !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                names.push(name.to_string());
            }
        }
        let filter = names
            .iter()
            .map(|n| format!("Name='{}'", n.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(" OR ");
        let script = format!(
            "Get-CimInstance Win32_Process -Filter \"{filter}\" | \
             Where-Object {{ $_.CommandLine -and $_.CommandLine.Contains('{}') }} | \
             ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}",
            marker.replace('\'', "''")
        );
        let mut command = Command::new("powershell");
        command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        command.creation_flags(0x08000000);
        let _ = tokio::time::timeout(Duration::from_secs(15), command.output()).await;
    }
    #[cfg(not(windows))]
    {
        let _ = binary;
        let rows = unix_processes().await;
        let pids = orphan_pids(&rows, &marker, std::process::id());
        if !pids.is_empty() {
            let mut command = Command::new("kill");
            command.arg("-9").args(pids.iter().map(|p| p.to_string()));
            let _ = tokio::time::timeout(Duration::from_secs(5), command.output()).await;
        }
    }
}

/// Every process with its command line: /proc on Linux, `ps` elsewhere.
#[cfg(not(windows))]
async fn unix_processes() -> Vec<(u32, String)> {
    let mut rows = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            if let Ok(raw) = std::fs::read(entry.path().join("cmdline")) {
                let line = String::from_utf8_lossy(&raw).replace('\0', " ");
                rows.push((pid, line.trim_end().to_string()));
            }
        }
    }
    if rows.is_empty() {
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            Command::new("ps").args(["-axww", "-o", "pid=,command="]).output(),
        )
        .await;
        if let Ok(Ok(output)) = output {
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let line = line.trim_start();
                if let Some((pid, cmd)) = line.split_once(' ') {
                    if let Ok(pid) = pid.parse::<u32>() {
                        rows.push((pid, cmd.trim().to_string()));
                    }
                }
            }
        }
    }
    rows
}

/// On Windows the browser lives in a job object that is closed when Serika exits, however it
/// exits, so a killed or crashed app never leaves a headless browser holding the profile.
#[cfg(windows)]
pub(crate) mod job {
    use std::sync::OnceLock;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimit {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        minimum_working_set: usize,
        maximum_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimit {
        basic: BasicLimit,
        io: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    extern "system" {
        fn CreateJobObjectW(attributes: *mut core::ffi::c_void, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: i32, info: *mut core::ffi::c_void, length: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
    }

    const EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const KILL_ON_JOB_CLOSE: u32 = 0x2000;

    fn handle() -> isize {
        static JOB: OnceLock<isize> = OnceLock::new();
        *JOB.get_or_init(|| {
            // SAFETY: creates an unnamed job object owned by this process and sets its limits.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
                if job != 0 {
                    let mut info = ExtendedLimit::default();
                    info.basic.limit_flags = KILL_ON_JOB_CLOSE;
                    SetInformationJobObject(
                        job,
                        EXTENDED_LIMIT_INFORMATION,
                        &mut info as *mut ExtendedLimit as *mut core::ffi::c_void,
                        std::mem::size_of::<ExtendedLimit>() as u32,
                    );
                }
                job
            }
        })
    }

    pub fn adopt(child: &tokio::process::Child) {
        let job = handle();
        if job == 0 {
            return;
        }
        if let Some(process) = child.raw_handle() {
            // SAFETY: the handle belongs to a child we just spawned and is still open.
            unsafe {
                AssignProcessToJobObject(job, process as isize);
            }
        }
    }
}

/// Where the headless browser keeps its profile (cookies survive between runs).
pub fn profile_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("browser-profile")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_hides_headless() {
        let ua = "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/141.0.0.0 Safari/537.36 HeadlessEdg/141.0.0.0";
        let out = normal_user_agent(ua);
        assert!(!out.contains("Headless"));
        assert!(out.contains("Chrome/141.0.0.0") && out.contains("Edg/141.0.0.0"));
    }

    #[test]
    fn addresses_become_urls_or_searches() {
        assert_eq!(normalize_url("https://serika.dev").unwrap(), "https://serika.dev");
        assert_eq!(normalize_url("serika.dev/docs").unwrap(), "https://serika.dev/docs");
        assert_eq!(
            normalize_url("rust lifetimes").unwrap(),
            "https://duckduckgo.com/?q=rust+lifetimes"
        );
        assert!(normalize_url("file:///etc/passwd").is_err());
        assert!(normalize_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn local_addresses_use_plain_http() {
        assert_eq!(normalize_url("localhost:3000").unwrap(), "http://localhost:3000");
        assert_eq!(normalize_url("localhost").unwrap(), "http://localhost");
        assert_eq!(normalize_url("localhost/admin?x=1").unwrap(), "http://localhost/admin?x=1");
        assert_eq!(normalize_url("127.0.0.1:8080/api").unwrap(), "http://127.0.0.1:8080/api");
        assert_eq!(normalize_url("app.localhost:5173").unwrap(), "http://app.localhost:5173");
        assert_eq!(normalize_url("[::1]:8000").unwrap(), "http://[::1]:8000");
        assert_eq!(normalize_url("192.168.1.20").unwrap(), "http://192.168.1.20");
        assert_eq!(normalize_url("devbox:8080").unwrap(), "http://devbox:8080");
        assert_eq!(normalize_url("example.com:8443/x").unwrap(), "https://example.com:8443/x");
    }

    #[test]
    fn odd_addresses() {
        assert_eq!(normalize_url("  https://a.io  ").unwrap(), "https://a.io");
        assert_eq!(normalize_url("about:blank").unwrap(), "about:blank");
        assert_eq!(normalize_url("github").unwrap(), "https://duckduckgo.com/?q=github");
        assert_eq!(normalize_url("c++ vs rust").unwrap(), "https://duckduckgo.com/?q=c%2B%2B+vs+rust");
        assert_eq!(normalize_url("v1.2").unwrap(), "https://duckduckgo.com/?q=v1.2");
        assert!(normalize_url("chrome://settings").is_err());
        assert!(normalize_url("data:text/html,hi").is_err());
        assert!(normalize_url("").is_err());
    }

    #[test]
    fn snapshot_text_lists_numbered_elements() {
        let snapshot = Snapshot {
            url: "https://example.com".into(),
            title: "Example".into(),
            text: "Hello".into(),
            elements: vec![Element {
                id: 1,
                tag: "a".into(),
                kind: None,
                label: "More".into(),
                href: Some("https://example.com/more".into()),
                placeholder: None,
            }],
            scroll_y: 0,
            scroll_height: 900,
        };
        let text = snapshot.to_model_text();
        assert!(text.contains("[1] a \"More\" -> https://example.com/more"));
        assert!(text.contains("Page text:\nHello"));
    }

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    fn has(list: &[PathBuf], tail: &str) -> bool {
        list.iter().any(|p| p.to_string_lossy().replace('\\', "/").ends_with(tail))
    }

    fn position(list: &[PathBuf], tail: &str) -> usize {
        list.iter()
            .position(|p| p.to_string_lossy().replace('\\', "/").ends_with(tail))
            .unwrap_or(usize::MAX)
    }

    #[test]
    fn windows_candidates_cover_per_user_and_channels() {
        let var = env(&[
            ("ProgramFiles(x86)", "C:/Program Files (x86)"),
            ("ProgramFiles", "C:/Program Files"),
            ("LOCALAPPDATA", "C:/Users/a/AppData/Local"),
        ]);
        let list = browser_candidates(Os::Windows, &var);
        assert!(has(&list, "Program Files (x86)/Microsoft/Edge/Application/msedge.exe"));
        assert!(has(&list, "AppData/Local/Google/Chrome/Application/chrome.exe"));
        assert!(has(&list, "AppData/Local/Google/Chrome SxS/Application/chrome.exe"));
        assert!(has(&list, "Google/Chrome Beta/Application/chrome.exe"));
        assert!(has(&list, "AppData/Local/Vivaldi/Application/vivaldi.exe"));
        assert!(has(&list, "BraveSoftware/Brave-Browser/Application/brave.exe"));
        // Edge stays first, so an existing profile keeps its browser; stable before Canary.
        assert_eq!(position(&list, "Microsoft/Edge/Application/msedge.exe"), 0);
        assert!(position(&list, "Google/Chrome/Application/chrome.exe") < position(&list, "Chrome SxS/Application/chrome.exe"));
        let unique: std::collections::HashSet<_> = list.iter().collect();
        assert_eq!(unique.len(), list.len());
    }

    #[test]
    fn mac_candidates_include_home_applications() {
        let var = env(&[("HOME", "/Users/a")]);
        let list = browser_candidates(Os::Mac, &var);
        assert!(has(&list, "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"));
        assert!(has(&list, "/Users/a/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"));
        assert!(has(&list, "Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary"));
        assert!(has(&list, "Brave Browser Beta.app/Contents/MacOS/Brave Browser Beta"));
        assert!(has(&list, "Vivaldi.app/Contents/MacOS/Vivaldi"));
        assert!(!list.iter().any(|p| p.to_string_lossy().contains(".exe")));
    }

    #[test]
    fn linux_candidates_include_snap_flatpak_and_path() {
        let var = env(&[("PATH", "/home/a/bin:/usr/bin"), ("HOME", "/home/a")]);
        let list = browser_candidates(Os::Linux, &var);
        assert!(has(&list, "/home/a/bin/google-chrome"));
        assert!(has(&list, "/usr/bin/brave-browser-stable"));
        assert!(has(&list, "/usr/bin/vivaldi-stable"));
        assert!(has(&list, "/usr/bin/ungoogled-chromium"));
        assert!(has(&list, "/snap/bin/chromium"));
        assert!(has(&list, "/var/lib/flatpak/exports/bin/com.google.Chrome"));
        assert!(has(&list, "/home/a/.local/share/flatpak/exports/bin/org.chromium.Chromium"));
        // PATH order wins: the user's own bin comes before /usr/bin.
        assert!(position(&list, "/home/a/bin/google-chrome") < position(&list, "/usr/bin/google-chrome"));
    }

    #[test]
    fn app_bundles_resolve_to_their_program() {
        let inner = app_bundle_binary(Path::new("/Applications/Google Chrome.app")).unwrap();
        assert!(inner.to_string_lossy().replace('\\', "/").ends_with("Google Chrome.app/Contents/MacOS/Google Chrome"));
        assert!(app_bundle_binary(Path::new("/usr/bin/chromium")).is_none());
    }

    #[test]
    fn browser_names_read_well() {
        assert_eq!(browser_name(Path::new("C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe")), "Microsoft Edge");
        assert_eq!(browser_name(Path::new("C:/Users/a/AppData/Local/Google/Chrome SxS/Application/chrome.exe")), "Google Chrome Canary");
        assert_eq!(browser_name(Path::new("/Applications/Google Chrome Beta.app/Contents/MacOS/Google Chrome Beta")), "Google Chrome Beta");
        assert_eq!(browser_name(Path::new("/snap/bin/chromium")), "Chromium (Snap)");
        assert_eq!(browser_name(Path::new("/var/lib/flatpak/exports/bin/com.brave.Browser")), "Brave (Flatpak)");
        assert_eq!(browser_name(Path::new("/usr/bin/google-chrome-unstable")), "Google Chrome Dev");
        assert_eq!(browser_name(Path::new("/usr/bin/vivaldi-stable")), "Vivaldi");
    }

    #[test]
    fn devtools_address_from_stderr() {
        assert_eq!(
            parse_devtools_line("DevTools listening on ws://127.0.0.1:53417/devtools/browser/9f1c-aa"),
            Some(("53417".into(), "/devtools/browser/9f1c-aa".into()))
        );
        assert_eq!(parse_devtools_line("[1214/0915:ERROR:gpu_init.cc] something"), None);
        assert_eq!(parse_devtools_line("ws://[::1]:9222/devtools/browser/x"), Some(("9222".into(), "/devtools/browser/x".into())));
    }

    #[test]
    fn launch_flags_per_platform() {
        let plain = launch_args(Os::Linux, LaunchEnv::default());
        assert!(plain.contains(&"--headless=new".to_string()));
        assert!(plain.contains(&"--password-store=basic".to_string()));
        assert!(!plain.contains(&"--no-sandbox".to_string()));
        assert!(!plain.contains(&"--disable-dev-shm-usage".to_string()));
        let docker = launch_args(Os::Linux, LaunchEnv { root: true, container: true, small_shm: true });
        assert!(docker.contains(&"--no-sandbox".to_string()));
        assert!(docker.contains(&"--disable-dev-shm-usage".to_string()));
        let mac = launch_args(Os::Mac, LaunchEnv::default());
        assert!(mac.contains(&"--use-mock-keychain".to_string()));
        assert!(!mac.contains(&"--no-sandbox".to_string()));
        let win = launch_args(Os::Windows, LaunchEnv { root: true, container: true, small_shm: true });
        assert!(!win.contains(&"--no-sandbox".to_string()));
    }

    #[test]
    fn shm_size_from_mounts() {
        assert!(shm_too_small("shm /dev/shm tmpfs rw,nosuid,nodev,noexec,relatime,size=65536k 0 0\n"));
        assert!(!shm_too_small("tmpfs /dev/shm tmpfs rw,nosuid,nodev,inode64 0 0\n"));
        assert!(!shm_too_small("tmpfs /dev/shm tmpfs rw,size=2g 0 0\n"));
        assert!(shm_too_small("proc /proc proc rw 0 0\n"));
    }

    #[test]
    fn sandboxed_browsers_get_their_own_profile() {
        let home = Path::new("/home/a");
        let snap = sandboxed_profile_dir(Path::new("/snap/bin/chromium"), home, "").unwrap();
        assert!(snap.to_string_lossy().replace('\\', "/").ends_with("/home/a/snap/chromium/common/serika-browser-profile"));
        let flat = sandboxed_profile_dir(Path::new("/var/lib/flatpak/exports/bin/com.google.Chrome"), home, "").unwrap();
        assert!(flat.to_string_lossy().replace('\\', "/").ends_with("/home/a/.var/app/com.google.Chrome/data/serika-browser-profile"));
        let wrapper = sandboxed_profile_dir(Path::new("/usr/bin/chromium-browser"), home, "#!/bin/sh\nexec /snap/bin/chromium \"$@\"\n").unwrap();
        assert!(wrapper.to_string_lossy().replace('\\', "/").ends_with("/home/a/snap/chromium/common/serika-browser-profile"));
        assert!(sandboxed_profile_dir(Path::new("/usr/bin/google-chrome"), home, "").is_none());
    }

    #[test]
    fn orphans_match_the_exact_profile() {
        let rows = vec![
            (10, "/opt/google/chrome/chrome --headless=new --user-data-dir=/home/a/.local/share/serika/browser-profile about:blank".to_string()),
            (11, "/opt/google/chrome/chrome --user-data-dir=/home/a/.local/share/serika/browser-profile2".to_string()),
            (12, "/usr/bin/chromium --user-data-dir=/home/a/.local/share/serika/browser-profile".to_string()),
            (13, "vim notes.txt".to_string()),
        ];
        assert_eq!(orphan_pids(&rows, "/home/a/.local/share/serika/browser-profile", 12), vec![10]);
    }

    #[test]
    fn view_is_clamped_and_sharp() {
        let v = view_metrics(800, 600, 2.0);
        assert_eq!((v.width, v.height, v.scale), (800, 600, 2.0));
        assert_eq!(v.device_size(), (1600, 1200));
        let fractional = view_metrics(1001, 700, 1.25);
        assert_eq!(fractional.device_size(), (1252, 875));
        // Tiny panes and absurd scales are clamped; the picture never exceeds 5K.
        let small = view_metrics(10, 10, f64::NAN);
        assert_eq!((small.width, small.height, small.scale), (320, 240, 1.0));
        let huge = view_metrics(3840, 2160, 3.0);
        let (w, h) = huge.device_size();
        assert!(w <= 5120 && h <= 3200, "{w}x{h}");
        assert!(view_metrics(1000, 700, 2.0).screencast_quality() < view_metrics(1000, 700, 1.0).screencast_quality());
    }

    #[test]
    fn launch_density_follows_the_densest_screen() {
        assert_eq!(launch_device_scale(1.0, 1.0), 1.0);
        assert_eq!(launch_device_scale(1.0, 2.0), 2.0);
        assert_eq!(launch_device_scale(1.5, 1.25), 1.5);
        assert_eq!(launch_device_scale(0.5, f64::NAN), 1.0);
        assert_eq!(launch_device_scale(6.0, 1.0), 3.0);
        assert_eq!(launch_device_scale(1.333_333, 1.0), 1.33);
    }

    fn mv(x: f64, buttons: u32) -> Input {
        Input::Mouse { kind: "move".into(), x, y: 5.0, button: "none".into(), buttons, clicks: 0, modifiers: 0 }
    }

    #[test]
    fn input_coalescing_keeps_clicks_and_keys() {
        let down = Input::Mouse { kind: "down".into(), x: 9.0, y: 5.0, button: "left".into(), buttons: 1, clicks: 1, modifiers: 0 };
        let key = Input::Key { key: String::new(), text: "a".into(), modifiers: 0 };
        let batch = vec![
            mv(1.0, 0),
            mv(2.0, 0),
            mv(3.0, 0),
            down.clone(),
            mv(4.0, 1),
            mv(5.0, 1),
            key.clone(),
            Input::Wheel { x: 1.0, y: 1.0, dx: 0.0, dy: 40.0, modifiers: 0 },
            Input::Wheel { x: 2.0, y: 2.0, dx: 0.0, dy: 60.0, modifiers: 0 },
            Input::Wheel { x: 2.0, y: 2.0, dx: 0.0, dy: 10.0, modifiers: 2 },
        ];
        let out = coalesce_input(batch);
        assert_eq!(
            out,
            vec![
                mv(3.0, 0),
                down,
                mv(5.0, 1),
                key,
                Input::Wheel { x: 2.0, y: 2.0, dx: 0.0, dy: 100.0, modifiers: 0 },
                Input::Wheel { x: 2.0, y: 2.0, dx: 0.0, dy: 10.0, modifiers: 2 },
            ]
        );
        // A move with a different button held is not merged into the one before.
        assert_eq!(coalesce_input(vec![mv(1.0, 0), mv(2.0, 1)]).len(), 2);
    }

    #[test]
    fn keys_become_devtools_events() {
        let typed = key_steps("", "a", 0);
        assert_eq!(typed.len(), 2);
        let KeyStep::Event(down) = &typed[0] else { panic!() };
        assert_eq!(down["type"], "keyDown");
        assert_eq!(down["text"], "a");
        assert_eq!(down["code"], "KeyA");
        assert_eq!(down["windowsVirtualKeyCode"], 65);
        let enter = key_steps("enter", "", 0);
        let KeyStep::Event(down) = &enter[0] else { panic!() };
        assert_eq!((down["type"].as_str(), down["text"].as_str()), (Some("keyDown"), Some("\r")));
        // With Ctrl, Enter types nothing; Shift+Tab keeps its modifier.
        let ctrl_enter = key_steps("enter", "", 2);
        let KeyStep::Event(down) = &ctrl_enter[0] else { panic!() };
        assert_eq!(down["type"], "rawKeyDown");
        assert!(down.get("text").is_none());
        let shift_tab = key_steps("tab", "", 8);
        let KeyStep::Event(down) = &shift_tab[0] else { panic!() };
        assert_eq!(down["modifiers"], 8);
        // Ctrl+Z reaches the page as a key, not as text.
        let undo = key_steps("z", "", 2);
        let KeyStep::Event(down) = &undo[0] else { panic!() };
        assert_eq!((down["type"].as_str(), down["key"].as_str(), down["windowsVirtualKeyCode"].as_u64()), (Some("rawKeyDown"), Some("z"), Some(90)));
        // A paste or composed text goes in whole.
        assert_eq!(key_steps("", "日本語", 0), vec![KeyStep::Insert("日本語".into())]);
        assert!(key_steps("", "", 0).is_empty());
        // macOS: Command shortcuts name their editing command; Ctrl ones do not.
        assert_eq!(mac_editing_command("z", 4), Some("undo"));
        assert_eq!(mac_editing_command("z", 4 | 8), Some("redo"));
        assert_eq!(mac_editing_command("a", 4), Some("selectAll"));
        assert_eq!(mac_editing_command("z", 2), None);
        assert_eq!(mac_editing_command("q", 4), None);
    }

    /// Width and height of a base64 JPEG.
    fn jpeg_size(data: &str) -> (u32, u32) {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
        let mut i = 2;
        while i + 9 < bytes.len() {
            let marker = bytes[i + 1];
            let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if (0xC0..=0xC2).contains(&marker) {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                return (w, h);
            }
            i += 2 + len;
        }
        (0, 0)
    }

    /// Drives a real browser through the agent's tools and the panel's paths. Needs Chrome,
    /// Edge or another Chromium browser: `cargo test -p serika-runtime browser -- --ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn live_browser_round_trip() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if find_browser(None).is_none() {
            eprintln!("no browser installed; skipping");
            return;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { break };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).to_string();
                    let body = if request.starts_with("GET /two") {
                        "<!doctype html><title>Two</title><h1>Second page</h1>".to_string()
                    } else {
                        "<!doctype html><title>Live test</title><style>body{margin:0}</style>\
                         <button id=b onclick=\"document.title='clicked'\" style='width:300px;height:80px'>Press me</button>\
                         <input id=f placeholder='Name' style='display:block;width:300px;height:30px'>\
                         <a href='/two' target=_blank>Open two</a><div style='height:4000px;background:linear-gradient(#fff,#36f)'></div>"
                            .to_string()
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let host = BrowserHost::new(dir.path().join("profile"), None);
        assert!(host.resize(800, 600, 2.0).await.unwrap().is_none(), "nothing to resize before the browser runs");
        let url = format!("127.0.0.1:{port}/");

        // Agent: open, read, click, type, scroll, popups, tabs, back.
        let (snapshot, frame) = host.open(&url).await.unwrap();
        assert_eq!(snapshot.title, "Live test");
        assert!(snapshot.elements.iter().any(|e| e.label == "Press me"));
        let image = frame.image.clone().expect("agent frames carry a screenshot");
        assert_eq!(jpeg_size(&image), (800, 600), "the model's screenshot stays at CSS size on a 2x screen");
        let button = snapshot.elements.iter().find(|e| e.label == "Press me").unwrap().id;
        let (snapshot, _) = host.click(button).await.unwrap();
        assert_eq!(snapshot.title, "clicked");
        let field = snapshot.elements.iter().find(|e| e.tag == "input").unwrap().id;
        let (_, _) = host.type_text(Some(field), "hello", false, true).await.unwrap();
        let (snapshot, _) = host.scroll(900.0).await.unwrap();
        assert!(snapshot.scroll_y > 0);
        // Scrolled: the agent's screenshot still shows the visible part, at CSS size.
        let (_, frame) = host.snapshot().await.unwrap();
        assert_eq!(jpeg_size(frame.image.as_deref().unwrap()), (800, 600));

        // Panel: the live picture is rendered at device pixels.
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let sink: ScreenSink = Arc::new(move |data: String, _, _| {
            let _ = tx.send(data);
        });
        host.set_stream(Some(sink)).await;
        let _ = host.scroll(-900.0).await.unwrap();
        let frame_data = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        let size = jpeg_size(&frame_data);
        eprintln!("screencast frame {size:?}");
        assert_eq!(size, (1600, 1200), "the panel's picture matches the screen's pixels");

        // Panel input, in order: type into the field through the queue.
        let (snapshot, _) = host.snapshot().await.unwrap();
        let field = snapshot.elements.iter().find(|e| e.tag == "input").unwrap().id;
        let (x, y) = host.element_center(&host.live().await.unwrap().0, &host.live().await.unwrap().1, field).await.unwrap();
        for kind in ["down", "up"] {
            host.send_input(Input::Mouse { kind: kind.into(), x, y, button: "left".into(), buttons: (kind == "down") as u32, clicks: 1, modifiers: 0 });
        }
        host.send_input(Input::Key { key: "a".into(), text: String::new(), modifiers: 2 });
        for c in "the quick brown fox".chars() {
            host.send_input(Input::Key { key: String::new(), text: c.to_string(), modifiers: 0 });
        }
        tokio::time::sleep(Duration::from_millis(600)).await;
        let (cdp, session) = host.live().await.unwrap();
        let value = host.eval(&cdp, &session, "document.getElementById('f').value").await.unwrap();
        assert_eq!(value.as_str(), Some("the quick brown fox"));

        // A link with target=_blank becomes a tab; switching and closing tabs works.
        let (snapshot, _) = host.snapshot().await.unwrap();
        let link = snapshot.elements.iter().find(|e| e.tag == "a").unwrap().id;
        let (snapshot, frame) = host.click(link).await.unwrap();
        assert_eq!(snapshot.title, "Two");
        assert_eq!(frame.tabs.len(), 2);
        let first = frame.tabs[0].id.clone();
        let frame = host.panel_switch_tab(&first).await.unwrap();
        assert!(frame.image.is_none(), "panel answers carry no screenshot: the live picture shows the page");
        assert!(frame.tabs[0].active);
        let frame = host.panel_open(&format!("http://127.0.0.1:{port}/two")).await.unwrap();
        assert!(frame.url.ends_with("/two"));
        let frame = host.panel_history(-1).await.unwrap();
        assert!(frame.tabs.len() == 2);
        let second = frame.tabs[1].id.clone();
        let frame = host.close_tab(&second).await.unwrap().unwrap();
        assert_eq!(frame.tabs.len(), 1);
        host.shutdown().await;
    }

    /// Panel clicks land where they were aimed at every pixel density.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn live_click_lands_where_aimed() {
        if find_browser(None).is_none() {
            return;
        }
        let page = "data:text/html,<body style='margin:0;height:2000px' \
                    onmousedown=\"document.title=event.clientX+','+event.clientY+','+devicePixelRatio\"></body>";
        for (view_scale, hint) in [(1.0, 1.0), (1.0, 1.5), (1.5, 1.5), (2.0, 2.0), (1.25, 1.0)] {
            let dir = tempfile::tempdir().unwrap();
            let host = BrowserHost::new(dir.path().join("profile"), None);
            host.set_scale_hint(hint);
            let _ = host.resize(900, 700, view_scale).await;
            let (cdp, session) = host.live().await.unwrap();
            cdp.call("Page.navigate", json!({"url": page}), Some(&session)).await.unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
            // As the panel does once it is shown: the size again (now with the browser running).
            let _ = host.resize(901, 700, view_scale).await;
            let (tx, _rx) = mpsc::unbounded_channel::<String>();
            host.set_stream(Some(Arc::new(move |d: String, _, _| { let _ = tx.send(d); }))).await;
            for kind in ["move", "down", "up"] {
                host.send_input(Input::Mouse { kind: kind.into(), x: 200.0, y: 150.0, button: if kind == "move" { "none".into() } else { "left".into() },
                    buttons: (kind == "down") as u32, clicks: 1, modifiers: 0 });
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
            let (cdp, session) = host.live().await.unwrap();
            let title = host.eval(&cdp, &session, "document.title").await.unwrap();
            eprintln!("view {view_scale} hint {hint}: page saw {title}");
            host.shutdown().await;
            assert!(title.as_str().unwrap_or("").starts_with("200,150"), "view {view_scale} hint {hint}: {title}");
        }
    }

    #[test]
    fn load_progress_moves_forward() {
        let order = ["start", "commit", "dom", "load", "stop"];
        let values: Vec<f64> = order.iter().map(|k| load_progress(k).unwrap()).collect();
        assert!(values.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(load_progress("stop"), Some(1.0));
        assert_eq!(load_progress("info"), None);
    }
}
