use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::review::ReviewError;
use crate::review::policy::{
    ModelFamily, ReviewIssue, ReviewVerdict, check_thinking_level, classify_model, model_family,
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

/// Field rules shared by recording and loading: classifiable, non-conflicting models without
/// control characters, valid optional thinking levels, at least one round, and no issues on an
/// `accept` verdict.
pub(super) fn check_receipt_fields(
    impl_model: &str,
    impl_thinking: Option<&str>,
    reviewer_model: &str,
    reviewer_thinking: Option<&str>,
    rounds: u32,
    verdict: ReviewVerdict,
    issues: &[ReviewIssue],
) -> std::result::Result<(), String> {
    classify_model(impl_model).map_err(|e| format!("implementer: {e}"))?;
    check_thinking_level("implementer", impl_thinking)?;
    classify_model(reviewer_model).map_err(|e| format!("reviewer: {e}"))?;
    check_thinking_level("reviewer", reviewer_thinking)?;
    if rounds == 0 {
        return Err("rounds must be at least 1".to_string());
    }
    if verdict == ReviewVerdict::Accept && !issues.is_empty() {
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

pub(super) fn read_receipt(path: &Path, work_item_id: &str) -> Result<Option<ReviewReceipt>> {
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
    check_receipt_fields(
        &receipt.impl_model,
        receipt.impl_thinking.as_deref(),
        &receipt.reviewer_model,
        receipt.reviewer_thinking.as_deref(),
        receipt.rounds,
        receipt.verdict,
        &receipt.issues,
    )
    .map_err(invalid)?;
    for (idx, round) in receipt.history.iter().enumerate() {
        check_receipt_fields(
            &round.impl_model,
            round.impl_thinking.as_deref(),
            &round.reviewer_model,
            round.reviewer_thinking.as_deref(),
            round.rounds,
            round.verdict,
            &round.issues,
        )
        .map_err(|msg| invalid(format!("history[{idx}]: {msg}")))?;
    }
    // Families are derived data: always reflect the current classifier.
    receipt.impl_family = model_family(&receipt.impl_model);
    receipt.reviewer_family = model_family(&receipt.reviewer_model);
    Ok(Some(receipt))
}

/// Sibling lock path for `receipt_path`: `<ID>.json.lock`.
pub(super) fn receipt_lock_path(receipt_path: &Path) -> PathBuf {
    let mut os = receipt_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// Exclusive sibling lock file guarding a `record_review` read-modify-write cycle.
/// Created with `create_new(true)` (`O_CREAT | O_EXCL`) and removed on drop.
pub(super) struct ReceiptLock {
    path: PathBuf,
}

impl ReceiptLock {
    pub(super) fn acquire(receipt_path: &Path, work_item_id: &str) -> Result<Self> {
        let write_err = |path: &Path, source: std::io::Error| Error::WriteFile {
            path: path.to_path_buf(),
            source,
        };
        let Some(dir) = receipt_path.parent() else {
            return Err(write_err(
                receipt_path,
                std::io::Error::other("receipt path has no parent directory"),
            ));
        };
        fs::create_dir_all(dir).map_err(|source| write_err(dir, source))?;
        let lock_path = receipt_lock_path(receipt_path);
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
            Err(source) => Err(write_err(&lock_path, source)),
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn receipt_field_rules_are_shared_by_record_and_load() {
        assert!(
            check_receipt_fields(
                "claude-opus",
                Some("high"),
                "gpt-5",
                Some("medium"),
                1,
                ReviewVerdict::Accept,
                &[]
            )
            .is_ok()
        );
        assert!(
            check_receipt_fields(
                "claude-opus",
                None,
                "gpt-5",
                None,
                1,
                ReviewVerdict::FixBeforeMerge,
                &[ReviewIssue::Tests]
            )
            .is_ok()
        );
        assert!(
            check_receipt_fields(
                "claude-opus",
                None,
                "gpt-5",
                None,
                1,
                ReviewVerdict::Block,
                &[ReviewIssue::Bug, ReviewIssue::SpecDrift]
            )
            .is_ok()
        );
        assert!(
            check_receipt_fields(
                "claude-opus",
                None,
                "gpt-5",
                None,
                1,
                ReviewVerdict::Accept,
                &[ReviewIssue::Bug]
            )
            .is_err_and(|m| m.contains("accept"))
        );
        assert!(
            check_receipt_fields("", None, "gpt-5", None, 1, ReviewVerdict::Accept, &[]).is_err()
        );
        assert!(
            check_receipt_fields("claude-opus", None, "", None, 1, ReviewVerdict::Accept, &[])
                .is_err()
        );
        assert!(
            check_receipt_fields(
                "claude-opus\nX: 1",
                None,
                "gpt-5",
                None,
                1,
                ReviewVerdict::Accept,
                &[]
            )
            .is_err_and(|m| m.contains("control"))
        );
        assert!(
            check_receipt_fields(
                "claude-opus",
                Some("HIGH"),
                "gpt-5",
                None,
                1,
                ReviewVerdict::Accept,
                &[]
            )
            .is_err()
        );
        assert!(
            check_receipt_fields(
                "claude-opus",
                None,
                "gpt-5",
                Some("low\n"),
                1,
                ReviewVerdict::Accept,
                &[]
            )
            .is_err_and(|m| m.contains("control"))
        );
        assert!(
            check_receipt_fields(
                "claude-opus",
                None,
                "gpt-5",
                None,
                0,
                ReviewVerdict::Accept,
                &[]
            )
            .is_err()
        );
        assert!(
            check_receipt_fields(
                "openai/claude-opus",
                None,
                "gpt-5",
                None,
                1,
                ReviewVerdict::Accept,
                &[]
            )
            .is_err()
        );
        assert!(
            check_receipt_fields(
                "claude-opus",
                None,
                "google/gpt-5",
                None,
                1,
                ReviewVerdict::Accept,
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn review_issue_serde_and_history_aggregation_are_canonical() {
        for (issue, name) in [
            (ReviewIssue::Bug, "bug"),
            (ReviewIssue::Tests, "tests"),
            (ReviewIssue::Scope, "scope"),
            (ReviewIssue::Complexity, "complexity"),
            (ReviewIssue::SpecDrift, "spec_drift"),
        ] {
            assert_eq!(issue.as_str(), name);
            let encoded = serde_json::to_string(&issue);
            assert_eq!(
                encoded.ok().as_deref(),
                Some(format!("\"{name}\"").as_str())
            );
            assert_eq!(
                serde_json::from_str::<ReviewIssue>(&format!("\"{name}\"")).ok(),
                Some(issue)
            );
        }
        assert!(serde_json::from_str::<ReviewIssue>("\"unknown\"").is_err());

        let r1 = ReviewReceipt {
            work_item: "X".to_string(),
            impl_model: "claude-opus".to_string(),
            impl_thinking: Some("high".to_string()),
            reviewer_model: "gpt-5".to_string(),
            reviewer_thinking: Some("medium".to_string()),
            impl_family: ModelFamily::Anthropic,
            reviewer_family: ModelFamily::OpenAi,
            verdict: ReviewVerdict::FixBeforeMerge,
            rounds: 1,
            summary: "missing tests".to_string(),
            base: "refs/heads/main".to_string(),
            fingerprint: "fp1".to_string(),
            recorded_at_unix: 10,
            issues: normalize_issues(vec![
                ReviewIssue::Tests,
                ReviewIssue::Bug,
                ReviewIssue::Tests,
            ]),
            history: Vec::new(),
        };
        assert_eq!(r1.issues, vec![ReviewIssue::Bug, ReviewIssue::Tests]);
        assert!(r1.history_issues().is_empty());

        let r2 = ReviewReceipt {
            verdict: ReviewVerdict::FixBeforeMerge,
            rounds: 2,
            summary: "overbuilt".to_string(),
            fingerprint: "fp2".to_string(),
            recorded_at_unix: 20,
            issues: vec![ReviewIssue::SpecDrift, ReviewIssue::Tests],
            history: r1.into_history(),
            ..ReviewReceipt {
                work_item: "X".to_string(),
                impl_model: "claude-opus".to_string(),
                impl_thinking: Some("xhigh".to_string()),
                reviewer_model: "gpt-5".to_string(),
                reviewer_thinking: None,
                impl_family: ModelFamily::Anthropic,
                reviewer_family: ModelFamily::OpenAi,
                verdict: ReviewVerdict::Accept,
                rounds: 1,
                summary: String::new(),
                base: "refs/heads/main".to_string(),
                fingerprint: String::new(),
                recorded_at_unix: 0,
                issues: Vec::new(),
                history: Vec::new(),
            }
        };
        let r3 = ReviewReceipt {
            verdict: ReviewVerdict::Accept,
            rounds: 3,
            summary: "ok".to_string(),
            fingerprint: "fp3".to_string(),
            recorded_at_unix: 30,
            issues: Vec::new(),
            history: r2.into_history(),
            ..ReviewReceipt {
                work_item: "X".to_string(),
                impl_model: "claude-opus".to_string(),
                impl_thinking: Some("high".to_string()),
                reviewer_model: "gpt-5".to_string(),
                reviewer_thinking: Some("low".to_string()),
                impl_family: ModelFamily::Anthropic,
                reviewer_family: ModelFamily::OpenAi,
                verdict: ReviewVerdict::Accept,
                rounds: 1,
                summary: String::new(),
                base: "refs/heads/main".to_string(),
                fingerprint: String::new(),
                recorded_at_unix: 0,
                issues: Vec::new(),
                history: Vec::new(),
            }
        };
        assert_eq!(r3.history.len(), 2);
        assert_eq!(r3.history[0].fingerprint, "fp1");
        assert_eq!(r3.history[0].impl_thinking.as_deref(), Some("high"));
        assert_eq!(r3.history[0].reviewer_thinking.as_deref(), Some("medium"));
        assert_eq!(r3.history[1].fingerprint, "fp2");
        assert_eq!(r3.history[1].impl_thinking.as_deref(), Some("xhigh"));
        assert_eq!(r3.history[1].reviewer_thinking, None);
        assert_eq!(
            r3.history_issues(),
            vec![ReviewIssue::Bug, ReviewIssue::SpecDrift, ReviewIssue::Tests]
        );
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
                    Err(Error::Review(ReviewError::InvalidInput { .. }))
                ),
                "{bad:?} must be rejected"
            );
        }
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
        // Receipts written before history/issues existed default both to empty.
        assert_eq!(receipt.impl_family, ModelFamily::Anthropic);
        assert_eq!(receipt.reviewer_family, ModelFamily::OpenAi);
        assert_eq!(receipt.impl_thinking, None);
        assert_eq!(receipt.reviewer_thinking, None);
        assert_eq!(receipt.rounds, 2);
        assert!(receipt.issues.is_empty());
        assert!(receipt.history.is_empty());
    }

    #[test]
    fn receipt_loading_rejects_invalid_files() {
        let dir = TempDir::new();
        let broken: [(&str, &Mutation); 16] = [
            ("empty implementer", &|v| v["impl_model"] = "".into()),
            ("empty reviewer", &|v| v["reviewer_model"] = " / ".into()),
            ("control char in impl_model", &|v| {
                v["impl_model"] = "claude-opus\nImpl-Model: evil".into();
            }),
            ("control char in reviewer_model", &|v| {
                v["reviewer_model"] = "gpt-5\r".into();
            }),
            ("malformed impl_thinking", &|v| {
                v["impl_thinking"] = "High".into();
            }),
            ("control char in reviewer_thinking", &|v| {
                v["reviewer_thinking"] = "low\n".into();
            }),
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
            ("issues on accept", &|v| {
                v["issues"] = serde_json::json!(["bug"]);
            }),
            ("unknown issue category", &|v| {
                v["verdict"] = "fix_before_merge".into();
                v["issues"] = serde_json::json!(["style"]);
            }),
            ("invalid history entry (issues on accept)", &|v| {
                v["history"] = serde_json::json!([{
                    "impl_model": "claude-opus",
                    "reviewer_model": "gpt-5",
                    "verdict": "accept",
                    "issues": ["tests"],
                    "rounds": 1,
                    "summary": "",
                    "fingerprint": "fp0",
                    "recorded_at_unix": 1
                }]);
            }),
            ("invalid history entry (malformed thinking)", &|v| {
                v["history"] = serde_json::json!([{
                    "impl_model": "claude-opus",
                    "impl_thinking": "BAD",
                    "reviewer_model": "gpt-5",
                    "verdict": "fix_before_merge",
                    "issues": ["tests"],
                    "rounds": 1,
                    "summary": "",
                    "fingerprint": "fp0",
                    "recorded_at_unix": 1
                }]);
            }),
        ];
        for (what, mutate) in broken {
            let mut value = valid_receipt_json();
            mutate(&mut value);
            assert!(
                matches!(
                    load(&dir, &value.to_string()),
                    Err(Error::Review(ReviewError::InvalidReceipt { .. }))
                ),
                "{what}"
            );
        }
        assert!(matches!(
            load(&dir, "{not json"),
            Err(Error::Review(ReviewError::InvalidReceipt { .. }))
        ));
        // A future schema may change the shape: report the version, not a missing field.
        let future = load(&dir, r#"{"schema_version": 2}"#);
        assert!(matches!(
            future,
            Err(Error::Review(ReviewError::InvalidReceipt { message, .. })) if message.contains("schema_version 2")
        ));
    }

    #[test]
    fn written_receipts_round_trip_without_temp_files() {
        let dir = TempDir::new();
        let path = dir.0.join("nested").join("X.json");
        let original = ReviewReceipt {
            work_item: "X".to_string(),
            impl_model: "claude-opus".to_string(),
            impl_thinking: Some("high".to_string()),
            reviewer_model: "gpt-5".to_string(),
            reviewer_thinking: Some("medium".to_string()),
            impl_family: model_family("claude-opus"),
            reviewer_family: model_family("gpt-5"),
            verdict: ReviewVerdict::Accept,
            rounds: 2,
            summary: String::new(),
            base: "main".to_string(),
            fingerprint: "fp".to_string(),
            recorded_at_unix: 0,
            issues: Vec::new(),
            history: vec![ReviewRound {
                impl_model: "claude-opus".to_string(),
                impl_thinking: Some("low".to_string()),
                reviewer_model: "gpt-5".to_string(),
                reviewer_thinking: None,
                verdict: ReviewVerdict::FixBeforeMerge,
                issues: vec![ReviewIssue::Tests],
                rounds: 1,
                summary: "add tests".to_string(),
                fingerprint: "fp0".to_string(),
                recorded_at_unix: 1,
            }],
        };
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
