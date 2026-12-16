//! Wiring tests for `kalibr finish`: argument parsing, exit codes, stream routing and the
//! `schema_version = 1` envelope. The behaviour of the state machine itself is owned by
//! `crates/core/tests/finish.rs` and the unit tests of `crates/core/src/finish.rs`.

use std::process::Output;

use serde_json::Value;

use crate::common::{TempDir, TempRepo, git_command, kalibr};
use crate::contracts::{check_finish_contract, check_finish_refusal};

const MESSAGE: &str = "feat(core): deliver the feature";

/// `main` plus a `feature` branch one commit ahead, open item `FEAT-1`, the given gate.
fn feature_repo(mode: &str, gate: &str) -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config(&format!(
        "base_branch = \"main\"\nfinish_mode = \"{mode}\"\n\n[gate]\ncommand = \"{gate}\"\n"
    ));
    repo.write_item("FEAT-1", "", "Body\n");
    repo.commit_all("chore: base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("docs/f.md", "feature\n");
    repo.commit_all("feat(core): work on the feature");
    repo
}

fn envelope(out: &Output) -> Value {
    match serde_json::from_slice(&out.stdout) {
        Ok(value) => value,
        Err(err) => panic!(
            "stdout is not one JSON document ({err}): {}",
            String::from_utf8_lossy(&out.stdout)
        ),
    }
}

/// The exact schema-v1 shape (keys, types, step order, gate and integration objects) is owned
/// by `contracts.rs`; these tests feed it real outputs and assert the values.
fn assert_contract(value: &Value, success: bool, committed: bool) {
    if let Err(msg) = check_finish_contract(value, success, committed) {
        panic!("{msg}: {value}");
    }
}

#[test]
#[ignore = "slow"]
fn finish_json_success_is_an_ok_envelope_with_the_documented_shape() {
    let repo = feature_repo("merge", "exit 0");
    // The implementation is not committed: finish delivers it in the same commit.
    repo.write("docs/wip.md", "work in progress\n");

    // Repeated `-m` flags are paragraphs: the first is the header, the rest the body.
    let out = kalibr(
        &repo,
        &[
            "--json",
            "finish",
            "FEAT-1",
            "-m",
            MESSAGE,
            "-m",
            "Why this matters.",
        ],
    );

    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), MESSAGE);
    assert_eq!(
        repo.git(&["log", "-1", "--format=%b"]).lines().next(),
        Some("Why this matters.")
    );
    let value = envelope(&out);
    assert_contract(&value, true, true);
    let data = &value["data"];
    assert_eq!(data["work_item"], "FEAT-1");
    assert_eq!(data["mode"], "merge");
    assert_eq!(data["dry_run"], false);
    for null_key in ["failed_step", "reason", "recovery_hint"] {
        assert_eq!(data.get(null_key), Some(&Value::Null), "{null_key}");
    }
    assert_eq!(data["review_status"], "not_required");
    assert_eq!(data["commit"], repo.git(&["rev-parse", "HEAD"]));
    assert_eq!(
        data["commit_paths"],
        serde_json::json!(["docs/wip.md", "docs/work-items/FEAT-1.md"])
    );
    assert_eq!(
        repo.git(&["diff-tree", "-r", "--name-only", "HEAD~1", "HEAD"]),
        "docs/wip.md\ndocs/work-items/FEAT-1.md"
    );
    assert!(repo.git(&["status", "--porcelain"]).is_empty());

    let steps = data["steps"].as_array().map_or(&[][..], Vec::as_slice);
    assert!(steps.iter().all(|s| s["status"] == "done"), "{steps:?}");
    assert_eq!(data["integration"]["method"], "update_ref");
}

#[test]
#[ignore = "slow"]
fn impl_flags_reach_the_core_and_record_the_attribution_trailers() {
    let repo = feature_repo("merge", "exit 0");

    let out = kalibr(
        &repo,
        &[
            "--json",
            "finish",
            "FEAT-1",
            "-m",
            MESSAGE,
            "--impl-model",
            "gemini-4-neon",
            "--impl-thinking",
            "high",
        ],
    );

    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_contract(&envelope(&out), true, true);
    assert_eq!(
        repo.git(&["log", "-1", "--format=%(trailers:unfold)"]),
        "Work-Item: FEAT-1\nImpl-Model: gemini-4-neon\nImpl-Thinking: high"
    );
}

#[test]
fn an_invalid_attribution_is_a_computed_pre_flight_refusal_before_the_gate() {
    // The gate would fail: the refusal must come first, in a real run and in a dry run.
    let repo = feature_repo("merge", "exit 1");
    let head = repo.git(&["rev-parse", "HEAD"]);
    for args in [
        &["--impl-thinking", "high"][..],
        &["--impl-model", "openai/claude-opus"],
        &["--impl-model", "claude-opus", "--impl-thinking", "High"],
    ] {
        for dry in [false, true] {
            let mut argv = vec!["--json", "finish", "FEAT-1", "-m", MESSAGE];
            argv.extend_from_slice(args);
            if dry {
                argv.push("--dry-run");
            }
            let out = kalibr(&repo, &argv);
            assert_eq!(out.status.code(), Some(1), "{args:?}");
            let value = envelope(&out);
            if let Err(msg) = check_finish_refusal(&value, "pre_flight", "invalid_attribution") {
                panic!("{msg}: {value}");
            }
            assert_eq!(value["data"]["gate"], Value::Null);
            assert_eq!(value["data"]["commit_paths"], serde_json::json!([]));
        }
    }
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);

    // Human mode: the refusal goes to stderr with its hint.
    let human = kalibr(
        &repo,
        &["finish", "FEAT-1", "-m", MESSAGE, "--impl-thinking", "high"],
    );
    assert_eq!(human.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&human.stderr);
    assert!(stderr.contains("requires `--impl-model`"), "{stderr}");
    assert!(stderr.contains("hint: "), "{stderr}");
}

#[test]
#[ignore = "slow"]
fn a_failing_step_is_a_computed_result_in_json_and_goes_to_stderr_in_human_mode() {
    let repo = feature_repo("merge", "exit 1");

    let json = kalibr(&repo, &["--json", "finish", "FEAT-1", "-m", MESSAGE]);

    assert_eq!(json.status.code(), Some(1));
    let value = envelope(&json);
    assert_eq!(
        value["ok"], true,
        "a failed step is data, not an error envelope"
    );
    assert_contract(&value, false, false);
    let data = &value["data"];
    assert_eq!(data["failed_step"], "gate");
    assert_eq!(data["reason"], "gate_failed");
    assert_eq!(data["gate"]["passed"], false);
    assert_eq!(data["gate"]["exit_code"], 1);
    assert!(
        data["recovery_hint"]
            .as_str()
            .is_some_and(|h| !h.is_empty())
    );
    assert_eq!(data.get("commit"), Some(&Value::Null));
    assert_eq!(data.get("integration"), Some(&Value::Null));

    // Human mode: the step table is the result (stdout), the failure and hint are diagnostics.
    let human = kalibr(&repo, &["finish", "FEAT-1", "-m", MESSAGE]);
    assert_eq!(human.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&human.stdout);
    let stderr = String::from_utf8_lossy(&human.stderr);
    assert!(
        stdout.contains("failed") && stdout.contains("gate"),
        "{stdout}"
    );
    assert!(
        stdout.contains("not_run") && stdout.contains("integrate"),
        "{stdout}"
    );
    assert!(stderr.contains("error: gate failed (exit 1)"), "{stderr}");
    assert!(stderr.contains("hint: "), "{stderr}");
    assert!(
        !stdout.contains("hint: ") && !stdout.contains("error: "),
        "{stdout}"
    );
}

/// `[commit].message_check` reaches the core: a rejection is a computed `pre_flight` refusal
/// that carries the check's report, and the gate never ran.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_rejected_message_is_a_computed_pre_flight_refusal_with_the_check_report() {
    let repo = feature_repo("merge", "touch gate-ran");
    let config = std::fs::read_to_string(repo.root().join(".delivery.toml")).unwrap_or_default();
    repo.write_config(&format!(
        "{config}\n[commit]\nmessage_check = \"echo no >&2; exit 4\"\n"
    ));
    repo.commit_all("chore: add the message check");

    let out = kalibr(&repo, &["--json", "finish", "FEAT-1", "-m", MESSAGE]);

    assert_eq!(out.status.code(), Some(1));
    let value = envelope(&out);
    if let Err(msg) = check_finish_refusal(&value, "pre_flight", "message_rejected") {
        panic!("{msg}: {value}");
    }
    let check = &value["data"]["message_check"];
    assert_eq!(check["passed"], false);
    assert_eq!(check["exit_code"], 4);
    assert_eq!(check["stderr_tail"], "no\n");
    assert_eq!(value["data"]["gate"], Value::Null);
    assert!(!repo.root().join("gate-ran").exists());
}

#[test]
#[ignore = "slow"]
fn dry_run_flag_reaches_the_core_and_exits_zero_with_a_plan() {
    // The gate would fail: a dry run must not execute it.
    let repo = feature_repo("merge", "exit 1");
    repo.write("docs/wip.md", "work in progress\n");
    let head = repo.git(&["rev-parse", "HEAD"]);

    let out = kalibr(
        &repo,
        &["--json", "finish", "FEAT-1", "-m", MESSAGE, "--dry-run"],
    );

    assert_eq!(out.status.code(), Some(0));
    let data = &envelope(&out)["data"];
    assert_eq!(data["success"], true);
    assert_eq!(data["dry_run"], true);
    let steps = data["steps"].as_array().map_or(&[][..], Vec::as_slice);
    assert_eq!(
        steps
            .iter()
            .map(|s| s["status"].as_str().unwrap_or(""))
            .collect::<Vec<_>>(),
        ["done", "planned", "done", "planned", "planned"]
    );
    assert_eq!(data.get("gate"), Some(&Value::Null));
    assert_eq!(data.get("commit"), Some(&Value::Null));
    assert_eq!(
        data["commit_paths"],
        serde_json::json!(["docs/wip.md", "docs/work-items/FEAT-1.md"])
    );
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
}

#[test]
#[ignore = "slow"]
fn pr_mode_json_carries_the_push_payload() {
    let remote = TempDir::new("kalibr-cli-finish-remote");
    let init = git_command()
        .args(["init", "-q", "--bare", "-b", "main", "--template="])
        .arg(remote.path())
        .output();
    assert!(init.is_ok_and(|o| o.status.success()));
    let repo = feature_repo("pr", "exit 0");
    repo.git(&["remote", "add", "origin", &remote.path().to_string_lossy()]);

    let out = kalibr(&repo, &["--json", "finish", "FEAT-1", "-m", MESSAGE]);

    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value = envelope(&out);
    assert_contract(&value, true, true);
    let data = &value["data"];
    assert_eq!(data["mode"], "pr");
    assert_eq!(data["integration"]["remote"], "origin");
    assert_eq!(data["integration"]["branch"], "feature");
    assert_eq!(data["integration"]["base"], "main");
    assert_eq!(data["integration"]["commit"], data["commit"]);
}

/// A failed `pr` integration (the push goes nowhere) keeps its delivery commit: `success` is
/// false, `commit` names the kept commit, `integration` is null, and the exit code is 1.
#[test]
#[ignore = "slow"]
fn a_failed_pr_push_keeps_the_commit_in_json_and_exits_one() {
    let repo = feature_repo("pr", "exit 0");
    repo.git(&[
        "remote",
        "add",
        "origin",
        "/nonexistent/kalibr-cli-finish-remote",
    ]);

    let out = kalibr(&repo, &["--json", "finish", "FEAT-1", "-m", MESSAGE]);

    assert_eq!(out.status.code(), Some(1));
    let value = envelope(&out);
    assert_contract(&value, false, true);
    let data = &value["data"];
    assert_eq!(data["failed_step"], "integrate");
    assert_eq!(data["commit"], repo.git(&["rev-parse", "HEAD"]).trim());
}

#[test]
fn errors_before_the_state_machine_are_error_envelopes() {
    // No `.delivery.toml`: configuration error, `ok: false`, exit 1.
    let repo = TempRepo::new();
    let out = kalibr(&repo, &["--json", "finish", "FEAT-1", "-m", MESSAGE]);
    assert_eq!(out.status.code(), Some(1));
    let value = envelope(&out);
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["ok"], false);
    assert!(
        value["error"]
            .as_str()
            .is_some_and(|e| e.contains("configuration file not found")),
        "{value}"
    );
    assert!(value.get("data").is_none());
}

#[test]
fn a_missing_message_is_a_usage_error() {
    let repo = TempRepo::new();

    let out = kalibr(&repo, &["--json", "finish", "FEAT-1"]);

    assert_eq!(out.status.code(), Some(2));
    let value = envelope(&out);
    assert_eq!(value["ok"], false);
    assert!(
        value["error"]
            .as_str()
            .is_some_and(|e| e.contains("--message")),
        "{value}"
    );
}

/// `feature_repo` whose `docs/**` changes need a review.
fn waiver_repo(gate: &str) -> TempRepo {
    let repo = feature_repo("merge", gate);
    repo.write_config(&format!(
        "base_branch = \"main\"\nfinish_mode = \"merge\"\n\n[gate]\ncommand = \"{gate}\"\n\n\
         [review]\nrequired_on = [\"docs/**\"]\n"
    ));
    repo.commit_all("chore: require a review on docs");
    repo
}

#[test]
#[ignore = "slow"]
fn waive_review_reaches_the_core_and_records_the_waiver_trailer() {
    let repo = waiver_repo("exit 0");

    let out = kalibr(
        &repo,
        &[
            "--json",
            "finish",
            "FEAT-1",
            "-m",
            MESSAGE,
            "--waive-review",
            "data only",
        ],
    );

    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value = envelope(&out);
    assert_contract(&value, true, true);
    assert_eq!(value["data"]["review_status"], "required");
    assert_eq!(value["data"]["review_waived"], "data only");
    assert_eq!(
        repo.git(&["log", "-1", "--format=%(trailers:unfold)"]),
        "Work-Item: FEAT-1\nReview-Waived: data only"
    );
}

#[test]
fn a_waiver_that_does_not_apply_or_is_malformed_is_a_computed_pre_flight_refusal() {
    // The gate would fail: the refusal must come first, in a real run and in a dry run.
    let required = waiver_repo("exit 1");
    let not_required = feature_repo("merge", "exit 1");
    for (repo, reason, expected) in [
        (&not_required, "data only", "waiver_not_applicable"),
        (&required, "first\nsecond", "invalid_waiver"),
        (&required, "  ", "invalid_waiver"),
    ] {
        for dry in [false, true] {
            let mut argv = vec![
                "--json",
                "finish",
                "FEAT-1",
                "-m",
                MESSAGE,
                "--waive-review",
                reason,
            ];
            if dry {
                argv.push("--dry-run");
            }
            let out = kalibr(repo, &argv);
            assert_eq!(out.status.code(), Some(1), "{reason:?}");
            let value = envelope(&out);
            if let Err(msg) = check_finish_refusal(&value, "pre_flight", expected) {
                panic!("{msg}: {value}");
            }
            assert_eq!(value["data"]["gate"], Value::Null);
            assert_eq!(value["data"]["review_waived"], Value::Null);
        }
    }
}
