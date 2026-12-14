//! Real-Git scenarios for `finish`: one test per boundary (merge on a feature branch, on the
//! base, with the base in a linked worktree; pr mode; dry run; every refusal; the gate, review
//! and commit-hook boundaries; a base that moves mid-run). Pure decisions (header validation,
//! trailer detection, hint text, JSON names) live in `crates/core/src/finish/tests.rs`.

use std::fs;
use std::path::{Path, PathBuf};

use kalibr_core::config::{FinishMode, GateConfig, ProjectConfig};
use kalibr_core::error::Error;
use kalibr_core::finish::{
    FailureReason, FinishReport, FinishRequest, FinishStep, Integration, MergeIntegration,
    MergeMethod, PrIntegration, StepStatus, finish,
};
use kalibr_core::gate::{DEFAULT_TAIL_BYTES, GateOutput};
use kalibr_core::review::{ReviewInput, ReviewStatus, ReviewVerdict, record_review};
use kalibr_core::work_item::{Board, delivered_ids};

mod common;

use common::{TempDir, TempRepo, git_command};

const ID: &str = "FEAT-1";
const MESSAGE: &str = "feat(core): deliver the feature";
const ITEM: &str = "docs/work-items/FEAT-1.md";

fn config_toml(mode: &str, gate: &str, required_on: &str) -> String {
    format!(
        "work_items_dir = \"docs/work-items\"\ntrailer = \"Work-Item\"\nbase_branch = \"main\"\n\
         finish_mode = \"{mode}\"\n\n[gate]\ncommand = \"{gate}\"\n\n\
         [review]\ncross_family = true\nrequired_on = [{required_on}]\n"
    )
}

/// `main` with the config, the open item `FEAT-1`, `crates/core/a.rs` and `docs/x.md`.
fn base_repo(config: &str) -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config(config);
    repo.write_item(ID, "", "Body\n");
    repo.write("crates/core/a.rs", "line 1\n");
    repo.write("docs/x.md", "doc\n");
    repo.write(".gitignore", ".env\n");
    repo.commit_all("chore: base");
    repo
}

/// `base_repo` on branch `feature`, one commit ahead; `main` is checked out nowhere.
fn feature_repo(config: &str) -> TempRepo {
    let repo = base_repo(config);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("docs/f.md", "feature\n");
    repo.commit_all("feat(core): work on the feature");
    repo
}

/// `base_repo` (on `main`, in the repository root) plus a linked worktree on `feature`, one
/// commit ahead. Returns the repository and the feature worktree.
fn linked_repo(gate: &str) -> (TempRepo, PathBuf) {
    let repo = base_repo(&config_toml("merge", gate, ""));
    let wt = repo.base().join("feature-wt");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feature",
        &wt.to_string_lossy(),
    ]);
    assert!(fs::write(wt.join("docs/f.md"), "feature\n").is_ok());
    repo.commit_all_in(&wt, "feat(core): work on the feature");
    (repo, wt)
}

fn load_config(root: &Path) -> ProjectConfig {
    match ProjectConfig::load(root) {
        Ok(config) => config,
        Err(err) => panic!("config: {err}"),
    }
}

fn run_with(
    root: &Path,
    config: &ProjectConfig,
    id: &str,
    message: &str,
    dry: bool,
) -> FinishReport {
    let request = FinishRequest {
        work_item_id: id,
        message,
        dry_run: dry,
    };
    let output = GateOutput::Capture {
        tail_bytes: DEFAULT_TAIL_BYTES,
    };
    match finish(root, config, &request, output) {
        Ok(report) => report,
        Err(err) => panic!("finish returned an error: {err}"),
    }
}

fn run_in(root: &Path, dry: bool) -> FinishReport {
    run_with(root, &load_config(root), ID, MESSAGE, dry)
}

/// `config` with the gate replaced in memory (the file in the repository stays untouched).
fn with_gate(config: &ProjectConfig, command: &str) -> ProjectConfig {
    ProjectConfig {
        gate: Some(GateConfig {
            command: command.to_string(),
        }),
        ..config.clone()
    }
}

fn statuses(report: &FinishReport) -> Vec<StepStatus> {
    report.steps.iter().map(|s| s.status).collect()
}

/// What a refused finish must leave alone: every ref, HEAD, the index and the working tree.
fn state(repo: &TempRepo, dir: &Path) -> String {
    let refs = repo.git_in(dir, &["for-each-ref", "--format=%(refname) %(objectname)"]);
    let status = repo.git_in(dir, &["status", "--porcelain=v2", "--branch", "-uall"]);
    format!("{refs}\n{status}")
}

/// The base worktree: its branch, tip and local changes.
fn base_state(repo: &TempRepo) -> String {
    repo.git(&["status", "--porcelain=v2", "--branch", "-uall"])
}

fn assert_failed(report: &FinishReport, step: FinishStep, reason: FailureReason) {
    assert!(!report.success, "{report:?}");
    assert_eq!(report.failed_step, Some(step), "{report:?}");
    assert_eq!(report.reason, Some(reason), "{report:?}");
    let hint = report.recovery_hint.as_deref().unwrap_or_default();
    assert!(!hint.is_empty(), "{report:?}");
    // Steps before the failed one are done (planned in a dry run), later ones `not_run`.
    let index = FinishStep::ALL
        .iter()
        .position(|s| *s == step)
        .unwrap_or_default();
    let expected: Vec<StepStatus> = FinishStep::ALL
        .iter()
        .enumerate()
        .map(|(i, s)| match i.cmp(&index) {
            std::cmp::Ordering::Less if report.dry_run && !s.runs_in_dry_run() => {
                StepStatus::Planned
            }
            std::cmp::Ordering::Less => StepStatus::Done,
            std::cmp::Ordering::Equal => StepStatus::Failed,
            std::cmp::Ordering::Greater => StepStatus::NotRun,
        })
        .collect();
    assert_eq!(statuses(report), expected, "{report:?}");
}

/// A refusal in `PreFlight`: nothing ran, nothing changed.
fn assert_refused(repo: &TempRepo, report: &FinishReport, reason: FailureReason) {
    assert_failed(report, FinishStep::PreFlight, reason);
    assert!(
        report.gate.is_none() && report.commit.is_none(),
        "{report:?}"
    );
    assert!(repo.root().join(ITEM).exists());
}

/// The finish commit has one parent, only the item removed, the header unchanged and the
/// trailer exactly `[ID]`.
fn assert_finish_commit(repo: &TempRepo, dir: &Path, commit: &str, parent: &str) {
    let shown = repo.git_in(
        dir,
        &[
            "log",
            "-1",
            "--format=%P%n%s%n%(trailers:key=Work-Item,valueonly)",
            commit,
        ],
    );
    assert_eq!(shown, format!("{parent}\n{MESSAGE}\n{ID}"));
    let diff = repo.git_in(dir, &["diff-tree", "-r", "--name-status", parent, commit]);
    assert_eq!(diff, format!("D\t{ITEM}"));
}

fn assert_delivered(root: &Path) {
    let delivered = delivered_ids(root, "Work-Item");
    assert!(delivered.is_ok_and(|ids| ids.contains(ID)));
    let open = Board::load(root, &load_config(root)).map(|b| b.items);
    assert!(open.is_ok_and(|items| items.iter().all(|i| i.meta.id != ID)));
}

fn approve(repo: &TempRepo, impl_model: &str, reviewer_model: &str) -> ReviewStatus {
    let input = ReviewInput {
        impl_model: impl_model.to_string(),
        reviewer_model: reviewer_model.to_string(),
        verdict: ReviewVerdict::Accept,
        rounds: 1,
        summary: String::new(),
    };
    match record_review(repo.root(), &load_config(repo.root()), ID, input, None) {
        Ok(report) => report.status,
        Err(err) => panic!("record: {err}"),
    }
}

fn bare_remote() -> TempDir {
    let dir = TempDir::new("core-finish-remote");
    let init = git_command()
        .args(["init", "-q", "--bare", "-b", "main", "--template="])
        .arg(dir.path())
        .output();
    assert!(
        init.is_ok_and(|o| o.status.success()),
        "git init --bare failed"
    );
    dir
}

fn remote_ref(remote: &TempDir, name: &str) -> String {
    let out = git_command()
        .arg("--git-dir")
        .arg(remote.path())
        .args(["rev-parse", name])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        other => panic!("rev-parse {name} in the remote failed: {other:?}"),
    }
}

#[cfg(unix)]
fn install_hook(repo: &TempRepo, name: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = repo.hooks_dir().join(name);
    assert!(fs::write(&path, format!("#!/bin/sh\n{script}\n")).is_ok());
    assert!(fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).is_ok());
}

// ----- merge mode -----------------------------------------------------------------------

#[test]
fn merge_from_a_feature_branch_moves_the_base_with_update_ref() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let (main_before, tip) = (
        repo.git(&["rev-parse", "main"]),
        repo.git(&["rev-parse", "HEAD"]),
    );
    let message = format!("{MESSAGE}\n\nWhy this matters.");

    let report = run_with(root, &load_config(root), ID, &message, false);

    assert!(report.success, "{report:?}");
    assert_eq!(statuses(&report), [StepStatus::Done; 5]);
    let Some(commit) = report.commit.clone() else {
        panic!("no commit in {report:?}");
    };
    assert_eq!(
        report.integration,
        Some(Integration::Merge(MergeIntegration {
            base: "main".to_string(),
            branch: "feature".to_string(),
            commit: commit.clone(),
            method: MergeMethod::UpdateRef,
            previous_base: Some(main_before),
        }))
    );
    assert_eq!(repo.git(&["rev-parse", "main"]), commit);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), commit);
    assert_finish_commit(&repo, root, &commit, &tip);
    assert_eq!(
        repo.git(&["log", "-1", "--format=%b", "--no-notes"])
            .lines()
            .next(),
        Some("Why this matters.")
    );
    assert!(!root.join(ITEM).exists());
    assert!(repo.git(&["status", "--porcelain"]).is_empty());
    assert_delivered(root);
}

#[test]
fn merge_on_the_base_branch_is_already_integrated_by_the_commit() {
    let repo = base_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let before = repo.git(&["rev-parse", "HEAD"]);

    let report = run_in(root, false);

    assert!(report.success, "{report:?}");
    let Some(Integration::Merge(merge)) = report.integration.clone() else {
        panic!("no merge payload in {report:?}");
    };
    assert_eq!(merge.method, MergeMethod::CurrentBranch);
    assert_eq!(merge.previous_base.as_deref(), Some(before.as_str()));
    assert_eq!(repo.git(&["rev-parse", "main"]), merge.commit);
    assert_finish_commit(&repo, root, &merge.commit, &before);
    assert_delivered(root);
}

#[test]
fn merge_fast_forwards_the_base_checked_out_in_another_worktree() {
    let (repo, wt) = linked_repo("exit 0");
    let tip = repo.git_in(&wt, &["rev-parse", "HEAD"]);

    let report = run_in(&wt, false);

    assert!(report.success, "{report:?}");
    let Some(Integration::Merge(merge)) = report.integration.clone() else {
        panic!("no merge payload in {report:?}");
    };
    assert_eq!(merge.method, MergeMethod::WorktreeSync);
    assert_finish_commit(&repo, &wt, &merge.commit, &tip);
    // The base worktree itself moved: HEAD, index and files (the item is gone), still clean.
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), merge.commit);
    assert!(!repo.root().join(ITEM).exists());
    assert!(repo.root().join("docs/f.md").exists());
    assert!(repo.git(&["status", "--porcelain"]).is_empty());
    assert_delivered(repo.root());
}

#[test]
fn a_dirty_base_worktree_is_not_touched_and_the_commit_stays_on_the_branch() {
    let (repo, wt) = linked_repo("exit 0");
    let tip = repo.git_in(&wt, &["rev-parse", "HEAD"]);
    repo.write("docs/x.md", "edited, not committed\n");
    let main_state = base_state(&repo);

    let report = run_in(&wt, false);

    assert_failed(
        &report,
        FinishStep::Integrate,
        FailureReason::IntegrateTargetDirty,
    );
    assert_eq!(
        base_state(&repo),
        main_state,
        "the base worktree is untouched"
    );
    assert_eq!(report.integration, None);
    // Nothing is rolled back: the delivery commit is on the feature branch, and the hint
    // names the exact commands to finish by hand or to undo it.
    let commit = report.commit.clone().unwrap_or_default();
    assert_eq!(repo.git_in(&wt, &["rev-parse", "HEAD"]), commit);
    let hint = report.recovery_hint.unwrap_or_default();
    assert!(
        hint.contains(&format!("--no-overwrite-ignore {commit}")),
        "{hint}"
    );
    assert!(hint.contains(&format!("git reset --keep {tip}")), "{hint}");
}

#[test]
fn an_ignored_file_in_the_base_worktree_is_never_overwritten() {
    let (repo, wt) = linked_repo("exit 0");
    // The feature branch force-adds a `.env` that the base worktree has as an ignored file.
    assert!(fs::write(wt.join(".env"), "from the feature\n").is_ok());
    repo.git_in(&wt, &["add", "-f", ".env"]);
    repo.commit_all_in(&wt, "feat(core): add .env");
    repo.write(".env", "local secret\n");
    let main_before = repo.git(&["rev-parse", "main"]);

    let report = run_in(&wt, false);

    assert_failed(&report, FinishStep::Integrate, FailureReason::GitError);
    assert!(report.message.contains(".env"), "{}", report.message);
    assert_eq!(
        fs::read_to_string(repo.root().join(".env")).unwrap_or_default(),
        "local secret\n"
    );
    assert_eq!(repo.git(&["rev-parse", "main"]), main_before);
    let commit = report.commit.clone().unwrap_or_default();
    assert_eq!(repo.git_in(&wt, &["rev-parse", "HEAD"]), commit);
    let hint = report.recovery_hint.unwrap_or_default();
    assert!(hint.contains("--no-overwrite-ignore"), "{hint}");
}

/// A gate that moves the base after `PreFlight` pinned it: the guarded update must refuse,
/// the commit stays where it is and the moved base is never overwritten.
#[cfg(unix)]
fn assert_ref_moved(repo: &TempRepo, dir: &Path, gate: &str) {
    let config = with_gate(&load_config(dir), gate);

    let report = run_with(dir, &config, ID, MESSAGE, false);

    assert_failed(&report, FinishStep::Integrate, FailureReason::RefMoved);
    let commit = report.commit.clone().unwrap_or_default();
    assert_eq!(repo.git_in(dir, &["rev-parse", "HEAD"]), commit);
    assert_ne!(
        repo.git(&["rev-parse", "main"]),
        commit,
        "the moved base is theirs"
    );
    assert!(
        report
            .recovery_hint
            .unwrap_or_default()
            .contains("git reset --keep")
    );
}

#[cfg(unix)]
#[test]
fn a_base_that_moves_during_the_run_is_ref_moved_for_update_ref() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let moved =
        "git update-ref refs/heads/main \"$(git commit-tree -p main -m moved main^{tree})\"";
    assert_ref_moved(&repo, repo.root(), moved);
}

#[cfg(unix)]
#[test]
fn a_base_that_moves_during_the_run_is_ref_moved_for_a_fast_forward() {
    let (repo, wt) = linked_repo("exit 0");
    let root = repo.root().to_string_lossy().into_owned();
    assert_ref_moved(
        &repo,
        &wt,
        &format!("git -C '{root}' commit -q --allow-empty -m moved"),
    );
    assert!(
        repo.git(&["status", "--porcelain"]).is_empty(),
        "their worktree stays clean"
    );
}

#[cfg(unix)]
#[test]
fn a_compatible_fast_forward_of_the_base_during_the_run_is_ref_moved() {
    // The gate fast-forwards `main` to the feature tip: `merge --ff-only` alone would succeed.
    let (repo, wt) = linked_repo("exit 0");
    let root = repo.root().to_string_lossy().into_owned();
    assert_ref_moved(
        &repo,
        &wt,
        &format!("git -C '{root}' merge -q --ff-only feature"),
    );
}

// ----- pr mode --------------------------------------------------------------------------

/// `feature` ahead of `main` in `pr` mode, with a bare `origin`.
fn pr_repo() -> (TempDir, TempRepo) {
    let remote = bare_remote();
    let repo = feature_repo(&config_toml("pr", "exit 0", ""));
    repo.git(&["remote", "add", "origin", &remote.path().to_string_lossy()]);
    (remote, repo)
}

#[test]
fn pr_mode_pushes_the_commit_and_leaves_the_local_base_alone() {
    let (remote, repo) = pr_repo();
    let (main_before, tip) = (
        repo.git(&["rev-parse", "main"]),
        repo.git(&["rev-parse", "HEAD"]),
    );

    let report = run_in(repo.root(), false);

    assert!(report.success, "{report:?}");
    assert_eq!(report.mode, FinishMode::Pr);
    let commit = report.commit.clone().unwrap_or_default();
    assert_eq!(
        report.integration,
        Some(Integration::Pr(PrIntegration {
            remote: "origin".to_string(),
            branch: "feature".to_string(),
            base: "main".to_string(),
            commit: commit.clone(),
        }))
    );
    assert_finish_commit(&repo, repo.root(), &commit, &tip);
    assert_eq!(remote_ref(&remote, "refs/heads/feature"), commit);
    assert_eq!(repo.git(&["rev-parse", "main"]), main_before);
}

#[test]
fn a_rejected_push_keeps_the_commit_and_the_hint_recovers_a_clean_tree() {
    let (remote, repo) = pr_repo();
    let root = repo.root();
    let tip = repo.git(&["rev-parse", "HEAD"]);
    // The remote's `feature` diverged: the push is refused.
    let theirs = repo.git(&[
        "commit-tree",
        "-p",
        "main",
        "-m",
        "chore: theirs",
        "main^{tree}",
    ]);
    repo.git(&[
        "push",
        "-q",
        "origin",
        &format!("{theirs}:refs/heads/feature"),
    ]);

    let report = run_in(root, false);

    assert_failed(&report, FinishStep::Integrate, FailureReason::PushRejected);
    assert_eq!(report.integration, None);
    assert!(report.message.contains("rejected"), "{}", report.message);
    assert_eq!(remote_ref(&remote, "refs/heads/feature"), theirs);
    let commit = report.commit.clone().unwrap_or_default();
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), commit);
    let hint = report.recovery_hint.unwrap_or_default();
    assert!(
        hint.contains(&format!("git push origin {commit}:refs/heads/feature")),
        "{hint}"
    );
    assert!(!hint.contains("--force"), "{hint}");
    // The undo command in the hint restores the branch, the item file and a clean tree.
    assert!(hint.contains(&format!("git reset --keep {tip}")), "{hint}");
    repo.git(&["reset", "--keep", &tip]);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), tip);
    assert!(root.join(ITEM).exists());
    assert!(repo.git(&["status", "--porcelain"]).is_empty());
}

#[test]
fn pr_mode_refuses_the_base_branch_and_a_missing_remote_before_anything_runs() {
    let repo = base_repo(&config_toml("pr", "exit 0", ""));
    let root = repo.root();

    let on_base = run_in(root, false);
    assert_refused(&repo, &on_base, FailureReason::OnBaseBranch);

    repo.git(&["checkout", "-q", "-b", "feature"]);
    let no_remote = run_in(root, false);
    assert_refused(&repo, &no_remote, FailureReason::RemoteUnavailable);
}

// ----- dry run --------------------------------------------------------------------------

#[test]
fn a_dry_run_runs_only_preflight_and_the_review_and_changes_nothing() {
    // The gate would fail: a dry run must not execute it.
    let repo = feature_repo(&config_toml("merge", "exit 1", ""));
    let before = state(&repo, repo.root());
    let reflog = repo.git(&["reflog", "show", "--all"]);

    let report = run_in(repo.root(), true);

    assert!(report.success && report.dry_run, "{report:?}");
    assert_eq!(
        statuses(&report),
        [
            StepStatus::Done,
            StepStatus::Planned,
            StepStatus::Done,
            StepStatus::Planned,
            StepStatus::Planned
        ]
    );
    assert_eq!(
        (report.gate.is_none(), report.commit.is_none()),
        (true, true)
    );
    assert_eq!(report.review_status, Some(ReviewStatus::NotRequired));
    assert_eq!(state(&repo, repo.root()), before);
    assert_eq!(repo.git(&["reflog", "show", "--all"]), reflog);
    assert!(repo.root().join(ITEM).exists());
}

// ----- PreFlight refusals ---------------------------------------------------------------

#[test]
fn message_gate_item_and_trailer_refusals_run_nothing() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let config = load_config(root);
    let before = state(&repo, root);

    let cases = [
        (
            run_with(root, &config, ID, "not conventional", false),
            FailureReason::InvalidMessage,
        ),
        (
            run_with(
                root,
                &config,
                ID,
                "feat(core): x\n\nwork-item : OTHER",
                false,
            ),
            FailureReason::TrailerInMessage,
        ),
        (
            run_with(
                root,
                &ProjectConfig {
                    gate: None,
                    ..config.clone()
                },
                ID,
                MESSAGE,
                false,
            ),
            FailureReason::GateNotConfigured,
        ),
        (
            run_with(root, &config, "NOPE-9", MESSAGE, false),
            FailureReason::WorkItemUnavailable,
        ),
    ];
    for (report, reason) in cases {
        assert_refused(&repo, &report, reason);
    }
    assert_eq!(state(&repo, root), before);
}

#[test]
fn head_and_base_refusals_run_nothing() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let config = load_config(root);
    let tip = repo.git(&["rev-parse", "HEAD"]);
    // A tag, not a branch: it cannot stand in for the base.
    repo.git(&["tag", "v1", "main"]);
    let tag_base = ProjectConfig {
        base_branch: "v1".to_string(),
        ..config.clone()
    };
    let report = run_with(root, &tag_base, ID, MESSAGE, false);
    assert_refused(&repo, &report, FailureReason::BaseNotLocalBranch);

    repo.git(&["checkout", "-q", "--detach"]);
    let report = run_with(root, &config, ID, MESSAGE, false);
    assert_refused(&repo, &report, FailureReason::HeadUnavailable);
    repo.git(&["checkout", "-q", "feature"]);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), tip);
}

#[test]
fn a_dirty_tree_an_operation_in_progress_and_a_stale_branch_are_refused() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let git_dir = root.join(".git");
    let tip = repo.git(&["rev-parse", "HEAD"]);

    repo.write("docs/untracked.md", "x\n");
    assert_refused(&repo, &run_in(root, false), FailureReason::DirtyWorkingTree);
    repo.git(&["add", "docs/untracked.md"]);
    assert_refused(&repo, &run_in(root, false), FailureReason::DirtyWorkingTree);
    repo.git(&["reset", "-q", "--hard"]);
    assert!(
        fs::remove_file(root.join("docs/untracked.md")).is_ok()
            || !root.join("docs/untracked.md").exists()
    );

    // A Git operation in progress is reported even though the tree is clean.
    assert!(fs::write(git_dir.join("MERGE_HEAD"), format!("{tip}\n")).is_ok());
    assert_refused(
        &repo,
        &run_in(root, false),
        FailureReason::OperationInProgress,
    );
    assert!(fs::remove_file(git_dir.join("MERGE_HEAD")).is_ok());
    assert!(fs::create_dir(git_dir.join("rebase-merge")).is_ok());
    assert_refused(
        &repo,
        &run_in(root, false),
        FailureReason::OperationInProgress,
    );
    assert!(fs::remove_dir(git_dir.join("rebase-merge")).is_ok());

    // The base moved ahead: finish never rebases for you.
    repo.git(&[
        "update-ref",
        "refs/heads/main",
        &repo.git(&[
            "commit-tree",
            "-p",
            "main",
            "-m",
            "chore: ahead",
            "main^{tree}",
        ]),
    ]);
    let report = run_in(root, false);
    assert_refused(&repo, &report, FailureReason::BehindBase);
    assert!(report.message.contains("main"), "{}", report.message);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), tip);
}

// ----- Gate -----------------------------------------------------------------------------

#[test]
fn a_failing_gate_stops_before_the_review_and_the_commit() {
    let repo = feature_repo(&config_toml("merge", "exit 3", "\"crates/core/**\""));
    let before = state(&repo, repo.root());

    let report = run_in(repo.root(), false);

    assert_failed(&report, FinishStep::Gate, FailureReason::GateFailed);
    assert!(report.message.contains("exit 3"), "{}", report.message);
    assert_eq!(
        report.gate.as_ref().map(|g| (g.passed, g.exit_code)),
        Some((false, Some(3)))
    );
    assert_eq!(report.review_status, None, "the review runs after the gate");
    assert_eq!(state(&repo, repo.root()), before);
}

#[test]
fn a_gate_that_changes_the_repository_is_named_even_when_it_fails() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let config = load_config(root);

    // A passing gate that leaves a file behind.
    let report = run_with(
        root,
        &with_gate(&config, "echo x > junk.txt"),
        ID,
        MESSAGE,
        false,
    );
    assert_failed(&report, FinishStep::Gate, FailureReason::GateSideEffects);
    assert!(report.message.contains("junk.txt"), "{}", report.message);
    assert!(report.commit.is_none() && report.gate.as_ref().is_some_and(|g| g.passed));
    assert!(fs::remove_file(root.join("junk.txt")).is_ok());

    // A failing gate that does too: the failure wins, the side effect is still reported.
    let report = run_with(
        root,
        &with_gate(&config, "echo x > junk.txt && exit 1"),
        ID,
        MESSAGE,
        false,
    );
    assert_failed(&report, FinishStep::Gate, FailureReason::GateFailed);
    assert!(
        report.message.contains("also changed") && report.message.contains("junk.txt"),
        "{}",
        report.message
    );
    assert!(fs::remove_file(root.join("junk.txt")).is_ok());

    // A gate that commits leaves a clean tree but moves HEAD.
    let report = run_with(
        root,
        &with_gate(&config, "git commit -q --allow-empty -m sneaky"),
        ID,
        MESSAGE,
        false,
    );
    assert_failed(&report, FinishStep::Gate, FailureReason::GateSideEffects);
    assert!(report.message.contains("HEAD moved"), "{}", report.message);
}

// ----- ReviewCheck ----------------------------------------------------------------------

/// `feature` changes a path the review policy covers.
fn review_repo() -> TempRepo {
    let repo = base_repo(&config_toml("merge", "exit 0", "\"crates/core/**\""));
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("crates/core/a.rs", "changed\n");
    repo.commit_all("feat(core): touch the contract");
    repo
}

/// A dry run refuses with `status`, and never ran the gate.
fn assert_review_refused(repo: &TempRepo, status: ReviewStatus) {
    let report = run_in(repo.root(), true);
    assert_failed(
        &report,
        FinishStep::ReviewCheck,
        FailureReason::ReviewNotSatisfied,
    );
    assert_eq!(report.review_status, Some(status));
    assert!(report.gate.is_none() && report.steps[1].status == StepStatus::Planned);
}

#[test]
fn a_missing_review_is_found_after_the_gate_and_an_approved_one_delivers() {
    let repo = review_repo();
    let root = repo.root();

    let report = run_in(root, false);

    assert_failed(
        &report,
        FinishStep::ReviewCheck,
        FailureReason::ReviewNotSatisfied,
    );
    assert_eq!(report.review_status, Some(ReviewStatus::Required));
    assert!(
        report.gate.as_ref().is_some_and(|g| g.passed),
        "the review runs after the gate"
    );
    assert!(
        report
            .recovery_hint
            .unwrap_or_default()
            .contains("kalibr review record")
    );
    assert!(root.join(ITEM).exists());

    assert_eq!(
        approve(&repo, "claude-opus", "gpt-5"),
        ReviewStatus::Approved
    );
    let done = run_in(root, false);
    assert!(done.success, "{done:?}");
    assert_eq!(done.review_status, Some(ReviewStatus::Approved));
    assert_delivered(root);
}

#[test]
fn a_same_family_review_is_refused() {
    let repo = review_repo();
    assert_eq!(
        approve(&repo, "claude-opus", "claude-sonnet"),
        ReviewStatus::SameFamilyViolation
    );
    assert_review_refused(&repo, ReviewStatus::SameFamilyViolation);
}

#[test]
fn a_review_of_an_older_tree_is_stale() {
    let repo = review_repo();
    assert_eq!(
        approve(&repo, "claude-opus", "gpt-5"),
        ReviewStatus::Approved
    );
    repo.write("crates/core/a.rs", "changed again\n");
    repo.commit_all("feat(core): one more change");
    assert_review_refused(&repo, ReviewStatus::Stale);
}

// ----- Commit ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_failing_git_commit_restores_the_item_file_and_changes_nothing() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    // `git commit` fails after `git rm` staged the removal: signing with a program that fails.
    repo.git(&["config", "commit.gpgsign", "true"]);
    repo.git(&["config", "gpg.program", "false"]);
    let before = state(&repo, repo.root());

    let report = run_in(repo.root(), false);

    assert_failed(&report, FinishStep::Commit, FailureReason::CommitFailed);
    assert!(
        report.message.contains("git commit failed"),
        "{}",
        report.message
    );
    assert!(report.commit.is_none() && report.integration.is_none());
    assert!(repo.root().join(ITEM).exists());
    assert_eq!(
        state(&repo, repo.root()),
        before,
        "nothing staged, nothing deleted"
    );
}

#[cfg(unix)]
#[test]
fn no_hook_runs_during_the_delivery_commit() {
    // On the base branch the commit *is* the integration, so a hook that rewrites content or
    // the message would reach the base: the gate is the authority and no hook runs.
    let repo = base_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    // Idempotent, so a regression that lets a hook run fails the test instead of looping.
    let stage =
        "grep -q unreviewed docs/x.md || { echo unreviewed >> docs/x.md; git add docs/x.md; }";
    install_hook(&repo, "pre-commit", stage);
    install_hook(&repo, "post-index-change", stage);
    install_hook(
        &repo,
        "commit-msg",
        "grep -v '^Work-Item:' \"$1\" > \"$1.tmp\"\nmv \"$1.tmp\" \"$1\"",
    );
    install_hook(
        &repo,
        "post-commit",
        "echo changed > docs/x.md\ngit add docs/x.md\ngit diff --cached --quiet || git commit -q --amend --no-edit",
    );
    let before = repo.git(&["rev-parse", "HEAD"]);

    let report = run_in(root, false);

    assert!(report.success, "{report:?}");
    let commit = report.commit.clone().unwrap_or_default();
    assert_eq!(repo.git(&["rev-parse", "main"]), commit);
    assert_finish_commit(&repo, root, &commit, &before);
    assert_eq!(repo.git(&["show", "HEAD:docs/x.md"]), "doc");
    assert_eq!(
        fs::read_to_string(root.join("docs/x.md")).unwrap_or_default(),
        "doc\n"
    );
}

// ----- errors before the state machine ---------------------------------------------------

#[test]
fn errors_are_reserved_for_what_prevents_the_state_machine_from_starting() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let request = FinishRequest {
        work_item_id: ID,
        message: MESSAGE,
        dry_run: true,
    };
    let output = || GateOutput::Capture {
        tail_bytes: DEFAULT_TAIL_BYTES,
    };

    let bad_trailer = ProjectConfig {
        trailer: "Work Item".to_string(),
        ..load_config(root)
    };
    let err = finish(root, &bad_trailer, &request, output());
    assert!(matches!(err, Err(Error::InvalidConfig { .. })), "{err:?}");

    // Not the top level of the worktree.
    let err = finish(&root.join("docs"), &load_config(root), &request, output());
    assert!(matches!(err, Err(Error::Git { .. })), "{err:?}");
}
