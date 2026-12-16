//! Deterministic cross-family review policy.
//!
//! A review *receipt* (who implemented, who reviewed, verdict) is stored per work item inside
//! the Git common directory and bound to a fingerprint of the effective working tree relative
//! to the base branch. [`check_review_policy`] folds the receipt, the fingerprint and the
//! `[review]` config into one typed [`ReviewStatus`].
//!
//! Model identifiers are self-reported declarations: the policy checks that the two declared
//! families differ, it cannot prove who actually reviewed.

mod policy;
mod receipt;
mod snapshot;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use thiserror::Error;

use crate::config::{ProjectConfig, ReviewConfig};
use crate::error::Result;
use crate::git::{
    GitPaths, ensure_temp_dir_outside_worktree, git_output, open_worktree, validate_base_ref,
};
use crate::work_item::Board;

pub use policy::{
    ModelFamily, ReviewIssue, ReviewRequirement, ReviewStatus, ReviewVerdict,
    check_impl_attribution, family_prefix_help, is_valid_thinking_level, model_family,
};
pub use receipt::{RECEIPT_SCHEMA_VERSION, ReviewInput, ReviewReceipt, ReviewRound};
pub use snapshot::WorkTreeSnapshot;

use policy::{canonical_base_in, requirement_of, status_of};
use receipt::{
    ReceiptFields, ReceiptLock, check_receipt_fields, normalize_issues, read_receipt,
    validate_work_item_file_name, write_receipt,
};
use snapshot::{FINGERPRINT_PREFIX, raw_diff_paths};

#[derive(Debug, Error)]
pub enum ReviewError {
    #[error(
        "invalid review base ref `{base}`: must be non-empty, not start with `-` or `~`, and contain only `[A-Za-z0-9._/@~-]`"
    )]
    InvalidBase { base: String },

    #[error("invalid review input: {message}")]
    InvalidInput { message: String },

    #[error("invalid review receipt {path}: {message}")]
    InvalidReceipt { path: PathBuf, message: String },

    #[error(
        "review receipt for `{work_item}` is locked by another writer ({path}); wait for it to finish, or remove `{path}` if a previous run crashed"
    )]
    ReceiptLocked { work_item: String, path: PathBuf },

    #[error("unresolved merge conflicts in the index ({}); resolve them first", .paths.join(", "))]
    UnmergedIndex { paths: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewReport {
    pub work_item: String,
    pub base: String,
    pub merge_base: String,
    /// Fingerprint of the current effective working tree relative to the merge base.
    pub fingerprint: String,
    pub changed_paths: Vec<String>,
    pub matched_paths: Vec<String>,
    pub status: ReviewStatus,
    pub receipt: Option<ReviewReceipt>,
    /// Why a review is required; `None` iff `status` is `not_required`.
    pub required_by: Option<ReviewRequirement>,
    /// Tree of the effective working tree this report judged (the review snapshot). Not part
    /// of the JSON contract: `finish` compares it with the candidate tree it pinned.
    #[serde(skip)]
    pub tree: String,
}

/// Evaluate the review policy of `work_item_id` against the diff relative to `base`
/// (default `config.base_branch`). Read-only.
pub fn check_review_policy(
    repo_root: &Path,
    config: &ProjectConfig,
    work_item_id: &str,
    base: Option<&str>,
) -> Result<ReviewReport> {
    let ctx = Context::prepare(repo_root, config, work_item_id, base, None)?;
    // Load (and validate) the receipt before the comparatively expensive snapshot.
    let receipt = read_receipt(&ctx.receipt_path(), work_item_id, &config.review.families)?;
    let snapshot = ctx.snapshot(config, None)?;
    Ok(ctx.report(snapshot, &config.review, receipt))
}

/// Repository facts a caller (`finish`) already pinned and checked, which
/// [`check_review_policy_in`] reuses instead of reading them again.
pub struct Pinned<'a> {
    /// Worktree top level ([`crate::git::open_worktree`]).
    pub top: &'a Path,
    pub paths: &'a GitPaths,
    pub board: &'a Board,
    /// The base ref the review is judged against.
    pub base: &'a str,
    /// The merge base of `base` and `HEAD`, established by the caller (`finish`: the base
    /// commit it pinned, proven an ancestor of the `HEAD` it pinned), so a ref that moves
    /// during the check cannot select another diff.
    pub merge_base: &'a str,
}

/// [`check_review_policy`] over `captured`, a working-tree snapshot the caller already holds
/// (and has checked): it is judged as it is, and its tree is `ReviewReport::tree`. The caller
/// keeps the snapshot, so it can be judged again.
pub fn check_review_policy_in(
    pinned: &Pinned<'_>,
    config: &ProjectConfig,
    work_item_id: &str,
    captured: &WorkTreeSnapshot,
) -> Result<ReviewReport> {
    let ctx = Context::prepare(pinned.top, config, work_item_id, None, Some(pinned))?;
    let receipt = read_receipt(&ctx.receipt_path(), work_item_id, &config.review.families)?;
    let snapshot = ctx.snapshot(config, Some(captured))?;
    Ok(ctx.report(snapshot, &config.review, receipt))
}

/// Store a review receipt for `work_item_id`, bound to the current fingerprint, and return
/// the resulting report. Recording a same-family or blocking verdict is allowed: the returned
/// status reports it.
pub fn record_review(
    repo_root: &Path,
    config: &ProjectConfig,
    work_item_id: &str,
    input: ReviewInput,
    base: Option<&str>,
) -> Result<ReviewReport> {
    let families = &config.review.families;
    check_receipt_fields(
        families,
        &ReceiptFields {
            impl_model: &input.impl_model,
            impl_thinking: input.impl_thinking.as_deref(),
            reviewer_model: &input.reviewer_model,
            reviewer_thinking: input.reviewer_thinking.as_deref(),
            rounds: input.rounds,
            verdict: input.verdict,
            issues: &input.issues,
        },
    )
    .map_err(|message| ReviewError::InvalidInput { message })?;
    let ctx = Context::prepare(repo_root, config, work_item_id, base, None)?;
    let receipt_path = ctx.receipt_path();
    let lock = ReceiptLock::acquire(&receipt_path, work_item_id)?;
    let previous = read_receipt(&receipt_path, work_item_id, families)?;
    let snapshot = ctx.snapshot(config, None)?;
    let history = previous.map_or_else(Vec::new, ReviewReceipt::into_history);
    let receipt = ReviewReceipt {
        work_item: work_item_id.to_string(),
        impl_family: model_family(families, &input.impl_model),
        reviewer_family: model_family(families, &input.reviewer_model),
        impl_model: input.impl_model,
        impl_thinking: input.impl_thinking,
        reviewer_model: input.reviewer_model,
        reviewer_thinking: input.reviewer_thinking,
        verdict: input.verdict,
        rounds: input.rounds,
        summary: input.summary,
        base: ctx.base.clone(),
        fingerprint: snapshot.fingerprint.clone(),
        recorded_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default(),
        issues: normalize_issues(input.issues),
        history,
    };
    write_receipt(&receipt_path, &receipt)?;
    drop(lock);
    Ok(ctx.report(snapshot, &config.review, Some(receipt)))
}

/// Validated inputs shared by the entry points.
struct Context {
    top: PathBuf,
    paths: GitPaths,
    work_item: String,
    base: String,
    /// Pinned by the caller ([`Pinned::merge_base`]); computed from `base` otherwise.
    merge_base: Option<String>,
    /// Exact names of the local branches (`refs/heads/...`), used to give `main` and
    /// `refs/heads/main` the same identity.
    heads: Vec<String>,
}

/// Everything derived from the repository state.
struct Snapshot {
    tree: String,
    merge_base: String,
    fingerprint: String,
    changed_paths: Vec<String>,
    matched_paths: Vec<String>,
}

impl Context {
    fn prepare(
        repo_root: &Path,
        config: &ProjectConfig,
        work_item_id: &str,
        base: Option<&str>,
        pinned: Option<&Pinned<'_>>,
    ) -> Result<Self> {
        let base = pinned
            .map(|p| p.base)
            .or(base)
            .unwrap_or(&config.base_branch);
        validate_base_ref(base).map_err(|_| ReviewError::InvalidBase {
            base: base.to_string(),
        })?;
        validate_work_item_file_name(work_item_id)?;
        // Before any Git process runs: a temp dir inside the worktree is not supported.
        ensure_temp_dir_outside_worktree(repo_root)?;

        let (top, paths, loaded);
        let board = if let Some(pinned) = pinned {
            (top, paths) = (pinned.top.to_path_buf(), pinned.paths.clone());
            pinned.board
        } else {
            (top, paths) = open_worktree(repo_root)?;
            loaded = Board::load_with_top_level(repo_root, &top, config)?;
            &loaded
        };
        board.get(work_item_id)?;

        let heads: Vec<String> = git_output(
            &top,
            &["for-each-ref", "--format=%(refname)", "refs/heads/"],
        )?
        .lines()
        .map(str::to_string)
        .collect();
        // The base is canonicalized *here*, before the merge base, the receipt and the report
        // use it: a tag or remote branch that shadows the short name of a local branch can
        // never select a different diff than `refs/heads/<name>`.
        let base = canonical_base_in(&heads, base)?;
        Ok(Self {
            top,
            paths,
            work_item: work_item_id.to_string(),
            base,
            merge_base: pinned.map(|p| p.merge_base.to_string()),
            heads,
        })
    }

    /// The identity of a base recorded in an existing receipt: `refs/heads/<name>` when
    /// `<name>` is exactly an existing local branch (case-sensitive), the string as given
    /// otherwise. A receipt written before the base was canonicalized (`main`) therefore still
    /// matches a check against `refs/heads/main`.
    fn canonical_base(&self, base: &str) -> String {
        // A stored receipt that cannot be canonicalized keeps its spelling: it then differs
        // from the (canonical) current base and reads as stale.
        canonical_base_in(&self.heads, base).unwrap_or_else(|_| base.to_string())
    }

    /// Fingerprint of the effective working tree against the merge base.
    ///
    /// The working tree is materialized as a tree object by [`WorkTreeSnapshot`] (a copy of
    /// the real index plus `git add -A`, using a private index and object directory, so the
    /// repository is never written), then compared to the merge base with
    /// `git diff-tree -r -z --raw --no-renames --no-abbrev`. Each raw entry carries old/new
    /// mode, old/new object id, status and the path bytes, so the result changes on any
    /// content, mode, symlink-target or gitlink change and is identical whether a change is
    /// untracked, staged or committed.
    fn snapshot(
        &self,
        config: &ProjectConfig,
        captured: Option<&WorkTreeSnapshot>,
    ) -> Result<Snapshot> {
        let merge_base = match &self.merge_base {
            Some(pinned) => pinned.clone(),
            None => git_output(&self.top, &["merge-base", &self.base, "HEAD"])?
                .trim()
                .to_string(),
        };
        let owned;
        let snapshot = match captured {
            Some(snapshot) => snapshot,
            None => {
                owned = WorkTreeSnapshot::capture(&self.top, &self.paths)?;
                &owned
            }
        };
        let raw = snapshot.diff_tree_raw(&merge_base)?;
        let changed_paths = raw_diff_paths(&raw)?;
        let mut stream = FINGERPRINT_PREFIX.to_vec();
        stream.extend_from_slice(&raw);
        let fingerprint = snapshot.hash_object(&stream)?;
        let matched_paths = changed_paths
            .iter()
            .filter(|path| config.review.matches_path(path))
            .cloned()
            .collect();
        Ok(Snapshot {
            tree: snapshot.tree().to_string(),
            merge_base,
            fingerprint,
            changed_paths,
            matched_paths,
        })
    }

    fn receipt_path(&self) -> PathBuf {
        self.paths
            .common_dir
            .join("kalibr")
            .join("reviews")
            .join(format!("{}.json", self.work_item))
    }

    fn report(
        self,
        snapshot: Snapshot,
        review: &ReviewConfig,
        receipt: Option<ReviewReceipt>,
    ) -> ReviewReport {
        // Both sides are compared by identity, so receipts recorded before this normalization
        // (`main`) keep matching checks against `refs/heads/main`.
        let comparable = receipt.clone().map(|mut r| {
            r.base = self.canonical_base(&r.base);
            r
        });
        let status = status_of(
            review,
            &snapshot.matched_paths,
            comparable.as_ref(),
            &self.base,
            &snapshot.fingerprint,
        );
        let required_by = requirement_of(&snapshot.matched_paths, comparable.as_ref(), &self.base);
        ReviewReport {
            work_item: self.work_item,
            base: self.base,
            merge_base: snapshot.merge_base,
            fingerprint: snapshot.fingerprint,
            changed_paths: snapshot.changed_paths,
            matched_paths: snapshot.matched_paths,
            status,
            receipt,
            required_by,
            tree: snapshot.tree,
        }
    }
}
