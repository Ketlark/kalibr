//! Wiring tests for `init`, `config`, stubbed commands (`stats`, `mcp`), and human-mode errors.

mod common;

use std::fs;

use common::{TempDir, kalibr, parse_json};

#[test]
fn init_fresh_existing_error_force_and_json() {
    let dir = TempDir::new("cli-init");

    // Fresh directory, human mode.
    let out = kalibr(&dir, &["init"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("initialized "), "{stdout}");
    assert!(dir.path().join(".delivery.toml").is_file());
    assert!(dir.path().join("docs/work-items").is_dir());

    // Existing config without `--force`: human-mode error on stderr, stdout empty.
    let dup_human = kalibr(&dir, &["init"]);
    assert_eq!(dup_human.status.code(), Some(1));
    assert!(dup_human.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&dup_human.stderr);
    assert!(stderr.contains("error: "), "{stderr}");
    assert!(stderr.contains("already exists"), "{stderr}");

    // Existing config without `--force` in `--json` mode: error envelope on stdout.
    let dup_json = kalibr(&dir, &["--json", "init"]);
    assert_eq!(dup_json.status.code(), Some(1));
    assert!(dup_json.stderr.is_empty());
    let err = parse_json(&dup_json);
    assert_eq!(err["schema_version"], 1);
    assert_eq!(err["ok"], false);
    assert!(
        err["error"]
            .as_str()
            .is_some_and(|m| m.contains("already exists")),
        "{err}"
    );

    // `--force --json` overwrites existing config and returns the init report envelope.
    dir.write_config("base_branch = \"custom\"\n");
    let forced = kalibr(&dir, &["--json", "init", "--force"]);
    assert_eq!(forced.status.code(), Some(0));
    let val = parse_json(&forced);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], true);
    assert!(val["data"]["config_path"].is_string(), "{val}");
    assert!(val["data"]["work_items_path"].is_string(), "{val}");
    let contents = fs::read_to_string(dir.path().join(".delivery.toml")).unwrap_or_default();
    assert!(contents.contains("base_branch = \"main\""), "{contents}");
}

#[test]
fn config_human_json_and_missing_error_on_stderr() {
    let empty = TempDir::new("cli-config-empty");
    let missing = kalibr(&empty, &["config"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("error: "), "{stderr}");

    let dir = TempDir::new("cli-config-ok");
    dir.write_config(
        "work_items_dir = \"items\"\ntrailer = \"Closes\"\nbase_branch = \"trunk\"\nfinish_mode = \"pr\"\n",
    );

    let (human_out, json_out) = std::thread::scope(|s| {
        let h = s.spawn(|| kalibr(&dir, &["config"]));
        let j = s.spawn(|| kalibr(&dir, &["--json", "config"]));
        let Ok(h) = h.join() else {
            panic!("human config worker panicked");
        };
        let Ok(j) = j.join() else {
            panic!("json config worker panicked");
        };
        (h, j)
    });

    assert_eq!(human_out.status.code(), Some(0));
    assert!(human_out.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(stdout.contains("work_items_dir=items"), "{stdout}");
    assert!(stdout.contains("trailer=Closes"), "{stdout}");
    assert!(stdout.contains("base_branch=trunk"), "{stdout}");
    assert!(stdout.contains("finish_mode=Pr"), "{stdout}");

    assert_eq!(json_out.status.code(), Some(0));
    let val = parse_json(&json_out);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["work_items_dir"], "items");
    assert_eq!(val["data"]["trailer"], "Closes");
    assert_eq!(val["data"]["base_branch"], "trunk");
    assert_eq!(val["data"]["finish_mode"], "pr");
}

#[test]
fn stubbed_commands_emit_not_implemented_envelopes_and_stderr_errors() {
    let dir = TempDir::new("cli-stubs");
    let (stats_json, mcp_json, stats_human, mcp_human) = std::thread::scope(|s| {
        let sj = s.spawn(|| kalibr(&dir, &["--json", "stats", "--days", "7"]));
        let mj = s.spawn(|| kalibr(&dir, &["--json", "mcp"]));
        let sh = s.spawn(|| kalibr(&dir, &["stats"]));
        let mh = s.spawn(|| kalibr(&dir, &["mcp"]));
        let Ok(sj) = sj.join() else {
            panic!("stats json worker panicked");
        };
        let Ok(mj) = mj.join() else {
            panic!("mcp json worker panicked");
        };
        let Ok(sh) = sh.join() else {
            panic!("stats human worker panicked");
        };
        let Ok(mh) = mh.join() else {
            panic!("mcp human worker panicked");
        };
        (sj, mj, sh, mh)
    });

    for (out, cmd, wi) in [
        (stats_json, "stats", "CORE-METRICS-LEDGER"),
        (mcp_json, "mcp", "CLI-MCP-SERVER"),
    ] {
        assert_eq!(out.status.code(), Some(1), "{cmd}");
        assert!(out.stderr.is_empty(), "{cmd}");
        let val = parse_json(&out);
        assert_eq!(val["schema_version"], 1, "{cmd}");
        assert_eq!(val["ok"], false, "{cmd}");
        let msg = val["error"].as_str().unwrap_or_default();
        assert!(msg.contains(cmd) && msg.contains(wi), "{cmd}: {msg}");
    }

    for (out, cmd) in [(stats_human, "stats"), (mcp_human, "mcp")] {
        assert_eq!(out.status.code(), Some(1), "{cmd}");
        assert!(out.stdout.is_empty(), "{cmd}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("error: ") && stderr.contains("not yet implemented"),
            "{cmd}: {stderr}"
        );
    }
}
