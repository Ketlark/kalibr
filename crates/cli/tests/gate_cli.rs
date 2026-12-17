use crate::common::{
    TempDir, gate_cmd_env_or, gate_cmd_exit, gate_cmd_seq, gate_cmd_stderr, gate_cmd_stdout,
    kalibr, kalibr_command, normalize_newlines, parse_json, toml_quote,
};

fn gate_dir(prefix: &str, delivery_toml: &str) -> TempDir {
    let dir = TempDir::new(prefix);
    dir.write_config(delivery_toml);
    dir
}

fn gate_dir_with_command(prefix: &str, base_branch: Option<&str>, command: &str) -> TempDir {
    let mut toml = String::new();
    if let Some(base) = base_branch {
        toml.push_str(&format!("base_branch = {}\n\n", toml_quote(base)));
    }
    toml.push_str(&format!("[gate]\ncommand = {}\n", toml_quote(command)));
    gate_dir(prefix, &toml)
}

/// `[gate] run_by = "host"` only changes what agents are told: the host still runs the gate.
#[test]
fn gate_command_still_runs_when_the_host_runs_the_gate() {
    let cmd = gate_cmd_seq(&[&gate_cmd_stdout("ran-by-host"), &gate_cmd_exit(3)]);
    let toml = format!(
        "[gate]\ncommand = {}\nrun_by = \"host\"\n",
        toml_quote(&cmd)
    );
    let dir = gate_dir("cli-gate-run-by-host", &toml);

    let output = kalibr(&dir, &["--json", "gate"]);
    let parsed = parse_json(&output);
    assert_eq!(parsed["ok"], true, "{parsed}");
    assert_eq!(parsed["data"]["passed"], false);
    assert_eq!(parsed["data"]["exit_code"], 3);
    assert!(
        parsed["data"]["stdout_tail"]
            .as_str()
            .is_some_and(|t| t.contains("ran-by-host")),
        "{parsed}"
    );
}

#[test]
fn json_gate_pass_emits_single_envelope() {
    let cmd = gate_cmd_seq(&[
        &gate_cmd_stdout("hello-from-gate-{{base}}"),
        &gate_cmd_stderr("err-from-gate"),
    ]);
    let dir = gate_dir_with_command("cli-gate-json-pass", Some("main"), &cmd);

    let output = kalibr(&dir, &["--json", "gate"]);
    assert_eq!(output.status.code(), Some(0));
    let parsed = parse_json(&output);

    assert_eq!(parsed["schema_version"], 2);
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["passed"], true);
    assert_eq!(parsed["data"]["exit_code"], 0);
    assert_eq!(parsed["data"]["base"], "main");
    assert_eq!(parsed["data"]["command"], cmd.replace("{{base}}", "main"));
    assert_eq!(
        parsed["data"]["stdout_tail"]
            .as_str()
            .map(normalize_newlines)
            .as_deref(),
        Some("hello-from-gate-main\n")
    );
    assert_eq!(
        parsed["data"]["stderr_tail"]
            .as_str()
            .map(normalize_newlines)
            .as_deref(),
        Some("err-from-gate\n")
    );
}

#[test]
fn json_gate_failure_propagates_exit_code_with_ok_true_envelope() {
    let cmd = gate_cmd_seq(&[
        &gate_cmd_stdout("noisy-stdout"),
        &gate_cmd_stderr("boom"),
        &gate_cmd_exit(3),
    ]);
    let dir = gate_dir_with_command("cli-gate-json-fail", None, &cmd);

    let output = kalibr(&dir, &["--json", "gate", "--base", "origin/main"]);
    assert_eq!(output.status.code(), Some(3));
    let parsed = parse_json(&output);

    assert_eq!(parsed["schema_version"], 2);
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["passed"], false);
    assert_eq!(parsed["data"]["exit_code"], 3);
    assert_eq!(parsed["data"]["base"], "origin/main");
    assert_eq!(
        parsed["data"]["stdout_tail"]
            .as_str()
            .map(normalize_newlines)
            .as_deref(),
        Some("noisy-stdout\n")
    );
    assert_eq!(
        parsed["data"]["stderr_tail"]
            .as_str()
            .map(normalize_newlines)
            .as_deref(),
        Some("boom\n")
    );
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

    assert_eq!(parsed["schema_version"], 2);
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

    assert_eq!(parsed["schema_version"], 2);
    assert_eq!(parsed["ok"], false);
    assert!(
        parsed["error"]
            .as_str()
            .is_some_and(|e| e.contains("-main"))
    );
}

#[test]
fn human_mode_streams_output_and_writes_summary_to_stderr() {
    let cmd = gate_cmd_seq(&[&gate_cmd_stdout("live-stdout"), &gate_cmd_exit(4)]);
    let dir = gate_dir_with_command("cli-gate-human-fail", None, &cmd);

    let output = kalibr(&dir, &["gate"]);
    assert_eq!(output.status.code(), Some(4));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(normalize_newlines(&stdout), "live-stdout\n");
    assert!(stderr.contains("gate FAILED (exit 4) in "));
}

#[test]
fn human_mode_pass_streams_output_and_writes_summary_to_stderr() {
    let dir = gate_dir_with_command("cli-gate-human-pass", None, &gate_cmd_stdout("live-pass"));

    let output = kalibr(&dir, &["gate"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(normalize_newlines(&stdout), "live-pass\n");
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
    assert_eq!(parsed["schema_version"], 2);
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

#[test]
fn gate_accepts_tilde_base_and_scrubs_inherited_git_env() {
    let cmd = gate_cmd_seq(&[
        &gate_cmd_stdout("base={{base}}"),
        &gate_cmd_env_or("GIT_DIR", "unset"),
    ]);
    let dir = gate_dir_with_command("cli-gate-tilde-env", None, &cmd);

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
    assert_eq!(
        parsed["data"]["stdout_tail"]
            .as_str()
            .map(normalize_newlines)
            .as_deref(),
        Some("base=HEAD~1\nunset\n")
    );
}

/// `kalibr gate` alone delivers no item: it must not pass on the item variables of an enclosing
/// `finish` (here a parent that has both set), which only `finish` exports to its own gate.
#[test]
fn gate_alone_does_not_see_the_work_item_variables_of_a_parent() {
    let cmd = gate_cmd_seq(&[
        &gate_cmd_env_or("KALIBR_WORK_ITEM", "unset"),
        &gate_cmd_env_or("KALIBR_WORK_ITEM_PATH", "unset"),
    ]);
    let dir = gate_dir_with_command("cli-gate-item-env", None, &cmd);

    let Ok(output) = kalibr_command(&dir)
        .env("KALIBR_WORK_ITEM", "FEAT-1")
        .env("KALIBR_WORK_ITEM_PATH", "docs/work-items/FEAT-1.md")
        .args(["--json", "gate"])
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert!(output.status.success());
    let parsed = parse_json(&output);
    assert_eq!(
        parsed["data"]["stdout_tail"]
            .as_str()
            .map(normalize_newlines)
            .as_deref(),
        Some("unset\nunset\n")
    );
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

    assert_eq!(parsed["schema_version"], 2);
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["passed"], false);
    assert_eq!(parsed["data"]["exit_code"], 3);
    assert!(
        parsed["data"]["stdout_tail"]
            .as_str()
            .is_some_and(|s| s.contains("\"two words\""))
    );
}
