//! Folders to open as projects: git repositories on this machine that are not projects yet,
//! a new empty folder, or a fresh clone of a repository.
//!
//! The scan only reads directory listings and `.git/HEAD` (no git processes), stops a few
//! levels down, skips build and dependency folders, and has a time budget, so it is cheap
//! enough to run every time the project picker opens. Results are cached for a few minutes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use crate::error::{Error, Result};

/// A git repository found on disk.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Repo {
    pub path: String,
    pub name: String,
    /// The checked-out branch, or a short commit id when the head is detached.
    pub branch: Option<String>,
    /// When the repository was last touched (its index or HEAD), in seconds since the epoch.
    pub modified: i64,
}

/// How far below each root to look, and when to give up.
#[derive(Debug, Clone, Copy)]
pub struct ScanLimits {
    pub max_depth: usize,
    pub max_dirs: usize,
    pub max_repos: usize,
    pub budget: Duration,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self { max_depth: 3, max_dirs: 25_000, max_repos: 200, budget: Duration::from_millis(2500) }
    }
}

/// Folders that never hold a project of their own (dependencies, build output, tool caches).
const SKIP: &[&str] = &[
    "node_modules", "target", "dist", "build", "out", "bin", "obj", "vendor", "venv", "env",
    "__pycache__", "site-packages", "bower_components", "Pods", "DerivedData", "Library",
    "AppData", "Application Data", "Temp", "tmp", "cache", "Caches", "packages",
    "$RECYCLE.BIN", "System Volume Information", "Windows", "Program Files", "Program Files (x86)",
];

fn skipped(name: &str) -> bool {
    name.starts_with('.') || SKIP.iter().any(|s| s.eq_ignore_ascii_case(name))
}

/// The user's home folder.
pub fn home() -> Option<PathBuf> {
    dirs::home_dir()
}

/// The places people usually keep code, below `home`, that exist on this machine.
pub fn default_roots(home: &Path) -> Vec<PathBuf> {
    let candidates = [
        "Documents/GitHub", "Documents/Github", "Documents/git", "Documents/Projects", "Documents/Code",
        "source/repos", "source", "Projects", "projects", "Code", "code", "dev", "Dev", "src",
        "repos", "Repos", "git", "workspace", "Developer", "GitHub", "Github",
    ];
    let mut out = Vec::new();
    for rel in candidates {
        let path = home.join(rel);
        if path.is_dir() {
            out.push(path);
        }
    }
    dedupe_paths(out)
}

/// The folders that hold the projects you already have, so their siblings are found too.
/// The home folder and drive roots are left out: they are far too wide to walk.
pub fn parents_of(projects: &[PathBuf], home: Option<&Path>) -> Vec<PathBuf> {
    let home_key = home.map(key_of);
    let mut out = Vec::new();
    for project in projects {
        if is_network(project) {
            continue;
        }
        let Some(parent) = project.parent() else { continue };
        if parent.parent().is_none() || Some(key_of(parent)) == home_key {
            continue;
        }
        if parent.is_dir() {
            out.push(parent.to_path_buf());
        }
    }
    dedupe_paths(out)
}

fn is_network(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.starts_with("\\\\") || text.starts_with("//")
}

/// One comparison key per folder: separators unified, no trailing slash, and case folded on
/// Windows and macOS where the file system ignores case.
pub fn key_of(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text).trim_end_matches('/').to_string();
    if cfg!(any(windows, target_os = "macos")) {
        text.to_lowercase()
    } else {
        text
    }
}

fn dedupe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for path in paths {
        // Two spellings of one folder (Documents/GitHub and Documents/Github on Windows) are one root.
        let real = dunce::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.insert(key_of(&real)) {
            out.push(real);
        }
    }
    out
}

/// The `.git` folder of a repository: `.git` itself, or the folder a `.git` file points to
/// (worktrees and submodules).
fn git_dir(repo: &Path) -> Option<PathBuf> {
    let dot = repo.join(".git");
    let meta = std::fs::metadata(&dot).ok()?;
    if meta.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let target = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?.trim();
    let target = PathBuf::from(target);
    Some(if target.is_absolute() { target } else { repo.join(target) })
}

/// The branch checked out in `repo`, read from `HEAD` without running git.
pub fn head_branch(repo: &Path) -> Option<String> {
    let head = std::fs::read_to_string(git_dir(repo)?.join("HEAD")).ok()?;
    parse_head(&head)
}

fn parse_head(head: &str) -> Option<String> {
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        return Some(reference.strip_prefix("refs/heads/").unwrap_or(reference).to_string());
    }
    // A detached head is a commit id.
    (head.len() >= 7 && head.chars().all(|c| c.is_ascii_hexdigit())).then(|| head[..7].to_string())
}

fn seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn last_touched(repo: &Path) -> i64 {
    let Some(dir) = git_dir(repo) else { return 0 };
    ["index", "HEAD", "FETCH_HEAD"]
        .iter()
        .filter_map(|name| std::fs::metadata(dir.join(name)).and_then(|m| m.modified()).ok())
        .map(seconds)
        .max()
        .unwrap_or(0)
}

fn repo_at(path: &Path) -> Repo {
    Repo {
        path: path.to_string_lossy().into_owned(),
        name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        branch: head_branch(path),
        modified: last_touched(path),
    }
}

/// Walk `roots` for git repositories, most recently touched first. A repository's own
/// sub-folders are not searched (no submodules or vendored checkouts).
pub fn scan(roots: &[PathBuf], limits: ScanLimits) -> Vec<Repo> {
    let deadline = Instant::now() + limits.budget;
    let visited = std::sync::atomic::AtomicUsize::new(0);
    let found: Mutex<Vec<Repo>> = Mutex::new(Vec::new());
    // One thread per root: a slow disk or a huge folder holds up only its own part.
    std::thread::scope(|scope| {
        for root in roots {
            let (visited, found) = (&visited, &found);
            scope.spawn(move || {
                let mut stack = vec![(root.clone(), 0usize)];
                while let Some((dir, depth)) = stack.pop() {
                    if Instant::now() > deadline
                        || visited.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > limits.max_dirs
                        || found.lock().map(|f| f.len()).unwrap_or(0) >= limits.max_repos
                    {
                        break;
                    }
                    if depth > 0 && dir.join(".git").exists() {
                        if let Ok(mut list) = found.lock() {
                            list.push(repo_at(&dir));
                        }
                        continue;
                    }
                    if depth >= limits.max_depth {
                        continue;
                    }
                    let Ok(entries) = std::fs::read_dir(&dir) else { continue };
                    for entry in entries.flatten() {
                        let Ok(kind) = entry.file_type() else { continue };
                        // Links and junctions can loop back on themselves.
                        if !kind.is_dir() || kind.is_symlink() {
                            continue;
                        }
                        let name = entry.file_name();
                        if skipped(&name.to_string_lossy()) {
                            continue;
                        }
                        stack.push((entry.path(), depth + 1));
                    }
                }
            });
        }
    });
    let mut repos = found.into_inner().unwrap_or_default();
    let mut seen = HashSet::new();
    repos.retain(|r| seen.insert(key_of(Path::new(&r.path))));
    repos.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    repos
}

struct Cached {
    at: Instant,
    roots: Vec<String>,
    repos: Vec<Repo>,
}

static CACHE: Mutex<Option<Cached>> = Mutex::new(None);
const CACHE_FOR: Duration = Duration::from_secs(300);

/// Git repositories under `roots` that are not in `known`, from the cache when it is fresh.
/// `refresh` scans again regardless.
pub fn suggest(roots: &[PathBuf], known: &[PathBuf], refresh: bool, limits: ScanLimits) -> Vec<Repo> {
    let root_keys: Vec<String> = roots.iter().map(|r| key_of(r)).collect();
    let cached = {
        let guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|c| !refresh && c.at.elapsed() < CACHE_FOR && c.roots == root_keys)
            .map(|c| c.repos.clone())
    };
    let repos = match cached {
        Some(repos) => repos,
        None => {
            let repos = scan(roots, limits);
            *CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(Cached { at: Instant::now(), roots: root_keys, repos: repos.clone() });
            repos
        }
    };
    let known: HashSet<String> = known.iter().map(|p| key_of(p)).collect();
    repos.into_iter().filter(|r| !known.contains(&key_of(Path::new(&r.path)))).collect()
}

/// Forget the cached scan (after a clone or a new folder, so it shows up as a project instead).
pub fn invalidate() {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Check a folder name typed by hand. Returns it trimmed.
pub fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::msg("Give the folder a name."));
    }
    if name == "." || name == ".." {
        return Err(Error::msg("That name is not allowed."));
    }
    if let Some(bad) = name.chars().find(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()) {
        return Err(Error::msg(format!("A folder name cannot contain {bad:?}.")));
    }
    if name.ends_with('.') {
        return Err(Error::msg("A folder name cannot end with a dot."));
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        return Err(Error::msg(format!("{name} is a reserved name on Windows.")));
    }
    Ok(name.to_string())
}

fn git_command() -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    cmd
}

fn git_missing(err: &std::io::Error) -> Error {
    if err.kind() == std::io::ErrorKind::NotFound {
        Error::msg("Git is not installed, or it is not on PATH. Install it from git-scm.com and try again.")
    } else {
        Error::msg(format!("could not run git: {err}"))
    }
}

/// Make `parent/name`, optionally as a new git repository. The folder must not exist yet.
pub async fn create_folder(parent: &Path, name: &str, git_init: bool) -> Result<PathBuf> {
    let name = check_name(name)?;
    if !parent.is_dir() {
        return Err(Error::msg(format!("{} is not a folder.", parent.display())));
    }
    let path = parent.join(&name);
    if path.exists() {
        return Err(Error::msg(format!("{} already exists.", path.display())));
    }
    std::fs::create_dir(&path)?;
    if git_init {
        let output = git_command().arg("init").current_dir(&path).output().await.map_err(|err| git_missing(&err))?;
        if !output.status.success() {
            return Err(Error::msg(String::from_utf8_lossy(&output.stderr).trim().to_string()));
        }
    }
    invalidate();
    Ok(path)
}

/// The folder name a clone of `url` gets: the last part of the address without `.git`.
pub fn repo_name(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let last = trimmed.rsplit(['/', ':', '\\']).next()?.trim();
    (!last.is_empty() && check_name(last).is_ok()).then(|| last.to_string())
}

/// What to hand git for an address typed by hand. `owner/repo` means GitHub.
pub fn normalize_url(url: &str) -> Result<String> {
    let url = url.trim();
    if url.is_empty() {
        return Err(Error::msg("Paste the address of the repository."));
    }
    if url.starts_with('-') || url.chars().any(char::is_whitespace) {
        return Err(Error::msg("That does not look like a repository address."));
    }
    let schemes = ["https://", "http://", "ssh://", "git://", "file://"];
    if schemes.iter().any(|s| url.to_ascii_lowercase().starts_with(s)) {
        return Ok(url.to_string());
    }
    // scp-like: git@github.com:owner/repo.git
    if let Some((user_host, path)) = url.split_once(':') {
        if user_host.contains('@') && !path.is_empty() && !user_host.contains('/') {
            return Ok(url.to_string());
        }
    }
    let parts: Vec<&str> = url.split('/').collect();
    if parts.len() == 2 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))) {
        let repo = parts[1].strip_suffix(".git").unwrap_or(parts[1]);
        return Ok(format!("https://github.com/{}/{}.git", parts[0], repo));
    }
    // A host without a scheme: github.com/owner/repo
    if parts.len() >= 3 && parts[0].contains('.') {
        return Ok(format!("https://{url}"));
    }
    Err(Error::msg("That does not look like a repository address."))
}

/// Progress of a clone, from git's `--progress` lines.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CloneProgress {
    /// "Receiving objects", "Resolving deltas", …
    pub phase: String,
    /// Percent of the current phase, when git says.
    pub percent: Option<u32>,
    /// The whole clone, 0 to 1, as well as it can be told.
    pub overall: f64,
    /// The line as git wrote it.
    pub line: String,
}

/// Read one line of `git clone --progress` output.
pub fn parse_progress(line: &str) -> Option<CloneProgress> {
    let line = line.trim();
    let body = line.strip_prefix("remote:").map(str::trim).unwrap_or(line);
    let (phase, rest) = body.split_once(':')?;
    let phase = phase.trim();
    if phase.is_empty() || phase.len() > 40 {
        return None;
    }
    let percent = rest
        .split_whitespace()
        .find_map(|word| word.strip_suffix('%'))
        .and_then(|n| n.trim().parse::<u32>().ok())
        .map(|n| n.min(100));
    // Weights of the phases in a typical clone.
    let (start, span) = match phase {
        "Enumerating objects" => (0.0, 0.02),
        "Counting objects" => (0.02, 0.04),
        "Compressing objects" => (0.06, 0.06),
        "Receiving objects" => (0.12, 0.68),
        "Resolving deltas" => (0.80, 0.12),
        "Updating files" | "Checking out files" => (0.92, 0.08),
        _ => return Some(CloneProgress { phase: phase.to_string(), percent, overall: 0.0, line: line.to_string() }),
    };
    let overall = start + span * percent.unwrap_or(0) as f64 / 100.0;
    Some(CloneProgress { phase: phase.to_string(), percent, overall, line: line.to_string() })
}

/// `git clone url parent/name`, reporting progress as it goes. On failure or cancel the
/// half-made folder is removed.
pub async fn clone(
    url: &str,
    parent: &Path,
    name: Option<&str>,
    cancel: CancellationToken,
    on_progress: impl Fn(CloneProgress) + Send,
) -> Result<PathBuf> {
    let url = normalize_url(url)?;
    let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => check_name(name)?,
        None => repo_name(&url).ok_or_else(|| Error::msg("Give the folder a name."))?,
    };
    if !parent.is_dir() {
        return Err(Error::msg(format!("{} is not a folder.", parent.display())));
    }
    let dest = parent.join(&name);
    if dest.exists() && std::fs::read_dir(&dest).map(|mut d| d.next().is_some()).unwrap_or(true) {
        return Err(Error::msg(format!("{} already exists and is not empty.", dest.display())));
    }
    let made_here = !dest.exists();
    let mut child = git_command()
        .args(["clone", "--progress", "--", &url])
        .arg(&dest)
        .current_dir(parent)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| git_missing(&err))?;
    let mut stderr = child.stderr.take().ok_or_else(|| Error::msg("could not read git's output"))?;
    let mut tail: Vec<String> = Vec::new();
    let mut pending = Vec::new();
    let mut buf = [0u8; 4096];
    let mut last_sent = Instant::now() - Duration::from_secs(1);
    let mut last_phase = String::new();
    let result: Result<()> = loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                break Err(Error::Cancelled);
            }
            read = stderr.read(&mut buf) => {
                let n = match read { Ok(n) => n, Err(err) => break Err(err.into()) };
                if n == 0 {
                    let status = child.wait().await?;
                    if status.success() {
                        break Ok(());
                    }
                    let message = tail.iter().rev().take(4).rev().cloned().collect::<Vec<_>>().join("\n");
                    break Err(Error::msg(if message.is_empty() { "git clone failed".to_string() } else { message }));
                }
                pending.extend_from_slice(&buf[..n]);
                // git rewrites its progress line with \r and ends a phase with \n.
                while let Some(at) = pending.iter().position(|b| *b == b'\r' || *b == b'\n') {
                    let line = String::from_utf8_lossy(&pending[..at]).trim().to_string();
                    pending.drain(..=at);
                    if line.is_empty() {
                        continue;
                    }
                    match parse_progress(&line) {
                        Some(progress) => {
                            // A few updates a second are plenty, but never skip the start of a phase.
                            if progress.phase != last_phase || last_sent.elapsed() > Duration::from_millis(120) {
                                last_phase = progress.phase.clone();
                                last_sent = Instant::now();
                                on_progress(progress);
                            }
                        }
                        None => {
                            if !line.starts_with("Cloning into") {
                                tail.push(line);
                            }
                        }
                    }
                }
            }
        }
    };
    match result {
        Ok(()) => {
            invalidate();
            Ok(dunce::canonicalize(&dest).unwrap_or(dest))
        }
        Err(err) => {
            if made_here {
                let _ = std::fs::remove_dir_all(&dest);
            }
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_repo(path: &Path, branch: &str) {
        std::fs::create_dir_all(path.join(".git")).unwrap();
        std::fs::write(path.join(".git/HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
    }

    #[test]
    fn reads_the_branch_from_head() {
        let dir = tempfile::tempdir().unwrap();
        make_repo(dir.path(), "feature/picker");
        assert_eq!(head_branch(dir.path()).as_deref(), Some("feature/picker"));
        assert_eq!(parse_head("0123456789abcdef0123456789abcdef01234567\n").as_deref(), Some("0123456"));
        assert_eq!(parse_head("garbage"), None);
    }

    #[test]
    fn follows_a_gitdir_file() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("store");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join(".git"), format!("gitdir: {}\n", real.display())).unwrap();
        assert_eq!(head_branch(&work).as_deref(), Some("wt"));
    }

    #[test]
    fn finds_repos_and_skips_noise() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        make_repo(&root.join("alpha"), "main");
        make_repo(&root.join("group/beta"), "dev");
        // Inside a repository, under node_modules, hidden, and too deep: not found.
        make_repo(&root.join("alpha/sub"), "main");
        make_repo(&root.join("node_modules/pkg"), "main");
        make_repo(&root.join(".hidden/gamma"), "main");
        make_repo(&root.join("a/b/c/deep"), "main");
        std::fs::create_dir_all(root.join("plain/folder")).unwrap();

        let repos = scan(&[root.to_path_buf()], ScanLimits::default());
        let mut names: Vec<&str> = repos.iter().map(|r| r.name.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["alpha", "beta"]);
        let beta = repos.iter().find(|r| r.name == "beta").unwrap();
        assert_eq!(beta.branch.as_deref(), Some("dev"));
        assert!(beta.modified > 0);
    }

    #[test]
    fn suggest_leaves_out_known_projects() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        make_repo(&root.join("one"), "main");
        make_repo(&root.join("two"), "main");
        let known = vec![root.join("one")];
        let repos = suggest(&[root.clone()], &known, true, ScanLimits::default());
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].name, "two");
    }

    #[test]
    fn roots_and_parents() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::create_dir_all(home.join("Documents/GitHub/app")).unwrap();
        std::fs::create_dir_all(home.join("dev")).unwrap();
        let roots = default_roots(home);
        assert!(roots.iter().any(|r| r.ends_with("GitHub") || r.ends_with("Github")));
        assert!(roots.iter().any(|r| r.ends_with("dev")));
        // The parent of a project is a root, but the home folder is not.
        let parents = parents_of(&[home.join("Documents/GitHub/app"), home.join("top")], Some(home));
        assert_eq!(parents.len(), 1);
        assert!(parents[0].ends_with("GitHub"));
    }

    #[test]
    fn names_are_checked() {
        assert_eq!(check_name("  my-app ").unwrap(), "my-app");
        assert!(check_name("").is_err());
        assert!(check_name("a/b").is_err());
        assert!(check_name("..").is_err());
        assert!(check_name("con").is_err());
        assert!(check_name("COM1.txt").is_err());
        assert!(check_name("trailing.").is_err());
        assert!(check_name("console").is_ok());
    }

    #[tokio::test]
    async fn creates_a_folder_once() {
        let dir = tempfile::tempdir().unwrap();
        let made = create_folder(dir.path(), "fresh", false).await.unwrap();
        assert!(made.is_dir());
        assert!(create_folder(dir.path(), "fresh", false).await.is_err());
        assert!(create_folder(&dir.path().join("missing"), "x", false).await.is_err());
    }

    #[test]
    fn urls_and_names() {
        assert_eq!(repo_name("https://github.com/serika-dev/serika-code.git").as_deref(), Some("serika-code"));
        assert_eq!(repo_name("git@github.com:owner/thing.git").as_deref(), Some("thing"));
        assert_eq!(repo_name("https://example.com/a/b/").as_deref(), Some("b"));
        assert_eq!(normalize_url("owner/repo").unwrap(), "https://github.com/owner/repo.git");
        assert_eq!(normalize_url("github.com/owner/repo").unwrap(), "https://github.com/owner/repo");
        assert_eq!(normalize_url("git@github.com:o/r.git").unwrap(), "git@github.com:o/r.git");
        assert!(normalize_url("--upload-pack=evil").is_err());
        assert!(normalize_url("not a url").is_err());
        assert!(normalize_url("").is_err());
    }

    #[test]
    fn progress_lines() {
        let p = parse_progress("Receiving objects:  50% (500/1000), 1.20 MiB | 2.00 MiB/s").unwrap();
        assert_eq!(p.phase, "Receiving objects");
        assert_eq!(p.percent, Some(50));
        assert!((p.overall - 0.46).abs() < 1e-9);
        let r = parse_progress("remote: Counting objects: 100% (12/12), done.").unwrap();
        assert_eq!(r.phase, "Counting objects");
        assert_eq!(r.percent, Some(100));
        assert!(parse_progress("no colon here").is_none());
    }

    #[tokio::test]
    async fn clones_a_local_repository() {
        let has_git = std::process::Command::new("git").arg("--version").output().map(|o| o.status.success()).unwrap_or(false);
        if !has_git {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        let run = |args: &[&str]| {
            std::process::Command::new("git").args(args).current_dir(&source).output().unwrap()
        };
        run(&["init", "-q", "-b", "trunk"]);
        std::fs::write(source.join("README.md"), "hi").unwrap();
        run(&["add", "."]);
        run(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "-m", "init"]);
        let parent = dir.path().join("dest");
        std::fs::create_dir_all(&parent).unwrap();
        let url = format!("file:///{}", source.display().to_string().replace('\\', "/").trim_start_matches('/'));
        let made = clone(&url, &parent, Some("copy"), CancellationToken::new(), |_| {}).await.unwrap();
        assert!(made.join("README.md").is_file());
        assert_eq!(head_branch(&made).as_deref(), Some("trunk"));
        // A second clone into the same folder is refused and leaves it alone.
        assert!(clone(&url, &parent, Some("copy"), CancellationToken::new(), |_| {}).await.is_err());
        assert!(made.join("README.md").is_file());
        // A failed clone removes the folder it made.
        let bad = clone("file:///definitely/not/here.git", &parent, Some("broken"), CancellationToken::new(), |_| {}).await;
        assert!(bad.is_err());
        assert!(!parent.join("broken").exists());
    }
}
