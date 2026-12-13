use std::path::{Path, PathBuf};

use crate::config::{FinishMode, ProjectConfig};
use crate::gate::{GateOutput, GateReport};
use crate::git::{GitRun, ScratchDir, git_run_stdin, inert_git_config};
use crate::review::ReviewStatus;
use crate::work_item::{Board, portable_path};

use super::hints::{HintContext, manual_revert, recovery_hint};
use super::inspect::{
    Capture, ConfigEntry, RefTable, Snapshot, local_config_text, parse_config, present_markers,
};
use super::validate::{HeadFile, parse_head_file, short_ref};
use super::{
    BaseMove, Failure, FailureReason, FeatureMove, FinishReport, FinishRequest, FinishStep,
    Integration, REFS_FORMAT, RollbackState, STATUS_ARGS, StepOk, StepReport, StepResult,
    StepStatus, mode_name,
};

pub(super) struct Run {
    pub(super) top: PathBuf,
    pub(super) git_dir: PathBuf,
    pub(super) scratch: ScratchDir,
    pub(super) inert: Vec<String>,
    pub(super) config: ProjectConfig,
    pub(super) work_item: String,
    pub(super) message: String,
    pub(super) dry_run: bool,
    pub(super) gate_output: GateOutput,
    pub(super) items_dir: String,
    // Pinned by PreFlight: nothing re-reads these after the gate.
    pub(super) item_path: String,
    pub(super) head_ref: String,
    pub(super) head_oid: String,
    pub(super) base_ref: String,
    pub(super) base_oid: String,
    pub(super) remote: String,
    pub(super) push_url: String,
    /// The other worktree that has the base branch checked out, if any.
    pub(super) base_holder: Option<PathBuf>,
    /// The backlog loaded once in PreFlight and reused by the review check (the gate may not
    /// change a tracked file: that is verified).
    pub(super) board: Option<Board>,
    /// Does the filesystem ignore letter case (probed once in PreFlight)?
    /// `GIT_GRAFT_FILE` value for every git call: an empty file.
    pub(super) graft_env: String,
    // Progress.
    pub(super) baseline: Option<Capture>,
    pub(super) review_status: Option<ReviewStatus>,
    pub(super) gate: Option<GateReport>,
    pub(super) commit: Option<String>,
    pub(super) commit_tree: String,
    pub(super) integration: Option<Integration>,
    pub(super) feature_move: Option<FeatureMove>,
    pub(super) base_move: Option<BaseMove>,
    pub(super) base_worktree: String,
    pub(super) remote_tip: Option<String>,
    pub(super) heads_before: Option<RefTable>,
    pub(super) keep_commit: bool,
    /// The remote took the finish commit (PR mode): it is published, whatever happens locally.
    pub(super) published: bool,
    pub(super) steps: Vec<StepReport>,
}

impl Run {
    pub(super) fn new(
        top: PathBuf,
        scratch: ScratchDir,
        hooks_dir: &Path,
        grafts: &Path,
        config: &ProjectConfig,
        request: &FinishRequest<'_>,
        gate_output: GateOutput,
    ) -> Self {
        let items_dir = portable_path(
            &Path::new(&config.work_items_dir)
                .components()
                .collect::<PathBuf>(),
        );
        Self {
            top,
            git_dir: PathBuf::new(),
            scratch,
            inert: inert_git_config(hooks_dir),
            config: config.clone(),
            work_item: request.work_item_id.to_string(),
            message: request.message.to_string(),
            dry_run: request.dry_run,
            gate_output,
            items_dir,
            item_path: String::new(),
            head_ref: String::new(),
            head_oid: String::new(),
            base_ref: String::new(),
            base_oid: String::new(),
            remote: String::new(),
            push_url: String::new(),
            base_holder: None,
            board: None,
            graft_env: grafts.to_string_lossy().into_owned(),
            baseline: None,
            review_status: None,
            gate: None,
            commit: None,
            commit_tree: String::new(),
            integration: None,
            feature_move: None,
            base_move: None,
            base_worktree: String::new(),
            remote_tip: None,
            heads_before: None,
            keep_commit: false,
            published: false,
            steps: Vec::new(),
        }
    }

    pub(super) fn run(mut self) -> FinishReport {
        let mut cursor = Some(FinishStep::PreFlight);
        while let Some(step) = cursor {
            let result = if self.dry_run && !step.runs_in_dry_run() {
                Ok(self.plan(step))
            } else {
                self.execute(step)
            };
            match result {
                Ok(ok) => {
                    self.steps.push(StepReport {
                        step,
                        status: ok.status,
                        detail: ok.detail,
                    });
                    cursor = step.next();
                }
                Err(failure) => return self.fail(step, failure),
            }
        }
        self.succeed()
    }

    pub(super) fn execute(&mut self, step: FinishStep) -> StepResult {
        match step {
            FinishStep::PreFlight => self.pre_flight(),
            FinishStep::Gate => self.gate_step(),
            FinishStep::ReviewCheck => self.review_check(),
            FinishStep::Commit => self.commit_step(),
            FinishStep::Integrate => self.integrate(),
        }
    }

    /// What a dry run reports for a step it does not execute.
    pub(super) fn plan(&self, step: FinishStep) -> StepOk {
        let detail = match step {
            FinishStep::Gate => self
                .config
                .gate
                .as_ref()
                .map_or_else(String::new, |gate| format!("run `{}`", gate.command)),
            FinishStep::Commit => format!(
                "build a commit without `{}` on top of {} with `{}: {}`, using plumbing (no hooks)",
                self.item_path, self.head_oid, self.config.trailer, self.work_item
            ),
            FinishStep::Integrate => match self.config.finish_mode {
                FinishMode::Merge if self.head_ref == self.base_ref => format!(
                    "move `{}` (the base branch) by compare-and-swap and sync this worktree",
                    short_ref(&self.head_ref)
                ),
                FinishMode::Merge => format!(
                    "move `{}` then `{}` by compare-and-swap, never a merge commit",
                    short_ref(&self.head_ref),
                    short_ref(&self.base_ref)
                ),
                FinishMode::Pr => format!(
                    "move `{}` by compare-and-swap, then push it to `{}`",
                    short_ref(&self.head_ref),
                    self.remote
                ),
            },
            FinishStep::PreFlight | FinishStep::ReviewCheck => String::new(),
        };
        StepOk {
            status: StepStatus::Planned,
            detail: Some(detail),
        }
    }

    // ----- git plumbing helpers ----------------------------------------------------------

    /// `git -C <dir> <inert -c> <args>` with literal pathspecs and replacement objects
    /// disabled; a non-zero exit is data.
    pub(super) fn exec(
        &self,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> std::result::Result<GitRun, Failure> {
        self.exec_stdin(dir, args, env, &[])
    }

    pub(super) fn exec_stdin(
        &self,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        stdin: &[u8],
    ) -> std::result::Result<GitRun, Failure> {
        let mut full: Vec<&str> = self.inert.iter().map(String::as_str).collect();
        full.extend_from_slice(args);
        let mut envs = vec![
            ("GIT_LITERAL_PATHSPECS", "1"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_GRAFT_FILE", self.graft_env.as_str()),
        ];
        envs.extend_from_slice(env);
        git_run_stdin(dir, &full, &envs, stdin).map_err(|e| Failure::git(&e))
    }

    pub(super) fn git(&self, args: &[&str]) -> std::result::Result<GitRun, Failure> {
        self.exec(&self.top, args, &[])
    }

    /// Like [`Run::git`] but a non-zero exit is a [`FailureReason::GitError`].
    pub(super) fn git_ok(&self, args: &[&str]) -> std::result::Result<String, Failure> {
        let run = self.git(args)?;
        if run.success() {
            Ok(run.stdout)
        } else {
            Err(Failure::new(
                FailureReason::GitError,
                format!("git {} failed: {}", args.join(" "), run.diagnostic()),
            ))
        }
    }

    /// HEAD, index (with flags) and status of the worktree at `dir`: three git processes.
    /// HEAD's *first* target, so a symbolic current branch is still visible as one
    /// (`rev-parse --symbolic-full-name` would resolve it to the final ref). The file is read
    /// directly; only a layout it cannot explain falls back to `symbolic-ref`.
    pub(super) fn first_head_target(
        &self,
        dir: &Path,
        git_dir: &str,
    ) -> std::result::Result<String, Failure> {
        Ok(
            match parse_head_file(
                std::fs::read_to_string(Path::new(git_dir).join("HEAD"))
                    .ok()
                    .as_deref(),
            ) {
                HeadFile::Symbolic(target) => target,
                HeadFile::Detached => "(detached HEAD)".to_string(),
                HeadFile::Unknown => {
                    let symbolic =
                        self.exec(dir, &["symbolic-ref", "-q", "--no-recurse", "HEAD"], &[])?;
                    if symbolic.code == Some(129) {
                        return Err(Failure::new(
                            FailureReason::UnsupportedRepository,
                            format!(
                                "finish needs Git 2.39 or newer (`git symbolic-ref --no-recurse`): {}",
                                symbolic.diagnostic()
                            ),
                        ));
                    }
                    if symbolic.success() {
                        symbolic.stdout.trim().to_string()
                    } else {
                        "(detached HEAD)".to_string()
                    }
                }
            },
        )
    }

    pub(super) fn snapshot(&self, dir: &Path) -> std::result::Result<Snapshot, Failure> {
        let cannot = |run: &GitRun| {
            Failure::new(
                FailureReason::GitError,
                format!("cannot inspect {}: {}", dir.display(), run.diagnostic()),
            )
        };
        // `symbolic-ref` names the *first* target of HEAD, so a symbolic current branch is still
        // visible as one (`rev-parse --symbolic-full-name` would resolve it to the final ref).
        let head = self.exec(
            dir,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--absolute-git-dir",
                "--git-common-dir",
                "HEAD",
            ],
            &[],
        )?;
        let (git_dir, common_dir, head_oid) = if head.success() {
            let mut lines = head.stdout.lines();
            (
                lines.next().unwrap_or_default().to_string(),
                lines.next().unwrap_or_default().to_string(),
                lines.next().unwrap_or_default().to_string(),
            )
        } else {
            // An unborn HEAD: no commit to name, but the branch still exists.
            let dirs = self.exec(
                dir,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--absolute-git-dir",
                    "--git-common-dir",
                ],
                &[],
            )?;
            if !dirs.success() {
                return Err(cannot(&dirs));
            }
            let mut lines = dirs.stdout.lines();
            (
                lines.next().unwrap_or_default().to_string(),
                lines.next().unwrap_or_default().to_string(),
                String::new(),
            )
        };
        let head_ref = self.first_head_target(dir, &git_dir)?;
        let index = self.exec(dir, &["ls-files", "-s", "-v", "-z"], &[])?;
        if !index.success() {
            return Err(cannot(&index));
        }
        let status = self.exec(dir, &STATUS_ARGS, &[])?;
        if !status.success() {
            return Err(cannot(&status));
        }
        Ok(Snapshot {
            git_dir: PathBuf::from(git_dir),
            common_dir: PathBuf::from(common_dir),
            head_ref,
            head_oid,
            index: index.stdout,
            status: status.stdout,
        })
    }

    /// The full repository state the gate must leave alone, plus every configuration entry
    /// (all scopes) for the PreFlight decisions.
    pub(super) fn capture(&self) -> std::result::Result<(Capture, Vec<ConfigEntry>), Failure> {
        let top = self.snapshot(&self.top)?;
        let refs = self.git_ok(&["for-each-ref", REFS_FORMAT])?;
        let worktrees = self.git_ok(&["worktree", "list", "--porcelain", "-z"])?;
        let config = parse_config(&self.git_ok(&["config", "--list", "--show-scope", "-z"])?);
        let capture = Capture {
            markers: present_markers(&top.git_dir),
            config: local_config_text(&config),
            top,
            refs,
            worktrees,
        };
        Ok((capture, config))
    }
}

impl Run {
    pub(super) fn hint_context(&self) -> HintContext {
        HintContext {
            work_item: self.work_item.clone(),
            trailer: self.config.trailer.clone(),
            head_ref: self.head_ref.clone(),
            base_ref: self.base_ref.clone(),
            items_dir: self.items_dir.clone(),
            remote: self.remote.clone(),
            base_worktree: self.base_worktree.clone(),
            review_status: self.review_status,
            remote_tip: self.remote_tip.clone(),
            commit: self.commit.clone().unwrap_or_default(),
            ..HintContext::default()
        }
    }

    pub(super) fn fail(mut self, step: FinishStep, failure: Failure) -> FinishReport {
        let mut reason = failure.reason;
        let mut message = failure.message;
        let mut ctx = self.hint_context();
        let rollback = if self.keep_commit {
            // The push may have succeeded: the local commit is deliberately kept. A command
            // that undoes it is offered only when the push is not known to have published it
            // and the feature ref and this worktree's HEAD are verifiably still finish's.
            ctx.published = self.published;
            ctx.manual_commands = Vec::new();
            if let Some(moved) = &self.feature_move {
                match self.ownership_problem(&moved.new) {
                    None if !self.published => {
                        ctx.manual_commands =
                            manual_revert(&self.head_ref, &moved.old, &moved.new, &self.top);
                    }
                    None => {}
                    Some(why) => ctx.notes.push(why),
                }
            }
            RollbackState::NotNeeded
        } else {
            self.rollback()
        };
        let mut status = StepStatus::Failed;
        match rollback {
            RollbackState::NotNeeded => {
                if !self.keep_commit {
                    self.commit = None;
                }
            }
            RollbackState::Verified { notes } => {
                status = StepStatus::RolledBack;
                ctx.rolled_back = notes.is_empty();
                ctx.notes = notes;
                self.commit = None;
            }
            RollbackState::Failed {
                problems,
                commands,
                notes,
                observed,
                commit_referenced,
            } => {
                if !commit_referenced {
                    self.commit = None;
                }
                reason = FailureReason::RollbackFailed;
                message = format!("{message}; ROLLBACK FAILED: {}", problems.join("; "));
                ctx.manual_commands = commands;
                ctx.notes = notes;
                ctx.observed = observed;
            }
        }
        self.steps.push(StepReport {
            step,
            status,
            detail: Some(message.clone()),
        });
        let mut next = step.next();
        while let Some(pending) = next {
            self.steps.push(StepReport {
                step: pending,
                status: StepStatus::NotRun,
                detail: None,
            });
            next = pending.next();
        }
        let hint = recovery_hint(reason, &ctx);
        self.report(false, Some((step, reason)), message, Some(hint))
    }

    pub(super) fn succeed(self) -> FinishReport {
        let message = if self.dry_run {
            format!(
                "dry run: `{}` can be finished ({} mode); no ref, index or file was changed",
                self.work_item,
                mode_name(&self.config.finish_mode)
            )
        } else {
            let commit = self.commit.clone().unwrap_or_default();
            match self.config.finish_mode {
                FinishMode::Merge => format!(
                    "finished `{}`: commit {commit} integrated into `{}`",
                    self.work_item,
                    short_ref(&self.base_ref)
                ),
                FinishMode::Pr => format!(
                    "finished `{}`: commit {commit} pushed on `{}`; open the pull request against `{}`",
                    self.work_item,
                    short_ref(&self.head_ref),
                    short_ref(&self.base_ref)
                ),
            }
        };
        self.report(true, None, message, None)
    }

    pub(super) fn report(
        self,
        success: bool,
        failed: Option<(FinishStep, FailureReason)>,
        message: String,
        recovery_hint: Option<String>,
    ) -> FinishReport {
        FinishReport {
            work_item: self.work_item,
            mode: self.config.finish_mode,
            dry_run: self.dry_run,
            success,
            steps: self.steps,
            failed_step: failed.map(|(step, _)| step),
            reason: failed.map(|(_, reason)| reason),
            review_status: self.review_status,
            message,
            recovery_hint,
            gate: self.gate,
            commit: if self.dry_run { None } else { self.commit },
            integration: self.integration,
        }
    }
}
