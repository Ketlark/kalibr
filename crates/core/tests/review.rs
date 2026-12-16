//! Git-transition and storage tests for the review policy. Pure matrices (classifier,
//! precedence, glob matcher, receipt field rules) live in the unit tests of `review.rs`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::common::TempRepo;
use kalibr_core::config::{FamilyTable, ProjectConfig, ReviewConfig};
use kalibr_core::error::Error;
use kalibr_core::review::{
    ModelFamily, ReviewError, ReviewInput, ReviewIssue, ReviewReport, ReviewRequirement,
    ReviewStatus, ReviewVerdict, WorkTreeSnapshot, check_review_policy, record_review,
};
use kalibr_core::work_item::WorkItemError;

const ID: &str = "FEAT-1";
const CORE: &[&str] = &["crates/core/**"];

/// Domain wrapper over [`TempRepo`] seeded for review-policy tests.
struct ReviewFixture {
    repo: TempRepo,
}

impl ReviewFixture {
    /// Repository on `main` with one open work item, `crates/core/{a,b,c}.rs`, `docs/x.md` and an
    /// ignored directory, then switched to branch `feature` (no changes yet). Only three git
    /// processes run: `init`, `add` and `commit`; everything else is plain file writes.
    fn new() -> Self {
        let repo = TempRepo::new();
        repo.write_item(ID, "title = \"T\"\nrank = 1\n", "Body\n");
        repo.write("crates/core/a.rs", "fn a() {}\n");
        repo.write("crates/core/b.rs", "fn b() {}\n");
        repo.write("crates/core/c.rs", "fn c() {}\n");
        repo.write("docs/x.md", "doc\n");
        repo.write(".gitignore", "ignored/\n");
        let tip = repo.commit_all("chore: base");
        // Branch `feature` at the same commit, as a loose ref, then switch to it.
        assert!(
            fs::write(
                repo.root().join(".git/refs/heads/feature"),
                format!("{tip}\n")
            )
            .is_ok()
        );
        assert!(fs::write(repo.root().join(".git/HEAD"), "ref: refs/heads/feature\n").is_ok());
        Self { repo }
    }

    fn root(&self) -> &Path {
        self.repo.root()
    }

    fn base(&self) -> &Path {
        self.repo.base()
    }

    /// `true` when `git <args>` exits successfully.
    fn git_ok(&self, args: &[&str]) -> bool {
        self.repo.try_git(args).status.success()
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        self.repo.git_in(dir, args)
    }

    fn git(&self, args: &[&str]) -> String {
        self.repo.git(args)
    }

    fn write(&self, rel: &str, content: &str) {
        self.repo.write(rel, content);
    }

    fn remove(&self, rel: &str) {
        assert!(fs::remove_file(self.root().join(rel)).is_ok());
    }

    fn commit(&self, message: &str) {
        self.repo.commit_all(message);
    }

    fn config(cross_family: bool, required_on: &[&str]) -> ProjectConfig {
        ProjectConfig {
            review: ReviewConfig {
                cross_family,
                required_on: required_on.iter().map(|s| (*s).to_string()).collect(),
                families: families(),
            },
            ..ProjectConfig::default()
        }
    }

    fn status(&self, config: &ProjectConfig) -> ReviewReport {
        self.status_at(self.root(), config, None)
    }

    fn status_at(&self, dir: &Path, config: &ProjectConfig, base: Option<&str>) -> ReviewReport {
        match check_review_policy(dir, config, ID, base) {
            Ok(report) => report,
            Err(err) => panic!("status failed: {err}"),
        }
    }

    fn record(
        &self,
        config: &ProjectConfig,
        impl_model: &str,
        reviewer: &str,
        verdict: ReviewVerdict,
    ) -> ReviewReport {
        self.record_at(self.root(), config, impl_model, reviewer, verdict)
    }

    fn record_at(
        &self,
        dir: &Path,
        config: &ProjectConfig,
        impl_model: &str,
        reviewer: &str,
        verdict: ReviewVerdict,
    ) -> ReviewReport {
        match record_review(dir, config, ID, input(impl_model, reviewer, verdict), None) {
            Ok(report) => report,
            Err(err) => panic!("record failed: {err}"),
        }
    }

    fn receipt_file(&self) -> PathBuf {
        self.root()
            .join(".git/kalibr/reviews")
            .join(format!("{ID}.json"))
    }

    /// Record an accepted cross-family review and return its fingerprint.
    #[cfg(unix)]
    fn approve(&self, config: &ProjectConfig) -> String {
        let report = self.record(config, "claude-opus", "gpt-5", ReviewVerdict::Accept);
        assert_eq!(report.status, ReviewStatus::Approved);
        report.fingerprint
    }

    fn assert_status(&self, config: &ProjectConfig, expected: ReviewStatus, what: &str) {
        assert_eq!(self.status(config).status, expected, "{what}");
    }
}

/// A family table covering the models these scenarios name.
fn families() -> FamilyTable {
    [
        ("anthropic", &["claude", "anthropic"][..]),
        ("openai", &["gpt", "codex", "openai"][..]),
    ]
    .into_iter()
    .map(|(name, prefixes)| {
        (
            name.to_string(),
            prefixes.iter().map(|p| (*p).to_string()).collect(),
        )
    })
    .collect()
}

fn input(impl_model: &str, reviewer: &str, verdict: ReviewVerdict) -> ReviewInput {
    ReviewInput {
        impl_model: impl_model.to_string(),
        impl_thinking: None,
        reviewer_model: reviewer.to_string(),
        reviewer_thinking: None,
        verdict,
        rounds: 1,
        summary: "looks fine".to_string(),
        issues: Vec::new(),
    }
}

#[test]
#[ignore = "slow"]
fn changed_paths_required_status_and_rename_out_of_scope() {
    let fx = ReviewFixture::new();
    let strict = ReviewFixture::config(true, CORE);
    let unchanged = fx.status(&strict);
    assert_eq!(unchanged.status, ReviewStatus::NotRequired);
    assert!(unchanged.changed_paths.is_empty());
    assert_eq!(unchanged.base, "refs/heads/main");
    assert!(!unchanged.merge_base.is_empty());
    assert!(unchanged.receipt.is_none());

    fx.write("docs/x.md", "changed\n");
    let outside = fx.status(&strict);
    assert_eq!(outside.status, ReviewStatus::NotRequired);
    assert_eq!(outside.changed_paths, vec!["docs/x.md"]);
    assert!(outside.matched_paths.is_empty());

    fx.write("crates/core/a.rs", "fn changed() {}\n");
    fx.write("crates/core/new/b.rs", "fn b() {}\n");
    fx.write("docs/with space.md", "spaced\n");
    fx.write("ignored/skip.txt", "x\n");
    let empty_policy = ReviewFixture::config(true, &[]);
    let (no_patterns, required) = std::thread::scope(|s| {
        let a = s.spawn(|| fx.status(&empty_policy));
        let b = s.spawn(|| fx.status(&strict));
        let Ok(a) = a.join() else {
            panic!("empty-policy status worker panicked");
        };
        let Ok(b) = b.join() else {
            panic!("strict status worker panicked");
        };
        (a, b)
    });
    assert_eq!(no_patterns.status, ReviewStatus::NotRequired);
    assert_eq!(required.status, ReviewStatus::Required);
    assert_eq!(
        required.changed_paths,
        vec![
            "crates/core/a.rs",
            "crates/core/new/b.rs",
            "docs/with space.md",
            "docs/x.md"
        ]
    );
    assert_eq!(
        required.matched_paths,
        vec!["crates/core/a.rs", "crates/core/new/b.rs"]
    );

    // Moving a required file out of the pattern still counts as touching it.
    fx.git(&["mv", "crates/core/a.rs", "docs/a.rs"]);
    let renamed = fx.status(&strict);
    assert_eq!(renamed.status, ReviewStatus::Required);
    assert!(
        renamed
            .matched_paths
            .contains(&"crates/core/a.rs".to_string())
    );
    assert!(renamed.changed_paths.contains(&"docs/a.rs".to_string()));
}

#[test]
#[ignore = "slow"]
fn a_receipt_for_the_base_engages_the_review_and_the_report_says_why() {
    let fx = ReviewFixture::new();
    let none = ReviewFixture::config(true, &[]);
    let core = ReviewFixture::config(true, CORE);
    fx.write("docs/x.md", "changed\n");

    let before = fx.status(&none);
    assert_eq!(before.status, ReviewStatus::NotRequired);
    assert_eq!(before.required_by, None);

    // `fix_before_merge` recorded: no `required_on` glob, yet the review is resolved.
    let recorded = fx.record(&none, "claude-opus", "gpt-5", ReviewVerdict::FixBeforeMerge);
    assert_eq!(recorded.status, ReviewStatus::Blocked);
    assert_eq!(recorded.required_by, Some(ReviewRequirement::Receipt));
    assert!(recorded.matched_paths.is_empty());
    assert_eq!(fx.status(&none).status, ReviewStatus::Blocked);

    // An edit makes the receipt stale, still engaged.
    fx.write("docs/x.md", "changed again\n");
    let stale = fx.status(&none);
    assert_eq!(stale.status, ReviewStatus::Stale);
    assert_eq!(stale.required_by, Some(ReviewRequirement::Receipt));

    // A matching glob is reported as the reason even when a receipt exists.
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    let matched = fx.status(&core);
    assert_eq!(matched.status, ReviewStatus::Stale);
    assert_eq!(matched.required_by, Some(ReviewRequirement::RequiredOn));

    // A receipt recorded for another base does not engage this one.
    fx.git(&["branch", "develop", "main"]);
    let other = fx.status_at(fx.root(), &none, Some("develop"));
    assert_eq!(other.status, ReviewStatus::NotRequired);
    assert_eq!(other.required_by, None);
}

#[test]
#[ignore = "slow"]
fn a_tag_that_shadows_the_base_branch_cannot_select_another_diff() {
    let fx = ReviewFixture::new();
    let strict = ReviewFixture::config(true, CORE);
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    fx.commit("feat(core): change the contract");
    // `main` the tag points at the feature tip: resolved as given, the diff would be empty.
    fx.git(&["tag", "main", "HEAD"]);

    let report = fx.status(&strict);

    assert_eq!(report.base, "refs/heads/main");
    assert_eq!(report.changed_paths, vec!["crates/core/a.rs"]);
    assert_eq!(report.status, ReviewStatus::Required);
    // A receipt recorded with the default base carries the canonical identity too.
    let recorded = fx.record(&strict, "claude-opus", "gpt-5", ReviewVerdict::Accept);
    assert_eq!(recorded.status, ReviewStatus::Approved);
    assert_eq!(
        recorded.receipt.map(|r| r.base),
        Some("refs/heads/main".to_string())
    );
}

#[test]
#[ignore = "slow"]
fn receipt_lifecycle_policy_storage_and_corruption() {
    let fx = ReviewFixture::new();
    let strict = ReviewFixture::config(true, CORE);
    let lax = ReviewFixture::config(false, CORE);
    fx.write("crates/core/a.rs", "fn changed() {}\n");

    // Same-family review violates the policy only when `cross_family` is on.
    let same = fx.record(
        &strict,
        "claude-sonnet",
        "claude-opus",
        ReviewVerdict::Accept,
    );
    assert_eq!(same.status, ReviewStatus::SameFamilyViolation);
    assert_eq!(fx.status(&lax).status, ReviewStatus::Approved);

    // Record a `fix_before_merge` round with thinking levels and an issue category, then accept
    // with updated thinking levels: the previous rounds move into `history` keeping their levels
    // while status stays based on the latest receipt only.
    let fix_input = ReviewInput {
        impl_model: "claude-opus".to_string(),
        impl_thinking: Some("high".to_string()),
        reviewer_model: "codex/gpt-6.2-sol".to_string(),
        reviewer_thinking: Some("medium".to_string()),
        verdict: ReviewVerdict::FixBeforeMerge,
        rounds: 1,
        summary: "add missing tests".to_string(),
        issues: vec![ReviewIssue::Tests],
    };
    let fix_round = match record_review(fx.root(), &strict, ID, fix_input, None) {
        Ok(report) => report,
        Err(err) => panic!("fix_before_merge record failed: {err}"),
    };
    assert_eq!(fix_round.status, ReviewStatus::Blocked);
    assert_eq!(
        fix_round.receipt.as_ref().map(|r| &r.issues),
        Some(&vec![ReviewIssue::Tests])
    );

    let accept_input = ReviewInput {
        impl_model: "claude-opus".to_string(),
        impl_thinking: Some("xhigh".to_string()),
        reviewer_model: "codex/gpt-6.2-sol".to_string(),
        reviewer_thinking: Some("low".to_string()),
        verdict: ReviewVerdict::Accept,
        rounds: 2,
        summary: "looks fine".to_string(),
        issues: Vec::new(),
    };
    let recorded = match record_review(fx.root(), &strict, ID, accept_input, None) {
        Ok(report) => report,
        Err(err) => panic!("accept record failed: {err}"),
    };
    assert_eq!(recorded.status, ReviewStatus::Approved);
    let Some(receipt) = &recorded.receipt else {
        panic!("record must return the receipt");
    };
    assert_eq!(receipt.work_item, ID);
    assert_eq!(receipt.impl_family, ModelFamily::declared("anthropic"));
    assert_eq!(receipt.reviewer_family, ModelFamily::declared("openai"));
    assert_eq!(receipt.impl_thinking.as_deref(), Some("xhigh"));
    assert_eq!(receipt.reviewer_thinking.as_deref(), Some("low"));
    assert_eq!(receipt.base, "refs/heads/main");
    assert_eq!(receipt.fingerprint, recorded.fingerprint);
    assert!(receipt.issues.is_empty());
    assert_eq!(receipt.history.len(), 2);
    assert_eq!(receipt.history[0].impl_model, "claude-sonnet");
    assert_eq!(receipt.history[0].impl_thinking, None);
    assert_eq!(receipt.history[0].reviewer_thinking, None);
    assert_eq!(receipt.history[0].verdict, ReviewVerdict::Accept);
    assert!(receipt.history[0].issues.is_empty());
    assert_eq!(receipt.history[1].verdict, ReviewVerdict::FixBeforeMerge);
    assert_eq!(receipt.history[1].impl_thinking.as_deref(), Some("high"));
    assert_eq!(
        receipt.history[1].reviewer_thinking.as_deref(),
        Some("medium")
    );
    assert_eq!(receipt.history[1].issues, vec![ReviewIssue::Tests]);
    assert_eq!(receipt.history[1].summary, "add missing tests");
    assert_eq!(receipt.history_issues(), vec![ReviewIssue::Tests]);
    let (same_status, same_canonical) = std::thread::scope(|s| {
        let a = s.spawn(|| fx.status(&strict));
        let b = s.spawn(|| fx.status_at(fx.root(), &strict, Some("refs/heads/main")));
        let Ok(a) = a.join() else {
            panic!("status worker panicked");
        };
        let Ok(b) = b.join() else {
            panic!("other-base status worker panicked");
        };
        (a, b)
    });
    assert_eq!(same_status, recorded);

    // Replaced atomically: one receipt file, and no snapshot leftovers in the git dir.
    let names: Vec<String> = fs::read_dir(fx.root().join(".git/kalibr/reviews"))
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(names, vec![format!("{ID}.json")]);
    let leftovers = fs::read_dir(fx.root().join(".git"))
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().contains("kalibr-review"))
                .count()
        })
        .unwrap_or_default();
    assert_eq!(leftovers, 0);

    let value = fs::read_to_string(fx.receipt_file())
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
    let Some(value) = value else {
        panic!("receipt file is not JSON");
    };
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["verdict"], "accept");
    assert_eq!(value["impl_family"], "anthropic");
    assert_eq!(value["reviewer_family"], "openai");
    assert_eq!(value["impl_thinking"], "xhigh");
    assert_eq!(value["reviewer_thinking"], "low");
    assert_eq!(value["issues"], serde_json::json!([]));
    assert_eq!(value["history"].as_array().map(Vec::len), Some(2));
    assert_eq!(value["history"][1]["impl_thinking"], "high");
    assert_eq!(value["history"][1]["reviewer_thinking"], "medium");
    assert_eq!(value["history"][1]["issues"], serde_json::json!(["tests"]));

    // A competing writer (sibling `<ID>.json.lock` present) is refused with a stale-lock hint,
    // without modifying the receipt or deleting the existing lock file.
    let lock_path = fx
        .root()
        .join(format!(".git/kalibr/reviews/{ID}.json.lock"));
    let receipt_bytes_before = fs::read(fx.receipt_file()).unwrap_or_default();
    assert!(!lock_path.exists(), "successful records release their lock");
    assert!(fs::write(&lock_path, "").is_ok());
    let locked = record_review(
        fx.root(),
        &strict,
        ID,
        input("claude-opus", "gpt-5", ReviewVerdict::Accept),
        None,
    );
    assert!(
        matches!(
            &locked,
            Err(Error::Review(ReviewError::ReceiptLocked { work_item, path }))
                if work_item == ID
                    && fs::canonicalize(path).ok() == fs::canonicalize(&lock_path).ok()
        ),
        "expected ReceiptLocked, got {locked:?}"
    );
    let lock_err_msg = locked.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        lock_err_msg.contains(&format!("{ID}.json.lock")) && lock_err_msg.contains("remove"),
        "{lock_err_msg}"
    );
    assert!(lock_path.exists(), "refused writer must not delete lock");
    assert_eq!(
        fs::read(fx.receipt_file()).unwrap_or_default(),
        receipt_bytes_before
    );
    assert!(fs::remove_file(&lock_path).is_ok());

    // A legacy receipt file without `history`, `issues` or thinking fields still loads cleanly.
    let legacy = serde_json::json!({
        "schema_version": 1,
        "work_item": ID,
        "impl_model": "claude-opus",
        "reviewer_model": "codex/gpt-6.2-sol",
        "impl_family": "anthropic",
        "reviewer_family": "openai",
        "verdict": "accept",
        "rounds": 1,
        "summary": "legacy",
        "base": "refs/heads/main",
        "fingerprint": recorded.fingerprint,
        "recorded_at_unix": 1
    });
    assert!(fs::write(fx.receipt_file(), legacy.to_string()).is_ok());
    let legacy_report = fx.status(&strict);
    assert_eq!(legacy_report.status, ReviewStatus::Approved);
    let Some(legacy_receipt) = legacy_report.receipt else {
        panic!("legacy receipt must load");
    };
    assert_eq!(legacy_receipt.impl_thinking, None);
    assert_eq!(legacy_receipt.reviewer_thinking, None);
    assert!(legacy_receipt.issues.is_empty());
    assert!(legacy_receipt.history.is_empty());

    // Both spellings of the same local branch are the same review (the receipt above was
    // recorded against `main`); another branch is a different review.
    assert_eq!(same_canonical.status, ReviewStatus::Approved);
    assert_eq!(same_canonical.base, "refs/heads/main");
    fx.git(&["branch", "other", "main"]);
    let other = fx.status_at(fx.root(), &strict, Some("other"));
    assert_eq!(other.status, ReviewStatus::Stale);
    assert_eq!(other.base, "refs/heads/other");

    // A stored receipt carrying a newline in a model id is refused on load.
    let mut forged = legacy;
    forged["impl_model"] = "claude-opus\nImpl-Model: evil".into();
    assert!(fs::write(fx.receipt_file(), forged.to_string()).is_ok());
    assert!(matches!(
        check_review_policy(fx.root(), &strict, ID, None),
        Err(Error::Review(ReviewError::InvalidReceipt { message, .. })) if message.contains("control")
    ));

    // Malformed receipt permutations are unit-tested; end-to-end corruption fails both status and
    // record with `InvalidReceipt` and leaves the corrupt bytes untouched (with no stray lock).
    let corrupt_bytes = b"{not json";
    assert!(fs::write(fx.receipt_file(), corrupt_bytes).is_ok());
    assert!(matches!(
        check_review_policy(fx.root(), &strict, ID, None),
        Err(Error::Review(ReviewError::InvalidReceipt { .. }))
    ));
    assert!(matches!(
        record_review(
            fx.root(),
            &strict,
            ID,
            input("claude-opus", "gpt-5", ReviewVerdict::Accept),
            None
        ),
        Err(Error::Review(ReviewError::InvalidReceipt { .. }))
    ));
    assert_eq!(
        fs::read(fx.receipt_file()).unwrap_or_default(),
        corrupt_bytes
    );
    assert!(!lock_path.exists());
}

#[test]
#[ignore = "slow"]
fn fingerprint_is_identical_untracked_staged_and_committed() {
    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, CORE);
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    fx.write("crates/core/new.rs", "fn n() {}\n");
    // A force-added ignored file exists only in the index until it is committed.
    fx.write("ignored/forced.txt", "forced\n");
    fx.git(&["add", "-f", "ignored/forced.txt"]);
    let reviewed = fx.record(&config, "claude-opus", "gpt-5", ReviewVerdict::Accept);
    assert_eq!(reviewed.status, ReviewStatus::Approved);
    assert!(
        reviewed
            .changed_paths
            .contains(&"ignored/forced.txt".to_string())
    );

    let check = |what: &str| {
        let report = fx.status(&config);
        assert_eq!(report.status, ReviewStatus::Approved, "{what}");
        assert_eq!(report.fingerprint, reviewed.fingerprint, "{what}");
    };
    fx.git(&["add", "crates/core/new.rs"]);
    check("new file staged, edit unstaged");
    fx.git(&["add", "-A"]);
    check("everything staged");
    fx.commit("feat: change");
    check("committed");
}

#[test]
#[ignore = "slow"]
fn staged_mode_change_survives_core_filemode_false() {
    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, CORE);
    fx.git(&["config", "--replace-all", "core.fileMode", "false"]);
    // The index records mode 100755 while the file on disk stays 644.
    fx.git(&["add", "--chmod=+x", "crates/core/b.rs"]);
    let reviewed = fx.record(&config, "claude-opus", "gpt-5", ReviewVerdict::Accept);
    assert_eq!(reviewed.status, ReviewStatus::Approved);
    assert_eq!(reviewed.changed_paths, vec!["crates/core/b.rs"]);

    fx.commit("feat: make b executable");
    let after = fx.status(&config);
    assert_eq!(after.status, ReviewStatus::Approved);
    assert_eq!(after.fingerprint, reviewed.fingerprint);
}

#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn staged_submodule_advance_survives_deinit() {
    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, &["**"]);
    let identity = [
        "-c",
        "user.name=N",
        "-c",
        "user.email=n@example.invalid",
        "-c",
        "commit.gpgsign=false",
    ];
    let with_identity = |extra: &[&str]| -> Vec<String> {
        identity
            .iter()
            .chain(extra)
            .map(|s| (*s).to_string())
            .collect()
    };
    let run_in = |dir: &Path, extra: &[&str]| {
        let args = with_identity(extra);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        fx.git_in(dir, &refs)
    };

    let origin = fx.base().join("sub-origin");
    assert!(fs::create_dir(&origin).is_ok());
    fx.git_in(&origin, &["init", "-q", "--template="]);
    assert!(fs::write(origin.join("f.txt"), "1\n").is_ok());
    fx.git_in(&origin, &["add", "-A"]);
    run_in(&origin, &["commit", "-q", "-m", "one"]);
    let Some(origin_str) = origin.to_str() else {
        panic!("non-UTF-8 temp path");
    };
    fx.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        origin_str,
        "vendor/sub",
    ]);
    fx.commit("feat: add submodule");

    // Advance the submodule, stage the new gitlink, then deinit so no checkout remains.
    let sub = fx.root().join("vendor/sub");
    run_in(&sub, &["commit", "-q", "--allow-empty", "-m", "two"]);
    let advanced = fx.git_in(&sub, &["rev-parse", "HEAD"]);
    fx.git(&["add", "vendor/sub"]);
    fx.git(&["submodule", "deinit", "-q", "-f", "vendor/sub"]);
    assert!(
        fx.git(&["ls-files", "-s", "vendor/sub"])
            .contains(&advanced)
    );

    let reviewed = fx.record(&config, "claude-opus", "gpt-5", ReviewVerdict::Accept);
    assert_eq!(reviewed.status, ReviewStatus::Approved);
    assert!(reviewed.changed_paths.contains(&"vendor/sub".to_string()));
    fx.git(&["commit", "-q", "-m", "feat: advance submodule"]);
    let after = fx.status(&config);
    assert_eq!(after.status, ReviewStatus::Approved);
    assert_eq!(after.fingerprint, reviewed.fingerprint);
}

#[test]
#[ignore = "slow"]
fn assume_unchanged_and_populated_skip_worktree_edits_are_seen() {
    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, CORE);
    fx.git(&["update-index", "--assume-unchanged", "crates/core/b.rs"]);
    fx.git(&["update-index", "--skip-worktree", "crates/core/c.rs"]);
    fx.write("crates/core/b.rs", "fn b1() {}\n");
    fx.write("crates/core/c.rs", "fn c1() {}\n");
    // Git itself no longer sees either edit.
    assert_eq!(fx.git(&["status", "--porcelain"]), "");

    let reviewed = fx.record(&config, "claude-opus", "gpt-5", ReviewVerdict::Accept);
    assert_eq!(reviewed.status, ReviewStatus::Approved);
    assert_eq!(
        reviewed.changed_paths,
        vec!["crates/core/b.rs", "crates/core/c.rs"]
    );

    fx.write("crates/core/b.rs", "fn b2() {}\n");
    fx.assert_status(&config, ReviewStatus::Stale, "assume-unchanged edit");
    fx.write("crates/core/b.rs", "fn b1() {}\n");
    fx.write("crates/core/c.rs", "fn c2() {}\n");
    fx.assert_status(&config, ReviewStatus::Stale, "skip-worktree edit");

    // An unpopulated skip-worktree entry (absent from the working tree) must keep its bit so
    // the snapshot does not treat it as deleted.
    fx.write("crates/core/c.rs", "fn c1() {}\n");
    fx.git(&["update-index", "--skip-worktree", "crates/core/a.rs"]);
    fx.remove("crates/core/a.rs");
    let with_unpopulated = fx.status(&config);
    assert_eq!(with_unpopulated.status, ReviewStatus::Approved);
    assert_eq!(
        with_unpopulated.changed_paths,
        vec!["crates/core/b.rs", "crates/core/c.rs"]
    );
}

#[test]
fn worktree_snapshot_handles_missing_index_and_rejects_unreadable_index() {
    use kalibr_core::git::{GitPaths, git_paths};

    let repo = TempRepo::new();
    repo.write("hello.txt", "hi\n");
    let Ok(paths) = git_paths(repo.root()) else {
        panic!("git_paths failed on fresh repo");
    };
    assert!(
        !paths.index.exists(),
        "fresh repo without staging must not have .git/index yet"
    );

    if let Err(err) = WorkTreeSnapshot::capture(repo.root(), &paths) {
        panic!("WorkTreeSnapshot::capture should tolerate missing index: {err}");
    }

    let bad_paths = GitPaths {
        index: repo.root().join(".git"),
        ..paths
    };
    assert!(matches!(
        WorkTreeSnapshot::capture(repo.root(), &bad_paths),
        Err(Error::ReadFile { .. })
    ));
}

#[test]
#[ignore = "slow"]
fn split_index_and_sparse_checkout_are_rejected_explicitly() {
    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, CORE);
    let reason = |fx: &ReviewFixture| match check_review_policy(fx.root(), &config, ID, None) {
        Err(Error::UnsupportedRepoState { reason }) => reason,
        other => panic!("expected UnsupportedRepoState, got {other:?}"),
    };

    // Real sparse checkout (sets `core.sparseCheckout` and skip-worktree bits).
    fx.git(&["sparse-checkout", "set", "--cone", "docs", "crates/core"]);
    assert!(reason(&fx).contains("sparse"));
    fx.git(&["sparse-checkout", "disable"]);
    assert_eq!(fx.status(&config).status, ReviewStatus::NotRequired);

    // A real split index writes `.git/sharedindex.*`, which a snapshot must never touch.
    fx.git(&["update-index", "--split-index"]);
    // File names and bytes of `.git/sharedindex.*`. Modification times are deliberately not
    // compared: Git itself refreshes a shared index's mtime whenever any command reads the
    // split index (even `git status`), which detection via `rev-parse` cannot avoid.
    let shared = || -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = fs::read_dir(fx.root().join(".git"))
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_name().to_string_lossy().starts_with("sharedindex."))
                    .map(|e| {
                        (
                            e.file_name().to_string_lossy().into_owned(),
                            fs::read(e.path()).unwrap_or_default(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
    };
    let before = shared();
    assert!(!before.is_empty(), "the repository must really be split");
    assert!(reason(&fx).contains("split index"));
    assert_eq!(
        shared(),
        before,
        "no shared index file was created, removed or rewritten"
    );

    // The configuration flag alone is rejected too; turning both off recovers.
    fx.git(&["update-index", "--no-split-index"]);
    fx.git(&["config", "core.splitIndex", "true"]);
    assert!(reason(&fx).contains("splitIndex"));
    fx.git(&["config", "core.splitIndex", "false"]);
    assert_eq!(fx.status(&config).status, ReviewStatus::NotRequired);
}

#[test]
fn unresolved_conflicts_refuse_to_fingerprint() {
    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, CORE);
    fx.git(&["checkout", "-q", "main"]);
    fx.write("crates/core/a.rs", "fn main_side() {}\n");
    fx.commit("feat: main side");
    fx.git(&["checkout", "-q", "feature"]);
    fx.write("crates/core/a.rs", "fn feature_side() {}\n");
    fx.commit("feat: feature side");
    assert!(!fx.git_ok(&["merge", "-q", "main"]), "merge must conflict");
    assert!(matches!(
        check_review_policy(fx.root(), &config, ID, None),
        Err(Error::Review(ReviewError::UnmergedIndex { paths })) if paths == vec!["crates/core/a.rs".to_string()]
    ));
}

#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn status_and_record_never_write_the_object_database_or_index() {
    use std::os::unix::fs::PermissionsExt;

    fn walk(dir: &Path, dirs: &mut Vec<PathBuf>, files: &mut usize) {
        dirs.push(dir.to_path_buf());
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, dirs, files);
            } else {
                *files += 1;
            }
        }
    }

    /// Makes the directories writable again so the fixture can be removed.
    struct Restore(Vec<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            for dir in &self.0 {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
            }
        }
    }

    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, CORE);
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    fx.write("crates/core/new.rs", "fn n() {}\n");
    fx.write("docs/x.md", "edited\n");

    // A `post-index-change` hook proves hooks fire for ordinary git but never for snapshots.
    let sentinel = fx.base().join("hook-ran");
    let Some(sentinel_str) = sentinel.to_str() else {
        panic!("non-UTF-8 temp path");
    };
    let hook = fx.repo.hooks_dir().join("post-index-change");
    assert!(fs::write(&hook, format!("#!/bin/sh\ntouch '{sentinel_str}'\n")).is_ok());
    assert!(fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).is_ok());
    fx.git(&["add", "crates/core/new.rs", "docs/x.md"]);
    assert!(
        sentinel.exists(),
        "the hook must fire for a normal `git add`"
    );
    assert!(fs::remove_file(&sentinel).is_ok());

    // Same for a configured fsmonitor hook, which Git runs whenever it reads the index.
    let fsmonitor_sentinel = fx.base().join("fsmonitor-ran");
    let Some(fsmonitor_str) = fsmonitor_sentinel.to_str() else {
        panic!("non-UTF-8 temp path");
    };
    let cfg_path = fx.root().join(".git/config");
    let existing = fs::read_to_string(&cfg_path).unwrap_or_default();
    let escaped = fsmonitor_str.replace('\'', "'\\''");
    assert!(
        fs::write(
            &cfg_path,
            format!("{existing}[core]\n\tfsmonitor = \"sh -c 'touch \\\"{escaped}\\\"' --\"\n")
        )
        .is_ok()
    );
    fx.git(&["status", "--porcelain"]);
    assert!(
        fsmonitor_sentinel.exists(),
        "the fsmonitor hook must fire for a normal `git status`"
    );
    assert!(fs::remove_file(&fsmonitor_sentinel).is_ok());
    // That `git status` may have rewritten the index and fired the first hook as well.
    let _ = fs::remove_file(&sentinel);

    let objects = fx.root().join(".git/objects");
    let (mut dirs, mut loose_before) = (Vec::new(), 0);
    walk(&objects, &mut dirs, &mut loose_before);
    let restore = Restore(dirs.clone());
    for dir in &dirs {
        assert!(fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).is_ok());
    }
    if fs::write(objects.join("probe"), "x").is_ok() {
        // Running as a user that ignores directory permissions (root): nothing to prove.
        let _ = fs::remove_file(objects.join("probe"));
        drop(restore);
        return;
    }

    let index_before = fs::read(fx.root().join(".git/index")).unwrap_or_default();
    assert!(!index_before.is_empty());
    assert_eq!(fx.status(&config).status, ReviewStatus::Required);
    assert!(fx.approve(&config).len() > 10);
    assert_eq!(fx.status(&config).status, ReviewStatus::Approved);

    assert!(!sentinel.exists(), "snapshot commands must not run hooks");
    assert!(
        !fsmonitor_sentinel.exists(),
        "snapshot commands must not run the fsmonitor hook"
    );
    let (mut after_dirs, mut loose_after) = (Vec::new(), 0);
    walk(&objects, &mut after_dirs, &mut loose_after);
    assert_eq!(loose_after, loose_before, "no new objects");
    assert_eq!(after_dirs.len(), dirs.len(), "no new fan-out directories");
    assert_eq!(
        fs::read(fx.root().join(".git/index")).unwrap_or_default(),
        index_before,
        "the real index is untouched"
    );
    drop(restore);
}

#[test]
#[ignore = "slow"]
fn content_odd_path_deletion_and_gitlink_changes_make_the_receipt_stale() {
    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, CORE);

    // Reviewed state: tracked edit plus untracked files with awkward names and a nested repo.
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    fx.write("crates/core/with space.rs", "fn s() {}\n");
    #[cfg(unix)]
    fx.write("crates/core/back\\slash.rs", "fn bs() {}\n");
    let nested = fx.root().join("vendor/dep");
    assert!(fs::create_dir_all(&nested).is_ok());
    fx.git_in(&nested, &["init", "-q", "--template="]);
    let commit_nested = |message: &str| {
        fx.git_in(&nested, &["add", "-A"]);
        fx.git_in(
            &nested,
            &[
                "-c",
                "user.name=N",
                "-c",
                "user.email=n@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                message,
            ],
        );
    };
    assert!(fs::write(nested.join("f.txt"), "1\n").is_ok());
    commit_nested("one");

    let baseline = fx.record(&config, "claude-opus", "gpt-5", ReviewVerdict::Accept);
    assert_eq!(baseline.status, ReviewStatus::Approved);
    for path in ["crates/core/with space.rs", "vendor/dep"] {
        assert!(baseline.changed_paths.contains(&path.to_string()), "{path}");
    }
    #[cfg(unix)]
    assert!(
        baseline
            .changed_paths
            .contains(&"crates/core/back\\slash.rs".to_string())
    );

    // Content of a tracked file.
    fx.write("crates/core/a.rs", "fn other() {}\n");
    fx.assert_status(&config, ReviewStatus::Stale, "tracked content");
    fx.write("crates/core/a.rs", "fn changed() {}\n");

    // Content of untracked files whose names contain a space and a literal backslash.
    fx.write("crates/core/with space.rs", "fn s2() {}\n");
    #[cfg(unix)]
    fx.write("crates/core/back\\slash.rs", "fn bs2() {}\n");
    fx.assert_status(&config, ReviewStatus::Stale, "space / backslash paths");
    fx.write("crates/core/with space.rs", "fn s() {}\n");
    #[cfg(unix)]
    fx.write("crates/core/back\\slash.rs", "fn bs() {}\n");

    // Deletion of an untouched tracked file.
    fx.remove("docs/x.md");
    fx.assert_status(&config, ReviewStatus::Stale, "deletion");
    fx.write("docs/x.md", "doc\n");

    // Nested repository gets a new commit (the gitlink changes).
    assert!(fs::write(nested.join("f.txt"), "2\n").is_ok());
    commit_nested("two");
    fx.assert_status(&config, ReviewStatus::Stale, "nested repository commit");
    fx.git_in(&nested, &["reset", "-q", "--hard", "HEAD~1"]);

    // Ignored files never matter; everything restored means the receipt is valid again.
    fx.write("ignored/build.log", "noise\n");
    let after = fx.status(&config);
    assert_eq!(after.status, ReviewStatus::Approved);
    assert_eq!(after.fingerprint, baseline.fingerprint);
}

#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn exec_bit_and_symlink_changes_make_the_receipt_stale() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, CORE);
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    assert!(symlink("a.rs", fx.root().join("crates/core/link")).is_ok());
    let baseline = fx.record(&config, "claude-opus", "gpt-5", ReviewVerdict::Accept);
    assert_eq!(baseline.status, ReviewStatus::Approved);
    assert!(
        baseline
            .changed_paths
            .contains(&"crates/core/link".to_string())
    );

    let a = fx.root().join("crates/core/a.rs");
    let set_mode = |mode: u32| {
        assert!(fs::set_permissions(&a, fs::Permissions::from_mode(mode)).is_ok());
    };
    set_mode(0o755);
    fx.assert_status(&config, ReviewStatus::Stale, "chmod +x");
    set_mode(0o644);

    let b = fx.root().join("crates/core/b.rs");
    fx.remove("crates/core/b.rs");
    assert!(symlink("a.rs", &b).is_ok());
    fx.assert_status(&config, ReviewStatus::Stale, "file replaced by symlink");
    fx.remove("crates/core/b.rs");
    fx.write("crates/core/b.rs", "fn b() {}\n");

    let link = fx.root().join("crates/core/link");
    fx.remove("crates/core/link");
    assert!(symlink("b.rs", &link).is_ok());
    fx.assert_status(&config, ReviewStatus::Stale, "symlink target changed");
    fx.remove("crates/core/link");
    assert!(symlink("a.rs", &link).is_ok());

    let after = fx.status(&config);
    assert_eq!(after.status, ReviewStatus::Approved);
    assert_eq!(after.fingerprint, baseline.fingerprint);
}

#[cfg(unix)]
#[test]
fn non_utf8_changed_paths_are_rejected_with_a_clear_error() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let fx = ReviewFixture::new();
    let name = OsStr::from_bytes(b"crates/core/bad\xff.rs");
    if fs::write(fx.root().join(name), "x\n").is_err() {
        // The filesystem (e.g. APFS) refuses non-UTF-8 names, so there is nothing to test.
        return;
    }
    let config = ReviewFixture::config(true, CORE);
    assert!(matches!(
        check_review_policy(fx.root(), &config, ID, None),
        Err(Error::Review(ReviewError::InvalidInput { message })) if message.contains("not valid UTF-8")
    ));
}

#[test]
#[ignore = "slow"]
fn receipt_is_shared_between_main_checkout_and_linked_worktree() {
    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, CORE);
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    fx.commit("feat: change");

    let linked = fx.base().join("linked-wt");
    let Some(linked_str) = linked.to_str() else {
        panic!("non-UTF-8 temp path");
    };
    fx.git(&["worktree", "add", "-q", "-b", "wt-branch", linked_str]);
    assert!(linked.join(".git").is_file());

    // Recorded in the main checkout, visible from the linked worktree.
    let recorded = fx.record(&config, "claude-opus", "gpt-5", ReviewVerdict::Accept);
    let from_linked = fx.status_at(&linked, &config, None);
    assert_eq!(from_linked.status, ReviewStatus::Approved);
    assert_eq!(from_linked.receipt, recorded.receipt);

    // Recorded in the linked worktree, visible (and replaced) in the main checkout.
    let rerecorded = fx.record_at(
        &linked,
        &config,
        "gpt-5",
        "claude-opus",
        ReviewVerdict::Block,
    );
    assert_eq!(rerecorded.status, ReviewStatus::Blocked);
    let from_main = fx.status(&config);
    assert_eq!(from_main.status, ReviewStatus::Blocked);
    assert_eq!(from_main.receipt, rerecorded.receipt);

    // The receipt lives in the common git dir and never shows up in `git status`.
    assert!(fx.receipt_file().is_file());
    assert_eq!(fx.git(&["status", "--porcelain"]), "");
    assert_eq!(fx.git_in(&linked, &["status", "--porcelain"]), "");
}

#[test]
fn unknown_ids_bad_bases_and_bad_input_fail_without_writing() {
    let fx = ReviewFixture::new();
    let config = ReviewFixture::config(true, CORE);
    assert!(matches!(
        check_review_policy(fx.root(), &config, "NOPE", None),
        Err(Error::WorkItem(WorkItemError::NotFound { id })) if id == "NOPE"
    ));
    for base in ["", "-x", "--output=/tmp/x", "~/x", "a b", "a;b"] {
        assert!(
            matches!(
                check_review_policy(fx.root(), &config, ID, Some(base)),
                Err(Error::Review(ReviewError::InvalidBase { .. }))
            ),
            "{base:?}"
        );
    }
    // Syntactically valid but unknown ref: a Git error, not a panic.
    assert!(matches!(
        check_review_policy(fx.root(), &config, ID, Some("no-such-branch")),
        Err(Error::Git { .. })
    ));
    let mut zero = input("claude-opus", "gpt-5", ReviewVerdict::Accept);
    zero.rounds = 0;
    let mut accept_with_issue = input("claude-opus", "gpt-5", ReviewVerdict::Accept);
    accept_with_issue.issues = vec![ReviewIssue::Bug];
    let mut bad_impl_thinking = input("claude-opus", "gpt-5", ReviewVerdict::Accept);
    bad_impl_thinking.impl_thinking = Some("High".to_string());
    let mut bad_reviewer_thinking = input("claude-opus", "gpt-5", ReviewVerdict::Accept);
    bad_reviewer_thinking.reviewer_thinking = Some("low\n".to_string());
    for bad in [
        input("", "gpt-5", ReviewVerdict::Accept),
        input("claude-opus", "openai/claude-opus", ReviewVerdict::Accept),
        input(
            "claude-opus\nImpl-Model: evil",
            "gpt-5",
            ReviewVerdict::Accept,
        ),
        input("claude-opus", "gpt-5\r", ReviewVerdict::Accept),
        zero,
        accept_with_issue,
        bad_impl_thinking,
        bad_reviewer_thinking,
    ] {
        assert!(matches!(
            record_review(fx.root(), &config, ID, bad, None),
            Err(Error::Review(ReviewError::InvalidInput { .. }))
        ));
    }
    assert!(!fx.root().join(".git/kalibr").exists());
}
