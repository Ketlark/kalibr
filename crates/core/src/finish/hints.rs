use std::path::{Path, PathBuf};

use crate::git::shell_quote;
use crate::review::ReviewStatus;

use super::FailureReason;
use super::collisions::PathChange;
use super::inspect::{Snapshot, capped, classify_status, index_diff_paths, index_entries};
use super::validate::short_ref;

/// Facts a recovery hint may mention. Every value is observed state, never an assumption.
#[derive(Debug, Clone, Default)]
pub(super) struct HintContext {
    pub(super) work_item: String,
    pub(super) trailer: String,
    pub(super) head_ref: String,
    pub(super) base_ref: String,
    pub(super) items_dir: String,
    pub(super) remote: String,
    pub(super) base_worktree: String,
    pub(super) review_status: Option<ReviewStatus>,
    /// The remote branch tip before the push, when it was readable.
    pub(super) remote_tip: Option<String>,
    /// Exact commands that repair what is left after a failed rollback, from observed state.
    pub(super) manual_commands: Vec<String>,
    /// What the rollback preserved or could not touch (competing writers, changed ownership).
    pub(super) notes: Vec<String>,
    /// Observed after a failed rollback: what the refs look like now.
    pub(super) observed: String,
    pub(super) commit: String,
    /// The rollback was attempted and verified, and nothing had to be preserved.
    pub(super) rolled_back: bool,
    /// The remote has the finish commit: it is published, whatever the local state is.
    pub(super) published: bool,
}

/// The recovery hint for every failure reason (pure).
pub(super) fn recovery_hint(reason: FailureReason, ctx: &HintContext) -> String {
    use FailureReason as R;
    let branch = shell_quote(short_ref(&ctx.head_ref));
    let base = shell_quote(short_ref(&ctx.base_ref));
    let base_ref = shell_quote(&ctx.base_ref);
    let head_ref = shell_quote(&ctx.head_ref);
    let remote = shell_quote(&ctx.remote);
    let items_dir = &ctx.items_dir;
    let mut hint = match reason {
        R::InvalidMessage => {
            "pass -m \"<type>(<scope>): <subject>\", for example -m \"feat(core): add atomic finish\"".to_string()
        }
        R::TrailerInMessage => format!(
            "remove the `{}:` line from the message: kalibr adds the delivery trailer itself",
            ctx.trailer
        ),
        R::GateNotConfigured => {
            "add a `[gate]` section with `command = \"...\"` to .delivery.toml".to_string()
        }
        R::WorkItemUnavailable => format!(
            "`kalibr board` lists the open work items; `{}` needs a committed file under `{items_dir}` and a backlog that parses",
            ctx.work_item
        ),
        R::HeadUnavailable => {
            "check out a branch that has at least one commit (git switch <branch>)".to_string()
        }
        R::BaseNotLocalBranch => {
            "set `base_branch` in .delivery.toml to the exact name of an existing local branch (git branch --list), not a tag, a remote ref, a revision expression or a `refs/...` path".to_string()
        }
        R::OnBaseBranch => format!(
            "pr mode never finishes on {base}; switch to a feature branch (git switch -c <feature>)"
        ),
        R::UnsupportedRepository => {
            "finish supports plain repositories only (see \"Threat model and supported repositories\" in docs/architecture.md): remove the feature named in the message (for example git replace -d, git update-index --no-assume-unchanged / --no-skip-worktree, git sparse-checkout disable, a single push URL for the remote), or deliver this item by hand".to_string()
        }
        R::OperationInProgress => {
            "finish or abort the Git operation in progress (git rebase --abort, git merge --abort, git cherry-pick --abort, git revert --abort, git bisect reset), then retry".to_string()
        }
        R::DirtyWorkingTree => {
            "finish needs a completely clean tree: commit or stash every change first, including edits to work items".to_string()
        }
        R::BehindBase => format!(
            "{branch} does not contain {base}: rebase it (git rebase {base_ref}), re-run the gate and the review on the result, then finish again. finish never rewrites history"
        ),
        R::MergeCommitsInBranch => format!(
            "{branch} contains merge commits that are not on {base}; linearize it (git rebase {base_ref}), re-run the gate and the review, then finish again"
        ),
        R::GateFailed => {
            "fix what the gate reported (see the gate output), then finish again; if the message lists repository changes, undo them first: the gate must be side-effect free. finish itself changed nothing".to_string()
        }
        R::GateError => {
            "the gate command could not be run; check `[gate].command` in .delivery.toml and retry".to_string()
        }
        R::GateSideEffects => format!(
            "the gate must not change the repository: make it side-effect free, restore what it changed (for example git switch {branch}, git reset, remove the files it wrote), then finish again. finish itself changed nothing"
        ),
        R::ReviewNotSatisfied => review_hint(ctx),
        R::ReviewUnavailable => {
            "resolve the repository problem above (unmerged index, split index, temp directory inside the worktree, unreadable receipt, a reviewed tree that is not HEAD's tree) and retry".to_string()
        }
        R::CommitFailed => {
            "no ref, index or file was changed; fix the problem above (identity, object database) and retry".to_string()
        }
        R::RemoteUnavailable => format!(
            "the remote could not be read (see the message); check it with git ls-remote {remote} and your credentials, then run finish again. Nothing was changed"
        ),
        R::RefMoved => format!(
            "a ref changed while finish was running (see the message); look at it with git log --oneline -5 {head_ref} {base_ref}, then run finish again"
        ),
        R::RefUpdateFailed => {
            "git could not update the ref (a stale `.lock` file under .git/refs, permissions, or a read-only repository); fix that and run finish again".to_string()
        }
        R::IntegrateTargetDirty => format!(
            "{base} is checked out in {} and that worktree is not clean; commit or stash its changes there, then run finish again",
            shell_quote(&ctx.base_worktree)
        ),
        R::IntegrateTargetBusy => {
            "a worktree has a Git operation in progress on the base branch; finish or abort it there (for example git rebase --abort), then run finish again".to_string()
        }
        R::IntegrateTargetCollision => format!(
            "the base worktree {} holds entries (probably ignored files or a symlink) that the incoming commits would replace; move or delete them, then run finish again",
            shell_quote(&ctx.base_worktree)
        ),
        R::SyncFailed => {
            "git did not leave a worktree on the finish commit (see the message); fix the cause (permissions, a locked file), then run finish again".to_string()
        }
        R::PushRejected => {
            let mut text = format!(
                "{remote} did not take {head_ref} (see the message) and the local commit was rolled back. Fetch it and inspect how the remote branch diverges (git fetch {remote}; git log --oneline {head_ref} FETCH_HEAD), then reconcile and run finish again"
            );
            if let Some(tip) = &ctx.remote_tip {
                text.push_str(&format!(
                    ". Only if you intend to replace the remote history, make it explicit yourself: git push --force-with-lease={}:{} --no-follow-tags {remote} {head_ref}:{head_ref}. kalibr never forces",
                    shell_quote(&ctx.head_ref),
                    shell_quote(tip)
                ));
            }
            text
        }
        R::PushOutcomeUnknown => format!(
            "the push result could not be determined and the finish commit {} stays on {branch}. Check the remote: git ls-remote {remote} {head_ref}. If it shows {}, nothing more is needed. If it shows the old value, run: git push --no-follow-tags {remote} {head_ref}:{head_ref}. {}",
            shell_quote(&ctx.commit),
            shell_quote(&ctx.commit),
            if ctx.manual_commands.is_empty() {
                "No command to undo the local commit is generated: finish no longer owns that state, inspect it with git status and git for-each-ref refs/heads"
            } else {
                "To undo the local commit instead, run the commands below"
            }
        ),
        R::RollbackFailed => {
            let mut text = format!(
                "finish could not restore the repository (observed: {})",
                ctx.observed
            );
            if ctx.manual_commands.is_empty() {
                text.push_str("; no safe repair command can be generated from what was observed, inspect it with git status and git for-each-ref");
            } else {
                text.push_str("; repair it with the commands below, in order, then check git status and git for-each-ref");
            }
            text
        }
        R::GitError => {
            "inspect the repository (git status, git log --oneline -5) and retry".to_string()
        }
    };
    if ctx.published {
        // Published: undoing the local commit would diverge from the remote, and the local
        // state is not one finish can vouch for. Inspection only.
        hint = format!(
            "{remote} already has the finish commit {} on {head_ref}, so it is published; do not undo it locally unless you also mean to remove it from the remote. The local repository changed while finish was running (see the message): inspect it with git status and git for-each-ref refs/heads, then reconcile it by hand. No repair command is generated because finish no longer owns that state",
            shell_quote(&ctx.commit)
        );
    }
    if ctx.rolled_back {
        hint.push_str(". Every ref, the index and the working tree were restored and verified: the repository is as before finish started");
    }
    for note in &ctx.notes {
        hint.push_str(". ");
        hint.push_str(note);
    }
    if !ctx.manual_commands.is_empty() {
        hint.push_str(". Commands: ");
        hint.push_str(&ctx.manual_commands.join(" && "));
    }
    hint
}

pub(super) fn review_hint(ctx: &HintContext) -> String {
    let id = shell_quote(&ctx.work_item);
    let base_ref = shell_quote(&ctx.base_ref);
    let record = format!(
        "kalibr review record {id} --impl <model> --reviewer <model> --verdict accept --base {base_ref}"
    );
    match ctx.review_status {
        Some(ReviewStatus::Required) => {
            format!("get a cross-family review of this exact tree, then run: {record}")
        }
        Some(ReviewStatus::Stale) => format!(
            "the reviewed diff or base changed since the receipt was recorded; have the current tree re-reviewed, then run: {record}"
        ),
        Some(ReviewStatus::SameFamilyViolation) => {
            "ask a reviewer from a different model family, then record the receipt again".to_string()
        }
        Some(ReviewStatus::UnknownFamily) => {
            "use model identifiers whose family kalibr recognizes so independence can be established, then record the receipt again".to_string()
        }
        Some(ReviewStatus::Blocked) => format!(
            "address the review findings, then record a new receipt with --verdict accept (kalibr review status {id} --base {base_ref} shows the current one)"
        ),
        Some(ReviewStatus::NotRequired | ReviewStatus::Approved) | None => {
            format!("run kalibr review status {id} --base {base_ref}")
        }
    }
}

/// A ref finish moved and what was observed afterwards.
#[derive(Debug, Clone)]
pub(super) struct RefObservation {
    pub(super) name: String,
    pub(super) old: String,
    pub(super) new: String,
    /// `None` when the ref could not be read or no longer exists.
    pub(super) observed: Option<String>,
}

/// A worktree finish synchronized and what was observed afterwards.
#[derive(Debug, Clone)]
pub(super) struct WorktreeObservation {
    pub(super) dir: PathBuf,
    /// The branch ref whose value HEAD of this worktree follows.
    pub(super) ref_name: String,
    pub(super) before: Snapshot,
    /// `None` when it could not be inspected.
    pub(super) now: Option<Snapshot>,
    /// Commit the worktree was moved to.
    pub(super) new: String,
    /// What finish changed in this worktree (old tree → new tree): the only paths a repair
    /// may touch.
    pub(super) owned: Vec<PathChange>,
}

/// The verdict of [`Run::tree_revert_check`].
#[derive(Default)]
pub(super) struct RevertCheck {
    pub(super) owned: Vec<PathChange>,
    /// Why the worktree must not be written to, `None` when finish owns the change.
    pub(super) problem: Option<String>,
}

/// Repair commands and notes computed only from the differences observed after a rollback:
/// a CAS step that already completed is omitted, and a worktree whose HEAD no longer belongs
/// to finish is never touched. Index repairs are path-scoped and leave files alone.
pub(super) fn repair_plan(
    refs: &[RefObservation],
    worktrees: &[WorktreeObservation],
) -> (Vec<String>, Vec<String>) {
    let mut commands = Vec::new();
    let mut notes = Vec::new();
    for r in refs {
        match r.observed.as_deref() {
            Some(value) if value == r.old => {}
            Some(value) if value == r.new => commands.push(format!(
                "git update-ref --no-deref {} {} {}",
                shell_quote(&r.name),
                shell_quote(&r.old),
                shell_quote(&r.new)
            )),
            Some(value) => notes.push(format!(
                "{} was moved to {value} by another writer and was left alone",
                r.name
            )),
            None => notes.push(format!("{} could not be read after the rollback", r.name)),
        }
    }
    for w in worktrees {
        let dir = shell_quote(&w.dir.to_string_lossy());
        let Some(now) = &w.now else {
            notes.push(format!(
                "{} could not be inspected after the rollback",
                w.dir.display()
            ));
            continue;
        };
        // The branch HEAD follows must still be the direct ref finish moved (or moved back): a
        // symbolic replacement resolves to the same commit and would look owned otherwise.
        let ref_is_direct = refs.iter().any(|r| {
            r.name == w.ref_name
                && r.observed
                    .as_deref()
                    .is_some_and(|v| v == r.old || v == r.new)
        });
        let owned = ref_is_direct
            && now.head_ref == w.before.head_ref
            && (now.head_oid == w.before.head_oid || now.head_oid == w.new);
        if !owned {
            notes.push(format!(
                "HEAD of {} is now `{}` at {}; finish no longer owns that worktree and left it alone",
                w.dir.display(),
                now.head_ref,
                now.head_oid
            ));
            continue;
        }
        let paths = index_diff_paths(&w.before.index, &now.index);
        if !paths.is_empty() {
            // Only a path finish changed, whose index entry is still exactly what finish wrote,
            // is repaired; any other index change belongs to somebody else.
            let current = index_entries(&now.index);
            let (mine, theirs): (Vec<&String>, Vec<&String>) = paths.iter().partition(|path| {
                w.owned.iter().any(|c| {
                    &c.path == *path
                        && match (c.after(), current.get(path.as_str())) {
                            (None, None) => true,
                            (Some((mode, oid)), Some(entry)) => {
                                entry.mode == mode && entry.oid == oid && entry.stage == "0"
                            }
                            _ => false,
                        }
                })
            });
            for chunk in mine.chunks(50) {
                let quoted: Vec<String> = chunk.iter().map(|p| shell_quote(p)).collect();
                commands.push(format!(
                    "git --literal-pathspecs -C {dir} reset -q {} -- {}",
                    shell_quote(&w.before.head_oid),
                    quoted.join(" ")
                ));
            }
            if !theirs.is_empty() {
                notes.push(format!(
                    "the index of {} has changes finish did not make ({}); they were left alone",
                    w.dir.display(),
                    capped(&theirs, 5)
                ));
            }
        }
        if paths.is_empty() && w.before.status != now.status {
            let summary = classify_status(&now.status);
            if summary.is_dirty() {
                notes.push(format!(
                    "{} still differs from its state before finish ({}); inspect it with git status, finish does not discard files",
                    w.dir.display(),
                    summary.describe()
                ));
            }
        }
    }
    (commands, notes)
}

/// The exact, shell-quoted commands that revert a *kept* feature commit by hand: the ref by
/// compare-and-swap, then the worktree with the same guarded two-tree update finish uses.
pub(super) fn manual_revert(refname: &str, old: &str, new: &str, worktree: &Path) -> Vec<String> {
    vec![
        format!(
            "git update-ref --no-deref {} {} {}",
            shell_quote(refname),
            shell_quote(old),
            shell_quote(new)
        ),
        format!(
            "git -C {} read-tree -m -u {} {}",
            shell_quote(&worktree.to_string_lossy()),
            shell_quote(new),
            shell_quote(old)
        ),
    ]
}
