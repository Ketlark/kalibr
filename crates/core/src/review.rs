//! Deterministic cross-family review policy.
//!
//! A review *receipt* (who implemented, who reviewed, verdict) is stored per work item inside
//! the Git common directory and bound to a fingerprint of the effective working tree relative
//! to the base branch. [`check_review_policy`] folds the receipt, the fingerprint and the
//! `[review]` config into one typed [`ReviewStatus`].
//!
//! Model identifiers are self-reported declarations: the policy checks that the two declared
//! families differ, it cannot prove who actually reviewed.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::{ProjectConfig, ReviewConfig};
use crate::error::{Error, Result};
use crate::git::{
    GitPaths, WorkTreeSnapshot, ensure_temp_dir_outside_worktree, ensure_worktree_root, git_output,
    git_paths,
};
use crate::work_item::Board;

/// Version written inside every stored receipt file.
pub const RECEIPT_SCHEMA_VERSION: u32 = 1;

/// Prefix of the byte stream hashed into a fingerprint; bump it when the recipe changes.
const FINGERPRINT_PREFIX: &[u8] = b"kalibr-review-fp-v2\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Accept,
    FixBeforeMerge,
    Block,
}

/// Coarse model vendor family. Serialized as a string: `anthropic`, `openai`, `google` or
/// `other:<token>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum ModelFamily {
    Anthropic,
    OpenAi,
    Google,
    Other(String),
}

impl std::fmt::Display for ModelFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Anthropic => f.write_str("anthropic"),
            Self::OpenAi => f.write_str("openai"),
            Self::Google => f.write_str("google"),
            Self::Other(token) => write!(f, "other:{token}"),
        }
    }
}

impl From<ModelFamily> for String {
    fn from(family: ModelFamily) -> Self {
        family.to_string()
    }
}

impl From<String> for ModelFamily {
    fn from(raw: String) -> Self {
        match raw.as_str() {
            "anthropic" => Self::Anthropic,
            "openai" => Self::OpenAi,
            "google" => Self::Google,
            other => Self::Other(other.strip_prefix("other:").unwrap_or(other).to_string()),
        }
    }
}

/// Recognized families (in order of first appearance, deduplicated) and the first token of a
/// model identifier, which is lowercased and split on non-alphanumeric characters.
fn scan_model(model: &str) -> (Vec<ModelFamily>, Option<String>) {
    let lowered = model.to_lowercase();
    let mut first = None;
    let mut found: Vec<ModelFamily> = Vec::new();
    for token in lowered
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
    {
        first.get_or_insert_with(|| token.to_string());
        if let Some(family) = family_of_token(token)
            && !found.contains(&family)
        {
            found.push(family);
        }
    }
    (found, first)
}

/// Classify a model identifier (`claude-sonnet-5-5`, `codex/gpt-6.2-sol`, ...) by its vendor
/// family. Tokens are matched by prefix so version-suffixed aliases (`claude3`, `gpt5`) work.
/// If no token names a known family the family is `Other(<first token>)`. When tokens name
/// several families (`openai/claude-opus`) the first one wins here; [`record_review`] and
/// receipt loading reject such identifiers.
pub fn model_family(model: &str) -> ModelFamily {
    let (found, first) = scan_model(model);
    found
        .into_iter()
        .next()
        .unwrap_or_else(|| ModelFamily::Other(first.unwrap_or_default()))
}

/// Strict classification: an error message for an empty identifier or one whose tokens name
/// different recognized families.
fn classify_model(model: &str) -> std::result::Result<ModelFamily, String> {
    let (found, first) = scan_model(model);
    match (found.as_slice(), first) {
        (_, None) => Err("model identifier must not be empty".to_string()),
        ([], Some(first)) => Ok(ModelFamily::Other(first)),
        ([family], _) => Ok(family.clone()),
        (many, _) => Err(format!(
            "model `{model}` names conflicting families ({})",
            many.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn family_of_token(token: &str) -> Option<ModelFamily> {
    const ANTHROPIC: [&str; 6] = ["claude", "anthropic", "opus", "sonnet", "haiku", "fable"];
    const OPENAI: [&str; 4] = ["gpt", "openai", "chatgpt", "codex"];
    const GOOGLE: [&str; 4] = ["gemini", "gemma", "google", "antigravity"];
    if ANTHROPIC.iter().any(|p| token.starts_with(p)) {
        Some(ModelFamily::Anthropic)
    } else if OPENAI.iter().any(|p| token.starts_with(p)) || is_o_series(token) {
        Some(ModelFamily::OpenAi)
    } else if GOOGLE.iter().any(|p| token.starts_with(p)) || matches!(token, "palm" | "bard") {
        Some(ModelFamily::Google)
    } else {
        None
    }
}

/// `o1`, `o3`, `o4`, optionally followed by letters (`o4mini`), but not `o10` or `o3000`.
fn is_o_series(token: &str) -> bool {
    let mut chars = token.chars();
    chars.next() == Some('o')
        && matches!(chars.next(), Some('1' | '3' | '4'))
        && chars.next().is_none_or(char::is_alphabetic)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    /// No changed path matches `[review].required_on`.
    NotRequired,
    /// A review is required and no receipt exists.
    Required,
    /// A receipt exists but the diff (or base) changed since it was recorded.
    Stale,
    /// `cross_family = true` and implementer and reviewer share a model family.
    SameFamilyViolation,
    /// `cross_family = true` and a model family could not be identified (`other:*`), so
    /// independence cannot be established.
    UnknownFamily,
    /// The receipt verdict is `fix_before_merge` or `block`.
    Blocked,
    /// A current, accepted, policy-compliant receipt exists.
    Approved,
}

impl ReviewStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRequired => "not_required",
            Self::Required => "required",
            Self::Stale => "stale",
            Self::SameFamilyViolation => "same_family_violation",
            Self::UnknownFamily => "unknown_family",
            Self::Blocked => "blocked",
            Self::Approved => "approved",
        }
    }

    /// `true` when closure may proceed: no review needed, or a valid approval.
    pub fn is_satisfied(self) -> bool {
        matches!(self, Self::NotRequired | Self::Approved)
    }
}

/// What a caller supplies to [`record_review`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewInput {
    pub impl_model: String,
    pub reviewer_model: String,
    pub verdict: ReviewVerdict,
    pub rounds: u32,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewReceipt {
    pub work_item: String,
    pub impl_model: String,
    pub reviewer_model: String,
    pub impl_family: ModelFamily,
    pub reviewer_family: ModelFamily,
    pub verdict: ReviewVerdict,
    pub rounds: u32,
    pub summary: String,
    /// Base ref the reviewed diff was computed against.
    pub base: String,
    /// Fingerprint of the reviewed diff.
    pub fingerprint: String,
    pub recorded_at_unix: u64,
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
    /// Tree of the effective working tree that was fingerprinted. Not part of the JSON
    /// contract: `finish` uses it to prove that the reviewed tree is the commit candidate.
    #[serde(skip)]
    pub snapshot_tree: String,
}

/// On-disk receipt: the receipt plus a schema version.
#[derive(Serialize, Deserialize)]
struct StoredReceipt {
    schema_version: u32,
    #[serde(flatten)]
    receipt: ReviewReceipt,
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
    let receipt = read_receipt(&ctx.receipt_path(), work_item_id)?;
    let snapshot = ctx.snapshot(config)?;
    Ok(ctx.report(snapshot, &config.review, receipt))
}

/// [`check_review_policy`] for a caller that already holds the validated repository context:
/// the worktree top level and the loaded [`Board`] are reused instead of being read again
/// (`finish` loads them once in `pre_flight`). `base_oid` is the object id the caller pinned
/// for `base`; the merge base is computed from it instead of from a re-resolved name.
pub fn check_review_policy_in(
    top: &Path,
    board: &Board,
    config: &ProjectConfig,
    work_item_id: &str,
    base: Option<&str>,
    base_oid: Option<&str>,
) -> Result<ReviewReport> {
    let mut ctx = Context::prepare(top, config, work_item_id, base, Some((top, board)))?;
    ctx.base_oid = base_oid.map(str::to_string);
    let receipt = read_receipt(&ctx.receipt_path(), work_item_id)?;
    let snapshot = ctx.snapshot(config)?;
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
    check_receipt_fields(&input.impl_model, &input.reviewer_model, input.rounds)
        .map_err(|message| Error::InvalidReviewInput { message })?;
    let ctx = Context::prepare(repo_root, config, work_item_id, base, None)?;
    let snapshot = ctx.snapshot(config)?;
    let receipt = ReviewReceipt {
        work_item: work_item_id.to_string(),
        impl_family: model_family(&input.impl_model),
        reviewer_family: model_family(&input.reviewer_model),
        impl_model: input.impl_model,
        reviewer_model: input.reviewer_model,
        verdict: input.verdict,
        rounds: input.rounds,
        summary: input.summary,
        base: ctx.base.clone(),
        fingerprint: snapshot.fingerprint.clone(),
        recorded_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default(),
    };
    write_receipt(&ctx.receipt_path(), &receipt)?;
    Ok(ctx.report(snapshot, &config.review, Some(receipt)))
}

/// Field rules shared by recording and loading: classifiable, non-conflicting models and at
/// least one round.
fn check_receipt_fields(
    impl_model: &str,
    reviewer_model: &str,
    rounds: u32,
) -> std::result::Result<(), String> {
    classify_model(impl_model).map_err(|e| format!("implementer: {e}"))?;
    classify_model(reviewer_model).map_err(|e| format!("reviewer: {e}"))?;
    if rounds == 0 {
        return Err("rounds must be at least 1".to_string());
    }
    Ok(())
}

fn validate_work_item_file_name(id: &str) -> Result<()> {
    if id.is_empty() || id == "." || id == ".." || id.contains(['/', '\\', '\0']) {
        return Err(Error::InvalidReviewInput {
            message: format!("work item id `{id}` cannot be used as a receipt file name"),
        });
    }
    Ok(())
}

fn status_of(
    review: &ReviewConfig,
    matched_paths: &[String],
    receipt: Option<&ReviewReceipt>,
    base: &str,
    fingerprint: &str,
) -> ReviewStatus {
    if matched_paths.is_empty() {
        return ReviewStatus::NotRequired;
    }
    let Some(receipt) = receipt else {
        return ReviewStatus::Required;
    };
    if receipt.fingerprint != fingerprint || receipt.base != base {
        return ReviewStatus::Stale;
    }
    if review.cross_family {
        if receipt.impl_family == receipt.reviewer_family {
            return ReviewStatus::SameFamilyViolation;
        }
        if matches!(receipt.impl_family, ModelFamily::Other(_))
            || matches!(receipt.reviewer_family, ModelFamily::Other(_))
        {
            return ReviewStatus::UnknownFamily;
        }
    }
    match receipt.verdict {
        ReviewVerdict::FixBeforeMerge | ReviewVerdict::Block => ReviewStatus::Blocked,
        ReviewVerdict::Accept => ReviewStatus::Approved,
    }
}

/// Validated inputs shared by both entry points.
struct Context {
    top: PathBuf,
    paths: GitPaths,
    work_item: String,
    base: String,
    /// The object id the caller pinned for `base`: the merge base is computed from it, so a
    /// ref that moves (or is re-resolved) during the check cannot select another diff.
    base_oid: Option<String>,
    /// Exact names of the local branches (`refs/heads/...`), used to give `main` and
    /// `refs/heads/main` the same identity.
    heads: Vec<String>,
}

/// Everything derived from the repository state.
struct Snapshot {
    merge_base: String,
    tree: String,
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
        known: Option<(&Path, &Board)>,
    ) -> Result<Self> {
        let base = base.unwrap_or(&config.base_branch);
        crate::gate::validate_base(base).map_err(|_| Error::InvalidReviewBase {
            base: base.to_string(),
        })?;
        validate_work_item_file_name(work_item_id)?;
        // Before any Git process runs: a temp dir inside the worktree is not supported.
        ensure_temp_dir_outside_worktree(repo_root)?;

        let (top, loaded);
        let board = if let Some((known_top, known_board)) = known {
            top = known_top.to_path_buf();
            known_board
        } else {
            top = ensure_worktree_root(repo_root)?;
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
            paths: git_paths(&top)?,
            top,
            work_item: work_item_id.to_string(),
            base,
            base_oid: None,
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
    fn snapshot(&self, config: &ProjectConfig) -> Result<Snapshot> {
        let merge_base = git_output(
            &self.top,
            &[
                "merge-base",
                self.base_oid.as_deref().unwrap_or(&self.base),
                "HEAD",
            ],
        )?
        .trim()
        .to_string();
        let snapshot = WorkTreeSnapshot::capture(&self.top, &self.paths)?;
        let raw = snapshot.diff_tree_raw(&merge_base)?;
        let changed_paths = raw_diff_paths(&raw)?;
        let mut stream = FINGERPRINT_PREFIX.to_vec();
        stream.extend_from_slice(&raw);
        let fingerprint = snapshot.hash_object(&stream)?;
        let matched_paths = changed_paths
            .iter()
            .filter(|path| {
                config
                    .review
                    .required_on
                    .iter()
                    .any(|pattern| glob::is_match(pattern, path))
            })
            .cloned()
            .collect();
        Ok(Snapshot {
            merge_base,
            tree: snapshot.tree_id().to_string(),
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
        ReviewReport {
            work_item: self.work_item,
            base: self.base,
            merge_base: snapshot.merge_base,
            fingerprint: snapshot.fingerprint,
            changed_paths: snapshot.changed_paths,
            matched_paths: snapshot.matched_paths,
            status,
            receipt,
            snapshot_tree: snapshot.tree,
        }
    }
}

/// The identity of `base`: `refs/heads/<base>` when that is exactly one of `heads`, else
/// `base` unchanged. Idempotent: a name that already is an exact local branch ref
/// (`refs/heads/main`) is used as is and never prefixed again, even when a branch literally
/// named `refs/heads/main` (the ref `refs/heads/refs/heads/main`) exists. A `refs/heads/...`
/// spelling that is *only* the short name of such a branch is ambiguous and refused.
fn canonical_base_in(heads: &[String], base: &str) -> Result<String> {
    let full = format!("refs/heads/{base}");
    if base.starts_with("refs/heads/") {
        if heads.iter().any(|h| h == base) {
            return Ok(base.to_string());
        }
        if heads.contains(&full) {
            return Err(Error::InvalidReviewInput {
                message: format!(
                    "base `{base}` is ambiguous: only the branch `{full}` exists, not `{base}`; spell it `{full}`"
                ),
            });
        }
        return Ok(base.to_string());
    }
    Ok(if heads.contains(&full) {
        full
    } else {
        base.to_string()
    })
}

/// Paths of a `git diff-tree -r -z --raw --no-renames` listing (`:<meta>\0<path>\0` entries),
/// in Git's byte order. A path that is not valid UTF-8 is an error: it cannot be represented
/// in the JSON report or matched against globs without substitution.
fn raw_diff_paths(raw: &[u8]) -> Result<Vec<String>> {
    let malformed = |message: &str| Error::Git {
        command: "git diff-tree".to_string(),
        message: message.to_string(),
    };
    let mut parts = raw.split(|b| *b == 0).filter(|part| !part.is_empty());
    let mut paths = Vec::new();
    while let Some(meta) = parts.next() {
        if !meta.starts_with(b":") {
            return Err(malformed("unexpected raw diff entry"));
        }
        let Some(path) = parts.next() else {
            return Err(malformed("raw diff entry without a path"));
        };
        let path = String::from_utf8(path.to_vec()).map_err(|_| Error::InvalidReviewInput {
            message: format!(
                "changed path `{}` is not valid UTF-8 and cannot be reviewed",
                String::from_utf8_lossy(path)
            ),
        })?;
        paths.push(path);
    }
    Ok(paths)
}

fn read_receipt(path: &Path, work_item_id: &str) -> Result<Option<ReviewReceipt>> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(Error::ReadFile {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let invalid = |message: String| Error::InvalidReviewReceipt {
        path: path.to_path_buf(),
        message,
    };
    let value: serde_json::Value =
        serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string()))?;
    let version = value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64);
    if version != Some(u64::from(RECEIPT_SCHEMA_VERSION)) {
        return Err(invalid(format!(
            "unsupported schema_version {} (expected {RECEIPT_SCHEMA_VERSION})",
            version.map_or_else(|| "(missing)".to_string(), |v| v.to_string())
        )));
    }
    let stored: StoredReceipt =
        serde_json::from_value(value).map_err(|e| invalid(e.to_string()))?;
    let mut receipt = stored.receipt;
    if receipt.work_item != work_item_id {
        return Err(invalid(format!(
            "receipt belongs to `{}`, not `{work_item_id}`",
            receipt.work_item
        )));
    }
    check_receipt_fields(&receipt.impl_model, &receipt.reviewer_model, receipt.rounds)
        .map_err(invalid)?;
    // Families are derived data: always reflect the current classifier.
    receipt.impl_family = model_family(&receipt.impl_model);
    receipt.reviewer_family = model_family(&receipt.reviewer_model);
    Ok(Some(receipt))
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Write the receipt through a temp file in the same directory, then rename it into place.
fn write_receipt(path: &Path, receipt: &ReviewReceipt) -> Result<()> {
    use std::io::Write;

    let write_err = |path: &Path, source: std::io::Error| Error::WriteFile {
        path: path.to_path_buf(),
        source,
    };
    let Some(dir) = path.parent() else {
        return Err(write_err(
            path,
            std::io::Error::other("receipt path has no parent directory"),
        ));
    };
    fs::create_dir_all(dir).map_err(|source| write_err(dir, source))?;

    let stored = StoredReceipt {
        schema_version: RECEIPT_SCHEMA_VERSION,
        receipt: receipt.clone(),
    };
    let mut body = serde_json::to_vec_pretty(&stored)
        .map_err(|e| write_err(path, std::io::Error::other(e)))?;
    body.push(b'\n');

    let temp = dir.join(format!(
        ".{}.tmp-{}-{}",
        receipt.work_item,
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&body)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if let Err(source) = result {
        let _ = fs::remove_file(&temp);
        return Err(write_err(path, source));
    }
    Ok(())
}

/// Pure-std glob matcher for `required_on` patterns over `/`-separated repo-relative paths.
///
/// - `*` matches any run of characters except `/`
/// - `?` matches exactly one character except `/`
/// - a path segment that is exactly `**` matches zero or more whole segments
mod glob {
    pub(super) fn is_match(pattern: &str, path: &str) -> bool {
        let pat: Vec<&str> = pattern.split('/').collect();
        let segs: Vec<&str> = path.split('/').collect();
        let (p, s) = (pat.len(), segs.len());
        // table[i][j]: pat[i..] matches segs[j..]
        let mut table = vec![vec![false; s + 1]; p + 1];
        table[p][s] = true;
        for i in (0..p).rev() {
            for j in (0..=s).rev() {
                table[i][j] = if pat[i] == "**" {
                    table[i + 1][j] || (j < s && table[i][j + 1])
                } else {
                    j < s && segment_match(pat[i], segs[j]) && table[i + 1][j + 1]
                };
            }
        }
        table[0][0]
    }

    /// Match one segment: `*` any run of characters, `?` exactly one.
    fn segment_match(pattern: &str, text: &str) -> bool {
        let p: Vec<char> = pattern.chars().collect();
        let t: Vec<char> = text.chars().collect();
        let (mut pi, mut ti) = (0, 0);
        // Position of the last `*` in the pattern and the text index it currently covers up to.
        let mut star: Option<(usize, usize)> = None;
        while ti < t.len() {
            match p.get(pi) {
                Some('*') => {
                    star = Some((pi, ti));
                    pi += 1;
                }
                Some(&c) if c == '?' || Some(&c) == t.get(ti) => {
                    pi += 1;
                    ti += 1;
                }
                _ => match star {
                    Some((star_pi, star_ti)) => {
                        pi = star_pi + 1;
                        ti = star_ti + 1;
                        star = Some((star_pi, star_ti + 1));
                    }
                    None => return false,
                },
            }
        }
        while p.get(pi) == Some(&'*') {
            pi += 1;
        }
        pi == p.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn family(model: &str) -> ModelFamily {
        model_family(model)
    }

    fn other(token: &str) -> ModelFamily {
        ModelFamily::Other(token.to_string())
    }

    #[test]
    fn classifier_covers_bare_provider_qualified_and_versioned_names() {
        for model in [
            "claude-sonnet",
            "claude-opus",
            "Claude-Sonnet-5-5",
            "claude/claude-sonnet-5-5",
            "claude3",
            "claude35-sonnet",
            "opus",
            "opus4",
            "sonnet45",
            "haiku-5.5",
            "fable",
            "anthropic/whatever",
        ] {
            assert_eq!(family(model), ModelFamily::Anthropic, "{model}");
        }
        for model in [
            "gpt-5",
            "gpt5",
            "gpt-5.1-codex",
            "codex",
            "codex/gpt-6.2-sol",
            "openai/o3",
            "o1",
            "o3-mini",
            "o4mini",
            "chatgpt-4o",
        ] {
            assert_eq!(family(model), ModelFamily::OpenAi, "{model}");
        }
        for model in [
            "gemini-pro",
            "gemini2",
            "gemini-flash",
            "antigravity/gemini-4-hydrogen",
            "gemma-3",
            "google/anything",
            "palm-2",
            "bard",
        ] {
            assert_eq!(family(model), ModelFamily::Google, "{model}");
        }
    }

    #[test]
    fn classifier_falls_back_to_the_first_token() {
        assert_eq!(family("Mistral-Large"), other("mistral"));
        assert_eq!(family("deepseek/v3"), other("deepseek"));
        // Not o-series: `o2`, `o10`, `o3000`; `palmyra` is not `palm`.
        for model in ["o2", "o10", "o3000", "palmyra"] {
            assert_eq!(family(model), other(model), "{model}");
        }
        assert_eq!(family(""), other(""));
    }

    #[test]
    fn same_family_is_value_equality() {
        assert_eq!(family("claude-sonnet"), family("claude-opus"));
        assert_eq!(family("gpt-5"), family("codex"));
        assert_eq!(family("gemini-pro"), family("gemini-flash"));
        assert_eq!(family("mistral-a"), family("mistral-b"));
        assert_ne!(family("claude-sonnet"), family("gpt-5"));
        assert_ne!(family("mistral-a"), family("deepseek-a"));
    }

    #[test]
    fn strict_classification_rejects_empty_and_conflicting_identifiers() {
        assert_eq!(classify_model("codex/gpt-6.2-sol"), Ok(ModelFamily::OpenAi));
        assert_eq!(classify_model("claude-opus"), Ok(ModelFamily::Anthropic));
        assert_eq!(classify_model("mistral-large"), Ok(other("mistral")));
        for bad in [
            "",
            "  /- ",
            "openai/claude-opus",
            "google/gpt-5",
            "gemini-sonnet",
        ] {
            assert!(classify_model(bad).is_err(), "{bad:?}");
        }
        // The lenient classifier still answers for a conflict: first recognized token wins.
        assert_eq!(family("openai/claude-opus"), ModelFamily::OpenAi);
    }

    #[test]
    fn receipt_field_rules_are_shared_by_record_and_load() {
        assert!(check_receipt_fields("claude-opus", "gpt-5", 1).is_ok());
        assert!(check_receipt_fields("", "gpt-5", 1).is_err());
        assert!(check_receipt_fields("claude-opus", "", 1).is_err());
        assert!(check_receipt_fields("claude-opus", "gpt-5", 0).is_err());
        assert!(check_receipt_fields("openai/claude-opus", "gpt-5", 1).is_err());
        assert!(check_receipt_fields("claude-opus", "google/gpt-5", 1).is_err());
    }

    #[test]
    fn family_serializes_as_a_string() {
        for family in [
            ModelFamily::Anthropic,
            ModelFamily::OpenAi,
            ModelFamily::Google,
            ModelFamily::Other("mistral".to_string()),
        ] {
            let json = serde_json::to_string(&family);
            assert!(json.is_ok());
            let json = json.unwrap_or_default();
            assert_eq!(
                serde_json::from_str::<ModelFamily>(&json).ok(),
                Some(family.clone())
            );
        }
        assert_eq!(
            serde_json::to_string(&ModelFamily::Other("x".to_string())).ok(),
            Some("\"other:x\"".to_string())
        );
    }

    #[test]
    fn glob_single_star_stays_inside_a_segment() {
        assert!(glob::is_match("*.rs", "main.rs"));
        assert!(!glob::is_match("*.rs", "src/main.rs"));
        assert!(glob::is_match("src/*.rs", "src/main.rs"));
        assert!(!glob::is_match("src/*.rs", "src/a/main.rs"));
        assert!(glob::is_match("a*b*c", "aXXbYYc"));
        assert!(glob::is_match("a*b*c", "abc"));
        assert!(!glob::is_match("a*b*c", "aXXbYY"));
        assert!(glob::is_match("*", "anything"));
        assert!(!glob::is_match("*", "a/b"));
        assert!(glob::is_match("a*", "a"));
    }

    #[test]
    fn glob_question_mark_is_one_char() {
        assert!(glob::is_match("a?c", "abc"));
        assert!(!glob::is_match("a?c", "ac"));
        assert!(!glob::is_match("a?c", "abbc"));
        assert!(!glob::is_match("a?c", "a/c"));
        assert!(glob::is_match("?", "é"));
    }

    #[test]
    fn glob_double_star_at_end() {
        assert!(glob::is_match("crates/core/**", "crates/core/src/lib.rs"));
        assert!(glob::is_match("crates/core/**", "crates/core/Cargo.toml"));
        assert!(!glob::is_match("crates/core/**", "crates/cli/src/main.rs"));
        assert!(!glob::is_match("crates/core/**", "crates/corex/a"));
    }

    #[test]
    fn glob_double_star_at_start_and_middle() {
        assert!(glob::is_match("**/*.rs", "main.rs"));
        assert!(glob::is_match("**/*.rs", "a/b/c.rs"));
        assert!(!glob::is_match("**/*.rs", "a/b/c.toml"));
        assert!(glob::is_match("a/**/z", "a/z"));
        assert!(glob::is_match("a/**/z", "a/b/c/z"));
        assert!(!glob::is_match("a/**/z", "a/b/c/y"));
        assert!(glob::is_match("**/tests/**", "crates/core/tests/x.rs"));
        assert!(glob::is_match("**", "any/path/at/all"));
    }

    #[test]
    fn glob_double_star_inside_a_segment_acts_like_a_single_star() {
        assert!(glob::is_match("a**b", "aXb"));
        assert!(!glob::is_match("a**b", "a/b"));
    }

    #[test]
    fn glob_literal_paths_match_exactly() {
        assert!(glob::is_match("Cargo.toml", "Cargo.toml"));
        assert!(!glob::is_match("Cargo.toml", "crates/Cargo.toml"));
        assert!(!glob::is_match("docs", "docs/a.md"));
    }

    #[test]
    fn glob_backtracking_and_trailing_stars_stay_exact_and_linear() {
        assert!(glob::is_match("a*ab", "aaaab"));
        assert!(glob::is_match("a*ab", "aab"));
        assert!(!glob::is_match("a*ab", "aaac"));
        assert!(glob::is_match("*ab", "abab"));
        assert!(glob::is_match("a**", "a"));
        assert!(!glob::is_match(
            "a*a*a*a*a*b",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ));
        assert!(!glob::is_match("**/**/**/**/**/z", "a/b/c/d/e/f/g/y"));
    }

    #[test]
    fn review_status_as_str_and_is_satisfied_cover_all_variants() {
        for (status, expected_str, satisfied) in [
            (ReviewStatus::NotRequired, "not_required", true),
            (ReviewStatus::Required, "required", false),
            (ReviewStatus::Stale, "stale", false),
            (
                ReviewStatus::SameFamilyViolation,
                "same_family_violation",
                false,
            ),
            (ReviewStatus::UnknownFamily, "unknown_family", false),
            (ReviewStatus::Blocked, "blocked", false),
            (ReviewStatus::Approved, "approved", true),
        ] {
            assert_eq!(status.as_str(), expected_str);
            assert_eq!(status.is_satisfied(), satisfied, "{expected_str}");
        }
    }

    #[test]
    fn validate_work_item_file_name_rejects_empty_dots_and_separators() {
        for ok in ["CORE-1", "a.b", "item_2"] {
            assert!(validate_work_item_file_name(ok).is_ok(), "{ok:?}");
        }
        for bad in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(
                matches!(
                    validate_work_item_file_name(bad),
                    Err(Error::InvalidReviewInput { .. })
                ),
                "{bad:?} must be rejected"
            );
        }
    }

    fn receipt(impl_model: &str, reviewer: &str, verdict: ReviewVerdict) -> ReviewReceipt {
        ReviewReceipt {
            work_item: "X".to_string(),
            impl_model: impl_model.to_string(),
            reviewer_model: reviewer.to_string(),
            impl_family: model_family(impl_model),
            reviewer_family: model_family(reviewer),
            verdict,
            rounds: 1,
            summary: String::new(),
            base: "main".to_string(),
            fingerprint: "fp".to_string(),
            recorded_at_unix: 0,
        }
    }

    fn matched() -> Vec<String> {
        vec!["a.rs".to_string()]
    }

    fn config(cross_family: bool) -> ReviewConfig {
        ReviewConfig {
            cross_family,
            required_on: Vec::new(),
        }
    }

    fn status(cross_family: bool, receipt: Option<&ReviewReceipt>) -> ReviewStatus {
        status_of(&config(cross_family), &matched(), receipt, "main", "fp")
    }

    #[test]
    fn a_base_is_identified_by_the_exact_local_branch_it_names() {
        let heads = vec!["refs/heads/main".to_string(), "refs/heads/Dev".to_string()];
        let canon = |base: &str| canonical_base_in(&heads, base).unwrap_or_default();
        assert_eq!(canon("main"), "refs/heads/main");
        assert_eq!(canon("refs/heads/main"), "refs/heads/main");
        // Case-sensitive, never a prefix or a revision expression.
        assert_eq!(canon("dev"), "dev");
        assert_eq!(canon("Dev"), "refs/heads/Dev");
        assert_eq!(canon("main~1"), "main~1");
        assert_eq!(canon("origin/main"), "origin/main");
    }

    #[test]
    fn canonicalization_is_idempotent_and_never_selects_a_branch_named_like_a_full_ref() {
        // `git branch refs/heads/main` is legal: the ref `refs/heads/refs/heads/main`.
        let both = vec![
            "refs/heads/main".to_string(),
            "refs/heads/refs/heads/main".to_string(),
        ];
        let canon = |heads: &[String], base: &str| canonical_base_in(heads, base);
        assert_eq!(
            canon(&both, "refs/heads/main").ok().as_deref(),
            Some("refs/heads/main")
        );
        assert_eq!(
            canon(&both, "main").ok().as_deref(),
            Some("refs/heads/main")
        );
        // Only the oddly named branch exists: `refs/heads/main` is its short name, ambiguous.
        let odd = vec!["refs/heads/refs/heads/main".to_string()];
        assert!(matches!(
            canon(&odd, "refs/heads/main"),
            Err(Error::InvalidReviewInput { .. })
        ));
        // Running the result through again changes nothing.
        let once = canon(&both, "main").unwrap_or_default();
        assert_eq!(canon(&both, &once).ok(), Some(once));
    }

    #[test]
    fn status_precedence() {
        let good = receipt("claude-opus", "gpt-5", ReviewVerdict::Accept);
        assert_eq!(
            status_of(&config(true), &[], Some(&good), "main", "fp"),
            ReviewStatus::NotRequired
        );
        assert_eq!(status(true, None), ReviewStatus::Required);
        assert_eq!(
            status_of(&config(true), &matched(), Some(&good), "main", "other"),
            ReviewStatus::Stale
        );
        assert_eq!(
            status_of(&config(true), &matched(), Some(&good), "develop", "fp"),
            ReviewStatus::Stale
        );
        assert_eq!(status(true, Some(&good)), ReviewStatus::Approved);
        for verdict in [ReviewVerdict::FixBeforeMerge, ReviewVerdict::Block] {
            let r = receipt("claude-opus", "gpt-5", verdict);
            assert_eq!(status(true, Some(&r)), ReviewStatus::Blocked);
        }
    }

    #[test]
    fn same_family_and_unknown_family_matrix() {
        // The fiche's same-family pairs, plus identical unknown families.
        for (a, b) in [
            ("claude-sonnet", "claude-opus"),
            ("gpt-5", "codex"),
            ("gemini-pro", "gemini-flash"),
            ("mistral-large", "mistral-small"),
        ] {
            let r = receipt(a, b, ReviewVerdict::Accept);
            assert_eq!(status(true, Some(&r)), ReviewStatus::SameFamilyViolation);
            assert_eq!(status(false, Some(&r)), ReviewStatus::Approved);
        }
        // Different but unidentifiable families cannot satisfy cross-family review.
        for (a, b) in [
            ("mistral-large", "gpt-5"),
            ("claude-opus", "deepseek-v3"),
            ("mistral-large", "deepseek-v3"),
        ] {
            let r = receipt(a, b, ReviewVerdict::Accept);
            assert_eq!(
                status(true, Some(&r)),
                ReviewStatus::UnknownFamily,
                "{a} {b}"
            );
            assert_eq!(status(false, Some(&r)), ReviewStatus::Approved);
        }
        for (a, b) in [
            ("claude-sonnet", "gpt-5"),
            ("gpt-5", "gemini-pro"),
            ("gemini-pro", "claude-opus"),
        ] {
            let r = receipt(a, b, ReviewVerdict::Accept);
            assert_eq!(status(true, Some(&r)), ReviewStatus::Approved, "{a} {b}");
        }
    }

    #[test]
    fn family_violations_outrank_blocking_verdicts() {
        let same = receipt("claude-opus", "claude-sonnet", ReviewVerdict::Block);
        assert_eq!(status(true, Some(&same)), ReviewStatus::SameFamilyViolation);
        let unknown = receipt("claude-opus", "mistral", ReviewVerdict::Block);
        assert_eq!(status(true, Some(&unknown)), ReviewStatus::UnknownFamily);
        assert!(!ReviewStatus::UnknownFamily.is_satisfied());
        assert_eq!(ReviewStatus::UnknownFamily.as_str(), "unknown_family");
        assert_eq!(
            serde_json::to_string(&ReviewStatus::UnknownFamily).ok(),
            Some("\"unknown_family\"".to_string())
        );
    }

    #[test]
    fn raw_diff_paths_are_parsed_in_order_and_non_utf8_is_rejected() {
        let meta = b":100644 100644 aaaa bbbb M";
        let mut raw = Vec::new();
        for path in [&b"a b.rs"[..], &b"dir/back\\slash"[..], &b"z.rs"[..]] {
            raw.extend_from_slice(meta);
            raw.push(0);
            raw.extend_from_slice(path);
            raw.push(0);
        }
        assert_eq!(
            raw_diff_paths(&raw).ok(),
            Some(vec![
                "a b.rs".to_string(),
                "dir/back\\slash".to_string(),
                "z.rs".to_string()
            ])
        );
        assert_eq!(raw_diff_paths(&[]).ok(), Some(Vec::new()));

        let mut bad = meta.to_vec();
        bad.push(0);
        bad.extend_from_slice(b"bad\xff.rs");
        bad.push(0);
        assert!(matches!(
            raw_diff_paths(&bad),
            Err(Error::InvalidReviewInput { .. })
        ));
        // Truncated or malformed listings are Git errors, never silently accepted.
        assert!(matches!(
            raw_diff_paths(b":100644 M\0"),
            Err(Error::Git { .. })
        ));
        assert!(matches!(
            raw_diff_paths(b"junk\0x\0"),
            Err(Error::Git { .. })
        ));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            loop {
                let seq = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("kalibr-review-unit-{}-{seq}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                    Err(err) => panic!("cannot create {}: {err}", path.display()),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    type Mutation = dyn Fn(&mut serde_json::Value);

    fn valid_receipt_json() -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "work_item": "X",
            "impl_model": "claude-opus",
            "reviewer_model": "gpt-5",
            "impl_family": "openai",
            "reviewer_family": "anthropic",
            "verdict": "accept",
            "rounds": 2,
            "summary": "s",
            "base": "main",
            "fingerprint": "fp",
            "recorded_at_unix": 7
        })
    }

    fn load(dir: &TempDir, text: &str) -> Result<Option<ReviewReceipt>> {
        let path = dir.0.join("X.json");
        assert!(fs::write(&path, text).is_ok());
        read_receipt(&path, "X")
    }

    #[test]
    fn receipt_loading_accepts_valid_files_and_refreshes_families() {
        let dir = TempDir::new();
        assert!(matches!(read_receipt(&dir.0.join("X.json"), "X"), Ok(None)));
        let loaded = load(&dir, &valid_receipt_json().to_string());
        let Ok(Some(receipt)) = loaded else {
            panic!("valid receipt rejected: {loaded:?}");
        };
        // Stored families are derived data and are recomputed from the models.
        assert_eq!(receipt.impl_family, ModelFamily::Anthropic);
        assert_eq!(receipt.reviewer_family, ModelFamily::OpenAi);
        assert_eq!(receipt.rounds, 2);
    }

    #[test]
    fn receipt_loading_rejects_invalid_files() {
        let dir = TempDir::new();
        let broken: [(&str, &Mutation); 8] = [
            ("empty implementer", &|v| v["impl_model"] = "".into()),
            ("empty reviewer", &|v| v["reviewer_model"] = " / ".into()),
            ("zero rounds", &|v| v["rounds"] = 0.into()),
            ("foreign work item", &|v| v["work_item"] = "OTHER".into()),
            ("future schema", &|v| v["schema_version"] = 2.into()),
            ("missing schema", &|v| {
                if let Some(map) = v.as_object_mut() {
                    map.remove("schema_version");
                }
            }),
            ("conflicting families", &|v| {
                v["reviewer_model"] = "openai/claude-opus".into();
            }),
            ("missing field", &|v| {
                if let Some(map) = v.as_object_mut() {
                    map.remove("fingerprint");
                }
            }),
        ];
        for (what, mutate) in broken {
            let mut value = valid_receipt_json();
            mutate(&mut value);
            assert!(
                matches!(
                    load(&dir, &value.to_string()),
                    Err(Error::InvalidReviewReceipt { .. })
                ),
                "{what}"
            );
        }
        assert!(matches!(
            load(&dir, "{not json"),
            Err(Error::InvalidReviewReceipt { .. })
        ));
        // A future schema may change the shape: report the version, not a missing field.
        let future = load(&dir, r#"{"schema_version": 2}"#);
        assert!(matches!(
            future,
            Err(Error::InvalidReviewReceipt { message, .. }) if message.contains("schema_version 2")
        ));
    }

    #[test]
    fn written_receipts_round_trip_without_temp_files() {
        let dir = TempDir::new();
        let path = dir.0.join("nested").join("X.json");
        let mut original = receipt("claude-opus", "gpt-5", ReviewVerdict::Accept);
        original.work_item = "X".to_string();
        assert!(write_receipt(&path, &original).is_ok());
        assert!(write_receipt(&path, &original).is_ok());
        assert_eq!(read_receipt(&path, "X").ok().flatten(), Some(original));
        let names: Vec<_> = fs::read_dir(dir.0.join("nested"))
            .map(|entries| entries.filter_map(|e| e.ok()).count())
            .into_iter()
            .collect();
        assert_eq!(names, vec![1]);
    }
}
