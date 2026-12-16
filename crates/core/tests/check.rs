use std::fs;
use std::path::Path;

use crate::common::{TempDir, TempRepo, git_command};
use kalibr_core::check::{CheckError, CheckReport, Severity, run_check, run_check_since};
use kalibr_core::error::Error;

const CLEAN_CONFIG: &str = r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
finish_mode = "merge"
metrics_file = ".kalibr/deliveries.jsonl"

[gate]
command = "git diff --stat {{base}}..HEAD && true"

[review]
cross_family = true
required_on = []
"#;

fn new_clean() -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config(CLEAN_CONFIG);
    write_check_item(
        &repo,
        "ITEM-1",
        "p1",
        10,
        &[],
        "Implement feature.\n\n## Acceptance criteria\n- Works as expected.\n",
    );
    repo.commit_empty("chore: seed repository");
    repo
}

fn new_clean_committed() -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config(CLEAN_CONFIG);
    write_check_item(
        &repo,
        "ITEM-1",
        "p1",
        10,
        &[],
        "Implement feature.\n\n## Acceptance criteria\n- Works as expected.\n",
    );
    repo.commit_all("chore: seed repository");
    repo
}

fn write_check_item(
    repo: &TempRepo,
    id: &str,
    priority: &str,
    rank: u32,
    deps: &[&str],
    body: &str,
) {
    let deps = deps
        .iter()
        .map(|d| format!("\"{d}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let extra = format!("priority = \"{priority}\"\nrank = {rank}\ndepends_on = [{deps}]\n");
    repo.write_item(id, &extra, body);
}

fn check(repo: &TempRepo) -> CheckReport {
    match run_check(repo.root()) {
        Ok(report) => report,
        Err(err) => panic!("run_check failed: {err}"),
    }
}

fn codes(report: &CheckReport) -> Vec<&str> {
    report.findings.iter().map(|f| f.code.as_str()).collect()
}

#[test]
fn non_repository_is_an_error_not_a_finding() {
    let dir = TempDir::new("check-non-repo");
    let res = run_check(dir.path());
    assert!(matches!(res, Err(Error::Git { .. })));
}

#[test]
fn clean_repo_has_no_findings() {
    let repo = new_clean();
    let before_status = repo.git(&["status", "--porcelain"]);
    let before_head = repo.git(&["rev-parse", "HEAD"]);

    let report = check(&repo);
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 0);
    assert!(report.findings.is_empty());

    // Read-only invariant: repo state is untouched.
    assert_eq!(before_status, repo.git(&["status", "--porcelain"]));
    assert_eq!(before_head, repo.git(&["rev-parse", "HEAD"]));
}

#[test]
fn missing_config_reports_config_invalid_and_skips_config_dependent_checks() {
    let repo = TempRepo::new();
    repo.commit_empty("chore: empty");

    let report = check(&repo);
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["config_invalid"]);
    assert_eq!(report.findings[0].severity, Severity::Error);
    assert!(report.findings[0].fix_hint.is_some());
}

#[test]
fn invalid_config_reports_config_invalid() {
    let repo = new_clean();
    repo.write_config("trailer = \"bad trailer\"\n");

    let report = check(&repo);
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(codes(&report), vec!["config_invalid"]);
}

/// `kalibr check` validates `[commit]` through the config loader: a blank `message_check` is
/// `config_invalid`, and a valid table adds no finding.
#[test]
fn invalid_commit_table_reports_config_invalid() {
    let repo = new_clean();
    let config = fs::read_to_string(repo.root().join(".delivery.toml")).unwrap_or_default();
    repo.write_config(&format!(
        "{config}\n[commit]\nmessage_check = \"npx commitlint\"\n"
    ));
    let report = check(&repo);
    assert!(
        !codes(&report).contains(&"config_invalid"),
        "a valid table is accepted: {report:?}"
    );

    repo.write_config(&format!("{config}\n[commit]\nmessage_check = \" \"\n"));
    let report = check(&repo);
    assert_eq!(codes(&report), vec!["config_invalid"]);
    assert!(report.findings[0].message.contains("commit.message_check"));
}

#[test]
fn missing_gate_reports_gate_missing_error() {
    let repo = new_clean();
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
"#,
    );

    let report = check(&repo);
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["gate_missing"]);
    assert_eq!(report.findings[0].severity, Severity::Error);
}

#[test]
fn malformed_gate_placeholder_reports_warning_only() {
    let repo = new_clean();
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"

[gate]
command = "git diff {{base}}..HEAD && echo {{branch}} {{ base }}"
"#,
    );

    let report = check(&repo);
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 2);
    assert_eq!(
        codes(&report),
        vec!["gate_placeholder_malformed", "gate_placeholder_malformed"]
    );
    assert_eq!(report.findings[0].severity, Severity::Warn);
    assert_eq!(report.findings[0].subject, "{{ base }}");
    assert_eq!(report.findings[1].subject, "{{branch}}");
}

#[test]
fn missing_base_branch_reports_error() {
    let repo = new_clean();
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "nonexistent-main"

[gate]
command = "true"
"#,
    );

    let report = check(&repo);
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["base_branch_missing"]);
    assert_eq!(report.findings[0].subject, "nonexistent-main");
}

#[test]
fn missing_work_items_dir_is_a_clean_empty_backlog() {
    let repo = new_clean();
    assert!(fs::remove_dir_all(repo.root().join("docs/work-items")).is_ok());

    let report = check(&repo);
    assert!(report.ok);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
}

#[test]
fn invalid_backlog_reports_backlog_invalid_and_still_runs_other_checks() {
    let repo = new_clean();
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
"#,
    );
    repo.write("docs/work-items/BROKEN.md", "# no frontmatter here\n");

    let report = check(&repo);
    assert!(!report.ok);
    assert_eq!(report.errors, 2);
    assert_eq!(codes(&report), vec!["backlog_invalid", "gate_missing"]);
    assert!(report.findings[0].message.contains("missing frontmatter"));
}

#[test]
fn priority_waiting_reports_one_error_per_item_with_the_on_hold_hint() {
    let repo = new_clean();
    let body = "Body.\n\n## Acceptance criteria\n- OK.\n";
    write_check_item(&repo, "WAIT-B", "waiting", 2, &[], body);
    write_check_item(&repo, "WAIT-A", "waiting", 1, &[], body);

    let report = check(&repo);
    assert!(!report.ok);
    assert_eq!(report.errors, 2, "{:?}", report.findings);
    assert_eq!(
        codes(&report),
        vec!["item_priority_waiting", "item_priority_waiting"]
    );
    assert_eq!(report.findings[0].subject, "WAIT-A");
    assert_eq!(report.findings[1].subject, "WAIT-B");
    for finding in &report.findings {
        assert_eq!(finding.severity, Severity::Error);
        let hint = finding.fix_hint.as_deref().unwrap_or_default();
        assert!(
            hint.contains("on_hold = \"<reason>\"") && hint.contains("real priority"),
            "{hint}"
        );
    }
}

#[test]
fn priority_later_reports_an_error_with_the_p3_hint_next_to_a_waiting_one() {
    let repo = new_clean();
    let body = "Body.\n\n## Acceptance criteria\n- OK.\n";
    write_check_item(&repo, "OLD-A", "later", 1, &[], body);
    write_check_item(&repo, "OLD-B", "waiting", 2, &[], body);

    let report = check(&repo);
    assert_eq!(report.errors, 2, "{:?}", report.findings);
    assert_eq!(
        codes(&report),
        vec!["item_priority_later", "item_priority_waiting"]
    );
    let hint = report.findings[0].fix_hint.as_deref().unwrap_or_default();
    assert!(
        hint.contains("priority = \"p3\"") && hint.contains("on_hold = \"<reason>\""),
        "{hint}"
    );
}

#[test]
fn priority_waiting_does_not_hide_another_backlog_error() {
    let repo = new_clean();
    let body = "Body.\n\n## Acceptance criteria\n- OK.\n";
    // `BROKEN.md` sorts before the waiting item, so the board load fails on it first.
    repo.write("docs/work-items/BROKEN.md", "# no frontmatter here\n");
    write_check_item(&repo, "WAIT-A", "waiting", 1, &[], body);

    let report = check(&repo);
    assert!(!report.ok);
    assert_eq!(report.errors, 2, "{:?}", report.findings);
    let mut found: Vec<(&str, &str)> = report
        .findings
        .iter()
        .map(|f| (f.code.as_str(), f.subject.as_str()))
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        vec![
            ("backlog_invalid", "docs/work-items"),
            ("item_priority_waiting", "WAIT-A")
        ]
    );
    let invalid = report.findings.iter().find(|f| f.code == "backlog_invalid");
    assert!(
        invalid.is_some_and(|f| f.message.contains("missing frontmatter")),
        "{:?}",
        report.findings
    );
}

#[test]
fn dangling_dependency_reports_error() {
    let repo = new_clean();
    write_check_item(
        &repo,
        "ITEM-2",
        "p1",
        20,
        &["DOES-NOT-EXIST"],
        "Work.\n\n## Acceptance criteria\n- Done.\n",
    );

    let report = check(&repo);
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["dependency_dangling"]);
    assert_eq!(report.findings[0].severity, Severity::Error);
    assert!(report.findings[0].message.contains("DOES-NOT-EXIST"));
}

#[test]
fn dependency_cycles_report_one_error_per_cycle() {
    let repo = new_clean();
    let body = "Body.\n\n## Acceptance criteria\n- OK.\n";
    write_check_item(&repo, "CYC-A", "p1", 1, &["CYC-B"], body);
    write_check_item(&repo, "CYC-B", "p1", 2, &["CYC-A"], body);
    write_check_item(&repo, "SELF-1", "p1", 3, &["SELF-1"], body);

    let report = check(&repo);
    assert!(!report.ok);
    assert_eq!(report.errors, 2);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["dependency_cycle", "dependency_cycle"]);
    assert_eq!(report.findings[0].subject, "CYC-A <-> CYC-B");
    assert_eq!(report.findings[1].subject, "SELF-1");
}

#[test]
fn reopened_item_reports_warning() {
    let repo = new_clean();
    repo.commit_empty("feat: deliver ITEM-1\n\nWork-Item: ITEM-1");
    // ITEM-1.md is still open despite trailer reachable from HEAD.

    let report = check(&repo);
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 1);
    assert_eq!(codes(&report), vec!["item_reopened"]);
    assert_eq!(report.findings[0].subject, "ITEM-1");
}

#[test]
fn empty_body_reports_warning_without_duplicate_missing_acceptance() {
    let repo = new_clean();
    write_check_item(&repo, "EMPTY-1", "p2", 1, &[], "   \n\t\n");

    let report = check(&repo);
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 1);
    assert_eq!(codes(&report), vec!["item_body_empty"]);
    assert_eq!(report.findings[0].subject, "EMPTY-1");
}

#[test]
fn missing_acceptance_heading_reports_warning_and_case_insensitive_heading_passes() {
    let repo = new_clean();
    write_check_item(
        &repo,
        "NO-ACC",
        "p2",
        1,
        &[],
        "Just a description without section.\n",
    );
    write_check_item(
        &repo,
        "HAS-ACC",
        "p2",
        2,
        &[],
        "Description.\n\n### ACCEPTANCE CRITERIA\n- Passes.\n",
    );

    let report = check(&repo);
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 1);
    assert_eq!(codes(&report), vec!["item_missing_acceptance"]);
    assert_eq!(report.findings[0].subject, "NO-ACC");
}

#[test]
fn item_paths_with_a_malformed_glob_are_an_error_and_well_formed_ones_are_not() {
    let repo = new_clean();
    let body = "Body.\n\n## Acceptance criteria\n- Ok.\n";
    repo.write_item(
        "GOOD",
        "paths = [\"crates/core/**\", \"docs/*.md\"]\n",
        body,
    );
    repo.write_item("NONE", "paths = []\n", body);
    repo.write_item(
        "BAD",
        "paths = [\"src/**\", \"/abs/a.rs\", \"a//b\"]\n",
        body,
    );

    let report = check(&repo);

    assert!(!report.ok);
    assert_eq!(report.errors, 2);
    assert_eq!(
        codes(&report),
        vec!["item_paths_invalid", "item_paths_invalid"]
    );
    assert!(report.findings.iter().all(|f| f.subject == "BAD"));
    let messages: String = report.findings.iter().map(|f| f.message.as_str()).collect();
    assert!(
        messages.contains("/abs/a.rs") && messages.contains("a//b"),
        "{messages}"
    );
    assert!(!messages.contains("src/**"), "{messages}");
}

#[test]
#[ignore = "slow"]
fn branch_delivered_flags_only_merged_non_current_non_base_branches_with_trailer() {
    let repo = new_clean();

    // 1. Delivered & merged branch -> SHOULD be flagged.
    repo.git(&["checkout", "-q", "-b", "feat/delivered"]);
    repo.commit_empty("feat: deliver DONE-1\n\nWork-Item: DONE-1");
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "feat/delivered",
        "-m",
        "merge delivered",
    ]);

    // 2. Merged branch WITHOUT trailer -> must NOT be flagged.
    repo.git(&["checkout", "-q", "-b", "chore/merged-no-trailer"]);
    repo.commit_empty("chore: plain commit without trailer");
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "chore/merged-no-trailer",
        "-m",
        "merge plain",
    ]);

    // 3. Unmerged branch WITH trailer -> must NOT be flagged.
    repo.git(&["checkout", "-q", "-b", "feat/unmerged"]);
    repo.commit_empty("feat: deliver UNMERGED-1\n\nWork-Item: UNMERGED-1");
    repo.git(&["checkout", "-q", "main"]);

    let report = check(&repo);
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 1);
    assert_eq!(codes(&report), vec!["branch_delivered"]);
    assert_eq!(report.findings[0].subject, "feat/delivered");
    assert_eq!(
        report.findings[0].fix_hint.as_deref(),
        Some("git branch -d feat/delivered")
    );

    // 4. When checked out ON the delivered branch itself, it is current -> must NOT be flagged.
    repo.git(&["checkout", "-q", "feat/delivered"]);
    let on_branch_report = check(&repo);
    assert!(on_branch_report.findings.is_empty());
}

#[test]
#[ignore = "slow"]
fn linked_worktree_on_delivered_branch_reports_worktree_delivered_and_excludes_current() {
    let repo = new_clean_committed();

    // Create a linked worktree for a delivered branch.
    let delivered_wt = repo.base().join("wt-delivered");
    let Some(delivered_wt_str) = delivered_wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/wt-done",
        delivered_wt_str,
    ]);
    repo.commit_empty_in(&delivered_wt, "feat: deliver WT-1\n\nWork-Item: WT-1");

    // A delivered branch checked out with local changes is in use: neither it nor its worktree
    // is reported (no `git worktree remove` suggestion).
    let dirty_wt = repo.base().join("wt-dirty");
    let Some(dirty_wt_str) = dirty_wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "feat/wt-dirty", dirty_wt_str]);
    repo.commit_empty_in(&dirty_wt, "feat: deliver WT-3\n\nWork-Item: WT-3");
    assert!(fs::write(dirty_wt.join("scratch.txt"), "local edit\n").is_ok());
    // The untracked file must count even when the user's config hides untracked files.
    repo.git(&["config", "status.showUntrackedFiles", "no"]);

    // Merge the delivered branch into main.
    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "feat/wt-done",
        "-m",
        "merge wt-done",
    ]);

    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "feat/wt-dirty",
        "-m",
        "merge wt-dirty",
    ]);

    // Create a second linked worktree on an unmerged branch (must NOT be flagged).
    let active_wt = repo.base().join("wt-active");
    let Some(active_wt_str) = active_wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/wt-active",
        active_wt_str,
    ]);
    repo.commit_empty_in(&active_wt, "feat: wip WT-2\n\nWork-Item: WT-2");

    // Run both read-only checks concurrently.
    let (report, from_delivered_wt) = std::thread::scope(|s| {
        let r1 = s.spawn(|| check(&repo));
        let r2 = s.spawn(|| match run_check(&delivered_wt) {
            Ok(report) => report,
            Err(err) => panic!("run_check from linked worktree failed: {err}"),
        });
        let Ok(r1) = r1.join() else {
            panic!("main check worker panicked");
        };
        let Ok(r2) = r2.join() else {
            panic!("linked worktree check worker panicked");
        };
        (r1, r2)
    });
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 2);
    assert_eq!(
        codes(&report),
        vec!["branch_delivered", "worktree_delivered"]
    );

    let wt_finding = &report.findings[1];
    assert_eq!(wt_finding.code, "worktree_delivered");
    assert_eq!(
        wt_finding.fix_hint.as_deref(),
        Some(format!("git worktree remove {}", wt_finding.subject).as_str())
    );
    assert!(fs::canonicalize(&wt_finding.subject).ok() == fs::canonicalize(&delivered_wt).ok());
    assert!(from_delivered_wt.findings.is_empty());
}

#[test]
fn branch_or_worktree_at_the_base_tip_is_not_delivered() {
    let repo = new_clean_committed();
    // The base tip itself carries a delivery trailer, as right after `kalibr finish`.
    repo.commit_empty("feat: deliver TIP-1\n\nWork-Item: TIP-1");

    // A fresh lot branch and a fresh linked worktree cut from that tip are not ahead of the base.
    repo.git(&["branch", "lot/fresh"]);
    let fresh_wt = repo.base().join("wt-fresh");
    let Some(fresh_wt_str) = fresh_wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "lot/fresh-wt", fresh_wt_str]);

    let report = check(&repo);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
}

#[test]
fn findings_ordering_is_deterministic_errors_first_then_code_then_subject() {
    let repo = new_clean();
    // Trigger multiple errors and warnings simultaneously:
    // Errors: gate_missing, dependency_dangling (for A and Z), dependency_cycle
    // Warnings: item_body_empty, item_missing_acceptance
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
"#,
    );
    write_check_item(
        &repo,
        "Z-ITEM",
        "p1",
        1,
        &["MISSING-Z"],
        "Has text, no acceptance heading.\n",
    );
    write_check_item(&repo, "A-ITEM", "p1", 2, &["MISSING-A"], "");
    write_check_item(
        &repo,
        "CYC-1",
        "p1",
        3,
        &["CYC-1"],
        "Self cycle.\n\n## Acceptance criteria\n- Break.\n",
    );

    let (first, second) = std::thread::scope(|s| {
        let a = s.spawn(|| check(&repo));
        let b = s.spawn(|| check(&repo));
        let Ok(a) = a.join() else {
            panic!("first check worker panicked");
        };
        let Ok(b) = b.join() else {
            panic!("second check worker panicked");
        };
        (a, b)
    });
    assert_eq!(first, second);

    let summary: Vec<(Severity, &str, &str)> = first
        .findings
        .iter()
        .map(|f| (f.severity, f.code.as_str(), f.subject.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (Severity::Error, "dependency_cycle", "CYC-1"),
            (
                Severity::Error,
                "dependency_dangling",
                "A-ITEM -> MISSING-A"
            ),
            (
                Severity::Error,
                "dependency_dangling",
                "Z-ITEM -> MISSING-Z"
            ),
            (Severity::Error, "gate_missing", "[gate]"),
            (Severity::Warn, "item_body_empty", "A-ITEM"),
            (Severity::Warn, "item_missing_acceptance", "Z-ITEM"),
        ]
    );
    assert!(!first.ok);
    assert_eq!(first.errors, 4);
    assert_eq!(first.warnings, 2);
}

#[test]
#[ignore = "slow"]
fn cleanup_hints_single_quote_special_branch_names_and_worktree_paths() {
    let repo = new_clean();

    // Branch with semicolon.
    repo.git(&["checkout", "-q", "-b", "feat;echo"]);
    repo.commit_empty("feat: deliver SEMI-1\n\nWork-Item: SEMI-1");
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "feat;echo", "-m", "merge semi"]);

    // Branch with single quote.
    repo.git(&["checkout", "-q", "-b", "feat'quote"]);
    repo.commit_empty("feat: deliver QUOTE-1\n\nWork-Item: QUOTE-1");
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "feat'quote", "-m", "merge quote"]);

    // Linked worktree whose path contains spaces.
    let spaced_wt = repo.base().join("wt with space");
    let Some(spaced_wt_str) = spaced_wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "feat/spaced", spaced_wt_str]);
    repo.commit_empty_in(&spaced_wt, "feat: deliver SPACE-1\n\nWork-Item: SPACE-1");
    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "feat/spaced",
        "-m",
        "merge spaced",
    ]);

    let report = check(&repo);
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 4);

    let find = |code: &str, subj_contains: &str| {
        report
            .findings
            .iter()
            .find(|f| f.code == code && f.subject.contains(subj_contains))
    };

    assert_eq!(
        find("branch_delivered", "feat;echo").and_then(|f| f.fix_hint.as_deref()),
        Some("git branch -d 'feat;echo'")
    );
    assert_eq!(
        find("branch_delivered", "feat'quote").and_then(|f| f.fix_hint.as_deref()),
        Some("git branch -d 'feat'\\''quote'")
    );
    assert_eq!(
        find("branch_delivered", "feat/spaced").and_then(|f| f.fix_hint.as_deref()),
        Some("git branch -d feat/spaced")
    );

    let Some(wt_finding) = find("worktree_delivered", "wt with space") else {
        panic!("missing worktree_delivered finding: {:?}", report.findings);
    };
    let expected_hint = format!(
        "git worktree remove '{}'",
        wt_finding.subject.replace('\'', "'\\''")
    );
    assert_eq!(wt_finding.fix_hint.as_deref(), Some(expected_hint.as_str()));
}

#[test]
#[ignore = "slow"]
fn ambiguous_branch_and_tag_names_use_canonical_branch_names() {
    let repo = new_clean();

    // Create a branch `not-merged` with a delivered trailer that is NOT merged into
    // `refs/heads/main`, and point tag `main` at it so `refs/tags/main` diverges from
    // `refs/heads/main`. If `main` resolved to the tag instead of `refs/heads/main`, `done`
    // would be missed and `not-merged` would be falsely flagged.
    repo.git(&["checkout", "-q", "-b", "not-merged"]);
    repo.commit_empty("feat: unmerged commit\n\nWork-Item: NOT-MERGED");
    repo.git(&["tag", "main"]);
    repo.git(&["checkout", "-q", "-B", "main", "refs/heads/main"]);

    // Linked worktree on branch `done`, fast-forward merged into `refs/heads/main` so BOTH
    // `refs/heads/main` and `done` tips carry a Work-Item trailer (and diverge from tag `main`).
    let done_wt = repo.base().join("wt-done");
    let Some(done_wt_str) = done_wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "done", done_wt_str]);
    repo.commit_empty_in(&done_wt, "feat: deliver DONE-1\n\nWork-Item: DONE-1");
    repo.git(&["merge", "-q", "--ff-only", "done"]);
    // `done` must be strictly behind the base: a branch whose tip is still the base tip is not
    // reported (see `branch_or_worktree_at_the_base_tip_is_not_delivered`).
    repo.commit_empty("chore: advance main");

    // Create tag `done` so `%(refname:short)` becomes `heads/done`.
    repo.git(&["tag", "done"]);

    // Switch away from `main` to a neutral branch so `main` is excluded strictly as `base_branch`
    // (not merely as `HEAD`).
    repo.git(&["checkout", "-q", "-b", "working"]);
    repo.commit_empty("chore: working commit");

    let report = check(&repo);
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(
        codes(&report),
        vec!["branch_delivered", "worktree_delivered"]
    );
    assert_eq!(report.findings[0].subject, "done");
    assert_eq!(
        report.findings[0].fix_hint.as_deref(),
        Some("git branch -d done")
    );
    assert_eq!(report.findings[1].code, "worktree_delivered");
    assert!(fs::canonicalize(&report.findings[1].subject).ok() == fs::canonicalize(&done_wt).ok());
}

#[test]
fn invalid_base_branch_syntax_reports_config_invalid_not_base_branch_missing() {
    let repo = new_clean();
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "release+1"

[gate]
command = "true"
"#,
    );

    let report = check(&repo);
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["config_invalid"]);
    assert_eq!(report.findings[0].severity, Severity::Error);
    assert!(report.findings[0].message.contains("release+1"));
    assert!(report.findings[0].message.contains("[A-Za-z0-9._/@~-]"));
}

#[test]
fn prunable_moved_worktree_is_skipped() {
    let repo = new_clean();

    let wt = repo.base().join("wt-moved-src");
    let Some(wt_str) = wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "feat/prunable", wt_str]);
    repo.commit_empty_in(&wt, "feat: deliver PRUNE-1\n\nWork-Item: PRUNE-1");
    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "feat/prunable",
        "-m",
        "merge prunable",
    ]);

    // Move the worktree directory behind Git's back so `git worktree list --porcelain -z` marks
    // it `prunable`.
    let moved = repo.base().join("wt-moved-dst");
    assert!(fs::rename(&wt, &moved).is_ok());

    let report = check(&repo);
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 1);
    assert_eq!(codes(&report), vec!["branch_delivered"]);
    assert_eq!(report.findings[0].subject, "feat/prunable");
}

#[cfg(unix)]
#[test]
fn worktree_path_with_newline_is_preserved_and_quoted() {
    let repo = new_clean();

    let nl_wt = repo.base().join("wt\nline2");
    let Some(nl_wt_str) = nl_wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "feat/nl", nl_wt_str]);
    repo.commit_empty_in(&nl_wt, "feat: deliver NL-1\n\nWork-Item: NL-1");
    repo.git(&["merge", "-q", "--no-ff", "feat/nl", "-m", "merge nl"]);

    let report = check(&repo);
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(
        codes(&report),
        vec!["branch_delivered", "worktree_delivered"]
    );
    let wt_finding = &report.findings[1];
    assert!(wt_finding.subject.contains("wt\nline2"));
    assert!(fs::canonicalize(&wt_finding.subject).ok() == fs::canonicalize(&nl_wt).ok());
    let expected_hint = format!(
        "git worktree remove '{}'",
        wt_finding.subject.replace('\'', "'\\''")
    );
    assert_eq!(wt_finding.fix_hint.as_deref(), Some(expected_hint.as_str()));
}

#[test]
fn shallow_clone_downgrades_dangling_dependencies_to_warnings_with_history_shallow() {
    let origin = new_clean_committed();
    // Commit 1 (already on main): deliver OLD-1.
    origin.write("old.txt", "old\n");
    origin.commit_all("feat: deliver OLD-1\n\nWork-Item: OLD-1");
    // Commit 2: add NEW-1 depending on OLD-1 (which will be truncated out of a depth-1 clone).
    write_check_item(
        &origin,
        "NEW-1",
        "p1",
        20,
        &["OLD-1"],
        "Depends on OLD-1.\n\n## Acceptance criteria\n- Works.\n",
    );
    origin.commit_all("chore: add NEW-1");

    // Full origin repo is clean.
    let origin_report = check(&origin);
    assert!(origin_report.ok);
    assert!(origin_report.findings.is_empty());

    // Clone with --depth 1 via file:// URL so Git creates a genuine shallow repository.
    let shallow_dir = origin.base().join("shallow");
    let origin_url = file_url(origin.root());
    let Some(shallow_str) = shallow_dir.to_str() else {
        panic!("non-utf8 temp path");
    };
    let mut clone_cmd = git_command();
    clone_cmd
        .env("GIT_CONFIG_GLOBAL", origin.git_config_path())
        .args(["clone", "-q", "--depth", "1", &origin_url, shallow_str]);
    let Ok(out) = clone_cmd.output() else {
        panic!("failed to spawn git clone");
    };
    assert!(
        out.status.success(),
        "git clone --depth 1 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let Ok(report) = run_check(&shallow_dir) else {
        panic!("run_check failed on shallow clone");
    };
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 2);
    assert_eq!(
        codes(&report),
        vec!["dependency_dangling", "history_shallow"]
    );
    assert_eq!(report.findings[0].severity, Severity::Warn);
    assert_eq!(report.findings[0].subject, "NEW-1 -> OLD-1");
    assert_eq!(report.findings[1].severity, Severity::Warn);
    assert_eq!(
        report.findings[1].fix_hint.as_deref(),
        Some("git fetch --unshallow")
    );
}

fn file_url(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

#[test]
#[ignore = "slow"]
fn check_since_audits_real_git_history_and_validates_since_ref() {
    let repo = TempRepo::new();
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"

[gate]
command = "true"

[review]
cross_family = true
required_on = ["crates/core/**"]
"#,
    );
    let body = "Work.\n\n## Acceptance criteria\n- Done.\n";
    write_check_item(&repo, "OK-1", "p1", 1, &[], body);
    write_check_item(&repo, "BYPASS-1", "p1", 2, &[], body);
    repo.commit_all("chore: seed");
    let seed = repo.git(&["rev-parse", "HEAD"]).trim().to_string();

    // Invalid syntax and unknown refs fail cleanly before scanning.
    for bad in ["", "-main", "~/tilde", "a;b", "HEAD~1..HEAD"] {
        assert!(
            matches!(
                run_check_since(repo.root(), bad),
                Err(Error::Check(CheckError::InvalidSince { .. }))
            ),
            "expected InvalidSince for {bad:?}"
        );
    }
    assert!(matches!(
        run_check_since(repo.root(), "does-not-exist"),
        Err(Error::Check(CheckError::UnknownSince { .. }))
    ));

    // Clean delivery commit (removing OK-1.md + trailer, touching required_on).
    repo.write("crates/core/src/ok.rs", "pub fn ok() {}\n");
    assert!(fs::remove_file(repo.root().join("docs/work-items/OK-1.md")).is_ok());
    repo.commit_all("feat: deliver OK-1\n\nWork-Item: OK-1");

    let clean_report = match run_check_since(repo.root(), &seed) {
        Ok(r) => r,
        Err(err) => panic!("run_check_since failed on clean history: {err}"),
    };
    assert!(clean_report.ok);
    assert!(clean_report.findings.is_empty());

    // 1) Delete BYPASS-1.md without trailer -> delivery_without_trailer (error).
    assert!(fs::remove_file(repo.root().join("docs/work-items/BYPASS-1.md")).is_ok());
    repo.commit_all("docs(backlog): drop BYPASS-1");
    // 2) Trailer without deleting item -> trailer_without_delivery (error).
    repo.write("README.md", "note\n");
    repo.commit_all("chore: fake trailer\n\nWork-Item: GHOST-1");
    // 3) Touch required_on without any trailer -> unreviewed_path_change (warn).
    repo.write("crates/core/src/unreviewed.rs", "pub fn u() {}\n");
    repo.commit_all("fix: direct edit");

    // 4) A trailer value that is not a work-item ID is reported on its own and does not hide
    //    `unreviewed_path_change`; it is not mistaken for a missing deletion either.
    repo.write("crates/core/src/slash.rs", "pub fn s() {}\n");
    repo.commit_all("fix: bad trailer\n\nWork-Item: A/B");
    // 5) A `0x1f` byte inside a trailer value stays in that value (one finding, not two IDs).
    repo.write("README.md", "note 2\n");
    repo.commit_all("chore: control byte trailer\n\nWork-Item: X\x1fY");

    // Without `--since`, history is NOT scanned.
    let without_since = check(&repo);
    assert!(without_since.ok);
    assert!(without_since.findings.is_empty());

    // With `--since`, all three findings are reported deterministically.
    let audit_report = match run_check_since(repo.root(), &seed) {
        Ok(r) => r,
        Err(err) => panic!("run_check_since failed: {err}"),
    };
    assert!(!audit_report.ok);
    assert_eq!(audit_report.errors, 4);
    assert_eq!(audit_report.warnings, 2);
    assert_eq!(
        codes(&audit_report),
        vec![
            "delivery_without_trailer",
            "trailer_id_invalid",
            "trailer_id_invalid",
            "trailer_without_delivery",
            "unreviewed_path_change",
            "unreviewed_path_change",
        ]
    );
    for finding in &audit_report.findings[..4] {
        assert_eq!(finding.severity, Severity::Error);
    }
    for finding in &audit_report.findings[4..] {
        assert_eq!(finding.severity, Severity::Warn);
    }
    // Sorted by short oid, so match by value rather than position.
    let invalid: Vec<&str> = audit_report.findings[1..3]
        .iter()
        .map(|f| f.subject.as_str())
        .collect();
    assert!(invalid.iter().any(|s| s.ends_with("(A/B)")), "{invalid:?}");
    assert!(
        invalid.iter().any(|s| s.ends_with("(X\x1fY)")),
        "{invalid:?}"
    );

    // A valid `since` next to an unborn HEAD (orphan branch): HEAD is reported, not `git log`.
    repo.git(&["checkout", "-q", "--orphan", "orphan"]);
    assert!(
        matches!(
            run_check_since(repo.root(), &seed),
            Err(Error::Git { ref message, .. }) if message == "HEAD does not resolve to a readable commit"
        ),
        "{:?}",
        run_check_since(repo.root(), &seed)
    );
}

/// A path holding the old record separator (`0x1e`) must not split the commit record.
#[cfg(unix)]
#[test]
fn check_since_keeps_paths_with_control_bytes_inside_their_commit() {
    let repo = TempRepo::new();
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"

[gate]
command = "true"

[review]
cross_family = true
required_on = ["crates/core/**/*byte.rs"]
"#,
    );
    repo.commit_all("chore: seed");
    let seed = repo.git(&["rev-parse", "HEAD"]).trim().to_string();

    // Only the whole path matches `required_on`; a split record would see `.../ctl` alone.
    repo.write("crates/core/src/ctl\x1ebyte.rs", "pub fn c() {}\n");
    repo.commit_all("fix: control byte path");

    let report = match run_check_since(repo.root(), &seed) {
        Ok(r) => r,
        Err(err) => panic!("run_check_since failed: {err}"),
    };
    assert_eq!(codes(&report), vec!["unreviewed_path_change"]);
    assert_eq!(report.findings.len(), 1);
}
