//! Work-item closure as plain Git orchestration.
//!
//! The pipeline is `PreFlight → Gate → ReviewCheck → Commit → Integrate` and always ends in a
//! structured [`FinishReport`]; once the machine has started, a failure is a computed result.
//!
//! - The *candidate tree* is the review snapshot of the working tree. The delivery commit must be
//!   exactly the candidate minus the work-item file, so an uncommitted implementation ships in
//!   the same commit as the item removal and the trailer.
//! - Every step before `Commit` leaves refs, index and working tree alone (the gate is checked:
//!   the candidate tree must be identical and `HEAD` unmoved afterwards).
//! - `Commit` is porcelain: `git add -A`, `git rm`, a check that the staged tree is the reviewed
//!   one, then `git commit`, all with hooks disabled; the new commit (parent, tree, trailer) is
//!   then verified.
//! - `Integrate` is one standard Git command: `merge --ff-only` in the worktree that holds the
//!   base, a guarded `update-ref`, or a `push`. Nothing is rolled back or rewritten when it
//!   fails: the delivery commit stays on the feature branch and the hint says how to finish or
//!   undo it by hand.
//! - finish never rewrites history: the base must already be an ancestor of `HEAD`. States it
//!   does not handle are refused in `PreFlight`, never emulated.

mod catchup;
mod integrate;
mod preflight;
mod queue;
mod steps;
#[cfg(test)]
mod tests;
mod validate;

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::{BehindBase, CONFIG_FILE_NAME, FinishMode, ProjectConfig};
use crate::error::{Error, Result};
use crate::gate::{CommandReport, GateOutput, GateReport};
use crate::git::{GitPaths, REVIEW_WAIVED_TRAILER, check_trailer_config, open_worktree};
use crate::review::{ReviewStatus, WorkTreeSnapshot};
use crate::work_item::{Board, work_items_dir_problem};

pub use validate::validate_commit_message;
use validate::{Failure, ReviewTrailers, default_hint};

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
    /// An earlier step failed.
    NotRun,
}

impl StepStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Planned => "planned",
            Self::Failed => "failed",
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
    /// `--impl-model` / `--impl-thinking` rejected: invalid model or level, or a level without
    /// a model.
    InvalidAttribution,
    /// `--waive-review` reason empty, on several lines or with control characters.
    InvalidWaiver,
    /// `--waive-review` while no review is required, or a receipt for the base exists: an
    /// engaged review is resolved, never waived.
    WaiverNotApplicable,
    GateNotConfigured,
    WorkItemUnavailable,
    HeadUnavailable,
    BaseNotLocalBranch,
    OnBaseBranch,
    OperationInProgress,
    /// Unresolved conflicts in the index.
    UnmergedIndex,
    /// `assume-unchanged` or `skip-worktree` entries (also sparse checkout).
    HiddenIndexState,
    /// The work-item file is untracked or differs from `HEAD`.
    WorkItemModified,
    /// A path is staged with content that differs from the working tree.
    PartiallyStaged,
    /// Uncommitted changes on the base branch.
    DirtyWorkingTree,
    /// The work item declares `paths` and a changed path matches none of them.
    PathOutsideItem,
    BehindBase,
    /// `behind_base = "catch_up"`: the lot and the base touch the same path (or Git refuses the
    /// fast-forward); nothing was changed.
    CatchUpConflict,
    /// `behind_base = "catch_up"`: the base changed `.delivery.toml` or the open work item's
    /// file, which this finish already loaded, or a path cannot be inspected; nothing was
    /// changed.
    CatchUpRefused,
    /// The fast-forward did not end as proved: `HEAD` is not the pinned base, Git changed the
    /// index without moving it, or the lot's effective delta drifted; the report names the state.
    CatchUpFailed,
    RemoteUnavailable,
    /// `[commit].message_check` exited non-zero (or could not run) on the delivery message.
    MessageRejected,
    // Gate
    GateFailed,
    GateError,
    GateSideEffects,
    // ReviewCheck
    ReviewNotSatisfied,
    ReviewUnavailable,
    /// The review state changed after `PreFlight` checked the message: the delivery message
    /// is no longer the one `[commit].message_check` accepted.
    ReviewChanged,
    // Commit
    CommitFailed,
    // Integrate
    /// `base_branch` moved after `PreFlight`: Git refused the update.
    RefMoved,
    /// `base_branch` is checked out in a worktree with uncommitted changes.
    IntegrateTargetDirty,
    PushRejected,
    /// An unexpected Git failure.
    GitError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    /// The current branch is `base_branch`: the delivery commit is already on it.
    CurrentBranch,
    /// `base_branch` is checked out in another worktree: `git merge --ff-only` ran there.
    WorktreeSync,
    /// `base_branch` is checked out nowhere: `git update-ref` moved it.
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
    /// The reason the review check waived a required review for (`--waive-review`); `null`
    /// when no waiver was requested or the check did not pass.
    pub review_waived: Option<String>,
    pub message: String,
    pub recovery_hint: Option<String>,
    /// Present whenever the gate ran, passed or not.
    pub gate: Option<GateReport>,
    /// Present whenever `[commit].message_check` ran, accepted or not.
    pub message_check: Option<CommandReport>,
    /// Oid of the delivery commit once it exists, also when `Integrate` failed (it then stays
    /// on the feature branch); `null` before the commit and in a dry run.
    pub commit: Option<String>,
    pub integration: Option<Integration>,
    /// Sorted, `/`-separated paths the delivery commit changes relative to the old `HEAD`
    /// (the work-item file included); empty until `pre_flight` computed them.
    pub commit_paths: Vec<String>,
    /// Milliseconds spent waiting for the per-repository finish lock; `null` unless
    /// `[finish] behind_base = "catch_up"` and the run is a real one.
    pub queue_wait_ms: Option<u64>,
    /// Dry run with `catch_up` only: whether another finish held the lock when probed.
    pub queue_busy: Option<bool>,
    /// The catch-up the run needed, `null` when the base was already contained.
    pub catch_up: Option<CatchUpReport>,
}

/// A fast-forward of the lot to the base: planned (dry run) or done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatchUpReport {
    /// The branch tip before the catch-up.
    pub from: String,
    /// The pinned base oid the branch moves to.
    pub to: String,
    /// `true` once the fast-forward was applied and verified; `false` in a dry run or refusal.
    pub applied: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct FinishRequest<'a> {
    pub work_item_id: &'a str,
    /// Commit message; its first line is the Conventional Commit header.
    pub message: &'a str,
    pub dry_run: bool,
    /// Implementer model recorded as `Impl-Model` when no current accepted review receipt
    /// exists (the receipt's trailers win otherwise).
    pub impl_model: Option<&'a str>,
    /// Recorded as `Impl-Thinking` next to `impl_model`; refused without it.
    pub impl_thinking: Option<&'a str>,
    /// Waives a required review that has no receipt: the delivery commit carries
    /// `Review-Waived: <reason>`. One non-empty line without control characters.
    pub waive_review: Option<&'a str>,
}

/// Run the finish pipeline for `request.work_item_id` in the worktree rooted at `repo_root`.
///
/// `Err` is reserved for problems that prevent the state machine from starting: an invalid
/// `config`, or `repo_root` not being a Git worktree top-level. Everything after that is
/// reported in the returned [`FinishReport`].
pub fn finish(
    repo_root: &Path,
    config: &ProjectConfig,
    request: &FinishRequest<'_>,
    gate_output: GateOutput,
) -> Result<FinishReport> {
    check_trailer_config(repo_root, &config.trailer)?;
    if let Some(message) = work_items_dir_problem(&config.work_items_dir) {
        return Err(Error::InvalidConfig {
            path: repo_root.join(CONFIG_FILE_NAME),
            message,
        });
    }
    let (top, paths) = open_worktree(repo_root)?;
    // `catch_up` serializes the finishes of the repository: the lock is held until the run is
    // over. The default `refuse` never touches the filesystem for it.
    let queue = match config.finish.behind_base {
        BehindBase::CatchUp => Some(queue::acquire(&paths.common_dir, request.dry_run)?),
        BehindBase::Refuse => None,
    };
    let mut run = Run::new(top, paths, config, request, gate_output);
    if let Some(queue) = &queue {
        (run.queue_wait_ms, run.queue_busy) = (queue.wait_ms, queue.busy);
    }
    Ok(run.run())
}

/// The hint of a refusal after an applied catch-up and before any delivery commit: it is built
/// from the state, which no reason-specific hint knows ("nothing was changed" would be false).
fn after_catch_up_hint(base_oid: &str) -> String {
    format!(
        "the branch was fast-forwarded to {base_oid}; the lot is uncommitted in the working tree; nothing was committed. Fix the cause named in the message, then finish again: the next run starts from this state."
    )
}

/// The detail of a step that succeeded.
type StepResult = std::result::Result<String, Failure>;

/// State of one finish: the request, what `PreFlight` pinned, and the progress so far.
struct Run {
    top: PathBuf,
    paths: GitPaths,
    config: ProjectConfig,
    work_item: String,
    message: String,
    dry_run: bool,
    impl_model: Option<String>,
    impl_thinking: Option<String>,
    /// The `--waive-review` reason: validated, then trimmed, by `PreFlight`.
    waiver: Option<String>,
    gate_output: GateOutput,
    // Pinned by PreFlight.
    board: Option<Board>,
    item_path: String,
    head_ref: String,
    head_oid: String,
    base_ref: String,
    base_oid: String,
    remote: String,
    /// The working tree as `PreFlight` saw it; the gate compares its own capture with it.
    candidate: Option<WorkTreeSnapshot>,
    candidate_tree: String,
    /// Tree of what was staged when `PreFlight` captured the candidate.
    staged_tree: Option<String>,
    /// `candidate_tree` minus the work item: what the delivery commit must hold.
    expected_tree: String,
    commit_paths: Vec<String>,
    // Progress.
    review_status: Option<ReviewStatus>,
    review_waived: Option<String>,
    review_trailers: Option<ReviewTrailers>,
    /// The delivery message `[commit].message_check` accepted in `PreFlight`; `review_check`
    /// refuses a message that has since changed.
    checked_message: Option<String>,
    message_check: Option<CommandReport>,
    gate: Option<GateReport>,
    commit: Option<String>,
    integration: Option<Integration>,
    queue_wait_ms: Option<u64>,
    queue_busy: Option<bool>,
    catch_up: Option<CatchUpReport>,
    steps: Vec<StepReport>,
}

impl Run {
    fn new(
        top: PathBuf,
        paths: GitPaths,
        config: &ProjectConfig,
        request: &FinishRequest<'_>,
        gate_output: GateOutput,
    ) -> Self {
        let text = String::new;
        Self {
            top,
            paths,
            config: config.clone(),
            work_item: request.work_item_id.to_string(),
            message: request.message.to_string(),
            dry_run: request.dry_run,
            impl_model: request.impl_model.map(str::to_string),
            impl_thinking: request.impl_thinking.map(str::to_string),
            waiver: request.waive_review.map(str::to_string),
            gate_output,
            board: None,
            item_path: text(),
            head_ref: text(),
            head_oid: text(),
            base_ref: text(),
            base_oid: text(),
            remote: text(),
            candidate: None,
            candidate_tree: text(),
            staged_tree: None,
            expected_tree: text(),
            commit_paths: Vec::new(),
            review_status: None,
            review_waived: None,
            review_trailers: None,
            checked_message: None,
            message_check: None,
            gate: None,
            commit: None,
            integration: None,
            queue_wait_ms: None,
            queue_busy: None,
            catch_up: None,
            steps: Vec::new(),
        }
    }

    /// Run the steps in order; the first failure stops the machine and the rest are `not_run`.
    fn run(mut self) -> FinishReport {
        let mut failure = None;
        for step in FinishStep::ALL {
            let (status, detail) = if failure.is_some() {
                (StepStatus::NotRun, None)
            } else if self.dry_run && (!step.runs_in_dry_run() || self.review_is_planned(step)) {
                (StepStatus::Planned, Some(self.plan(step)))
            } else {
                match self.execute(step) {
                    Ok(detail) => (StepStatus::Done, Some(detail)),
                    Err(f) => {
                        let detail = Some(f.message.clone());
                        failure = Some((step, f));
                        (StepStatus::Failed, detail)
                    }
                }
            };
            self.steps.push(StepReport {
                step,
                status,
                detail,
            });
        }
        self.into_report(failure)
    }

    fn execute(&mut self, step: FinishStep) -> StepResult {
        match step {
            FinishStep::PreFlight => self.pre_flight(),
            FinishStep::Gate => self.gate_step(),
            FinishStep::ReviewCheck => self.review_check(),
            FinishStep::Commit => self.commit_step(),
            FinishStep::Integrate => self.integrate(),
        }
    }

    /// A dry run that plans a catch-up cannot judge the review: the old snapshot against the
    /// advanced base is not the lot a real run reviews.
    fn review_is_planned(&self, step: FinishStep) -> bool {
        step == FinishStep::ReviewCheck && self.catch_up.is_some()
    }

    /// What a dry run reports for a step it does not execute.
    fn plan(&self, step: FinishStep) -> String {
        let mut trailer = format!("{}: {}", self.config.trailer, self.work_item);
        if let Some(reason) = &self.waiver {
            trailer.push_str(&format!("` and `{REVIEW_WAIVED_TRAILER}: {reason}"));
        }
        match (step, &self.config.finish_mode) {
            (FinishStep::Gate, _) => self
                .config
                .gate
                .as_ref()
                .map_or_else(String::new, |g| format!("run `{}`", g.command)),
            (FinishStep::Commit, _) => format!(
                "`git add -A`, `git rm` the item, then `git commit` {} path(s) with `{trailer}`",
                self.commit_paths.len()
            ),
            (FinishStep::ReviewCheck, _) => {
                "the review of the caught-up lot is judged in a real run, after the fast-forward"
                    .to_string()
            }
            (FinishStep::Integrate, FinishMode::Merge) => {
                format!(
                    "fast-forward `{}` to the delivery commit",
                    short(&self.base_ref)
                )
            }
            (FinishStep::Integrate, FinishMode::Pr) => {
                format!(
                    "`git push {}` the delivery commit to `{}`",
                    self.remote, self.head_ref
                )
            }
            _ => String::new(),
        }
    }

    fn into_report(self, failure: Option<(FinishStep, Failure)>) -> FinishReport {
        let mode = self.config.finish_mode.clone();
        let commit = self.commit.clone().unwrap_or_default();
        // The base the branch was fast-forwarded to, while no delivery commit exists: from then
        // on the integration hints say the true state.
        let fast_forwarded = self
            .catch_up
            .as_ref()
            .filter(|catch_up| catch_up.applied && self.commit.is_none())
            .map(|catch_up| catch_up.to.as_str());
        let message = match (&failure, self.dry_run, &mode) {
            (Some((_, f)), _, _) => f.message.clone(),
            (None, true, _) => format!(
                "dry run: `{}` can be finished; no ref, index or file was changed",
                self.work_item
            ),
            (None, false, FinishMode::Merge) if self.head_ref == self.base_ref => format!(
                "finished `{}`: commit {commit} integrated into `{}`, the current branch",
                self.work_item,
                short(&self.base_ref)
            ),
            // Only a feature branch distinct from the base is worth deleting, and Git refuses
            // while it is checked out, in this worktree or another.
            (None, false, FinishMode::Merge) => format!(
                "finished `{}`: commit {commit} integrated into `{}`; this worktree stays on `{}`, which can be deleted once no worktree has it checked out (`git branch -d {}`; Git refuses while it does)",
                self.work_item,
                short(&self.base_ref),
                short(&self.head_ref),
                short(&self.head_ref)
            ),
            (None, false, FinishMode::Pr) => format!(
                "finished `{}`: commit {commit} pushed on `{}`; open the pull request against `{}`",
                self.work_item,
                short(&self.head_ref),
                short(&self.base_ref)
            ),
        };
        FinishReport {
            work_item: self.work_item,
            mode,
            dry_run: self.dry_run,
            success: failure.is_none(),
            steps: self.steps,
            failed_step: failure.as_ref().map(|(step, _)| *step),
            reason: failure.as_ref().map(|(_, f)| f.reason),
            review_status: self.review_status,
            review_waived: self.review_waived,
            message,
            recovery_hint: failure.map(|(_, f)| match fast_forwarded {
                Some(to) => after_catch_up_hint(to),
                None => f.hint.unwrap_or_else(|| default_hint(f.reason).to_string()),
            }),
            gate: self.gate,
            message_check: self.message_check,
            commit: if self.dry_run { None } else { self.commit },
            integration: self.integration,
            commit_paths: self.commit_paths,
            queue_wait_ms: self.queue_wait_ms,
            queue_busy: self.queue_busy,
            catch_up: self.catch_up,
        }
    }
}

/// `refs/heads/<name>` as `<name>`.
fn short(full_ref: &str) -> &str {
    full_ref.strip_prefix("refs/heads/").unwrap_or(full_ref)
}
