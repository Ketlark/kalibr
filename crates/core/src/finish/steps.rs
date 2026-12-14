use std::path::{Path, PathBuf};

use crate::config::FinishMode;
use crate::gate::run_gate;
use crate::git::{GitRun, ScratchDir, git_run, parse_worktrees, shell_quote};
use crate::review::check_review_policy_in;
use crate::work_item::{Board, portable_path};

use super::validate::{
    Failure, build_commit_message, ensure, find_trailer_injection, list_paths,
    validate_commit_message, verify_deletion_only, verify_trailer,
};
use super::{
    FailureReason as R, Integration, MergeIntegration, MergeMethod, PrIntegration, Run, StepResult,
    short,
};

/// Files whose presence means a Git operation is in progress (`git rev-parse --git-path`).
/// `git status` that never writes to the index (no stat refresh), also in a dry run.
const STATUS: [&str; 3] = ["--no-optional-locks", "status", "--porcelain"];

const OPERATION_MARKERS: [&str; 5] = [
    "MERGE_HEAD",
    "rebase-merge",
    "rebase-apply",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
];

impl Run {
    // ----- git helpers -------------------------------------------------------------------

    /// `git -C <dir> <args>` with literal pathspecs (an ID such as `X*` is a file name); a
    /// non-zero exit is data.
    fn git_in(&self, dir: &Path, args: &[&str]) -> Result<GitRun, Failure> {
        git_run(dir, args, &[("GIT_LITERAL_PATHSPECS", "1")]).map_err(|e| Failure::git(&e))
    }

    fn git(&self, args: &[&str]) -> Result<GitRun, Failure> {
        self.git_in(&self.top, args)
    }

    /// [`Run::git`] with hooks disabled: `hooks` is `core.hooksPath=<empty private dir>`.
    fn git_no_hooks(&self, hooks: &str, args: &[&str]) -> Result<GitRun, Failure> {
        let mut full = vec!["-c", hooks];
        full.extend_from_slice(args);
        self.git(&full)
    }

    /// Like [`Run::git`] but a non-zero exit is a [`R::GitError`]; returns stdout.
    fn git_ok(&self, args: &[&str]) -> Result<String, Failure> {
        let run = self.git(args)?;
        ensure(run.success(), R::GitError, || {
            format!("git {} failed: {}", args.join(" "), run.diagnostic())
        })?;
        Ok(run.stdout)
    }

    /// `(full ref HEAD is on, commit oid)`; the ref is `HEAD` itself when detached.
    fn head_state(&self) -> Result<(String, String), Failure> {
        let run = self.git(&["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"])?;
        let mut lines = run.stdout.lines();
        match (run.success(), lines.next(), lines.next()) {
            (true, Some(oid), Some(name)) => Ok((name.to_string(), oid.to_string())),
            _ => Err(Failure::new(R::HeadUnavailable, "HEAD has no commit yet")),
        }
    }

    // ----- PreFlight ---------------------------------------------------------------------

    pub(super) fn pre_flight(&mut self) -> StepResult {
        validate_commit_message(&self.message)
            .map_err(|problem| Failure::new(R::InvalidMessage, problem))?;
        let trailer = &self.config.trailer;
        if let Some(line) = find_trailer_injection(&self.message, trailer) {
            let why = format!("line {line} of the message starts with `{trailer}:`");
            return Err(Failure::new(R::TrailerInMessage, why));
        }
        ensure(self.config.gate.is_some(), R::GateNotConfigured, || {
            "no `[gate]` configured: finish refuses to close an item without running it".into()
        })?;

        let (head_ref, head_oid) = self.head_state()?;
        ensure(
            head_ref.starts_with("refs/heads/"),
            R::HeadUnavailable,
            || "HEAD is detached: finish needs a branch".into(),
        )?;
        (self.head_ref, self.head_oid) = (head_ref, head_oid);
        self.base_ref = format!("refs/heads/{}", self.config.base_branch);
        let base = self.git(&["show-ref", "--verify", "--hash", &self.base_ref])?;
        ensure(base.success(), R::BaseNotLocalBranch, || {
            let name = &self.config.base_branch;
            format!("`base_branch = \"{name}\"` is not a local branch")
        })?;
        self.base_oid = base.stdout.trim().to_string();
        let pr_on_base =
            self.config.finish_mode == FinishMode::Pr && self.head_ref == self.base_ref;
        ensure(!pr_on_base, R::OnBaseBranch, || {
            format!("pr mode: `{}` is the base branch", short(&self.head_ref))
        })?;

        self.check_clean()?;
        let load = Board::load_with_top_level(&self.top, &self.top, &self.config)
            .and_then(|board| board.get(&self.work_item).map(|item| (board, item)));
        let (board, item) =
            load.map_err(|e| Failure::new(R::WorkItemUnavailable, e.to_string()))?;
        self.item_path = portable_path(&item.path);
        self.board = Some(board);

        // finish never rewrites history: the base must already be part of this branch.
        let ancestry = self.git(&[
            "merge-base",
            "--is-ancestor",
            &self.base_oid,
            &self.head_oid,
        ])?;
        match ancestry.code {
            Some(0) => {}
            Some(1) => {
                let why = format!(
                    "`{}` does not contain `{}` ({}): the base moved ahead of this branch",
                    short(&self.head_ref),
                    short(&self.base_ref),
                    self.base_oid
                );
                return Err(Failure::new(R::BehindBase, why));
            }
            _ => return Err(Failure::new(R::GitError, ancestry.diagnostic())),
        }
        if self.config.finish_mode == FinishMode::Pr {
            self.resolve_remote()?;
        }
        Ok(format!(
            "branch `{}` at {} contains `{}`, tree clean",
            short(&self.head_ref),
            self.head_oid,
            short(&self.base_ref)
        ))
    }

    /// No Git operation in progress and nothing staged, modified or untracked.
    fn check_clean(&self) -> Result<(), Failure> {
        let mut args = vec!["rev-parse"];
        for marker in OPERATION_MARKERS {
            args.extend(["--git-path", marker]);
        }
        let paths = self.git_ok(&args)?;
        let busy = paths
            .lines()
            .zip(OPERATION_MARKERS)
            .find(|(path, _)| self.top.join(path).exists());
        if let Some((_, marker)) = busy {
            let why = format!("a Git operation is in progress in this worktree ({marker})");
            return Err(Failure::new(R::OperationInProgress, why));
        }
        let status = self.git_ok(&STATUS)?;
        ensure(status.trim().is_empty(), R::DirtyWorkingTree, || {
            format!("the working tree is not clean: {}", list_paths(&status))
        })
    }

    /// `branch.<name>.remote`, else `origin`; it must have a push URL.
    fn resolve_remote(&mut self) -> Result<(), Failure> {
        let key = format!("branch.{}.remote", short(&self.head_ref));
        let configured = self.git(&["config", "--get", &key])?;
        let name = configured.stdout.trim();
        let name = if configured.success() && !name.is_empty() {
            name
        } else {
            "origin"
        };
        let url = self.git(&["remote", "get-url", "--push", name])?;
        ensure(url.success(), R::RemoteUnavailable, || {
            format!("remote `{name}` is not usable: {}", url.diagnostic())
        })?;
        self.remote = name.to_string();
        Ok(())
    }

    // ----- Gate --------------------------------------------------------------------------

    pub(super) fn gate_step(&mut self) -> StepResult {
        let report = run_gate(&self.top, &self.config, None, self.gate_output)
            .map_err(|e| Failure::new(R::GateError, e.to_string()))?;
        let (passed, ms) = (report.passed, report.duration_ms);
        let exit = report
            .exit_code
            .map_or("signal".into(), |c| format!("exit {c}"));
        self.gate = Some(report);

        // The gate runs arbitrary code: it must leave the tree clean and HEAD where it was,
        // whether it passed or not.
        let mut changes = Vec::new();
        let status = self.git_ok(&STATUS)?;
        if !status.trim().is_empty() {
            changes.push(format!("the working tree changed: {}", list_paths(&status)));
        }
        if self.head_state().ok() != Some((self.head_ref.clone(), self.head_oid.clone())) {
            changes.push("HEAD moved or switched branch".to_string());
        }
        let changes = changes.join("; ");
        if !passed {
            let also = if changes.is_empty() {
                String::new()
            } else {
                format!("; it also changed the repository: {changes}")
            };
            return Err(Failure::new(
                R::GateFailed,
                format!("gate failed ({exit}) after {ms} ms{also}"),
            ));
        }
        ensure(changes.is_empty(), R::GateSideEffects, || {
            format!("the gate changed the repository: {changes}")
        })?;
        Ok(format!("gate passed in {ms} ms, repository unchanged"))
    }

    // ----- ReviewCheck -------------------------------------------------------------------

    pub(super) fn review_check(&mut self) -> StepResult {
        let Some(board) = self.board.as_ref() else {
            return Err(Failure::new(
                R::ReviewUnavailable,
                "the backlog was not loaded",
            ));
        };
        let (base, base_oid) = (Some(self.base_ref.as_str()), Some(self.base_oid.as_str()));
        let report = check_review_policy_in(
            &self.top,
            board,
            &self.config,
            &self.work_item,
            base,
            base_oid,
        )
        .map_err(|e| Failure::new(R::ReviewUnavailable, e.to_string()))?;
        self.review_status = Some(report.status);
        let status = report.status.as_str();
        ensure(report.status.is_satisfied(), R::ReviewNotSatisfied, || {
            let matched = report.matched_paths.len();
            let item = &self.work_item;
            format!(
                "review of `{item}` is `{status}` ({matched} changed path(s) match `[review].required_on`)"
            )
        })?;
        Ok(format!("review {status}"))
    }

    // ----- Commit ------------------------------------------------------------------------

    /// `git rm` the work item and `git commit` it with the delivery trailer, with no hook
    /// running. Commit settings still apply, so the trailer and the deletion-only diff are
    /// verified on the new `HEAD` afterwards.
    pub(super) fn commit_step(&mut self) -> StepResult {
        // No hook runs for the delivery commit (an empty private directory is its hooks path):
        // a `pre-commit`, `post-commit` or `post-index-change` hook could otherwise rewrite
        // what was reviewed, and on the base branch the commit *is* the integration.
        let hooks_dir =
            ScratchDir::create().map_err(|e| Failure::new(R::CommitFailed, e.to_string()))?;
        let hooks = format!("core.hooksPath={}", hooks_dir.path().display());
        let removal = self.git_no_hooks(&hooks, &["rm", "-q", "--", &self.item_path])?;
        ensure(removal.success(), R::CommitFailed, || {
            format!("git rm {} failed: {}", self.item_path, removal.diagnostic())
        })?;
        let message = build_commit_message(&self.message, &self.config.trailer, &self.work_item);
        let commit = self.git_no_hooks(&hooks, &["commit", "-q", "-m", &message])?;
        if !commit.success() {
            let mut why = format!("git commit failed: {}", commit.diagnostic());
            if let Err(problem) = self.restore_item(&hooks) {
                why.push_str(&format!("; restoring the work item file failed: {problem}"));
            }
            return Err(Failure::new(R::CommitFailed, why));
        }

        let format = format!(
            "--format=%H%n%(trailers:key={},valueonly,unfold)",
            self.config.trailer
        );
        let log = self.git_ok(&["log", "-1", &format])?;
        let oid = log.lines().next().unwrap_or_default().trim().to_string();
        self.commit = Some(oid.clone());
        let diff = self.git_ok(&[
            "diff-tree",
            "-r",
            "-z",
            "--no-renames",
            "--name-status",
            &self.head_oid,
            &oid,
        ])?;
        // Defense in depth: the commit must be the reviewed tree minus the item, with the trailer.
        let checked = verify_trailer(&log, &self.config.trailer, &self.work_item)
            .and_then(|()| verify_deletion_only(&diff, &self.item_path));
        if let Err(problem) = checked {
            let place = if self.head_ref == self.base_ref {
                format!(
                    "is now the tip of the base branch `{}`",
                    short(&self.base_ref)
                )
            } else {
                format!(
                    "is on `{}` and nothing was integrated",
                    short(&self.head_ref)
                )
            };
            let hint = format!(
                "commit {oid} {place}: undo it with `git reset --keep {}`, fix the setting that changed the message or the content (a commit template, `commit.cleanup`, ...), then finish again",
                self.head_oid
            );
            return Err(Failure::new(R::CommitFailed, problem).with_hint(hint));
        }
        Ok(format!("committed {oid} on `{}`", short(&self.head_ref)))
    }

    /// Undo `git rm` after a failed `git commit`: unstage and restore the file.
    fn restore_item(&self, hooks: &str) -> Result<(), String> {
        let path = self.item_path.as_str();
        let unstage = self.git_no_hooks(hooks, &["reset", "-q", "HEAD", "--", path]);
        let restore = self.git_no_hooks(hooks, &["checkout", "--", path]);
        for run in [unstage, restore] {
            let run = run.map_err(|failure| failure.message)?;
            ensure(run.success(), R::GitError, || run.diagnostic()).map_err(|f| f.message)?;
        }
        Ok(())
    }

    // ----- Integrate ---------------------------------------------------------------------

    /// One standard Git command. Nothing is rolled back when it fails: the delivery commit
    /// stays on the feature branch and the hint says how to finish or undo it by hand.
    pub(super) fn integrate(&mut self) -> StepResult {
        let commit = self.commit.clone().unwrap_or_default();
        let result = match self.config.finish_mode {
            FinishMode::Merge => self.integrate_merge(&commit),
            FinishMode::Pr => self.integrate_pr(&commit),
        };
        result.map_err(|failure| match failure.hint {
            Some(_) => failure,
            None => {
                let hint = self.kept_commit_hint(&commit, None);
                failure.with_hint(hint)
            }
        })
    }

    fn integrate_merge(&mut self, commit: &str) -> StepResult {
        let base = short(&self.base_ref).to_string();
        let (method, detail) = if self.head_ref == self.base_ref {
            (
                MergeMethod::CurrentBranch,
                format!("`{base}` is the current branch"),
            )
        } else if let Some(holder) = self.base_worktree()? {
            self.fast_forward_worktree(&holder, commit)?;
            (
                MergeMethod::WorktreeSync,
                format!("fast-forwarded `{base}` in {}", holder.display()),
            )
        } else {
            self.update_base_ref(commit)?;
            (
                MergeMethod::UpdateRef,
                format!("moved `{base}` with update-ref"),
            )
        };
        self.integration = Some(Integration::Merge(MergeIntegration {
            base,
            branch: short(&self.head_ref).to_string(),
            commit: commit.to_string(),
            method,
            previous_base: Some(self.base_oid.clone()),
        }));
        Ok(format!("{detail} to {commit}"))
    }

    /// The other worktree that has the base branch checked out, if any.
    fn base_worktree(&self) -> Result<Option<PathBuf>, Failure> {
        let listing = self.git_ok(&["worktree", "list", "--porcelain", "-z"])?;
        let worktrees = parse_worktrees(listing.as_bytes());
        let holder = worktrees
            .into_iter()
            .find(|w| !w.prunable && w.branch.as_deref() == Some(self.base_ref.as_str()));
        Ok(holder.map(|w| w.path))
    }

    /// `git merge --ff-only` in the worktree that holds the base, once it is known to be clean.
    fn fast_forward_worktree(&self, holder: &Path, commit: &str) -> Result<(), Failure> {
        let dir = shell_quote(&holder.to_string_lossy());
        let manual = format!("git -C {dir} merge -q --ff-only --no-overwrite-ignore {commit}");
        let status = self.git_in(holder, &STATUS)?;
        if !status.success() || !status.stdout.trim().is_empty() {
            let why = format!(
                "`{}` is checked out in {} and that worktree is not clean ({}); it was not touched",
                short(&self.base_ref),
                holder.display(),
                list_paths(&status.stdout)
            );
            let next = format!("clean that worktree, then run `{manual}`");
            let hint = self.kept_commit_hint(commit, Some(&next));
            return Err(Failure::new(R::IntegrateTargetDirty, why).with_hint(hint));
        }
        // The base must still be where PreFlight saw it: a compatible fast-forward during the
        // gate would otherwise slip through `--ff-only`.
        let head = self.git_in(holder, &["rev-parse", "HEAD"])?;
        if head.stdout.trim() != self.base_oid {
            let detail = format!("the worktree's HEAD is {}", head.stdout.trim());
            return Err(self.integrate_failure(commit, &manual, &detail));
        }
        // `--no-overwrite-ignore`: an ignored file there (`.env`) is data, never overwritten.
        let args = ["merge", "-q", "--ff-only", "--no-overwrite-ignore", commit];
        let merge = self.git_in(holder, &args)?;
        merge
            .success()
            .then_some(())
            .ok_or_else(|| self.integrate_failure(commit, &manual, &merge.diagnostic()))
    }

    /// Move the base with one guarded `update-ref`: Git refuses it if the base moved.
    fn update_base_ref(&self, commit: &str) -> Result<(), Failure> {
        let base = shell_quote(&self.base_ref);
        let manual = format!("git update-ref {base} {commit} {}", self.base_oid);
        let update = self.git(&["update-ref", &self.base_ref, commit, &self.base_oid])?;
        update
            .success()
            .then_some(())
            .ok_or_else(|| self.integrate_failure(commit, &manual, &update.diagnostic()))
    }

    /// A refused base update is `RefMoved` when the base is no longer where `PreFlight` saw it.
    fn integrate_failure(&self, commit: &str, manual: &str, detail: &str) -> Failure {
        let now = self.git(&["show-ref", "--verify", "--hash", &self.base_ref]);
        let now = now
            .ok()
            .filter(GitRun::success)
            .map(|run| run.stdout.trim().to_string());
        let base = short(&self.base_ref);
        let (reason, why, next) = if now.as_deref() == Some(self.base_oid.as_str()) {
            let next = format!("fix the problem above, then run `{manual}`");
            (
                R::GitError,
                format!("updating `{base}` failed: {detail}"),
                next,
            )
        } else {
            let why = format!(
                "`{base}` moved while finish was running (pinned {}, now {}): {}",
                self.base_oid,
                now.as_deref().unwrap_or("unreadable"),
                detail
            );
            let next = format!(
                "`{base}` moved, so it cannot be fast-forwarded: after undoing, rebase onto it and re-run the gate and the review"
            );
            (R::RefMoved, why, next)
        };
        Failure::new(reason, why).with_hint(self.kept_commit_hint(commit, Some(&next)))
    }

    fn integrate_pr(&mut self, commit: &str) -> StepResult {
        let refspec = format!("{commit}:{}", self.head_ref);
        let push = self.git(&["push", &self.remote, &refspec])?;
        if !push.success() {
            let remote = shell_quote(&self.remote);
            let next = format!(
                "`git fetch {remote}`, reconcile `{}` with it, then run `git push {remote} {refspec}`",
                short(&self.head_ref)
            );
            let why = format!("`git push {}` failed: {}", self.remote, push.diagnostic());
            let hint = self.kept_commit_hint(commit, Some(&next));
            return Err(Failure::new(R::PushRejected, why).with_hint(hint));
        }
        self.integration = Some(Integration::Pr(PrIntegration {
            remote: self.remote.clone(),
            branch: short(&self.head_ref).to_string(),
            base: short(&self.base_ref).to_string(),
            commit: commit.to_string(),
        }));
        Ok(format!(
            "pushed {commit} to `{}` on `{}`",
            short(&self.head_ref),
            self.remote
        ))
    }

    /// Where the commit is, how to finish by hand (`next`) and how to undo it.
    fn kept_commit_hint(&self, commit: &str, next: Option<&str>) -> String {
        let next = next.map_or_else(String::new, |next| format!("{next}. "));
        format!(
            "nothing was rolled back: the delivery commit {commit} is on `{}`. {next}To undo it instead, run `git reset --keep {}` (only if nothing was committed since) and finish again",
            short(&self.head_ref),
            self.head_oid
        )
    }
}
