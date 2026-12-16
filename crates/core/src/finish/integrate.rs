use std::path::{Path, PathBuf};

use crate::config::FinishMode;
use crate::git::{GitRun, parse_worktrees, shell_quote};

use super::steps::STATUS;
use super::validate::{Failure, list_status_paths};
use super::{
    FailureReason as R, Integration, MergeIntegration, MergeMethod, PrIntegration, Run, StepResult,
    short,
};

impl Run {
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
    pub(super) fn base_worktree(&self) -> Result<Option<PathBuf>, Failure> {
        let listing = self.git_ok(&["worktree", "list", "--porcelain", "-z"])?;
        let worktrees = parse_worktrees(listing.as_bytes());
        let holder = worktrees
            .into_iter()
            .find(|w| !w.prunable && w.branch.as_deref() == Some(self.base_ref.as_str()));
        Ok(holder.map(|w| w.path))
    }

    /// `None` when the worktree that holds the base is clean, else `(message, dirty paths)`.
    /// Shared by `PreFlight` and `Integrate`: the same status query, so both agree.
    pub(super) fn base_worktree_dirt(
        &self,
        holder: &Path,
    ) -> Result<Option<(String, String)>, Failure> {
        let status = self.git_in(holder, &STATUS)?;
        if status.success() && status.stdout.trim().is_empty() {
            return Ok(None);
        }
        let paths = list_status_paths(&status.stdout);
        let why = format!(
            "`{}` is checked out in {} and that worktree is not clean ({paths}); it was not touched",
            short(&self.base_ref),
            holder.display(),
        );
        Ok(Some((why, paths)))
    }

    /// `git merge --ff-only` in the worktree that holds the base, once it is known to be clean.
    fn fast_forward_worktree(&self, holder: &Path, commit: &str) -> Result<(), Failure> {
        let dir = shell_quote(&holder.to_string_lossy());
        let manual = format!("git -C {dir} merge -q --ff-only --no-overwrite-ignore {commit}");
        if let Some((why, _)) = self.base_worktree_dirt(holder)? {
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
            // Reconciling (a rebase, a merge) replaces the delivery commit as the branch tip:
            // the hint pushes the branch, never the original commit.
            let branch = shell_quote(&self.head_ref);
            let next = format!(
                "`git fetch {remote}`, reconcile `{}` with it, then push the reconciled branch tip (not {commit}, which a rebase replaces): `git push {remote} {branch}`",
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
            "nothing was rolled back: the delivery commit {commit} is on `{}`. {next}To undo it instead, run `{}` (only if nothing was committed since): the branch moves back, your changes stay in the working tree and the item file is restored; then finish again",
            short(&self.head_ref),
            self.undo_command()
        )
    }
}
