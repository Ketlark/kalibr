use std::fs;

#[cfg(unix)]
use crate::common::kalibr_command;
use crate::common::{TempRepo, kalibr, parse_json};

/// Repo on branch `feature` with open item `A` and a change under `crates/core/`.
fn changed_repo() -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config("[review]\ncross_family = true\nrequired_on = [\"crates/core/**\"]\n");
    repo.write_item("A", "title = \"T\"\nrank = 1\n", "Body\n");
    repo.write("crates/core/a.rs", "fn a() {}\n");
    let tip = repo.commit_all("chore: seed");
    // Branch `feature` at the same commit, as a loose ref, then switch to it.
    assert!(
        fs::write(
            repo.root().join(".git/refs/heads/feature"),
            format!("{tip}\n")
        )
        .is_ok()
    );
    assert!(fs::write(repo.root().join(".git/HEAD"), "ref: refs/heads/feature\n").is_ok());
    repo.write("crates/core/a.rs", "fn changed() {}\n");
    repo
}

const RECORD: [&str; 9] = [
    "review",
    "record",
    "A",
    "--impl",
    "claude-opus",
    "--reviewer",
    "codex/gpt-6.2-sol",
    "--verdict",
    "accept",
];

#[test]
fn status_json_reports_required_with_the_documented_shape() {
    let repo = changed_repo();
    let value = parse_json(&kalibr(&repo, &["--json", "review", "status", "A"]));
    assert_eq!(value["schema_version"], 2);
    assert_eq!(value["ok"], true);
    let data = &value["data"];
    assert_eq!(data["work_item"], "A");
    assert_eq!(data["base"], "refs/heads/main");
    assert_eq!(data["status"], "required");
    assert_eq!(data["required_by"], "required_on");
    assert_eq!(
        data["changed_paths"],
        serde_json::json!(["crates/core/a.rs"])
    );
    assert_eq!(
        data["matched_paths"],
        serde_json::json!(["crates/core/a.rs"])
    );
    assert!(data["merge_base"].is_string());
    assert!(data["fingerprint"].is_string());
    assert_eq!(data.get("receipt"), Some(&serde_json::Value::Null));
}

#[test]
#[ignore = "slow"]
fn record_json_returns_the_receipt_and_status_agrees() {
    let repo = changed_repo();
    let mut args = vec!["--json"];
    args.extend(RECORD);
    args.extend([
        "--impl-thinking",
        "high",
        "--reviewer-thinking",
        "medium",
        "--rounds",
        "2",
        "--summary",
        "all good",
    ]);
    let value = parse_json(&kalibr(&repo, &args));
    assert_eq!(value["ok"], true);
    let data = &value["data"];
    assert_eq!(data["status"], "approved");
    let receipt = &data["receipt"];
    assert_eq!(receipt["work_item"], "A");
    assert_eq!(receipt["impl_model"], "claude-opus");
    assert_eq!(receipt["impl_thinking"], "high");
    assert_eq!(receipt["reviewer_model"], "codex/gpt-6.2-sol");
    assert_eq!(receipt["reviewer_thinking"], "medium");
    assert_eq!(receipt["impl_family"], "anthropic");
    assert_eq!(receipt["reviewer_family"], "openai");
    assert_eq!(receipt["verdict"], "accept");
    assert_eq!(receipt["rounds"], 2);
    assert_eq!(receipt["summary"], "all good");
    assert_eq!(receipt["base"], "refs/heads/main");
    assert!(receipt["recorded_at_unix"].is_u64());
    assert_eq!(receipt["fingerprint"], data["fingerprint"]);

    let status = parse_json(&kalibr(&repo, &["--json", "review", "status", "A"]));
    assert_eq!(status["data"], *data);
}

#[test]
#[ignore = "slow"]
fn human_output_and_exit_codes_for_non_approved_statuses() {
    let repo = changed_repo();
    let out = kalibr(&repo, &RECORD);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.starts_with("review A: approved (base refs/heads/main, merge-base "),
        "{text}"
    );
    assert!(text.contains("crates/core/a.rs"), "{text}");
    assert!(text.contains("verdict accept"), "{text}");

    // A blocking verdict is data, not a failure: still exit 0, and records issues + prior history.
    let out = kalibr(
        &repo,
        &[
            "review",
            "record",
            "A",
            "--impl",
            "claude-opus",
            "--impl-thinking",
            "high",
            "--reviewer",
            "gpt-5",
            "--verdict",
            "fix_before_merge",
            "--issue",
            "tests",
            "--issue",
            "bug",
        ],
    );
    assert_eq!(out.status.code(), Some(0));
    let blocked = String::from_utf8_lossy(&out.stdout);
    assert!(blocked.contains(": blocked "), "{blocked}");
    assert!(blocked.contains("claude-opus@high"), "{blocked}");
    assert!(blocked.contains("issues: bug, tests"), "{blocked}");
    assert!(blocked.contains("history: 1 prior round(s)"), "{blocked}");
}

#[test]
#[ignore = "slow"]
fn a_recorded_review_stays_required_when_no_path_matches_and_says_why() {
    let repo = changed_repo();
    repo.write_config("[review]\ncross_family = true\nrequired_on = []\n");
    let status = |args: &[&str]| kalibr(&repo, args);

    let json = parse_json(&status(&["--json", "review", "status", "A"]));
    assert_eq!(json["data"]["status"], "not_required");
    assert_eq!(json["data"]["required_by"], serde_json::Value::Null);

    let mut record = vec!["--json"];
    record.extend(RECORD);
    let json = parse_json(&kalibr(&repo, &record));
    assert_eq!(json["data"]["status"], "approved");
    assert_eq!(json["data"]["required_by"], "receipt");

    repo.write("crates/core/a.rs", "fn edited_after_review() {}\n");
    let text = status(&["review", "status", "A"]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.starts_with("review A: stale "), "{text}");
    assert!(text.contains("required by: an existing receipt"), "{text}");
}

#[test]
fn errors_exit_nonzero_with_an_error_envelope() {
    let repo = changed_repo();
    let cases: [&[&str]; 5] = [
        &["--json", "review", "status", "NOPE"],
        &["--json", "review", "status", "A", "--base=-x"],
        &[
            "--json",
            "review",
            "record",
            "A",
            "--impl",
            "",
            "--reviewer",
            "gpt-5",
            "--verdict",
            "accept",
        ],
        &[
            "--json",
            "review",
            "record",
            "A",
            "--impl",
            "claude-opus",
            "--reviewer",
            "gpt-5",
            "--verdict",
            "accept",
            "--issue",
            "bug",
        ],
        &[
            "--json",
            "review",
            "record",
            "A",
            "--impl",
            "claude-opus",
            "--impl-thinking",
            "INVALID",
            "--reviewer",
            "gpt-5",
            "--verdict",
            "accept",
        ],
    ];
    let verdict_args: &[&str] = &[
        "review",
        "record",
        "A",
        "--impl",
        "a",
        "--reviewer",
        "b",
        "--verdict",
        "maybe",
    ];
    let bad_issue_args: &[&str] = &[
        "review",
        "record",
        "A",
        "--impl",
        "a",
        "--reviewer",
        "b",
        "--verdict",
        "block",
        "--issue",
        "style",
    ];
    let (outputs, verdict_out, issue_out) = std::thread::scope(|s| {
        let handles: Vec<_> = cases
            .iter()
            .map(|args| s.spawn(|| kalibr(&repo, args)))
            .collect();
        let v = s.spawn(|| kalibr(&repo, verdict_args));
        let i = s.spawn(|| kalibr(&repo, bad_issue_args));
        let outs: Vec<_> = handles
            .into_iter()
            .map(|h| match h.join() {
                Ok(out) => out,
                Err(_) => panic!("error case worker panicked"),
            })
            .collect();
        let Ok(v) = v.join() else {
            panic!("verdict worker panicked");
        };
        let Ok(i) = i.join() else {
            panic!("issue worker panicked");
        };
        (outs, v, i)
    });
    for (args, out) in cases.iter().zip(outputs) {
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let value = parse_json(&out);
        assert_eq!(value["ok"], false);
        assert!(value["error"].is_string());
    }
    // A verdict or issue outside the allowed set is a usage error (clap exit code 2).
    assert_eq!(verdict_out.status.code(), Some(2));
    assert_eq!(issue_out.status.code(), Some(2));
}

#[cfg(unix)]
#[test]
fn a_temp_dir_inside_the_worktree_is_rejected() {
    let repo = changed_repo();
    let scratch = repo.root().join("scratch");
    assert!(fs::create_dir(&scratch).is_ok());
    let Ok(out) = kalibr_command(&repo)
        .env("TMPDIR", &scratch)
        .args(["--json", "review", "status", "A"])
        .output()
    else {
        panic!("failed to run kalibr");
    };
    assert_eq!(out.status.code(), Some(1));
    let value = parse_json(&out);
    assert_eq!(value["ok"], false);
    let message = value["error"].as_str().unwrap_or_default();
    assert!(message.contains("not supported by review"), "{message}");
    assert!(message.contains("TMPDIR"), "{message}");
    // No snapshot directory was created inside the repository. (The macOS `/usr/bin/git`
    // launcher may drop an `xcrun_db` cache into TMPDIR, so the directory itself can be
    // non-empty; validation runs before any git process in this tool.)
    let created: Vec<String> = fs::read_dir(&scratch)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("kalibr-review-snap-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(created.is_empty(), "{created:?}");
}

#[test]
fn record_help_lists_the_families_declared_in_the_repository() {
    let repo = TempRepo::new();
    repo.write_config(
        "[review]\ncross_family = true\n[review.families]\nacme = [\"zorkon\", \"wibble\"]\nbeta = [\"quux\"]\n",
    );
    let out = kalibr(&repo, &["review", "record", "--help"]);
    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(
        help.contains("acme = zorkon, wibble; beta = quux"),
        "{help}"
    );
    assert!(!help.contains("sonnet"), "{help}");
}
