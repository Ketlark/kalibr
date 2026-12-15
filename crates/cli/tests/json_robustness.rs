#[cfg(unix)]
use std::process::Command;
use std::process::Output;

#[cfg(unix)]
use crate::common::kalibr_command;
use crate::common::{TempDir, kalibr, parse_json};
use serde_json::Value;

fn assert_usage_envelope(output: &Output) {
    assert_eq!(output.status.code(), Some(2));
    let env = parse_json(output);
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
    let dir = TempDir::new("json-robustness");
    assert_usage_envelope(&kalibr(&dir, &["--json", "show"]));
}

#[test]
fn json_missing_option_value_emits_envelope_exit_2() {
    let dir = TempDir::new("json-robustness");
    assert_usage_envelope(&kalibr(&dir, &["--json", "gate", "--base"]));
}

#[test]
fn usage_error_without_json_uses_stderr_only() {
    let dir = TempDir::new("json-robustness");
    let output = kalibr(&dir, &["show"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[test]
fn json_only_after_double_dash_is_not_json_mode() {
    let dir = TempDir::new("json-robustness");
    let output = kalibr(&dir, &["show", "--", "--json", "extra"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[test]
fn help_and_version_are_unchanged_even_with_json() {
    let dir = TempDir::new("json-robustness");
    for args in [
        vec!["--help"],
        vec!["--version"],
        vec!["--json", "--help"],
        vec!["--json", "--version"],
    ] {
        let output = kalibr(&dir, &args);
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

    let dir = TempDir::new("json-robustness");
    assert_eq!(kalibr(&dir, &["init"]).status.code(), Some(0));
    assert!(dir.path().join(".delivery.toml").exists());

    // Rust's stdout silently swallows EBADF, so use a pipe whose read end is already closed
    // before the child starts: every write fails with EPIPE, with no race.
    let (reader, writer) = match std::io::pipe() {
        Ok(ends) => ends,
        Err(err) => panic!("create pipe: {err}"),
    };
    drop(reader);

    let mut cmd = kalibr_command(&dir);
    cmd.args(["config", "--json"]).stdout(Stdio::from(writer));
    let output = run_with_stdout_preset(cmd);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to write output"),
        "stderr: {stderr}"
    );

    // Same failure during a `--json` clap usage error must also exit 1 with a stderr diagnostic.
    let (reader, writer) = match std::io::pipe() {
        Ok(ends) => ends,
        Err(err) => panic!("create pipe: {err}"),
    };
    drop(reader);

    let mut usage_cmd = kalibr_command(&dir);
    usage_cmd
        .args(["--json", "show"])
        .stdout(Stdio::from(writer));
    let usage_out = run_with_stdout_preset(usage_cmd);
    assert_eq!(usage_out.status.code(), Some(1));
    let usage_stderr = String::from_utf8_lossy(&usage_out.stderr);
    assert!(
        usage_stderr.contains("failed to write output"),
        "stderr: {usage_stderr}"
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
