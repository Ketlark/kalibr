use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::config::FinishMode;
use crate::git::{GitRun, parse_worktrees};

use super::collisions::{find_collisions, gitlink_paths, parse_raw_changes};
use super::engine::Run;
use super::inspect::{RefTable, capped, classify_status, present_markers, rebase_targets};
use super::validate::{
    PushOutcome, classify_push_outcome, describe_ref, holder_problem, post_push_problem,
    redact_url, rejected_push_lines, remote_ref_value, short_ref, unexpected_ref,
};
use super::{
    BaseMove, BasePlan, Failure, FailureReason, FeatureMove, Integration, MergeIntegration,
    MergeMethod, PrIntegration, RAW_DIFF_ARGS, REFS_FORMAT, STATUS_ARGS, StepResult, done,
};

impl Run {
    // ----- Integrate ---------------------------------------------------------------------

    pub(super) fn integrate(&mut self) -> StepResult {
        let (Some(commit), Some(_)) = (self.commit.clone(), self.baseline.clone()) else {
            return Err(Failure::new(
                FailureReason::GitError,
                "no verified finish commit to integrate",
            ));
        };
        self.recheck_before_mutation()?;
        match self.config.finish_mode {
            FinishMode::Merge => self.integrate_merge(&commit),
            FinishMode::Pr => self.integrate_pr(&commit),
        }
    }

    /// Right before the first ref moves: both branches are still direct refs holding the pinned
    /// values and the worktree list is the one the gate verified. (The transaction that
    /// follows is the real guard.)
    pub(super) fn recheck_before_mutation(&mut self) -> std::result::Result<(), Failure> {
        let heads = RefTable::parse(&self.git_ok(&["for-each-ref", REFS_FORMAT, "refs/heads/"])?);
        for (name, pinned) in [
            (&self.head_ref, &self.head_oid),
            (&self.base_ref, &self.base_oid),
        ] {
            if heads.is_symbolic(name) || heads.oid(name) != Some(pinned.as_str()) {
                return Err(Failure::new(
                    FailureReason::RefMoved,
                    format!(
                        "{name} changed before finish could integrate: pinned {pinned}, now {}",
                        describe_ref(&heads, name)
                    ),
                ));
            }
        }
        let worktrees = self.git_ok(&["worktree", "list", "--porcelain", "-z"])?;
        if self
            .baseline
            .as_ref()
            .is_some_and(|b| b.worktrees != worktrees)
        {
            return Err(Failure::new(
                FailureReason::RefMoved,
                "the list of worktrees changed since the gate was verified",
            ));
        }
        self.heads_before = Some(heads);
        Ok(())
    }

    /// Move one or more branches in ONE `git update-ref --stdin` transaction (`start`,
    /// `update <ref> <new> <old>` per ref, `prepare`, `commit`) with `--no-deref`: every ref
    /// moves or none does, and a ref that turned into a symbolic ref is overwritten itself,
    /// never its target.
    pub(super) fn ref_transaction(
        &self,
        updates: &[(&str, &str, &str)],
    ) -> std::result::Result<(), Failure> {
        let message = format!("kalibr finish {}", self.work_item);
        let mut input = String::from("start\0");
        for (name, new, old) in updates {
            input.push_str(&format!("update {name}\0{new}\0{old}\0"));
        }
        input.push_str("prepare\0commit\0");
        let run = self.exec_stdin(
            &self.top,
            &["update-ref", "--no-deref", "-z", "--stdin", "-m", &message],
            &[],
            input.as_bytes(),
        )?;
        if run.success() {
            Ok(())
        } else {
            Err(self.transaction_failure(updates, &run))
        }
    }

    /// Classify a failed transaction: a ref really changed (value or kind), or git could not
    /// lock or write it.
    pub(super) fn transaction_failure(
        &self,
        updates: &[(&str, &str, &str)],
        run: &GitRun,
    ) -> Failure {
        let heads = self
            .git_ok(&["for-each-ref", REFS_FORMAT, "refs/heads/"])
            .map(|raw| RefTable::parse(&raw));
        if let Ok(heads) = heads {
            for (name, _, old) in updates {
                if heads.is_symbolic(name) || heads.oid(name) != Some(*old) {
                    return Failure::new(
                        FailureReason::RefMoved,
                        format!(
                            "{name} changed while finish was running: expected {old}, now {} ({})",
                            describe_ref(&heads, name),
                            run.diagnostic()
                        ),
                    );
                }
            }
        }
        Failure::new(
            FailureReason::RefUpdateFailed,
            format!(
                "git could not update {}: {}",
                updates
                    .iter()
                    .map(|(name, _, _)| *name)
                    .collect::<Vec<_>>()
                    .join(" and "),
                run.diagnostic()
            ),
        )
    }

    /// Every named branch is a direct ref holding the given value.
    pub(super) fn verify_refs(
        &self,
        expected: &[(&str, &str)],
    ) -> std::result::Result<(), Failure> {
        let heads = RefTable::parse(&self.git_ok(&["for-each-ref", REFS_FORMAT, "refs/heads/"])?);
        match unexpected_ref(&heads, expected) {
            Some(why) => Err(Failure::new(FailureReason::RefMoved, why)),
            None => Ok(()),
        }
    }

    /// After `read-tree -m -u`: the item is gone from the disk of `dir`, its index is exactly
    /// the finish commit's tree and, when `with_status`, nothing else differs. (`read-tree -u`
    /// only warns when it cannot unlink or write a file, so a zero exit proves nothing.)
    pub(super) fn verify_synced(
        &self,
        dir: &Path,
        with_status: bool,
    ) -> std::result::Result<(), Failure> {
        let wrong = |why: String| Failure::new(FailureReason::SyncFailed, why);
        if dir.join(&self.item_path).symlink_metadata().is_ok() {
            return Err(wrong(format!(
                "`{}` still exists in {} after the update",
                self.item_path,
                dir.display()
            )));
        }
        let tree = self.exec(dir, &["write-tree"], &[])?;
        if !tree.success() || tree.stdout.trim() != self.commit_tree {
            return Err(wrong(format!(
                "the index of {} is not the tree of the finish commit ({})",
                dir.display(),
                if tree.success() {
                    tree.stdout.trim().to_string()
                } else {
                    tree.diagnostic()
                }
            )));
        }
        if with_status {
            let status = self.exec(dir, &STATUS_ARGS, &[])?;
            let summary = classify_status(&status.stdout);
            if !status.success() || summary.is_dirty() {
                return Err(wrong(format!(
                    "{} does not match the finish commit after the update ({})",
                    dir.display(),
                    if status.success() {
                        summary.describe()
                    } else {
                        status.diagnostic()
                    }
                )));
            }
        }
        Ok(())
    }

    /// Record the feature move in the ledger and sync this worktree (index and files) with
    /// `read-tree -m -u`, then verify the delivery. A failure leaves the ledger so `rollback`
    /// can revert it.
    pub(super) fn sync_this_worktree(&mut self, new: &str) -> std::result::Result<(), Failure> {
        let old = self.head_oid.clone();
        self.feature_move = Some(FeatureMove {
            old: old.clone(),
            new: new.to_string(),
            synced: true,
        });
        let sync = self.git(&["read-tree", "-m", "-u", &old, new])?;
        if !sync.success() {
            return Err(Failure::new(
                FailureReason::SyncFailed,
                format!(
                    "git read-tree -m -u failed in this worktree: {}",
                    sync.diagnostic()
                ),
            ));
        }
        self.verify_synced(&self.top, false)
    }

    /// Move only the feature branch (a transaction of one) and sync this worktree.
    pub(super) fn move_feature(&mut self, new: &str) -> std::result::Result<(), Failure> {
        let (head_ref, old) = (self.head_ref.clone(), self.head_oid.clone());
        self.ref_transaction(&[(&head_ref, new, &old)])?;
        self.sync_this_worktree(new)
    }

    pub(super) fn integrate_merge(&mut self, commit: &str) -> StepResult {
        let base_short = short_ref(&self.base_ref).to_string();
        let branch_short = short_ref(&self.head_ref).to_string();
        let (head_ref, base_ref) = (self.head_ref.clone(), self.base_ref.clone());
        let mut payload = MergeIntegration {
            base: base_short.clone(),
            branch: branch_short.clone(),
            commit: commit.to_string(),
            method: MergeMethod::CurrentBranch,
            previous_base: Some(self.base_oid.clone()),
        };
        if head_ref == base_ref {
            self.move_feature(commit)?;
            self.verify_refs(&[(&head_ref, commit)])?;
            self.integration = Some(Integration::Merge(payload));
            return done(format!("`{base_short}` moved to {commit}"));
        }

        // Everything that can refuse the base update is checked before any ref moves.
        let plan = self.plan_base_update(commit)?;
        let (head_old, base_old) = (self.head_oid.clone(), self.base_oid.clone());
        self.ref_transaction(&[
            (&head_ref, commit, &head_old),
            (&base_ref, commit, &base_old),
        ])?;
        self.base_move = Some(BaseMove {
            old: base_old.clone(),
            new: commit.to_string(),
            holder: plan.holder.clone(),
            holder_before: plan.holder_before,
            synced: false,
        });
        self.sync_this_worktree(commit)?;
        payload.method = MergeMethod::UpdateRef;
        if let Some(holder) = plan.holder {
            payload.method = MergeMethod::WorktreeSync;
            if let Some(moved) = self.base_move.as_mut() {
                moved.synced = true;
            }
            let sync = self.exec(&holder, &["read-tree", "-m", "-u", &base_old, commit], &[])?;
            if !sync.success() {
                return Err(Failure::new(
                    FailureReason::SyncFailed,
                    format!(
                        "git read-tree -m -u failed in {}: {}",
                        holder.display(),
                        sync.diagnostic()
                    ),
                ));
            }
            self.verify_synced(&holder, true)?;
        }
        // Both branches must still be where the transaction put them.
        self.verify_refs(&[(&head_ref, commit), (&base_ref, commit)])?;
        self.integration = Some(Integration::Merge(payload));
        done(format!(
            "`{branch_short}` and `{base_short}` moved to {commit} (fast-forward by construction)"
        ))
    }

    /// Inspect the incoming range and the worktree that holds the base branch before anything
    /// moves.
    pub(super) fn plan_base_update(
        &mut self,
        commit: &str,
    ) -> std::result::Result<BasePlan, Failure> {
        use FailureReason as R;
        let listing = self
            .baseline
            .as_ref()
            .map(|b| b.worktrees.clone())
            .unwrap_or_default();
        for entry in parse_worktrees(listing.as_bytes()) {
            let is_top = std::fs::canonicalize(&entry.path).is_ok_and(|p| p == self.top);
            // A worktree that is rebasing the base branch is detached: its `head-name` says so.
            if entry.prunable || is_top || entry.branch.is_some() {
                continue;
            }
            let git_dir = self.exec(&entry.path, &["rev-parse", "--absolute-git-dir"], &[])?;
            if !git_dir.success() {
                continue;
            }
            let git_dir = PathBuf::from(git_dir.stdout.trim());
            let head_names: Vec<String> = ["rebase-merge/head-name", "rebase-apply/head-name"]
                .iter()
                .filter_map(|name| std::fs::read_to_string(git_dir.join(name)).ok())
                .collect();
            if rebase_targets(&head_names, &self.base_ref) {
                return Err(Failure::new(
                    R::IntegrateTargetBusy,
                    format!(
                        "{} is rebasing `{}`",
                        entry.path.display(),
                        short_ref(&self.base_ref)
                    ),
                ));
            }
        }
        // The documented second gitlink check, against the real candidate: what the base
        // would receive, with submodule changes never hidden by configuration.
        let mut diff_args = RAW_DIFF_ARGS.to_vec();
        diff_args.extend([self.base_oid.as_str(), commit]);
        let changes = parse_raw_changes(&self.git_ok(&diff_args)?);
        let gitlinks = gitlink_paths(&changes);
        if !gitlinks.is_empty() {
            return Err(Failure::new(
                R::UnsupportedRepository,
                format!(
                    "the incoming commits change submodules (gitlinks): {}",
                    capped(&gitlinks, 3)
                ),
            ));
        }
        let Some(holder) = self.base_holder.clone() else {
            return Ok(BasePlan {
                holder: None,
                holder_before: None,
            });
        };
        self.base_worktree = holder.display().to_string();
        let before = self.snapshot(&holder)?;
        let marker = present_markers(&before.git_dir);
        if let Some(marker) = marker.first() {
            return Err(Failure::new(
                R::IntegrateTargetBusy,
                format!(
                    "`{}` is checked out in {} with a Git operation in progress ({marker})",
                    short_ref(&self.base_ref),
                    holder.display()
                ),
            ));
        }
        let status = classify_status(&before.status);
        if status.is_dirty() {
            return Err(Failure::new(
                R::IntegrateTargetDirty,
                format!(
                    "`{}` is checked out in {}: {}",
                    short_ref(&self.base_ref),
                    holder.display(),
                    status.describe()
                ),
            ));
        }
        // The same support rules apply to every worktree finish writes to.
        let sparse = self.exec(
            &holder,
            &["config", "--bool", "--get", "core.sparsecheckout"],
            &[],
        )?;
        if let Some(why) = holder_problem(
            &holder,
            &before,
            &self.base_ref,
            sparse.stdout.trim() == "true",
        ) {
            return Err(Failure::new(R::UnsupportedRepository, why));
        }
        // What the incoming commits would write must not meet anything on disk that the base
        // tree does not account for: a clean status does not cover ignored files.
        let tracked = self.tracked_in(&self.base_oid)?;
        let collisions = find_collisions(&holder, &changes, &tracked);
        if !collisions.is_empty() {
            return Err(Failure::new(
                R::IntegrateTargetCollision,
                format!(
                    "{} holds entries the incoming commits would replace: {}",
                    holder.display(),
                    capped(&collisions, 5)
                ),
            ));
        }
        Ok(BasePlan {
            holder: Some(holder),
            holder_before: Some(before),
        })
    }

    /// Files and directories of `tree` (`ls-tree -r -t`).
    pub(super) fn tracked_in(&self, tree: &str) -> std::result::Result<BTreeSet<String>, Failure> {
        Ok(self
            .git_ok(&["ls-tree", "-r", "-t", "-z", "--name-only", tree])?
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect())
    }

    pub(super) fn integrate_pr(&mut self, commit: &str) -> StepResult {
        use FailureReason as R;
        let url = self.push_url.clone();
        let shown = redact_url(&url);
        let head_ref = self.head_ref.clone();
        // Read the remote before anything moves: an unreachable remote changes nothing.
        let pre = self.ls_remote(&url, &head_ref).map_err(|why| {
            Failure::new(
                R::RemoteUnavailable,
                format!("cannot read `{shown}`: {why}"),
            )
        })?;
        self.move_feature(commit)?;
        // The pinned commit by object id, not the branch name: whatever the branch is made to
        // point at meanwhile, the push can only publish what finish built.
        let refspec = format!("{commit}:{head_ref}");
        let push = self.exec(
            &self.top,
            &[
                "-c",
                "push.followTags=false",
                "push",
                "--no-follow-tags",
                "--porcelain",
                "--",
                &url,
                &refspec,
            ],
            &[("GIT_TERMINAL_PROMPT", "0")],
        )?;
        let outcome = if push.success() {
            PushOutcome::Pushed
        } else {
            let post = self.ls_remote(&url, &head_ref).ok();
            classify_push_outcome(pre.as_deref(), post.as_ref().map(Option::as_deref), commit)
        };
        match outcome {
            PushOutcome::Pushed => {
                // Published: recorded before anything fallible, so no later failure can be
                // reported as if the commit were only local.
                self.published = true;
                self.keep_commit = true;
                // The push went to a URL, so no tracking ref may have been written: no local
                // branch other than the feature branch may have changed either, and this
                // worktree must still be on the feature branch with the finish tree.
                let heads =
                    RefTable::parse(&self.git_ok(&["for-each-ref", REFS_FORMAT, "refs/heads/"])?);
                if let Some(why) =
                    post_push_problem(self.heads_before.as_ref(), &heads, &head_ref, commit)
                {
                    return Err(Failure::new(R::RefMoved, why));
                }
                let git_dir = self
                    .baseline
                    .as_ref()
                    .map(|b| b.top.git_dir.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let head_now = self.first_head_target(&self.top, &git_dir)?;
                if head_now != head_ref {
                    return Err(Failure::new(
                        R::RefMoved,
                        format!(
                            "the push succeeded but HEAD of this worktree is now `{head_now}`, no longer `{head_ref}`"
                        ),
                    ));
                }
                self.verify_synced(&self.top, false).map_err(|f| {
                    Failure::new(R::RefMoved, format!("the push succeeded but {}", f.message))
                })?;
                self.integration = Some(Integration::Pr(PrIntegration {
                    remote: self.remote.clone(),
                    branch: short_ref(&head_ref).to_string(),
                    base: short_ref(&self.base_ref).to_string(),
                    commit: commit.to_string(),
                }));
                done(format!(
                    "pushed `{}` to `{}`",
                    short_ref(&head_ref),
                    self.remote
                ))
            }
            PushOutcome::NotUpdated => {
                self.remote_tip = pre;
                let rejected = rejected_push_lines(&push.stdout);
                let why = if rejected.is_empty() {
                    push.diagnostic()
                } else {
                    rejected.join("; ")
                };
                Err(Failure::new(
                    R::PushRejected,
                    format!("`{shown}` did not take `{}`: {why}", short_ref(&head_ref)),
                ))
            }
            PushOutcome::Unknown => {
                self.keep_commit = true;
                Err(Failure::new(
                    R::PushOutcomeUnknown,
                    format!(
                        "git push to `{shown}` failed ({}) and the remote branch could not be shown to be unchanged",
                        push.diagnostic()
                    ),
                ))
            }
        }
    }

    /// Value of exactly `refname` at `url`, `Ok(None)` when absent.
    pub(super) fn ls_remote(
        &self,
        url: &str,
        refname: &str,
    ) -> std::result::Result<Option<String>, String> {
        let run = self
            .exec(
                &self.top,
                &["ls-remote", "--", url, refname],
                &[("GIT_TERMINAL_PROMPT", "0")],
            )
            .map_err(|f| f.message)?;
        if run.success() {
            Ok(remote_ref_value(&run.stdout, refname))
        } else {
            Err(run.diagnostic())
        }
    }
}
