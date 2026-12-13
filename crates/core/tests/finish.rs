//! Real-Git scenarios for the atomic finish transaction. Pure decisions (header validation,
//! trailer-injection detection, status classification, snapshot diffing, push-outcome
//! classification, reason -> hint mapping, step order) live in the unit tests of
//! `crates/core/src/finish.rs`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use kalibr_core::config::{FinishMode, GateConfig, ProjectConfig};
use kalibr_core::error::Error;
use kalibr_core::finish::{
    FailureReason, FinishReport, FinishRequest, FinishStep, Integration, MergeIntegration,
    MergeMethod, PrIntegration, StepStatus, finish,
};
use kalibr_core::gate::{DEFAULT_TAIL_BYTES, GateOutput};
use kalibr_core::git::delivered_ids;
use kalibr_core::review::{ReviewInput, ReviewStatus, ReviewVerdict, record_review};
use kalibr_core::work_item::Board;

mod common;

use common::{TempDir, TempRepo, git_command};

const ID: &str = "FEAT-1";
const MESSAGE: &str = "feat(core): deliver the feature";
const CORE_GLOB: &str = "\"crates/core/**\"";

fn config_toml(mode: &str, gate: &str, required_on: &str) -> String {
    format!(
        "work_items_dir = \"docs/work-items\"\ntrailer = \"Work-Item\"\nbase_branch = \"main\"\n\
         finish_mode = \"{mode}\"\n\n[gate]\ncommand = \"{gate}\"\n\n\
         [review]\ncross_family = true\nrequired_on = [{required_on}]\n"
    )
}

fn numbered_lines(prefix: &str) -> String {
    (1..=30).map(|n| format!("{prefix} {n}\n")).collect()
}

/// Stage everything and commit: two git processes (`commit_all` also reads the new id).
fn commit_quiet(repo: &TempRepo, message: &str) {
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", message]);
}

/// `main` with the config, the open item `FEAT-1`, a 30-line `crates/core/a.rs` and `docs/x.md`.
fn base_repo(config: &str) -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config(config);
    repo.write_item(ID, "", "Body\n");
    repo.write("crates/core/a.rs", &numbered_lines("line"));
    repo.write("docs/x.md", "doc\n");
    commit_quiet(&repo, "chore: base");
    repo
}

/// `base_repo` on branch `feature` with one extra commit (`docs/f.md`); `main` is not
/// checked out anywhere.
fn feature_repo(config: &str) -> TempRepo {
    let repo = base_repo(config);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("docs/f.md", "feature\n");
    commit_quiet(&repo, "feat(core): work on the feature");
    repo
}

/// `feature_repo` whose branch also changes a path the review policy covers.
fn review_repo(mode: &str, gate: &str) -> TempRepo {
    let repo = feature_repo(&config_toml(mode, gate, CORE_GLOB));
    repo.write("crates/core/a.rs", &numbered_lines("changed"));
    commit_quiet(&repo, "feat(core): touch the contract");
    repo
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
    dry_run: bool,
) -> FinishReport {
    let request = FinishRequest {
        work_item_id: id,
        message,
        dry_run,
    };
    let output = GateOutput::Capture {
        tail_bytes: DEFAULT_TAIL_BYTES,
    };
    match finish(root, config, &request, output) {
        Ok(report) => report,
        Err(err) => panic!("finish returned an error: {err}"),
    }
}

fn run_in(root: &Path, dry_run: bool, message: &str) -> FinishReport {
    run_with(root, &load_config(root), ID, message, dry_run)
}

#[cfg(unix)]
fn run(repo: &TempRepo) -> FinishReport {
    run_in(repo.root(), false, MESSAGE)
}

fn statuses(report: &FinishReport) -> Vec<StepStatus> {
    report.steps.iter().map(|s| s.status).collect()
}

fn git_path(repo: &TempRepo, name: &str) -> PathBuf {
    repo.root()
        .join(repo.git(&["rev-parse", "--git-path", name]))
}

/// Everything a failed finish must leave exactly as it was.
#[derive(Debug, PartialEq, Eq)]
struct State {
    refs: String,
    /// `status --porcelain=v2 --branch`: HEAD, its object id, staged, unstaged and untracked.
    status: String,
    markers: Vec<String>,
    item: Option<String>,
}

const MARKERS: [&str; 7] = [
    "rebase-merge",
    "rebase-apply",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "sequencer",
];

/// Two git processes: refs and status (HEAD included).
fn state_of(root: &Path) -> State {
    let git = |args: &[&str]| -> String {
        let out = git_command()
            .args(["-c", "core.fsmonitor=false", "-C"])
            .arg(root)
            .args(args)
            .output();
        match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
            other => panic!("git {args:?} failed: {other:?}"),
        }
    };
    let refs = git(&["for-each-ref", "--format=%(refname) %(objectname)"]);
    let status = git(&[
        "status",
        "--porcelain=v2",
        "--branch",
        "--untracked-files=all",
    ]);
    // `.git` is a directory, or a `gitdir: <path>` file in a linked worktree.
    let dot_git = root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let text = fs::read_to_string(&dot_git).unwrap_or_default();
        PathBuf::from(text.trim().trim_start_matches("gitdir:").trim())
    };
    State {
        refs,
        status,
        markers: MARKERS
            .iter()
            .filter(|m| git_dir.join(m).exists())
            .map(|m| (*m).to_string())
            .collect(),
        item: fs::read_to_string(root.join(format!("docs/work-items/{ID}.md"))).ok(),
    }
}

/// A failed finish changed nothing: refs, HEAD, index, status and the item are as before and no
/// operation marker exists.
fn assert_unchanged(root: &Path, before: &State, what: &str) {
    let after = state_of(root);
    assert_eq!(&after, before, "{what}: the repository changed");
    assert!(after.markers.is_empty(), "{what}: {:?}", after.markers);
    assert!(after.item.is_some(), "{what}: the item file is missing");
}

fn assert_failed(report: &FinishReport, step: FinishStep, reason: FailureReason) {
    assert!(!report.success, "{report:?}");
    assert_eq!(report.failed_step, Some(step), "{report:?}");
    assert_eq!(report.reason, Some(reason), "{report:?}");
    assert!(
        report
            .recovery_hint
            .as_deref()
            .is_some_and(|h| !h.is_empty()),
        "{report:?}"
    );
}

/// `finish` fails at `PreFlight` with `reason`: every later step is `not_run`, nothing ran.
fn assert_preflight_failure(report: &FinishReport, reason: FailureReason, what: &str) {
    assert_failed(report, FinishStep::PreFlight, reason);
    assert_eq!(report.steps[0].status, StepStatus::Failed, "{what}");
    assert!(
        report.steps[1..]
            .iter()
            .all(|s| s.status == StepStatus::NotRun),
        "{what}"
    );
    assert!(report.gate.is_none() && report.commit.is_none(), "{what}");
}

fn open_item_ids(root: &Path) -> Vec<String> {
    match Board::load(root, &load_config(root)) {
        Ok(board) => board.items.into_iter().map(|i| i.meta.id).collect(),
        Err(err) => panic!("board: {err}"),
    }
}

/// The finish commit has exactly one parent, only the item removed, the header unchanged and
/// the `Work-Item` trailer exactly `[ID]`: two git processes.
fn assert_finish_commit(repo: &TempRepo, commit: &str, parent: &str, header: &str, id: &str) {
    let shown = repo.git(&[
        "log",
        "-1",
        "--encoding=UTF-8",
        "--format=%P%n%s%n%(trailers:key=Work-Item,valueonly)",
        commit,
    ]);
    assert_eq!(shown, format!("{parent}\n{header}\n{id}"));
    assert_eq!(
        repo.git(&[
            "diff-tree",
            "-r",
            "--name-status",
            "--no-renames",
            parent,
            commit
        ]),
        format!("D\tdocs/work-items/{id}.md")
    );
}

fn assert_delivered(root: &Path, id: &str) {
    let delivered = delivered_ids(root, "Work-Item");
    assert!(
        delivered.as_ref().is_ok_and(|ids| ids.contains(id)),
        "{id} not delivered: {delivered:?}"
    );
    assert!(
        !open_item_ids(root).iter().any(|open| open == id),
        "{id} still open"
    );
}

/// Record an accepting receipt. `None` is the default base, exactly as `kalibr review record`
/// without `--base`.
fn approve(repo: &TempRepo, base: Option<&str>) {
    let config = load_config(repo.root());
    let input = ReviewInput {
        impl_model: "claude-opus".to_string(),
        reviewer_model: "gpt-5".to_string(),
        verdict: ReviewVerdict::Accept,
        rounds: 1,
        summary: String::new(),
    };
    match record_review(repo.root(), &config, ID, input, base) {
        Ok(report) => assert_eq!(report.status, ReviewStatus::Approved),
        Err(err) => panic!("record: {err}"),
    }
}

fn bare_remote() -> TempDir {
    let dir = TempDir::new("kalibr-core-finish-remote");
    let out = git_command()
        .args(["init", "-q", "--bare", "-b", "main", "--template="])
        .arg(dir.path())
        .output();
    assert!(
        out.is_ok_and(|o| o.status.success()),
        "git init --bare failed"
    );
    dir
}

fn remote_git(remote: &TempDir, args: &[&str]) -> String {
    let out = git_command()
        .arg("--git-dir")
        .arg(remote.path())
        .args(args)
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        other => panic!("remote git {args:?} failed: {other:?}"),
    }
}

#[cfg(unix)]
fn make_executable(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    assert!(fs::write(path, script).is_ok());
    assert!(fs::set_permissions(path, fs::Permissions::from_mode(0o755)).is_ok());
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

/// Refs, with the symref column: one git process.
fn refs_of(root: &Path) -> String {
    let out = git_command()
        .arg("-C")
        .arg(root)
        .args(["for-each-ref", "--format=%(refname) %(objectname)"])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        other => panic!("for-each-ref failed: {other:?}"),
    }
}

/// Run `git` in `dir` with an identity (for worktrees and nested repositories that do not
/// share the fixture's configuration).
fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = git_command()
        .args([
            "-c",
            "user.name=Kalibr Test",
            "-c",
            "user.email=t@example.invalid",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        other => panic!("git {args:?} failed in {}: {other:?}", dir.display()),
    }
}

fn write_file(path: &Path, text: &str) {
    assert!(path.parent().is_some_and(|p| fs::create_dir_all(p).is_ok()));
    assert!(fs::write(path, text).is_ok(), "{}", path.display());
}

/// A remote `pre-receive` hook: it runs while `git push` is in progress, after finish moved the
/// local branch, so it can play the part of a concurrent writer in the local repository.
#[cfg(unix)]
fn install_pre_receive(remote: &TempDir, body: &str) {
    let hooks = remote.path().join("hooks");
    assert!(fs::create_dir_all(&hooks).is_ok());
    make_executable(
        &hooks.join("pre-receive"),
        &format!(
            "#!/bin/sh\nunset GIT_DIR GIT_QUARANTINE_PATH GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES\n{body}\n"
        ),
    );
}

/// The bytes of the index and of every reflog, and every loose-object path.
fn raw_git_state(root: &Path) -> (Vec<u8>, BTreeMap<String, Vec<u8>>, Vec<String>) {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, base, out);
                } else {
                    out.push(
                        path.strip_prefix(base)
                            .map(Path::to_path_buf)
                            .unwrap_or(path),
                    );
                }
            }
        }
    }
    let git_dir = root.join(".git");
    let index = fs::read(git_dir.join("index")).unwrap_or_default();
    let mut logs = Vec::new();
    walk(&git_dir.join("logs"), &git_dir, &mut logs);
    let logs = logs
        .into_iter()
        .map(|rel| {
            let bytes = fs::read(git_dir.join(&rel)).unwrap_or_default();
            (rel.to_string_lossy().into_owned(), bytes)
        })
        .collect();
    let mut objects = Vec::new();
    walk(&git_dir.join("objects"), &git_dir, &mut objects);
    let mut objects: Vec<String> = objects
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    objects.sort();
    (index, logs, objects)
}

// ---------------------------------------------------------------------------------------------
// PreFlight
// ---------------------------------------------------------------------------------------------

/// `feature` one commit ahead of `main` (tagged `v1.0` at HEAD), its config and its state.
struct Preflight {
    repo: TempRepo,
    config: ProjectConfig,
    before: State,
}

impl Preflight {
    fn new() -> Self {
        let repo = feature_repo(&config_toml("merge", "exit 0", ""));
        let config = load_config(repo.root());
        repo.git(&["tag", "v1.0", "HEAD"]);
        let before = state_of(repo.root());
        Self {
            repo,
            config,
            before,
        }
    }

    /// Finish with `config` fails at `PreFlight` with `reason`.
    fn check(
        &self,
        config: &ProjectConfig,
        id: &str,
        message: &str,
        reason: FailureReason,
        what: &str,
    ) -> FinishReport {
        let report = run_with(self.repo.root(), config, id, message, false);
        assert_preflight_failure(&report, reason, what);
        report
    }

    fn plain(&self, reason: FailureReason, what: &str) -> FinishReport {
        self.check(&self.config, ID, MESSAGE, reason, what)
    }

    /// `unsupported_repository`, and the message names `expected`.
    fn unsupported(&self, what: &str, expected: &str) {
        let report = self.plain(FailureReason::UnsupportedRepository, what);
        assert!(
            report.message.contains(expected),
            "{what}: {}",
            report.message
        );
    }
}

#[test]
fn preflight_refuses_a_bad_message_gate_item_base_dirty_tree_and_operation() {
    let Preflight {
        repo,
        config,
        before,
    } = Preflight::new();
    let root = repo.root();
    let pf = |reason, what: &str| {
        let report = run_with(root, &config, ID, MESSAGE, false);
        assert_preflight_failure(&report, reason, what);
        report
    };
    let check = |config: &ProjectConfig, id: &str, message: &str, reason, what: &str| {
        let report = run_with(root, config, id, message, false);
        assert_preflight_failure(&report, reason, what);
        report
    };
    // Wiring of the pure checks (their matrices are unit tests): message, injected trailer
    // (with the leading-whitespace lookalike), gate, item.
    check(
        &config,
        ID,
        "deliver the feature",
        FailureReason::InvalidMessage,
        "header",
    );
    check(
        &config,
        ID,
        "feat(core): x\n\n Work-Item: B",
        FailureReason::TrailerInMessage,
        "lookalike",
    );
    check(
        &with_no_gate(&config),
        ID,
        MESSAGE,
        FailureReason::GateNotConfigured,
        "no gate",
    );
    let report = check(
        &config,
        "NOPE-1",
        MESSAGE,
        FailureReason::WorkItemUnavailable,
        "item",
    );
    assert!(report.message.contains("NOPE-1"), "{}", report.message);

    // Wiring of the base check (the spelling matrix is the unit test
    // `the_base_must_be_spelled_as_exactly_one_local_branch`): a tag is not a branch.
    let tagged = ProjectConfig {
        base_branch: "v1.0".to_string(),
        ..config.clone()
    };
    check(
        &tagged,
        ID,
        MESSAGE,
        FailureReason::BaseNotLocalBranch,
        "tag",
    );

    // A dirty tree (a dry run runs the same PreFlight: `FinishStep::runs_in_dry_run`).
    repo.write("scratch.txt", "x\n");
    let report = pf(FailureReason::DirtyWorkingTree, "untracked");
    assert!(report.message.contains("scratch.txt"), "{}", report.message);
    fs::remove_file(root.join("scratch.txt")).ok();

    // An operation in progress (located through `--git-path`).
    let merge_head = git_path(&repo, "MERGE_HEAD");
    write_file(&merge_head, "x\n");
    let report = pf(FailureReason::OperationInProgress, "MERGE_HEAD");
    assert!(report.message.contains("MERGE_HEAD"), "{}", report.message);
    fs::remove_file(&merge_head).ok();
    assert_unchanged(root, &before, "after the preflight refusals");
}

#[test]
fn preflight_refuses_each_unsupported_repository_feature_and_changes_nothing() {
    let pf = Preflight::new();
    let (repo, root, config) = (&pf.repo, pf.repo.root(), &pf.config);
    let unsupported = |what: &str, expected: &str| pf.unsupported(what, expected);
    let check = |config: &ProjectConfig, id: &str, message: &str, reason, what: &str| {
        pf.check(config, id, message, reason, what)
    };
    // Unsupported repository features, each named precisely and undone afterwards.
    repo.git(&["replace", "HEAD~1", "HEAD"]);
    unsupported("replace ref", "replacement refs are active");
    repo.git(&["replace", "-d", "HEAD~1"]);
    repo.git(&["update-index", "--assume-unchanged", "docs/x.md"]);
    unsupported("assume-unchanged", "docs/x.md (assume-unchanged)");
    repo.git(&["update-index", "--no-assume-unchanged", "docs/x.md"]);
    let grafts = git_path(repo, "info/grafts");
    write_file(
        &grafts,
        &format!(
            "{} {}\n",
            repo.git(&["rev-parse", "HEAD"]),
            repo.git(&["rev-parse", "main"])
        ),
    );
    unsupported("grafts", "graft file");
    fs::remove_file(&grafts).ok();
    repo.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
    let aliased = ProjectConfig {
        base_branch: "alias".to_string(),
        ..config.clone()
    };
    let report = check(
        &aliased,
        ID,
        MESSAGE,
        FailureReason::UnsupportedRepository,
        "symbolic base",
    );
    assert!(
        report.message.contains("is a symbolic ref"),
        "{}",
        report.message
    );
    repo.git(&["symbolic-ref", "--delete", "refs/heads/alias"]);
    repo.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/feature"]);
    repo.git(&["symbolic-ref", "HEAD", "refs/heads/alias"]);
    unsupported("symbolic current branch", "current branch");
    repo.git(&["symbolic-ref", "HEAD", "refs/heads/feature"]);
    repo.git(&["symbolic-ref", "--delete", "refs/heads/alias"]);
    // The branch is held by another worktree too: finish only moves a branch it holds alone.
    let other = TempDir::new("kalibr-core-finish-holder");
    let other_path = other.path().join("second");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-f",
        &other_path.to_string_lossy(),
        "feature",
    ]);
    unsupported(
        "feature held elsewhere",
        "also checked out in 1 other worktree",
    );
    repo.git(&[
        "worktree",
        "remove",
        "--force",
        &other_path.to_string_lossy(),
    ]);
    assert_unchanged(root, &pf.before, "after the preflight refusals");
}

#[test]
fn preflight_refuses_history_shapes_a_gitlink_and_a_detached_head() {
    let pf = Preflight::new();
    let (repo, root, config) = (&pf.repo, pf.repo.root(), &pf.config);
    let plain = |reason, what: &str| pf.plain(reason, what);
    let unsupported = |what: &str, expected: &str| pf.unsupported(what, expected);
    // History shapes finish never rewrites: a merge commit that is not on the base, a base that
    // moved ahead. Both are refused, never rebased.
    let feature_tip = repo.git(&["rev-parse", "refs/heads/feature"]);
    let main_tip = repo.git(&["rev-parse", "refs/heads/main"]);
    let commit_tree = |tree: &str, parents: &[&str]| {
        let mut args = vec!["commit-tree", tree, "-m", "chore: synthetic"];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        repo.git(&args)
    };
    let side = commit_tree("main^{tree}", &[&main_tip]);
    let merged = commit_tree("feature^{tree}", &[&feature_tip, &side]);
    repo.git(&["update-ref", "refs/heads/feature", &merged, &feature_tip]);
    plain(FailureReason::MergeCommitsInBranch, "merge commit");
    repo.git(&["update-ref", "refs/heads/feature", &feature_tip, &merged]);
    repo.git(&["update-ref", "refs/heads/main", &side, &main_tip]);
    let report = plain(FailureReason::BehindBase, "behind");
    let hint = report.recovery_hint.unwrap_or_default();
    assert!(hint.contains("git rebase refs/heads/main"), "{hint}");
    assert!(hint.contains("re-run the gate and the review"), "{hint}");
    repo.git(&["update-ref", "refs/heads/main", &main_tip, &side]);
    assert_unchanged(root, &pf.before, "after the history refusals");

    // A submodule change is never emulated, whatever `submodule.<name>.ignore` says.
    let nested = root.join("vendor/sub");
    assert!(fs::create_dir_all(&nested).is_ok());
    git_in(&nested, &["init", "-q"]);
    git_in(&nested, &["commit", "-q", "--allow-empty", "-m", "nested"]);
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!(
            "160000,{},vendor/sub",
            git_in(&nested, &["rev-parse", "HEAD"])
        ),
    ]);
    repo.git(&["commit", "-q", "-m", "feat(core): add a submodule"]);
    repo.git(&["config", "submodule.vendor/sub.ignore", "all"]);
    unsupported("gitlink", "vendor/sub");

    // Detached HEAD, last because it changes HEAD.
    repo.git(&["checkout", "-q", "--detach"]);
    let report = plain(FailureReason::HeadUnavailable, "detached");
    assert!(report.message.contains("detached"), "{}", report.message);

    // A subdirectory is not a worktree root: an error before the state machine starts.
    let sub = finish(
        &root.join("docs"),
        config,
        &FinishRequest {
            work_item_id: ID,
            message: MESSAGE,
            dry_run: false,
        },
        GateOutput::Inherit,
    );
    assert!(matches!(sub, Err(Error::Git { .. })), "{sub:?}");
}

fn with_no_gate(config: &ProjectConfig) -> ProjectConfig {
    ProjectConfig {
        gate: None,
        ..config.clone()
    }
}

#[test]
fn errors_are_reserved_for_what_prevents_the_state_machine_from_starting() {
    let request = FinishRequest {
        work_item_id: ID,
        message: MESSAGE,
        dry_run: false,
    };
    let plain = TempDir::new("kalibr-core-finish-norepo");
    let not_a_repo = finish(
        plain.path(),
        &ProjectConfig::default(),
        &request,
        GateOutput::Inherit,
    );
    assert!(
        matches!(not_a_repo, Err(Error::Git { .. })),
        "{not_a_repo:?}"
    );
    let bad_trailer = ProjectConfig {
        trailer: "Work Item".to_string(),
        ..ProjectConfig::default()
    };
    let invalid = finish(plain.path(), &bad_trailer, &request, GateOutput::Inherit);
    assert!(
        matches!(invalid, Err(Error::InvalidConfig { .. })),
        "{invalid:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Gate, commit and ref failures
// ---------------------------------------------------------------------------------------------

#[test]
fn a_failing_gate_a_locked_base_and_a_failing_commit_change_nothing() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let config = load_config(root);
    let before = state_of(root);

    // A failing gate keeps its report.
    let report = run_with(root, &with_gate(&config, "exit 1"), ID, MESSAGE, false);
    assert_failed(&report, FinishStep::Gate, FailureReason::GateFailed);
    assert_eq!(
        statuses(&report),
        [
            StepStatus::Done,
            StepStatus::Failed,
            StepStatus::NotRun,
            StepStatus::NotRun,
            StepStatus::NotRun
        ]
    );
    assert!(
        report
            .gate
            .as_ref()
            .is_some_and(|g| !g.passed && g.exit_code == Some(1))
    );
    assert!(
        !report.message.contains("also changed"),
        "{}",
        report.message
    );

    // The base cannot be locked: the two moves are ONE transaction, so the feature branch
    // never moved either and there is nothing to roll back.
    let lock = git_path(&repo, "refs/heads/main.lock");
    write_file(&lock, "");
    let report = run_in(root, false, MESSAGE);
    assert_failed(
        &report,
        FinishStep::Integrate,
        FailureReason::RefUpdateFailed,
    );
    assert_eq!(report.steps[4].status, StepStatus::Failed, "{report:?}");
    assert!(
        report.message.contains("refs/heads/main"),
        "{}",
        report.message
    );
    fs::remove_file(&lock).ok();
    assert_eq!(
        refs_of(root),
        before.refs,
        "no ref moved, not even the feature branch"
    );

    // `commit-tree` refuses an empty author name: no ref, index or file changed.
    repo.git(&["config", "user.name", ""]);
    let report = run_in(root, false, MESSAGE);
    assert_failed(&report, FinishStep::Commit, FailureReason::CommitFailed);
    assert_eq!(
        (report.commit.clone(), report.steps[4].status),
        (None, StepStatus::NotRun)
    );
    assert_unchanged(root, &before, "failed gate, lock and commit");
}

#[test]
#[cfg(unix)]
fn a_gate_that_changes_the_repository_is_named_even_when_it_fails() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let root = repo.root();
    let config = load_config(root);
    let before = state_of(root);
    let main_before = repo.git(&["rev-parse", "refs/heads/main"]);
    // One category per case (the matrix of categories is `snapshot_differences`' unit test):
    // `(script, reason, must name, must not name)`.
    let cases = [
        (
            "git update-ref refs/heads/main refs/heads/feature",
            FailureReason::GateSideEffects,
            &["refs changed", "~refs/heads/main"][..],
            &["untracked", "configuration", "checked-out branch"][..],
        ),
        (
            "echo junk > junk.txt",
            FailureReason::GateSideEffects,
            &["untracked files: junk.txt"][..],
            &["refs changed", "configuration"][..],
        ),
        // A failing gate that also dirtied the tree is `gate_failed`, with the changes named.
        (
            "echo junk > junk.txt; exit 1",
            FailureReason::GateFailed,
            &["also changed the repository", "untracked files: junk.txt"][..],
            &["refs changed"][..],
        ),
    ];
    for (script, reason, expected, forbidden) in cases {
        let report = run_with(root, &with_gate(&config, script), ID, MESSAGE, false);

        assert_failed(&report, FinishStep::Gate, reason);
        for text in expected {
            assert!(
                report.message.contains(text),
                "{script}: {}",
                report.message
            );
        }
        for text in forbidden {
            assert!(
                !report.message.contains(text),
                "{script}: `{text}` in {}",
                report.message
            );
        }
        assert_eq!(report.commit, None, "{script}");
        assert_eq!(report.steps[2].status, StepStatus::NotRun, "{script}");
        // Undo what the gate did.
        repo.git(&["update-ref", "refs/heads/main", &main_before]);
        fs::remove_file(root.join("junk.txt")).ok();
    }
    assert_unchanged(root, &before, "after the side-effecting gates");
}

#[test]
#[cfg(unix)]
fn a_sync_that_fails_and_cannot_be_undone_is_reported_with_a_repair_that_works_verbatim() {
    use std::os::unix::fs::PermissionsExt;
    // `read-tree -u` only warns when it cannot unlink the item from a read-only directory: the
    // delivery verification must notice, and the guarded rollback must refuse to force.
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    let before = state_of(repo.root());
    let tip = repo.git(&["rev-parse", "HEAD"]);
    let dir = repo.root().join("docs/work-items");
    let _restore = Restore(dir.clone());
    assert!(fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).is_ok());
    if fs::write(dir.join("probe"), "").is_ok() {
        // Root ignores directory permissions: nothing to inject.
        let _ = fs::remove_file(dir.join("probe"));
        return;
    }

    let report = run(&repo);

    assert_failed(
        &report,
        FinishStep::Integrate,
        FailureReason::RollbackFailed,
    );
    assert_eq!(report.steps[4].status, StepStatus::Failed, "{report:?}");
    // The cause is named, and so are the paths the guarded restore refused to overwrite.
    assert!(
        report.message.contains("still exists"),
        "{}",
        report.message
    );
    assert!(report.message.contains("FEAT-1.md"), "{}", report.message);
    assert!(!report.message.contains("--reset"), "{}", report.message);
    // No ref references the commit any more, so it is not reported.
    assert_eq!(report.commit, None, "{report:?}");
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(!hint.contains("restored and verified"), "{hint}");
    assert!(!hint.contains("update-ref"), "{hint}");
    assert!(
        !hint.contains("--hard") && !hint.contains("--reset"),
        "{hint}"
    );
    assert_eq!(repo.git(&["rev-parse", "refs/heads/feature"]), tip);
    // Run the printed repair sequence exactly as printed.
    let Some((_, commands)) = hint.split_once("Commands: ") else {
        panic!("no repair commands in: {hint}");
    };
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(commands)
        .output();
    assert!(
        out.is_ok_and(|o| o.status.success()),
        "the repair failed: {commands}"
    );
    assert_unchanged(repo.root(), &before, "after the printed repair");
}

// ---------------------------------------------------------------------------------------------
// Successes
// ---------------------------------------------------------------------------------------------

#[test]
fn merge_mode_builds_one_plumbing_commit_and_moves_both_branches_in_one_transaction() {
    let repo = feature_repo(&config_toml("merge", "exit 0", ""));
    #[cfg(unix)]
    {
        repo.write_item("X*", "", "glob\n");
        repo.write_item("X1", "", "neighbour\n");
        commit_quiet(&repo, "docs(backlog): add items");
    }

    // A glob character in an ID is a file name: only that exact file goes.
    #[cfg(unix)]
    {
        let config = load_config(repo.root());
        let report = run_with(repo.root(), &config, "X*", MESSAGE, false);
        assert!(report.success, "{report:?}");
        let ids = open_item_ids(repo.root());
        assert!(
            ids.contains(&"X1".to_string()),
            "neighbour removed: {ids:?}"
        );
        assert!(!ids.contains(&"X*".to_string()), "{ids:?}");
        assert_eq!(
            repo.git(&["diff-tree", "-r", "--name-only", "HEAD~1", "HEAD"]),
            "docs/work-items/X*.md"
        );
    }

    // Settings that bend `merge`, `commit` and trailers, an encoding that would re-encode the
    // message, a signing request, and a tag that shadows the base name.
    let feature_tip = repo.git(&["rev-parse", "HEAD"]);
    let main_tip = repo.git(&["rev-parse", "refs/heads/main"]);
    repo.git(&["config", "branch.main.mergeOptions", "--squash"]);
    repo.git(&["config", "trailer.Work-Item.ifmissing", "doNothing"]);
    repo.git(&["config", "i18n.commitEncoding", "ISO-8859-1"]);
    repo.git(&["config", "commit.gpgSign", "true"]);
    repo.git(&["config", "gpg.program", "kalibr-no-such-gpg-program"]);
    repo.git(&["tag", "main", &feature_tip]);
    // Hooks and an fsmonitor program that would leave a sentinel if anything ran them.
    #[cfg(unix)]
    let sentinel = {
        let outside = repo
            .root()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let sentinel = outside.join("hook-ran");
        let script = format!(
            "#!/bin/sh\necho \"$0 $*\" >> '{}'\nexit 0\n",
            sentinel.display()
        );
        let strip = format!(
            "#!/bin/sh\necho \"$0 $*\" >> '{}'\nsed -i.bak '/^Work-Item:/d' \"$1\"\nexit 0\n",
            sentinel.display()
        );
        for (name, body) in [
            ("commit-msg", &strip),
            ("pre-commit", &script),
            ("post-commit", &script),
            ("reference-transaction", &script),
            ("post-checkout", &script),
            ("post-merge", &script),
        ] {
            make_executable(&outside.join("hooks").join(name), body);
        }
        let monitor = outside.join("fsmonitor");
        make_executable(&monitor, &script);
        repo.git(&["config", "core.fsmonitor", &monitor.to_string_lossy()]);
        sentinel
    };
    let header = "feat(core): café";

    let report = run_in(repo.root(), false, header);

    // Checked first: the assertions below run git themselves, which would trigger fsmonitor.
    #[cfg(unix)]
    assert!(
        !sentinel.exists(),
        "a hook or fsmonitor program ran: {}",
        fs::read_to_string(&sentinel).unwrap_or_default()
    );
    assert!(report.success, "{report:?}");
    assert_eq!(report.mode, FinishMode::Merge);
    assert_eq!((report.failed_step, report.reason), (None, None));
    assert_eq!(report.recovery_hint, None);
    assert_eq!(report.review_status, Some(ReviewStatus::NotRequired));
    assert_eq!(
        report.steps.iter().map(|s| s.step).collect::<Vec<_>>(),
        FinishStep::ALL.to_vec()
    );
    assert!(
        report.steps.iter().all(|s| s.status == StepStatus::Done),
        "{:?}",
        report.steps
    );
    assert!(report.gate.as_ref().is_some_and(|g| g.passed));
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
            previous_base: Some(main_tip),
        }))
    );
    assert_finish_commit(&repo, &commit, &feature_tip, header, ID);
    // `main` is the branch that moved (not the tag), unsquashed, and the reflog names finish.
    assert_eq!(
        repo.git(&[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads/"
        ]),
        format!("refs/heads/feature {commit}\nrefs/heads/main {commit}")
    );
    assert_eq!(repo.git(&["rev-parse", "refs/tags/main"]), feature_tip);
    assert_eq!(
        repo.git(&["rev-list", "--merges", "--count", "refs/heads/main"]),
        "0"
    );
    assert_eq!(
        repo.git(&["reflog", "-1", "--format=%gs", "refs/heads/main"]),
        format!("kalibr finish {ID}")
    );
    // UTF-8 bytes, no `encoding` header, no signature: the commit is exactly as built.
    let raw = repo.git(&["cat-file", "commit", &commit]);
    assert!(raw.contains("café"), "{raw}");
    assert!(
        !raw.contains("\nencoding ") && !raw.contains("gpgsig"),
        "{raw}"
    );
    // This worktree was synced: item gone from the index and the disk, tree clean.
    assert_eq!(
        repo.git(&["status", "--porcelain", "--untracked-files=all"]),
        ""
    );
    assert_delivered(repo.root(), ID);
}

// ---------------------------------------------------------------------------------------------
// The base branch checked out in another worktree
// ---------------------------------------------------------------------------------------------

/// Run finish from `wt`, expect an `Integrate` failure with `reason`, an untouched `wt` and no
/// ref that references the commit.
fn assert_integrate_refused(wt: &Path, reason: FailureReason, what: &str) -> FinishReport {
    let before = state_of(wt);
    let report = run_in(wt, false, MESSAGE);
    assert_failed(&report, FinishStep::Integrate, reason);
    assert_eq!(report.integration, None, "{what}");
    assert_eq!(
        report.commit, None,
        "{what}: no ref may reference the commit"
    );
    assert_eq!(report.steps[4].status, StepStatus::Failed, "{what}");
    assert_unchanged(wt, &before, what);
    report
}

/// `main` checked out in the repository root, `feature` checked out in a linked worktree whose
/// commit adds files, replaces the directory `folder` by a file, renames `code` to `CODE` and
/// swaps `cdir/a` for `CDIR/secret`.
struct BaseWorktree {
    repo: TempRepo,
    _holder: TempDir,
    wt: PathBuf,
}

fn base_worktree() -> BaseWorktree {
    base_worktree_with(&[])
}

/// [`base_worktree`] whose feature commit also adds the given (otherwise empty) files.
fn base_worktree_with(extra: &[&str]) -> BaseWorktree {
    // Six git processes: init, add + commit, worktree add, add + commit.
    let repo = TempRepo::new();
    repo.write_config(&config_toml("merge", "exit 0", ""));
    repo.write_item(ID, "", "Body\n");
    repo.write_item("FEAT-2", "", "Body\n");
    repo.write("docs/x.md", "doc\n");
    repo.write("folder/a", "tracked\n");
    repo.write("code/x.rs", "fn x() {}\n");
    repo.write("cdir/a", "tracked\n");
    repo.write(".gitattributes", "docs/f.md filter=mark\n");
    commit_quiet(&repo, "chore: base");
    let holder = TempDir::new("kalibr-core-finish-wt");
    let wt = holder.path().join("feature");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feature",
        &wt.to_string_lossy(),
        "main",
    ]);
    // The feature commit adds files and replaces the directory `folder` by a file...
    for (rel, text) in [
        ("docs/f.md", "feature\n"),
        ("deep/g.md", "g\n"),
        ("lnk/h.md", "h\n"),
    ] {
        write_file(&wt.join(rel), text);
    }
    for rel in extra {
        write_file(&wt.join(rel), "incoming\n");
    }
    assert!(fs::remove_dir_all(wt.join("folder")).is_ok());
    write_file(&wt.join("folder"), "now a file\n");
    // ...renames `code` to `CODE` (a case-only rename is a rename, not a collision with the
    // old entry)...
    assert!(fs::rename(wt.join("code"), wt.join("code-tmp")).is_ok());
    assert!(fs::rename(wt.join("code-tmp"), wt.join("CODE")).is_ok());
    // ...and swaps `cdir/a` for `CDIR/secret`: one entry on a disk that folds case.
    assert!(fs::remove_dir_all(wt.join("cdir")).is_ok());
    write_file(&wt.join("CDIR/secret"), "incoming\n");
    git_in(&wt, &["add", "-A"]);
    git_in(
        &wt,
        &["commit", "-q", "-m", "feat(core): work on the feature"],
    );
    BaseWorktree {
        repo,
        _holder: holder,
        wt,
    }
}

/// The base worktree (the repository root) with the feature worktree ready to finish: no ref
/// may move while finish refuses, and the item stays.
fn refused_base_worktree(
    reason: FailureReason,
    what: &str,
    prepare: impl FnOnce(&BaseWorktree),
) -> (BaseWorktree, FinishReport) {
    let fixture = base_worktree();
    let refs_before = refs_of(fixture.repo.root());
    prepare(&fixture);
    let report = assert_integrate_refused(&fixture.wt, reason, what);
    assert_eq!(
        refs_of(fixture.repo.root()),
        refs_before,
        "{what}: no ref ever moved"
    );
    (fixture, report)
}

#[test]
fn ignored_contents_of_a_directory_the_incoming_tree_replaces_by_a_file_are_protected() {
    let (fixture, report) =
        refused_base_worktree(FailureReason::IntegrateTargetCollision, "dir->file", |f| {
            write_file(&git_path(&f.repo, "info/exclude"), "folder/secret\n");
            write_file(
                &f.repo.root().join("folder/secret"),
                "ignored but precious\n",
            );
        });
    assert!(
        report
            .message
            .contains("`folder/secret` is not tracked and would be deleted with `folder`"),
        "{}",
        report.message
    );
    assert_eq!(
        fs::read_to_string(fixture.repo.root().join("folder/secret"))
            .ok()
            .as_deref(),
        Some("ignored but precious\n")
    );
}

#[test]
fn an_ignored_file_behind_a_letter_case_alias_is_protected() {
    // On a disk that ignores letter case `CDIR/secret` is `cdir/secret`: the ignored file there
    // is not a tracked entry this change removes, so it would be overwritten.
    if !names_alias_each_other("cdir", "CDIR") {
        eprintln!("skipped: this filesystem does not fold letter case");
        return;
    }
    let (fixture, report) =
        refused_base_worktree(FailureReason::IntegrateTargetCollision, "case alias", |f| {
            write_file(&git_path(&f.repo, "info/exclude"), "cdir/secret\n");
            write_file(&f.repo.root().join("cdir/secret"), "mine\n");
        });
    assert!(
        report.message.contains("`cdir/secret` is not tracked"),
        "{}",
        report.message
    );
    assert_eq!(
        fs::read_to_string(fixture.repo.root().join("cdir/secret"))
            .ok()
            .as_deref(),
        Some("mine\n")
    );
}

#[test]
fn a_modified_tracked_file_in_the_base_worktree_refuses_the_integration() {
    let (_fixture, report) =
        refused_base_worktree(FailureReason::IntegrateTargetDirty, "dirty base", |f| {
            write_file(&f.repo.root().join("docs/x.md"), "edited\n")
        });
    assert!(report.message.contains("docs/x.md"), "{}", report.message);
}

#[test]
fn a_base_branch_being_rebased_in_a_detached_worktree_refuses_the_integration() {
    // `head-name` says the detached worktree is rebasing the base branch.
    let (_fixture, report) =
        refused_base_worktree(FailureReason::IntegrateTargetBusy, "rebasing", |f| {
            f.repo.git(&["checkout", "-q", "--detach"]);
            let marker = git_path(&f.repo, "rebase-merge");
            write_file(&marker.join("head-name"), "refs/heads/main\n");
        });
    assert!(report.message.contains("rebasing"), "{}", report.message);
}

/// Do `a` and `b` name the same entry on the filesystem of the temp directory? (Unicode
/// normalisation and case folding are properties of the disk, so they are probed, not assumed.)
fn names_alias_each_other(a: &str, b: &str) -> bool {
    let dir = TempDir::new("kalibr-core-finish-alias");
    write_file(&dir.path().join(a), "");
    dir.path().join(b).symlink_metadata().is_ok()
}

#[test]
fn a_name_the_filesystem_resolves_to_another_entry_is_never_written_over() {
    // (incoming spelling, spelling of the ignored entry already on disk)
    let (nfc, nfd) = ("caf\u{e9}", "caf\u{65}\u{301}");
    let (sigma, final_sigma) = ("\u{3c3}", "\u{3c2}");
    let pairs: Vec<(&str, &str)> = [(nfc, nfd), (sigma, final_sigma)]
        .into_iter()
        .filter(|(incoming, existing)| names_alias_each_other(existing, incoming))
        .collect();
    if pairs.is_empty() {
        eprintln!("skipped: this filesystem neither normalizes Unicode nor folds final sigma");
        return;
    }
    let fixture = base_worktree_with(&[&format!("{nfc}/secret"), &format!("{sigma}/secret")]);
    let (repo, wt) = (&fixture.repo, &fixture.wt);
    let root = repo.root();
    write_file(&git_path(repo, "info/exclude"), "secret\n");
    for (incoming, existing) in pairs {
        let precious = root.join(existing).join("secret");
        write_file(&precious, "mine\n");
        let report = assert_integrate_refused(
            wt,
            FailureReason::IntegrateTargetCollision,
            &format!("{incoming} vs {existing}"),
        );
        assert!(
            report.message.contains(incoming),
            "the incoming path is named: {}",
            report.message
        );
        assert_eq!(
            fs::read_to_string(&precious).ok().as_deref(),
            Some("mine\n"),
            "{existing}"
        );
        fs::remove_dir_all(root.join(existing)).ok();
    }
}

#[test]
fn a_worktree_on_a_branch_spelled_differently_but_resolved_by_the_filesystem_is_refused() {
    // `git worktree add <path> \u{17f}table` reaches the branch `stable` through a filesystem
    // that folds the long s; its HEAD then names a ref nobody spelled that way.
    let (base, alias) = ("stable", "\u{17f}table");
    if !names_alias_each_other(base, alias) {
        eprintln!("skipped: this filesystem does not resolve `{alias}` to `{base}`");
        return;
    }
    let repo = feature_repo(&config_toml("merge", "exit 0", "").replace("main", base));
    repo.git(&["branch", "-m", "main", base]);
    let holder = TempDir::new("kalibr-core-finish-alias-wt");
    let wt = holder.path().join("second");
    repo.git(&["worktree", "add", "-q", &wt.to_string_lossy(), alias]);
    let before = state_of(repo.root());

    let report = run_in(repo.root(), false, MESSAGE);

    assert_preflight_failure(
        &report,
        FailureReason::UnsupportedRepository,
        "aliased worktree",
    );
    assert!(
        report.message.contains(alias) && report.message.contains("no ref is spelled exactly"),
        "{}",
        report.message
    );
    assert_unchanged(repo.root(), &before, "aliased worktree");
}

#[test]
#[cfg(unix)]
fn a_feature_branch_moved_during_the_base_sync_reverts_both_moves() {
    let fixture = base_worktree();
    let (repo, wt) = (&fixture.repo, &fixture.wt);
    let root = repo.root();
    // 3. The feature branch is moved while the base worktree is being synchronized (a clean
    //    filter-like program run by git): both moves are reverted, nothing reports success.
    {
        let feature_old = repo.git(&["rev-parse", "refs/heads/feature"]);
        let (before_wt, before_root) = (state_of(wt), state_of(root));
        repo.git(&[
            "config",
            "filter.mark.smudge",
            &format!(
                "unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX; git -C '{}' update-ref refs/heads/feature {feature_old}; cat",
                root.display()
            ),
        ]);
        let report = run_in(wt, false, MESSAGE);
        repo.git(&["config", "--unset", "filter.mark.smudge"]);
        assert_failed(&report, FinishStep::Integrate, FailureReason::RefMoved);
        assert_eq!(report.steps[4].status, StepStatus::RolledBack, "{report:?}");
        assert_eq!(report.commit, None);
        assert_eq!(state_of(wt), before_wt, "the feature worktree is restored");
        assert_eq!(state_of(root), before_root, "the base worktree is restored");
    }
}

#[test]
fn the_base_worktree_is_synced_and_verified_when_nothing_is_in_the_way() {
    let fixture = base_worktree();
    let (repo, wt) = (&fixture.repo, &fixture.wt);
    let root = repo.root();
    let feature_tip = repo.git(&["rev-parse", "refs/heads/feature"]);
    let report = run_in(wt, false, MESSAGE);
    assert!(report.success, "{report:?}");
    let Some(commit) = report.commit.clone() else {
        panic!("no commit in {report:?}");
    };
    match &report.integration {
        Some(Integration::Merge(merge)) => assert_eq!(merge.method, MergeMethod::WorktreeSync),
        other => panic!("unexpected integration {other:?}"),
    }
    assert_finish_commit(repo, &commit, &feature_tip, MESSAGE, ID);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), commit);
    assert_eq!(
        repo.git(&["status", "--porcelain", "--untracked-files=all"]),
        ""
    );
    for kept in [
        "docs/f.md",
        "deep/g.md",
        "lnk/h.md",
        "folder",
        "CODE/x.rs",
        "CDIR/secret",
    ] {
        assert!(root.join(kept).is_file(), "{kept}");
    }
    assert!(!root.join(format!("docs/work-items/{ID}.md")).exists());
    assert_eq!(
        git_in(wt, &["status", "--porcelain", "--untracked-files=all"]),
        ""
    );
}

#[test]
fn on_the_base_branch_itself_the_branch_transaction_is_the_integration() {
    let fixture = base_worktree();
    let repo = &fixture.repo;
    let main_tip = repo.git(&["rev-parse", "refs/heads/main"]);
    let config = load_config(repo.root());
    let report = run_with(repo.root(), &config, "FEAT-2", MESSAGE, false);
    assert!(report.success, "{report:?}");
    match &report.integration {
        Some(Integration::Merge(merge)) => {
            assert_eq!(merge.method, MergeMethod::CurrentBranch);
            assert_eq!(merge.previous_base.as_deref(), Some(main_tip.as_str()));
        }
        other => panic!("unexpected integration {other:?}"),
    }
    assert_eq!(
        repo.git(&["rev-parse", "refs/heads/main"]),
        report.commit.unwrap_or_default()
    );
}

// ---------------------------------------------------------------------------------------------
// Review and dry run
// ---------------------------------------------------------------------------------------------

#[test]
fn a_dry_run_reports_an_unusable_repository_and_a_missing_review_without_running_the_gate() {
    // The file says the gate fails: a dry run never runs it.
    let repo = review_repo("merge", "exit 1");
    let root = repo.root();
    let failing = load_config(root);

    // A repository state the review cannot handle is a failed review check.
    repo.git(&["config", "core.splitIndex", "true"]);
    let report = run_with(root, &failing, ID, MESSAGE, true);
    assert_failed(
        &report,
        FinishStep::ReviewCheck,
        FailureReason::ReviewUnavailable,
    );
    repo.git(&["config", "--unset", "core.splitIndex"]);

    // No receipt: refused in a dry run (the gate is only planned).
    let report = run_with(root, &failing, ID, MESSAGE, true);
    assert_failed(
        &report,
        FinishStep::ReviewCheck,
        FailureReason::ReviewNotSatisfied,
    );
    assert_eq!(report.steps[1].status, StepStatus::Planned);
    assert!(report.gate.is_none());
}

#[test]
fn a_missing_review_is_found_after_the_gate_and_a_branch_named_like_the_base_cannot_hide_it() {
    let repo = review_repo("merge", "exit 0");
    let root = repo.root();
    let passing = load_config(root);
    let before = state_of(root);

    // After the gate in a real run.
    let report = run_with(root, &passing, ID, MESSAGE, false);
    assert_failed(
        &report,
        FinishStep::ReviewCheck,
        FailureReason::ReviewNotSatisfied,
    );
    assert_eq!(report.review_status, Some(ReviewStatus::Required));
    assert!(
        report.gate.as_ref().is_some_and(|g| g.passed),
        "the review is checked after the gate"
    );
    assert_eq!(report.steps[1].status, StepStatus::Done);
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(hint.contains("--base refs/heads/main"), "{hint}");
    assert_unchanged(root, &before, "missing review");

    // A branch literally named `refs/heads/main` (the ref `refs/heads/refs/heads/main`) must not
    // turn the review of `refs/heads/main` into a review of nothing: still `required`, and the
    // real `main` stays where it is.
    let main_tip = repo.git(&["rev-parse", "refs/heads/main"]);
    repo.git(&[
        "update-ref",
        "refs/heads/refs/heads/main",
        "refs/heads/feature",
    ]);
    let report = run_with(root, &passing, ID, MESSAGE, false);
    repo.git(&["update-ref", "-d", "refs/heads/refs/heads/main"]);
    assert_failed(
        &report,
        FinishStep::ReviewCheck,
        FailureReason::ReviewNotSatisfied,
    );
    assert_eq!(report.review_status, Some(ReviewStatus::Required));
    assert_eq!(repo.git(&["rev-parse", "refs/heads/main"]), main_tip);
    assert_unchanged(root, &before, "shadowing branch");
}

#[test]
fn an_approved_review_makes_the_dry_run_pass_without_touching_the_repository() {
    // `review record` with its defaults is the same review as the canonical base.
    let repo = review_repo("merge", "exit 1");
    let root = repo.root();
    let failing = load_config(root);
    approve(&repo, None);
    #[cfg(unix)]
    let sentinel = {
        let outside = root.parent().map(Path::to_path_buf).unwrap_or_default();
        let sentinel = outside.join("fsmonitor-ran");
        let monitor = outside.join("fsmonitor");
        make_executable(
            &monitor,
            &format!("#!/bin/sh\ntouch '{}'\nexit 0\n", sentinel.display()),
        );
        repo.git(&["config", "core.fsmonitor", &monitor.to_string_lossy()]);
        sentinel
    };
    let state = state_of(root);
    let raw_before = raw_git_state(root);

    let report = run_with(root, &failing, ID, MESSAGE, true);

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
    assert_eq!(report.review_status, Some(ReviewStatus::Approved));
    assert!(report.gate.is_none() && report.commit.is_none() && report.integration.is_none());
    #[cfg(unix)]
    assert!(!sentinel.exists(), "the fsmonitor program ran");
    assert_unchanged(root, &state, "dry run");
    // Byte for byte: the index file, every reflog and the object database are untouched.
    assert_eq!(raw_git_state(root), raw_before);
}

#[test]
fn an_approved_review_lets_the_delivery_through_with_the_trailer() {
    let repo = review_repo("merge", "exit 0");
    approve(&repo, None);

    let report = run_with(repo.root(), &load_config(repo.root()), ID, MESSAGE, false);

    assert!(report.success, "{report:?}");
    assert_eq!(report.review_status, Some(ReviewStatus::Approved));
    assert_eq!(
        repo.git(&[
            "log",
            "-1",
            "--format=%(trailers:key=Work-Item,valueonly)",
            "HEAD"
        ]),
        ID
    );
}

// ---------------------------------------------------------------------------------------------
// PR mode
// ---------------------------------------------------------------------------------------------

#[test]
fn pr_mode_refuses_what_it_cannot_push_to() {
    let remote = bare_remote();
    let other = bare_remote();
    let repo = feature_repo(&config_toml("pr", "exit 0", ""));
    let root = repo.root();
    let url = remote.path().to_string_lossy().into_owned();
    let before = state_of(root);
    let refused = |reason: FailureReason, what: &str| -> FinishReport {
        let report = run_in(root, false, MESSAGE);
        assert_preflight_failure(&report, reason, what);
        report
    };

    // pr mode never finishes on the base branch.
    repo.git(&["checkout", "-q", "main"]);
    refused(FailureReason::OnBaseBranch, "on base");
    repo.git(&["checkout", "-q", "feature"]);

    // No remote at all, two push URLs, a mirror of local branches.
    let report = refused(FailureReason::UnsupportedRepository, "no remote");
    assert!(
        report.message.contains("`origin` is not configured"),
        "{}",
        report.message
    );
    repo.git(&["remote", "add", "team/up", &url]);
    repo.git(&["config", "branch.feature.remote", "team/up"]);
    repo.git(&["config", "--add", "remote.team/up.pushurl", &url]);
    repo.git(&[
        "config",
        "--add",
        "remote.team/up.pushurl",
        &other.path().to_string_lossy(),
    ]);
    let report = refused(FailureReason::UnsupportedRepository, "two push URLs");
    assert!(report.message.contains("2 push URLs"), "{}", report.message);
    repo.git(&["config", "--unset-all", "remote.team/up.pushurl"]);
    repo.git(&[
        "config",
        "--add",
        "remote.team/up.fetch",
        "+refs/heads/*:refs/heads/*",
    ]);
    let report = refused(FailureReason::UnsupportedRepository, "fetch into heads");
    assert!(
        report.message.contains("fetches into refs/heads/"),
        "{}",
        report.message
    );
    repo.git(&["config", "--unset-all", "remote.team/up.fetch"]);
    repo.git(&[
        "config",
        "remote.team/up.fetch",
        "+refs/heads/*:refs/remotes/team/up/*",
    ]);
    assert_eq!(refs_of(root), before.refs);
}

/// `feature` ahead of `main`, `team/up` (a bare repository) as its remote, fetching into
/// remote-tracking refs only.
fn team_remote_fixture() -> (TempDir, TempRepo, String) {
    let remote = bare_remote();
    let repo = feature_repo(&config_toml("pr", "exit 0", ""));
    let url = remote.path().to_string_lossy().into_owned();
    repo.git(&["remote", "add", "team/up", &url]);
    repo.git(&["config", "branch.feature.remote", "team/up"]);
    repo.git(&[
        "config",
        "remote.team/up.fetch",
        "+refs/heads/*:refs/remotes/team/up/*",
    ]);
    (remote, repo, url)
}

#[test]
fn pr_mode_rolls_back_a_rejection_and_meets_it_again_on_retry() {
    let (remote, repo, url) = team_remote_fixture();
    let root = repo.root();
    let before = state_of(root);

    // The remote's `feature` diverged: rejected, rolled back and verified.
    let divergent = repo.git(&[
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
        &url,
        &format!("{divergent}:refs/heads/feature"),
    ]);
    let report = run_in(root, false, MESSAGE);
    assert_failed(&report, FinishStep::Integrate, FailureReason::PushRejected);
    assert_eq!(report.steps[4].status, StepStatus::RolledBack, "{report:?}");
    assert_eq!(
        (report.commit.clone(), report.integration.clone()),
        (None, None)
    );
    assert_unchanged(root, &before, "rejected push");
    assert_eq!(
        remote_git(&remote, &["rev-parse", "refs/heads/feature"]),
        divergent
    );
    let hint = report.recovery_hint.unwrap_or_default();
    assert!(
        hint.contains("git fetch 'team/up'") || hint.contains("git fetch team/up"),
        "{hint}"
    );
    assert!(
        hint.contains("Only if you intend to replace the remote history"),
        "{hint}"
    );
    assert!(
        hint.contains(&format!(
            "--force-with-lease=refs/heads/feature:{divergent} --no-follow-tags"
        )),
        "{hint}"
    );
    assert!(
        !hint.contains("safe") && !hint.contains("--force "),
        "{hint}"
    );
    // A second attempt meets the same rejection and leaves everything as it was again.
    let retry = run_in(root, false, MESSAGE);
    assert_failed(&retry, FinishStep::Integrate, FailureReason::PushRejected);
    assert_eq!(retry.steps[4].status, StepStatus::RolledBack, "{retry:?}");
    assert_unchanged(root, &before, "rejected push, retried");
}

#[test]
fn pr_mode_pushes_the_commit_once_to_the_url_and_no_tag_travels() {
    let (remote, repo, _url) = team_remote_fixture();
    let root = repo.root();
    // An annotated tag on a reachable commit plus push.followTags must not travel.
    repo.git(&["config", "push.followTags", "true"]);
    repo.git(&["tag", "-a", "-m", "release", "v1", "HEAD"]);
    let main_before = repo.git(&["rev-parse", "refs/heads/main"]);
    let feature_tip = repo.git(&["rev-parse", "HEAD"]);

    let report = run_in(root, false, MESSAGE);

    assert!(report.success, "{report:?}");
    assert_eq!(report.mode, FinishMode::Pr);
    let Some(commit) = report.commit.clone() else {
        panic!("no commit in {report:?}");
    };
    assert_eq!(
        report.integration,
        Some(Integration::Pr(PrIntegration {
            remote: "team/up".to_string(),
            branch: "feature".to_string(),
            base: "main".to_string(),
            commit: commit.clone(),
        }))
    );
    assert_finish_commit(&repo, &commit, &feature_tip, MESSAGE, ID);
    assert_eq!(
        remote_git(&remote, &["rev-parse", "refs/heads/feature"]),
        commit
    );
    assert_eq!(
        remote_git(&remote, &["for-each-ref", "refs/tags"]),
        "",
        "tags must not be pushed"
    );
    // Pushed to the URL, not through the remote: no tracking ref, no tracking configuration,
    // and no other local branch changed.
    assert_eq!(repo.git(&["for-each-ref", "refs/remotes"]), "");
    assert!(
        !repo
            .try_git(&["config", "--get", "branch.feature.merge"])
            .status
            .success()
    );
    assert_eq!(repo.git(&["rev-parse", "refs/heads/main"]), main_before);
}

/// `feature` ahead of `main` with a bare `origin`.
#[cfg(unix)]
fn origin_fixture() -> (TempDir, TempRepo) {
    let remote = bare_remote();
    let repo = feature_repo(&config_toml("pr", "exit 0", ""));
    repo.git(&["remote", "add", "origin", &remote.path().to_string_lossy()]);
    (remote, repo)
}

#[test]
#[cfg(unix)]
fn a_rejected_push_never_overwrites_an_ignored_file_a_writer_put_back() {
    let (remote, repo) = origin_fixture();
    let root = repo.root();
    let item = "docs/work-items/FEAT-1.md";

    // (a) The rejected push is followed by a writer that recreated the deleted work item in an
    //     ignored place: the inverse sync must not overwrite it.
    write_file(
        &git_path(&repo, "info/exclude"),
        "docs/work-items/FEAT-1.md\n",
    );
    install_pre_receive(
        &remote,
        &format!(
            "mkdir -p '{r}/docs/work-items'\nprintf 'theirs\\n' > '{r}/{item}'\nexit 1",
            r = root.display()
        ),
    );
    let report = run_in(root, false, MESSAGE);
    assert_failed(
        &report,
        FinishStep::Integrate,
        FailureReason::RollbackFailed,
    );
    assert!(
        report
            .message
            .contains("`docs/work-items/FEAT-1.md` already exists and is not tracked"),
        "{}",
        report.message
    );
    assert_eq!(
        fs::read_to_string(root.join(item)).ok().as_deref(),
        Some("theirs\n")
    );
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(
        !hint.contains("restored and verified") && !hint.contains("--hard"),
        "{hint}"
    );
}

#[test]
#[cfg(unix)]
fn a_rejected_push_leaves_a_feature_branch_that_became_a_symbolic_ref_alone() {
    let (remote, repo) = origin_fixture();
    let root = repo.root();
    let old_tip = repo.git(&["rev-parse", "refs/heads/feature"]);

    // (b) The feature branch became a symbolic ref to a branch created at the finish commit:
    //     rollback must leave both alone.
    install_pre_receive(
        &remote,
        &format!(
            "git -C '{r}' update-ref refs/heads/other \"$(git -C '{r}' rev-parse refs/heads/feature)\"\ngit -C '{r}' symbolic-ref refs/heads/feature refs/heads/other\nexit 1",
            r = root.display()
        ),
    );
    let report = run_in(root, false, MESSAGE);
    assert_failed(
        &report,
        FinishStep::Integrate,
        FailureReason::RollbackFailed,
    );
    assert!(
        report
            .message
            .contains("a symbolic ref to refs/heads/other"),
        "{}",
        report.message
    );
    let other = repo.git(&["rev-parse", "refs/heads/other"]);
    assert_ne!(
        other, old_tip,
        "the target of the symbolic ref was not moved back"
    );
    assert_eq!(
        repo.git(&["symbolic-ref", "--no-recurse", "refs/heads/feature"]),
        "refs/heads/other"
    );
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(
        !hint.contains("reset -q") && !hint.contains("--hard"),
        "a checkout finish no longer owns gets no repair command: {hint}"
    );
    assert_eq!(
        report.commit, None,
        "no ref finish owns references the commit"
    );
}

#[test]
#[cfg(unix)]
fn an_accepted_push_with_a_feature_branch_moved_meanwhile_is_reported_as_published() {
    let (remote, repo) = origin_fixture();
    let root = repo.root();
    let main_tip = repo.git(&["rev-parse", "refs/heads/main"]);

    // (c) The push is accepted but the feature branch was moved meanwhile: the remote result is
    //     kept and reported, the local state is not claimed as finished.
    install_pre_receive(
        &remote,
        &format!(
            "git -C '{}' update-ref refs/heads/feature {main_tip}\nexit 0",
            root.display()
        ),
    );
    let report = run_in(root, false, MESSAGE);
    assert_failed(&report, FinishStep::Integrate, FailureReason::RefMoved);
    assert!(
        report
            .message
            .contains("no longer matches the finish commit"),
        "{}",
        report.message
    );
    let Some(commit) = report.commit.clone() else {
        panic!("the pushed commit must be reported: {report:?}");
    };
    assert_eq!(
        remote_git(&remote, &["rev-parse", "refs/heads/feature"]),
        commit
    );
    let hint = report.recovery_hint.clone().unwrap_or_default();
    assert!(hint.contains("is published"), "{hint}");
    assert!(
        !hint.contains("update-ref") && !hint.contains("read-tree"),
        "a published commit gets no undo command: {hint}"
    );
}

#[test]
#[cfg(unix)]
fn an_accepted_push_with_head_switched_by_a_receive_hook_is_reported_as_published() {
    let (remote, repo) = origin_fixture();
    let root = repo.root();

    // (d) The push is accepted but a receive hook switched this worktree to `main`: finish
    //     must not report success, and the published commit stays in the report.
    install_pre_receive(
        &remote,
        &format!(
            "git -C '{}' symbolic-ref HEAD refs/heads/main\nexit 0",
            root.display()
        ),
    );
    let report = run_in(root, false, MESSAGE);
    assert_failed(&report, FinishStep::Integrate, FailureReason::RefMoved);
    assert!(
        report
            .message
            .contains("HEAD of this worktree is now `refs/heads/main`"),
        "{}",
        report.message
    );
    let Some(commit) = report.commit.clone() else {
        panic!("the published commit must be reported: {report:?}");
    };
    assert_eq!(
        remote_git(&remote, &["rev-parse", "refs/heads/feature"]),
        commit,
        "the remote has exactly the commit finish built"
    );
    let hint = report.recovery_hint.unwrap_or_default();
    assert!(
        !hint.contains("update-ref") && !hint.contains("reset"),
        "{hint}"
    );
}
