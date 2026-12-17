//! Real-Git scenarios for `finish`: one test per boundary (merge on a feature branch with an
//! uncommitted implementation, on the base, with the base in a linked worktree; pr mode; dry
//! run; every refusal; the gate, review and commit boundaries; a base that moves mid-run). Pure decisions (header validation,
//! trailer detection, hint text, JSON names) live in `crates/core/src/finish/tests.rs`.

use std::fs;
use std::path::{Path, PathBuf};

use kalibr_core::config::{FinishMode, GateConfig, GateRunBy, ProjectConfig};
use kalibr_core::error::Error;
use kalibr_core::finish::{
    FailureReason, FinishReport, FinishRequest, FinishStep, Integration, MergeIntegration,
    MergeMethod, PrIntegration, StepStatus, finish,
};
use kalibr_core::gate::{DEFAULT_TAIL_BYTES, GateOutput};
use kalibr_core::metrics::{compute_retro, compute_stats};
use kalibr_core::review::{ReviewInput, ReviewIssue, ReviewStatus, ReviewVerdict, record_review};
use kalibr_core::work_item::{Board, delivered_ids};

use crate::common::{TempDir, TempRepo, gate_cmd_dump_env, git_command, normalize_newlines};

pub(crate) const ID: &str = "FEAT-1";
pub(crate) const MESSAGE: &str = "feat(core): deliver the feature";
pub(crate) const ITEM: &str = "docs/work-items/FEAT-1.md";

pub(crate) fn config_toml(mode: &str, gate: &str, required_on: &str) -> String {
    format!(
        "work_items_dir = \"docs/work-items\"\ntrailer = \"Work-Item\"\nbase_branch = \"main\"\n\
         finish_mode = \"{mode}\"\n\n[gate]\ncommand = \"{gate}\"\n\n\
         [review]\ncross_family = true\nrequired_on = [{required_on}]\n"
    )
}

/// `main` with the config, the open item `FEAT-1`, `crates/core/a.rs` and `docs/x.md`.
pub(crate) fn base_repo(config: &str) -> TempRepo {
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

/// `base_repo` (on `main`, in the repository root) plus a linked worktree on a new branch at
/// the same commit. Returns the repository and the worktree.
pub(crate) fn lot_repo(config: &str, branch: &str) -> (TempRepo, PathBuf) {
    let repo = base_repo(config);
    let wt = add_lot(&repo, branch);
    (repo, wt)
}

pub(crate) fn add_lot(repo: &TempRepo, branch: &str) -> PathBuf {
    let wt = repo.base().join(format!("{branch}-wt"));
    repo.git(&["worktree", "add", "-q", "-b", branch, &wt.to_string_lossy()]);
    wt
}

/// `lot_repo` with the branch `feature` one commit ahead; `main` is checked out in the root.
fn linked_repo(gate: &str) -> (TempRepo, PathBuf) {
    let (repo, wt) = lot_repo(&config_toml("merge", gate, ""), "feature");
    assert!(fs::write(wt.join("docs/f.md"), "feature\n").is_ok());
    repo.commit_all_in(&wt, "feat(core): work on the feature");
    (repo, wt)
}

pub(crate) fn load_config(root: &Path) -> ProjectConfig {
    match ProjectConfig::load(root) {
        Ok(config) => config,
        Err(err) => panic!("config: {err}"),
    }
}

pub(crate) fn run_with(
    root: &Path,
    config: &ProjectConfig,
    id: &str,
    message: &str,
    dry: bool,
) -> FinishReport {
    run_attributed(root, config, id, message, dry, None, None)
}

fn run_attributed(
    root: &Path,
    config: &ProjectConfig,
    id: &str,
    message: &str,
    dry: bool,
    impl_model: Option<&str>,
    impl_thinking: Option<&str>,
) -> FinishReport {
    let request = FinishRequest {
        work_item_id: id,
        message,
        dry_run: dry,
        impl_model,
        impl_thinking,
        waive_review: None,
    };
    let output = GateOutput::Capture {
        tail_bytes: DEFAULT_TAIL_BYTES,
    };
    match finish(root, config, &request, output) {
        Ok(report) => report,
        Err(err) => panic!("finish returned an error: {err}"),
    }
}

pub(crate) fn run_in(root: &Path, dry: bool) -> FinishReport {
    run_with(root, &load_config(root), ID, MESSAGE, dry)
}

/// `config` with the gate replaced in memory (the file in the repository stays untouched).
fn with_gate(config: &ProjectConfig, command: &str) -> ProjectConfig {
    ProjectConfig {
        gate: Some(GateConfig {
            command: command.to_string(),
            run_by: GateRunBy::default(),
        }),
        ..config.clone()
    }
}

fn statuses(report: &FinishReport) -> Vec<StepStatus> {
    report.steps.iter().map(|s| s.status).collect()
}

/// What a refused finish must leave alone: every ref, HEAD, the stash, the index and the
/// working tree. The index is its raw bytes, read before any Git command that could refresh it
/// (none runs here afterwards either); the working tree is every file read raw, untracked and
/// ignored ones included, with its type and mode; `.git` is the one thing left out.
pub(crate) fn state(repo: &TempRepo, dir: &Path) -> String {
    let index = repo.git_in(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    );
    let index = digest(&fs::read(&index).unwrap_or_else(|e| panic!("index {index}: {e}")));
    let mut tree = Vec::new();
    walk(dir, Path::new(""), &mut tree);
    tree.sort();
    let refs = repo.git_in(dir, &["for-each-ref", "--format=%(refname) %(objectname)"]);
    let head = repo.git_in(dir, &["rev-parse", "HEAD"]);
    let stash = repo.git_in(dir, &["stash", "list"]);
    format!(
        "{refs}\nHEAD {head}\nstash [{stash}]\nindex {index}\n{}",
        tree.join("\n")
    )
}

fn digest(bytes: &[u8]) -> String {
    use std::hash::{DefaultHasher, Hasher};
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    format!("{} bytes #{:016x}", bytes.len(), hasher.finish())
}

/// A read error is a failure of the helper, never a missing or empty file.
fn walk(root: &Path, rel: &Path, out: &mut Vec<String>) {
    let dir = root.join(rel);
    let entries = fs::read_dir(&dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("entry of {}: {e}", dir.display()));
        let rel = rel.join(entry.file_name());
        if rel == Path::new(".git") {
            continue;
        }
        let full = root.join(&rel);
        let meta =
            fs::symlink_metadata(&full).unwrap_or_else(|e| panic!("lstat {}: {e}", full.display()));
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o7777
        };
        #[cfg(not(unix))]
        let mode = 0;
        let kind = if meta.is_dir() {
            walk(root, &rel, out);
            "dir".to_string()
        } else if meta.is_symlink() {
            let target =
                fs::read_link(&full).unwrap_or_else(|e| panic!("readlink {}: {e}", full.display()));
            format!("link {}", digest(&os_bytes(&target)))
        } else {
            let bytes = fs::read(&full).unwrap_or_else(|e| panic!("read {}: {e}", full.display()));
            digest(&bytes)
        };
        out.push(format!("{} {mode:o} {kind}", rel.display()));
    }
}

#[cfg(unix)]
fn os_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

/// The base worktree: its branch, tip and local changes.
fn base_state(repo: &TempRepo) -> String {
    repo.git(&["status", "--porcelain=v2", "--branch", "-uall"])
}

pub(crate) fn assert_failed(report: &FinishReport, step: FinishStep, reason: FailureReason) {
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

/// The uncommitted implementation of [`dirty`], as `git diff-tree --name-status` lines of the
/// delivery commit (the item removal included), in Git's path order.
const DIRTY_CHANGES: [&str; 5] = [
    "D\tdocs/f.md",
    "A\tdocs/new.md",
    "A\tdocs/staged.md",
    "D\tdocs/work-items/FEAT-1.md",
    "M\tdocs/x.md",
];
const ITEM_ONLY: [&str; 1] = ["D\tdocs/work-items/FEAT-1.md"];

/// An uncommitted implementation: a modified, a deleted, an untracked and a (consistently)
/// staged file.
fn dirty(repo: &TempRepo, dir: &Path) {
    assert!(fs::write(dir.join("docs/x.md"), "edited\n").is_ok());
    assert!(fs::remove_file(dir.join("docs/f.md")).is_ok());
    assert!(fs::write(dir.join("docs/new.md"), "new\n").is_ok());
    assert!(fs::write(dir.join("docs/staged.md"), "staged\n").is_ok());
    repo.git_in(dir, &["add", "docs/staged.md"]);
}

/// `git reset -q --mixed <old HEAD> && git checkout -- <item>`: the undo of every hint. It
/// must keep the implementation in the working tree, which `git reset --keep` would not.
fn undo_command(tip: &str) -> String {
    format!("git reset -q --mixed {tip} && git --literal-pathspecs checkout -- {ITEM}")
}

fn assert_undo_hint(report: &FinishReport, tip: &str) {
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(hint.contains(&undo_command(tip)), "{hint}");
    assert!(!hint.contains("--keep"), "{hint}");
}

/// The finish commit has one parent, exactly `changes` against it, the header unchanged and
/// the trailer exactly `[ID]`, and `commit_paths` announced those changes.
fn assert_finish_commit(
    repo: &TempRepo,
    dir: &Path,
    report: &FinishReport,
    parent: &str,
    changes: &[&str],
) {
    let commit = report.commit.clone().unwrap_or_default();
    let commit = commit.as_str();
    let paths: Vec<&str> = changes
        .iter()
        .filter_map(|c| c.split('\t').nth(1))
        .collect();
    assert_eq!(report.commit_paths, paths);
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
    assert_eq!(diff, changes.join("\n"));
}

fn assert_delivered(root: &Path) {
    let delivered = delivered_ids(root, "Work-Item");
    assert!(delivered.is_ok_and(|ids| ids.contains(ID)));
    let open = Board::load(root, &load_config(root)).map(|b| b.items);
    assert!(open.is_ok_and(|items| items.iter().all(|i| i.meta.id != ID)));
}

fn approve(repo: &TempRepo, impl_model: &str, reviewer_model: &str) -> ReviewStatus {
    approve_with_issues(
        repo,
        impl_model,
        reviewer_model,
        ReviewVerdict::Accept,
        1,
        &[],
    )
}

fn approve_with(
    repo: &TempRepo,
    impl_model: &str,
    reviewer_model: &str,
    verdict: ReviewVerdict,
    rounds: u32,
) -> ReviewStatus {
    approve_with_issues(repo, impl_model, reviewer_model, verdict, rounds, &[])
}

fn approve_with_issues(
    repo: &TempRepo,
    impl_model: &str,
    reviewer_model: &str,
    verdict: ReviewVerdict,
    rounds: u32,
    issues: &[ReviewIssue],
) -> ReviewStatus {
    approve_full(
        repo,
        impl_model,
        None,
        reviewer_model,
        None,
        verdict,
        rounds,
        issues,
    )
}

#[allow(clippy::too_many_arguments)]
fn approve_full(
    repo: &TempRepo,
    impl_model: &str,
    impl_thinking: Option<&str>,
    reviewer_model: &str,
    reviewer_thinking: Option<&str>,
    verdict: ReviewVerdict,
    rounds: u32,
    issues: &[ReviewIssue],
) -> ReviewStatus {
    let input = ReviewInput {
        impl_model: impl_model.to_string(),
        impl_thinking: impl_thinking.map(str::to_string),
        reviewer_model: reviewer_model.to_string(),
        reviewer_thinking: reviewer_thinking.map(str::to_string),
        verdict,
        rounds,
        summary: String::new(),
        issues: issues.to_vec(),
    };
    record_in(repo.root(), input)
}

/// Record a receipt for the lot in worktree `dir`: accepted, one round, cross-family models.
#[cfg(unix)]
pub(crate) fn approve_in(dir: &Path) -> ReviewStatus {
    let input = ReviewInput {
        impl_model: "claude-opus".to_string(),
        impl_thinking: None,
        reviewer_model: "gpt-5".to_string(),
        reviewer_thinking: None,
        verdict: ReviewVerdict::Accept,
        rounds: 1,
        summary: String::new(),
        issues: Vec::new(),
    };
    record_in(dir, input)
}

fn record_in(dir: &Path, input: ReviewInput) -> ReviewStatus {
    match record_review(dir, &load_config(dir), ID, input, None) {
        Ok(report) => report.status,
        Err(err) => panic!("record: {err}"),
    }
}

fn commit_trailers(repo: &TempRepo, commit: &str) -> String {
    repo.git(&["log", "-1", "--format=%(trailers:unfold)", commit])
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
    dirty(&repo, root);
    let (main_before, tip) = (
        repo.git(&["rev-parse", "main"]),
        repo.git(&["rev-parse", "HEAD"]),
    );
    let message = format!("{MESSAGE}\n\nWhy this matters.");

    let report = run_with(root, &load_config(root), ID, &message, false);

    assert!(report.success, "{report:?}");
    // The feature branch is the one to delete, and Git refuses while it is checked out.
    assert!(
        report.message.contains("git branch -d feature")
            && report.message.contains("Git refuses while it does"),
        "{}",
        report.message
    );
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
    assert_finish_commit(&repo, root, &report, &tip, &DIRTY_CHANGES);
    // No review receipt was recorded: only the delivery trailer is written.
    assert_eq!(commit_trailers(&repo, &commit), format!("Work-Item: {ID}"));
    assert_eq!(
        repo.git(&["log", "-1", "--format=%b", "--no-notes"])
            .lines()
            .next(),
        Some("Why this matters.")
    );
    assert!(!root.join(ITEM).exists());
    assert_eq!(
        fs::read_to_string(root.join("docs/x.md")).unwrap_or_default(),
        "edited\n"
    );
    assert!(repo.git(&["status", "--porcelain"]).is_empty());
    assert_delivered(root);
}

#[test]
#[ignore = "slow"]
fn merge_on_the_base_branch_is_already_integrated_by_the_commit() {
    let repo = base_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let before = repo.git(&["rev-parse", "HEAD"]);

    let report = run_in(root, false);

    assert!(report.success, "{report:?}");
    // The base is the current branch: deleting it is not advice worth giving.
    assert!(
        !report.message.contains("git branch -d") && !report.message.contains("deleted"),
        "{}",
        report.message
    );
    let Some(Integration::Merge(merge)) = report.integration.clone() else {
        panic!("no merge payload in {report:?}");
    };
    assert_eq!(merge.method, MergeMethod::CurrentBranch);
    assert_eq!(merge.previous_base.as_deref(), Some(before.as_str()));
    assert_eq!(repo.git(&["rev-parse", "main"]), merge.commit);
    assert_finish_commit(&repo, root, &report, &before, &ITEM_ONLY);
    assert_delivered(root);
}

#[test]
#[ignore = "slow"]
fn merge_fast_forwards_the_base_checked_out_in_another_worktree() {
    let (repo, wt) = linked_repo("exit 0");
    let tip = repo.git_in(&wt, &["rev-parse", "HEAD"]);

    let report = run_in(&wt, false);

    assert!(report.success, "{report:?}");
    let Some(Integration::Merge(merge)) = report.integration.clone() else {
        panic!("no merge payload in {report:?}");
    };
    assert_eq!(merge.method, MergeMethod::WorktreeSync);
    assert_finish_commit(&repo, &wt, &report, &tip, &ITEM_ONLY);
    // The base worktree itself moved: HEAD, index and files (the item is gone), still clean.
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), merge.commit);
    assert!(!repo.root().join(ITEM).exists());
    assert!(repo.root().join("docs/f.md").exists());
    assert!(repo.git(&["status", "--porcelain"]).is_empty());
    assert_delivered(repo.root());
}

/// A base worktree that is not clean is refused in `PreFlight`: the gate never ran, nothing
/// was committed, nothing was touched, and a dry run reports the same refusal.
#[test]
fn a_dirty_base_worktree_is_refused_in_pre_flight_before_the_gate() {
    let (repo, wt) = linked_repo("touch gate-ran; exit 0");
    let tip = repo.git_in(&wt, &["rev-parse", "HEAD"]);
    repo.write("local-notes.txt", "untracked\n");
    let (main_state, wt_state) = (base_state(&repo), state(&repo, &wt));

    for dry in [false, true] {
        let report = run_in(&wt, dry);

        assert_failed(
            &report,
            FinishStep::PreFlight,
            FailureReason::IntegrateTargetDirty,
        );
        assert!(
            report.message.contains("local-notes.txt"),
            "{}",
            report.message
        );
        let hint = report.recovery_hint.clone().unwrap_or_default();
        assert!(
            hint.contains("local-notes.txt") && hint.contains("nothing was changed"),
            "{hint}"
        );
        assert!(
            report.gate.is_none() && report.commit.is_none(),
            "{report:?}"
        );
        assert!(!wt.join("gate-ran").exists(), "the gate ran");
        assert_eq!(repo.git_in(&wt, &["rev-parse", "HEAD"]), tip);
        assert_eq!(base_state(&repo), main_state);
        assert_eq!(state(&repo, &wt), wt_state);
    }
}

/// The base worktree is clean when `PreFlight` looks and dirty once the gate has run: only
/// `Integrate` can catch that.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_dirty_base_worktree_is_not_touched_and_the_commit_stays_on_the_branch() {
    let (repo, wt) = linked_repo("exit 0");
    let root = repo.root().to_string_lossy().into_owned();
    let config = with_gate(
        &load_config(&wt),
        &format!("printf 'edited, not committed\\n' > '{root}/docs/x.md'"),
    );
    let tip = repo.git_in(&wt, &["rev-parse", "HEAD"]);
    let main_before = repo.git(&["rev-parse", "HEAD"]);

    let report = run_with(&wt, &config, ID, MESSAGE, false);

    assert_failed(
        &report,
        FinishStep::Integrate,
        FailureReason::IntegrateTargetDirty,
    );
    assert_eq!(
        fs::read_to_string(repo.root().join("docs/x.md")).unwrap_or_default(),
        "edited, not committed\n",
        "the base worktree is untouched"
    );
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), main_before);
    assert_eq!(repo.git(&["status", "--porcelain"]), " M docs/x.md");
    assert_eq!(report.integration, None);
    // Nothing is rolled back: the delivery commit is on the feature branch, and the hint
    // names the exact commands to finish by hand or to undo it.
    let commit = report.commit.clone().unwrap_or_default();
    assert_eq!(repo.git_in(&wt, &["rev-parse", "HEAD"]), commit);
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(
        hint.contains(&format!("--no-overwrite-ignore {commit}")),
        "{hint}"
    );
    assert_undo_hint(&report, &tip);
}

#[test]
#[ignore = "slow"]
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
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(hint.contains("--no-overwrite-ignore"), "{hint}");
}

/// A gate that moves the base after `PreFlight` pinned it: the guarded update must refuse,
/// the commit stays where it is and the moved base is never overwritten.
#[cfg(unix)]
fn assert_ref_moved(repo: &TempRepo, dir: &Path, gate: &str) {
    let config = with_gate(&load_config(dir), gate);
    let tip = repo.git_in(dir, &["rev-parse", "HEAD"]);

    let report = run_with(dir, &config, ID, MESSAGE, false);

    assert_failed(&report, FinishStep::Integrate, FailureReason::RefMoved);
    let commit = report.commit.clone().unwrap_or_default();
    assert_eq!(repo.git_in(dir, &["rev-parse", "HEAD"]), commit);
    assert_ne!(
        repo.git(&["rev-parse", "main"]),
        commit,
        "the moved base is theirs"
    );
    assert_undo_hint(&report, &tip);
}

#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_base_that_moves_during_the_run_is_ref_moved_for_update_ref() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let moved =
        "git update-ref refs/heads/main \"$(git commit-tree -p main -m moved main^{tree})\"";
    assert_ref_moved(&repo, repo.root(), moved);
}

#[cfg(unix)]
#[test]
#[ignore = "slow"]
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
#[ignore = "slow"]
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
#[ignore = "slow"]
fn pr_mode_pushes_the_commit_and_leaves_the_local_base_alone() {
    let (remote, repo) = pr_repo();
    dirty(&repo, repo.root());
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
    assert_finish_commit(&repo, repo.root(), &report, &tip, &DIRTY_CHANGES);
    assert_eq!(remote_ref(&remote, "refs/heads/feature"), commit);
    assert_eq!(repo.git(&["rev-parse", "main"]), main_before);
}

#[test]
#[ignore = "slow"]
fn a_rejected_push_keeps_the_commit_and_the_hint_restores_the_uncommitted_work() {
    let (remote, repo) = pr_repo();
    let root = repo.root();
    dirty(&repo, root);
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
    let hint = report.recovery_hint.clone().unwrap_or_default();
    // Once the branch is reconciled the delivery commit is no longer its tip (a rebase
    // replaces it): the hint pushes the branch, not that commit.
    assert!(
        hint.contains("`git push origin refs/heads/feature`"),
        "{hint}"
    );
    assert!(
        !hint.contains(&format!("git push origin {commit}")),
        "{hint}"
    );
    assert!(!hint.contains("--force"), "{hint}");
    // Reconcile as the hint says, then push what it names: the merged tip lands on the remote,
    // which the delivery commit alone (not a fast-forward of their branch) never would.
    repo.git(&["fetch", "-q", "origin"]);
    repo.git(&["merge", "-q", "--no-edit", "origin/feature"]);
    repo.git(&["push", "-q", "origin", "refs/heads/feature"]);
    assert_eq!(
        remote_ref(&remote, "refs/heads/feature"),
        repo.git(&["rev-parse", "HEAD"])
    );
    assert_ne!(repo.git(&["rev-parse", "HEAD"]), commit);
    // The undo command in the hint moves the branch back and restores the item file, and
    // the implementation is still in the working tree (`git reset --keep` would drop it).
    assert_undo_hint(&report, &tip);
    repo.git(&["reset", "-q", "--mixed", &tip]);
    repo.git(&["--literal-pathspecs", "checkout", "--", ITEM]);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), tip);
    assert!(root.join(ITEM).exists());
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        " D docs/f.md\n M docs/x.md\n?? docs/new.md\n?? docs/staged.md"
    );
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
#[ignore = "slow"]
fn a_dry_run_runs_only_preflight_and_the_review_and_changes_nothing() {
    // The gate would fail: a dry run must not execute it.
    let repo = feature_repo(&config_toml("merge", "exit 1", ""));
    dirty(&repo, repo.root());
    let before = state(&repo, repo.root());
    let reflog = repo.git(&["reflog", "show", "--all"]);
    let index = fs::read(repo.root().join(".git/index")).unwrap_or_default();

    let report = run_in(repo.root(), true);
    // Read before any `git status` of the assertions below can refresh it.
    let index_after = fs::read(repo.root().join(".git/index")).ok();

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
    // The exact paths the delivery commit will change are announced.
    let paths: Vec<&str> = DIRTY_CHANGES
        .iter()
        .filter_map(|c| c.split('\t').nth(1))
        .collect();
    assert_eq!(report.commit_paths, paths);
    assert_eq!(state(&repo, repo.root()), before);
    assert_eq!(repo.git(&["reflog", "show", "--all"]), reflog);
    assert!(repo.root().join(ITEM).exists());
    // Not even a stat refresh: the real index file is byte for byte the same.
    assert_eq!(index_after, Some(index));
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
                &config,
                ID,
                "feat(core): x\n\nImpl-Model: claude-opus",
                false,
            ),
            FailureReason::TrailerInMessage,
        ),
        (
            run_with(
                root,
                &config,
                ID,
                "feat(core): x\n\n  reviewer-model : gpt-5",
                false,
            ),
            FailureReason::TrailerInMessage,
        ),
        (
            run_with(
                root,
                &config,
                ID,
                "feat(core): x\n\nREVIEW-ROUNDS: 2",
                false,
            ),
            FailureReason::TrailerInMessage,
        ),
        (
            run_with(
                root,
                &config,
                ID,
                "feat(core): x\n\nReview-Issues: tests",
                false,
            ),
            FailureReason::TrailerInMessage,
        ),
        (
            run_with(
                root,
                &config,
                ID,
                "feat(core): x\n\nImpl-Thinking: high",
                false,
            ),
            FailureReason::TrailerInMessage,
        ),
        (
            run_with(
                root,
                &config,
                ID,
                "feat(core): x\n\n  reviewer-thinking : medium",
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
#[ignore = "slow"]
fn an_operation_in_progress_and_a_stale_branch_are_refused() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let git_dir = root.join(".git");
    let tip = repo.git(&["rev-parse", "HEAD"]);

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
    // The rebase it advises overwrites an ignored file that the base now tracks.
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(
        hint.contains("git rebase") && hint.contains("ignored local file"),
        "{hint}"
    );
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), tip);
}

/// A refusal of an uncommitted tree: exact reason, and refs, index and files untouched.
fn assert_refused_unchanged(repo: &TempRepo, id: &str, reason: FailureReason) -> FinishReport {
    assert_refused_unchanged_in(repo, repo.root(), id, reason)
}

/// As `assert_refused_unchanged`, for the worktree `dir` of `repo`.
pub(crate) fn assert_refused_unchanged_in(
    repo: &TempRepo,
    dir: &Path,
    id: &str,
    reason: FailureReason,
) -> FinishReport {
    let before = state(repo, dir);
    let report = run_with(dir, &load_config(dir), id, MESSAGE, false);
    assert_failed(&report, FinishStep::PreFlight, reason);
    assert!(
        report.gate.is_none() && report.commit.is_none(),
        "{report:?}"
    );
    assert_eq!(state(repo, dir), before);
    // Following a refusal hint literally must never discard uncommitted content.
    let hint = report.recovery_hint.clone().unwrap_or_default();
    for destructive in [
        "git checkout",
        "git reset",
        "git restore",
        "git clean",
        "--hard",
        "git stash",
    ] {
        assert!(!hint.contains(destructive), "{reason:?}: {hint}");
    }
    report
}

#[test]
#[ignore = "slow"]
fn unmerged_index_entries_are_refused() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    repo.git(&["branch", "other", "main"]);
    repo.git(&["checkout", "-q", "other"]);
    repo.write("docs/x.md", "theirs\n");
    repo.commit_all("feat(core): theirs");
    repo.git(&["checkout", "-q", "feature"]);
    repo.write("docs/x.md", "ours\n");
    repo.commit_all("feat(core): ours");
    assert!(!repo.try_git(&["merge", "-q", "other"]).status.success());
    // The conflict stays in the index, but no operation marker is left to be refused first.
    assert!(fs::remove_file(repo.root().join(".git/MERGE_HEAD")).is_ok());

    let report = assert_refused_unchanged(&repo, ID, FailureReason::UnmergedIndex);

    assert!(report.message.contains("docs/x.md"), "{}", report.message);
}

#[test]
#[ignore = "slow"]
fn assume_unchanged_and_skip_worktree_entries_are_refused() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        repo.git(&["update-index", flag, "docs/x.md"]);
        let report = assert_refused_unchanged(&repo, ID, FailureReason::HiddenIndexState);
        assert!(report.message.contains("docs/x.md"), "{}", report.message);
        let undo = flag.replace("--", "--no-");
        repo.git(&["update-index", &undo, "docs/x.md"]);
    }
}

#[test]
#[ignore = "slow"]
fn a_work_item_that_is_untracked_or_differs_from_head_is_refused() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    // Untracked and ignored: the snapshot does not see the file, but there is nothing to
    // delete from `HEAD` (it would pass a dry run and fail at `git rm`).
    repo.write(".gitignore", ".env\ndocs/work-items/FEAT-2.md\n");
    repo.write_item("FEAT-2", "", "Not committed\n");
    let report = assert_refused_unchanged(&repo, "FEAT-2", FailureReason::WorkItemModified);
    assert!(report.message.contains("FEAT-2.md"), "{}", report.message);

    // Edited and staged: it differs from `HEAD` in the index and in the working tree.
    repo.write(".gitignore", ".env\n");
    repo.write_item(ID, "", "Edited body\n");
    repo.git(&["add", ITEM]);
    assert_refused_unchanged(&repo, ID, FailureReason::WorkItemModified);
}

#[test]
#[ignore = "slow"]
fn a_staged_version_that_differs_from_the_working_tree_is_refused() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    repo.write("docs/x.md", "staged\n");
    repo.git(&["add", "docs/x.md"]);
    repo.write("docs/x.md", "worktree\n");
    let report = assert_refused_unchanged(&repo, ID, FailureReason::PartiallyStaged);
    assert!(report.message.contains("docs/x.md"), "{}", report.message);

    // A staged deletion whose file is still there: `git add -A` would stage it again.
    repo.git(&["reset", "-q", "--hard"]);
    repo.git(&["rm", "-q", "--cached", "docs/x.md"]);
    let report = assert_refused_unchanged(&repo, ID, FailureReason::PartiallyStaged);
    assert!(report.message.contains("docs/x.md"), "{}", report.message);
}

#[test]
#[ignore = "slow"]
fn uncommitted_changes_on_the_base_branch_are_refused() {
    let repo = base_repo(&config_toml("merge", "exit 0", ""));
    // An unstaged edit and a staged new file alike.
    repo.write("docs/x.md", "edited\n");
    repo.write("docs/new.md", "new\n");
    repo.git(&["add", "docs/new.md"]);
    let report = assert_refused_unchanged(&repo, ID, FailureReason::DirtyWorkingTree);
    assert!(report.message.contains("docs/x.md"), "{}", report.message);
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(hint.contains("git switch -c <branch>"), "{hint}");
}

/// A clean filter that strips an appended line makes the edited item look equal to `HEAD`:
/// finish would delete the file together with the draft.
#[cfg(unix)]
#[test]
fn a_work_item_with_a_clean_filter_is_refused() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    repo.git(&["config", "filter.strip.clean", "grep -v '^draft'"]);
    repo.write(
        ".git/info/attributes",
        "docs/work-items/*.md filter=strip\n",
    );
    let body = fs::read_to_string(repo.root().join(ITEM)).unwrap_or_default();
    repo.write(ITEM, &format!("{body}draft: not committed\n"));

    let report = assert_refused_unchanged(&repo, ID, FailureReason::WorkItemModified);

    assert!(report.message.contains("filter"), "{}", report.message);
    assert!(
        fs::read_to_string(repo.root().join(ITEM)).is_ok_and(|c| c.contains("draft:")),
        "the draft is still there"
    );
}

/// `base_repo` with a submodule `sub` (`ignore = all`) on branch `feature`, plus the first
/// commit of the submodule.
fn submodule_repo(required_on: &str) -> (TempRepo, String) {
    submodule_repo_with(&config_toml("merge", "exit 0", required_on))
}

/// `submodule_repo` with the given config. The submodule's own repository is kept alive by the
/// parent's `.git/modules`, not by the returned value.
pub(crate) fn submodule_repo_with(config: &str) -> (TempRepo, String) {
    let sub = TempRepo::new();
    let first = sub.commit_empty("sub: first");
    let repo = base_repo(config);
    let url = sub.root().to_string_lossy().into_owned();
    repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &url,
        "sub",
    ]);
    repo.git(&["config", "-f", ".gitmodules", "submodule.sub.ignore", "all"]);
    repo.commit_all("chore: add the submodule");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    (repo, first)
}

/// A force-added gitlink advance under `ignore = all` is part of the delivery commit, so the
/// review must see it and `commit_paths` must name it.
#[test]
#[ignore = "slow"]
fn a_gitlink_advance_under_ignore_all_is_reviewed_and_listed() {
    let (repo, _) = submodule_repo("\"sub\"");
    repo.commit_empty_in(&repo.root().join("sub"), "sub: advance");
    repo.git(&["add", "-f", "sub"]);

    let report = run_in(repo.root(), true);

    assert_failed(
        &report,
        FinishStep::ReviewCheck,
        FailureReason::ReviewNotSatisfied,
    );
    assert_eq!(report.review_status, Some(ReviewStatus::Required));
    assert_eq!(report.commit_paths, ["docs/work-items/FEAT-1.md", "sub"]);
}

/// Gitlink B is staged but the submodule is checked out at another revision: the gate would
/// run on those files while `git add -A` commits B. Refused before the gate runs, and caught
/// when the gate itself moves the submodule.
#[test]
#[ignore = "slow"]
fn a_submodule_that_is_not_at_its_staged_revision_is_refused() {
    let (repo, first) = submodule_repo("");
    let sub = repo.root().join("sub");
    let staged = repo.commit_empty_in(&sub, "sub: staged revision");
    repo.git(&["add", "-f", "sub"]);
    repo.git_in(&sub, &["checkout", "-q", "--detach", &first]);

    let report = assert_refused_unchanged(&repo, ID, FailureReason::HiddenIndexState);

    assert!(
        report.message.contains("submodule sub") && report.message.contains("commit or sync"),
        "{}",
        report.message
    );

    // In sync, it is delivered... unless the gate moves the submodule.
    repo.git_in(&sub, &["checkout", "-q", "--detach", &staged]);
    let gate = format!("git -C sub checkout -q --detach {first}");
    let config = with_gate(&load_config(repo.root()), &gate);
    let report = run_with(repo.root(), &config, ID, MESSAGE, false);
    assert_failed(&report, FinishStep::Gate, FailureReason::GateSideEffects);
    assert!(
        report.message.contains("submodule sub"),
        "{}",
        report.message
    );
}

// ----- Gate -----------------------------------------------------------------------------

#[test]
#[ignore = "slow"]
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

/// The gate learns which item finish delivers, from the environment: the ID and the item file
/// path relative to the top level (`/`-separated), read from a dump written outside the repo.
#[test]
#[ignore = "slow"]
fn the_gate_is_told_which_item_finish_delivers() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let dump = TempDir::new("finish-gate-env");
    let out = dump.path().join("env.txt");
    let command = gate_cmd_dump_env(&out, &["KALIBR_WORK_ITEM", "KALIBR_WORK_ITEM_PATH"]);
    let config = with_gate(&load_config(repo.root()), &command);

    let report = run_with(repo.root(), &config, ID, MESSAGE, false);

    assert_eq!(report.reason, None, "{}", report.message);
    let seen = normalize_newlines(&fs::read_to_string(&out).unwrap_or_default());
    assert_eq!(seen, format!("{ID}\n{ITEM}\n"));
}

/// Run `gate` on a tree with an uncommitted implementation and expect `reason` at the gate
/// step, the message naming every item of `named`.
fn assert_gate_catches(gate: &str, reason: FailureReason, named: &[&str]) {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    dirty(&repo, root);
    let config = with_gate(&load_config(root), gate);

    let report = run_with(root, &config, ID, MESSAGE, false);

    assert_failed(&report, FinishStep::Gate, reason);
    for name in named {
        assert!(report.message.contains(name), "{gate}: {}", report.message);
    }
    assert!(
        report.commit.is_none() && report.gate.is_some(),
        "{report:?}"
    );
}

/// A worktree edit and a change that is only staged. The snapshot is seeded from the real
/// index, so a force-added ignored file (which the working tree alone would not show) is part
/// of the candidate tree and is named too.
#[test]
#[ignore = "slow"]
fn a_gate_that_edits_or_stages_files_is_caught() {
    assert_gate_catches(
        "echo x >> docs/x.md && echo s > .env && git add -f .env",
        FailureReason::GateSideEffects,
        &["docs/x.md", ".env"],
    );
}

/// A gate that commits moves HEAD and one that merges leaves an operation marker: neither
/// changes the candidate tree.
#[test]
#[ignore = "slow"]
fn a_gate_that_moves_head_or_starts_an_operation_is_caught() {
    assert_gate_catches(
        "git commit -q --allow-empty -m sneaky && echo x > .git/MERGE_HEAD",
        FailureReason::GateSideEffects,
        &["HEAD moved", "operation", "MERGE_HEAD"],
    );
}

/// Staging other content and restoring the file leaves the candidate tree alone, but
/// `git add -A` would replace what the gate staged.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_gate_that_stages_other_content_and_restores_the_file_is_caught() {
    assert_gate_catches(
        "echo staged-by-gate > docs/x.md && git add docs/x.md && echo edited > docs/x.md",
        FailureReason::GateSideEffects,
        &["staged content differs", "docs/x.md"],
    );
}

/// A gate that repoints the linked worktree's `.git` file at another administrative directory
/// with the same branch and HEAD: the pinned index is no longer the one `git add -A` writes.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_gate_that_repoints_the_git_storage_is_caught() {
    let (_repo, wt) = linked_repo("exit 0");
    let gate = "git worktree add -q --detach ../other-wt \
                && A=$(git -C ../other-wt rev-parse --absolute-git-dir) \
                && echo 'ref: refs/heads/feature' > \"$A/HEAD\" \
                && echo \"gitdir: $A\" > .git";
    let config = with_gate(&load_config(&wt), gate);

    let report = run_with(&wt, &config, ID, MESSAGE, false);

    assert_failed(&report, FinishStep::Gate, FailureReason::GateSideEffects);
    assert!(
        report.message.contains("other Git storage"),
        "{}",
        report.message
    );
    assert!(report.commit.is_none(), "{report:?}");
}

/// A failing gate that also changes the repository: the failure wins, the change is reported.
#[test]
#[ignore = "slow"]
fn a_failing_gate_that_also_changes_the_repository_reports_both() {
    assert_gate_catches(
        "echo x > junk.txt && exit 1",
        FailureReason::GateFailed,
        &["exit 1", "also changed", "junk.txt"],
    );
}

// ----- ReviewCheck ----------------------------------------------------------------------

/// `feature` has an *uncommitted* change to a path the review policy covers.
fn review_repo() -> TempRepo {
    let repo = base_repo(&config_toml("merge", "exit 0", "\"crates/core/**\""));
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("crates/core/a.rs", "changed\n");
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
#[ignore = "slow"]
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

    // Round 1 asks for fixes with `--issue tests`; round 2 accepts with thinking levels: finish
    // writes `Review-Issues: tests` followed by `Impl-Thinking` and `Reviewer-Thinking`.
    assert_eq!(
        approve_with_issues(
            &repo,
            "claude-opus",
            "gpt-5",
            ReviewVerdict::FixBeforeMerge,
            1,
            &[ReviewIssue::Tests]
        ),
        ReviewStatus::Blocked
    );
    assert_eq!(
        approve_full(
            &repo,
            "claude-opus",
            Some("high"),
            "gpt-5",
            Some("medium"),
            ReviewVerdict::Accept,
            2,
            &[],
        ),
        ReviewStatus::Approved
    );
    let done = run_in(root, false);
    assert!(done.success, "{done:?}");
    assert_eq!(done.review_status, Some(ReviewStatus::Approved));
    let commit = done.commit.clone().unwrap_or_default();
    assert_eq!(
        commit_trailers(&repo, &commit),
        format!(
            "Work-Item: {ID}\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 2\nReview-Issues: tests\nImpl-Thinking: high\nReviewer-Thinking: medium"
        )
    );
    assert_delivered(root);
}

#[test]
#[ignore = "slow"]
fn a_recorded_review_engages_finish_without_a_required_on_match() {
    // `required_on` is empty: only the receipt makes the review required. A verdict that
    // does not hold for the delivered tree refuses the finish, a current cross-family `accept`
    // delivers with the review trailers after `Work-Item:`.
    std::thread::scope(|s| {
        s.spawn(|| {
            let repo = feature_repo(&config_toml("merge", "exit 0", ""));
            assert_eq!(
                approve_with(
                    &repo,
                    "claude-opus",
                    "gpt-5",
                    ReviewVerdict::FixBeforeMerge,
                    1
                ),
                ReviewStatus::Blocked
            );
            assert_review_refused(&repo, ReviewStatus::Blocked);
        });
        s.spawn(|| {
            let repo = feature_repo(&config_toml("merge", "exit 0", ""));
            assert_eq!(
                approve_with(&repo, "claude-opus", "gpt-5", ReviewVerdict::Accept, 1),
                ReviewStatus::Approved
            );
            repo.write("docs/f.md", "edited after review\n");
            assert_review_refused(&repo, ReviewStatus::Stale);
        });
        s.spawn(|| {
            // The documented consequence: this accept used to pass as `not_required`.
            let repo = feature_repo(&config_toml("merge", "exit 0", ""));
            assert_eq!(
                approve_with(
                    &repo,
                    "claude-opus",
                    "claude-sonnet",
                    ReviewVerdict::Accept,
                    1
                ),
                ReviewStatus::SameFamilyViolation
            );
            assert_review_refused(&repo, ReviewStatus::SameFamilyViolation);
        });
        s.spawn(|| {
            let repo = feature_repo(&config_toml("merge", "exit 0", ""));
            assert_eq!(
                approve_with(
                    &repo,
                    "gemini-4-neon",
                    "claude-opus",
                    ReviewVerdict::Accept,
                    1
                ),
                ReviewStatus::Approved
            );
            let done = run_in(repo.root(), false);
            assert!(done.success, "{done:?}");
            assert_eq!(done.review_status, Some(ReviewStatus::Approved));
            assert_eq!(
                commit_trailers(&repo, done.commit.as_deref().unwrap_or("")),
                format!(
                    "Work-Item: {ID}\nImpl-Model: gemini-4-neon\nReviewer-Model: claude-opus\nReview-Rounds: 1"
                )
            );
        });
    });
}

#[test]
#[ignore = "slow"]
fn an_unreviewed_finish_records_the_requested_impl_attribution() {
    std::thread::scope(|s| {
        s.spawn(|| {
            let repo = feature_repo(&config_toml("merge", "exit 0", ""));
            let config = load_config(repo.root());
            let done = run_attributed(
                repo.root(),
                &config,
                ID,
                MESSAGE,
                false,
                Some("gemini-4-neon"),
                None,
            );
            assert!(done.success, "{done:?}");
            assert_eq!(done.review_status, Some(ReviewStatus::NotRequired));
            assert_eq!(
                commit_trailers(&repo, done.commit.as_deref().unwrap_or("")),
                format!("Work-Item: {ID}\nImpl-Model: gemini-4-neon")
            );
            assert_delivered(repo.root());
        });
        s.spawn(|| {
            let repo = feature_repo(&config_toml("merge", "exit 0", ""));
            let config = load_config(repo.root());
            let done = run_attributed(
                repo.root(),
                &config,
                ID,
                MESSAGE,
                false,
                Some("gemini-4-neon"),
                Some("high"),
            );
            assert!(done.success, "{done:?}");
            assert_eq!(
                commit_trailers(&repo, done.commit.as_deref().unwrap_or("")),
                format!("Work-Item: {ID}\nImpl-Model: gemini-4-neon\nImpl-Thinking: high")
            );
        });
        s.spawn(|| {
            // A current accepted receipt wins over the requested attribution.
            let repo = feature_repo(&config_toml("merge", "exit 0", ""));
            assert_eq!(
                approve_full(
                    &repo,
                    "claude-opus",
                    Some("low"),
                    "gpt-5",
                    None,
                    ReviewVerdict::Accept,
                    1,
                    &[],
                ),
                ReviewStatus::Approved
            );
            let config = load_config(repo.root());
            let done = run_attributed(
                repo.root(),
                &config,
                ID,
                MESSAGE,
                false,
                Some("gemini-4-neon"),
                Some("high"),
            );
            assert!(done.success, "{done:?}");
            assert_eq!(
                commit_trailers(&repo, done.commit.as_deref().unwrap_or("")),
                format!(
                    "Work-Item: {ID}\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 1\nImpl-Thinking: low"
                )
            );
        });
    });
}

#[test]
#[ignore = "slow"]
fn stats_and_retro_attribute_an_unreviewed_delivery_to_the_impl_model() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let config = load_config(repo.root());
    let done = run_attributed(
        repo.root(),
        &config,
        ID,
        MESSAGE,
        false,
        Some("gemini-4-neon"),
        Some("high"),
    );
    assert!(done.success, "{done:?}");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    let stats = match compute_stats(repo.root(), &config, 1, now + 60) {
        Ok(stats) => stats,
        Err(err) => panic!("stats: {err}"),
    };
    assert_eq!(stats.by_model.len(), 1, "{stats:?}");
    let row = &stats.by_model[0];
    assert_eq!(row.model.as_deref(), Some("gemini-4-neon"));
    assert_eq!((row.deliveries, row.reviewed), (1, 0));
    assert_eq!(stats.by_model_thinking.len(), 1, "{stats:?}");
    assert_eq!(stats.by_model_thinking[0].thinking.as_deref(), Some("high"));

    let retro = match compute_retro(repo.root(), &config, 1, now + 60) {
        Ok(retro) => retro,
        Err(err) => panic!("retro: {err}"),
    };
    assert_eq!(retro.matrix.len(), 1, "{retro:?}");
    let cell = &retro.matrix[0];
    assert_eq!(cell.impl_model.as_deref(), Some("gemini-4-neon"));
    assert_eq!((cell.deliveries, cell.reviewed), (1, 0));
}

#[test]
fn an_invalid_attribution_is_refused_in_pre_flight_without_running_anything() {
    // The gate would leave a marker file and fail: neither may happen.
    let repo = feature_repo(&config_toml("merge", "touch gate-ran; exit 1", ""));
    let root = repo.root();
    let config = load_config(root);
    let before = state(&repo, root);
    let long = "x".repeat(33);
    let cases: [(Option<&str>, Option<&str>, &str); 8] = [
        (Some(""), None, "must not be empty"),
        (Some("   "), None, "must not be empty"),
        (
            Some("claude-opus\nImpl-Model: evil"),
            None,
            "control characters",
        ),
        (Some("openai/claude-opus"), None, "conflicting families"),
        (Some("claude-opus"), Some("High"), "thinking level"),
        (Some("claude-opus"), Some(long.as_str()), "thinking level"),
        (
            Some("claude-opus"),
            Some("hi\nImpl-Thinking: x"),
            "control characters",
        ),
        (None, Some("high"), "requires `--impl-model`"),
    ];
    for dry in [false, true] {
        for (model, thinking, needle) in cases {
            let report = run_attributed(root, &config, ID, MESSAGE, dry, model, thinking);
            assert_refused(&repo, &report, FailureReason::InvalidAttribution);
            assert!(
                report.message.contains(needle),
                "{model:?} {thinking:?}: {report:?}"
            );
        }
    }
    assert!(!root.join("gate-ran").exists());
    assert_eq!(state(&repo, root), before);
}

#[test]
fn a_valid_attribution_passes_a_dry_run_and_changes_nothing() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let before = state(&repo, root);
    let report = run_attributed(
        root,
        &load_config(root),
        ID,
        MESSAGE,
        true,
        Some("gemini-4-neon"),
        Some("high"),
    );
    assert!(report.success, "{report:?}");
    assert_eq!(state(&repo, root), before);
}

#[test]
#[ignore = "slow"]
fn a_same_family_review_is_refused() {
    let repo = review_repo();
    assert_eq!(
        approve(&repo, "claude-opus", "claude-sonnet"),
        ReviewStatus::SameFamilyViolation
    );
    assert_review_refused(&repo, ReviewStatus::SameFamilyViolation);
}

#[test]
#[ignore = "slow"]
fn a_review_of_an_older_tree_is_stale() {
    let repo = review_repo();
    assert_eq!(
        approve(&repo, "claude-opus", "gpt-5"),
        ReviewStatus::Approved
    );
    repo.write("crates/core/a.rs", "changed again\n");
    assert_review_refused(&repo, ReviewStatus::Stale);
    let hint = run_in(repo.root(), true).recovery_hint.unwrap_or_default();
    assert!(
        hint.contains("changed since") && hint.contains(&format!("kalibr review status {ID}")),
        "{hint}"
    );
}

// ----- Commit ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_failing_git_commit_resets_the_index_and_keeps_every_change_in_the_working_tree() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    dirty(&repo, repo.root());
    // `git commit` fails after `git add -A` and `git rm` staged everything: signing with a
    // program that fails.
    repo.git(&["config", "commit.gpgsign", "true"]);
    repo.git(&["config", "gpg.program", "false"]);
    let tip = repo.git(&["rev-parse", "HEAD"]);

    let report = run_in(repo.root(), false);

    assert_failed(&report, FinishStep::Commit, FailureReason::CommitFailed);
    assert!(
        report.message.contains("git commit failed"),
        "{}",
        report.message
    );
    assert!(report.commit.is_none() && report.integration.is_none());
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), tip);
    // The index is back at HEAD (the staged file is now untracked) and every content change
    // is still in the working tree, the item file included.
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        " D docs/f.md\n M docs/x.md\n?? docs/new.md\n?? docs/staged.md"
    );
    assert!(repo.root().join(ITEM).exists());
    assert_eq!(
        fs::read_to_string(repo.root().join("docs/staged.md")).unwrap_or_default(),
        "staged\n"
    );
}

/// A clean filter that only misbehaves outside the review snapshot (which runs with a private
/// `GIT_INDEX_FILE`) stands for an edit made after the post-gate snapshot: `git add -A` then
/// stages a tree that was not reviewed. Committing the snapshot's own index is not an option
/// (its objects are private), so the staged tree is compared with the reviewed one first.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_tree_staged_differently_from_the_reviewed_one_is_refused_before_any_commit_exists() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    repo.git(&[
        "config",
        "filter.tag.clean",
        "(cat; test -n \"$GIT_INDEX_FILE\" || echo real)",
    ]);
    repo.write(".git/info/attributes", "docs/new.md filter=tag\n");
    repo.write("docs/new.md", "new\n");
    let (tip, main_before) = (
        repo.git(&["rev-parse", "HEAD"]),
        repo.git(&["rev-parse", "main"]),
    );

    let report = run_in(repo.root(), false);

    assert_failed(&report, FinishStep::Commit, FailureReason::CommitFailed);
    assert!(
        report.message.contains("staged by `git add -A`")
            && report.message.contains("nothing was committed"),
        "{}",
        report.message
    );
    // No commit exists: HEAD and the base did not move, the index is back at HEAD, and the
    // implementation and the item are still in the working tree.
    assert!(report.commit.is_none() && report.integration.is_none());
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), tip);
    assert_eq!(repo.git(&["rev-parse", "main"]), main_before);
    assert_eq!(repo.git(&["status", "--porcelain"]), "?? docs/new.md");
    assert!(repo.root().join(ITEM).exists());
}

#[cfg(unix)]
#[test]
#[ignore = "slow"]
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
    assert_finish_commit(&repo, root, &report, &before, &ITEM_ONLY);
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
        impl_model: None,
        impl_thinking: None,
        waive_review: None,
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

// ----- [commit].message_check --------------------------------------------------------------

/// `config` with `[commit].message_check` replaced in memory.
#[cfg(unix)]
fn with_message_check(config: &ProjectConfig, command: &str) -> ProjectConfig {
    ProjectConfig {
        commit: kalibr_core::config::CommitConfig {
            message_check: Some(command.to_string()),
        },
        ..config.clone()
    }
}

#[cfg(unix)]
/// The message of `commit` exactly as stored in the commit object (what follows the header's
/// blank line), with no trimming: `git log --format=%B` and `repo.git` both normalize it.
fn raw_commit_message(repo: &TempRepo, commit: &str) -> String {
    let out = git_command()
        .arg("-C")
        .arg(repo.root())
        .args(["cat-file", "commit", commit])
        .output();
    let Ok(out) = out else {
        panic!("git cat-file failed to run");
    };
    assert!(out.status.success(), "git cat-file commit {commit} failed");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.split_once("\n\n")
        .map(|(_, message)| message.to_string())
        .unwrap_or_default()
}

/// A check that refuses the marker word `WIP` and says so on stderr.
#[cfg(unix)]
const REJECT_WIP: &str = "if grep -q WIP; then echo 'marker word WIP found' >&2; exit 3; fi";

/// A rejecting check refuses in `PreFlight`, before the gate: the gate's marker file is absent,
/// nothing changed, and the report keeps the check's exit code and output. A dry run refuses
/// the same way, and the same check accepts a message without the marker word.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_rejected_message_refuses_before_the_gate_and_changes_nothing() {
    let repo = feature_repo(&config_toml("merge", "touch gate-ran; exit 0", ""));
    let root = repo.root();
    let config = with_message_check(&load_config(root), REJECT_WIP);
    let before = state(&repo, root);

    for dry in [false, true] {
        let report = run_with(root, &config, ID, "feat(core): WIP deliver", dry);

        assert_refused(&repo, &report, FailureReason::MessageRejected);
        let check = report.message_check.clone();
        assert_eq!(check.as_ref().map(|c| c.passed), Some(false), "{report:?}");
        assert_eq!(check.as_ref().and_then(|c| c.exit_code), Some(3));
        assert_eq!(check.as_ref().map(|c| c.command.as_str()), Some(REJECT_WIP));
        assert!(
            check.is_some_and(|c| c.stderr_tail.contains("marker word WIP found")),
            "{report:?}"
        );
        assert!(!root.join("gate-ran").exists(), "the gate ran");
        assert_eq!(state(&repo, root), before);
    }

    let accepted = run_with(root, &config, ID, MESSAGE, true);
    assert!(accepted.success, "{accepted:?}");
    assert_eq!(accepted.message_check.map(|c| c.passed), Some(true));
}

/// A dry run runs the check (it is read-only): its marker file proves it ran, and its stdin was
/// the delivery message.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_dry_run_runs_the_message_check() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let out = TempDir::new("core-finish-check-out");
    let seen = out.path().join("stdin.txt");
    let command = format!("cat > '{}'", seen.display());
    let config = with_message_check(&load_config(repo.root()), &command);
    let before = state(&repo, repo.root());

    let report = run_with(repo.root(), &config, ID, MESSAGE, true);

    assert!(report.success, "{report:?}");
    assert_eq!(report.message_check.map(|c| c.passed), Some(true));
    assert_eq!(
        fs::read_to_string(&seen).unwrap_or_default(),
        format!("{MESSAGE}\n\nWork-Item: {ID}\n")
    );
    assert_eq!(state(&repo, repo.root()), before);
}

/// The check receives, on stdin, the subject, the body and every trailer the delivery commit
/// then carries: the finish trailer and the review trailers of the receipt, in the committed
/// order.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn the_message_check_receives_the_exact_message_the_commit_carries() {
    let repo = feature_repo(&config_toml("merge", "exit 0", "\"docs/**\""));
    let out = TempDir::new("core-finish-check-out");
    let seen = out.path().join("stdin.txt");
    assert_eq!(
        approve(&repo, "claude-opus", "gpt-5"),
        ReviewStatus::Approved
    );
    let command = format!("cat > '{}'", seen.display());
    let config = with_message_check(&load_config(repo.root()), &command);
    let message = "feat(core): deliver the feature\n\nFirst body line.\nSecond body line.";

    let done = run_with(repo.root(), &config, ID, message, false);

    assert!(done.success, "{done:?}");
    let commit = done.commit.clone().unwrap_or_default();
    let received = fs::read_to_string(&seen).unwrap_or_default();
    assert_eq!(received, raw_commit_message(&repo, &commit));
    for part in [
        "feat(core): deliver the feature\n\nFirst body line.\nSecond body line.\n\n",
        "Work-Item: FEAT-1\n",
        "Impl-Model: claude-opus\n",
        "Reviewer-Model: gpt-5\n",
        "Review-Rounds: 1",
    ] {
        assert!(
            received.contains(part),
            "{part:?} missing from {received:?}"
        );
    }
    assert_delivered(repo.root());
}

/// An unsatisfied review at `PreFlight` does not block the check: it sees the message without
/// review trailers (here, with the requested implementer attribution), and `review_check`
/// refuses afterwards as it always did.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn an_unsatisfied_review_leaves_the_message_check_with_the_attribution_only() {
    let repo = feature_repo(&config_toml("merge", "exit 0", "\"docs/**\""));
    let out = TempDir::new("core-finish-check-out");
    let seen = out.path().join("stdin.txt");
    let command = format!("cat > '{}'", seen.display());
    let config = with_message_check(&load_config(repo.root()), &command);

    let report = run_attributed(
        repo.root(),
        &config,
        ID,
        MESSAGE,
        true,
        Some("claude-opus"),
        None,
    );

    assert_failed(
        &report,
        FinishStep::ReviewCheck,
        FailureReason::ReviewNotSatisfied,
    );
    assert_eq!(
        fs::read_to_string(&seen).unwrap_or_default(),
        format!("{MESSAGE}\n\nWork-Item: {ID}\nImpl-Model: claude-opus\n")
    );
}

/// The delivery commit carries the checked message byte for byte: `commit.cleanup=strip` would
/// drop the `#` line and the trailing spaces, and the default cleanup collapses the blank
/// lines, so `commit` uses `--cleanup=verbatim`. The raw commit object is compared with what
/// the check received on stdin, final newline included. (This replaces the former test that
/// a stripped trailer is caught after the commit: no setting can strip it any more; the
/// post-commit verification itself stays pinned by `finish/tests.rs`.)
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn the_commit_carries_the_checked_message_byte_for_byte_whatever_commit_cleanup_says() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    repo.git(&["config", "commit.cleanup", "strip"]);
    let out = TempDir::new("core-finish-check-out");
    let seen = out.path().join("stdin.txt");
    let config = with_message_check(
        &load_config(repo.root()),
        &format!("cat > '{}'", seen.display()),
    );
    let message =
        "feat(core): deliver the feature\n\nTrailing spaces   \n\n\n# not a comment\nlast line";

    let done = run_with(repo.root(), &config, ID, message, false);

    assert!(done.success, "{done:?}");
    let received = fs::read_to_string(&seen).unwrap_or_default();
    assert_eq!(
        received,
        format!("{message}\n\nWork-Item: {ID}\n"),
        "the check saw the built message"
    );
    let commit = done.commit.clone().unwrap_or_default();
    assert_eq!(raw_commit_message(&repo, &commit), received);
}

/// A same-family `accept` is a current receipt but does not satisfy the policy: the message
/// the check sees carries the requested attribution only, no review trailers.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn an_unsatisfying_receipt_adds_no_review_trailers_to_the_checked_message() {
    let repo = review_repo();
    assert_eq!(
        approve(&repo, "claude-opus", "claude-sonnet"),
        ReviewStatus::SameFamilyViolation
    );
    let out = TempDir::new("core-finish-check-out");
    let seen = out.path().join("stdin.txt");
    let config = with_message_check(
        &load_config(repo.root()),
        &format!("cat > '{}'", seen.display()),
    );

    let report = run_attributed(
        repo.root(),
        &config,
        ID,
        MESSAGE,
        true,
        Some("gemini-4-neon"),
        None,
    );

    assert_failed(
        &report,
        FinishStep::ReviewCheck,
        FailureReason::ReviewNotSatisfied,
    );
    assert_eq!(
        fs::read_to_string(&seen).unwrap_or_default(),
        format!("{MESSAGE}\n\nWork-Item: {ID}\nImpl-Model: gemini-4-neon\n")
    );
}

/// A receipt that appears while the gate runs changes the trailers: the message the check
/// accepted is no longer the one that would be committed, so `review_check` refuses with
/// `review_changed` and no commit exists.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_review_recorded_during_the_gate_is_refused_as_review_changed() {
    // `required_on` is empty: the receipt the gate puts back is what engages the review
    // (`not_required` before, `approved` after).
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    // Record a receipt, keep a copy and remove it: the gate puts it back.
    assert_eq!(
        approve(&repo, "claude-opus", "gpt-5"),
        ReviewStatus::Approved
    );
    let out = TempDir::new("core-finish-check-out");
    let receipt = root.join(".git/kalibr/reviews/FEAT-1.json");
    let saved = out.path().join("receipt.json");
    assert!(fs::copy(&receipt, &saved).is_ok());
    assert!(fs::remove_file(&receipt).is_ok());
    let seen = out.path().join("stdin.txt");
    let base = with_gate(
        &load_config(root),
        &format!("cp '{}' '{}'", saved.display(), receipt.display()),
    );
    let config = with_message_check(&base, &format!("cat > '{}'", seen.display()));
    let head = repo.git(&["rev-parse", "HEAD"]);
    let main = repo.git(&["rev-parse", "main"]);

    let report = run_with(root, &config, ID, MESSAGE, false);

    assert_failed(
        &report,
        FinishStep::ReviewCheck,
        FailureReason::ReviewChanged,
    );
    assert_eq!(report.commit, None);
    assert_eq!(report.message_check.map(|c| c.passed), Some(true));
    assert_eq!(report.gate.map(|g| g.passed), Some(true));
    // The check saw the message without review trailers; the receipt is what changed it.
    assert_eq!(
        fs::read_to_string(&seen).unwrap_or_default(),
        format!("{MESSAGE}\n\nWork-Item: {ID}\n")
    );
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.git(&["rev-parse", "main"]), main);
    assert!(root.join(ITEM).exists());
}

// ----- work item `paths` ---------------------------------------------------------------------

/// Commit the item file alone (`git add` of it, then a plain commit), leaving every other
/// change of the working tree uncommitted.
fn commit_item_only(repo: &TempRepo, message: &str) {
    repo.git(&["add", ITEM]);
    repo.git(&[
        "-c",
        "user.name=Kalibr Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-q",
        "-m",
        message,
    ]);
}

/// A changed path outside the item's `paths` refuses in `PreFlight`, before the gate and also in
/// a dry run, naming every offender (more than the three a summary would show): new files, a
/// deleted file, and two renames (both names count: the new one is the offender of the first,
/// the old one of the second). Paths the globs allow, `**` included, are not named. Extending
/// `paths` in the committed item delivers the same tree, the stray changes included.
#[test]
#[ignore = "slow"]
fn a_change_outside_the_item_paths_is_refused_until_the_paths_are_extended() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    repo.write_item(
        ID,
        "paths = [\"docs/f.md\", \"crates/core/**\"]\n",
        "Body\n",
    );
    repo.commit_all("chore: declare the paths of the item");
    repo.write("docs/f.md", "edited inside\n");
    repo.write("crates/core/deep/b.rs", "inside by **\n");
    repo.write("docs/stray.md", "stray\n");
    repo.write("docs/stray2.md", "stray\n");
    assert!(fs::remove_file(root.join(".gitignore")).is_ok());
    // inside -> outside: the new name is the offender.
    assert!(fs::rename(root.join("crates/core/a.rs"), root.join("docs/moved.rs")).is_ok());
    // outside -> inside: the old name is the offender.
    assert!(fs::rename(root.join("docs/x.md"), root.join("crates/core/x.rs")).is_ok());
    let before = state(&repo, root);

    for dry in [false, true] {
        let report = run_with(root, &load_config(root), ID, MESSAGE, dry);

        assert_refused(&repo, &report, FailureReason::PathOutsideItem);
        for offender in [
            "docs/stray.md",
            "docs/stray2.md",
            ".gitignore",
            "docs/moved.rs",
            "docs/x.md",
        ] {
            assert!(report.message.contains(offender), "{}", report.message);
        }
        for allowed in [
            "docs/f.md",
            "crates/core/deep/b.rs",
            "crates/core/a.rs",
            "crates/core/x.rs",
        ] {
            assert!(!report.message.contains(allowed), "{}", report.message);
        }
        let hint = report.recovery_hint.clone().unwrap_or_default();
        assert!(hint.contains("`paths`"), "{hint}");
        assert_eq!(state(&repo, root), before);
    }

    repo.write_item(
        ID,
        "paths = [\"docs/f.md\", \"crates/core/**\", \"docs/**\", \".gitignore\"]\n",
        "Body\n",
    );
    commit_item_only(&repo, "chore: extend the paths of the item");
    let done = run_in(root, false);

    assert!(done.success, "{done:?}");
    assert_delivered(root);
    let commit = done.commit.clone().unwrap_or_default();
    let changes = repo.git(&["diff-tree", "-r", "--no-renames", "--name-only", &commit]);
    assert!(changes.contains("docs/stray.md"), "{changes}");
}

/// The whole lot is checked, not only what the delivery commit adds: a path outside `paths`
/// that is already committed on the branch (a WIP commit, or the `partially_staged` hint
/// followed) is refused too, and only it is named.
#[test]
#[ignore = "slow"]
fn a_path_committed_on_the_branch_outside_the_item_paths_is_refused() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    // `docs/f.md` was committed on `feature` by the fixture.
    repo.write_item(ID, "paths = [\"docs/new.md\"]\n", "Body\n");
    repo.commit_all("chore: declare the paths of the item");
    repo.write("docs/new.md", "new\n");

    let report = assert_refused_unchanged(&repo, ID, FailureReason::PathOutsideItem);

    assert!(report.message.contains("docs/f.md"), "{}", report.message);
    assert!(
        !report.message.contains("docs/new.md"),
        "{}",
        report.message
    );
}

/// With `paths` declared, a lot whose every path (committed on the branch or not) is declared
/// delivers: the item's own removal and edit are never counted against its `paths`.
#[test]
#[ignore = "slow"]
fn a_lot_entirely_inside_the_item_paths_delivers() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    repo.write_item(ID, "paths = [\"docs/f.md\", \"docs/new.md\"]\n", "Body\n");
    repo.commit_all("chore: declare the paths of the item");
    repo.write("docs/new.md", "new\n");

    let done = run_in(repo.root(), false);

    assert!(done.success, "{done:?}");
    assert_delivered(repo.root());
}

/// `paths` are read from the item as committed: a symlinked item has no committed content to
/// read (its blob is the link target), so finish refuses it instead of trusting an uncommitted
/// edit of the target, which here would widen `paths` to cover a stray file.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn paths_are_read_from_the_committed_item_never_the_working_tree() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let committed = fs::read_to_string(root.join(ITEM)).unwrap_or_default();
    let narrow = committed.replacen("+++\n\n", "paths = [\"docs/f.md\"]\n+++\n\n", 1);
    assert!(narrow.contains("paths = "), "{narrow}");
    repo.write("docs/real/FEAT-1.md", &narrow);
    assert!(fs::remove_file(root.join(ITEM)).is_ok());
    assert!(std::os::unix::fs::symlink("../real/FEAT-1.md", root.join(ITEM)).is_ok());
    repo.commit_all("chore: symlink the item");
    repo.write(
        "docs/real/FEAT-1.md",
        &narrow.replace("[\"docs/f.md\"]", "[\"docs/**\"]"),
    );
    repo.write("docs/stray.md", "stray\n");

    let report = assert_refused_unchanged(&repo, ID, FailureReason::WorkItemUnavailable);
    assert!(
        report.message.contains("not a regular file") && report.message.contains("symlink"),
        "{}",
        report.message
    );
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(hint.contains("regular committed file"), "{hint}");
}

// ----- --waive-review ------------------------------------------------------------------------

/// `required_on` covers `docs/**`, which the feature branch changes: a review is required.
fn waiver_repo(gate: &str) -> TempRepo {
    feature_repo(&config_toml("merge", gate, "\"docs/**\""))
}

fn run_waived(
    root: &Path,
    config: &ProjectConfig,
    dry: bool,
    attribution: Option<&str>,
    reason: &str,
) -> FinishReport {
    let request = FinishRequest {
        work_item_id: ID,
        message: MESSAGE,
        dry_run: dry,
        impl_model: attribution,
        impl_thinking: None,
        waive_review: Some(reason),
    };
    let output = GateOutput::Capture {
        tail_bytes: DEFAULT_TAIL_BYTES,
    };
    match finish(root, config, &request, output) {
        Ok(report) => report,
        Err(err) => panic!("finish returned an error: {err}"),
    }
}

/// Required review, no receipt, a waiver: the review check passes (its status stays `required`),
/// the delivery commit carries `Review-Waived` after the delivery trailer (and the requested
/// attribution), no review trailer, and `stats` / `retro` count it as waived, not reviewed.
#[test]
#[ignore = "slow"]
fn a_required_review_without_a_receipt_is_waived_and_recorded_on_the_commit() {
    std::thread::scope(|s| {
        s.spawn(|| {
            let repo = waiver_repo("exit 0");
            let config = load_config(repo.root());

            let done = run_waived(repo.root(), &config, false, None, "data only, no new logic");

            assert!(done.success, "{done:?}");
            assert_eq!(done.review_status, Some(ReviewStatus::Required));
            assert_eq!(
                done.review_waived.as_deref(),
                Some("data only, no new logic")
            );
            let commit = done.commit.clone().unwrap_or_default();
            assert_eq!(
                commit_trailers(&repo, &commit),
                format!("Work-Item: {ID}\nReview-Waived: data only, no new logic")
            );
            assert_delivered(repo.root());

            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let stats = match compute_stats(repo.root(), &config, 1, now + 60) {
                Ok(stats) => stats,
                Err(err) => panic!("stats: {err}"),
            };
            let row = &stats.by_model[0];
            assert_eq!((row.deliveries, row.reviewed, row.waived), (1, 0, 1));
            let retro = match compute_retro(repo.root(), &config, 1, now + 60) {
                Ok(retro) => retro,
                Err(err) => panic!("retro: {err}"),
            };
            let cell = &retro.matrix[0];
            assert_eq!((cell.deliveries, cell.reviewed, cell.waived), (1, 0, 1));
        });
        s.spawn(|| {
            let repo = waiver_repo("exit 0");
            let config = load_config(repo.root());

            let done = run_waived(
                repo.root(),
                &config,
                false,
                Some("gemini-4-neon"),
                "  padded  ",
            );

            assert!(done.success, "{done:?}");
            let commit = done.commit.clone().unwrap_or_default();
            assert_eq!(
                commit_trailers(&repo, &commit),
                format!("Work-Item: {ID}\nImpl-Model: gemini-4-neon\nReview-Waived: padded")
            );
        });
    });
}

/// An engaged review is resolved, never waived; and there is nothing to waive when no review is
/// required. Every case refuses in `pre_flight` (a dry run too) before the gate runs: the gate's
/// marker file is absent and nothing changed.
#[test]
#[ignore = "slow"]
fn a_waiver_is_refused_when_a_receipt_exists_or_no_review_is_required() {
    let gate = "touch gate-ran; exit 0";
    let cases: [(&str, &str, Option<ReviewVerdict>, bool); 4] = [
        (
            "an approved receipt",
            "\"docs/**\"",
            Some(ReviewVerdict::Accept),
            false,
        ),
        (
            "a blocking receipt",
            "",
            Some(ReviewVerdict::FixBeforeMerge),
            false,
        ),
        (
            "a stale receipt",
            "\"docs/**\"",
            Some(ReviewVerdict::Accept),
            true,
        ),
        ("no review required", "", None, false),
    ];
    std::thread::scope(|s| {
        for (name, required_on, verdict, edit_after) in cases {
            s.spawn(move || {
                let repo = feature_repo(&config_toml("merge", gate, required_on));
                let root = repo.root();
                if let Some(verdict) = verdict {
                    approve_with(&repo, "claude-opus", "gpt-5", verdict, 1);
                }
                if edit_after {
                    repo.write("docs/f.md", "edited after review\n");
                }
                let config = load_config(root);
                let before = state(&repo, root);

                for dry in [false, true] {
                    let report = run_waived(root, &config, dry, None, "data only");

                    assert_refused(&repo, &report, FailureReason::WaiverNotApplicable);
                    assert_eq!(report.review_waived, None, "{name}: {report:?}");
                    assert!(!root.join("gate-ran").exists(), "{name}: the gate ran");
                    assert_eq!(state(&repo, root), before, "{name}");
                }
            });
        }
    });
}

/// The reason is one non-empty line without control characters; a bad one refuses in
/// `pre_flight` before the gate, even where the waiver would otherwise apply.
#[test]
#[ignore = "slow"]
fn a_waiver_reason_that_is_not_one_clean_line_is_refused_before_the_gate() {
    let repo = waiver_repo("touch gate-ran; exit 0");
    let root = repo.root();
    let config = load_config(root);
    let before = state(&repo, root);

    for reason in [
        "",
        "  \t ",
        "first\nsecond",
        "first\r\nsecond",
        "bell\u{7}",
        "tab\there",
    ] {
        for dry in [false, true] {
            let report = run_waived(root, &config, dry, None, reason);

            assert_refused(&repo, &report, FailureReason::InvalidWaiver);
            assert!(!root.join("gate-ran").exists(), "{reason:?}: the gate ran");
            assert_eq!(state(&repo, root), before, "{reason:?}");
        }
    }
}

/// A dry run applies the waiver to the read-only steps only: success, the reason reported, no
/// gate run, no ref, index or file changed.
#[test]
#[ignore = "slow"]
fn a_dry_run_with_a_waiver_reports_it_and_changes_nothing() {
    let repo = waiver_repo("touch gate-ran; exit 0");
    let root = repo.root();
    let before = state(&repo, root);

    let report = run_waived(root, &load_config(root), true, None, "data only");

    assert!(report.success, "{report:?}");
    assert_eq!(report.review_status, Some(ReviewStatus::Required));
    assert_eq!(report.review_waived.as_deref(), Some("data only"));
    assert!(report.commit.is_none());
    assert!(!root.join("gate-ran").exists());
    assert_eq!(state(&repo, root), before);
}

/// The message check sees the exact message the commit carries, the waiver trailer included, and
/// can reject on it before the gate; the commit carries it byte for byte.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn the_message_check_sees_the_waiver_trailer_and_the_commit_carries_it_verbatim() {
    let repo = waiver_repo("touch gate-ran; exit 0");
    let root = repo.root();
    let out = TempDir::new("core-finish-check-out");
    let seen = out.path().join("stdin.txt");

    let rejecting = with_message_check(&load_config(root), REJECT_WIP);
    let refused = run_waived(root, &rejecting, false, None, "WIP shortcut");
    assert_refused(&repo, &refused, FailureReason::MessageRejected);
    assert!(!root.join("gate-ran").exists(), "the gate ran");

    // A gate that leaves the tree alone, so the delivery can go through.
    let repo = waiver_repo("exit 0");
    let recording = with_message_check(
        &load_config(repo.root()),
        &format!("cat > '{}'", seen.display()),
    );
    let done = run_waived(repo.root(), &recording, false, None, "data only");

    assert!(done.success, "{done:?}");
    let received = fs::read_to_string(&seen).unwrap_or_default();
    assert_eq!(
        received,
        format!("{MESSAGE}\n\nWork-Item: {ID}\nReview-Waived: data only\n")
    );
    let commit = done.commit.clone().unwrap_or_default();
    assert_eq!(raw_commit_message(&repo, &commit), received);
}

/// A receipt that appears while the gate runs changes the review state a waiver was accepted
/// for: the review check refuses with `review_changed` (with or without a message check), and no
/// commit carries both a waiver and review trailers.
#[cfg(unix)]
#[test]
#[ignore = "slow"]
fn a_receipt_recorded_during_the_gate_refuses_a_waived_finish_as_review_changed() {
    for with_check in [false, true] {
        let repo = waiver_repo("exit 0");
        let root = repo.root();
        // Record a receipt, keep a copy and remove it: the gate puts it back.
        assert_eq!(
            approve(&repo, "claude-opus", "gpt-5"),
            ReviewStatus::Approved
        );
        let out = TempDir::new("core-finish-check-out");
        let receipt = root.join(".git/kalibr/reviews/FEAT-1.json");
        let saved = out.path().join("receipt.json");
        assert!(fs::copy(&receipt, &saved).is_ok());
        assert!(fs::remove_file(&receipt).is_ok());
        let base = with_gate(
            &load_config(root),
            &format!("cp '{}' '{}'", saved.display(), receipt.display()),
        );
        let config = if with_check {
            with_message_check(&base, "cat > /dev/null")
        } else {
            base
        };
        let head = repo.git(&["rev-parse", "HEAD"]);
        let main = repo.git(&["rev-parse", "main"]);

        let report = run_waived(root, &config, false, None, "data only");

        assert_failed(
            &report,
            FinishStep::ReviewCheck,
            FailureReason::ReviewChanged,
        );
        let hint = report.recovery_hint.clone().unwrap_or_default();
        assert!(
            hint.contains("without `--waive-review`") && !hint.contains("message"),
            "with_check = {with_check}: {hint}"
        );
        assert_eq!(report.commit, None, "with_check = {with_check}");
        assert_eq!(report.review_waived, None);
        assert_eq!(report.gate.map(|g| g.passed), Some(true));
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.git(&["rev-parse", "main"]), main);
        assert!(root.join(ITEM).exists());
    }
}
