//! Atomic work-item closure as a plumbing transaction.
//!
//! The pipeline is `PreFlight → Gate → ReviewCheck → Commit → Integrate` and always ends in a
//! structured [`FinishReport`]; once the machine has started, a failure is a computed result.
//!
//! Design rules (see `docs/architecture.md`, "Atomic finish" and its threat model):
//! - finish never rewrites history: the base must already be an ancestor of `HEAD`;
//! - every step before `Integrate` leaves refs, index and working tree alone (the gate is
//!   verified against a full snapshot, never trusted); `Commit` only writes unreachable objects;
//! - refs are always canonical (`refs/heads/...`) and every ref move is a compare-and-swap
//!   that can be reverted by the opposite compare-and-swap;
//! - the commit is built with plumbing (`commit-tree`), so hooks and porcelain configuration
//!   cannot shape it, and every git call runs with inert configuration, literal pathspecs and
//!   replacement objects disabled;
//! - repository features finish cannot reason about are refused in `PreFlight`, never emulated;
//! - a rollback never forces: it uses guarded two-tree updates and reports what it could not
//!   attribute to itself.

mod collisions;
mod engine;
mod hints;
mod inspect;
mod integrate;
mod rollback;
mod steps;
#[cfg(test)]
mod tests;
mod validate;

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::{CONFIG_FILE_NAME, FinishMode, ProjectConfig};
use crate::error::{Error, Result};
use crate::gate::{GateOutput, GateReport};
use crate::git::{
    ScratchDir, ensure_temp_dir_outside_worktree, ensure_worktree_root, is_valid_trailer_token,
};
use crate::review::ReviewStatus;
use crate::work_item::work_items_dir_problem;

pub use validate::{find_trailer_injection, validate_commit_message};

use engine::Run;
use inspect::Snapshot;

const HEADS: &str = "refs/heads/";

/// `for-each-ref` format: name, object id and symref target, NUL separated.
const REFS_FORMAT: &str = "--format=%(refname)%00%(objectname)%00%(symref)";

/// `diff-tree` arguments for a raw listing that cannot be shaped by configuration: object ids
/// in full, submodule changes never hidden (`submodule.<name>.ignore` cannot drop a gitlink).
const RAW_DIFF_ARGS: [&str; 7] = [
    "diff-tree",
    "-r",
    "-z",
    "--raw",
    "--no-renames",
    "--no-abbrev",
    "--ignore-submodules=none",
];

/// `git status` arguments shared by every status read: no optional locks, ignored files not
/// listed, submodule changes never hidden.
const STATUS_ARGS: [&str; 6] = [
    "--no-optional-locks",
    "status",
    "--porcelain=v2",
    "-z",
    "--ignore-submodules=none",
    "--untracked-files=all",
];

/// The strictly ordered steps of a finish. There is no rebase step: finish never rewrites
/// history, a branch that is behind its base is refused in `PreFlight`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishStep {
    PreFlight,
    Gate,
    ReviewCheck,
    Commit,
    Integrate,
}

impl FinishStep {
    pub const ALL: [Self; 5] = [
        Self::PreFlight,
        Self::Gate,
        Self::ReviewCheck,
        Self::Commit,
        Self::Integrate,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreFlight => "pre_flight",
            Self::Gate => "gate",
            Self::ReviewCheck => "review_check",
            Self::Commit => "commit",
            Self::Integrate => "integrate",
        }
    }

    /// The step that follows `self`, `None` after `Integrate`.
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::PreFlight => Some(Self::Gate),
            Self::Gate => Some(Self::ReviewCheck),
            Self::ReviewCheck => Some(Self::Commit),
            Self::Commit => Some(Self::Integrate),
            Self::Integrate => None,
        }
    }

    /// Only the read-only steps run in a dry run; the others are reported as planned.
    pub const fn runs_in_dry_run(self) -> bool {
        matches!(self, Self::PreFlight | Self::ReviewCheck)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Done,
    /// Dry run only: the step would run.
    Planned,
    Failed,
    /// `Integrate` only: ref moves had started, were reverted, and the revert was verified.
    RolledBack,
    /// An earlier step failed.
    NotRun,
}

impl StepStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Planned => "planned",
            Self::Failed => "failed",
            Self::RolledBack => "rolled_back",
            Self::NotRun => "not_run",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepReport {
    pub step: FinishStep,
    pub status: StepStatus,
    pub detail: Option<String>,
}

/// Why a finish stopped. Stable, snake_case in JSON; new values may be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    // PreFlight
    InvalidMessage,
    TrailerInMessage,
    GateNotConfigured,
    WorkItemUnavailable,
    HeadUnavailable,
    BaseNotLocalBranch,
    OnBaseBranch,
    /// A repository feature outside the supported set (see the threat model).
    UnsupportedRepository,
    OperationInProgress,
    DirtyWorkingTree,
    BehindBase,
    MergeCommitsInBranch,
    // Gate
    GateFailed,
    GateError,
    GateSideEffects,
    // ReviewCheck
    ReviewNotSatisfied,
    ReviewUnavailable,
    // Commit
    CommitFailed,
    // Integrate
    RemoteUnavailable,
    RefMoved,
    RefUpdateFailed,
    IntegrateTargetDirty,
    IntegrateTargetBusy,
    IntegrateTargetCollision,
    /// A worktree did not end up on the finish commit after `read-tree -m -u`.
    SyncFailed,
    PushRejected,
    PushOutcomeUnknown,
    /// A revert after a failed integrate could not be verified: manual commands are in the hint.
    RollbackFailed,
    /// An unexpected Git failure while inspecting the repository.
    GitError,
}

impl FailureReason {
    /// Every reason; keep in sync with the enum (the unit tests check names and hints).
    pub const ALL: [Self; 29] = [
        Self::InvalidMessage,
        Self::TrailerInMessage,
        Self::GateNotConfigured,
        Self::WorkItemUnavailable,
        Self::HeadUnavailable,
        Self::BaseNotLocalBranch,
        Self::OnBaseBranch,
        Self::UnsupportedRepository,
        Self::OperationInProgress,
        Self::DirtyWorkingTree,
        Self::BehindBase,
        Self::MergeCommitsInBranch,
        Self::GateFailed,
        Self::GateError,
        Self::GateSideEffects,
        Self::ReviewNotSatisfied,
        Self::ReviewUnavailable,
        Self::CommitFailed,
        Self::RemoteUnavailable,
        Self::RefMoved,
        Self::RefUpdateFailed,
        Self::IntegrateTargetDirty,
        Self::IntegrateTargetBusy,
        Self::IntegrateTargetCollision,
        Self::SyncFailed,
        Self::PushRejected,
        Self::PushOutcomeUnknown,
        Self::RollbackFailed,
        Self::GitError,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    /// The current branch is `base_branch`: the branch transaction itself integrated.
    CurrentBranch,
    /// `base_branch` is checked out in another worktree: ref moved by CAS, that worktree
    /// synchronized with `read-tree -m -u`.
    WorktreeSync,
    /// `base_branch` is checked out nowhere: ref moved by CAS.
    UpdateRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeIntegration {
    pub base: String,
    pub branch: String,
    pub commit: String,
    pub method: MergeMethod,
    /// Value of the base branch before it moved.
    pub previous_base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrIntegration {
    pub remote: String,
    pub branch: String,
    pub base: String,
    pub commit: String,
}

/// Mode-specific payload; the variant matches `FinishReport::mode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Integration {
    Merge(MergeIntegration),
    Pr(PrIntegration),
}

#[derive(Debug, Clone, Serialize)]
pub struct FinishReport {
    pub work_item: String,
    pub mode: FinishMode,
    pub dry_run: bool,
    /// `true` when every step that was supposed to run succeeded.
    pub success: bool,
    /// One entry per [`FinishStep`], in pipeline order.
    pub steps: Vec<StepReport>,
    pub failed_step: Option<FinishStep>,
    pub reason: Option<FailureReason>,
    /// Review status seen by the review check, when one ran.
    pub review_status: Option<ReviewStatus>,
    pub message: String,
    pub recovery_hint: Option<String>,
    /// Present whenever the gate ran, passed or not.
    pub gate: Option<GateReport>,
    /// Oid of the finish commit while a ref points at it (success, `push_outcome_unknown`,
    /// `rollback_failed`); `null` when nothing references it.
    pub commit: Option<String>,
    pub integration: Option<Integration>,
}

#[derive(Debug, Clone, Copy)]
pub struct FinishRequest<'a> {
    pub work_item_id: &'a str,
    /// Commit message; its first line is the Conventional Commit header.
    pub message: &'a str,
    pub dry_run: bool,
}

/// Run the finish pipeline for `request.work_item_id` in the worktree rooted at `repo_root`.
///
/// `Err` is reserved for problems that prevent the state machine from starting: an invalid
/// `config`, `repo_root` not being a Git worktree top-level, or an OS temp directory inside the
/// worktree (finish needs a private scratch directory outside it). Everything after that is
/// reported in the returned [`FinishReport`].
pub fn finish(
    repo_root: &Path,
    config: &ProjectConfig,
    request: &FinishRequest<'_>,
    gate_output: GateOutput,
) -> Result<FinishReport> {
    let invalid = |message: String| Error::InvalidConfig {
        path: repo_root.join(CONFIG_FILE_NAME),
        message,
    };
    if !is_valid_trailer_token(&config.trailer) {
        return Err(invalid(format!(
            "`trailer` must match ^[A-Za-z0-9][A-Za-z0-9-]*$, got `{}`",
            config.trailer
        )));
    }
    if let Some(problem) = work_items_dir_problem(&config.work_items_dir) {
        return Err(invalid(problem));
    }
    let top = ensure_worktree_root(repo_root)?;
    ensure_temp_dir_outside_worktree(&top)?;
    let scratch = ScratchDir::create()?;
    let hooks = scratch.path().join("hooks");
    std::fs::create_dir(&hooks).map_err(|source| Error::WriteFile {
        path: hooks.clone(),
        source,
    })?;
    // Every finish git call is pointed at a graft file that does not exist: grafts that are
    // present are refused in PreFlight, and one created later cannot reshape the history
    // finish reasons about.
    let grafts = scratch.path().join("no-grafts");
    Ok(Run::new(top, scratch, &hooks, &grafts, config, request, gate_output).run())
}

/// A failed step: the reason is typed, the hint is derived from observed state afterwards.
struct Failure {
    reason: FailureReason,
    message: String,
}

impl Failure {
    fn new(reason: FailureReason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }

    fn git(err: &Error) -> Self {
        Self::new(FailureReason::GitError, err.to_string())
    }
}

type StepResult = std::result::Result<StepOk, Failure>;

struct StepOk {
    status: StepStatus,
    detail: Option<String>,
}

fn done(detail: impl Into<String>) -> StepResult {
    Ok(StepOk {
        status: StepStatus::Done,
        detail: Some(detail.into()),
    })
}

/// A ref move of the feature branch that may need reverting.
struct FeatureMove {
    old: String,
    new: String,
    /// `read-tree -m -u <old> <new>` was attempted in this worktree (it may have partly run).
    synced: bool,
}

/// A ref move of the base branch that may need reverting.
struct BaseMove {
    old: String,
    new: String,
    holder: Option<PathBuf>,
    /// The holder worktree before the move.
    holder_before: Option<Snapshot>,
    synced: bool,
}

/// What `plan_base_update` found out about the worktree that holds the base branch.
struct BasePlan {
    holder: Option<PathBuf>,
    holder_before: Option<Snapshot>,
}

/// The verified outcome of a revert attempt.
enum RollbackState {
    NotNeeded,
    /// Everything finish changed was restored and verified. `notes` name changes by other
    /// writers that were preserved on purpose; when non-empty the repository is not "as before".
    Verified {
        notes: Vec<String>,
    },
    Failed {
        problems: Vec<String>,
        commands: Vec<String>,
        notes: Vec<String>,
        observed: String,
        /// Some ref still points at the finish commit.
        commit_referenced: bool,
    },
}

/// What happened to a ref when finish tried to put it back.
enum RefFate {
    Restored,
    /// Someone else moved the ref: finish leaves it alone.
    Preserved(String),
    Failed(String),
}

fn mode_name(mode: &FinishMode) -> &'static str {
    match mode {
        FinishMode::Merge => "merge",
        FinishMode::Pr => "pr",
    }
}
