mod chat;
mod complete;
mod editor;
mod highlight;
mod ipc;
mod markdown;
mod render;
mod run;
mod style;
mod tui;
mod turn;
mod voice;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serika_runtime::{Error, LoginOutcome, PermissionMode, Runtime};
use zeroize::Zeroize;

use crate::style::{s_amber, s_green, s_soft, Line, Style};
use crate::tui::Term;

#[derive(Parser)]
#[command(
    name = "serika",
    version,
    about = "Serika Code — fast native coding agent for your terminal and desktop"
)]
struct Cli {
    /// Model id from `serika models`. Defaults to your configured model or `local/workspace`.
    #[arg(long, global = true)]
    model: Option<String>,
    /// read_only, standard, restricted, or full
    #[arg(long, global = true)]
    permission: Option<String>,
    /// Project directory. Defaults to the current directory.
    #[arg(long, global = true)]
    project: Option<PathBuf>,
    /// Approve ordinary prompts. Destructive actions still ask when a terminal is attached.
    #[arg(long, global = true)]
    yes: bool,
    /// Continue this session id.
    #[arg(long, global = true)]
    session: Option<String>,
    /// Plain output without colours or boxes (also when NO_COLOR is set).
    #[arg(long, global = true)]
    no_color: bool,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Interactive session in the current project.
    Chat,
    /// Run one task and exit.
    Run { prompt: Vec<String> },
    /// Sign in, sign out, or show who is signed in.
    Auth {
        #[command(subcommand)]
        action: AuthCommand,
    },
    /// List models discovered from local engines, provider APIs, and Serika Cloud.
    Models,
    /// Show the account usage returned by Serika.
    Usage,
    /// Show or change configuration.
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
    /// Check the install, sign-in, and Serika connectivity.
    Doctor,
    /// Resume a session. With no id, resume the latest one in this project.
    Resume { id: Option<String> },
    /// List, rename, or delete local sessions.
    Sessions {
        #[command(subcommand)]
        action: SessionCommand,
    },
    /// Show the current git diff. `--ask` sends it to the agent in read-only mode.
    Review {
        #[arg(long)]
        ask: bool,
        focus: Vec<String>,
    },
    /// Inspect and manage Git version control, branches, and isolated worktrees.
    Git {
        #[command(subcommand)]
        action: GitCommand,
    },
    /// Check for updates or self-update Serika Code binaries from GitHub releases.
    Update {
        /// Only check if a newer release is available without installing.
        #[arg(long)]
        check: bool,
        /// Force reinstall even if the current version matches.
        #[arg(long)]
        force: bool,
    },
    /// Install Serika Code into the user PATH, create desktop shortcuts, or uninstall.
    Setup {
        /// Custom installation prefix directory.
        #[arg(long)]
        prefix: Option<PathBuf>,
        /// Do not modify the user PATH environment variable.
        #[arg(long)]
        no_path: bool,
        /// Do not create Start Menu / Desktop / Application shortcuts.
        #[arg(long)]
        no_shortcuts: bool,
        /// Uninstall Serika Code binaries and shortcuts.
        #[arg(long)]
        uninstall: bool,
        /// When uninstalling, also remove saved configuration and session database.
        #[arg(long)]
        purge: bool,
    },
    /// Launch the Qt desktop app.
    Desktop,
    /// Local speech-to-text and voice commands (`serika voice help`).
    Voice {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// JSON-lines host used by the Qt desktop. Not a user-facing command.
    Ipc,
    /// A task written directly after `serika`.
    #[command(external_subcommand)]
    Task(Vec<String>),
}

#[derive(Subcommand)]
enum GitCommand {
    /// Show structured repository branch, ahead/behind, and working tree status.
    Status,
    /// List local branches.
    Branches,
    /// Switch to a branch (or create one with `-b`).
    Checkout {
        branch: String,
        #[arg(short = 'b', long)]
        create: bool,
    },
    /// Stage a file or `--all` modified/untracked files.
    Stage {
        path: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Unstage a file or `--all` staged files.
    Unstage {
        path: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Commit staged changes (or `--all` modified files).
    Commit {
        #[arg(short, long)]
        message: String,
        #[arg(short, long)]
        all: bool,
    },
    /// Create an isolated git worktree for a branch.
    Worktree { branch: String },
    /// Push current branch to remote.
    Push,
    /// Pull latest changes (`--ff-only`).
    Pull,
}

#[derive(Subcommand)]
enum AuthCommand {
    Login,
    Logout,
    Status,
}

#[derive(Subcommand)]
enum ConfigCommand {
    Show,
    Path,
    Set { key: String, value: String },
}

#[derive(Subcommand)]
enum SessionCommand {
    List,
    Rename { id: String, title: Vec<String> },
    Delete { id: String },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let runtime = match Runtime::open() {
        Ok(runtime) => runtime,
        Err(err) => exit_error(err),
    };
    let term = Term::detect(cli.no_color);
    let code = match dispatch(runtime, cli, &term).await {
        Ok(code) => code,
        Err(err) => {
            term.eprint(&[render::error(&format!("serika: {err}"))]);
            err.exit_code()
        }
    };
    // A dev server or watcher the agent started does not outlive the CLI.
    serika_runtime::jobs::stop_all().await;
    std::process::exit(code);
}

async fn dispatch(runtime: Runtime, cli: Cli, term: &Term) -> serika_runtime::Result<i32> {
    let project = project_path(cli.project)?;
    let permission = match cli.permission {
        Some(value) => Some(
            PermissionMode::parse(&value)
                .ok_or_else(|| Error::msg("permission must be read_only, standard, restricted, or full"))?,
        ),
        None => None,
    };
    match cli.command {
        None | Some(Commands::Chat) => repl(&runtime, &project, cli.model, permission, cli.yes, cli.session, term).await,
        Some(Commands::Run { prompt }) | Some(Commands::Task(prompt)) => {
            let prompt = prompt.join(" ");
            let task = run::Task { project: &project, prompt: &prompt, model: cli.model, permission, yes: cli.yes, session: cli.session };
            run::run_once(&runtime, task, term).await
        }
        Some(Commands::Auth { action }) => auth(&runtime, action, term).await,
        Some(Commands::Models) => models(&runtime, term).await,
        Some(Commands::Usage) => usage(&runtime, term).await,
        Some(Commands::Config { action }) => config_cmd(&runtime, action),
        Some(Commands::Doctor) => doctor(&runtime, term).await,
        Some(Commands::Resume { id }) => {
            let id = match id.or(cli.session) {
                Some(id) => id,
                None => runtime
                    .sessions
                    .list(Some(&project))?
                    .into_iter()
                    .next()
                    .map(|session| session.id)
                    .ok_or_else(|| Error::msg("this project has no saved sessions"))?,
            };
            repl(&runtime, &project, cli.model, permission, cli.yes, Some(id), term).await
        }
        Some(Commands::Sessions { action }) => sessions(&runtime, &project, action, term),
        Some(Commands::Review { ask, focus }) => review(&runtime, &project, ask, &focus, cli.model, cli.yes, term).await,
        Some(Commands::Git { action }) => git_cmd(&runtime, &project, action, term).await,
        Some(Commands::Update { check, force }) => update_cmd(check, force, term).await,
        Some(Commands::Setup { prefix, no_path, no_shortcuts, uninstall, purge }) => {
            setup_cmd(&runtime, prefix, no_path, no_shortcuts, uninstall, purge)
        }
        Some(Commands::Desktop) => launch_desktop(&project, term),
        Some(Commands::Voice { args }) => voice::run(&runtime, args).await,
        Some(Commands::Ipc) => ipc::serve(runtime).await,
    }
}


fn project_path(project: Option<PathBuf>) -> serika_runtime::Result<PathBuf> {
    let path = project.unwrap_or(std::env::current_dir()?);
    if !path.is_dir() {
        return Err(Error::msg(format!("{} is not a directory", path.display())));
    }
    Ok(path)
}

async fn repl(
    runtime: &Runtime,
    project: &PathBuf,
    model: Option<String>,
    permission: Option<PermissionMode>,
    yes: bool,
    session: Option<String>,
    term: &Term,
) -> serika_runtime::Result<i32> {
    if !std::io::stdin().is_terminal() {
        return Err(Error::msg("no task was given and stdin is not a terminal"));
    }
    chat::run(runtime, project, model, permission, yes, session, *term).await
}

async fn auth(runtime: &Runtime, action: AuthCommand, term: &Term) -> serika_runtime::Result<i32> {
    match action {
        AuthCommand::Status => match runtime.signed_in()? {
            Some(session) => {
                println!(
                    "{} signed in as {} ({})",
                    term.green("●"),
                    term.bold(&session.username),
                    if session.is_premium { "premium" } else { "free" }
                );
                Ok(0)
            }
            None => {
                println!("not signed in (using local workspace / direct provider keys)");
                Ok(3)
            }
        },
        AuthCommand::Logout => {
            runtime.logout().await?;
            println!("signed out");
            Ok(0)
        }
        AuthCommand::Login => login(runtime).await,
    }
}

pub(crate) async fn login(runtime: &Runtime) -> serika_runtime::Result<i32> {
    if !std::io::stdin().is_terminal() {
        return Err(Error::msg("serika auth login needs a terminal"));
    }
    println!("Sign in to Serika Accounts");
    println!("1  password");
    println!("2  email link");
    eprint!("choice [1]: ");
    let _ = std::io::stdout().flush();
    let mut choice = String::new();
    std::io::stdin().read_line(&mut choice)?;
    if choice.trim() == "2" {
        return magic_login(runtime).await;
    }
    eprint!("email: ");
    let _ = std::io::stdout().flush();
    let mut email = String::new();
    std::io::stdin().read_line(&mut email)?;
    let mut password = rpassword::prompt_password("password: ").map_err(|err| Error::msg(err.to_string()))?;
    let outcome = runtime.login_password(email.trim(), &password, None).await?;
    password.zeroize();
    finish_factor(runtime, outcome, true, email.trim()).await
}

async fn magic_login(runtime: &Runtime) -> serika_runtime::Result<i32> {
    eprint!("email: ");
    let _ = std::io::stdout().flush();
    let mut email = String::new();
    std::io::stdin().read_line(&mut email)?;
    let message = runtime.request_magic_link(email.trim()).await?;
    println!("{message}");
    println!("Paste the token from the link (the part after /magic/).");
    eprint!("token: ");
    let _ = std::io::stdout().flush();
    let mut token = String::new();
    std::io::stdin().read_line(&mut token)?;
    let outcome = runtime.consume_magic_link(token.trim(), None).await?;
    finish_factor(runtime, outcome, false, token.trim()).await
}

async fn finish_factor(
    runtime: &Runtime,
    outcome: LoginOutcome,
    password_flow: bool,
    secret: &str,
) -> serika_runtime::Result<i32> {
    match outcome {
        LoginOutcome::SignedIn(session) => {
            println!("signed in as {}", session.username);
            Ok(0)
        }
        LoginOutcome::NeedsSecondFactor { message } => {
            println!("{message}");
            let code = rpassword::prompt_password("authentication code: ").map_err(|err| Error::msg(err.to_string()))?;
            let outcome = if password_flow {
                let mut password =
                    rpassword::prompt_password("password again: ").map_err(|err| Error::msg(err.to_string()))?;
                let outcome = runtime.login_password(secret, &password, Some(code.trim())).await?;
                password.zeroize();
                outcome
            } else {
                runtime.consume_magic_link(secret, Some(code.trim())).await?
            };
            match outcome {
                LoginOutcome::SignedIn(session) => {
                    println!("signed in as {}", session.username);
                    Ok(0)
                }
                LoginOutcome::NeedsSecondFactor { message } => Err(Error::Auth(message)),
            }
        }
    }
}

async fn models(runtime: &Runtime, term: &Term) -> serika_runtime::Result<i32> {
    let report = serika_runtime::providers::discover_all_models(runtime.client.http(), &runtime.config).await;
    println!("\n  {}", term.bold("Local Workspace & Local Engines (No API Key Required)"));
    for model in report.models.iter().filter(|m| m.provider.as_deref() == Some("local")) {
        print_model(term, model);
    }
    let api_models: Vec<_> = report.models.iter().filter(|m| m.provider.as_deref() != Some("local")).collect();
    if !api_models.is_empty() {
        println!("\n  {}", term.bold("Live Provider API Endpoints (/v1/models · /v1beta/models)"));
        for model in api_models {
            print_model(term, model);
        }
    }
    if let Ok(catalog) = runtime.models().await {
        println!("\n  {}", term.bold("Serika Cloud (Free)"));
        for model in &catalog.free {
            print_model(term, model);
        }
        println!("\n  {}", term.bold("Serika Cloud (Premium)"));
        for model in &catalog.premium {
            print_model(term, model);
        }
    }
    println!();
    Ok(0)
}

fn print_model(term: &Term, model: &serika_runtime::ChatModel) {
    let mult = model.usage_multiplier.map(|value| format!("  ×{value}")).unwrap_or_default();
    let mark = if model.is_default { format!("  {}", term.green("default")) } else { String::new() };
    let id = format!("{:<38}", model.id);
    println!("  {} {}{}{}", term.accent(&id), model.name, term.dim(&mult), mark);
}

async fn usage(runtime: &Runtime, term: &Term) -> serika_runtime::Result<i32> {
    let snapshot = runtime.usage().await?;
    println!("  {} {}", term.accent("•"), snapshot.summary_line());
    if let Some(plan) = &snapshot.plan {
        if let Some(offer) = &plan.reset_offer {
            if let Some(url) = &offer.url {
                print!("  weekly reset: {url}");
                if let Some(price) = &offer.price {
                    print!(" ({price})");
                }
                println!();
            }
        }
        if plan.byok == Some(true) {
            println!("  {}", term.dim("bring-your-own-key is enabled on this account; those requests are not metered"));
        }
    }
    Ok(0)
}

fn config_cmd(runtime: &Runtime, action: ConfigCommand) -> serika_runtime::Result<i32> {
    match action {
        ConfigCommand::Path => {
            println!("{}", runtime.paths.config_file.display());
            Ok(0)
        }
        ConfigCommand::Show => {
            println!("{}", serde_json::to_string_pretty(&runtime.config)?);
            Ok(0)
        }
        ConfigCommand::Set { key, value } => {
            let mut config = runtime.config.clone();
            config.set_field(&key, &value)?;
            config.save(&runtime.paths.config_file)?;
            println!("saved {key}");
            Ok(0)
        }
    }
}

/// The doctor report as lines with a mark per check.
pub(crate) fn doctor_lines(report: &serika_runtime::DoctorReport) -> Vec<Line> {
    let mut lines = vec![Line::styled("Serika Code environment check", style::s_bold())];
    for line in report.render().lines() {
        let (mark, st) = if line.starts_with("ok ") || line.contains("[ok]") {
            ("✓ ", s_green())
        } else if line.starts_with("warn") || line.contains("[warn]") {
            ("▲ ", s_amber())
        } else {
            ("• ", s_soft())
        };
        lines.push(Line::styled(format!("  {mark}"), st).with(style::clean(line), Style::new()));
    }
    lines.push(Line::new());
    lines
}

async fn doctor(runtime: &Runtime, term: &Term) -> serika_runtime::Result<i32> {
    let report = runtime.doctor().await?;
    if term.out_paint().is_plain() {
        print!("{}", report.render());
    } else {
        println!();
        term.print(&doctor_lines(&report));
    }
    Ok(if report.ok() { 0 } else { 1 })
}

fn sessions(runtime: &Runtime, project: &PathBuf, action: SessionCommand, term: &Term) -> serika_runtime::Result<i32> {
    match action {
        SessionCommand::List => {
            let list = runtime.sessions.list(Some(project))?;
            if list.is_empty() {
                println!("no sessions in {}", project.display());
                return Ok(0);
            }
            for session in list {
                println!("  {}  {}  {}", term.accent(&session.id), term.dim(&session.permission), session.title);
            }
            Ok(0)
        }
        SessionCommand::Rename { id, title } => {
            runtime.sessions.rename(&id, &title.join(" "))?;
            println!("renamed");
            Ok(0)
        }
        SessionCommand::Delete { id } => {
            runtime.sessions.delete(&id)?;
            println!("deleted");
            Ok(0)
        }
    }
}

async fn review(
    runtime: &Runtime,
    project: &PathBuf,
    ask: bool,
    focus: &[String],
    model: Option<String>,
    yes: bool,
    term: &Term,
) -> serika_runtime::Result<i32> {
    let status = serika_runtime::gitinfo::status(project).await?;
    let diff = serika_runtime::gitinfo::diff(project, None).await?;
    println!("{status}\n");
    if diff.trim().is_empty() || diff.contains("not a git") || term.out_paint().is_plain() {
        println!("{diff}");
    } else {
        term.print(&render::full_diff(&diff, term.width().saturating_sub(1)));
    }
    if !ask {
        return Ok(0);
    }
    let focus = if focus.is_empty() {
        "Review the current git diff. Point out bugs and missing tests. Do not edit files.".to_string()
    } else {
        format!("Review the current git diff with this focus: {}. Do not edit files.", focus.join(" "))
    };
    run::run_once(
        runtime,
        run::Task { project, prompt: &focus, model, permission: Some(PermissionMode::ReadOnly), yes, session: None },
        term,
    )
    .await
}

async fn git_cmd(runtime: &Runtime, project: &PathBuf, action: GitCommand, term: &Term) -> serika_runtime::Result<i32> {
    use serika_runtime::gitinfo;
    match action {
        GitCommand::Status => {
            let snap = gitinfo::snapshot(project).await?;
            if !snap.is_repo {
                println!("{} is not a git repository", project.display());
                return Ok(1);
            }
            println!(
                "  {} {}  {}",
                term.dim("branch:"),
                term.accent(&snap.branch),
                term.dim(&format!("(ahead {}, behind {})", snap.ahead, snap.behind))
            );
            if snap.entries.is_empty() {
                println!("  {} working tree clean", term.green("✔"));
            } else {
                for entry in &snap.entries {
                    let state = if entry.staged && entry.has_unstaged_changes() {
                        "staged+modified"
                    } else if entry.staged {
                        "staged"
                    } else if entry.untracked {
                        "untracked"
                    } else {
                        "modified"
                    };
                    let badge = if entry.staged {
                        term.green(&format!("[{}]", entry.badge()))
                    } else {
                        term.amber(&format!("[{}]", entry.badge()))
                    };
                    println!("  {badge} {:<15} {}", term.dim(state), entry.path);
                }
            }
            Ok(0)
        }
        GitCommand::Branches => {
            let snap = gitinfo::snapshot(project).await?;
            for b in snap.branches {
                if b == snap.branch {
                    println!("* {}", term.accent(&b));
                } else {
                    println!("  {b}");
                }
            }
            Ok(0)
        }
        GitCommand::Checkout { branch, create } => {
            println!("{}", gitinfo::checkout_branch(project, &branch, create).await?);
            Ok(0)
        }
        GitCommand::Stage { path, all } => {
            let out = if all {
                gitinfo::stage_all(project).await?
            } else if let Some(path) = path {
                gitinfo::stage_file(project, &path).await?
            } else {
                return Err(Error::msg("pass a file path or --all"));
            };
            println!("{out}");
            Ok(0)
        }
        GitCommand::Unstage { path, all } => {
            let out = if all {
                gitinfo::unstage_all(project).await?
            } else if let Some(path) = path {
                gitinfo::unstage_file(project, &path).await?
            } else {
                return Err(Error::msg("pass a file path or --all"));
            };
            println!("{out}");
            Ok(0)
        }
        GitCommand::Commit { message, all } => {
            let out = if all { gitinfo::commit_all(project, &message).await? } else { gitinfo::commit_staged(project, &message).await? };
            println!("{out}");
            Ok(0)
        }
        GitCommand::Worktree { branch } => {
            let wt = gitinfo::create_worktree(project, &runtime.paths.worktrees_dir(), &branch).await?;
            println!("created worktree at {}", wt.display());
            Ok(0)
        }
        GitCommand::Push => {
            println!("{}", gitinfo::push(project).await?);
            Ok(0)
        }
        GitCommand::Pull => {
            println!("{}", gitinfo::pull(project).await?);
            Ok(0)
        }
    }
}

async fn update_cmd(check: bool, force: bool, term: &Term) -> serika_runtime::Result<i32> {
    use serika_runtime::updater::{self, InstallKind};
    let info = updater::check_for_update().await?;
    println!("  {} {}", term.dim("current version :"), info.current_version);
    println!("  {} {} ({})", term.dim("latest version  :"), term.accent(&info.latest_version), info.tag_name);
    if !info.notes.trim().is_empty() {
        println!("  {} {}", term.dim("notes           :"), info.notes.lines().next().unwrap_or(""));
    }
    let kind = updater::install_kind();
    if check {
        if info.update_available {
            match &kind {
                InstallKind::Standalone | InstallKind::AppImage(_) => {
                    println!("update available: run `serika update` to install {}", info.tag_name)
                }
                _ => println!("update available: {} ({})", info.tag_name, info.release_url),
            }
        } else {
            println!("up to date");
        }
        return Ok(0);
    }
    if !info.update_available && !force {
        println!("Serika Code {} is already up to date.", info.current_version);
        return Ok(0);
    }
    match &kind {
        // A signed app bundle cannot rewrite its own files, and a package manager owns its
        // files: both get the new release from the download page instead.
        InstallKind::MacAppBundle(bundle) => {
            let file = updater::dmg_asset(&info).map(|a| a.name.clone()).unwrap_or_else(|| "the .dmg".to_string());
            println!("This copy of serika is inside {}, which updates as a whole.", bundle.display());
            println!("Download {file} from {} and drag Serika Code to Applications to replace it.", info.release_url);
            if std::io::stdout().is_terminal() && updater::open_in_browser(&info.release_url) {
                println!("Opened the download page.");
            }
            return Ok(0);
        }
        InstallKind::SystemPackage(path) => {
            println!("{} was installed by a package manager.", path.display());
            println!(
                "Download the new package from {} (for the .deb: sudo apt install ./serika-code_{}_amd64.deb).",
                info.release_url, info.latest_version
            );
            if std::io::stdout().is_terminal() && updater::open_in_browser(&info.release_url) {
                println!("Opened the download page.");
            }
            return Ok(0);
        }
        InstallKind::AppImage(image) => println!("downloading the new AppImage for {}...", image.display()),
        InstallKind::Standalone => println!("downloading {}...", info.asset_name),
    }
    let outcome = updater::install_update(&info, None, force).await?;
    println!(
        "updated {} -> {} in {} ({}){}",
        outcome.previous_version,
        outcome.installed_version,
        outcome.install_dir.display(),
        outcome.updated_binaries.join(", "),
        if outcome.sha256_verified { " [SHA-256 verified]" } else { "" }
    );
    Ok(0)
}

fn setup_cmd(
    runtime: &Runtime,
    prefix: Option<PathBuf>,
    no_path: bool,
    no_shortcuts: bool,
    uninstall: bool,
    purge: bool,
) -> serika_runtime::Result<i32> {
    if uninstall {
        let removed = serika_runtime::setup::uninstall_system(&runtime.paths, prefix.as_deref(), purge)?;
        if removed.is_empty() {
            println!("nothing to remove");
        } else {
            for item in removed {
                println!("removed {item}");
            }
        }
        return Ok(0);
    }
    let report = serika_runtime::setup::install_system(
        &runtime.paths,
        &serika_runtime::setup::SetupOptions { prefix, add_to_path: !no_path, create_shortcuts: !no_shortcuts },
    )?;
    print!("{}", report.render());
    Ok(0)
}

fn launch_desktop(project: &PathBuf, term: &Term) -> serika_runtime::Result<i32> {
    // Through symlinks on Unix: the .deb's /usr/bin/serika points into /opt/serika-code/bin.
    let exe_dir = std::env::current_exe()
        .ok()
        .map(|p| if cfg!(unix) { std::fs::canonicalize(&p).unwrap_or(p) } else { p })
        .and_then(|p| p.parent().map(PathBuf::from));

    #[cfg(target_os = "macos")]
    {
        if let Some(bundle) = find_mac_app(exe_dir.as_deref()) {
            // LaunchServices starts the app (Dock icon, focus, one menu bar). `open` drops the
            // working folder, so the project goes along as an argument.
            let status = std::process::Command::new("open")
                .arg("-n")
                .arg("-a")
                .arg(&bundle)
                .arg("--args")
                .arg(std::path::absolute(project).unwrap_or_else(|_| project.clone()))
                .status()
                .map_err(|err| Error::msg(format!("could not run `open`: {err}")))?;
            if !status.success() {
                return Err(Error::msg(format!("could not open {}", bundle.display())));
            }
            println!("{} started Serika Code desktop in {}", term.green("●"), project.display());
            return Ok(0);
        }
    }

    let candidate = find_desktop_binary(exe_dir.as_deref()).ok_or_else(|| {
        Error::msg(format!(
            "the Serika Code desktop app is not installed. {}",
            if cfg!(target_os = "macos") {
                "Install Serika Code.app from the .dmg on https://github.com/serika-dev/serika-code/releases"
            } else if cfg!(windows) {
                "Install it with the setup .exe from https://github.com/serika-dev/serika-code/releases"
            } else {
                "Install the AppImage or the .deb from https://github.com/serika-dev/serika-code/releases"
            }
        ))
    })?;

    let mut command = std::process::Command::new(&candidate);
    command.current_dir(project);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group and no terminal streams, so closing this terminal does not
        // take the window down with it.
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);
    }
    command
        .spawn()
        .map_err(|err| Error::msg(format!("could not start the Qt desktop ({}): {err}", candidate.display())))?;
    println!("{} started Serika Code desktop in {}", term.green("●"), project.display());
    Ok(0)
}

/// The installed `Serika Code.app`: the bundle this serika lives in, then /Applications and
/// ~/Applications, then a build in a source checkout.
#[cfg(target_os = "macos")]
fn find_mac_app(exe_dir: Option<&std::path::Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = exe_dir {
        // <bundle>/Contents/MacOS/serika
        if let Some(bundle) = dir.parent().and_then(|c| c.parent()) {
            if bundle.extension().is_some_and(|e| e == "app") {
                candidates.push(bundle.to_path_buf());
            }
        }
    }
    candidates.push(PathBuf::from("/Applications/Serika Code.app"));
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join("Applications").join("Serika Code.app"));
    }
    if let Some(dir) = exe_dir {
        candidates.push(dir.join("..").join("..").join("dist").join("Serika Code.app"));
        candidates.push(dir.join("..").join("..").join("qt").join("serika-code").join("build").join("serika-code.app"));
    }
    candidates.push(PathBuf::from("qt/serika-code/build/serika-code.app"));
    // The Qt app, not the small launcher `serika setup` makes for the older desktop.
    candidates.into_iter().find(|app| app.join("Contents").join("MacOS").join("serika-code").is_file())
}

/// The Qt desktop executable on Windows and Linux (and macOS builds without a bundle).
fn find_desktop_binary(exe_dir: Option<&std::path::Path>) -> Option<PathBuf> {
    let bin_name = if cfg!(windows) { "serika-code.exe" } else { "serika-code" };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = exe_dir {
        // Installed: <root>/bin/serika with <root>/app/serika-code (`serika setup`), or both in one
        // folder (the Windows installer, the .deb's /opt/serika-code/bin, an AppImage).
        candidates.push(dir.join("..").join("app").join(bin_name));
        candidates.push(dir.join(bin_name));
        // Source checkout: target/<profile>/serika with the packaged or built Qt app.
        candidates.push(dir.join("..").join("..").join("dist").join("serika-code").join(bin_name));
        candidates.push(dir.join("..").join("..").join("qt").join("serika-code").join("build").join(bin_name));
    }
    candidates.push(PathBuf::from("qt/serika-code/build").join(bin_name));
    if cfg!(all(unix, not(target_os = "macos"))) {
        candidates.push(PathBuf::from("/opt/serika-code/bin/serika-code"));
    }
    if let Some(found) = candidates.into_iter().find(|path| path.is_file()) {
        return Some(found);
    }
    // On PATH: the .deb's /usr/bin/serika-code, or an AppImage installed as serika-code.
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let path = dir.join(bin_name);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    if cfg!(all(unix, not(target_os = "macos"))) {
        return newest_appimage();
    }
    None
}

/// The newest `serika-code-*.AppImage` in the places people keep AppImages.
fn newest_appimage() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for dir in [home.join("Applications"), home.join(".local").join("bin"), home.join("Downloads"), home.join("bin")] {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("serika-code") && name.ends_with(".appimage") {
                let modified = entry.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
                found.push((modified, entry.path()));
            }
        }
    }
    found.into_iter().max_by_key(|(time, _)| *time).map(|(_, path)| path)
}

fn exit_error(err: Error) -> ! {
    eprintln!("serika: {err}");
    std::process::exit(err.exit_code());
}
