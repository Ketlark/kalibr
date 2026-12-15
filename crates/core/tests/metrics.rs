//! Real-Git integration tests for `kalibr_core::metrics`: fixed commit dates, trailer reading,
//! deleted-fiche lane extraction, prod/test/binary/fiche numstat accounting, and merge exclusion.

use std::collections::BTreeMap;
use std::fs;

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Error;
use kalibr_core::metrics::{
    MetricsError, UNKNOWN_LANE, collect_deliveries, compute_retro, compute_stats,
};

mod common;

use common::TempRepo;

/// Commit all changes with fixed author & committer timestamps (Unix seconds, UTC).
fn commit_at(repo: &TempRepo, unix_ts: u64, message: &str) -> String {
    repo.git(&["add", "-A"]);
    let date = format!("{unix_ts} +0000");
    let out = common::git_command()
        .env("GIT_CONFIG_GLOBAL", repo.git_config_path())
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .arg("-C")
        .arg(repo.root())
        .args([
            "-c",
            "user.name=Kalibr Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            message,
        ])
        .output();
    match out {
        Ok(o) if o.status.success() => repo.git(&["rev-parse", "HEAD"]),
        other => panic!("dated commit failed: {other:?}"),
    }
}

#[test]
fn stats_reads_windowed_trailers_deleted_fiche_lanes_and_numstat_splits() {
    let repo = TempRepo::new();
    let now: u64 = 1_750_000_000;
    let day: u64 = 86_400;

    // Seed backlog items and config before the 14-day window.
    repo.write_config("work_items_dir = \"docs/work-items\"\ntrailer = \"Work-Item\"\n");
    repo.write_item("OLD-1", "lane = \"core\"\n", "Old item\n");
    repo.write_item("CORE-1", "lane = \"core\"\n", "Core item\n");
    repo.write_item("CLI-1", "lane = \"cli\"\n", "CLI item\n");
    // Unparseable fiche -> lane must fall back to "unknown".
    repo.write("docs/work-items/BROKEN-1.md", "not frontmatter at all\n");
    commit_at(&repo, now - 30 * day, "chore: seed backlog");

    // 1) Delivery outside the 14-day window (20 days ago) -> must be excluded.
    assert!(fs::remove_file(repo.root().join("docs/work-items/OLD-1.md")).is_ok());
    repo.write("src/old.rs", "fn old() {}\n");
    commit_at(
        &repo,
        now - 20 * day,
        "feat(core): old delivery\n\nWork-Item: OLD-1\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 1",
    );

    // 2) Regular non-trailer commit inside the window -> must be ignored.
    repo.write("README.md", "hello\n");
    commit_at(&repo, now - 10 * day, "docs: update readme");

    // 3) Delivery inside window WITH review trailers (2 rounds), prod + test + binary + fiche deletion.
    assert!(fs::remove_file(repo.root().join("docs/work-items/CORE-1.md")).is_ok());
    repo.write(
        "src/engine.rs",
        "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n",
    ); // +4 prod
    repo.write("tests/engine.rs", "fn t1() {}\nfn t2() {}\n"); // +2 test
    // Binary file containing NUL bytes: counts 0 prod and 0 test lines.
    assert!(fs::create_dir_all(repo.root().join("assets")).is_ok());
    assert!(
        fs::write(
            repo.root().join("assets/logo.bin"),
            b"\x00\x01\x02\xff\x00bin"
        )
        .is_ok()
    );
    commit_at(
        &repo,
        now - 5 * day,
        "feat(core): add engine\n\nWork-Item: CORE-1\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 2\nReview-Issues: bug,tests\nImpl-Thinking: high\nReviewer-Thinking: medium",
    );

    // 4) Delivery inside window WITHOUT review trailers -> `null` model bucket, `cli` lane.
    assert!(fs::remove_file(repo.root().join("docs/work-items/CLI-1.md")).is_ok());
    repo.write("src/cli.rs", "fn run() {}\nfn fmt() {}\n"); // +2 prod
    repo.write("src/cli_test.rs", "fn check() {}\n"); // +1 test
    let cli_1_sha = commit_at(
        &repo,
        now - 2 * day,
        "feat(cli): add cli\n\nWork-Item: CLI-1",
    );

    // 5) Delivery inside window with unparseable fiche -> `unknown` lane, reviewed 1 round.
    assert!(fs::remove_file(repo.root().join("docs/work-items/BROKEN-1.md")).is_ok());
    repo.write("src/tests.rs", "fn unit() {}\nfn unit2() {}\n"); // +2 test, 0 prod
    commit_at(
        &repo,
        now - day,
        "fix(core): broken fiche\n\nWork-Item: BROKEN-1\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 1",
    );

    // 5b) Post-delivery rework: a `fix` on CORE-1's prod file 3 days after its delivery, and a
    // revert of CLI-1 (touching an unrelated file, so only the exact signal can match it).
    // BROKEN-1 is itself a `fix(core)` delivery, but it only touches a test file: no rework.
    repo.write(
        "src/engine.rs",
        "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\nfn e() {}\n",
    );
    commit_at(&repo, now - 2 * day, "fix(core): patch engine");
    repo.write("src/unrelated.rs", "fn u() {}\n");
    commit_at(
        &repo,
        now - day / 2,
        &format!("Revert \"feat(cli): add cli\"\n\nThis reverts commit {cli_1_sha}."),
    );

    // 6) Merge commit inside window carrying a trailer -> excluded (`--no-merges`).
    repo.git(&["checkout", "-q", "-b", "side"]);
    repo.write("side.txt", "side\n");
    commit_at(&repo, now - 1000, "chore: side commit");
    repo.git(&["checkout", "-q", "main"]);
    let merge_date = format!("{} +0000", now - 500);
    let merge = common::git_command()
        .env("GIT_CONFIG_GLOBAL", repo.git_config_path())
        .env("GIT_AUTHOR_DATE", &merge_date)
        .env("GIT_COMMITTER_DATE", &merge_date)
        .arg("-C")
        .arg(repo.root())
        .args([
            "-c",
            "user.name=Kalibr Test",
            "-c",
            "user.email=test@example.invalid",
            "merge",
            "--no-ff",
            "-q",
            "side",
            "-m",
            "merge: side\n\nWork-Item: MERGE-1",
        ])
        .output();
    assert!(merge.is_ok_and(|o| o.status.success()), "merge failed");

    let config = match ProjectConfig::load(repo.root()) {
        Ok(cfg) => cfg,
        Err(err) => panic!("config load failed: {err}"),
    };

    let records = match collect_deliveries(repo.root(), &config, 14, now) {
        Ok(r) => r,
        Err(err) => panic!("collect_deliveries failed: {err}"),
    };
    let ids: Vec<&str> = records.iter().map(|r| r.work_item.as_str()).collect();
    assert_eq!(ids, ["BROKEN-1", "CLI-1", "CORE-1"]);
    assert_eq!(records[0].impl_thinking, None);
    assert_eq!(records[0].reviewer_thinking, None);
    assert!(records[0].review_issues.is_empty());
    assert!(records[1].review_issues.is_empty());
    assert_eq!(records[2].impl_thinking.as_deref(), Some("high"));
    assert_eq!(records[2].reviewer_thinking.as_deref(), Some("medium"));
    assert_eq!(records[2].review_issues, ["bug", "tests"]);

    let report = match compute_stats(repo.root(), &config, 14, now) {
        Ok(r) => r,
        Err(err) => panic!("compute_stats failed: {err}"),
    };
    assert_eq!(report.deliveries, 3);
    assert_eq!(report.window.days, 14);
    assert_eq!(report.window.since_unix, now - 14 * day);
    assert_eq!(report.window.until_unix, now);

    // By model: claude-opus (2 deliveries: CORE-1 + BROKEN-1) and null (1 delivery: CLI-1).
    assert_eq!(report.by_model.len(), 2);
    let claude = &report.by_model[0];
    assert_eq!(claude.model.as_deref(), Some("claude-opus"));
    assert_eq!(claude.deliveries, 2);
    assert_eq!(claude.reviewed, 2);
    assert_eq!(claude.first_round_accepts, 1);
    assert_eq!(claude.median_review_rounds, Some(1.5));
    // CORE-1: 4 prod, 2 test (binary & fiche = 0); BROKEN-1: 0 prod, 2 test (fiche = 0).
    assert_eq!(claude.prod_lines_added, 4);
    assert_eq!(claude.prod_lines_deleted, 0);
    assert_eq!(claude.test_lines_added, 4);
    assert_eq!(claude.test_lines_deleted, 0);
    assert_eq!(claude.test_to_prod_ratio, Some(1.0));
    assert_eq!(
        claude.review_issues,
        BTreeMap::from([("bug".to_string(), 1), ("tests".to_string(), 1)])
    );

    let unrecorded = &report.by_model[1];
    assert_eq!(unrecorded.model, None);
    assert_eq!(unrecorded.deliveries, 1);
    assert_eq!(unrecorded.reviewed, 0);
    assert_eq!(unrecorded.first_round_accepts, 0);
    assert_eq!(unrecorded.median_review_rounds, None);
    assert_eq!(unrecorded.prod_lines_added, 2);
    assert_eq!(unrecorded.test_lines_added, 1);
    assert_eq!(unrecorded.test_to_prod_ratio, Some(0.5));
    assert!(unrecorded.review_issues.is_empty());

    // By lane: cli, core, unknown (1 delivery each, sorted alphabetically on tie).
    let lanes: Vec<(&str, u32)> = report
        .by_lane
        .iter()
        .map(|l| (l.lane.as_str(), l.deliveries))
        .collect();
    assert_eq!(lanes, [("cli", 1), ("core", 1), (UNKNOWN_LANE, 1)]);
    assert_eq!(report.by_lane[2].prod_lines_added, 0);
    assert_eq!(report.by_lane[2].test_lines_added, 2);
    assert_eq!(report.by_lane[2].test_to_prod_ratio, None);

    // By reviewer: gpt-5 reviewed 2 deliveries, 1 first-round accept.
    assert_eq!(report.by_reviewer.len(), 1);
    assert_eq!(report.by_reviewer[0].model, "gpt-5");
    assert_eq!(report.by_reviewer[0].reviews, 2);
    assert_eq!(report.by_reviewer[0].first_round_accepts, 1);

    // The thinking detail views split the same deliveries; `by_model` / `by_reviewer` are unchanged.
    let model_levels: Vec<(Option<&str>, Option<&str>, u32)> = report
        .by_model_thinking
        .iter()
        .map(|r| {
            (
                r.stats.model.as_deref(),
                r.thinking.as_deref(),
                r.stats.deliveries,
            )
        })
        .collect();
    assert_eq!(
        model_levels,
        [
            (Some("claude-opus"), Some("high"), 1),
            (Some("claude-opus"), None, 1),
            (None, None, 1),
        ]
    );
    assert_eq!(report.by_model_thinking[0].stats.review_issues.len(), 2);
    let reviewer_levels: Vec<(&str, Option<&str>, u32, u32)> = report
        .by_reviewer_thinking
        .iter()
        .map(|r| {
            (
                r.stats.model.as_str(),
                r.thinking.as_deref(),
                r.stats.reviews,
                r.stats.first_round_accepts,
            )
        })
        .collect();
    assert_eq!(
        reviewer_levels,
        [("gpt-5", Some("medium"), 1, 0), ("gpt-5", None, 1, 1)]
    );

    // `compute_retro` reads the exact same deliveries and marks <5 deliveries insufficient_data.
    let retro = match compute_retro(repo.root(), &config, 14, now) {
        Ok(r) => r,
        Err(err) => panic!("compute_retro failed: {err}"),
    };
    assert_eq!(retro.deliveries, 3);
    assert!(retro.insufficient_data);
    // Rework: CORE-1 (claude-opus, core) reworked by the day-3 fix; CLI-1 (unrecorded, cli)
    // reverted; BROKEN-1 untouched (matrix order: model-recorded rows before unrecorded). Every row flags the approximate heuristic.
    let rework: Vec<(&str, u32, u32)> = retro
        .matrix
        .iter()
        .map(|row| {
            (
                row.lane.as_str(),
                row.deliveries_reverted,
                row.deliveries_reworked,
            )
        })
        .collect();
    assert_eq!(
        rework,
        [("core", 0, 1), (UNKNOWN_LANE, 0, 0), ("cli", 1, 0)]
    );
    assert!(retro.matrix.iter().all(|row| row.rework_is_approximate));
    assert!(retro.alerts.is_empty());
    assert_eq!(retro.reviewers.len(), 1);
    assert_eq!(retro.reviewers[0].reviewer_model, "gpt-5");
    assert_eq!(retro.reviewers[0].first_round_accepts, 1);
    assert_eq!(retro.reviewers[0].multi_round_reviews, 1);
    assert!(retro.reviewers[0].insufficient_data);
}

#[test]
fn stats_handles_unborn_head_and_rejects_zero_days() {
    let repo = TempRepo::new();
    repo.write_config("work_items_dir = \"docs/work-items\"\ntrailer = \"Work-Item\"\n");
    let config = match ProjectConfig::load(repo.root()) {
        Ok(cfg) => cfg,
        Err(err) => panic!("config load failed: {err}"),
    };

    let empty = match compute_stats(repo.root(), &config, 14, 1_750_000_000) {
        Ok(r) => r,
        Err(err) => panic!("unborn head should succeed with empty report: {err}"),
    };
    assert_eq!(empty.deliveries, 0);
    assert!(empty.by_model.is_empty());

    let empty_retro = match compute_retro(repo.root(), &config, 30, 1_750_000_000) {
        Ok(r) => r,
        Err(err) => panic!("unborn head should succeed with empty retro report: {err}"),
    };
    assert_eq!(empty_retro.deliveries, 0);
    assert!(empty_retro.insufficient_data);
    assert!(empty_retro.alerts.is_empty());

    let zero = compute_stats(repo.root(), &config, 0, 1_750_000_000);
    assert!(matches!(
        zero,
        Err(Error::Metrics(MetricsError::InvalidDays))
    ));

    let zero_retro = compute_retro(repo.root(), &config, 0, 1_750_000_000);
    assert!(matches!(
        zero_retro,
        Err(Error::Metrics(MetricsError::InvalidDays))
    ));
}
