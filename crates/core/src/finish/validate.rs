use crate::error::Error;
use crate::git::{
    IMPL_MODEL_TRAILER, IMPL_THINKING_TRAILER, REVIEW_ISSUES_TRAILER, REVIEW_ROUNDS_TRAILER,
    REVIEW_TRAILERS, REVIEW_WAIVED_TRAILER, REVIEWER_MODEL_TRAILER, REVIEWER_THINKING_TRAILER,
    line_reason_problem,
};
use crate::review::ReviewIssue;

use super::FailureReason;

/// Review facts written as Git trailers on the delivery commit when a current accepted receipt
/// was present during `review_check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReviewTrailers {
    pub(super) impl_model: String,
    pub(super) reviewer_model: String,
    pub(super) review_rounds: u32,
    pub(super) review_issues: Vec<ReviewIssue>,
    pub(super) impl_thinking: Option<String>,
    pub(super) reviewer_thinking: Option<String>,
}

/// Validate the Conventional Commit header (first line) of `message`:
/// `<type>[(<scope>)][!]: <subject>` with a lowercase `<type>`, a non-empty scope without
/// whitespace, parentheses or colons, and a non-blank subject. A body must be separated from
/// the header by a blank line.
pub fn validate_commit_message(message: &str) -> std::result::Result<(), String> {
    const SHAPE: &str =
        "expected `<type>(<scope>): <subject>`, for example `feat(core): add atomic finish`";
    let mut lines = message.lines();
    let header = lines.next().unwrap_or("");
    if header.trim().is_empty() {
        return Err(format!("commit message is empty; {SHAPE}"));
    }
    if header.chars().any(char::is_control) {
        return Err("commit header contains control characters".to_string());
    }
    if lines.next().is_some_and(|second| !second.trim().is_empty()) {
        return Err("commit header must be followed by a blank line before the body".to_string());
    }
    let Some((head, subject)) = header.split_once(": ") else {
        return Err(format!("invalid commit header `{header}`; {SHAPE}"));
    };
    if subject.trim().is_empty() || subject.starts_with(char::is_whitespace) {
        return Err(format!("commit header `{header}` has no subject; {SHAPE}"));
    }
    let head = head.strip_suffix('!').unwrap_or(head);
    let (kind, scope) = match head.split_once('(') {
        Some((kind, rest)) => match rest.strip_suffix(')') {
            Some(scope) => (kind, Some(scope)),
            None => return Err(format!("invalid commit header `{header}`; {SHAPE}")),
        },
        None => (head, None),
    };
    if kind.is_empty() || !kind.chars().all(|c| c.is_ascii_lowercase()) {
        return Err(format!(
            "invalid commit type `{kind}` in `{header}`: use lowercase letters, {SHAPE}"
        ));
    }
    if let Some(scope) = scope
        && (scope.is_empty()
            || scope
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | ':')))
    {
        return Err(format!(
            "invalid commit scope `{scope}` in `{header}`: it must be non-empty without whitespace, parentheses or colons"
        ));
    }
    Ok(())
}

/// 1-based line number and key of the first line of `message` that matches `^\s*<key>\s*:`
/// (ASCII case-insensitive) for `trailer` or a reserved review trailer key (`Impl-Model`,
/// `Reviewer-Model`, `Review-Rounds`, `Review-Issues`, `Impl-Thinking`, `Reviewer-Thinking`):
/// user text must not be able to forge, or look like, a trailer kalibr writes.
pub(super) fn find_reserved_trailer_injection<'a>(
    message: &str,
    trailer: &'a str,
) -> Option<(usize, &'a str)> {
    let keys = std::iter::once(trailer).chain(REVIEW_TRAILERS);
    message.lines().enumerate().find_map(|(index, line)| {
        let lower = line.trim_start().to_ascii_lowercase();
        keys.clone()
            .find(|key| {
                lower
                    .strip_prefix(&key.to_ascii_lowercase())
                    .is_some_and(|rest| rest.trim_start().starts_with(':'))
            })
            .map(|key| (index + 1, key))
    })
}

/// The commit message: the validated user text, then the delivery trailer appended by kalibr,
/// then either the trailers of a current accepted receipt (`review`) or, without one, the
/// requested implementer attribution (`Impl-Model`, then `Impl-Thinking`). The receipt wins.
pub(super) fn build_commit_message(
    message: &str,
    trailer: &str,
    work_item: &str,
    review: Option<&ReviewTrailers>,
    impl_model: Option<&str>,
    impl_thinking: Option<&str>,
) -> String {
    let mut out = format!("{}\n\n{trailer}: {work_item}\n", message.trim_end());
    if review.is_none()
        && let Some(model) = impl_model
    {
        out.push_str(&format!("{IMPL_MODEL_TRAILER}: {model}\n"));
        if let Some(level) = impl_thinking {
            out.push_str(&format!("{IMPL_THINKING_TRAILER}: {level}\n"));
        }
    }
    if let Some(review) = review {
        out.push_str(&format!(
            "{IMPL_MODEL_TRAILER}: {}\n{REVIEWER_MODEL_TRAILER}: {}\n{REVIEW_ROUNDS_TRAILER}: {}\n",
            review.impl_model, review.reviewer_model, review.review_rounds
        ));
        if !review.review_issues.is_empty() {
            let issues: Vec<&str> = review
                .review_issues
                .iter()
                .map(|issue| issue.as_str())
                .collect();
            out.push_str(&format!("{REVIEW_ISSUES_TRAILER}: {}\n", issues.join(",")));
        }
        if let Some(ref level) = review.impl_thinking {
            out.push_str(&format!("{IMPL_THINKING_TRAILER}: {level}\n"));
        }
        if let Some(ref level) = review.reviewer_thinking {
            out.push_str(&format!("{REVIEWER_THINKING_TRAILER}: {level}\n"));
        }
    }
    out
}

/// `Err(why)` unless `reason` is one non-empty line without control characters.
pub(super) fn check_waiver_reason(reason: &str) -> std::result::Result<(), String> {
    match line_reason_problem("the waiver reason", reason) {
        Some(problem) => Err(problem),
        None => Ok(()),
    }
}

/// `message` (as [`build_commit_message`] built it) with `Review-Waived: <waiver>` closing its
/// trailer paragraph.
pub(super) fn with_waiver(mut message: String, waiver: Option<&str>) -> String {
    if let Some(reason) = waiver {
        message.push_str(&format!("{REVIEW_WAIVED_TRAILER}: {reason}\n"));
    }
    message
}

/// Check `git log -1 --format=%H%n%P%n%T%n%(trailers:key=<trailer>,valueonly,unfold)%x00
/// %(trailers:key=Review-Waived,valueonly,unfold)` of the new `HEAD`: it must be a single child
/// of `old_head`, its tree must be exactly the reviewed candidate tree minus the work item
/// (`expected_tree`), it must carry exactly one `<trailer>: <work_item>`, and exactly the
/// `Review-Waived` reason that was requested (`waived`), none otherwise. A clean filter, a commit setting or a concurrent writer could otherwise change
/// what the gate and the review saw, and "delivered" is proved by the trailer alone.
pub(super) fn verify_delivery_commit(
    log: &str,
    trailer: &str,
    work_item: &str,
    old_head: &str,
    expected_tree: &str,
    waived: Option<&str>,
) -> std::result::Result<(), String> {
    let (log, waivers) = log.split_once('\0').unwrap_or((log, ""));
    let mut lines = log.lines();
    let mut next = || lines.next().unwrap_or_default().trim();
    let (oid, parents, tree) = (next(), next(), next());
    if parents != old_head {
        return Err(format!(
            "the new commit {oid} has parents `{parents}`, expected only `{old_head}`"
        ));
    }
    if tree != expected_tree {
        return Err(format!(
            "the tree of the new commit {oid} is {tree}, expected {expected_tree} (the reviewed working tree without the work item): a hook or commit setting changed the content"
        ));
    }
    let found: Vec<&str> = lines.map(str::trim).filter(|l| !l.is_empty()).collect();
    if found != [work_item] {
        return Err(format!(
            "the new commit {oid} has `{trailer}` trailers {found:?}, expected exactly [{work_item:?}]: a hook or commit setting changed the message"
        ));
    }
    let found: Vec<&str> = waivers
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let expected: Vec<&str> = waived.into_iter().collect();
    if found != expected {
        return Err(format!(
            "the new commit {oid} has `{REVIEW_WAIVED_TRAILER}` trailers {found:?}, expected {expected:?}: a hook or commit setting changed the message"
        ));
    }
    Ok(())
}

/// Paths of `git ls-files -v -z` that make an index unusable for a finish: unmerged entries
/// (tag `M`) and entries Git is told to ignore (`assume-unchanged`: lowercase tag;
/// `skip-worktree`, which sparse checkout also sets: tag `S`).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct IndexProblems {
    pub(super) unmerged: Vec<String>,
    pub(super) hidden: Vec<String>,
}

pub(super) fn index_problems(listing: &str) -> IndexProblems {
    let mut problems = IndexProblems::default();
    for entry in listing.split('\0').filter(|e| e.len() > 2) {
        let Some((head, path)) = entry.split_at_checked(2) else {
            continue;
        };
        let tag = head.bytes().next().unwrap_or_default();
        if tag == b'M' {
            problems.unmerged.push(path.to_string());
        } else if tag.is_ascii_lowercase() || tag == b'S' {
            problems.hidden.push(path.to_string());
        }
    }
    problems
}

/// Submodule paths of `git diff-files --raw -z --ignore-submodules=none` (`:<old mode> <new
/// mode> <old oid> <new oid> <status>\0<path>\0`): a gitlink (mode `160000`) whose checked-out
/// commit or content differs from the index. `git add -A` would commit something other than
/// what the gate ran on.
pub(super) fn submodule_changes(raw: &str) -> Vec<String> {
    let mut parts = raw.split('\0').filter(|part| !part.is_empty());
    let mut paths = Vec::new();
    while let (Some(meta), Some(path)) = (parts.next(), parts.next()) {
        let mut fields = meta.trim_start_matches(':').split(' ');
        if fields.by_ref().take(2).any(|mode| mode == "160000") {
            paths.push(path.to_string());
        }
    }
    paths
}

/// Why a finish refuses submodules that are out of sync.
pub(super) fn submodule_message(paths: &[String]) -> String {
    format!(
        "submodule {} is not at its recorded commit or has local changes: commit or sync it first",
        list_names(paths)
    )
}

/// At most three of `paths`, then a count of the rest.
pub(super) fn list_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> String {
    let paths: Vec<&str> = paths.into_iter().collect();
    let shown = paths.iter().take(3).copied().collect::<Vec<_>>().join(", ");
    match paths.len().saturating_sub(3) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// [`list_paths`] of owned paths.
pub(super) fn list_names(paths: &[String]) -> String {
    list_paths(paths.iter().map(String::as_str))
}

/// The paths of `git status --porcelain` output, see [`list_paths`].
pub(super) fn list_status_paths(porcelain: &str) -> String {
    list_paths(porcelain.lines().map(|line| line.get(3..).unwrap_or(line)))
}

/// A failed step. The hint defaults to a generic one per reason; a failure that knows exact
/// recovery commands carries its own.
pub(super) struct Failure {
    pub(super) reason: FailureReason,
    pub(super) message: String,
    pub(super) hint: Option<String>,
}

impl Failure {
    pub(super) fn new(reason: FailureReason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
            hint: None,
        }
    }

    pub(super) fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub(super) fn git(err: &Error) -> Self {
        Self::new(FailureReason::GitError, err.to_string())
    }
}

/// `Err(Failure)` unless `ok`; the message is only built on failure.
pub(super) fn ensure(
    ok: bool,
    reason: FailureReason,
    message: impl FnOnce() -> String,
) -> std::result::Result<(), Failure> {
    if ok {
        Ok(())
    } else {
        Err(Failure::new(reason, message()))
    }
}

/// The generic hint of a reason, for failures that carry no command of their own.
pub(super) const fn default_hint(reason: FailureReason) -> &'static str {
    use FailureReason as R;
    match reason {
        R::InvalidMessage => {
            "pass -m \"<type>(<scope>): <subject>\", e.g. -m \"feat(core): add atomic finish\""
        }
        R::TrailerInMessage => "remove the trailer line from the message: kalibr adds it itself",
        R::InvalidAttribution => {
            "pass --impl-model <model> (a plain identifier such as `my-model-1`, not naming two families declared in `[review.families]`) and, optionally with it, --impl-thinking <level> (^[a-z0-9][a-z0-9._-]{0,31}$); nothing was changed"
        }
        R::InvalidWaiver => {
            "pass --waive-review \"<reason>\": one non-empty line without control characters; nothing was changed"
        }
        R::WaiverNotApplicable => {
            "drop --waive-review: it only waives a required review that has no receipt yet (`kalibr review status <ID>`); nothing was changed"
        }
        R::GateNotConfigured => "add a `[gate]` section with `command = \"...\"` to .delivery.toml",
        R::WorkItemUnavailable => {
            "`kalibr board` lists the open items; this one needs a committed file under `work_items_dir`"
        }
        R::HeadUnavailable => "check out a branch that has a commit (git switch <branch>)",
        R::BaseNotLocalBranch => {
            "set `base_branch` in .delivery.toml to an existing local branch (git branch --list)"
        }
        R::OnBaseBranch => "pr mode never finishes on the base branch: git switch -c <feature>",
        R::OperationInProgress => {
            "finish or abort the Git operation in progress (git rebase|merge|cherry-pick|revert --abort), then retry"
        }
        R::UnmergedIndex => {
            "resolve the conflicts and `git add` them (or abort the operation), then finish again"
        }
        R::HiddenIndexState => {
            "clear the flags with `git update-index --no-assume-unchanged` / `--no-skip-worktree` (`git sparse-checkout disable`), then finish again"
        }
        R::WorkItemModified => {
            "finish deletes the work item as committed: commit your edit of it first (or move the file aside), make sure it has no `filter` attribute, then finish again"
        }
        R::PartiallyStaged => {
            "the staged version and the working-tree version of that path differ and finish would keep only the working-tree one: commit the staged version first (`git commit`) so that nothing is lost, then finish again"
        }
        R::DirtyWorkingTree => {
            "finish never commits uncommitted changes onto the base branch: `git switch -c <branch>` carries them to a new branch, then finish there"
        }
        R::PathOutsideItem => {
            "extend `paths` in the work item (commit that edit) to cover the listed paths, or remove or revert those changes (they may be committed on the branch); nothing was changed"
        }
        R::BehindBase => {
            "git rebase <base>, re-run the gate and the review, then finish again; finish never rewrites history. Before rebasing, move aside an ignored local file (such as `.env`) that the base now tracks: the rebase overwrites it"
        }
        R::CatchUpConflict => {
            "the lot and the base touch the same path: update the lot by hand (commit it and rebase onto the base, or move your change aside), re-run the gate and the review, then finish again; nothing was changed"
        }
        R::CatchUpRefused => {
            "the base changed `.delivery.toml` or the open work item: update the lot against it by hand (commit and rebase, or recreate the lot on the new base), then finish again; nothing was changed"
        }
        R::CatchUpFailed => {
            "see the state named in the message: nothing was committed; look at `git status` and `git log -1`, then finish again"
        }
        R::RemoteUnavailable => {
            "add the remote (git remote add <name> <url>) or set `branch.<name>.remote`, then finish again"
        }
        R::MessageRejected => {
            "fix the commit message as the check reports and finish again; nothing was changed"
        }
        R::GateFailed => "fix what the gate reported, then finish again; nothing was committed",
        R::GateError => {
            "the gate could not be run: check `[gate].command` in .delivery.toml and retry"
        }
        R::GateSideEffects => {
            "make the gate leave the working tree and HEAD alone, restore what it changed, then finish again"
        }
        R::ReviewNotSatisfied => {
            "get a cross-family review of this tree, record it (kalibr review record <ID> --impl <m> --reviewer <m> --verdict accept), then finish again"
        }
        R::ReviewUnavailable => {
            "resolve the repository problem named in the message and retry; nothing was changed"
        }
        R::ReviewChanged => {
            "a review receipt was recorded, replaced or removed while the gate ran, so the message the check accepted is no longer the one that would be committed: finish again; nothing was committed"
        }
        R::CommitFailed => {
            "fix what is reported (git identity or signing, a file edited after the review, ...) and finish again; the index was reset to HEAD and the item file restored, every other change is still in the working tree"
        }
        R::RefMoved => {
            "the base moved while finish was running: rebase onto it, re-run the gate and the review, then finish again"
        }
        R::IntegrateTargetDirty => {
            "commit or stash the changes in the worktree that holds the base branch, then integrate by hand"
        }
        R::PushRejected => "fetch the remote, reconcile the branch with it, then push again",
        R::GitError => "inspect the repository (git status, git log --oneline -5) and retry",
    }
}
