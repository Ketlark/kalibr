mod common;

use common::{TempDir, TempRepo, kalibr, parse_json};

const CLEAN_CONFIG: &str = r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"

[gate]
command = "true"
"#;

fn new_clean() -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config(CLEAN_CONFIG);
    repo.write_item(
        "OK-1",
        "priority = \"p1\"\nrank = 1\n",
        "Description.\n\n## Acceptance criteria\n- Works.\n",
    );
    repo.commit_empty("chore: seed");
    repo
}

#[test]
fn check_json_envelope_shape_on_clean_repo() {
    let repo = new_clean();
    let out = kalibr(&repo, &["--json", "check"]);
    assert_eq!(out.status.code(), Some(0));

    let val = parse_json(&out);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["ok"], true);
    assert_eq!(val["data"]["errors"], 0);
    assert_eq!(val["data"]["warnings"], 0);
    assert_eq!(val["data"]["findings"], serde_json::json!([]));
}

#[test]
fn check_exits_zero_with_warnings_only() {
    let repo = new_clean();
    repo.write_item(
        "WARN-1",
        "priority = \"p1\"\nrank = 1\n",
        "Description without acceptance heading.\n",
    );

    let (json_out, human_out) = std::thread::scope(|s| {
        let j = s.spawn(|| kalibr(&repo, &["--json", "check"]));
        let h = s.spawn(|| kalibr(&repo, &["check"]));
        let Ok(j) = j.join() else {
            panic!("json check worker panicked");
        };
        let Ok(h) = h.join() else {
            panic!("human check worker panicked");
        };
        (j, h)
    });
    assert_eq!(json_out.status.code(), Some(0));
    let val = parse_json(&json_out);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["ok"], true);
    assert_eq!(val["data"]["errors"], 0);
    assert_eq!(val["data"]["warnings"], 1);
    assert_eq!(
        val["data"]["findings"][0]["code"],
        "item_missing_acceptance"
    );
    assert_eq!(val["data"]["findings"][0]["severity"], "warn");
    assert_eq!(val["data"]["findings"][0]["subject"], "WARN-1");
    assert!(val["data"]["findings"][0]["fix_hint"].is_string());

    assert_eq!(human_out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(stdout.contains("warn item_missing_acceptance WARN-1:"));
    assert!(stdout.contains("(hint:"));
    assert!(stdout.contains("check passed: 0 errors, 1 warning"));
}

#[test]
fn check_exits_one_with_errors_while_emitting_ok_envelope() {
    let repo = new_clean();
    // Remove [gate] to produce a gate_missing error.
    repo.write_config(
        "work_items_dir = \"docs/work-items\"\ntrailer = \"Work-Item\"\nbase_branch = \"main\"\n",
    );

    let (json_out, human_out) = std::thread::scope(|s| {
        let j = s.spawn(|| kalibr(&repo, &["--json", "check"]));
        let h = s.spawn(|| kalibr(&repo, &["check"]));
        let Ok(j) = j.join() else {
            panic!("json check worker panicked");
        };
        let Ok(h) = h.join() else {
            panic!("human check worker panicked");
        };
        (j, h)
    });
    assert_eq!(json_out.status.code(), Some(1));
    let val = parse_json(&json_out);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["ok"], false);
    assert_eq!(val["data"]["errors"], 1);
    assert_eq!(val["data"]["warnings"], 0);
    assert_eq!(val["data"]["findings"][0]["code"], "gate_missing");
    assert_eq!(val["data"]["findings"][0]["severity"], "error");

    assert_eq!(human_out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(stdout.contains("error gate_missing [gate]:"));
    assert!(stdout.contains("check FAILED: 1 error, 0 warnings"));
}

#[test]
fn check_outside_git_repo_exits_one_with_error_envelope() {
    let dir = TempDir::new("cli-check-non-repo");
    let out = kalibr(&dir, &["--json", "check"]);
    assert_eq!(out.status.code(), Some(1));
    let val = parse_json(&out);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], false);
    assert!(val["error"].is_string());
}
