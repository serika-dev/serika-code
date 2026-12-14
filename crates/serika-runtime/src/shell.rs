use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::error::{Error, Result};
use crate::events::EventSender;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandClass {
    ReadOnly,
    Development,
    Destructive,
    Other,
}

pub fn classify_command(command: &str) -> CommandClass {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return CommandClass::Other;
    }
    let folded = folded(trimmed);
    if is_destructive(&folded) {
        return CommandClass::Destructive;
    }
    if is_read_only(&folded) {
        return CommandClass::ReadOnly;
    }
    if is_development(&folded) {
        return CommandClass::Development;
    }
    CommandClass::Other
}

fn folded(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase()
}

fn starts_any(command: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| command == *prefix || command.starts_with(&format!("{prefix} ")))
}

fn is_destructive(command: &str) -> bool {
    const NEEDLES: &[&str] = &[
        "git push",
        "git reset",
        "git clean",
        "git rebase",
        "git filter-branch",
        "git checkout --",
        "git restore",
        "git commit",
        "git branch -d",
        "rm -rf",
        "rm -fr",
        "rmdir /s",
        "del /s",
        "del /f",
        "remove-item",
        "format c:",
        "format d:",
        "diskpart",
        "shutdown",
        "mkfs",
        "dd if=",
        "reg delete",
        "cipher /w",
        "sudo ",
        "runas ",
        "curl |",
        "wget |",
        "iex ",
        "iex(",
        "invoke-expression",
        "set-executionpolicy",
        "chmod -r 777",
        "chmod 777",
    ];
    NEEDLES.iter().any(|needle| command.contains(needle))
}

fn is_read_only(command: &str) -> bool {
    if command == "git remote" || command == "git remote -v" {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "git status",
        "git diff",
        "git log",
        "git show",
        "git branch",
        "git rev-parse",
    ];
    starts_any(command, PREFIXES) && !command.starts_with("git branch -d")
}

fn is_development(command: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "cargo test",
        "cargo build",
        "cargo check",
        "cargo fmt",
        "cargo clippy",
        "cargo metadata",
        "npm test",
        "npm run",
        "npm install",
        "npm ci",
        "bun test",
        "bun run",
        "bun install",
        "pnpm test",
        "pnpm run",
        "pnpm install",
        "yarn test",
        "yarn run",
        "pytest",
        "python -m pytest",
        "python -m unittest",
        "py -m pytest",
        "cmake",
        "ninja",
        "go test",
        "go build",
        "dotnet test",
        "dotnet build",
    ];
    starts_any(command, PREFIXES)
}

/// The shell Serika actually starts for `run_command` on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellFamily {
    PowerShell,
    Cmd,
    Posix,
}

#[derive(Debug, Clone)]
pub struct HostShell {
    pub family: ShellFamily,
    pub program: PathBuf,
    /// PowerShell 7 (`pwsh`), which accepts `&&`. Windows PowerShell 5.1 does not.
    pub core: bool,
}

pub fn host_shell() -> HostShell {
    detected_host().clone()
}

fn detected_host() -> &'static HostShell {
    static HOST: OnceLock<HostShell> = OnceLock::new();
    HOST.get_or_init(detect_host)
}

fn detect_host() -> HostShell {
    if cfg!(windows) {
        if let Some(program) = find_on_path(&["pwsh.exe"]) {
            return HostShell { family: ShellFamily::PowerShell, program, core: true };
        }
        let program = find_on_path(&["powershell.exe"]).unwrap_or_else(|| PathBuf::from("powershell.exe"));
        return HostShell { family: ShellFamily::PowerShell, program, core: false };
    }
    // Commands and the terminal's done-marker are POSIX shell. A login shell such as fish or
    // nushell cannot run them, so those users get bash (or sh) instead.
    let program = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|path| path.is_file() && is_posix_shell(path))
        .or_else(|| find_on_path(&["bash", "sh"]))
        .or_else(|| ["/bin/bash", "/bin/sh"].into_iter().map(PathBuf::from).find(|path| path.is_file()))
        .unwrap_or_else(|| PathBuf::from("/bin/sh"));
    HostShell { family: ShellFamily::Posix, program, core: false }
}

/// Shells that understand `-c`, `&&`, `$?` and `printf` the POSIX way.
fn is_posix_shell(path: &Path) -> bool {
    const POSIX: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "ksh93", "mksh", "oksh", "loksh", "pdksh", "ash", "yash"];
    path.file_name().and_then(|name| name.to_str()).is_some_and(|name| POSIX.contains(&name))
}

fn find_on_path(names: &[&str]) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Paragraph appended to every agent prompt. It names the shell this process will start.
pub fn agent_note() -> String {
    let host = host_shell();
    match host.family {
        ShellFamily::PowerShell if host.core => {
            "This computer is Windows. run_command runs in PowerShell 7 (pwsh). Write PowerShell.\n\
             Copy these: Get-Content -Raw FILE, (Get-Item FILE).Length, Get-ChildItem, curl.exe (the program, not the curl alias), $name = 'value'.\n\
             Chain steps with ; or &&. Quote paths that contain spaces. Each call starts in the project folder, and cd does not carry to the next call.\n\
             A command that uses %NAME% or a cmd switch such as dir /b runs in cmd.exe. Use read_file, list_dir, and search_text for files."
                .to_string()
        }
        ShellFamily::PowerShell => {
            "This computer is Windows. run_command runs in Windows PowerShell 5.1. Write PowerShell.\n\
             Copy these: Get-Content -Raw FILE, (Get-Item FILE).Length, Get-ChildItem, curl.exe (the program, not the curl alias), $name = 'value'.\n\
             Chain steps with ; or &&. && is run as steps that stop when one fails. Quote paths that contain spaces. Each call starts in the project folder, and cd does not carry to the next call.\n\
             A command that uses %NAME% or a cmd switch such as dir /b runs in cmd.exe. Use read_file, list_dir, and search_text for files."
                .to_string()
        }
        ShellFamily::Posix => {
            let os = match std::env::consts::OS {
                "macos" => "macOS",
                "linux" => "Linux",
                other => other,
            };
            let name = host.program.file_stem().and_then(|stem| stem.to_str()).unwrap_or("sh");
            format!(
                "This computer is {os}. run_command runs in {name}. Write POSIX shell.\n\
                 Chain steps with &&. Quote paths that contain spaces. Each call starts in the project folder, and cd does not carry to the next call.\n\
                 Read a file with the read_file tool. List a folder with list_dir. Search with search_text."
            )
        }
        ShellFamily::Cmd => {
            "This computer is Windows. run_command runs in cmd.exe. Write cmd syntax.\n\
             Copy these: type FILE, dir. Quote paths that contain spaces. Each call starts in the project folder."
                .to_string()
        }
    }
}

/// One line added when a model omits the command string, so the next try uses this computer's shell.
pub fn command_hint() -> String {
    let host = host_shell();
    match host.family {
        ShellFamily::PowerShell if host.core => {
            "This computer runs PowerShell 7. Pass {\"command\":\"Get-ChildItem\"}.".to_string()
        }
        ShellFamily::PowerShell => {
            "This computer runs Windows PowerShell. Pass {\"command\":\"Get-ChildItem\"}.".to_string()
        }
        ShellFamily::Posix => {
            let name = host.program.file_stem().and_then(|stem| stem.to_str()).unwrap_or("sh");
            format!("This computer runs {name}. Pass {{\"command\":\"ls\"}}.")
        }
        ShellFamily::Cmd => "This computer runs cmd.exe. Pass {\"command\":\"dir\"}.".to_string(),
    }
}

pub struct CommandOutput {
    pub exit_code: i32,
    pub output: String,
    /// Set when the command is still running in the background (see `jobs`): it outlived its
    /// time limit, or it was started there. `exit_code` is then meaningless.
    pub job: Option<String>,
}

pub async fn run_command(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    cancel: &CancellationToken,
    events: &EventSender,
    tool_id: &str,
) -> Result<CommandOutput> {
    if command.trim().is_empty() {
        return Err(Error::msg("refusing to run an empty command"));
    }
    let host = host_shell();
    let family = family_for(command, host.family);
    let first = run_in(family, command, &host, false, cwd, timeout, cancel, events, tool_id).await?;
    if first.exit_code == 0 || first.job.is_some() {
        return Ok(first);
    }
    let Some(retry) = fallback(family, command, &first.output) else {
        return Ok(first);
    };
    let mut second = run_in(retry.family, command, &host, retry.rewrite_chains, cwd, timeout, cancel, events, tool_id).await?;
    let via = family_label(retry.family, host.core);
    let from = family_label(family, host.core);
    second.output.insert_str(0, &format!("(ran in {via} after {from} rejected the command)\n"));
    Ok(second)
}

struct Retry {
    family: ShellFamily,
    rewrite_chains: bool,
}

fn fallback(ran: ShellFamily, command: &str, output: &str) -> Option<Retry> {
    let lower = output.to_ascii_lowercase();
    if ran == ShellFamily::Cmd
        && lower.contains("is not recognized as an internal or external command")
        && (looks_powershell(command) || command.contains('$'))
    {
        return Some(Retry { family: ShellFamily::PowerShell, rewrite_chains: false });
    }
    if ran == ShellFamily::PowerShell
        && lower.contains("not a valid statement separator")
        && rewrite_chains(command) != command
    {
        return Some(Retry { family: ShellFamily::PowerShell, rewrite_chains: true });
    }
    if ran == ShellFamily::PowerShell
        && lower.contains("is not recognized as the name of a cmdlet")
        && looks_cmd(command)
    {
        return Some(Retry { family: ShellFamily::Cmd, rewrite_chains: false });
    }
    None
}

async fn run_in(
    family: ShellFamily,
    command: &str,
    host: &HostShell,
    force_rewrite: bool,
    cwd: &Path,
    timeout: Duration,
    cancel: &CancellationToken,
    events: &EventSender,
    tool_id: &str,
) -> Result<CommandOutput> {
    let job = start_job(family, command, host, force_rewrite, cwd, Some((events.clone(), tool_id.to_string())))?;
    tokio::select! {
        _ = cancel.cancelled() => {
            job.stop();
            job.wait_exit().await;
            crate::jobs::forget(&job.id);
            Err(Error::Cancelled)
        }
        code = job.wait_exit() => {
            let output = job.all_output();
            crate::jobs::forget(&job.id);
            Ok(CommandOutput { exit_code: code, output, job: None })
        }
        _ = tokio::time::sleep(timeout) => {
            // Still going: leave it running in the background instead of killing it.
            job.detach();
            let output = job.all_output();
            job.mark_read();
            Ok(CommandOutput { exit_code: 0, output, job: Some(job.id.clone()) })
        }
    }
}

/// Start `command` in the background and wait up to `settle` for its first output (a server's
/// "listening on" line) or for it to exit. Returns what it printed so far and its job id.
pub async fn run_command_background(
    command: &str,
    cwd: &Path,
    settle: Duration,
    cancel: &CancellationToken,
    events: &EventSender,
    tool_id: &str,
) -> Result<(CommandOutput, Option<i32>)> {
    if command.trim().is_empty() {
        return Err(Error::msg("refusing to run an empty command"));
    }
    let host = host_shell();
    let family = family_for(command, host.family);
    let job = start_job(family, command, &host, false, cwd, Some((events.clone(), tool_id.to_string())))?;
    let deadline = tokio::time::Instant::now() + settle;
    // Give it until the deadline, but return early once it exits, or once output has stopped
    // arriving for a moment after it started (a server that printed its banner).
    let mut quiet_since: Option<tokio::time::Instant> = None;
    let mut seen = 0usize;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                job.stop();
                job.wait_exit().await;
                crate::jobs::forget(&job.id);
                return Err(Error::Cancelled);
            }
            _ = job.wait_exit() => break,
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let len = job.all_output().len();
        if len > 0 && len == seen {
            let since = *quiet_since.get_or_insert(now);
            if now - since >= Duration::from_millis(1500) {
                break;
            }
        } else {
            quiet_since = None;
            seen = len;
        }
    }
    job.detach();
    let output = job.all_output();
    job.mark_read();
    let exit = job.exit_code();
    if exit.is_some() {
        crate::jobs::forget(&job.id);
    }
    Ok((CommandOutput { exit_code: exit.unwrap_or(0), output, job: exit.is_none().then(|| job.id.clone()) }, exit))
}

fn start_job(
    family: ShellFamily,
    command: &str,
    host: &HostShell,
    force_rewrite: bool,
    cwd: &Path,
    live: Option<(EventSender, String)>,
) -> Result<std::sync::Arc<crate::jobs::Job>> {
    let script_file = match family {
        ShellFamily::PowerShell => Some(write_powershell_script(command, host.core, force_rewrite)?),
        _ => None,
    };
    let child = spawn_shell(family, command, host, script_file.as_ref().map(|file| file.0.as_path()), cwd)?;
    Ok(crate::jobs::start(child, Box::new(script_file), command, cwd.to_path_buf(), live))
}

struct ScriptFile(PathBuf);

impl Drop for ScriptFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_powershell_script(command: &str, core: bool, force_rewrite: bool) -> Result<ScriptFile> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("serika-cmd-{}-{n}.ps1", std::process::id()));
    let body = powershell_body(command, core, force_rewrite);
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend(body.into_bytes());
    std::fs::write(&path, bytes)?;
    Ok(ScriptFile(path))
}

fn powershell_body(command: &str, core: bool, force_rewrite: bool) -> String {
    let command = rewrite_curl_wget(command);
    let command = if !core || force_rewrite { rewrite_chains(&command) } else { command };
    // Windows PowerShell 5.1 leaves $? true when a native program fails, so the exit
    // code has to be read from LASTEXITCODE. Reset it first so an earlier process cannot leak in.
    format!(
        "$ProgressPreference = 'SilentlyContinue'\r\n\
         $ErrorActionPreference = 'Continue'\r\n\
         [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false\r\n\
         [Console]::InputEncoding = [Console]::OutputEncoding\r\n\
         $OutputEncoding = [Console]::OutputEncoding\r\n\
         $global:LASTEXITCODE = 0\r\n\
         {command}\r\n\
         if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) {{ exit $LASTEXITCODE }}\r\n\
         if (-not $?) {{ exit 1 }}\r\n\
         exit 0\r\n"
    )
}

fn spawn_shell(
    family: ShellFamily,
    command: &str,
    host: &HostShell,
    script: Option<&Path>,
    cwd: &Path,
) -> Result<tokio::process::Child> {
    let mut cmd = match family {
        ShellFamily::PowerShell => {
            let path = script.ok_or_else(|| Error::msg("powershell script was not written"))?;
            let mut cmd = Command::new(&host.program);
            cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]);
            cmd.arg(path);
            cmd
        }
        ShellFamily::Cmd => {
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/D", "/S", "/C", command]);
            cmd
        }
        ShellFamily::Posix => {
            let mut cmd = Command::new(&host.program);
            cmd.args(["-c", command]);
            // Its own process group, so stopping the command reaches everything it started.
            #[cfg(unix)]
            cmd.process_group(0);
            cmd
        }
    };
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_remove("SERIKA_TOKEN")
        .env_remove("SERIKA_REFRESH_TOKEN");
    let child = cmd.spawn().map_err(|err| Error::msg(format!("could not start {}: {err}", program_name(family, host))))?;
    #[cfg(windows)]
    windows_job::adopt(&child);
    Ok(child)
}

/// On Windows, every command runs inside one job object that this process holds. When the
/// process ends, however it ends, Windows kills everything in the job: a dev server, a watcher
/// and the programs they started. Without it a crash or a hard exit left them running.
#[cfg(windows)]
mod windows_job {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    struct Job(HANDLE);
    // The handle is only passed to Win32 calls, which are thread-safe for job objects.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    fn job() -> Option<HANDLE> {
        static JOB: OnceLock<Option<Job>> = OnceLock::new();
        JOB.get_or_init(|| unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            (ok != 0).then_some(Job(handle))
        })
        .as_ref()
        .map(|job| job.0)
    }

    pub fn adopt(child: &tokio::process::Child) {
        let (Some(job), Some(process)) = (job(), child.raw_handle()) else { return };
        unsafe {
            AssignProcessToJobObject(job, process as HANDLE);
        }
    }
}

fn program_name(family: ShellFamily, host: &HostShell) -> String {
    match family {
        ShellFamily::Cmd => "cmd.exe".to_string(),
        _ => host.program.display().to_string(),
    }
}

fn family_for(command: &str, host: ShellFamily) -> ShellFamily {
    if host == ShellFamily::Posix {
        return ShellFamily::Posix;
    }
    if looks_powershell(command) {
        return ShellFamily::PowerShell;
    }
    if looks_cmd(command) {
        return ShellFamily::Cmd;
    }
    ShellFamily::PowerShell
}

fn looks_powershell(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    const STEMS: &[&str] = &[
        "get-", "set-", "new-", "remove-", "select-", "where-", "foreach-", "out-", "invoke-",
        "write-", "test-", "start-", "stop-", "add-", "clear-", "copy-", "move-", "rename-",
        "convertto-", "convertfrom-", "format-", "measure-", "sort-", "group-", "import-",
        "export-", "push-", "pop-", "resolve-", "join-path", "split-path",
    ];
    if STEMS.iter().any(|stem| lower.contains(stem)) {
        return true;
    }
    let bytes = command.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'$' {
            continue;
        }
        let next = bytes.get(index + 1).copied().unwrap_or(0);
        if next == b'$' {
            continue;
        }
        if next == b'?' || next.is_ascii_alphabetic() || next == b'_' || next == b'{' || next == b'(' {
            return true;
        }
    }
    false
}

fn looks_cmd(command: &str) -> bool {
    if looks_powershell(command) {
        return false;
    }
    if has_percent_var(command) {
        return true;
    }
    let folded = command.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    ["dir /", "del /", "erase /", "rmdir /", "copy /", "xcopy ", "findstr ", "mklink "]
        .iter()
        .any(|prefix| folded.contains(prefix))
}

fn has_percent_var(command: &str) -> bool {
    let bytes = command.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let rest = &command[index + 1..];
            if let Some(end) = rest.find('%') {
                let name = &rest[..end];
                if !name.is_empty() && name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
                    return true;
                }
            }
        }
        index += 1;
    }
    false
}

/// `&&` and `||` outside quotes become steps Windows PowerShell 5.1 can run.
fn rewrite_chains(command: &str) -> String {
    let mut out = String::new();
    let mut chars = command.chars().peekable();
    let mut single = false;
    let mut double = false;
    while let Some(ch) = chars.next() {
        if ch == '\'' && !double {
            single = !single;
            out.push(ch);
            continue;
        }
        if ch == '"' && !single {
            double = !double;
            out.push(ch);
            continue;
        }
        if !single && !double && ch == '&' && chars.peek() == Some(&'&') {
            chars.next();
            out.push_str("; if (-not $?) { exit 1 }; if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) { exit $LASTEXITCODE }; ");
            continue;
        }
        if !single && !double && ch == '|' && chars.peek() == Some(&'|') {
            chars.next();
            out.push_str("; if ($?) { exit 0 }; ");
            continue;
        }
        out.push(ch);
    }
    out
}

/// Windows PowerShell aliases `curl` to Invoke-WebRequest, which rejects curl flags.
fn rewrite_curl_wget(command: &str) -> String {
    let chars: Vec<char> = command.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    let mut quote: Option<char> = None;
    let mut command_pos = true;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(q) = quote {
            out.push(ch);
            if ch == q {
                quote = None;
            }
            index += 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            out.push(ch);
            command_pos = false;
            index += 1;
            continue;
        }
        if ch == '\n' || ch == ';' || ch == '&' || ch == '|' {
            out.push(ch);
            command_pos = true;
            index += 1;
            continue;
        }
        if ch.is_whitespace() {
            out.push(ch);
            index += 1;
            continue;
        }
        let start = index;
        while index < chars.len() {
            let ch = chars[index];
            if ch.is_whitespace() || ch == ';' || ch == '&' || ch == '|' || ch == '\n' || ch == '\'' || ch == '"' {
                break;
            }
            index += 1;
        }
        let word: String = chars[start..index].iter().collect();
        if command_pos {
            let lower = word.to_ascii_lowercase();
            if lower == "curl" || lower == "wget" {
                out.push_str(&word);
                out.push_str(".exe");
            } else {
                out.push_str(&word);
            }
        } else {
            out.push_str(&word);
        }
        command_pos = false;
    }
    out
}

fn family_label(family: ShellFamily, core: bool) -> &'static str {
    match family {
        ShellFamily::PowerShell if core => "PowerShell 7",
        ShellFamily::PowerShell => "Windows PowerShell",
        ShellFamily::Cmd => "cmd.exe",
        ShellFamily::Posix => "the system shell",
    }
}

pub(crate) async fn kill_child(child: &mut tokio::process::Child) {
    let pid = child.id();
    // Kill the tree first, while the shell is alive: `taskkill /T` finds the programs it started
    // through it. Killing the shell first orphaned them (a dev server kept running after Stop).
    if let Some(pid) = pid {
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .creation_flags(0x08000000)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
        #[cfg(unix)]
        {
            // The shell leads its own process group (process_group(0) above), which holds
            // everything it started. SIGTERM the group, give it a moment to shut down, then
            // SIGKILL whatever ignored that (a server that traps TERM, a stuck child).
            signal_group(pid, libc::SIGTERM);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while tokio::time::Instant::now() < deadline {
                let shell_done = matches!(child.try_wait(), Ok(Some(_)));
                if shell_done && !group_alive(pid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            signal_group(pid, libc::SIGKILL);
        }
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

/// Send `signal` to the process group `pgid` (a shell started with `process_group(0)`).
#[cfg(unix)]
pub(crate) fn signal_group(pgid: u32, signal: i32) {
    let Ok(pgid) = libc::pid_t::try_from(pgid) else { return };
    if pgid <= 1 {
        return;
    }
    // SAFETY: killpg only sends a signal. A group that is already gone makes it fail with ESRCH.
    unsafe {
        libc::killpg(pgid, signal);
    }
}

#[cfg(unix)]
fn group_alive(pgid: u32) -> bool {
    let Ok(pgid) = libc::pid_t::try_from(pgid) else { return false };
    // SAFETY: signal 0 only checks that the group exists and may be signalled.
    pgid > 1 && unsafe { libc::killpg(pgid, 0) } == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::AgentEvent;

    #[test]
    fn classifies_commands() {
        assert_eq!(classify_command("git status --short"), CommandClass::ReadOnly);
        assert_eq!(classify_command("cargo test -q"), CommandClass::Development);
        assert_eq!(classify_command("git push origin main"), CommandClass::Destructive);
        assert_eq!(classify_command("npm test && git reset --hard"), CommandClass::Destructive);
        assert_eq!(classify_command("python script.py"), CommandClass::Other);
    }

    #[tokio::test]
    async fn runs_a_short_command() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let output = run_command(
            "echo serika-ok",
            dir.path(),
            Duration::from_secs(15),
            &CancellationToken::new(),
            &tx,
            "t",
        )
        .await
        .unwrap();
        drop(tx);
        assert_eq!(output.exit_code, 0);
        assert!(output.output.contains("serika-ok"));
        let mut saw = false;
        while let Ok(event) = rx.try_recv() {
            if matches!(event, AgentEvent::ToolOutput { .. }) {
                saw = true;
            }
        }
        assert!(saw);
    }

    #[test]
    fn only_posix_shells_run_commands() {
        assert!(is_posix_shell(Path::new("/bin/zsh")));
        assert!(is_posix_shell(Path::new("/usr/bin/bash")));
        assert!(!is_posix_shell(Path::new("/usr/bin/fish")));
        assert!(!is_posix_shell(Path::new("/opt/homebrew/bin/nu")));
    }

    #[test]
    fn routes_each_command_to_the_shell_that_can_run_it() {
        let host = if cfg!(windows) { ShellFamily::PowerShell } else { ShellFamily::Posix };
        assert_eq!(
            family_for("$json = '{\"text\":\"ah\"}'", host),
            if cfg!(windows) { ShellFamily::PowerShell } else { ShellFamily::Posix }
        );
        if cfg!(windows) {
            assert_eq!(family_for("echo %PATH%", host), ShellFamily::Cmd);
            assert_eq!(family_for("dir /b", host), ShellFamily::Cmd);
            assert_eq!(family_for("cargo test", host), ShellFamily::PowerShell);
            assert_eq!(rewrite_curl_wget("curl -I https://example.com"), "curl.exe -I https://example.com");
            assert_eq!(rewrite_curl_wget("curl.exe -I https://example.com"), "curl.exe -I https://example.com");
            assert!(rewrite_chains("echo a && echo b").contains("exit 1"));
            assert_eq!(rewrite_chains("echo 'a && b'"), "echo 'a && b'");
            let note = agent_note();
            assert!(note.contains("PowerShell"), "{note}");
            assert!(note.contains("Get-Content -Raw FILE"), "{note}");
            assert!(note.contains("curl.exe"), "{note}");
        } else {
            let note = agent_note();
            assert!(note.contains("POSIX shell"), "{note}");
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn powershell_variables_survive() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let output = run_command(
            "$name = 'serika-ok'; Write-Output $name",
            dir.path(),
            Duration::from_secs(30),
            &CancellationToken::new(),
            &tx,
            "t",
        )
        .await
        .unwrap();
        assert_eq!(output.exit_code, 0, "{}", output.output);
        assert!(output.output.contains("serika-ok"), "{}", output.output);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn and_and_chains_stop_on_failure_and_otherwise_continue() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let output = run_command(
            "Write-Output one && Write-Output serika-ok",
            dir.path(),
            Duration::from_secs(30),
            &CancellationToken::new(),
            &tx,
            "t",
        )
        .await
        .unwrap();
        assert_eq!(output.exit_code, 0, "{}", output.output);
        assert!(output.output.contains("one"), "{}", output.output);
        assert!(output.output.contains("serika-ok"), "{}", output.output);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_failed_program_keeps_its_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let output = run_command(
            "cmd.exe /d /c exit 3",
            dir.path(),
            Duration::from_secs(30),
            &CancellationToken::new(),
            &tx,
            "t",
        )
        .await
        .unwrap();
        assert_eq!(output.exit_code, 3, "{}", output.output);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_cmd_percent_variable_still_expands() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let output = run_command(
            "echo %SystemRoot%",
            dir.path(),
            Duration::from_secs(30),
            &CancellationToken::new(),
            &tx,
            "t",
        )
        .await
        .unwrap();
        assert_eq!(output.exit_code, 0, "{}", output.output);
        assert!(output.output.to_ascii_lowercase().contains("windows"), "{}", output.output);
        assert!(!output.output.contains("%SystemRoot%"), "{}", output.output);
    }
}
