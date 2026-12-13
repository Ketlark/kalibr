mod common;

#[cfg(unix)]
use common::kalibr_command;
use common::{TempDir, kalibr, parse_json};

fn gate_dir(prefix: &str, delivery_toml: &str) -> TempDir {
    let dir = TempDir::new(prefix);
    dir.write_config(delivery_toml);
    dir
}

#[cfg(unix)]
#[test]
fn json_gate_pass_emits_single_envelope() {
    let dir = gate_dir(
        "cli-gate-json-pass",
        r#"
base_branch = "main"

[gate]
command = "echo hello-from-gate-{{base}}; echo err-from-gate >&2"
"#,
    );

    let output = kalibr(&dir, &["--json", "gate"]);
    assert_eq!(output.status.code(), Some(0));
    let parsed = parse_json(&output);

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["passed"], true);
    assert_eq!(parsed["data"]["exit_code"], 0);
    assert_eq!(parsed["data"]["base"], "main");
    assert_eq!(
        parsed["data"]["command"],
        "echo hello-from-gate-main; echo err-from-gate >&2"
    );
    assert_eq!(parsed["data"]["stdout_tail"], "hello-from-gate-main\n");
    assert_eq!(parsed["data"]["stderr_tail"], "err-from-gate\n");
}

#[cfg(unix)]
#[test]
fn json_gate_failure_propagates_exit_code_with_ok_true_envelope() {
    let dir = gate_dir(
        "cli-gate-json-fail",
        r#"
[gate]
command = "echo noisy-stdout; echo boom >&2; exit 3"
"#,
    );

    let output = kalibr(&dir, &["--json", "gate", "--base", "origin/main"]);
    assert_eq!(output.status.code(), Some(3));
    let parsed = parse_json(&output);

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["passed"], false);
    assert_eq!(parsed["data"]["exit_code"], 3);
    assert_eq!(parsed["data"]["base"], "origin/main");
    assert_eq!(parsed["data"]["stdout_tail"], "noisy-stdout\n");
    assert_eq!(parsed["data"]["stderr_tail"], "boom\n");
}

#[test]
fn json_missing_gate_returns_ok_false_and_nonzero_exit() {
    let dir = gate_dir(
        "cli-gate-missing",
        r#"
base_branch = "main"
"#,
    );

    let output = kalibr(&dir, &["--json", "gate"]);
    assert!(!output.status.success());
    let parsed = parse_json(&output);

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], false);
    assert!(
        parsed["error"]
            .as_str()
            .is_some_and(|e| e.contains("[gate]"))
    );
}

#[test]
fn hyphen_base_separate_arg_is_rejected_by_clap() {
    let dir = gate_dir(
        "cli-gate-hyphen-sep",
        r#"
[gate]
command = "echo {{base}}"
"#,
    );

    let output = kalibr(&dir, &["--json", "gate", "--base", "-main"]);
    assert!(!output.status.success());
}

#[test]
fn json_hyphen_base_equals_arg_returns_ok_false_and_exit_one() {
    let dir = gate_dir(
        "cli-gate-hyphen-eq",
        r#"
[gate]
command = "echo {{base}}"
"#,
    );

    let output = kalibr(&dir, &["--json", "gate", "--base=-main"]);
    assert_eq!(output.status.code(), Some(1));
    let parsed = parse_json(&output);

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], false);
    assert!(
        parsed["error"]
            .as_str()
            .is_some_and(|e| e.contains("-main"))
    );
}

#[cfg(unix)]
#[test]
fn human_mode_streams_output_and_writes_summary_to_stderr() {
    let dir = gate_dir(
        "cli-gate-human-fail",
        r#"
[gate]
command = "echo live-stdout; exit 4"
"#,
    );

    let output = kalibr(&dir, &["gate"]);
    assert_eq!(output.status.code(), Some(4));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stdout, "live-stdout\n");
    assert!(stderr.contains("gate FAILED (exit 4) in "));
}

#[cfg(unix)]
#[test]
fn human_mode_pass_streams_output_and_writes_summary_to_stderr() {
    let dir = gate_dir(
        "cli-gate-human-pass",
        r#"
[gate]
command = "echo live-pass"
"#,
    );

    let output = kalibr(&dir, &["gate"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stdout, "live-pass\n");
    assert!(stderr.contains("gate passed in "), "{stderr}");
}

#[cfg(unix)]
#[test]
fn signal_kill_exits_one_with_null_exit_code_and_signal_summary() {
    let dir = gate_dir(
        "cli-gate-signal",
        r#"
[gate]
command = "kill -KILL $$"
"#,
    );

    let (json_out, human_out) = std::thread::scope(|s| {
        let j = s.spawn(|| kalibr(&dir, &["--json", "gate"]));
        let h = s.spawn(|| kalibr(&dir, &["gate"]));
        let Ok(j) = j.join() else {
            panic!("json signal gate worker panicked");
        };
        let Ok(h) = h.join() else {
            panic!("human signal gate worker panicked");
        };
        (j, h)
    });

    assert_eq!(json_out.status.code(), Some(1));
    let parsed = parse_json(&json_out);
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["passed"], false);
    assert_eq!(
        parsed["data"].get("exit_code"),
        Some(&serde_json::Value::Null),
        "{parsed}"
    );

    assert_eq!(human_out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&human_out.stderr);
    assert!(stderr.contains("gate FAILED (signal) in "), "{stderr}");
}

#[cfg(unix)]
#[test]
fn gate_accepts_tilde_base_and_scrubs_inherited_git_env() {
    let dir = gate_dir(
        "cli-gate-tilde-env",
        r#"
[gate]
command = "printf 'base={{base}} git_dir=%s' \"${GIT_DIR:-unset}\""
"#,
    );

    let Ok(output) = kalibr_command(&dir)
        .env("GIT_DIR", "/nonexistent/injected.git")
        .args(["--json", "gate", "--base", "HEAD~1"])
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert!(output.status.success());
    let parsed = parse_json(&output);
    assert_eq!(parsed["data"]["passed"], true);
    assert_eq!(parsed["data"]["base"], "HEAD~1");
    assert_eq!(parsed["data"]["stdout_tail"], "base=HEAD~1 git_dir=unset");
}

#[cfg(windows)]
#[test]
fn windows_json_gate_preserves_embedded_quotes_and_exit_code() {
    let dir = gate_dir(
        "cli-gate-win",
        r#"
[gate]
command = "echo \"two words\" && exit /b 3"
"#,
    );

    let output = kalibr(&dir, &["--json", "gate"]);
    assert_eq!(output.status.code(), Some(3));
    let parsed = parse_json(&output);

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["passed"], false);
    assert_eq!(parsed["data"]["exit_code"], 3);
    assert!(
        parsed["data"]["stdout_tail"]
            .as_str()
            .is_some_and(|s| s.contains("\"two words\""))
    );
}
