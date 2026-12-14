use std::process::Command;

#[test]
fn version_help_and_session_list() {
    let exe = env!("CARGO_BIN_EXE_serika");
    let version = Command::new(exe).arg("--version").output().unwrap();
    assert!(version.status.success());
    let text = String::from_utf8_lossy(&version.stdout);
    assert!(text.contains("serika"));

    let help = Command::new(exe).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("doctor"));
    assert!(help_text.contains("auth"));

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let listed = Command::new(exe)
        .args(["sessions", "list"])
        .env("SERIKA_HOME", home.path())
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listed_text = String::from_utf8_lossy(&listed.stdout);
    assert!(listed_text.contains("no sessions"));
}

/// `serika run` with the offline local engine: piped output is plain text, with or
/// without NO_COLOR, and the run is saved as a session.
#[test]
fn piped_run_is_plain_text() {
    let exe = env!("CARGO_BIN_EXE_serika");
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("README.md"), "# Demo\n").unwrap();
    for no_color in [false, true] {
        let mut cmd = Command::new(exe);
        cmd.args(["--model", "local/workspace", "--permission", "read_only", "run", "Explain", "this", "project"])
            .env("SERIKA_HOME", home.path())
            .current_dir(project.path());
        if no_color {
            cmd.env("NO_COLOR", "1");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stdout.trim().is_empty(), "no reply on stdout");
        assert!(!stdout.contains('\x1b'), "escape codes on stdout: {stdout:?}");
        assert!(!stderr.contains('\x1b'), "escape codes on stderr: {stderr:?}");
        assert!(stderr.contains("session "), "{stderr}");
    }
    let listed = Command::new(exe)
        .args(["sessions", "list"])
        .env("SERIKA_HOME", home.path())
        .current_dir(project.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&listed.stdout);
    assert!(!text.contains("no sessions"), "{text}");
    assert!(!text.contains('\x1b'));
}

#[test]
fn empty_task_and_chat_without_a_terminal_fail_cleanly() {
    let exe = env!("CARGO_BIN_EXE_serika");
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let run = Command::new(exe)
        .args(["run"])
        .env("SERIKA_HOME", home.path())
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(!run.status.success());
    assert!(String::from_utf8_lossy(&run.stderr).contains("give serika a task"));
    let chat = Command::new(exe)
        .args(["chat"])
        .env("SERIKA_HOME", home.path())
        .current_dir(project.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!chat.status.success());
    assert!(String::from_utf8_lossy(&chat.stderr).contains("stdin is not a terminal"));
}

#[test]
fn config_roundtrip() {
    let exe = env!("CARGO_BIN_EXE_serika");
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let set = Command::new(exe)
        .args(["config", "set", "permission", "restricted"])
        .env("SERIKA_HOME", home.path())
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(set.status.success(), "{}", String::from_utf8_lossy(&set.stderr));
    let show = Command::new(exe)
        .args(["config", "show"])
        .env("SERIKA_HOME", home.path())
        .current_dir(project.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&show.stdout);
    assert!(text.contains("restricted"), "{text}");
}
