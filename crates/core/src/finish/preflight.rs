use std::path::Path;

use crate::config::{BehindBase, FinishMode};
use crate::gate::run_shell_with_stdin;
use crate::git::read_git_blobs;
use crate::review::{ReviewReport, ReviewStatus, WorkTreeSnapshot, check_impl_attribution};
use crate::work_item::{Board, parse_work_item, paths_outside, portable_path};

use super::steps::review_trailers;
use super::validate::{
    Failure, check_waiver_reason, ensure, find_reserved_trailer_injection, index_problems,
    list_names, submodule_changes, submodule_message, validate_commit_message,
};
use super::{FailureReason as R, Run, StepResult, short};

/// Files whose presence means a Git operation is in progress (`git rev-parse --git-path`).
const OPERATION_MARKERS: [&str; 5] = [
    "MERGE_HEAD",
    "rebase-merge",
    "rebase-apply",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
];

/// What [`Run::probe`] reads.
pub(super) struct Probe {
    /// `(full ref HEAD is on, commit oid)`; the ref is `HEAD` itself when detached.
    pub(super) head: (String, String),
    /// The marker of a Git operation in progress, if any.
    pub(super) in_progress: Option<&'static str>,
}

impl Run {
    pub(super) fn pre_flight(&mut self) -> StepResult {
        validate_commit_message(&self.message)
            .map_err(|problem| Failure::new(R::InvalidMessage, problem))?;
        if let Some((line, key)) =
            find_reserved_trailer_injection(&self.message, &self.config.trailer)
        {
            let why = format!("line {line} of the message starts with `{key}:`");
            return Err(Failure::new(R::TrailerInMessage, why));
        }
        self.check_attribution()?;
        self.check_waiver_reason()?;
        ensure(self.config.gate.is_some(), R::GateNotConfigured, || {
            "no `[gate]` configured: finish refuses to close an item without running it".into()
        })?;

        let probe = self.probe()?;
        let (head_ref, head_oid) = probe.head;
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

        if let Some(marker) = probe.in_progress {
            let why = format!("a Git operation is in progress in this worktree ({marker})");
            return Err(Failure::new(R::OperationInProgress, why));
        }
        self.check_index()?;
        let submodules = self.submodule_changes()?;
        if !submodules.is_empty() {
            return Err(Failure::new(R::HiddenIndexState, submodule_message(&submodules))
                .with_hint("commit the submodule's changes and stage its new revision (`git add <path>`), then finish again; nothing was changed"));
        }
        let load = Board::load_with_top_level(&self.top, &self.top, &self.config)
            .and_then(|board| board.get(&self.work_item).map(|item| (board, item)));
        let (board, item) =
            load.map_err(|e| Failure::new(R::WorkItemUnavailable, e.to_string()))?;
        self.item_path = portable_path(&item.path);
        self.board = Some(board);
        self.check_item_file()?;
        let mut behind = false;

        // finish never rewrites history: the base must already be part of this branch, except
        // for `catch_up`, which fast-forwards a branch that has no commit of its own.
        let ancestry = self.git(&[
            "merge-base",
            "--is-ancestor",
            &self.base_oid,
            &self.head_oid,
        ])?;
        match ancestry.code {
            Some(0) => {}
            Some(1) => {
                if !self.fast_forwardable()? {
                    let why = format!(
                        "`{}` does not contain `{}` ({}): the base moved ahead of this branch",
                        short(&self.head_ref),
                        short(&self.base_ref),
                        self.base_oid
                    );
                    return Err(Failure::new(R::BehindBase, why));
                }
                behind = true;
            }
            _ => return Err(Failure::new(R::GitError, ancestry.diagnostic())),
        }
        if self.config.finish_mode == FinishMode::Pr {
            self.resolve_remote()?;
        } else if self.head_ref != self.base_ref {
            self.check_base_worktree()?;
        }
        self.capture_candidate()?;
        if behind {
            self.catch_up()?;
            if let Some(catch_up) = self.catch_up.as_ref().filter(|_| self.dry_run) {
                return Ok(self.catch_up_dry_detail(catch_up));
            }
        }
        self.check_item_paths()?;
        let review = self.review_for_message_and_waiver()?;
        // A receipt that no longer matches a caught-up lot is refused before the gate is spent.
        if self.catch_up.is_some()
            && self.waiver.is_none()
            && let Some(report) = review.as_ref()
        {
            self.review_status = Some(report.status);
            if let Some(failure) = self.unsatisfied_review(report) {
                return Err(failure);
            }
        }
        self.check_message(review.as_ref())?;
        let mut detail = format!(
            "branch `{}` at {} contains `{}`; the delivery commit changes {} path(s)",
            short(&self.head_ref),
            self.head_oid,
            short(&self.base_ref),
            self.commit_paths.len()
        );
        if let Some(catch_up) = &self.catch_up {
            detail.push_str(&format!(" (caught up from {})", catch_up.from));
        }
        Ok(detail)
    }

    /// `catch_up` only: the branch is strictly behind the base, i.e. it has no commit of its own.
    fn fast_forwardable(&self) -> Result<bool, Failure> {
        if self.config.finish.behind_base != BehindBase::CatchUp {
            return Ok(false);
        }
        let run = self.git(&[
            "merge-base",
            "--is-ancestor",
            &self.head_oid,
            &self.base_oid,
        ])?;
        match run.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(Failure::new(R::GitError, run.diagnostic())),
        }
    }

    /// `merge`, base checked out in another worktree: that worktree must already be clean, so
    /// `Integrate` cannot refuse it after the gate has run. `Integrate` checks again, as it can
    /// become dirty meanwhile.
    fn check_base_worktree(&self) -> Result<(), Failure> {
        let Some(holder) = self.base_worktree()? else {
            return Ok(());
        };
        match self.base_worktree_dirt(&holder)? {
            None => Ok(()),
            Some((why, paths)) => {
                let hint = format!(
                    "commit or clean the changes ({paths}) in {}, the worktree that holds the base branch, then finish again; nothing was changed",
                    holder.display()
                );
                Err(Failure::new(R::IntegrateTargetDirty, why).with_hint(hint))
            }
        }
    }

    /// The item's `paths`, read from the item as committed (`HEAD:<item>`, never the working
    /// tree), when it declares them: every path of the lot must match one of them. The lot is
    /// what the review sees, `base..candidate`, so a path committed earlier on the branch counts
    /// as much as an uncommitted one; a deletion and both names of a rename are changed paths,
    /// and the item file itself is always allowed.
    fn check_item_paths(&self) -> Result<(), Failure> {
        let spec = format!("HEAD:{}", self.item_path);
        let blob = read_git_blobs(&self.top, std::slice::from_ref(&spec))
            .map_err(|e| Failure::git(&e))?
            .into_iter()
            .next()
            .flatten();
        let unavailable = |why: String| {
            Failure::new(
                R::WorkItemUnavailable,
                format!(
                    "`{}` as committed in HEAD cannot be read: {why}",
                    self.item_path
                ),
            )
        };
        let raw = blob
            .ok_or_else(|| unavailable("it is not a file".into()))
            .and_then(|bytes| {
                String::from_utf8(bytes).map_err(|_| unavailable("not UTF-8".into()))
            })?;
        let (meta, _) = parse_work_item(Path::new(&self.item_path), &raw)
            .map_err(|e| unavailable(e.to_string()))?;
        let Some(globs) = meta.paths else {
            return Ok(());
        };
        let Some(candidate) = self.candidate.as_ref() else {
            return Err(Failure::new(
                R::ReviewUnavailable,
                "the working tree was not loaded",
            ));
        };
        let lot = candidate
            .changed_paths(&self.base_oid)
            .map_err(|e| Failure::git(&e))?;
        let outside = paths_outside(&globs, &self.item_path, &lot);
        ensure(outside.is_empty(), R::PathOutsideItem, || {
            format!(
                "changed paths outside the `paths` of `{}`: {}",
                self.work_item,
                outside.join(", ")
            )
        })
    }

    /// The review of the candidate tree, only when something needs it before the gate: the
    /// message check (the trailers come from the review) or a waiver, which must find a
    /// required review without a receipt.
    fn review_for_message_and_waiver(&self) -> Result<Option<ReviewReport>, Failure> {
        if self.waiver.is_none()
            && self.config.commit.message_check.is_none()
            && self.catch_up.is_none()
        {
            return Ok(None);
        }
        let Some(candidate) = self.candidate.as_ref() else {
            return Err(Failure::new(
                R::ReviewUnavailable,
                "the working tree was not loaded",
            ));
        };
        let report = self.review_of(candidate)?;
        if self.waiver.is_some() && report.status != ReviewStatus::Required {
            let item = &self.work_item;
            let why = if report.status == ReviewStatus::NotRequired {
                format!("no review of `{item}` is required: there is nothing to waive")
            } else {
                format!(
                    "the review of `{item}` is `{}`: a receipt exists for this work item and base, and an engaged review is resolved, never waived",
                    report.status.as_str()
                )
            };
            return Err(Failure::new(R::WaiverNotApplicable, why));
        }
        Ok(Some(report))
    }

    /// `[commit].message_check`, when configured, on the exact message the delivery commit will
    /// carry. The trailers it ends with come from the review of the candidate tree, which the
    /// gate may not change; `review_check` refuses a message that differs after the gate. An
    /// unsatisfied review only means no review trailers here: `review_check` refuses it later.
    fn check_message(&mut self, review: Option<&ReviewReport>) -> Result<(), Failure> {
        let Some(command) = self.config.commit.message_check.clone() else {
            return Ok(());
        };
        let Some(report) = review else {
            return Err(Failure::new(
                R::ReviewUnavailable,
                "the review was not computed",
            ));
        };
        let message = self.delivery_message(review_trailers(report).as_ref());
        let report = run_shell_with_stdin(&self.top, &command, &message, self.gate_output)
            .map_err(|e| {
                Failure::new(
                    R::MessageRejected,
                    format!("the message check could not run: {e}"),
                )
            })?;
        let (passed, ms) = (report.passed, report.duration_ms);
        let exit = report
            .exit_code
            .map_or("signal".into(), |c| format!("exit {c}"));
        self.message_check = Some(report);
        ensure(passed, R::MessageRejected, || {
            format!("the message check rejected the delivery message ({exit}) after {ms} ms")
        })?;
        self.checked_message = Some(message);
        Ok(())
    }

    /// The `--waive-review` reason is one non-empty line without control characters; what is
    /// recorded is the trimmed reason.
    fn check_waiver_reason(&mut self) -> Result<(), Failure> {
        let Some(reason) = self.waiver.as_deref() else {
            return Ok(());
        };
        check_waiver_reason(reason).map_err(|problem| Failure::new(R::InvalidWaiver, problem))?;
        self.waiver = Some(reason.trim().to_string());
        Ok(())
    }

    /// `--impl-model` / `--impl-thinking` follow the `review record` rules, and a level needs a
    /// model.
    fn check_attribution(&self) -> Result<(), Failure> {
        let problem = match (self.impl_model.as_deref(), self.impl_thinking.as_deref()) {
            (None, None) => return Ok(()),
            (None, Some(_)) => {
                "an implementer thinking level needs an implementer model (`--impl-thinking` requires `--impl-model`)"
                    .to_string()
            }
            (Some(model), thinking) => match check_impl_attribution(
                &self.config.review.families,
                model,
                thinking,
            ) {
                Ok(()) => return Ok(()),
                Err(problem) => problem,
            },
        };
        Err(Failure::new(R::InvalidAttribution, problem))
    }

    /// Where `HEAD` points and which Git operation is in progress in this worktree, from one
    /// `git rev-parse --git-path <markers>... HEAD --symbolic-full-name HEAD`. It fails as a
    /// whole when `HEAD` has no commit.
    pub(super) fn probe(&self) -> Result<Probe, Failure> {
        let mut args = vec!["rev-parse"];
        for marker in OPERATION_MARKERS {
            args.extend(["--git-path", marker]);
        }
        args.extend(["HEAD", "--symbolic-full-name", "HEAD"]);
        let run = self.git(&args)?;
        let lines: Vec<&str> = run.stdout.lines().collect();
        let [markers @ .., oid, name] = lines.as_slice() else {
            return Err(Failure::new(R::HeadUnavailable, "HEAD has no commit yet"));
        };
        if !run.success() || markers.len() != OPERATION_MARKERS.len() {
            return Err(Failure::new(R::HeadUnavailable, "HEAD has no commit yet"));
        }
        let in_progress = markers
            .iter()
            .zip(OPERATION_MARKERS)
            .find(|(path, _)| self.top.join(path).exists())
            .map(|(_, marker)| marker);
        Ok(Probe {
            head: (name.to_string(), oid.to_string()),
            in_progress,
        })
    }

    /// No unresolved conflict and no index entry that hides the working tree from Git.
    fn check_index(&self) -> Result<(), Failure> {
        let problems = index_problems(&self.git_ok(&["ls-files", "-v", "-z"])?);
        ensure(problems.unmerged.is_empty(), R::UnmergedIndex, || {
            format!(
                "the index has unmerged paths: {}",
                list_names(&problems.unmerged)
            )
        })?;
        ensure(problems.hidden.is_empty(), R::HiddenIndexState, || {
            let list = list_names(&problems.hidden);
            format!(
                "`assume-unchanged` or `skip-worktree` (sparse checkout) entries hide changes from the gate and the review: {list}"
            )
        })
    }

    /// Submodules whose checked-out commit or content differs from the index, see
    /// [`submodule_changes`]. Not even a stat refresh of the index happens.
    pub(super) fn submodule_changes(&self) -> Result<Vec<String>, Failure> {
        let raw = self.git_ok(&["diff-files", "--raw", "-z", "--ignore-submodules=none"])?;
        Ok(submodule_changes(&raw))
    }

    /// The item is deleted *as committed*: it must be a regular file in `HEAD` (an ignored
    /// untracked file would pass the snapshot, and a symlink has no committed content to read)
    /// and no clean filter may make an edit look unmodified.
    fn check_item_file(&self) -> Result<(), Failure> {
        let item = &self.item_path;
        let entry = self.git_ok(&["ls-tree", "-z", "HEAD", "--", item])?;
        let Some(mode) = entry.split(' ').next().filter(|mode| !mode.is_empty()) else {
            return Err(Failure::new(
                R::WorkItemModified,
                format!("`{item}` is not tracked in HEAD: commit it first"),
            ));
        };
        if !matches!(mode, "100644" | "100755") {
            let why = format!(
                "`{item}` is not a regular file in HEAD (mode {mode}, a symlink for 120000): finish reads and deletes the item as committed"
            );
            return Err(Failure::new(R::WorkItemUnavailable, why)
                .with_hint("make the item a regular committed file (replace the symlink by the file itself and commit it), then finish again; nothing was changed"));
        }
        let attr = self.git_ok(&["check-attr", "filter", "--", item])?;
        let filter = attr.trim().rsplit(": ").next().unwrap_or_default();
        ensure(
            matches!(filter, "unspecified" | "unset"),
            R::WorkItemModified,
            || {
                format!(
                    "`{item}` has a `filter` attribute (`{filter}`): finish cannot prove that a clean filter leaves the item as committed"
                )
            },
        )
    }

    /// Snapshot the working tree: the candidate the gate, the review and the commit must agree
    /// on. Refuses what `git add -A` would not commit faithfully, and pins the tree and the
    /// paths of the delivery commit.
    pub(super) fn capture_candidate(&mut self) -> Result<(), Failure> {
        let git = |e: crate::error::Error| Failure::git(&e);
        let candidate = WorkTreeSnapshot::capture(&self.top, &self.paths).map_err(git)?;

        let restaged = candidate.restaged_paths(&self.head_oid).map_err(git)?;
        ensure(restaged.is_empty(), R::PartiallyStaged, || {
            format!(
                "staged content differs from the working tree, and `git add -A` would drop the staged version: {}",
                list_names(&restaged)
            )
        })?;
        let mut changed = candidate.changed_paths(&self.head_oid).map_err(git)?;
        ensure(
            !changed.contains(&self.item_path),
            R::WorkItemModified,
            || {
                format!(
                    "`{}` is untracked or differs from HEAD: finish deletes it as committed",
                    self.item_path
                )
            },
        )?;
        let on_base = self.head_ref == self.base_ref;
        ensure(!on_base || changed.is_empty(), R::DirtyWorkingTree, || {
            format!(
                "uncommitted changes on the base branch `{}`: {}",
                short(&self.base_ref),
                list_names(&changed)
            )
        })?;

        self.candidate_tree = candidate.tree().to_string();
        self.staged_tree = candidate.staged_tree().map_err(git)?.map(str::to_string);
        self.expected_tree = candidate.without(&self.item_path).map_err(git)?;
        changed.push(self.item_path.clone());
        changed.sort();
        self.commit_paths = changed;
        self.candidate = Some(candidate);
        Ok(())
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
}
