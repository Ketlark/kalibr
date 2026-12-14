use crate::error::Error;

use super::FailureReason;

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

/// 1-based number of the first line of `message` that matches `^\s*<trailer>\s*:` (ASCII
/// case-insensitive): user text must not be able to forge, or look like, a delivery trailer.
pub fn find_trailer_injection(message: &str, trailer: &str) -> Option<usize> {
    let key = trailer.to_ascii_lowercase();
    message
        .lines()
        .position(|line| {
            let lower = line.trim_start().to_ascii_lowercase();
            lower
                .strip_prefix(&key)
                .is_some_and(|rest| rest.trim_start().starts_with(':'))
        })
        .map(|index| index + 1)
}

/// The commit message: the validated user text, then the delivery trailer appended by kalibr.
pub(super) fn build_commit_message(message: &str, trailer: &str, work_item: &str) -> String {
    format!("{}\n\n{trailer}: {work_item}\n", message.trim_end())
}

/// Check `git log -1 --format=%H%n%(trailers:key=<trailer>,valueonly,unfold)`: the new `HEAD`
/// must carry exactly one `<trailer>: <work_item>`. A `commit-msg` hook (or `commit.cleanup`, a
/// template, ...) can rewrite what `git commit -m` was given, and "delivered" is proved by this
/// trailer alone.
pub(super) fn verify_trailer(
    log: &str,
    trailer: &str,
    work_item: &str,
) -> std::result::Result<(), String> {
    let mut lines = log.lines();
    let oid = lines.next().unwrap_or_default().trim();
    let found: Vec<&str> = lines.map(str::trim).filter(|l| !l.is_empty()).collect();
    if found == [work_item] {
        Ok(())
    } else {
        Err(format!(
            "the new commit {oid} has `{trailer}` trailers {found:?}, expected exactly [{work_item:?}]: a hook or commit setting changed the message"
        ))
    }
}

/// Check `git diff-tree -r -z --no-renames --name-status <old HEAD> <new commit>`: the delivery
/// commit must differ from what the gate and the review saw by exactly the removal of the work
/// item. A `pre-commit` hook that rewrites and stages files would otherwise smuggle in content
/// nobody reviewed.
pub(super) fn verify_deletion_only(diff: &str, item_path: &str) -> std::result::Result<(), String> {
    if diff == format!("D\0{item_path}\0") {
        return Ok(());
    }
    let changes = diff
        .split('\0')
        .filter(|f| !f.is_empty())
        .collect::<Vec<_>>();
    Err(format!(
        "the delivery commit must only remove `{item_path}`, but it changes: {}: a commit hook modified the index",
        changes.join(" ")
    ))
}

/// The paths of `git status --porcelain` output, at most three of them.
pub(super) fn list_paths(porcelain: &str) -> String {
    let paths: Vec<&str> = porcelain
        .lines()
        .map(|line| line.get(3..).unwrap_or(line))
        .collect();
    let shown = paths.iter().take(3).copied().collect::<Vec<_>>().join(", ");
    match paths.len().saturating_sub(3) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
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
        R::DirtyWorkingTree => {
            "finish needs a completely clean tree: commit or stash every change, including work item edits"
        }
        R::BehindBase => {
            "git rebase <base>, re-run the gate and the review, then finish again; finish never rewrites history"
        }
        R::RemoteUnavailable => {
            "add the remote (git remote add <name> <url>) or set `branch.<name>.remote`, then finish again"
        }
        R::GateFailed => "fix what the gate reported, then finish again; nothing was committed",
        R::GateError => {
            "the gate could not be run: check `[gate].command` in .delivery.toml and retry"
        }
        R::GateSideEffects => {
            "make the gate side-effect free, restore what it changed, then finish again"
        }
        R::ReviewNotSatisfied => {
            "get a cross-family review of this tree, record it (kalibr review record <ID> --impl <m> --reviewer <m> --verdict accept), then finish again"
        }
        R::ReviewUnavailable => {
            "resolve the repository problem named in the message and retry; nothing was changed"
        }
        R::CommitFailed => {
            "fix what git commit reported (hooks, identity, signing) and finish again; the item file was restored"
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
