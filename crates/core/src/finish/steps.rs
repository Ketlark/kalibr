use std::path::PathBuf;

use crate::config::FinishMode;
use crate::gate::run_gate;
use crate::git::{WorktreeEntry, parse_worktrees};
use crate::review::check_review_policy_in;
use crate::work_item::{Board, portable_path};

use super::collisions::{gitlink_paths, parse_raw_changes};
use super::engine::Run;
use super::inspect::{
    ConfigEntry, RefTable, RepoFacts, active_graft_file, aliased_head, capped, classify_status,
    describe_changes, holders_of, parse_index, unsupported_feature,
};
use super::validate::{
    base_ref_of, build_commit_message, candidate_mismatch, check_raw_commit, check_remote_name,
    find_trailer_injection, git_version_failure, pinned_base_oid, remote_name_for, short_ref,
    single_push_url, validate_commit_message,
};
use super::{Failure, FailureReason, HEADS, RAW_DIFF_ARGS, StepResult, done};

impl Run {
    // ----- PreFlight ---------------------------------------------------------------------

    pub(super) fn pre_flight(&mut self) -> StepResult {
        use FailureReason as R;
        if let Err(problem) = validate_commit_message(&self.message) {
            return Err(Failure::new(R::InvalidMessage, problem));
        }
        if let Some(line) = find_trailer_injection(&self.message, &self.config.trailer) {
            return Err(Failure::new(
                R::TrailerInMessage,
                format!(
                    "line {line} of the message starts with `{}:`; the delivery trailer is added by kalibr and cannot be supplied",
                    self.config.trailer
                ),
            ));
        }
        if self.config.gate.is_none() {
            return Err(Failure::new(
                R::GateNotConfigured,
                "no `[gate]` configured: finish refuses to close a work item without running the gate",
            ));
        }
        self.check_git_version()?;
        self.base_ref = base_ref_of(&self.config.base_branch)?;
        if self.work_item.chars().any(char::is_control) {
            return Err(Failure::new(
                R::WorkItemUnavailable,
                "work item id contains control characters",
            ));
        }

        let (capture, config) = self.capture()?;
        self.git_dir = capture.top.git_dir.clone();
        let refs = RefTable::parse(&capture.refs);
        let top = &capture.top;
        if !top.head_ref.starts_with(HEADS) {
            let why = if top.head_ref.starts_with('(') {
                "HEAD is detached: finish needs a branch".to_string()
            } else {
                format!("HEAD points at `{}`, not at a local branch", top.head_ref)
            };
            return Err(Failure::new(R::HeadUnavailable, why));
        }
        if top.head_oid.is_empty() {
            return Err(Failure::new(
                R::HeadUnavailable,
                format!("`{}` has no commit yet (unborn HEAD)", top.head_ref),
            ));
        }
        self.head_ref = top.head_ref.clone();
        self.head_oid = top.head_oid.clone();

        // An exact, case-sensitive match against the enumerated branches: tags, revision
        // expressions and a case-insensitive filesystem cannot make another ref pass.
        self.base_oid = pinned_base_oid(&refs, &self.base_ref)?;
        if refs.oid(&self.head_ref) != Some(self.head_oid.as_str()) {
            return Err(Failure::new(
                R::HeadUnavailable,
                format!("`{}` is not a local branch holding HEAD", self.head_ref),
            ));
        }
        if self.config.finish_mode == FinishMode::Pr && self.head_ref == self.base_ref {
            return Err(Failure::new(
                R::OnBaseBranch,
                format!(
                    "pr mode: the current branch `{}` is the base branch",
                    short_ref(&self.head_ref)
                ),
            ));
        }

        let worktrees = parse_worktrees(capture.worktrees.as_bytes());
        let base_holders = holders_of(&worktrees, &self.base_ref);
        let feature_holders = holders_of(&worktrees, &self.head_ref);
        // A worktree whose path cannot be resolved is never assumed to be this one.
        let is_elsewhere = |entry: &WorktreeEntry| {
            std::fs::canonicalize(&entry.path).map_or(true, |path| path != self.top)
        };
        let feature_elsewhere = feature_holders.iter().filter(|w| is_elsewhere(w)).count();
        let graft = [
            Some(top.common_dir.join("info").join("grafts")),
            std::env::var_os("GIT_GRAFT_FILE").map(PathBuf::from),
        ]
        .into_iter()
        .flatten()
        .find_map(|path| active_graft_file(&path));
        if let Some(why) = unsupported_feature(&RepoFacts {
            refs: &refs,
            head_ref: &self.head_ref,
            base_ref: &self.base_ref,
            index: &top.index,
            config: &config,
            base_holders: base_holders.len(),
            feature_elsewhere,
            graft_file: graft.as_deref(),
            aliased_worktree: aliased_head(&worktrees, &refs),
        }) {
            return Err(Failure::new(R::UnsupportedRepository, why));
        }
        self.base_holder = base_holders
            .iter()
            .filter(|w| is_elsewhere(w))
            .map(|w| w.path.clone())
            .next();

        if let Some(marker) = capture.markers.first() {
            return Err(Failure::new(
                R::OperationInProgress,
                format!("a Git operation is in progress in this worktree ({marker} exists)"),
            ));
        }
        let status = classify_status(&top.status);
        if status.is_dirty() {
            return Err(Failure::new(R::DirtyWorkingTree, status.describe()));
        }
        // The tree is clean, so the index is HEAD's tree: the item must be in it. (The backlog is
        // loaded here, after the cheap repository checks: it costs several git processes.)
        self.load_work_item()?;
        if !parse_index(&top.index)
            .iter()
            .any(|e| e.path == self.item_path)
        {
            return Err(Failure::new(
                R::WorkItemUnavailable,
                format!("`{}` is not committed in HEAD", self.item_path),
            ));
        }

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
                return Err(Failure::new(
                    R::BehindBase,
                    format!(
                        "`{}` does not contain `{}` ({}): the base moved ahead of this branch",
                        short_ref(&self.head_ref),
                        short_ref(&self.base_ref),
                        self.base_oid
                    ),
                ));
            }
            _ => {
                return Err(Failure::new(
                    R::GitError,
                    format!(
                        "git merge-base --is-ancestor failed: {}",
                        ancestry.diagnostic()
                    ),
                ));
            }
        }
        let range = format!("{}..{}", self.base_oid, self.head_oid);
        let merges = self.git_ok(&["rev-list", "--merges", "--count", &range])?;
        if merges.trim() != "0" {
            return Err(Failure::new(
                R::MergeCommitsInBranch,
                format!(
                    "{} merge commit(s) between `{}` and `{}`",
                    merges.trim(),
                    short_ref(&self.base_ref),
                    short_ref(&self.head_ref)
                ),
            ));
        }
        let mut diff_args = RAW_DIFF_ARGS.to_vec();
        diff_args.extend([self.base_oid.as_str(), self.head_oid.as_str()]);
        let raw_diff = self.git_ok(&diff_args)?;
        let gitlinks = gitlink_paths(&parse_raw_changes(&raw_diff));
        if !gitlinks.is_empty() {
            return Err(Failure::new(
                R::UnsupportedRepository,
                format!(
                    "the branch changes submodules (gitlinks): {}",
                    capped(&gitlinks, 3)
                ),
            ));
        }

        if self.config.finish_mode == FinishMode::Pr {
            self.resolve_remote(&config)?;
        }
        self.baseline = Some(capture);
        done(format!(
            "branch `{}` at {} contains `{}`, tree clean",
            short_ref(&self.head_ref),
            self.head_oid,
            short_ref(&self.base_ref)
        ))
    }

    /// finish needs Git 2.39 or newer: older versions lack options it relies on
    /// (`symbolic-ref --no-recurse`, `rev-parse --path-format`).
    pub(super) fn check_git_version(&self) -> std::result::Result<(), Failure> {
        // The installed git does not change while this process runs: ask once.
        static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let text = match VERSION.get() {
            Some(text) => text.clone(),
            None => {
                let run = self.git(&["--version"])?;
                VERSION
                    .get_or_init(|| run.stdout.trim().to_string())
                    .clone()
            }
        };
        git_version_failure(&text).map_or(Ok(()), Err)
    }

    pub(super) fn load_work_item(&mut self) -> std::result::Result<(), Failure> {
        use FailureReason as R;
        if self.work_item.chars().any(char::is_control) {
            return Err(Failure::new(
                R::WorkItemUnavailable,
                "work item id contains control characters",
            ));
        }
        let board = Board::load_with_top_level(&self.top, &self.top, &self.config)
            .map_err(|e| Failure::new(R::WorkItemUnavailable, e.to_string()))?;
        let item = board
            .get(&self.work_item)
            .map_err(|e| Failure::new(R::WorkItemUnavailable, e.to_string()))?;
        self.item_path = portable_path(&item.path);
        self.board = Some(board);
        Ok(())
    }

    /// Resolve and pin the remote: `branch.<name>.remote`, else `origin`, listed by
    /// `git remote`, with exactly one push URL and no fetch mapping into `refs/heads/`.
    pub(super) fn resolve_remote(
        &mut self,
        config: &[ConfigEntry],
    ) -> std::result::Result<(), Failure> {
        let unsupported = |why: String| Failure::new(FailureReason::UnsupportedRepository, why);
        let name = remote_name_for(config, short_ref(&self.head_ref));
        let known: Vec<String> = self
            .git_ok(&["remote"])?
            .lines()
            .map(str::to_string)
            .collect();
        check_remote_name(&name, &known, config).map_err(unsupported)?;
        let urls = self.git_ok(&["remote", "get-url", "--push", "--all", &name])?;
        let urls: Vec<String> = urls.lines().map(str::to_string).collect();
        self.push_url =
            single_push_url(&urls).map_err(|why| unsupported(format!("remote `{name}`: {why}")))?;
        self.remote = name;
        Ok(())
    }

    // ----- Gate --------------------------------------------------------------------------

    pub(super) fn gate_step(&mut self) -> StepResult {
        let Some(before) = self.baseline.clone() else {
            return Err(Failure::new(
                FailureReason::GitError,
                "no PreFlight snapshot to compare the gate against",
            ));
        };
        let report = run_gate(
            &self.top,
            &self.config,
            Some(&self.base_ref),
            self.gate_output,
        )
        .map_err(|e| Failure::new(FailureReason::GateError, e.to_string()))?;
        let passed = report.passed;
        let exit = report
            .exit_code
            .map_or_else(|| "signal".to_string(), |code| format!("exit {code}"));
        let duration = report.duration_ms;
        self.gate = Some(report);
        // The gate is the one step that runs arbitrary code: verify it left everything alone,
        // whether it passed or not.
        let (after, _) = self.capture()?;
        let changes = describe_changes(&before, &after);
        if !passed {
            let mut message = format!("gate failed ({exit}) after {duration} ms");
            if !changes.is_empty() {
                message.push_str(&format!(
                    "; it also changed the repository: {}",
                    changes.join("; ")
                ));
            }
            return Err(Failure::new(FailureReason::GateFailed, message));
        }
        if !changes.is_empty() {
            return Err(Failure::new(
                FailureReason::GateSideEffects,
                format!("the gate changed the repository: {}", changes.join("; ")),
            ));
        }
        self.baseline = Some(after);
        done(format!(
            "gate passed in {duration} ms, repository unchanged"
        ))
    }

    // ----- ReviewCheck -------------------------------------------------------------------

    pub(super) fn review_check(&mut self) -> StepResult {
        let Some(board) = self.board.as_ref() else {
            return Err(Failure::new(
                FailureReason::ReviewUnavailable,
                "the backlog was not loaded in PreFlight",
            ));
        };
        let report = check_review_policy_in(
            &self.top,
            board,
            &self.config,
            &self.work_item,
            Some(&self.base_ref),
            Some(&self.base_oid),
        )
        .map_err(|e| Failure::new(FailureReason::ReviewUnavailable, e.to_string()))?;
        self.review_status = Some(report.status);
        // The review was computed against whatever the refs resolved to *then*: prove they are
        // still the pinned values, and that the reviewed tree is the commit candidate.
        let pins = self.git_ok(&[
            "rev-parse",
            &format!("{}^{{tree}}", self.head_oid),
            &self.base_ref,
            &self.head_ref,
        ])?;
        let mut pins = pins.lines();
        let head_tree = pins.next().unwrap_or_default();
        let (base_now, head_now) = (
            pins.next().unwrap_or_default(),
            pins.next().unwrap_or_default(),
        );
        if base_now != self.base_oid || head_now != self.head_oid {
            return Err(Failure::new(
                FailureReason::RefMoved,
                format!(
                    "`{}` or `{}` moved while the review was checked (now {base_now} and {head_now}, pinned {} and {})",
                    short_ref(&self.base_ref),
                    short_ref(&self.head_ref),
                    self.base_oid,
                    self.head_oid
                ),
            ));
        }
        if let Some(why) = candidate_mismatch(&report.snapshot_tree, head_tree) {
            return Err(Failure::new(FailureReason::ReviewUnavailable, why));
        }
        if report.status.is_satisfied() {
            done(format!("review {}", report.status.as_str()))
        } else {
            Err(Failure::new(
                FailureReason::ReviewNotSatisfied,
                format!(
                    "review of `{}` is `{}` ({} changed path(s) match `[review].required_on`)",
                    self.work_item,
                    report.status.as_str(),
                    report.matched_paths.len()
                ),
            ))
        }
    }

    // ----- Commit ------------------------------------------------------------------------

    /// Build the finish commit with plumbing. Only unreachable objects are written: no ref,
    /// index or working-tree file changes, and no hook runs. The commit is unsigned whatever
    /// `commit.gpgSign` says (`commit-tree` does not consult it), and author and committer come
    /// from Git's normal identity rules, including `GIT_AUTHOR_*` / `GIT_COMMITTER_*`.
    pub(super) fn commit_step(&mut self) -> StepResult {
        use FailureReason as R;
        let fail = |what: String| Failure::new(R::CommitFailed, what);
        let index = self.scratch.path().join("index");
        let index_str = index.to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", index_str.as_str())];
        let step = |args: &[&str]| -> std::result::Result<String, Failure> {
            let run = self.exec(&self.top, args, &env)?;
            if run.success() {
                Ok(run.stdout)
            } else {
                Err(fail(format!(
                    "git {} failed: {}",
                    args.join(" "),
                    run.diagnostic()
                )))
            }
        };
        step(&["read-tree", &self.head_oid])?;
        step(&["update-index", "--force-remove", "--", &self.item_path])?;
        let tree = step(&["write-tree"])?.trim().to_string();

        // Exactly the work-item file is deleted, nothing else differs.
        let diff = self.git_ok(&[
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--no-renames",
            &self.head_oid,
            &tree,
        ])?;
        let expected = format!("D\0{}\0", self.item_path);
        if diff != expected {
            return Err(fail(format!(
                "the expected tree must differ from HEAD only by the removal of `{}`, got `{}`",
                self.item_path,
                diff.replace('\0', " ").trim()
            )));
        }

        let message = build_commit_message(&self.message, &self.config.trailer, &self.work_item);
        let message_file = self.scratch.path().join("message");
        std::fs::write(&message_file, &message)
            .map_err(|e| fail(format!("cannot write the commit message: {e}")))?;
        let message_arg = message_file.to_string_lossy().into_owned();
        let created = self.git(&[
            "-c",
            "i18n.commitEncoding=UTF-8",
            "commit-tree",
            &tree,
            "-p",
            &self.head_oid,
            "-F",
            &message_arg,
        ])?;
        if !created.success() {
            return Err(fail(format!(
                "git commit-tree failed: {}",
                created.diagnostic()
            )));
        }
        let oid = created.stdout.trim().to_string();
        self.verify_commit(&oid, &tree, &message)?;
        self.commit = Some(oid.clone());
        self.commit_tree = tree;
        done(format!(
            "built {oid} (parent {}, trailer `{}: {}`); no ref moved",
            self.head_oid, self.config.trailer, self.work_item
        ))
    }

    pub(super) fn verify_commit(
        &self,
        oid: &str,
        tree: &str,
        message: &str,
    ) -> std::result::Result<(), Failure> {
        let wrong = |problem: String| {
            Failure::new(
                FailureReason::CommitFailed,
                format!("the built commit {oid} failed verification: {problem}"),
            )
        };
        let raw = self.git_ok(&["cat-file", "commit", oid])?;
        check_raw_commit(&raw, tree, &self.head_oid, message).map_err(wrong)?;
        let format = format!(
            "--format=%(trailers:key={},valueonly,unfold)",
            self.config.trailer
        );
        let shown = self.git_ok(&["log", "-1", &format, oid])?;
        let trailers: Vec<&str> = shown
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if trailers != [self.work_item.as_str()] {
            return Err(wrong(format!(
                "`{}` trailers are {trailers:?}, expected exactly [{}]",
                self.config.trailer, self.work_item
            )));
        }
        Ok(())
    }
}
