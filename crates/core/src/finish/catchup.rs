//! `[finish] behind_base = "catch_up"`: a lot whose branch has no commit of its own, behind a
//! base that moved over paths the lot does not touch, is fast-forwarded to the base (the
//! uncommitted work stays where it is) and then finished as usual.
//!
//! There is no merge and no stash. Before anything is touched, every path the base changed
//! (`old HEAD..pinned base`, no rename detection) must be exactly as `HEAD` has it in the index
//! and in the working tree; otherwise the lot and the base meet and the author decides. Then
//! `git merge --ff-only --no-overwrite-ignore` does the move, with every user setting that could
//! change what a merge does (autostash, squash) switched off: it checks every entry before it
//! writes anything, and refuses without a change when a local change, an untracked or an
//! ignored file is in the way. That is only believed once verified (index bytes and `HEAD`
//! unchanged); any other failure is reported with the state found. The lot's effective delta
//! (paths, modes, object ids against `HEAD`) must be the same before and after the move: a base
//! that adds an ignore rule or an attribute for the lot's files would otherwise change what is
//! delivered. A dry run stops after the checks.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::config::CONFIG_FILE_NAME;
use crate::git::ScratchDir;

use super::validate::{Failure, ensure, list_paths};
use super::{CatchUpReport, FailureReason as R, Run, short};

/// Paths per `git hash-object` call: far from any argument-length limit.
const HASH_CHUNK: usize = 256;

/// The mode Git gives a submodule entry.
const GITLINK: &str = "160000";

/// One entry of `git diff-tree -r -z --raw --no-renames --no-abbrev`:
/// `:<old mode> <new mode> <old oid> <new oid> <status>\0<path>\0`. A mode is all zeros on the
/// side that has nothing at the path.
pub(super) struct RawEntry<'a> {
    old_mode: &'a str,
    new_mode: &'a str,
    old_oid: &'a str,
    new_oid: &'a str,
    path: &'a str,
}

/// The entries of a raw listing. A path that is not valid UTF-8 is refused: it cannot be named
/// in a report nor inspected without substituting another name.
pub(super) fn raw_entries(raw: &[u8]) -> Result<Vec<RawEntry<'_>>, Failure> {
    let text = std::str::from_utf8(raw).map_err(|e| {
        let at = e.valid_up_to();
        let start = raw[..at].iter().rposition(|b| *b == 0).map_or(0, |n| n + 1);
        let end = raw[at..]
            .iter()
            .position(|b| *b == 0)
            .map_or(raw.len(), |n| at + n);
        Failure::new(
            R::CatchUpRefused,
            format!(
                "the changed path `{}` is not valid UTF-8 and cannot be inspected faithfully",
                String::from_utf8_lossy(&raw[start..end])
            ),
        )
        .with_hint("rename the path, or bring the base in by hand; nothing was changed")
    })?;
    let malformed = |what: &str| {
        Failure::new(
            R::GitError,
            format!("unexpected `git diff-tree` output: {what:?}"),
        )
    };
    let mut fields = text.split('\0').filter(|field| !field.is_empty());
    let mut entries = Vec::new();
    while let Some(meta) = fields.next() {
        let mut parts = meta.trim_start_matches(':').split(' ');
        let (Some(old_mode), Some(new_mode), Some(old_oid), Some(new_oid), Some(path)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            fields.next(),
        ) else {
            return Err(malformed(meta));
        };
        entries.push(RawEntry {
            old_mode,
            new_mode,
            old_oid,
            new_oid,
            path,
        });
    }
    Ok(entries)
}

/// How `git merge --ff-only` ended, judged from what was observed and not from its exit code.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// `HEAD` is the pinned base.
    Applied,
    /// Git failed and left `HEAD` and the index bytes as they were. Not yet proof that the
    /// working tree is: a checkout can write files before it fails.
    Refused,
    /// Anything else: the state found is named.
    Failed,
}

/// The decision of [`Outcome`]: only a failure that left `HEAD` and the index as they were can
/// be a refusal.
pub(super) fn outcome(
    success: bool,
    head: &str,
    from: &str,
    to: &str,
    index_unchanged: bool,
) -> Outcome {
    if success && head == to {
        Outcome::Applied
    } else if !success && head == from && index_unchanged {
        Outcome::Refused
    } else {
        Outcome::Failed
    }
}

/// What the working tree must show for a path, once the cheap checks are done.
enum Expected<'a> {
    /// It does not match `HEAD`.
    Differs,
    /// It matches `HEAD`.
    Matches,
    /// A regular file whose raw bytes must hash to this object id.
    Hashes(&'a str),
}

impl Run {
    /// The base is ahead of the branch and the branch has nothing the base lacks: check, and
    /// (real run) fast-forward and pin the candidate again.
    pub(super) fn catch_up(&mut self) -> Result<(), Failure> {
        self.catch_up = Some(CatchUpReport {
            from: self.head_oid.clone(),
            to: self.base_oid.clone(),
            applied: false,
        });
        let raw = self.raw_diff(&self.head_oid, &self.base_oid)?;
        let changes = raw_entries(&raw)?;
        self.check_base_files(&changes)?;
        let conflicts = self.base_conflicts(&changes)?;
        ensure(conflicts.is_empty(), R::CatchUpConflict, || {
            format!(
                "the base changed what the lot also touches: {}",
                list_paths(conflicts.iter().copied())
            )
        })?;
        if self.dry_run {
            return Ok(());
        }
        let delta = self.lot_delta()?;
        self.apply_catch_up(&changes)?;
        // The configuration and the work item are the loaded ones (the base did not change
        // them); only the head and the candidate move.
        self.head_oid.clone_from(&self.base_oid);
        self.capture_candidate()?;
        let after = self.lot_delta()?;
        let drifted = drifted(&raw_entries(&delta)?, &raw_entries(&after)?);
        ensure(drifted.is_empty(), R::CatchUpFailed, || {
            format!(
                "after the fast-forward the lot is not what it was: {} (a rule or attribute of the base changed how Git sees these paths); the branch is at the base {} and the files are untouched",
                list_paths(drifted.iter().copied()),
                self.base_oid
            )
        })
    }

    /// Raw listing of what changed between two commits or trees, gitlinks included whatever
    /// `.gitmodules` says (`ignore = all` would hide a changed submodule revision).
    fn raw_diff(&self, from: &str, to: &str) -> Result<Vec<u8>, Failure> {
        let Some(candidate) = self.candidate.as_ref() else {
            return Err(Failure::new(
                R::ReviewUnavailable,
                "the working tree was not loaded",
            ));
        };
        candidate
            .diff_raw_between(from, to)
            .map_err(|e| Failure::git(&e))
    }

    /// The lot as Git sees it against `HEAD`, raw: its entries (path, new mode, new object id)
    /// must be the same before and after the move.
    fn lot_delta(&self) -> Result<Vec<u8>, Failure> {
        match self.candidate.as_ref() {
            Some(candidate) => candidate
                .diff_tree_raw(&self.head_oid)
                .map_err(|e| Failure::git(&e)),
            None => Err(Failure::new(
                R::ReviewUnavailable,
                "the working tree was not loaded",
            )),
        }
    }

    /// The lot was prepared against this configuration and this work item: a base that changed
    /// either is for the author to bring in by hand.
    fn check_base_files(&self, changes: &[RawEntry<'_>]) -> Result<(), Failure> {
        let touched: Vec<&str> = changes
            .iter()
            .map(|change| change.path)
            .filter(|path| *path == CONFIG_FILE_NAME || *path == self.item_path)
            .collect();
        ensure(touched.is_empty(), R::CatchUpRefused, || {
            format!(
                "the base changed {}, which this finish already loaded",
                list_paths(touched.iter().copied())
            )
        })
    }

    /// The paths the base changed that are not as `HEAD` has them: a changed gitlink (never
    /// looked into), a staged change, or a working tree that does not hold exactly `HEAD`'s
    /// object (same type and mode, raw bytes), or something where `HEAD` has nothing. Empty when
    /// the lot and the base are disjoint. Reads only.
    fn base_conflicts<'a>(&self, changes: &[RawEntry<'a>]) -> Result<Vec<&'a str>, Failure> {
        let staged = self.git_ok(&[
            "diff-index",
            "--cached",
            "--name-only",
            "-z",
            "--ignore-submodules=none",
            &self.head_oid,
        ])?;
        let staged: BTreeSet<&str> = staged.split('\0').filter(|p| !p.is_empty()).collect();
        let mut conflicts = Vec::new();
        let mut to_hash: Vec<(&str, &str)> = Vec::new();
        for change in changes {
            let expected = if change.old_mode == GITLINK
                || change.new_mode == GITLINK
                || staged.contains(change.path)
            {
                Expected::Differs
            } else {
                self.work_tree_expects(change)?
            };
            match expected {
                Expected::Matches => {}
                Expected::Differs => conflicts.push(change.path),
                Expected::Hashes(oid) => to_hash.push((change.path, oid)),
            }
        }
        for chunk in to_hash.chunks(HASH_CHUNK) {
            let mut args = vec!["hash-object", "--no-filters", "--"];
            args.extend(chunk.iter().map(|(path, _)| *path));
            let hashed = self.git_ok(&args)?;
            let mut hashes = hashed.lines();
            for (path, expected) in chunk {
                if hashes.next() != Some(expected) {
                    conflicts.push(*path);
                }
            }
        }
        conflicts.sort_unstable();
        Ok(conflicts)
    }

    /// What the working tree shows at `change.path`, against what `HEAD` has there. Fail-closed:
    /// a path is accepted as absent only when every ancestor is a real directory (or absent) and
    /// the path itself is reported missing; any other I/O error is a refusal.
    fn work_tree_expects<'a>(&self, change: &RawEntry<'a>) -> Result<Expected<'a>, Failure> {
        let in_head = !change.old_mode.bytes().all(|b| b == b'0');
        let leaf = match self.ancestors_of(change.path)? {
            Ancestors::Obstructed => return Ok(Expected::Differs),
            Ancestors::Missing => None,
            Ancestors::Directories => self.lstat(change.path)?,
        };
        let Some(meta) = leaf else {
            // Proven absent: what `HEAD` has not, and a deletion of what it has.
            return Ok(verdict(!in_head));
        };
        if !in_head {
            return Ok(Expected::Differs);
        }
        Ok(match change.old_mode {
            "100644" | "100755" => {
                if meta.is_file() && executable_matches(&meta, change.old_mode == "100755") {
                    Expected::Hashes(change.old_oid)
                } else {
                    Expected::Differs
                }
            }
            "120000" => {
                let target = fs::read_link(self.top.join(change.path)).ok();
                let hashed = target
                    .as_deref()
                    .and_then(link_bytes)
                    .zip(self.candidate.as_ref())
                    .and_then(|(bytes, candidate)| candidate.hash_object(bytes).ok());
                verdict(meta.is_symlink() && hashed.as_deref() == Some(change.old_oid))
            }
            // Anything else finish does not look into.
            _ => Expected::Differs,
        })
    }

    /// `symlink_metadata` of `path` below the top level: `None` when it does not exist.
    fn lstat(&self, path: &str) -> Result<Option<fs::Metadata>, Failure> {
        match fs::symlink_metadata(self.top.join(path)) {
            Ok(meta) => Ok(Some(meta)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Failure::new(
                R::CatchUpRefused,
                format!("cannot inspect `{path}`: {e}"),
            )
            .with_hint(
                "fix the problem named in the message (permissions, a damaged file system), then finish again; nothing was changed",
            )),
        }
    }

    /// The ancestors of `path`, outermost first, as the working tree has them. A symlink or a
    /// file in the way is not a directory: Git's checkout would refuse or follow it.
    fn ancestors_of(&self, path: &str) -> Result<Ancestors, Failure> {
        let mut parents: Vec<&Path> = Path::new(path)
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        parents.reverse();
        for parent in parents {
            match self.lstat(&parent.to_string_lossy())? {
                None => return Ok(Ancestors::Missing),
                Some(meta) if meta.is_dir() => {}
                Some(_) => return Ok(Ancestors::Obstructed),
            }
        }
        Ok(Ancestors::Directories)
    }

    /// `git merge --ff-only --no-overwrite-ignore <pinned base>`, hooks disabled as for the
    /// commit, and no setting of the user's that changes a merge: not an autostash (it would
    /// stash and restore files the checkout meant to keep), not a squash from the branch's
    /// `mergeoptions`. The outcome is judged from `HEAD` and the raw index bytes.
    fn apply_catch_up(&mut self, changes: &[RawEntry<'_>]) -> Result<(), Failure> {
        let (from, to) = (self.head_oid.clone(), self.base_oid.clone());
        let read_index = |what: &str| {
            fs::read(&self.paths.index).map_err(|e| {
                Failure::new(
                    R::GitError,
                    format!("cannot read the index {what} the fast-forward: {e}"),
                )
            })
        };
        let index_before = read_index("before")?;
        let hooks_dir =
            ScratchDir::create().map_err(|e| Failure::new(R::CatchUpFailed, e.to_string()))?;
        let hooks = format!("core.hooksPath={}", hooks_dir.path().display());
        let mergeoptions = format!("branch.{}.mergeoptions=", short(&self.head_ref));
        let run = self.git(&[
            "-c",
            &hooks,
            "-c",
            &mergeoptions,
            "merge",
            "-q",
            "--ff-only",
            "--no-overwrite-ignore",
            "--no-autostash",
            "--no-squash",
            &to,
        ])?;
        let index_after = read_index("after")?;
        let head = self.git_ok(&["rev-parse", "HEAD"])?.trim().to_string();
        let index_unchanged = index_after == index_before;
        match outcome(run.success(), &head, &from, &to, index_unchanged) {
            Outcome::Applied => {
                if let Some(catch_up) = self.catch_up.as_mut() {
                    catch_up.applied = true;
                }
                Ok(())
            }
            Outcome::Refused => {
                // Git failed with `HEAD` and the index as before; the working tree is as before
                // only if the proof that the lot and the base are disjoint still holds (a
                // checkout writes files before it fails, a filter can fail at the last one).
                let diagnostic = run.diagnostic();
                match self.base_conflicts(changes) {
                    Ok(changed) if changed.is_empty() => Err(Failure::new(
                        R::CatchUpConflict,
                        format!("git refused the fast-forward to {to}: {diagnostic}"),
                    )),
                    Ok(changed) => Err(self.failed_state(
                        &head,
                        &format!(
                            "the checkout changed {}",
                            list_paths(changed.iter().copied())
                        ),
                        &diagnostic,
                    )),
                    Err(e) => Err(self.failed_state(
                        &head,
                        &format!("the working tree could not be verified ({})", e.message),
                        &diagnostic,
                    )),
                }
            }
            Outcome::Failed => {
                let index = if index_unchanged {
                    "the index is unchanged"
                } else {
                    "the index was rewritten"
                };
                Err(self.failed_state(
                    &head,
                    &format!("{index} and the working tree may have been changed"),
                    &run.diagnostic(),
                ))
            }
        }
    }

    /// `catch_up_failed` for a fast-forward that did not end as proved: the state found, then
    /// Git's own words.
    fn failed_state(&self, head: &str, state: &str, diagnostic: &str) -> Failure {
        Failure::new(
            R::CatchUpFailed,
            format!(
                "HEAD is {head} (it was {}, the base is {}); {state}; `git merge --ff-only` said: {diagnostic}",
                self.head_oid, self.base_oid
            ),
        )
    }

    /// The `pre_flight` detail of a dry run that needs a catch-up.
    pub(super) fn catch_up_dry_detail(&self, catch_up: &CatchUpReport) -> String {
        format!(
            "branch `{}` at {} would be fast-forwarded to `{}` ({}): the base and the lot touch disjoint paths; the checks on the caught-up lot (item paths, review, message) run in a real run",
            short(&self.head_ref),
            catch_up.from,
            short(&self.base_ref),
            catch_up.to,
        )
    }
}

/// What the ancestors of a path are in the working tree.
enum Ancestors {
    /// All real directories.
    Directories,
    /// One does not exist: so neither does the path.
    Missing,
    /// One is a file or a symlink.
    Obstructed,
}

/// The paths whose entry (path, new mode, new object id) is not in both deltas.
fn drifted<'a>(before: &[RawEntry<'a>], after: &[RawEntry<'a>]) -> Vec<&'a str> {
    let entries = |delta: &[RawEntry<'a>]| -> BTreeSet<(&'a str, &'a str, &'a str)> {
        delta
            .iter()
            .map(|e| (e.path, e.new_mode, e.new_oid))
            .collect()
    };
    let (before, after) = (entries(before), entries(after));
    let mut paths: Vec<&str> = before
        .symmetric_difference(&after)
        .map(|entry| entry.0)
        .collect();
    paths.dedup();
    paths
}

/// The raw bytes of a symlink target.
#[cfg(unix)]
fn link_bytes(target: &Path) -> Option<&[u8]> {
    use std::os::unix::ffi::OsStrExt;
    Some(target.as_os_str().as_bytes())
}

/// A target that is not UTF-8 cannot be hashed faithfully here: refuse it.
#[cfg(not(unix))]
fn link_bytes(target: &Path) -> Option<&[u8]> {
    target.to_str().map(str::as_bytes)
}

const fn verdict<'a>(matches: bool) -> Expected<'a> {
    if matches {
        Expected::Matches
    } else {
        Expected::Differs
    }
}

#[cfg(unix)]
fn executable_matches(meta: &fs::Metadata, executable: bool) -> bool {
    use std::os::unix::fs::PermissionsExt;
    (meta.permissions().mode() & 0o100 != 0) == executable
}

/// No exec bit on this platform to compare: the content decides.
#[cfg(not(unix))]
fn executable_matches(_meta: &fs::Metadata, _executable: bool) -> bool {
    true
}
