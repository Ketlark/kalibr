//! Wiring tests for `init`, `config`, `stats`, `retro`, and human-mode errors.

use std::fs;

use crate::common::{TempDir, TempRepo, kalibr, parse_json};

#[test]
fn init_fresh_existing_error_force_and_json() {
    let dir = TempDir::new("cli-init");

    // Fresh directory, human mode.
    let out = kalibr(&dir, &["init"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("initialized "), "{stdout}");
    assert!(stdout.contains("next steps:"), "{stdout}");
    assert!(stdout.contains("kalibr new"), "{stdout}");
    assert!(stdout.contains("kalibr ready"), "{stdout}");
    assert!(stdout.contains("[gate].command"), "{stdout}");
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
    assert_eq!(err["schema_version"], 2);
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
    assert_eq!(val["schema_version"], 2);
    assert_eq!(val["ok"], true);
    assert!(val["data"]["config_path"].is_string(), "{val}");
    assert!(val["data"]["work_items_path"].is_string(), "{val}");
    assert_eq!(val["data"]["base_branch"], "main");
    assert_eq!(val["data"]["gate"], serde_json::Value::Null);
    let contents = fs::read_to_string(dir.path().join(".delivery.toml")).unwrap_or_default();
    assert!(contents.contains("base_branch = \"main\""), "{contents}");
}

#[test]
fn init_detects_gate_and_base_and_agents_is_idempotent() {
    let repo = TempRepo::new();
    repo.git(&["checkout", "-q", "-b", "trunk"]);
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    repo.write("AGENTS.md", "# Existing Rules\nKeep it minimal.\n");

    let out = kalibr(&repo, &["--json", "init", "--agents"]);
    assert_eq!(out.status.code(), Some(0));
    let val = parse_json(&out);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["base_branch"], "trunk");
    assert_eq!(val["data"]["gate"], "cargo test");

    let agents_path = repo.root().join("AGENTS.md");
    let after_first = fs::read(&agents_path).unwrap_or_default();
    let after_first_str = String::from_utf8_lossy(&after_first);
    assert!(after_first_str.starts_with("# Existing Rules\nKeep it minimal.\n"));
    assert!(after_first_str.contains("<!-- kalibr:start -->"));
    assert!(after_first_str.contains("kalibr finish <ID>"));

    // Running `init --agents` without `--force` fails without modifying AGENTS.md.
    let no_force = kalibr(&repo, &["init", "--agents"]);
    assert_eq!(no_force.status.code(), Some(1));

    // Running `init --agents --force` twice yields byte-identical AGENTS.md and human next steps.
    let forced = kalibr(&repo, &["init", "--agents", "--force"]);
    assert_eq!(forced.status.code(), Some(0));
    let human = String::from_utf8_lossy(&forced.stdout);
    assert!(human.contains("next steps:"), "{human}");
    assert!(!human.contains("[gate].command"), "{human}");
    let after_second = fs::read(&agents_path).unwrap_or_default();
    assert_eq!(after_first, after_second);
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
    assert_eq!(val["schema_version"], 2);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["work_items_dir"], "items");
    assert_eq!(val["data"]["trailer"], "Closes");
    assert_eq!(val["data"]["base_branch"], "trunk");
    assert_eq!(val["data"]["finish_mode"], "pr");
}

#[test]
fn stats_is_visible_in_help_and_reports_human_json_and_invalid_days() {
    let repo = TempRepo::new();
    repo.write_config("work_items_dir = \"docs/work-items\"\ntrailer = \"Work-Item\"\n");
    repo.write_item("CORE-1", "lane = \"core\"\n", "Body\n");
    repo.commit_all("chore: seed");
    assert!(fs::remove_file(repo.root().join("docs/work-items/CORE-1.md")).is_ok());
    repo.write("src/lib.rs", "pub fn ok() {}\n");
    repo.write("tests/ok.rs", "fn t() {}\n");
    repo.commit_all(
        "feat(core): ship\n\nWork-Item: CORE-1\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 2\nReview-Issues: tests\nImpl-Thinking: high\nReviewer-Thinking: medium",
    );

    let (help_out, json_out, human_out, zero_out) = std::thread::scope(|s| {
        let help = s.spawn(|| kalibr(&repo, &["--help"]));
        let j = s.spawn(|| kalibr(&repo, &["--json", "stats", "--days", "7"]));
        let h = s.spawn(|| kalibr(&repo, &["stats"]));
        let z = s.spawn(|| kalibr(&repo, &["--json", "stats", "--days", "0"]));
        let Ok(help) = help.join() else {
            panic!("help worker panicked");
        };
        let Ok(j) = j.join() else {
            panic!("stats json worker panicked");
        };
        let Ok(h) = h.join() else {
            panic!("stats human worker panicked");
        };
        let Ok(z) = z.join() else {
            panic!("stats zero worker panicked");
        };
        (help, j, h, z)
    });

    assert_eq!(help_out.status.code(), Some(0));
    let help_stdout = String::from_utf8_lossy(&help_out.stdout);
    assert!(
        help_stdout
            .lines()
            .any(|l| l.trim_start().starts_with("stats")),
        "`stats` must appear in --help:\n{help_stdout}"
    );

    assert_eq!(json_out.status.code(), Some(0));
    assert!(json_out.stderr.is_empty());
    let val = parse_json(&json_out);
    assert_eq!(val["schema_version"], 2);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["window"]["days"], 7);
    assert_eq!(val["data"]["deliveries"], 1);
    assert_eq!(val["data"]["by_model"][0]["model"], "claude-opus");
    assert!(val["data"]["by_model"][0].get("thinking").is_none());
    assert_eq!(val["data"]["by_model_thinking"][0]["model"], "claude-opus");
    assert_eq!(val["data"]["by_model_thinking"][0]["thinking"], "high");
    assert_eq!(val["data"]["by_model"][0]["review_issues"]["tests"], 1);
    assert_eq!(val["data"]["by_lane"][0]["lane"], "core");
    assert_eq!(val["data"]["by_reviewer"][0]["model"], "gpt-5");
    assert_eq!(val["data"]["by_reviewer_thinking"][0]["thinking"], "medium");

    assert_eq!(human_out.status.code(), Some(0));
    assert!(human_out.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(
        stdout.contains("delivery stats (last 14 days): 1 delivery"),
        "{stdout}"
    );
    assert!(stdout.contains("claude-opus@high"), "{stdout}");
    assert!(stdout.contains("tests:1"), "{stdout}");
    assert!(stdout.contains("core"), "{stdout}");
    assert!(stdout.contains("gpt-5@medium"), "{stdout}");

    assert_eq!(zero_out.status.code(), Some(1));
    assert!(zero_out.stderr.is_empty());
    let err = parse_json(&zero_out);
    assert_eq!(err["schema_version"], 2);
    assert_eq!(err["ok"], false);
    assert!(
        err["error"].as_str().is_some_and(|m| m.contains("days")),
        "{err}"
    );
}

/// A waived delivery is told apart from a reviewed and from an unreviewed one in the human
/// tables: `del`, `rev`, `waiv` per model row.
#[test]
fn stats_human_output_counts_waived_deliveries_apart_from_reviewed_ones() {
    let repo = TempRepo::new();
    repo.write_config("work_items_dir = \"docs/work-items\"\ntrailer = \"Work-Item\"\n");
    repo.write_item("CORE-1", "lane = \"core\"\n", "Body\n");
    repo.write_item("CORE-2", "lane = \"core\"\n", "Body\n");
    repo.commit_all("chore: seed");
    assert!(fs::remove_file(repo.root().join("docs/work-items/CORE-1.md")).is_ok());
    repo.write("src/a.rs", "pub fn a() {}\n");
    repo.commit_all(
        "feat(core): reviewed\n\nWork-Item: CORE-1\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 1",
    );
    assert!(fs::remove_file(repo.root().join("docs/work-items/CORE-2.md")).is_ok());
    repo.write("src/b.rs", "pub fn b() {}\n");
    repo.commit_all(
        "feat(core): waived\n\nWork-Item: CORE-2\nImpl-Model: gpt-5-codex\nReview-Waived: data only",
    );

    let out = kalibr(&repo, &["stats"]);

    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let header: Vec<&str> = stdout
        .lines()
        .find(|l| l.trim_start().starts_with("model "))
        .map(|l| l.split_whitespace().take(4).collect())
        .unwrap_or_default();
    assert_eq!(header, ["model", "del", "rev", "waiv"], "{stdout}");
    let counts = |model: &str| -> Vec<String> {
        stdout
            .lines()
            .find(|l| l.trim_start().starts_with(model))
            .map(|l| {
                l.split_whitespace()
                    .skip(1)
                    .take(3)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(counts("claude-opus"), ["1", "1", "0"], "{stdout}");
    assert_eq!(counts("gpt-5-codex"), ["1", "0", "1"], "{stdout}");
}

#[test]
#[ignore = "slow"]
fn retro_is_visible_in_help_and_reports_human_json_and_invalid_days() {
    let repo = TempRepo::new();
    repo.write_config("work_items_dir = \"docs/work-items\"\ntrailer = \"Work-Item\"\n");
    for i in 1..=5 {
        let id = format!("TL-{i}");
        let lane = if i <= 2 { "tooling" } else { "core" };
        repo.write_item(&id, &format!("lane = \"{lane}\"\n"), "Body\n");
    }
    repo.commit_all("chore: seed");
    for i in 1..=5 {
        let id = format!("TL-{i}");
        assert!(fs::remove_file(repo.root().join(format!("docs/work-items/{id}.md"))).is_ok());
        repo.write(&format!("src/f{i}.rs"), "pub fn ok() {}\n");
        repo.write(&format!("tests/f{i}.rs"), "fn t() {}\n");
        let rounds = if i == 1 { 2 } else { 1 };
        repo.commit_all(&format!(
            "feat(core): ship {id}\n\nWork-Item: {id}\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: {rounds}"
        ));
    }

    let (help_out, json_out, human_out, zero_out) = std::thread::scope(|s| {
        let help = s.spawn(|| kalibr(&repo, &["--help"]));
        let j = s.spawn(|| kalibr(&repo, &["--json", "retro", "--days", "7"]));
        let h = s.spawn(|| kalibr(&repo, &["retro"]));
        let z = s.spawn(|| kalibr(&repo, &["--json", "retro", "--days", "0"]));
        let Ok(help) = help.join() else {
            panic!("help worker panicked");
        };
        let Ok(j) = j.join() else {
            panic!("retro json worker panicked");
        };
        let Ok(h) = h.join() else {
            panic!("retro human worker panicked");
        };
        let Ok(z) = z.join() else {
            panic!("retro zero worker panicked");
        };
        (help, j, h, z)
    });

    assert_eq!(help_out.status.code(), Some(0));
    let help_stdout = String::from_utf8_lossy(&help_out.stdout);
    assert!(
        help_stdout
            .lines()
            .any(|l| l.trim_start().starts_with("retro")),
        "`retro` must appear in --help:\n{help_stdout}"
    );

    assert_eq!(json_out.status.code(), Some(0));
    assert!(json_out.stderr.is_empty());
    let val = parse_json(&json_out);
    assert_eq!(val["schema_version"], 2);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["window"]["days"], 7);
    assert_eq!(val["data"]["deliveries"], 5);
    assert_eq!(val["data"]["insufficient_data"], false);
    assert_eq!(val["data"]["reviewer_rounds"][0]["rounds_recorded"], 5);
    assert!(val["data"].get("alerts").is_none());

    assert_eq!(human_out.status.code(), Some(0));
    assert!(human_out.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(
        stdout.contains("retro (last 30 days): 5 deliveries\n"),
        "{stdout}"
    );
    assert!(stdout.contains("review rounds by reviewer:"), "{stdout}");
    assert!(!stdout.contains("alerts:"), "{stdout}");
    assert!(stdout.contains("claude-opus"), "{stdout}");
    assert!(stdout.contains("gpt-5"), "{stdout}");

    assert_eq!(zero_out.status.code(), Some(1));
    assert!(zero_out.stderr.is_empty());
    let err = parse_json(&zero_out);
    assert_eq!(err["schema_version"], 2);
    assert_eq!(err["ok"], false);
    assert!(
        err["error"].as_str().is_some_and(|m| m.contains("days")),
        "{err}"
    );
}

#[test]
fn help_documents_json_refusal_semantics_and_where_model_families_are_declared() {
    // Help needs no repository.
    let dir = TempDir::new("cli-help");
    let text = |args: &[&str]| String::from_utf8_lossy(&kalibr(&dir, args).stdout).into_owned();
    assert!(text(&["finish", "--help"]).contains("data.success"));
    assert!(text(&["check", "--help"]).contains("data.ok"));
    let record = text(&["review", "record", "--help"]);
    // No repository here: the help still says where the families come from.
    assert!(record.contains("[review.families]"), "{record}");
}

/// The instruction-bearing surfaces point at the workflow text the binary serves; none restates
/// a review rule (it lives once, in `kalibr_core::config::WORKFLOW_TEXT`). Each listed file must
/// exist and be readable: a moved file fails here instead of silently leaving the guard empty.
#[test]
fn instruction_surfaces_restate_no_review_rule() {
    const SURFACES: [&str; 5] = [
        "adapters/skill/SKILL.md",
        "docs/agents.md",
        "adapters/paseo/README.md",
        "adapters/paseo/OVERVIEW.md",
        "adapters/paseo/server/agent-open.ts",
    ];
    const RESTATEMENTS: [&str; 9] = [
        "let `finish` proceed",
        "only `not_required`",
        "another model family",
        "different model family",
        "same_family_violation",
        "unknown_family",
        "ambiguous_family",
        "required_on",
        "do not commit",
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut hits = Vec::new();
    for surface in SURFACES {
        let text = match fs::read_to_string(root.join(surface)) {
            Ok(text) => text.to_lowercase(),
            Err(err) => panic!("cannot read the guarded surface {surface}: {err}"),
        };
        for needle in RESTATEMENTS {
            if text.contains(needle) {
                hits.push(format!("{surface}: `{needle}`"));
            }
        }
    }
    assert!(hits.is_empty(), "restated review rule: {hits:#?}");
}
