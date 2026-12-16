use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::config::FamilyTable;
use crate::error::{Error, Result};
use crate::review::ReviewError;
use crate::review::policy::{
    ModelFamily, ReviewIssue, ReviewVerdict, check_impl_attribution, check_thinking_level,
    classify_model, model_family,
};

/// Version written inside every stored receipt file.
pub const RECEIPT_SCHEMA_VERSION: u32 = 1;

/// What a caller supplies to [`crate::review::record_review`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewInput {
    pub impl_model: String,
    pub impl_thinking: Option<String>,
    pub reviewer_model: String,
    pub reviewer_thinking: Option<String>,
    pub verdict: ReviewVerdict,
    pub rounds: u32,
    pub summary: String,
    pub issues: Vec<ReviewIssue>,
}

/// A previous review round archived when a newer receipt is recorded for the same work item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRound {
    pub impl_model: String,
    #[serde(default)]
    pub impl_thinking: Option<String>,
    pub reviewer_model: String,
    #[serde(default)]
    pub reviewer_thinking: Option<String>,
    pub verdict: ReviewVerdict,
    #[serde(default)]
    pub issues: Vec<ReviewIssue>,
    pub rounds: u32,
    #[serde(default)]
    pub summary: String,
    pub fingerprint: String,
    pub recorded_at_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewReceipt {
    pub work_item: String,
    pub impl_model: String,
    #[serde(default)]
    pub impl_thinking: Option<String>,
    pub reviewer_model: String,
    #[serde(default)]
    pub reviewer_thinking: Option<String>,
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
    /// Reviewer-assigned issue categories for this round (empty when verdict is `accept`).
    #[serde(default)]
    pub issues: Vec<ReviewIssue>,
    /// Previous review rounds archived in chronological order (oldest first).
    #[serde(default)]
    pub history: Vec<ReviewRound>,
}

impl ReviewReceipt {
    /// Archive this receipt at the end of its existing `history` when a new round is recorded.
    pub(super) fn into_history(mut self) -> Vec<ReviewRound> {
        let mut history = std::mem::take(&mut self.history);
        history.push(ReviewRound {
            impl_model: self.impl_model,
            impl_thinking: self.impl_thinking,
            reviewer_model: self.reviewer_model,
            reviewer_thinking: self.reviewer_thinking,
            verdict: self.verdict,
            issues: self.issues,
            rounds: self.rounds,
            summary: self.summary,
            fingerprint: self.fingerprint,
            recorded_at_unix: self.recorded_at_unix,
        });
        history
    }

    /// Sorted, deduplicated issue categories recorded in earlier review rounds (`history`).
    pub fn history_issues(&self) -> Vec<ReviewIssue> {
        normalize_issues(
            self.history
                .iter()
                .flat_map(|round| round.issues.iter().copied())
                .collect(),
        )
    }
}

pub(super) fn normalize_issues(mut issues: Vec<ReviewIssue>) -> Vec<ReviewIssue> {
    issues.sort_by_key(|issue| issue.as_str());
    issues.dedup();
    issues
}

/// On-disk receipt: the receipt plus a schema version.
#[derive(Serialize, Deserialize)]
struct StoredReceipt {
    schema_version: u32,
    #[serde(flatten)]
    receipt: ReviewReceipt,
}

/// The fields of one review round that [`check_receipt_fields`] judges.
pub(super) struct ReceiptFields<'a> {
    pub impl_model: &'a str,
    pub impl_thinking: Option<&'a str>,
    pub reviewer_model: &'a str,
    pub reviewer_thinking: Option<&'a str>,
    pub rounds: u32,
    pub verdict: ReviewVerdict,
    pub issues: &'a [ReviewIssue],
}

/// Field rules shared by recording and loading: models that classify against `families`
/// without conflict or control characters, valid optional thinking levels, at least one round,
/// and no issues on an `accept` verdict.
pub(super) fn check_receipt_fields(
    families: &FamilyTable,
    fields: &ReceiptFields<'_>,
) -> std::result::Result<(), String> {
    check_impl_attribution(families, fields.impl_model, fields.impl_thinking)?;
    classify_model(families, fields.reviewer_model).map_err(|e| format!("reviewer: {e}"))?;
    check_thinking_level("reviewer", fields.reviewer_thinking)?;
    if fields.rounds == 0 {
        return Err("rounds must be at least 1".to_string());
    }
    if fields.verdict == ReviewVerdict::Accept && !fields.issues.is_empty() {
        return Err("issues cannot be recorded with verdict `accept`".to_string());
    }
    Ok(())
}

pub(super) fn validate_work_item_file_name(id: &str) -> Result<()> {
    if let Some(message) = crate::git::work_item_id_problem(id) {
        return Err(ReviewError::InvalidInput { message }.into());
    }
    Ok(())
}

/// Load the receipt at `path`. Its families are recomputed against `families`, the table
/// active now, so a table change applies to receipts recorded earlier.
///
/// Loading checks the structure only (format, field rules, identifiers that are non-empty
/// and free of control characters). Whether an identifier names two families *now* is a
/// policy question for [`crate::review::ReviewStatus`]: a table edit must not make a stored
/// receipt, or one of its history rounds, unreadable, or a corrected review could never
/// replace it.
pub(super) fn read_receipt(
    path: &Path,
    work_item_id: &str,
    families: &FamilyTable,
) -> Result<Option<ReviewReceipt>> {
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
    let invalid = |message: String| {
        Error::from(ReviewError::InvalidReceipt {
            path: path.to_path_buf(),
            message,
        })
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
    let structural = FamilyTable::new();
    check_receipt_fields(
        &structural,
        &ReceiptFields {
            impl_model: &receipt.impl_model,
            impl_thinking: receipt.impl_thinking.as_deref(),
            reviewer_model: &receipt.reviewer_model,
            reviewer_thinking: receipt.reviewer_thinking.as_deref(),
            rounds: receipt.rounds,
            verdict: receipt.verdict,
            issues: &receipt.issues,
        },
    )
    .map_err(invalid)?;
    for (idx, round) in receipt.history.iter().enumerate() {
        check_receipt_fields(
            &structural,
            &ReceiptFields {
                impl_model: &round.impl_model,
                impl_thinking: round.impl_thinking.as_deref(),
                reviewer_model: &round.reviewer_model,
                reviewer_thinking: round.reviewer_thinking.as_deref(),
                rounds: round.rounds,
                verdict: round.verdict,
                issues: &round.issues,
            },
        )
        .map_err(|msg| invalid(format!("history[{idx}]: {msg}")))?;
    }
    // Families are derived data: always reflect the table active now.
    receipt.impl_family = model_family(families, &receipt.impl_model);
    receipt.reviewer_family = model_family(families, &receipt.reviewer_model);
    Ok(Some(receipt))
}

fn write_error(path: &Path, source: std::io::Error) -> Error {
    Error::WriteFile {
        path: path.to_path_buf(),
        source,
    }
}

/// Create (if needed) and return the directory holding `receipt_path`.
fn receipt_dir(receipt_path: &Path) -> Result<&Path> {
    let Some(dir) = receipt_path.parent() else {
        return Err(write_error(
            receipt_path,
            std::io::Error::other("receipt path has no parent directory"),
        ));
    };
    fs::create_dir_all(dir).map_err(|source| write_error(dir, source))?;
    Ok(dir)
}

/// Exclusive sibling lock file `<ID>.json.lock` guarding a `record_review` read-modify-write
/// cycle. Created with `create_new(true)` (`O_CREAT | O_EXCL`) and removed on drop.
pub(super) struct ReceiptLock {
    path: PathBuf,
}

impl ReceiptLock {
    pub(super) fn acquire(receipt_path: &Path, work_item_id: &str) -> Result<Self> {
        receipt_dir(receipt_path)?;
        let mut lock_path = receipt_path.as_os_str().to_os_string();
        lock_path.push(".lock");
        let lock_path = PathBuf::from(lock_path);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(_) => Ok(Self { path: lock_path }),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => Err(ReviewError::ReceiptLocked {
                work_item: work_item_id.to_string(),
                path: lock_path,
            }
            .into()),
            Err(source) => Err(write_error(&lock_path, source)),
        }
    }
}

impl Drop for ReceiptLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Write the receipt through a temp file in the same directory, then rename it into place.
pub(super) fn write_receipt(path: &Path, receipt: &ReviewReceipt) -> Result<()> {
    use std::io::Write;

    let dir = receipt_dir(path)?;
    let stored = StoredReceipt {
        schema_version: RECEIPT_SCHEMA_VERSION,
        receipt: receipt.clone(),
    };
    let mut body = serde_json::to_vec_pretty(&stored)
        .map_err(|e| write_error(path, std::io::Error::other(e)))?;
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
        return Err(write_error(path, source));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
