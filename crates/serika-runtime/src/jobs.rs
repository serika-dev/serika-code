//! Commands the agent runs, tracked so they can outlive one tool call.
//!
//! Every `run_command` starts a job. A short command finishes while the tool call waits and
//! the job is forgotten. A dev server, a watcher, or anything that outlives its time limit
//! keeps running in the background: the agent gets its id and reads new output later with
//! `command_output`, or stops it with `command_stop`. Jobs live for the whole process (a dev
//! server started in one turn is still there in the next) and are stopped by `stop_all` when
//! the app or CLI exits.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{watch, Notify};
use tokio_util::sync::CancellationToken;

use crate::events::{emit, AgentEvent, EventSender};

/// Output kept per job. Older text is dropped from the front.
const KEEP: usize = 1_000_000;

static JOBS: LazyLock<Mutex<HashMap<String, Arc<Job>>>> = LazyLock::new(Default::default);
static NEXT: AtomicU32 = AtomicU32::new(1);

pub struct Job {
    pub id: String,
    pub command: String,
    pub cwd: PathBuf,
    started: Instant,
    buffer: Mutex<Buffer>,
    /// Absolute offset the agent has already been shown.
    read_at: Mutex<usize>,
    exit: watch::Receiver<Option<i32>>,
    grew: Notify,
    kill: CancellationToken,
    /// While a tool call waits on this job, each line also goes to its tool card.
    live: Mutex<Option<(EventSender, String)>>,
}

#[derive(Default)]
struct Buffer {
    text: String,
    /// Bytes dropped from the front, so offsets stay absolute.
    dropped: usize,
}

impl Job {
    /// Exit code once the process has ended (-1 when it was stopped or killed).
    pub fn exit_code(&self) -> Option<i32> {
        *self.exit.borrow()
    }

    pub fn running_for(&self) -> Duration {
        self.started.elapsed()
    }

    /// Everything still kept, from the start.
    pub fn all_output(&self) -> String {
        let buffer = lock(&self.buffer);
        if buffer.dropped > 0 {
            format!("… ({} earlier bytes dropped)\n{}", buffer.dropped, buffer.text)
        } else {
            buffer.text.clone()
        }
    }

    /// Output the agent has not seen yet, and mark it seen.
    pub fn take_new_output(&self) -> String {
        let buffer = lock(&self.buffer);
        let mut read_at = lock(&self.read_at);
        let end = buffer.dropped + buffer.text.len();
        let mut out = String::new();
        let mut from = *read_at;
        if from < buffer.dropped {
            out.push_str(&format!("… ({} bytes dropped before this)\n", buffer.dropped - from));
            from = buffer.dropped;
        }
        let at = from - buffer.dropped;
        if let Some(text) = buffer.text.get(at..) {
            out.push_str(text);
        }
        *read_at = end;
        out
    }

    /// Mark everything so far as seen (it was already returned to the agent).
    pub fn mark_read(&self) {
        let buffer = lock(&self.buffer);
        *lock(&self.read_at) = buffer.dropped + buffer.text.len();
    }

    /// Stop sending lines to a tool card; the tool call that waited has returned.
    pub fn detach(&self) {
        *lock(&self.live) = None;
    }

    pub fn stop(&self) {
        self.kill.cancel();
    }

    /// Wait until the process ends. Returns its exit code.
    pub async fn wait_exit(&self) -> i32 {
        let mut exit = self.exit.clone();
        loop {
            if let Some(code) = *exit.borrow_and_update() {
                return code;
            }
            if exit.changed().await.is_err() {
                return exit.borrow().unwrap_or(-1);
            }
        }
    }

    /// Wait up to `limit` for new output or for the process to end.
    pub async fn wait_for_more(&self, limit: Duration) {
        if self.exit_code().is_some() || self.has_unread() {
            return;
        }
        let grew = self.grew.notified();
        tokio::select! {
            _ = grew => {}
            _ = self.wait_exit() => {}
            _ = tokio::time::sleep(limit) => {}
        }
    }

    fn has_unread(&self) -> bool {
        let buffer = lock(&self.buffer);
        *lock(&self.read_at) < buffer.dropped + buffer.text.len()
    }

    fn push_line(&self, line: &str) {
        {
            let mut buffer = lock(&self.buffer);
            buffer.text.push_str(line);
            buffer.text.push('\n');
            if buffer.text.len() > KEEP {
                let mut cut = buffer.text.len() - KEEP;
                while !buffer.text.is_char_boundary(cut) {
                    cut += 1;
                }
                buffer.text.drain(..cut);
                buffer.dropped += cut;
            }
        }
        if let Some((events, tool_id)) = lock(&self.live).as_ref() {
            emit(events, AgentEvent::ToolOutput { id: tool_id.clone(), stream: line.to_string() });
        }
        self.grew.notify_waiters();
    }

    /// One line for lists and results: id, state, age, command.
    pub fn describe(&self) -> String {
        let state = match self.exit_code() {
            None => "running".to_string(),
            Some(-1) => "stopped".to_string(),
            Some(code) => format!("exited {code}"),
        };
        format!("{} [{state}, {}s] {}", self.id, self.running_for().as_secs(), self.command)
    }
}

/// Start tracking `child`. `guard` is kept alive until the process ends (a script file the
/// shell is running, for example). Lines go to `live` while a tool call waits.
pub fn start(
    mut child: tokio::process::Child,
    guard: Box<dyn std::any::Any + Send + Sync>,
    command: &str,
    cwd: PathBuf,
    live: Option<(EventSender, String)>,
) -> Arc<Job> {
    let id = format!("bg{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let (exit_tx, exit_rx) = watch::channel(None);
    let job = Arc::new(Job {
        id: id.clone(),
        command: command.to_string(),
        cwd,
        started: Instant::now(),
        buffer: Mutex::new(Buffer::default()),
        read_at: Mutex::new(0),
        exit: exit_rx,
        grew: Notify::new(),
        kill: CancellationToken::new(),
        live: Mutex::new(live),
    });
    lock(&JOBS).insert(id, job.clone());
    let runner = job.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let mut out_lines = stdout.map(|s| BufReader::new(s).lines());
        let mut err_lines = stderr.map(|s| BufReader::new(s).lines());
        let mut killed = false;
        while out_lines.is_some() || err_lines.is_some() {
            tokio::select! {
                _ = runner.kill.cancelled() => {
                    crate::shell::kill_child(&mut child).await;
                    killed = true;
                    break;
                }
                line = next_line(&mut out_lines), if out_lines.is_some() => match line {
                    Some(line) => runner.push_line(&line),
                    None => out_lines = None,
                },
                line = next_line(&mut err_lines), if err_lines.is_some() => match line {
                    Some(line) => runner.push_line(&line),
                    None => err_lines = None,
                },
            }
        }
        let code = if killed {
            -1
        } else {
            tokio::select! {
                status = child.wait() => status.ok().and_then(|s| s.code()).unwrap_or(-1),
                _ = runner.kill.cancelled() => {
                    crate::shell::kill_child(&mut child).await;
                    -1
                }
            }
        };
        let _ = exit_tx.send(Some(code));
        runner.grew.notify_waiters();
        runner.detach();
    });
    job
}

async fn next_line<R: tokio::io::AsyncBufRead + Unpin>(lines: &mut Option<tokio::io::Lines<R>>) -> Option<String> {
    match lines.as_mut() {
        Some(lines) => lines.next_line().await.ok().flatten(),
        None => None,
    }
}

pub fn get(id: &str) -> Option<Arc<Job>> {
    let id = id.trim();
    let jobs = lock(&JOBS);
    jobs.get(id).cloned().or_else(|| {
        // "3" or "#3" for "bg3".
        let digits = id.trim_start_matches(['#', 'b', 'g']);
        jobs.get(&format!("bg{digits}")).cloned()
    })
}

/// Forget a finished job whose output was handed back in full.
pub fn forget(id: &str) {
    lock(&JOBS).remove(id);
}

/// Jobs started in `cwd` (or all when `None`), oldest first.
pub fn list(cwd: Option<&std::path::Path>) -> Vec<Arc<Job>> {
    let mut jobs: Vec<Arc<Job>> = lock(&JOBS)
        .values()
        .filter(|job| cwd.is_none_or(|cwd| job.cwd == cwd))
        .cloned()
        .collect();
    jobs.sort_by_key(|job| std::cmp::Reverse(job.running_for()));
    jobs
}

/// Stop every job. Called when the app or the CLI exits, so no dev server outlives it.
pub async fn stop_all() {
    let jobs: Vec<Arc<Job>> = lock(&JOBS).drain().map(|(_, job)| job).collect();
    for job in &jobs {
        job.stop();
    }
    for job in &jobs {
        let _ = tokio::time::timeout(Duration::from_secs(5), job.wait_exit()).await;
    }
}

/// Commands that keep running until stopped: dev servers, watchers, log tails. These start in
/// the background on their own, so a turn never sits waiting on a server that never exits.
pub fn looks_long_running(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    let words: Vec<&str> = lower.split(|c: char| c.is_whitespace() || c == '&' || c == ';' || c == '|').filter(|w| !w.is_empty()).collect();
    let has = |w: &str| words.contains(&w);
    let pair = |a: &str, b: &[&str]| words.windows(2).any(|p| p[0] == a && b.contains(&p[1]));
    let triple = |a: &str, b: &str, c: &[&str]| words.windows(3).any(|p| p[0] == a && p[1] == b && c.contains(&p[2]));
    let runners = ["npm", "pnpm", "yarn", "bun"];
    let server_scripts = ["dev", "start", "serve", "watch", "preview"];
    if runners.iter().any(|r| triple(r, "run", &server_scripts) || pair(r, &["dev", "start", "serve", "watch"])) {
        return true;
    }
    if lower.contains("--watch") || lower.contains(" -w ") && (has("tsc") || has("webpack")) {
        return true;
    }
    if has("vite") && !has("build") || pair("next", &["dev", "start"]) || pair("ng", &["serve"]) || pair("nuxt", &["dev"]) {
        return true;
    }
    if ["nodemon", "live-server", "http-server", "uvicorn", "gunicorn", "hypercorn", "daphne", "air", "reflex"].iter().any(|w| has(w)) {
        return true;
    }
    if lower.contains("http.server") || pair("flask", &["run"]) || lower.contains("manage.py runserver") || pair("php", &["-s"]) {
        return true;
    }
    if pair("rails", &["s", "server"]) || pair("hugo", &["server", "serve"]) || pair("jekyll", &["serve"]) || pair("dotnet", &["watch"]) {
        return true;
    }
    if pair("cargo", &["watch"]) || triple("docker", "compose", &["up"]) && !has("-d") && !has("--detach") || pair("docker-compose", &["up"]) && !has("-d") {
        return true;
    }
    if (has("tail") && (has("-f") || has("-F"))) || lower.contains("get-content") && lower.contains("-wait") {
        return true;
    }
    false
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_servers_and_watchers() {
        for cmd in [
            "npm run dev",
            "pnpm dev",
            "yarn start",
            "bun run serve",
            "npx vite",
            "python -m http.server 8000",
            "uvicorn app:app --reload",
            "flask run",
            "python manage.py runserver",
            "cargo watch -x run",
            "docker compose up",
            "tsc --watch",
            "tail -f log.txt",
            "cd web && npm run dev",
        ] {
            assert!(looks_long_running(cmd), "{cmd}");
        }
        for cmd in [
            "npm run build",
            "npm test",
            "vite build",
            "cargo test",
            "docker compose up -d",
            "python game.py",
            "git status",
        ] {
            assert!(!looks_long_running(cmd), "{cmd}");
        }
    }

    #[tokio::test]
    async fn a_slow_command_moves_to_the_background_and_can_be_read_and_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let command = if cfg!(windows) {
            "Write-Output first; Start-Sleep -Seconds 6; Write-Output second; Start-Sleep -Seconds 30"
        } else {
            "echo first; sleep 6; echo second; sleep 30"
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let out = crate::shell::run_command(command, dir.path(), Duration::from_secs(4), &CancellationToken::new(), &tx, "t")
            .await
            .unwrap();
        let id = out.job.clone().expect("moved to the background");
        let job = get(&id).unwrap();
        assert!(job.exit_code().is_none());
        // Later reads return only what is new, so each line arrives exactly once overall.
        let mut seen = out.output.clone();
        for _ in 0..40 {
            job.wait_for_more(Duration::from_secs(1)).await;
            seen.push_str(&job.take_new_output());
            if seen.contains("second") {
                break;
            }
        }
        assert_eq!(seen.matches("first").count(), 1, "{seen}");
        assert_eq!(seen.matches("second").count(), 1, "{seen}");
        assert!(list(Some(dir.path())).iter().any(|j| j.id == id));
        job.stop();
        let code = tokio::time::timeout(Duration::from_secs(10), job.wait_exit()).await.unwrap();
        assert_eq!(code, -1);
        forget(&id);
        assert!(get(&id).is_none());
    }



    /// Stopping a job ends the programs its shell started too, not only the shell.
    #[cfg(windows)]
    #[tokio::test]
    async fn stopping_a_job_ends_its_child_programs() {
        // Count only this test's ping (an unusual -n value), so other tests running at the
        // same time cannot disturb the count.
        fn ours() -> usize {
            let out = std::process::Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-Command",
                    "@(Get-CimInstance Win32_Process -Filter \"Name='PING.EXE'\" | Where-Object { $_.CommandLine -match '-n 173 ' }).Count",
                ])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0)
        }
        async fn wait_until(mut done: impl FnMut() -> bool, secs: u64) -> bool {
            for _ in 0..secs * 2 {
                if done() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            done()
        }
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (out, exit) = crate::shell::run_command_background(
            "ping -n 173 127.0.0.1",
            dir.path(),
            Duration::from_secs(5),
            &CancellationToken::new(),
            &tx,
            "t",
        )
        .await
        .unwrap();
        assert!(exit.is_none());
        let job = get(out.job.as_deref().unwrap()).unwrap();
        assert!(wait_until(|| ours() > 0, 20).await, "ping never started");
        job.stop();
        tokio::time::timeout(Duration::from_secs(20), job.wait_exit()).await.unwrap();
        forget(&job.id);
        assert!(wait_until(|| ours() == 0, 20).await, "ping outlived its job");
    }

    /// The same on Linux and macOS, through the process group, and also for programs that
    /// ignore SIGTERM.
    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_a_job_ends_its_child_programs_unix() {
        fn sleepers() -> bool {
            std::process::Command::new("pgrep")
                .args(["-f", "sleep 31337"])
                .output()
                .map(|out| out.status.success())
                .unwrap_or(false)
        }
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (out, exit) = crate::shell::run_command_background(
            "trap '' TERM; sleep 31337 & sleep 31337; wait",
            dir.path(),
            Duration::from_secs(2),
            &CancellationToken::new(),
            &tx,
            "t",
        )
        .await
        .unwrap();
        assert!(exit.is_none());
        let job = get(out.job.as_deref().unwrap()).unwrap();
        assert!(sleepers(), "sleep should be running");
        job.stop();
        tokio::time::timeout(Duration::from_secs(15), job.wait_exit()).await.unwrap();
        forget(&job.id);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!sleepers(), "sleep outlived its job");
    }

}
