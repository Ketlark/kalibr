use std::path::Path;

use super::collisions::{PathChange, find_collisions, parse_raw_changes};
use super::engine::Run;
use super::hints::{RefObservation, RevertCheck, WorktreeObservation, repair_plan};
use super::inspect::{RefTable, capped, snapshot_differences};
use super::{Failure, RAW_DIFF_ARGS, REFS_FORMAT, RefFate, RollbackState};

impl Run {
    // ----- Outcome -----------------------------------------------------------------------

    /// How `name` looks right now: `None` when it does not exist.
    pub(super) fn read_ref(
        &self,
        name: &str,
    ) -> std::result::Result<Option<(String, String)>, Failure> {
        let table = RefTable::parse(&self.git_ok(&["for-each-ref", REFS_FORMAT, name])?);
        Ok(table.entries.get(name).cloned())
    }

    /// `name` as an observation string: its value, or a note when it is a symbolic ref.
    pub(super) fn observe_ref(&self, name: &str) -> Option<String> {
        match self.read_ref(name) {
            Ok(Some((_, symref))) if !symref.is_empty() => {
                Some(format!("a symbolic ref to {symref}"))
            }
            Ok(Some((oid, _))) => Some(oid),
            Ok(None) | Err(_) => None,
        }
    }

    /// Move `name` from `new` back to `old` only while it is still the direct ref finish moved;
    /// anything else (another value, a symbolic ref, a missing ref) is somebody else's and is
    /// left alone. The update itself is a CAS with `--no-deref`.
    pub(super) fn revert_ref(&self, name: &str, old: &str, new: &str) -> RefFate {
        let message = format!("kalibr finish rollback {}", self.work_item);
        match self.read_ref(name) {
            Err(failure) => RefFate::Failed(failure.message),
            Ok(None) => RefFate::Failed(format!("{name} no longer exists")),
            Ok(Some((_, symref))) if !symref.is_empty() => {
                RefFate::Preserved(format!("a symbolic ref to {symref}"))
            }
            Ok(Some((oid, _))) if oid == old => RefFate::Restored,
            Ok(Some((oid, _))) if oid != new => RefFate::Preserved(oid),
            Ok(Some(_)) => {
                match self.git(&["update-ref", "--no-deref", "-m", &message, name, old, new]) {
                    Ok(run) if run.success() => RefFate::Restored,
                    Ok(run) => RefFate::Failed(format!(
                        "cannot move {name} back to {old}: {}",
                        run.diagnostic()
                    )),
                    Err(failure) => RefFate::Failed(failure.message),
                }
            }
        }
    }

    /// Can finish put `dir` back from tree `new` to tree `old` without destroying anything it
    /// cannot attribute to itself? Checked *before* any write: the worktree must still be on
    /// the branch finish moved, and nothing untracked or ignored may sit where the restore
    /// would write.
    pub(super) fn tree_revert_check(
        &self,
        dir: &Path,
        branch_ref: &str,
        old: &str,
        new: &str,
    ) -> RevertCheck {
        let mut check = RevertCheck::default();
        let mut diff_args = RAW_DIFF_ARGS.to_vec();
        diff_args.extend([old, new]);
        let changes = match self.git_ok(&diff_args) {
            Ok(raw) => parse_raw_changes(&raw),
            Err(failure) => {
                check.problem = Some(format!(
                    "cannot compute what finish changed: {}",
                    failure.message
                ));
                return check;
            }
        };
        check.owned = changes.clone();
        match self.snapshot(dir) {
            Err(failure) => {
                check.problem = Some(failure.message);
                return check;
            }
            Ok(now) => {
                if now.head_ref != branch_ref || (now.head_oid != new && now.head_oid != old) {
                    check.problem = Some(format!(
                        "HEAD of {} is now `{}` at {}: finish no longer owns that worktree",
                        dir.display(),
                        now.head_ref,
                        now.head_oid
                    ));
                    return check;
                }
            }
        }
        let inverse: Vec<PathChange> = changes.iter().map(PathChange::inverse).collect();
        match self.tracked_in(new) {
            Err(failure) => check.problem = Some(failure.message),
            Ok(tracked) => {
                let found = find_collisions(dir, &inverse, &tracked);
                if !found.is_empty() {
                    check.problem = Some(format!(
                        "restoring {} would overwrite what finish did not write: {}",
                        dir.display(),
                        capped(&found, 5)
                    ));
                }
            }
        }
        check
    }

    /// Put `dir` back from tree `new` to tree `old` with a guarded two-tree update: git refuses
    /// when a file it would overwrite is not what it expects, and finish never forces.
    pub(super) fn revert_tree(&self, dir: &Path, old: &str, new: &str, problems: &mut Vec<String>) {
        match self.exec(dir, &["read-tree", "-m", "-u", new, old], &[]) {
            Ok(run) if run.success() => {}
            Ok(run) => problems.push(format!(
                "the guarded restore of {} was refused: {}",
                dir.display(),
                run.diagnostic()
            )),
            Err(failure) => problems.push(failure.message),
        }
    }

    /// Revert one recorded ref move and, when its worktree was synchronized, that worktree:
    /// ownership and occupants are verified before the first write.
    pub(super) fn revert_move(
        &self,
        name: &str,
        old: &str,
        new: &str,
        worktree: Option<&Path>,
        problems: &mut Vec<String>,
    ) -> Vec<PathChange> {
        let check = worktree.map(|dir| self.tree_revert_check(dir, name, old, new));
        let fate = self.revert_ref(name, old, new);
        match (&fate, worktree, &check) {
            (RefFate::Restored, Some(dir), Some(check)) => match &check.problem {
                None => self.revert_tree(dir, old, new, problems),
                Some(why) => problems.push(why.clone()),
            },
            (RefFate::Preserved(now), Some(dir), _) => problems.push(format!(
                "`{name}` was moved to {now} by another writer, but {} was already synchronized to the finish commit; finish does not touch it",
                dir.display()
            )),
            (RefFate::Failed(why), _, _) => problems.push(why.clone()),
            _ => {}
        }
        check.map(|c| c.owned).unwrap_or_default()
    }

    /// Revert every ref move recorded in the ledger (base first), then verify refs, HEAD, index
    /// and status of every affected worktree. Anything that cannot be read counts as failed.
    pub(super) fn rollback(&mut self) -> RollbackState {
        if self.feature_move.is_none() && self.base_move.is_none() {
            return RollbackState::NotNeeded;
        }
        let mut problems = Vec::new();
        let mut refs: Vec<RefObservation> = Vec::new();
        // (worktree, the ref that moves its HEAD, whether finish synchronized it)
        let mut worktrees: Vec<(WorktreeObservation, String, bool)> = Vec::new();

        if let Some(moved) = self.base_move.take() {
            let synced_holder = if moved.synced {
                moved.holder.as_deref()
            } else {
                None
            };
            let owned = self.revert_move(
                &self.base_ref,
                &moved.old,
                &moved.new,
                synced_holder,
                &mut problems,
            );
            refs.push(RefObservation {
                name: self.base_ref.clone(),
                old: moved.old.clone(),
                new: moved.new.clone(),
                observed: None,
            });
            if let (Some(dir), Some(before)) = (moved.holder, moved.holder_before) {
                worktrees.push((
                    WorktreeObservation {
                        dir,
                        ref_name: self.base_ref.clone(),
                        before,
                        now: None,
                        new: moved.new,
                        owned,
                    },
                    self.base_ref.clone(),
                    moved.synced,
                ));
            }
        }
        if let Some(moved) = self.feature_move.take() {
            let synced_top = moved.synced.then_some(self.top.as_path());
            let owned = self.revert_move(
                &self.head_ref,
                &moved.old,
                &moved.new,
                synced_top,
                &mut problems,
            );
            refs.push(RefObservation {
                name: self.head_ref.clone(),
                old: moved.old.clone(),
                new: moved.new.clone(),
                observed: None,
            });
            if let Some(before) = self.baseline.as_ref().map(|b| b.top.clone()) {
                worktrees.push((
                    WorktreeObservation {
                        dir: self.top.clone(),
                        ref_name: self.head_ref.clone(),
                        before,
                        now: None,
                        new: moved.new,
                        owned,
                    },
                    self.head_ref.clone(),
                    moved.synced,
                ));
            }
        }

        // Verification: re-read everything; a failed read is a failed rollback.
        for r in &mut refs {
            r.observed = self.observe_ref(&r.name);
            match r.observed.as_deref() {
                Some(value) if value == r.old => {}
                Some(value) if value == r.new => {
                    problems.push(format!(
                        "`{}` is still at the finish commit {}",
                        r.name, r.new
                    ));
                }
                Some(_) => {}
                None => problems.push(format!("`{}` could not be read after the rollback", r.name)),
            }
        }
        for (w, ref_name, synced) in &mut worktrees {
            w.now = self.snapshot(&w.dir).ok();
            let preserved = refs.iter().any(|r| {
                r.name == *ref_name
                    && r.observed
                        .as_deref()
                        .is_some_and(|v| v != r.old && v != r.new)
            });
            match &w.now {
                None => problems.push(format!("{} could not be inspected", w.dir.display())),
                Some(_) if preserved && !*synced => {}
                Some(now) => {
                    let diffs = snapshot_differences(&w.before, now);
                    if !diffs.is_empty() {
                        problems.push(format!(
                            "{} is not as before finish ({})",
                            w.dir.display(),
                            diffs.join("; ")
                        ));
                    }
                }
            }
        }
        let commit_referenced = refs
            .iter()
            .any(|r| r.observed.as_deref() == Some(r.new.as_str()));
        let observations: Vec<WorktreeObservation> =
            worktrees.into_iter().map(|(w, _, _)| w).collect();
        let (commands, notes) = repair_plan(&refs, &observations);
        if problems.is_empty() {
            return RollbackState::Verified { notes };
        }
        let observed = refs
            .iter()
            .map(|r| {
                format!(
                    "{} at {}",
                    r.name,
                    r.observed.as_deref().unwrap_or("(unreadable)")
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        RollbackState::Failed {
            problems,
            commands,
            notes,
            observed,
            commit_referenced,
        }
    }

    /// `None` when the feature branch is still the direct ref finish moved to `new` and this
    /// worktree's HEAD still names it; otherwise why a repair command would not be safe.
    pub(super) fn ownership_problem(&self, new: &str) -> Option<String> {
        match self.read_ref(&self.head_ref) {
            Ok(Some((oid, symref))) if symref.is_empty() && oid == new => {}
            Ok(Some((_, symref))) if !symref.is_empty() => {
                return Some(format!(
                    "{} is now a symbolic ref to {symref}; it was left alone",
                    self.head_ref
                ));
            }
            Ok(Some((oid, _))) => {
                return Some(format!(
                    "{} is now at {oid}, not at the finish commit; it was left alone",
                    self.head_ref
                ));
            }
            Ok(None) => return Some(format!("{} no longer exists", self.head_ref)),
            Err(failure) => return Some(failure.message),
        }
        let git_dir = self
            .baseline
            .as_ref()
            .map(|b| b.top.git_dir.to_string_lossy().into_owned())
            .unwrap_or_default();
        match self.first_head_target(&self.top, &git_dir) {
            Ok(head) if head == self.head_ref => None,
            Ok(head) => Some(format!(
                "HEAD of {} is now `{head}`; finish no longer owns that worktree and left it alone",
                self.top.display()
            )),
            Err(failure) => Some(failure.message),
        }
    }
}
