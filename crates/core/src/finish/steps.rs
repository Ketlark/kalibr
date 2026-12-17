use std::path::Path;

use crate::config::BehindBase;
use crate::gate::{GateItem, run_gate_for_item};
use crate::git::{GitRun, REVIEW_WAIVED_TRAILER, ScratchDir, git_paths, git_run, shell_quote};
use crate::review::{
    Pinned, ReviewReport, ReviewRequirement, ReviewStatus, WorkTreeSnapshot, check_review_policy_in,
};

use super::validate::{
    Failure, ReviewTrailers, build_commit_message, ensure, list_names, submodule_message,
    verify_delivery_commit, with_waiver,
};
use super::{FailureReason as R, Run, StepResult, short};

/// `git status` that never writes to the index (no stat refresh), also in a dry run.
pub(super) const STATUS: [&str; 4] = [
    "--no-optional-locks",
    "status",
    "--porcelain",
    "--ignore-submodules=none",
];

impl Run {
    // ----- git helpers -------------------------------------------------------------------

    /// `git -C <dir> <args>` with literal pathspecs (an ID such as `X*` is a file name); a
    /// non-zero exit is data.
    pub(super) fn git_in(&self, dir: &Path, args: &[&str]) -> Result<GitRun, Failure> {
        git_run(dir, args, &[("GIT_LITERAL_PATHSPECS", "1")]).map_err(|e| Failure::git(&e))
    }

    pub(super) fn git(&self, args: &[&str]) -> Result<GitRun, Failure> {
        self.git_in(&self.top, args)
    }

    /// Like [`Run::git`] but a non-zero exit is a [`R::GitError`]; returns stdout.
    pub(super) fn git_ok(&self, args: &[&str]) -> Result<String, Failure> {
        let run = self.git(args)?;
        ensure(run.success(), R::GitError, || {
            format!("git {} failed: {}", args.join(" "), run.diagnostic())
        })?;
        Ok(run.stdout)
    }

    /// Copy-pasteable undo of the delivery commit: the branch moves back to the old `HEAD`, the
    /// index is reset to it, and the working tree keeps the implementation. `git reset --keep`
    /// would drop it, so it is never suggested.
    pub(super) fn undo_command(&self) -> String {
        let item = shell_quote(&self.item_path);
        format!(
            "git reset -q --mixed {} && git --literal-pathspecs checkout -- {item}",
            self.head_oid
        )
    }

    // ----- Gate --------------------------------------------------------------------------

    pub(super) fn gate_step(&mut self) -> StepResult {
        let item = GateItem {
            id: self.work_item.clone(),
            path: self.item_path.clone(),
        };
        let report = run_gate_for_item(&self.top, &self.config, self.gate_output, &item)
            .map_err(|e| Failure::new(R::GateError, e.to_string()))?;
        let (passed, ms) = (report.passed, report.duration_ms);
        let exit = report
            .exit_code
            .map_or("signal".into(), |c| format!("exit {c}"));
        self.gate = Some(report);

        // The gate runs arbitrary code: it must leave HEAD, the operation state and the
        // candidate tree as they were, whether it passed or not.
        let changes = self.gate_changes().join("; ");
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

    /// What the gate changed, in words (empty when nothing).
    fn gate_changes(&mut self) -> Vec<String> {
        let mut changes = Vec::new();
        let pinned_head = (self.head_ref.clone(), self.head_oid.clone());
        match self.probe() {
            Ok(probe) => {
                if probe.head != pinned_head {
                    changes.push("HEAD moved or switched branch".to_string());
                }
                if let Some(marker) = probe.in_progress {
                    changes.push(format!("a Git operation is now in progress ({marker})"));
                }
            }
            Err(_) => changes.push("HEAD moved or switched branch".to_string()),
        }
        match self.submodule_changes() {
            Ok(paths) if paths.is_empty() => {}
            Ok(paths) => changes.push(submodule_message(&paths)),
            Err(failure) => changes.push(failure.message),
        }
        // A gate can repoint the checkout's `.git` file at other storage: the pinned index would
        // then no longer be the one `git add -A` writes.
        match git_paths(&self.top) {
            Ok(paths) if paths == self.paths => {}
            Ok(_) => {
                changes.push(
                    "the checkout now uses other Git storage (index or object database)"
                        .to_string(),
                );
                return changes;
            }
            Err(e) => {
                changes.push(format!("the Git storage could not be re-read: {e}"));
                return changes;
            }
        }
        // The post-gate snapshot replaces the pre-flight one: the review check judges it.
        let before = self.candidate.take();
        let after = match WorkTreeSnapshot::capture(&self.top, &self.paths) {
            Ok(after) => after,
            Err(e) => {
                changes.push(format!("the working tree could not be re-read: {e}"));
                return changes;
            }
        };
        let tree_unchanged = after.tree() == self.candidate_tree;
        if let Some(before) = before.filter(|_| !tree_unchanged) {
            let named = match after.changed_since(&before) {
                Ok(paths) => list_names(&paths),
                Err(e) => e.to_string(),
            };
            changes.push(format!("the working tree changed: {named}"));
        }
        // Staging different content and restoring the file leaves the tree alone, but
        // `git add -A` would now replace what was staged. The answer only depends on `HEAD`,
        // the staged tree and the tree: when both trees are the ones `PreFlight` checked, it is
        // still the empty answer `PreFlight` got.
        let restaged = after.staged_tree().and_then(|staged| {
            if tree_unchanged && staged == self.staged_tree.as_deref() {
                Ok(Vec::new())
            } else {
                after.restaged_paths(&self.head_oid)
            }
        });
        match restaged {
            Ok(paths) if paths.is_empty() => {}
            Ok(paths) => changes.push(format!(
                "staged content differs from the working tree: {}",
                list_names(&paths)
            )),
            Err(e) => changes.push(format!("the index could not be re-read: {e}")),
        }
        self.candidate = Some(after);
        changes
    }

    // ----- ReviewCheck -------------------------------------------------------------------

    /// The review of `snapshot`, the working tree finish pinned (`PreFlight`'s candidate or the
    /// one re-read after the gate), against the pinned base.
    pub(super) fn review_of(&self, snapshot: &WorkTreeSnapshot) -> Result<ReviewReport, Failure> {
        let Some(board) = self.board.as_ref() else {
            return Err(Failure::new(
                R::ReviewUnavailable,
                "the backlog was not loaded",
            ));
        };
        // PreFlight proved the pinned base an ancestor of the pinned HEAD (and in a real run the
        // gate check proved HEAD unmoved): the pinned base is the merge base.
        let pinned = Pinned {
            top: &self.top,
            paths: &self.paths,
            board,
            base: &self.base_ref,
            merge_base: &self.base_oid,
        };
        let report = check_review_policy_in(&pinned, &self.config, &self.work_item, snapshot)
            .map_err(|e| Failure::new(R::ReviewUnavailable, e.to_string()))?;
        // The verdict only counts for the tree that will be committed.
        ensure(
            report.tree == self.candidate_tree,
            R::ReviewUnavailable,
            || {
                format!(
                    "the working tree changed since pre_flight: the review judged tree {}, finish pinned {}",
                    report.tree, self.candidate_tree
                )
            },
        )?;
        Ok(report)
    }

    /// The delivery commit message for `review`, the trailers of the current accepted receipt
    /// (if any), then the waiver if one was accepted: what `PreFlight` hands to the message check and `Commit` commits.
    pub(super) fn delivery_message(&self, review: Option<&ReviewTrailers>) -> String {
        with_waiver(
            build_commit_message(
                &self.message,
                &self.config.trailer,
                &self.work_item,
                review,
                self.impl_model.as_deref(),
                self.impl_thinking.as_deref(),
            ),
            self.waiver.as_deref(),
        )
    }

    /// The refusal for a review that does not let the delivery proceed, `None` when it does.
    /// Shared by `review_check` (after the gate) and the pre-gate check of a catch-up.
    pub(super) fn unsatisfied_review(&self, report: &ReviewReport) -> Option<Failure> {
        if report.status.is_satisfied() {
            return None;
        }
        let item = &self.work_item;
        let status = report.status.as_str();
        let why = match report.required_by {
            Some(ReviewRequirement::Receipt) => {
                "a receipt exists for this work item and base".to_string()
            }
            _ => format!(
                "{} changed path(s) match `[review].required_on`",
                report.matched_paths.len()
            ),
        };
        let failure = Failure::new(
            R::ReviewNotSatisfied,
            format!("review of `{item}` is `{status}` ({why})"),
        );
        Some(match report.status {
            ReviewStatus::Stale => failure.with_hint(stale_review_hint(item)),
            _ => failure,
        })
    }

    pub(super) fn review_check(&mut self) -> StepResult {
        // Judged as it is after the gate: `gate_changes` replaced the snapshot.
        let Some(candidate) = self.candidate.as_ref() else {
            return Err(Failure::new(
                R::ReviewUnavailable,
                "the working tree was not loaded",
            ));
        };
        let report = self.review_of(candidate)?;
        self.review_status = Some(report.status);
        self.review_trailers = review_trailers(&report);
        // `PreFlight` accepted the waiver for a required review without a receipt; any other
        // state now (a receipt appeared) is a changed review, never a waived one.
        if self.waiver.is_some() && report.status != ReviewStatus::Required {
            return Err(Failure::new(
                R::ReviewChanged,
                format!(
                    "the review changed since pre_flight: it is now `{}`, no longer a required review without a receipt, so the waiver no longer applies",
                    report.status.as_str()
                ),
            )
            .with_hint(
                "a review receipt was recorded while the gate ran, so the waiver no longer applies: finish again without `--waive-review` (the receipt now decides); nothing was committed",
            ));
        }
        // The message the check accepted must still be the one that is committed.
        if let Some(checked) = &self.checked_message
            && *checked != self.delivery_message(self.review_trailers.as_ref())
        {
            return Err(Failure::new(
                R::ReviewChanged,
                "the review changed since pre_flight: the delivery message is no longer the one `[commit].message_check` accepted",
            ));
        }
        let status = report.status.as_str();
        if let Some(reason) = self.waiver.clone() {
            self.review_waived = Some(reason.clone());
            return Ok(format!("review {status}, waived: {reason}"));
        }
        if let Some(failure) = self.unsatisfied_review(&report) {
            return Err(failure);
        }
        Ok(format!("review {status}"))
    }

    // ----- Commit ------------------------------------------------------------------------

    /// `git add -A`, `git rm` the work item, a check that the index holds the reviewed tree,
    /// then `git commit` with the delivery trailer, with no hook running. Commit settings still
    /// apply, so the new commit (parent, tree, trailer) is verified afterwards.
    pub(super) fn commit_step(&mut self) -> StepResult {
        // `catch_up` caught the lot up to the pinned base: a base that moved during the gate
        // (a direct commit) would make the delivery commit's parent stale, so refuse now,
        // while nothing is committed.
        if self.config.finish.behind_base == BehindBase::CatchUp {
            let now = self.git(&["show-ref", "--verify", "--hash", &self.base_ref])?;
            let now = now.success().then(|| now.stdout.trim().to_string());
            if now.as_deref() != Some(self.base_oid.as_str()) {
                let now = now.map_or_else(|| "deleted".to_string(), |oid| format!("now {oid}"));
                return Err(Failure::new(
                    R::RefMoved,
                    format!(
                        "`{}` moved while the gate ran (pinned {}, {now})",
                        short(&self.base_ref),
                        self.base_oid
                    ),
                )
                .with_hint(
                    "nothing was committed and the writer's own change is preserved: finish again, the catch-up takes the new base",
                ));
            }
        }
        // No hook runs for the delivery commit (an empty private directory is its hooks path):
        // a `pre-commit`, `post-commit` or `post-index-change` hook could otherwise rewrite
        // what was reviewed, and on the base branch the commit *is* the integration.
        let hooks_dir =
            ScratchDir::create().map_err(|e| Failure::new(R::CommitFailed, e.to_string()))?;
        let hooks = format!("core.hooksPath={}", hooks_dir.path().display());
        let message = self.delivery_message(self.review_trailers.as_ref());
        let item = self.item_path.clone();
        // `git commit` takes the index as it is, so checking the staged tree first means an
        // edit made after the post-gate snapshot is refused before any commit exists.
        let attempt = [vec!["add", "-A"], vec!["rm", "-q", "--", &item]]
            .iter()
            .try_for_each(|args| self.commit_git(&hooks, args))
            .and_then(|()| self.check_staged_tree(&hooks))
            .and_then(|()| {
                self.commit_git(
                    &hooks,
                    &["commit", "-q", "--cleanup=verbatim", "-m", &message],
                )
            });
        if let Err(mut why) = attempt {
            // Index back to HEAD (the content stays in the working tree), item file restored.
            let restore = [vec!["reset", "-q"], vec!["checkout", "--", &item]]
                .iter()
                .try_for_each(|args| self.commit_git(&hooks, args));
            if let Err(problem) = restore {
                why.push_str(&format!(
                    "; restoring the index and the work item file failed: {problem}"
                ));
            }
            return Err(Failure::new(R::CommitFailed, why));
        }

        let format = format!(
            "--format=%H%n%P%n%T%n%(trailers:key={},valueonly,unfold)%x00%(trailers:key={REVIEW_WAIVED_TRAILER},valueonly,unfold)",
            self.config.trailer
        );
        let log = self.git_ok(&["log", "-1", &format])?;
        let oid = log.lines().next().unwrap_or_default().trim().to_string();
        self.commit = Some(oid.clone());
        let checked = verify_delivery_commit(
            &log,
            &self.config.trailer,
            &self.work_item,
            &self.head_oid,
            &self.expected_tree,
            self.review_waived.as_deref(),
        );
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
                "commit {oid} {place}: undo it with `{}` (your changes stay in the working tree), fix the setting that changed the commit (a clean filter, a signing wrapper, ...), then finish again",
                self.undo_command()
            );
            return Err(Failure::new(R::CommitFailed, problem).with_hint(hint));
        }
        Ok(format!("committed {oid} on `{}`", short(&self.head_ref)))
    }

    /// The index holds exactly the tree that was gated and reviewed. `git write-tree` refreshes
    /// the index's tree cache, which is an index write: hooks stay disabled for it too.
    fn check_staged_tree(&self, hooks: &str) -> Result<(), String> {
        let run = self
            .git(&["-c", hooks, "write-tree"])
            .map_err(|failure| failure.message)?;
        if !run.success() {
            return Err(format!("git write-tree failed: {}", run.diagnostic()));
        }
        let staged = run.stdout.trim();
        if staged == self.expected_tree {
            return Ok(());
        }
        Err(format!(
            "the tree staged by `git add -A` is {staged}, expected {} (the reviewed working tree without the work item): the working tree changed after the review, or a clean filter or setting changed the content; nothing was committed",
            self.expected_tree
        ))
    }

    /// One `git` command of the commit step, hooks disabled; the error is a readable cause.
    fn commit_git(&self, hooks: &str, args: &[&str]) -> Result<(), String> {
        let mut full = vec!["-c", hooks];
        full.extend_from_slice(args);
        let run = self.git(&full).map_err(|failure| failure.message)?;
        run.success()
            .then_some(())
            .ok_or_else(|| format!("git {} failed: {}", args[0], run.diagnostic()))
    }
}

/// The trailers the receipt of `report` writes on the delivery commit when the review is
/// `approved`. Any other status writes none: `not_required` has no receipt for the base, and
/// every other status refuses the delivery anyway. The message `PreFlight` checks must be the
/// one that would be committed.
pub(super) fn review_trailers(report: &ReviewReport) -> Option<ReviewTrailers> {
    if report.status != ReviewStatus::Approved {
        return None;
    }
    report.receipt.as_ref().map(|r| ReviewTrailers {
        impl_model: r.impl_model.clone(),
        reviewer_model: r.reviewer_model.clone(),
        review_rounds: r.rounds,
        review_issues: r.history_issues(),
        impl_thinking: r.impl_thinking.clone(),
        reviewer_thinking: r.reviewer_thinking.clone(),
    })
}

/// The refusal hint for a receipt that no longer matches the tree being delivered.
fn stale_review_hint(item: &str) -> String {
    format!(
        "the tree or base changed since the review receipt was recorded: `kalibr review status {item}` shows what it was recorded for; get the current tree reviewed and record it again, then finish again"
    )
}
