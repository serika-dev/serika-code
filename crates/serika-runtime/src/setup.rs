use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::client::VERSION;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::paths::AppPaths;
use crate::updater::replace_binary;

#[derive(Debug, Clone)]
pub struct SetupOptions {
    pub prefix: Option<PathBuf>,
    pub add_to_path: bool,
    pub create_shortcuts: bool,
}

impl Default for SetupOptions {
    fn default() -> Self {
        Self {
            prefix: None,
            add_to_path: true,
            create_shortcuts: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupReport {
    pub install_root: PathBuf,
    pub bin_dir: PathBuf,
    pub installed_binaries: Vec<PathBuf>,
    pub path_updated: bool,
    pub shortcuts_created: Vec<PathBuf>,
    pub notes: Vec<String>,
}

impl SetupReport {
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("Serika Code {VERSION} setup complete\n"));
        out.push_str(&format!("  install root : {}\n", self.install_root.display()));
        out.push_str(&format!("  bin dir      : {}\n", self.bin_dir.display()));
        for bin in &self.installed_binaries {
            out.push_str(&format!("  binary       : {}\n", bin.display()));
        }
        for sc in &self.shortcuts_created {
            out.push_str(&format!("  shortcut     : {}\n", sc.display()));
        }
        if self.path_updated {
            out.push_str("  PATH         : updated (open a new terminal to use `serika`)\n");
        }
        for note in &self.notes {
            out.push_str(&format!("  note         : {note}\n"));
        }
        out
    }
}

pub fn default_install_root() -> Result<PathBuf> {
    if cfg!(windows) {
        let local = dirs::data_local_dir()
            .or_else(dirs::home_dir)
            .ok_or_else(|| Error::msg("could not resolve local app data directory"))?;
        Ok(local.join("Programs").join("Serika Code"))
    } else {
        let home = dirs::home_dir().ok_or_else(|| Error::msg("could not resolve home directory"))?;
        Ok(home.join(".local"))
    }
}

pub fn install_system(paths: &AppPaths, opts: &SetupOptions) -> Result<SetupReport> {
    paths.ensure()?;
    if !paths.config_file.exists() {
        Config::default().save(&paths.config_file)?;
    }

    let install_root = match &opts.prefix {
        Some(p) => p.clone(),
        None => default_install_root()?,
    };
    let bin_dir = install_root.join("bin");
    std::fs::create_dir_all(&bin_dir)?;

    let current_exe = std::env::current_exe()?;
    let source_dir = current_exe
        .parent()
        .ok_or_else(|| Error::msg("could not resolve executable directory"))?;

    let bin_names: &[&str] = if cfg!(windows) {
        &["serika.exe", "serika-desktop.exe"]
    } else {
        &["serika", "serika-desktop"]
    };

    let mut installed_binaries = Vec::new();
    let mut notes = Vec::new();

    for &name in bin_names {
        let src = source_dir.join(name);
        if src.exists() {
            let dst = bin_dir.join(name);
            let same = dunce::canonicalize(&src).ok() == dunce::canonicalize(&dst).ok();
            if !same {
                replace_binary(&src, &dst)?;
            }
            installed_binaries.push(dst);
        }
    }

    // If invoked from a single binary whose sibling wasn't built yet, ensure at least current_exe is installed
    if installed_binaries.is_empty() {
        if let Some(name) = current_exe.file_name().and_then(|n| n.to_str()) {
            let dst = bin_dir.join(name);
            let same = dunce::canonicalize(&current_exe).ok() == dunce::canonicalize(&dst).ok();
            if !same {
                replace_binary(&current_exe, &dst)?;
            }
            installed_binaries.push(dst);
        }
    }

    match install_qt_app(&install_root, source_dir) {
        Ok(Some(app)) => installed_binaries.push(app),
        Ok(None) => {}
        Err(err) => notes.push(format!("could not install the Qt app: {err}")),
    }

    let path_updated = if opts.add_to_path {
        ensure_in_user_path(&bin_dir).unwrap_or_else(|err| {
            notes.push(format!("could not update PATH automatically: {err}"));
            false
        })
    } else {
        false
    };

    let mut shortcuts_created = Vec::new();
    if opts.create_shortcuts {
        match create_platform_shortcuts(&install_root, &bin_dir) {
            Ok(list) => shortcuts_created.extend(list),
            Err(err) => notes.push(format!("shortcut creation note: {err}")),
        }
    }

    Ok(SetupReport {
        install_root,
        bin_dir,
        installed_binaries,
        path_updated,
        shortcuts_created,
        notes,
    })
}

fn qt_app_exe_name() -> &'static str {
    if cfg!(windows) {
        "serika-code.exe"
    } else {
        "serika-code"
    }
}

/// Folder that `scripts/package-qt.ps1` produces: the Qt app plus the Qt libraries it needs.
fn find_packaged_qt_app(source_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        source_dir.join("serika-code"),
        source_dir.join("..").join("..").join("dist").join("serika-code"),
    ];
    candidates
        .into_iter()
        .find(|dir| dir.join(qt_app_exe_name()).is_file())
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Copy the packaged Qt desktop to `<install>/app`. It runs its own copy of `serika`
/// next to it, so the folder stands alone.
fn install_qt_app(install_root: &Path, source_dir: &Path) -> Result<Option<PathBuf>> {
    let Some(packaged) = find_packaged_qt_app(source_dir) else {
        return Ok(None);
    };
    let target = install_root.join("app");
    if dunce::canonicalize(&packaged).ok() != dunce::canonicalize(&target).ok() {
        if target.exists() {
            std::fs::remove_dir_all(&target)?;
        }
        copy_dir(&packaged, &target)?;
    }
    let cli = source_dir.join(if cfg!(windows) { "serika.exe" } else { "serika" });
    if cli.is_file() {
        std::fs::copy(&cli, target.join(cli.file_name().unwrap_or_default()))?;
    }
    Ok(Some(target.join(qt_app_exe_name())))
}

pub fn uninstall_system(
    paths: &AppPaths,
    prefix: Option<&Path>,
    purge_data: bool,
) -> Result<Vec<String>> {
    let install_root = match prefix {
        Some(p) => p.to_path_buf(),
        None => default_install_root()?,
    };
    let bin_dir = install_root.join("bin");
    let mut removed = Vec::new();

    for name in [
        "serika.exe",
        "serika-desktop.exe",
        "serika.old.exe",
        "serika-desktop.old.exe",
        "serika",
        "serika-desktop",
        "serika.old",
        "serika-desktop.old",
    ] {
        let p = bin_dir.join(name);
        if p.exists() && std::fs::remove_file(&p).is_ok() {
            removed.push(p.display().to_string());
        }
    }

    let app_dir = install_root.join("app");
    if app_dir.exists() && std::fs::remove_dir_all(&app_dir).is_ok() {
        removed.push(app_dir.display().to_string());
    }

    if prefix.is_none() {
        remove_platform_shortcuts(&mut removed);
    }

    if purge_data {
        if paths.home.exists() && std::fs::remove_dir_all(&paths.home).is_ok() {
            removed.push(paths.home.display().to_string());
        }
        if paths.data_dir.exists() && std::fs::remove_dir_all(&paths.data_dir).is_ok() {
            removed.push(paths.data_dir.display().to_string());
        }
    }

    Ok(removed)
}

fn ensure_in_user_path(bin_dir: &Path) -> Result<bool> {
    let bin_str = bin_dir.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        let script = format!(
            "$target = '{}'; \
             $cur = [Environment]::GetEnvironmentVariable('Path', 'User'); \
             if (-not $cur) {{ $cur = '' }}; \
             $parts = $cur -split ';' | Where-Object {{ $_ -ne '' }}; \
             if ($parts -notcontains $target) {{ \
               $new = ($parts + $target) -join ';'; \
               [Environment]::SetEnvironmentVariable('Path', $new, 'User'); \
               Write-Output 'UPDATED' \
             }} else {{ \
               Write-Output 'ALREADY' \
             }}",
            bin_str.replace('\'', "''")
        );
        let output = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Ok(stdout.contains("UPDATED"));
    }
    #[cfg(not(windows))]
    {
        let home = dirs::home_dir().ok_or_else(|| Error::msg("could not resolve HOME"))?;
        let export_line = format!("\n# Serika Code\nexport PATH=\"{bin_str}:$PATH\"\n");
        // Terminal.app starts login shells, so bash on macOS reads .bash_profile, not .bashrc.
        let mut files = vec![".bashrc", ".zshrc", ".profile"];
        if cfg!(target_os = "macos") {
            files.push(".bash_profile");
        }
        // A fresh Mac has none of these: zsh is the default shell and ~/.zshrc does not exist
        // yet. Start the file for the user's own shell instead of changing nothing.
        let shell = std::env::var("SHELL").unwrap_or_default();
        let shell_name = Path::new(&shell).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        if !files.iter().any(|rc| home.join(rc).exists()) {
            let own = match shell_name.as_str() {
                "zsh" => ".zshrc",
                "bash" if cfg!(target_os = "macos") => ".bash_profile",
                "bash" => ".bashrc",
                _ => ".profile",
            };
            std::fs::write(home.join(own), "")?;
        }
        let mut updated = false;
        for rc in files {
            let rc_path = home.join(rc);
            if rc_path.exists() {
                let content = std::fs::read_to_string(&rc_path).unwrap_or_default();
                if !content.contains(&bin_str) {
                    let mut next = content;
                    next.push_str(&export_line);
                    std::fs::write(&rc_path, next)?;
                    updated = true;
                }
            }
        }
        // fish reads none of the files above.
        if shell_name == "fish" {
            let conf = home.join(".config").join("fish").join("conf.d");
            let file = conf.join("serika-code.fish");
            if !file.exists() {
                std::fs::create_dir_all(&conf)?;
                std::fs::write(&file, format!("# Serika Code\nfish_add_path --global --move \"{bin_str}\"\n"))?;
                updated = true;
            }
        }
        Ok(updated)
    }
}

/// The real Qt app bundle on macOS (from the .dmg), wherever it was dragged to.
#[cfg(target_os = "macos")]
fn installed_mac_app() -> Option<PathBuf> {
    let mut candidates = vec![PathBuf::from("/Applications/Serika Code.app")];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join("Applications").join("Serika Code.app"));
    }
    candidates.into_iter().find(|app| app.join("Contents").join("MacOS").join("serika-code").is_file())
}

fn create_platform_shortcuts(install_root: &Path, bin_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut created = Vec::new();
    #[cfg(windows)]
    {
        let qt_exe = install_root.join("app").join(qt_app_exe_name());
        let desktop_exe = bin_dir.join("serika-desktop.exe");
        let cli_exe = bin_dir.join("serika.exe");
        let target_exe = if qt_exe.exists() {
            &qt_exe
        } else if desktop_exe.exists() {
            &desktop_exe
        } else {
            &cli_exe
        };
        let default_work_dir = dirs::home_dir().unwrap_or_else(|| bin_dir.to_path_buf());
        if let Some(appdata) = dirs::data_dir() {
            let start_menu = appdata
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs");
            if start_menu.is_dir() {
                let lnk = start_menu.join("Serika Code.lnk");
                if create_windows_shortcut(target_exe, &lnk, &default_work_dir).is_ok() {
                    created.push(lnk);
                }
            }
        }
        if let Some(desktop) = dirs::desktop_dir() {
            let lnk = desktop.join("Serika Code.lnk");
            if create_windows_shortcut(target_exe, &lnk, &default_work_dir).is_ok() {
                created.push(lnk);
            }
        }
        let _ = register_windows_uninstall(install_root, &cli_exe, target_exe);
    }
    #[cfg(target_os = "macos")]
    {
        // A small launcher bundle for the older desktop, only when the real app from the .dmg
        // is not installed: writing it over Serika Code.app would break that app's signature.
        let _ = install_root;
        if let (None, Some(home)) = (installed_mac_app(), dirs::home_dir()) {
            let app_bundle = home.join("Applications").join("Serika Code.app");
            let contents = app_bundle.join("Contents");
            let macos_dir = contents.join("MacOS");
            let desktop_src = bin_dir.join("serika-desktop");
            if desktop_src.exists() {
                std::fs::create_dir_all(&macos_dir)?;
                let plist = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                     <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                     <plist version=\"1.0\">\n\
                     <dict>\n\
                       <key>CFBundleExecutable</key><string>serika-desktop</string>\n\
                       <key>CFBundleIdentifier</key><string>dev.serika.code</string>\n\
                       <key>CFBundleName</key><string>Serika Code</string>\n\
                       <key>CFBundleShortVersionString</key><string>{VERSION}</string>\n\
                       <key>CFBundlePackageType</key><string>APPL</string>\n\
                       <key>NSHighResolutionCapable</key><true/>\n\
                     </dict>\n\
                     </plist>\n"
                );
                std::fs::write(contents.join("Info.plist"), plist)?;
                replace_binary(&desktop_src, &macos_dir.join("serika-desktop"))?;
                created.push(app_bundle);
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // The .deb installs its own menu entry with this file name; one in ~/.local would hide it.
        let system_entry = ["/usr/share/applications/serika-code.desktop", "/usr/local/share/applications/serika-code.desktop"]
            .iter()
            .any(|p| Path::new(p).exists());
        let qt_app = install_root.join("app").join(qt_app_exe_name());
        let (exec_path, wm_class) = if qt_app.is_file() {
            (qt_app, "serika-code")
        } else {
            (bin_dir.join("serika-desktop"), "serika-desktop")
        };
        if let (false, true, Some(data_dir)) = (system_entry, exec_path.is_file(), dirs::data_local_dir()) {
            let apps = data_dir.join("applications");
            std::fs::create_dir_all(&apps)?;
            let desktop_file = apps.join("serika-code.desktop");
            let entry = format!(
                "[Desktop Entry]\n\
                 Type=Application\n\
                 Name=Serika Code\n\
                 Comment=Native AI coding agent for the Serika ecosystem\n\
                 Exec=\"{}\" %U\n\
                 Terminal=false\n\
                 Categories=Development;IDE;\n\
                 StartupWMClass={wm_class}\n",
                exec_path.display()
            );
            std::fs::write(&desktop_file, entry)?;
            created.push(desktop_file);
        }
    }
    Ok(created)
}

#[cfg(windows)]
fn create_windows_shortcut(target: &Path, lnk: &Path, working_dir: &Path) -> Result<()> {
    let script = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $s = $ws.CreateShortcut('{}'); \
         $s.TargetPath = '{}'; \
         $s.WorkingDirectory = '{}'; \
         $s.IconLocation = '{},0'; \
         $s.Description = 'Serika Code — Native AI coding agent'; \
         $s.Save()",
        lnk.display().to_string().replace('\'', "''"),
        target.display().to_string().replace('\'', "''"),
        working_dir.display().to_string().replace('\'', "''"),
        target.display().to_string().replace('\'', "''")
    );
    let status = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .status()?;
    if !status.success() {
        return Err(Error::msg("WScript.Shell shortcut creation returned non-zero"));
    }
    Ok(())
}

#[cfg(windows)]
fn register_windows_uninstall(install_root: &Path, cli_exe: &Path, app_exe: &Path) -> Result<()> {
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\SerikaCode";
    let uninstall_cmd = format!("\"{}\" setup --uninstall", cli_exe.display());
    let icon = format!("{},0", app_exe.display());
    for (name, val) in [
        ("DisplayName", "Serika Code"),
        ("DisplayVersion", VERSION),
        ("Publisher", "Serika"),
        ("InstallLocation", &install_root.display().to_string()),
        ("UninstallString", &uninstall_cmd),
        ("DisplayIcon", &icon),
    ] {
        let _ = Command::new("reg")
            .args(["add", key, "/v", name, "/t", "REG_SZ", "/d", val, "/f"])
            .output();
    }
    Ok(())
}

fn remove_platform_shortcuts(removed: &mut Vec<String>) {
    #[cfg(windows)]
    {
        if let Some(appdata) = dirs::data_dir() {
            let start_lnk = appdata
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Serika Code.lnk");
            if start_lnk.exists() && std::fs::remove_file(&start_lnk).is_ok() {
                removed.push(start_lnk.display().to_string());
            }
        }
        if let Some(desktop) = dirs::desktop_dir() {
            let desk_lnk = desktop.join("Serika Code.lnk");
            if desk_lnk.exists() && std::fs::remove_file(&desk_lnk).is_ok() {
                removed.push(desk_lnk.display().to_string());
            }
        }
        let _ = Command::new("reg")
            .args([
                "delete",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\SerikaCode",
                "/f",
            ])
            .output();
    }
    #[cfg(target_os = "macos")]
    {
        // Only the launcher `serika setup` made. The real app (from the .dmg) is the user's to
        // move to the Trash.
        if let Some(home) = dirs::home_dir() {
            let app_bundle = home.join("Applications").join("Serika Code.app");
            let macos = app_bundle.join("Contents").join("MacOS");
            let launcher = macos.join("serika-desktop").exists() && !macos.join("serika-code").exists();
            if launcher && std::fs::remove_dir_all(&app_bundle).is_ok() {
                removed.push(app_bundle.display().to_string());
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(data_dir) = dirs::data_local_dir() {
            let desktop_file = data_dir.join("applications").join("serika-code.desktop");
            if desktop_file.exists() && std::fs::remove_file(&desktop_file).is_ok() {
                removed.push(desktop_file.display().to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_and_uninstalls_into_custom_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let prefix = dir.path().join("prefix");
        let paths = AppPaths::under(home).unwrap();
        let report = install_system(
            &paths,
            &SetupOptions {
                prefix: Some(prefix.clone()),
                add_to_path: false,
                create_shortcuts: false,
            },
        )
        .unwrap();
        assert_eq!(report.install_root, prefix);
        assert!(report.bin_dir.is_dir());
        assert!(!report.installed_binaries.is_empty());
        assert!(paths.config_file.exists());

        let removed = uninstall_system(&paths, Some(&prefix), true).unwrap();
        assert!(!removed.is_empty());
        assert!(!paths.home.exists());
    }
}
