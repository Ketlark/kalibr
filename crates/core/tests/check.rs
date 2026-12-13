use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use kalibr_core::check::{CheckReport, Severity, run_check};
use kalibr_core::error::Error;
use kalibr_core::git::scrub_git_env;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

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

/// Temporary directory (`<base>/repo` plus `<base>/gitconfig` and optional linked worktrees)
/// removed on drop.
struct TempRepo {
    base: PathBuf,
    root: PathBuf,
}

impl TempRepo {
    fn allocate(label: &str) -> Self {
        loop {
            let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let base = std::env::temp_dir()
                .join(format!("kalibr-check-{label}-{}-{seq}", std::process::id()));
            match fs::create_dir(&base) {
                Ok(()) => {
                    let repo = Self {
                        root: base.join("repo"),
                        base,
                    };
                    assert!(fs::create_dir(&repo.root).is_ok());
                    assert!(fs::write(repo.base.join("gitconfig"), "").is_ok());
                    return repo;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => panic!("cannot create {}: {err}", base.display()),
            }
        }
    }

    fn uninitialized(label: &str) -> Self {
        let repo = Self::allocate(label);
        assert!(fs::create_dir_all(repo.root.join("docs/work-items")).is_ok());
        repo
    }

    fn new_clean(label: &str) -> Self {
        let repo = Self::uninitialized(label);
        repo.init();
        repo.write_config(CLEAN_CONFIG);
        repo.write_item(
            "ITEM-1",
            "p1",
            10,
            &[],
            "Implement feature.\n\n## Acceptance criteria\n- Works as expected.\n",
        );
        repo.commit("chore: seed repository");
        repo
    }

    fn init(&self) {
        self.git(&["init", "-q", "--template="]);
        self.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        self.git(&["config", "user.name", "Kalibr Test"]);
        self.git(&["config", "user.email", "test@example.invalid"]);
        self.git(&["config", "commit.gpgsign", "false"]);
    }

    fn git_command_in(&self, dir: &Path) -> Command {
        let mut cmd = Command::new("git");
        scrub_git_env(&mut cmd);
        cmd.env_remove("GIT_TEMPLATE_DIR");
        cmd.env_remove("GIT_DEFAULT_REF_FORMAT");
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.base.join("gitconfig"))
            .arg("-C")
            .arg(dir);
        cmd
    }

    fn git_out_in(&self, dir: &Path, args: &[&str]) -> String {
        let Ok(out) = self.git_command_in(dir).args(args).output() else {
            panic!("failed to spawn git {args:?}");
        };
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn git(&self, args: &[&str]) {
        self.git_out_in(&self.root, args);
    }

    fn git_in(&self, dir: &Path, args: &[&str]) {
        self.git_out_in(dir, args);
    }

    fn write_config(&self, content: &str) {
        assert!(fs::write(self.root.join(".delivery.toml"), content).is_ok());
    }

    fn write_item(&self, id: &str, priority: &str, rank: u32, deps: &[&str], body: &str) {
        let deps = deps
            .iter()
            .map(|d| format!("\"{d}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let content = format!(
            "+++\nid = \"{id}\"\ntitle = \"Title of {id}\"\npriority = \"{priority}\"\nrank = {rank}\ndepends_on = [{deps}]\n+++\n\n{body}"
        );
        let path = self.root.join("docs/work-items").join(format!("{id}.md"));
        assert!(fs::write(&path, content).is_ok());
    }

    fn write_raw_item(&self, file_name: &str, content: &str) {
        let path = self.root.join("docs/work-items").join(file_name);
        assert!(fs::write(&path, content).is_ok());
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
    }

    fn commit_in(&self, dir: &Path, message: &str) {
        self.git_in(dir, &["add", "-A"]);
        self.git_in(dir, &["commit", "-q", "--allow-empty", "-m", message]);
    }

    fn check(&self) -> CheckReport {
        match run_check(&self.root) {
            Ok(report) => report,
            Err(err) => panic!("run_check failed: {err}"),
        }
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn codes(report: &CheckReport) -> Vec<&str> {
    report.findings.iter().map(|f| f.code.as_str()).collect()
}

#[test]
fn non_repository_is_an_error_not_a_finding() {
    let repo = TempRepo::uninitialized("non-repo");
    let res = run_check(&repo.root);
    assert!(matches!(res, Err(Error::Git { .. })));
}

#[test]
fn clean_repo_has_no_findings() {
    let repo = TempRepo::new_clean("clean");
    let before_status = repo.git_out_in(&repo.root, &["status", "--porcelain"]);
    let before_head = repo.git_out_in(&repo.root, &["rev-parse", "HEAD"]);

    let report = repo.check();
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 0);
    assert!(report.findings.is_empty());

    // Read-only invariant: repo state is untouched.
    assert_eq!(
        before_status,
        repo.git_out_in(&repo.root, &["status", "--porcelain"])
    );
    assert_eq!(
        before_head,
        repo.git_out_in(&repo.root, &["rev-parse", "HEAD"])
    );
}

#[test]
fn missing_config_reports_config_invalid_and_skips_config_dependent_checks() {
    let repo = TempRepo::uninitialized("missing-config");
    repo.init();
    repo.commit("chore: empty");

    let report = repo.check();
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["config_invalid"]);
    assert_eq!(report.findings[0].severity, Severity::Error);
    assert!(report.findings[0].fix_hint.is_some());
}

#[test]
fn invalid_config_reports_config_invalid() {
    let repo = TempRepo::new_clean("invalid-config");
    repo.write_config("trailer = \"bad trailer\"\n");

    let report = repo.check();
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(codes(&report), vec!["config_invalid"]);
}

#[test]
fn missing_gate_reports_gate_missing_error() {
    let repo = TempRepo::new_clean("missing-gate");
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
"#,
    );

    let report = repo.check();
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["gate_missing"]);
    assert_eq!(report.findings[0].severity, Severity::Error);
}

#[test]
fn malformed_gate_placeholder_reports_warning_only() {
    let repo = TempRepo::new_clean("bad-placeholder");
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"

[gate]
command = "git diff {{base}}..HEAD && echo {{branch}} {{ base }}"
"#,
    );

    let report = repo.check();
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
    let repo = TempRepo::new_clean("missing-base");
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "nonexistent-main"

[gate]
command = "true"
"#,
    );

    let report = repo.check();
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["base_branch_missing"]);
    assert_eq!(report.findings[0].subject, "nonexistent-main");
}

#[test]
fn missing_work_items_dir_is_warning_only() {
    let repo = TempRepo::new_clean("missing-dir");
    assert!(fs::remove_dir_all(repo.root.join("docs/work-items")).is_ok());

    let report = repo.check();
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 1);
    assert_eq!(codes(&report), vec!["work_items_dir_missing"]);
    assert_eq!(report.findings[0].severity, Severity::Warn);
    assert!(
        report.findings[0]
            .fix_hint
            .as_deref()
            .is_some_and(|h| h.contains("delivered"))
    );
}

#[test]
fn invalid_backlog_reports_backlog_invalid_and_still_runs_other_checks() {
    let repo = TempRepo::new_clean("invalid-backlog");
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
"#,
    );
    repo.write_raw_item("BROKEN.md", "# no frontmatter here\n");

    let report = repo.check();
    assert!(!report.ok);
    assert_eq!(report.errors, 2);
    assert_eq!(codes(&report), vec!["backlog_invalid", "gate_missing"]);
    assert!(report.findings[0].message.contains("missing frontmatter"));
}

#[test]
fn dangling_dependency_reports_error() {
    let repo = TempRepo::new_clean("dangling-dep");
    repo.write_item(
        "ITEM-2",
        "p1",
        20,
        &["DOES-NOT-EXIST"],
        "Work.\n\n## Acceptance criteria\n- Done.\n",
    );

    let report = repo.check();
    assert!(!report.ok);
    assert_eq!(report.errors, 1);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["dependency_dangling"]);
    assert_eq!(report.findings[0].severity, Severity::Error);
    assert!(report.findings[0].message.contains("DOES-NOT-EXIST"));
}

#[test]
fn dependency_cycles_report_one_error_per_cycle() {
    let repo = TempRepo::new_clean("cycles");
    let body = "Body.\n\n## Acceptance criteria\n- OK.\n";
    repo.write_item("CYC-A", "p1", 1, &["CYC-B"], body);
    repo.write_item("CYC-B", "p1", 2, &["CYC-A"], body);
    repo.write_item("SELF-1", "p1", 3, &["SELF-1"], body);

    let report = repo.check();
    assert!(!report.ok);
    assert_eq!(report.errors, 2);
    assert_eq!(report.warnings, 0);
    assert_eq!(codes(&report), vec!["dependency_cycle", "dependency_cycle"]);
    assert_eq!(report.findings[0].subject, "CYC-A <-> CYC-B");
    assert_eq!(report.findings[1].subject, "SELF-1");
}

#[test]
fn reopened_item_reports_warning() {
    let repo = TempRepo::new_clean("reopened");
    repo.commit("feat: deliver ITEM-1\n\nWork-Item: ITEM-1");
    // ITEM-1.md is still open despite trailer reachable from HEAD.

    let report = repo.check();
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 1);
    assert_eq!(codes(&report), vec!["item_reopened"]);
    assert_eq!(report.findings[0].subject, "ITEM-1");
}

#[test]
fn empty_body_reports_warning_without_duplicate_missing_acceptance() {
    let repo = TempRepo::new_clean("empty-body");
    repo.write_item("EMPTY-1", "p2", 1, &[], "   \n\t\n");

    let report = repo.check();
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 1);
    assert_eq!(codes(&report), vec!["item_body_empty"]);
    assert_eq!(report.findings[0].subject, "EMPTY-1");
}

#[test]
fn missing_acceptance_heading_reports_warning_and_case_insensitive_heading_passes() {
    let repo = TempRepo::new_clean("missing-acceptance");
    repo.write_item(
        "NO-ACC",
        "p2",
        1,
        &[],
        "Just a description without section.\n",
    );
    repo.write_item(
        "HAS-ACC",
        "p2",
        2,
        &[],
        "Description.\n\n### ACCEPTANCE CRITERIA\n- Passes.\n",
    );

    let report = repo.check();
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 1);
    assert_eq!(codes(&report), vec!["item_missing_acceptance"]);
    assert_eq!(report.findings[0].subject, "NO-ACC");
}

#[test]
fn branch_delivered_flags_only_merged_non_current_non_base_branches_with_trailer() {
    let repo = TempRepo::new_clean("branch-delivered");

    // 1. Delivered & merged branch -> SHOULD be flagged.
    repo.git(&["checkout", "-q", "-b", "feat/delivered"]);
    assert!(fs::write(repo.root.join("delivered.txt"), "done\n").is_ok());
    repo.commit("feat: deliver DONE-1\n\nWork-Item: DONE-1");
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
    assert!(fs::write(repo.root.join("plain.txt"), "plain\n").is_ok());
    repo.commit("chore: plain commit without trailer");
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
    assert!(fs::write(repo.root.join("unmerged.txt"), "wip\n").is_ok());
    repo.commit("feat: deliver UNMERGED-1\n\nWork-Item: UNMERGED-1");
    repo.git(&["checkout", "-q", "main"]);

    let report = repo.check();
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
    let on_branch_report = repo.check();
    assert!(on_branch_report.findings.is_empty());
}

#[test]
fn linked_worktree_on_delivered_branch_reports_worktree_delivered_and_excludes_current() {
    let repo = TempRepo::new_clean("worktree-delivered");

    // Create a linked worktree for a delivered branch.
    let delivered_wt = repo.base.join("wt-delivered");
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
    assert!(fs::write(delivered_wt.join("wt.txt"), "done\n").is_ok());
    repo.commit_in(&delivered_wt, "feat: deliver WT-1\n\nWork-Item: WT-1");

    // Merge the delivered branch into main.
    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "feat/wt-done",
        "-m",
        "merge wt-done",
    ]);

    // Create a second linked worktree on an unmerged branch (must NOT be flagged).
    let active_wt = repo.base.join("wt-active");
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
    assert!(fs::write(active_wt.join("active.txt"), "wip\n").is_ok());
    repo.commit_in(&active_wt, "feat: wip WT-2\n\nWork-Item: WT-2");

    // Check from main worktree: flags both branch_delivered and worktree_delivered.
    let report = repo.check();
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

    // Check from inside the delivered linked worktree itself: current branch & worktree excluded.
    let Ok(from_delivered_wt) = run_check(&delivered_wt) else {
        panic!("run_check from linked worktree failed");
    };
    assert!(from_delivered_wt.findings.is_empty());
}

#[test]
fn findings_ordering_is_deterministic_errors_first_then_code_then_subject() {
    let repo = TempRepo::new_clean("ordering");
    // Trigger multiple errors and warnings simultaneously:
    // Errors: gate_missing, dependency_dangling (for A and Z), dependency_cycle
    // Warnings: item_body_empty, item_missing_acceptance
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
"#,
    );
    repo.write_item(
        "Z-ITEM",
        "p1",
        1,
        &["MISSING-Z"],
        "Has text, no acceptance heading.\n",
    );
    repo.write_item("A-ITEM", "p1", 2, &["MISSING-A"], "");
    repo.write_item(
        "CYC-1",
        "p1",
        3,
        &["CYC-1"],
        "Self cycle.\n\n## Acceptance criteria\n- Break.\n",
    );

    let first = repo.check();
    let second = repo.check();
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
fn cleanup_hints_single_quote_special_branch_names_and_worktree_paths() {
    let repo = TempRepo::new_clean("quote-hints");

    // Branch with semicolon.
    repo.git(&["checkout", "-q", "-b", "feat;echo"]);
    assert!(fs::write(repo.root.join("semi.txt"), "1\n").is_ok());
    repo.commit("feat: deliver SEMI-1\n\nWork-Item: SEMI-1");
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "feat;echo", "-m", "merge semi"]);

    // Branch with single quote.
    repo.git(&["checkout", "-q", "-b", "feat'quote"]);
    assert!(fs::write(repo.root.join("quote.txt"), "1\n").is_ok());
    repo.commit("feat: deliver QUOTE-1\n\nWork-Item: QUOTE-1");
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "feat'quote", "-m", "merge quote"]);

    // Linked worktree whose path contains spaces.
    let spaced_wt = repo.base.join("wt with space");
    let Some(spaced_wt_str) = spaced_wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "feat/spaced", spaced_wt_str]);
    assert!(fs::write(spaced_wt.join("space.txt"), "1\n").is_ok());
    repo.commit_in(&spaced_wt, "feat: deliver SPACE-1\n\nWork-Item: SPACE-1");
    repo.git(&[
        "merge",
        "-q",
        "--no-ff",
        "feat/spaced",
        "-m",
        "merge spaced",
    ]);

    let report = repo.check();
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
fn ambiguous_branch_and_tag_names_use_canonical_branch_names() {
    let repo = TempRepo::new_clean("ambiguous-refs");

    // Create a branch `not-merged` with a delivered trailer that is NOT merged into
    // `refs/heads/main`, and point tag `main` at it so `refs/tags/main` diverges from
    // `refs/heads/main`. If `main` resolved to the tag instead of `refs/heads/main`, `done`
    // would be missed and `not-merged` would be falsely flagged.
    repo.git(&["checkout", "-q", "-b", "not-merged"]);
    assert!(fs::write(repo.root.join("unmerged.txt"), "wip\n").is_ok());
    repo.commit("feat: unmerged commit\n\nWork-Item: NOT-MERGED");
    repo.git(&["tag", "main"]);
    repo.git(&["checkout", "-q", "-B", "main", "refs/heads/main"]);

    // Linked worktree on branch `done`, fast-forward merged into `refs/heads/main` so BOTH
    // `refs/heads/main` and `done` tips carry a Work-Item trailer (and diverge from tag `main`).
    let done_wt = repo.base.join("wt-done");
    let Some(done_wt_str) = done_wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "done", done_wt_str]);
    assert!(fs::write(done_wt.join("done.txt"), "done\n").is_ok());
    repo.commit_in(&done_wt, "feat: deliver DONE-1\n\nWork-Item: DONE-1");
    repo.git(&["merge", "-q", "--ff-only", "done"]);

    // Create tag `done` so `%(refname:short)` becomes `heads/done`.
    repo.git(&["tag", "done"]);

    // Switch away from `main` to a neutral branch so `main` is excluded strictly as `base_branch`
    // (not merely as `HEAD`).
    repo.git(&["checkout", "-q", "-b", "working"]);
    assert!(fs::write(repo.root.join("wip.txt"), "wip\n").is_ok());
    repo.commit("chore: working commit");

    let report = repo.check();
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
    let repo = TempRepo::new_clean("invalid-base-syntax");
    repo.write_config(
        r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "release+1"

[gate]
command = "true"
"#,
    );

    let report = repo.check();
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
    let repo = TempRepo::new_clean("prunable-wt");

    let wt = repo.base.join("wt-moved-src");
    let Some(wt_str) = wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "feat/prunable", wt_str]);
    assert!(fs::write(wt.join("done.txt"), "done\n").is_ok());
    repo.commit_in(&wt, "feat: deliver PRUNE-1\n\nWork-Item: PRUNE-1");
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
    let moved = repo.base.join("wt-moved-dst");
    assert!(fs::rename(&wt, &moved).is_ok());

    let report = repo.check();
    assert!(report.ok);
    assert_eq!(report.errors, 0);
    assert_eq!(report.warnings, 1);
    assert_eq!(codes(&report), vec!["branch_delivered"]);
    assert_eq!(report.findings[0].subject, "feat/prunable");
}

#[cfg(unix)]
#[test]
fn worktree_path_with_newline_is_preserved_and_quoted() {
    let repo = TempRepo::new_clean("newline-wt");

    let nl_wt = repo.base.join("wt\nline2");
    let Some(nl_wt_str) = nl_wt.to_str() else {
        panic!("non-utf8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "feat/nl", nl_wt_str]);
    assert!(fs::write(nl_wt.join("done.txt"), "done\n").is_ok());
    repo.commit_in(&nl_wt, "feat: deliver NL-1\n\nWork-Item: NL-1");
    repo.git(&["merge", "-q", "--no-ff", "feat/nl", "-m", "merge nl"]);

    let report = repo.check();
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
    let origin = TempRepo::new_clean("shallow-origin");
    // Commit 1 (already on main): deliver OLD-1.
    assert!(fs::write(origin.root.join("old.txt"), "old\n").is_ok());
    origin.commit("feat: deliver OLD-1\n\nWork-Item: OLD-1");
    // Commit 2: add NEW-1 depending on OLD-1 (which will be truncated out of a depth-1 clone).
    origin.write_item(
        "NEW-1",
        "p1",
        20,
        &["OLD-1"],
        "Depends on OLD-1.\n\n## Acceptance criteria\n- Works.\n",
    );
    origin.commit("chore: add NEW-1");

    // Full origin repo is clean.
    let origin_report = origin.check();
    assert!(origin_report.ok);
    assert!(origin_report.findings.is_empty());

    // Clone with --depth 1 via file:// URL so Git creates a genuine shallow repository.
    let shallow_dir = origin.base.join("shallow");
    let origin_url = file_url(&origin.root);
    let Some(shallow_str) = shallow_dir.to_str() else {
        panic!("non-utf8 temp path");
    };
    let mut clone_cmd = Command::new("git");
    scrub_git_env(&mut clone_cmd);
    clone_cmd
        .env_remove("GIT_TEMPLATE_DIR")
        .env_remove("GIT_DEFAULT_REF_FORMAT")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", origin.base.join("gitconfig"))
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
