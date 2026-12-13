use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
    empty_gitconfig: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        loop {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "kalibr-json-robustness-{}-{seq}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    let empty_gitconfig = path.join("empty-gitconfig");
                    assert!(fs::write(&empty_gitconfig, "").is_ok(), "write gitconfig");
                    let repo = path.join("repo");
                    assert!(fs::create_dir(&repo).is_ok(), "create repo dir");
                    let dir = Self {
                        path,
                        empty_gitconfig,
                    };
                    dir.init_git();
                    return dir;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => panic!("create temp dir {}: {err}", path.display()),
            }
        }
    }

    fn repo(&self) -> PathBuf {
        self.path.join("repo")
    }

    fn scrub(&self, cmd: &mut Command) {
        kalibr_core::git::scrub_git_env(cmd);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.empty_gitconfig)
            .env_remove("GIT_TEMPLATE_DIR")
            .env_remove("GIT_DEFAULT_REF_FORMAT");
    }

    fn init_git(&self) {
        let mut cmd = Command::new("git");
        self.scrub(&mut cmd);
        cmd.arg("-C")
            .arg(self.repo())
            .args(["init", "-q", "--template="]);
        assert!(matches!(cmd.status(), Ok(s) if s.success()), "git init");
    }

    fn kalibr(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kalibr"));
        self.scrub(&mut cmd);
        cmd.arg("--repo").arg(self.repo());
        cmd
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run(mut cmd: Command) -> Output {
    match cmd.output() {
        Ok(output) => output,
        Err(err) => panic!("failed to run kalibr: {err}"),
    }
}

fn parse_envelope(output: &Output) -> Value {
    match serde_json::from_slice::<Value>(&output.stdout) {
        Ok(value) => value,
        Err(err) => panic!(
            "stdout is not a single JSON value ({err}): {}",
            String::from_utf8_lossy(&output.stdout)
        ),
    }
}

fn assert_usage_envelope(output: &Output) {
    assert_eq!(output.status.code(), Some(2));
    let env = parse_envelope(output);
    assert_eq!(env["schema_version"], 1);
    assert_eq!(env["ok"], false);
    let message = env["error"].as_str().unwrap_or_default();
    assert!(!message.is_empty(), "error message present");
    assert!(!message.contains('\u{1b}'), "no ANSI styling: {message:?}");
    assert_eq!(message, message.trim());
    assert!(env.get("data").is_none());
}

#[test]
fn json_missing_positional_emits_envelope_exit_2() {
    let dir = TempDir::new();
    let mut cmd = dir.kalibr();
    cmd.args(["--json", "show"]);
    assert_usage_envelope(&run(cmd));
}

#[test]
fn json_missing_option_value_emits_envelope_exit_2() {
    let dir = TempDir::new();
    let mut cmd = dir.kalibr();
    cmd.args(["--json", "gate", "--base"]);
    assert_usage_envelope(&run(cmd));
}

#[test]
fn usage_error_without_json_uses_stderr_only() {
    let dir = TempDir::new();
    let mut cmd = dir.kalibr();
    cmd.arg("show");
    let output = run(cmd);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[test]
fn json_only_after_double_dash_is_not_json_mode() {
    let dir = TempDir::new();
    let mut cmd = dir.kalibr();
    cmd.args(["show", "--", "--json", "extra"]);
    let output = run(cmd);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[test]
fn help_and_version_are_unchanged_even_with_json() {
    let dir = TempDir::new();
    for args in [
        vec!["--help"],
        vec!["--version"],
        vec!["--json", "--help"],
        vec!["--json", "--version"],
    ] {
        let mut cmd = dir.kalibr();
        cmd.args(&args);
        let output = run(cmd);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("kalibr"), "{args:?}: {stdout}");
        assert!(serde_json::from_slice::<Value>(&output.stdout).is_err());
    }
}

#[cfg(unix)]
#[test]
fn failed_stdout_write_exits_1_with_stderr_diagnostic() {
    use std::process::Stdio;

    let dir = TempDir::new();
    let mut init = dir.kalibr();
    init.arg("init");
    assert_eq!(run(init).status.code(), Some(0));
    assert!(dir.repo().join(".delivery.toml").exists());

    // Rust's stdout silently swallows EBADF, so use a pipe whose read end is already closed
    // before the child starts: every write fails with EPIPE, with no race.
    let (reader, writer) = match std::io::pipe() {
        Ok(ends) => ends,
        Err(err) => panic!("create pipe: {err}"),
    };
    drop(reader);

    let mut cmd = dir.kalibr();
    cmd.args(["config", "--json"]).stdout(Stdio::from(writer));
    let output = run_with_stdout_preset(cmd);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to write output"),
        "stderr: {stderr}"
    );
}

#[cfg(unix)]
fn run_with_stdout_preset(mut cmd: Command) -> Output {
    // `Command::output` forces piped stdout; spawn + wait keeps the preset handle.
    let child = match cmd.stderr(std::process::Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(err) => panic!("failed to spawn kalibr: {err}"),
    };
    match child.wait_with_output() {
        Ok(output) => output,
        Err(err) => panic!("failed to wait for kalibr: {err}"),
    }
}
