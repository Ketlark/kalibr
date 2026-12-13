//! Git-transition and storage tests for the review policy. Pure matrices (classifier,
//! precedence, glob matcher, receipt field rules) live in the unit tests of `review.rs`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use kalibr_core::config::{ProjectConfig, ReviewConfig};
use kalibr_core::error::Error;
use kalibr_core::git::scrub_git_env;
use kalibr_core::review::{
    ModelFamily, ReviewInput, ReviewReport, ReviewStatus, ReviewVerdict, check_review_policy,
    record_review,
};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

const ID: &str = "FEAT-1";
const CORE: &[&str] = &["crates/core/**"];

/// `<base>/repo` plus `<base>/gitconfig`, removed on drop.
struct Fixture {
    base: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn allocate(label: &str) -> Self {
        loop {
            let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let base = std::env::temp_dir().join(format!(
                "kalibr-core-review-{label}-{}-{seq}",
                std::process::id()
            ));
            match fs::create_dir(&base) {
                Ok(()) => {
                    let fixture = Self {
                        root: base.join("repo"),
                        base,
                    };
                    assert!(fs::create_dir(&fixture.root).is_ok());
                    assert!(fs::write(fixture.base.join("gitconfig"), "").is_ok());
                    assert!(fs::write(fixture.base.join("empty"), "").is_ok());
                    return fixture;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => panic!("cannot create {}: {err}", base.display()),
            }
        }
    }

    /// Repository on `main` with one open work item, `crates/core/{a,b}.rs`, `docs/x.md` and an
    /// ignored directory, then switched to branch `feature` (no changes yet). Only three git
    /// processes run: `init`, `add` and `commit`; everything else is plain file writes.
    fn new(label: &str) -> Self {
        let fx = Self::allocate(label);
        fx.git(&["init", "-q", "--template="]);
        // The library under test spawns git with the developer's real global configuration
        // (the process environment cannot be changed without `unsafe`), so neutralize, in the
        // repository-local config, the keys that influence what gets staged or hashed.
        // Residual risk: any other global setting (includes, hooks, filters, ...) still leaks.
        let empty = fx.base.join("empty");
        let Some(empty) = empty.to_str() else {
            panic!("non-UTF-8 temp path");
        };
        let empty = empty.replace('\\', "\\\\");
        let mut config = format!(
            "[user]\n\tname = Kalibr Test\n\temail = test@example.invalid\n\
             [commit]\n\tgpgsign = false\n\
             [core]\n\texcludesFile = \"{empty}\"\n\tattributesFile = \"{empty}\"\n\
             \tautocrlf = false\n\tsafecrlf = false\n"
        );
        if cfg!(unix) {
            config.push_str("\tfileMode = true\n\tsymlinks = true\n");
        }
        let config_path = fx.root.join(".git/config");
        let existing = fs::read_to_string(&config_path).unwrap_or_default();
        assert!(fs::write(&config_path, format!("{existing}{config}")).is_ok());
        fx.set_head("main");
        fx.write(
            &format!("docs/work-items/{ID}.md"),
            &format!(
                "+++\nid = \"{ID}\"\ntitle = \"T\"\npriority = \"p0\"\nrank = 1\n+++\n\nBody\n"
            ),
        );
        fx.write("crates/core/a.rs", "fn a() {}\n");
        fx.write("crates/core/b.rs", "fn b() {}\n");
        fx.write("crates/core/c.rs", "fn c() {}\n");
        fx.write("docs/x.md", "doc\n");
        fx.write(".gitignore", "ignored/\n");
        fx.commit("chore: base");
        // Branch `feature` at the same commit, as a loose ref, then switch to it.
        let tip = fs::read_to_string(fx.root.join(".git/refs/heads/main")).unwrap_or_default();
        assert!(fs::write(fx.root.join(".git/refs/heads/feature"), tip).is_ok());
        fx.set_head("feature");
        fx
    }

    fn set_head(&self, branch: &str) {
        let head = self.root.join(".git/HEAD");
        assert!(fs::write(head, format!("ref: refs/heads/{branch}\n")).is_ok());
    }

    /// `true` when `git <args>` exits successfully.
    fn git_ok(&self, args: &[&str]) -> bool {
        self.git_command(&self.root)
            .args(args)
            .output()
            .is_ok_and(|out| out.status.success())
    }

    fn git_command(&self, dir: &Path) -> Command {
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

    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let Ok(out) = self.git_command(dir).args(args).output() else {
            panic!("failed to spawn git {args:?}");
        };
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.root, args)
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            assert!(fs::create_dir_all(parent).is_ok());
        }
        assert!(fs::write(&path, content).is_ok());
    }

    fn remove(&self, rel: &str) {
        assert!(fs::remove_file(self.root.join(rel)).is_ok());
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }

    fn config(cross_family: bool, required_on: &[&str]) -> ProjectConfig {
        ProjectConfig {
            review: ReviewConfig {
                cross_family,
                required_on: required_on.iter().map(|s| (*s).to_string()).collect(),
            },
            ..ProjectConfig::default()
        }
    }

    fn status(&self, config: &ProjectConfig) -> ReviewReport {
        self.status_at(&self.root, config, None)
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
        self.record_at(&self.root, config, impl_model, reviewer, verdict)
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
        self.root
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

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn input(impl_model: &str, reviewer: &str, verdict: ReviewVerdict) -> ReviewInput {
    ReviewInput {
        impl_model: impl_model.to_string(),
        reviewer_model: reviewer.to_string(),
        verdict,
        rounds: 1,
        summary: "looks fine".to_string(),
    }
}

#[test]
fn changed_paths_required_status_and_rename_out_of_scope() {
    let fx = Fixture::new("paths");
    let strict = Fixture::config(true, CORE);
    let unchanged = fx.status(&strict);
    assert_eq!(unchanged.status, ReviewStatus::NotRequired);
    assert!(unchanged.changed_paths.is_empty());
    assert_eq!(unchanged.base, "main");
    assert!(!unchanged.merge_base.is_empty());
    assert!(unchanged.receipt.is_none());

    fx.write("docs/x.md", "changed\n");
    let outside = fx.status(&strict);
    assert_eq!(outside.status, ReviewStatus::NotRequired);
    assert_eq!(outside.changed_paths, vec!["docs/x.md"]);
    assert!(outside.matched_paths.is_empty());

    fx.write("crates/core/a.rs", "fn changed() {}\n");
    assert_eq!(
        fx.status(&Fixture::config(true, &[])).status,
        ReviewStatus::NotRequired
    );

    fx.write("crates/core/new/b.rs", "fn b() {}\n");
    fx.write("docs/with space.md", "spaced\n");
    fx.write("ignored/skip.txt", "x\n");
    let required = fx.status(&strict);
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
fn receipt_lifecycle_policy_storage_and_corruption() {
    let fx = Fixture::new("lifecycle");
    let strict = Fixture::config(true, CORE);
    let lax = Fixture::config(false, CORE);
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

    let recorded = fx.record(
        &strict,
        "claude-opus",
        "codex/gpt-6.2-sol",
        ReviewVerdict::Accept,
    );
    assert_eq!(recorded.status, ReviewStatus::Approved);
    let Some(receipt) = &recorded.receipt else {
        panic!("record must return the receipt");
    };
    assert_eq!(receipt.work_item, ID);
    assert_eq!(receipt.impl_family, ModelFamily::Anthropic);
    assert_eq!(receipt.reviewer_family, ModelFamily::OpenAi);
    assert_eq!(receipt.base, "main");
    assert_eq!(receipt.fingerprint, recorded.fingerprint);
    assert_eq!(fx.status(&strict), recorded);

    // Replaced atomically: one receipt file, and no snapshot leftovers in the git dir.
    let names: Vec<String> = fs::read_dir(fx.root.join(".git/kalibr/reviews"))
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(names, vec![format!("{ID}.json")]);
    let leftovers = fs::read_dir(fx.root.join(".git"))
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

    // A different base string is a different review.
    let other = fx.status_at(&fx.root, &strict, Some("refs/heads/main"));
    assert_eq!(other.status, ReviewStatus::Stale);
    assert_eq!(other.base, "refs/heads/main");

    // Malformed receipt permutations are unit-tested; one end-to-end corruption case here.
    assert!(fs::write(fx.receipt_file(), "{not json").is_ok());
    assert!(matches!(
        check_review_policy(&fx.root, &strict, ID, None),
        Err(Error::InvalidReviewReceipt { .. })
    ));
}

#[test]
fn fingerprint_is_identical_untracked_staged_and_committed() {
    let fx = Fixture::new("states");
    let config = Fixture::config(true, CORE);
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
fn staged_mode_change_survives_core_filemode_false() {
    let fx = Fixture::new("filemode");
    let config = Fixture::config(true, CORE);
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
fn staged_submodule_advance_survives_deinit() {
    let fx = Fixture::new("submodule");
    let config = Fixture::config(true, &["**"]);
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

    let origin = fx.base.join("sub-origin");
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
    let sub = fx.root.join("vendor/sub");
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
fn assume_unchanged_and_populated_skip_worktree_edits_are_seen() {
    let fx = Fixture::new("flags");
    let config = Fixture::config(true, CORE);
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
}

#[test]
fn split_index_and_sparse_checkout_are_rejected_explicitly() {
    let fx = Fixture::new("unsupported");
    let config = Fixture::config(true, CORE);
    let reason = |fx: &Fixture| match check_review_policy(&fx.root, &config, ID, None) {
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
        let mut files: Vec<_> = fs::read_dir(fx.root.join(".git"))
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
    let fx = Fixture::new("conflict");
    let config = Fixture::config(true, CORE);
    fx.git(&["checkout", "-q", "main"]);
    fx.write("crates/core/a.rs", "fn main_side() {}\n");
    fx.commit("feat: main side");
    fx.git(&["checkout", "-q", "feature"]);
    fx.write("crates/core/a.rs", "fn feature_side() {}\n");
    fx.commit("feat: feature side");
    assert!(!fx.git_ok(&["merge", "-q", "main"]), "merge must conflict");
    assert!(matches!(
        check_review_policy(&fx.root, &config, ID, None),
        Err(Error::UnmergedIndex { paths }) if paths == vec!["crates/core/a.rs".to_string()]
    ));
}

#[cfg(unix)]
#[test]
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

    let fx = Fixture::new("readonly");
    let config = Fixture::config(true, CORE);
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    fx.write("crates/core/new.rs", "fn n() {}\n");
    fx.write("docs/x.md", "edited\n");
    fx.git(&["add", "crates/core/new.rs"]);

    // A `post-index-change` hook proves hooks fire for ordinary git but never for snapshots.
    let sentinel = fx.base.join("hook-ran");
    let Some(sentinel_str) = sentinel.to_str() else {
        panic!("non-UTF-8 temp path");
    };
    let hooks = fx.root.join(".git/hooks");
    assert!(fs::create_dir_all(&hooks).is_ok());
    let hook = hooks.join("post-index-change");
    assert!(fs::write(&hook, format!("#!/bin/sh\ntouch '{sentinel_str}'\n")).is_ok());
    assert!(fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).is_ok());
    fx.git(&["add", "docs/x.md"]);
    assert!(
        sentinel.exists(),
        "the hook must fire for a normal `git add`"
    );
    assert!(fs::remove_file(&sentinel).is_ok());

    // Same for a configured fsmonitor hook, which Git runs whenever it reads the index.
    let fsmonitor_sentinel = fx.base.join("fsmonitor-ran");
    let Some(fsmonitor_str) = fsmonitor_sentinel.to_str() else {
        panic!("non-UTF-8 temp path");
    };
    let fsmonitor = fx.base.join("fsmonitor.sh");
    assert!(fs::write(&fsmonitor, format!("#!/bin/sh\ntouch '{fsmonitor_str}'\n")).is_ok());
    assert!(fs::set_permissions(&fsmonitor, fs::Permissions::from_mode(0o755)).is_ok());
    let Some(fsmonitor_cmd) = fsmonitor.to_str() else {
        panic!("non-UTF-8 temp path");
    };
    fx.git(&["config", "core.fsmonitor", fsmonitor_cmd]);
    fx.git(&["status", "--porcelain"]);
    assert!(
        fsmonitor_sentinel.exists(),
        "the fsmonitor hook must fire for a normal `git status`"
    );
    assert!(fs::remove_file(&fsmonitor_sentinel).is_ok());
    // That `git status` may have rewritten the index and fired the first hook as well.
    let _ = fs::remove_file(&sentinel);

    let objects = fx.root.join(".git/objects");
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

    let index_before = fs::read(fx.root.join(".git/index")).unwrap_or_default();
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
        fs::read(fx.root.join(".git/index")).unwrap_or_default(),
        index_before,
        "the real index is untouched"
    );
    drop(restore);
}

#[test]
fn content_odd_path_deletion_and_gitlink_changes_make_the_receipt_stale() {
    let fx = Fixture::new("matrix");
    let config = Fixture::config(true, CORE);

    // Reviewed state: tracked edit plus untracked files with awkward names and a nested repo.
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    fx.write("crates/core/with space.rs", "fn s() {}\n");
    #[cfg(unix)]
    fx.write("crates/core/back\\slash.rs", "fn bs() {}\n");
    let nested = fx.root.join("vendor/dep");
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
fn exec_bit_and_symlink_changes_make_the_receipt_stale() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let fx = Fixture::new("symlinks");
    let config = Fixture::config(true, CORE);
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    assert!(symlink("a.rs", fx.root.join("crates/core/link")).is_ok());
    let baseline = fx.record(&config, "claude-opus", "gpt-5", ReviewVerdict::Accept);
    assert_eq!(baseline.status, ReviewStatus::Approved);
    assert!(
        baseline
            .changed_paths
            .contains(&"crates/core/link".to_string())
    );

    let a = fx.root.join("crates/core/a.rs");
    let set_mode = |mode: u32| {
        assert!(fs::set_permissions(&a, fs::Permissions::from_mode(mode)).is_ok());
    };
    set_mode(0o755);
    fx.assert_status(&config, ReviewStatus::Stale, "chmod +x");
    set_mode(0o644);

    let b = fx.root.join("crates/core/b.rs");
    fx.remove("crates/core/b.rs");
    assert!(symlink("a.rs", &b).is_ok());
    fx.assert_status(&config, ReviewStatus::Stale, "file replaced by symlink");
    fx.remove("crates/core/b.rs");
    fx.write("crates/core/b.rs", "fn b() {}\n");

    let link = fx.root.join("crates/core/link");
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

    let fx = Fixture::new("non-utf8");
    let name = OsStr::from_bytes(b"crates/core/bad\xff.rs");
    if fs::write(fx.root.join(name), "x\n").is_err() {
        // The filesystem (e.g. APFS) refuses non-UTF-8 names, so there is nothing to test.
        return;
    }
    let config = Fixture::config(true, CORE);
    assert!(matches!(
        check_review_policy(&fx.root, &config, ID, None),
        Err(Error::InvalidReviewInput { message }) if message.contains("not valid UTF-8")
    ));
}

#[test]
fn receipt_is_shared_between_main_checkout_and_linked_worktree() {
    let fx = Fixture::new("linked");
    let config = Fixture::config(true, CORE);
    fx.write("crates/core/a.rs", "fn changed() {}\n");
    fx.commit("feat: change");

    let linked = fx.base.join("linked-wt");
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
    let fx = Fixture::new("errors");
    let config = Fixture::config(true, CORE);
    assert!(matches!(
        check_review_policy(&fx.root, &config, "NOPE", None),
        Err(Error::WorkItemNotFound { id }) if id == "NOPE"
    ));
    for base in ["", "-x", "--output=/tmp/x", "~/x", "a b", "a;b"] {
        assert!(
            matches!(
                check_review_policy(&fx.root, &config, ID, Some(base)),
                Err(Error::InvalidReviewBase { .. })
            ),
            "{base:?}"
        );
    }
    // Syntactically valid but unknown ref: a Git error, not a panic.
    assert!(matches!(
        check_review_policy(&fx.root, &config, ID, Some("no-such-branch")),
        Err(Error::Git { .. })
    ));
    let mut zero = input("claude-opus", "gpt-5", ReviewVerdict::Accept);
    zero.rounds = 0;
    for bad in [
        input("", "gpt-5", ReviewVerdict::Accept),
        input("claude-opus", "openai/claude-opus", ReviewVerdict::Accept),
        zero,
    ] {
        assert!(matches!(
            record_review(&fx.root, &config, ID, bad, None),
            Err(Error::InvalidReviewInput { .. })
        ));
    }
    assert!(!fx.root.join(".git/kalibr").exists());
}
