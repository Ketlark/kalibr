use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::review::ReviewError;
use crate::review::policy::{ModelFamily, ReviewVerdict, classify_model, model_family};

/// Version written inside every stored receipt file.
pub const RECEIPT_SCHEMA_VERSION: u32 = 1;

/// What a caller supplies to [`crate::review::record_review`].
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

/// On-disk receipt: the receipt plus a schema version.
#[derive(Serialize, Deserialize)]
struct StoredReceipt {
    schema_version: u32,
    #[serde(flatten)]
    receipt: ReviewReceipt,
}

/// Field rules shared by recording and loading: classifiable, non-conflicting models and at
/// least one round.
pub(super) fn check_receipt_fields(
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

pub(super) fn validate_work_item_file_name(id: &str) -> Result<()> {
    if id.is_empty() || id == "." || id == ".." || id.contains(['/', '\\', '\0']) {
        return Err(ReviewError::InvalidInput {
            message: format!("work item id `{id}` cannot be used as a receipt file name"),
        }
        .into());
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
    check_receipt_fields(&receipt.impl_model, &receipt.reviewer_model, receipt.rounds)
        .map_err(invalid)?;
    // Families are derived data: always reflect the current classifier.
    receipt.impl_family = model_family(&receipt.impl_model);
    receipt.reviewer_family = model_family(&receipt.reviewer_model);
    Ok(Some(receipt))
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
        assert!(check_receipt_fields("claude-opus", "gpt-5", 1).is_ok());
        assert!(check_receipt_fields("", "gpt-5", 1).is_err());
        assert!(check_receipt_fields("claude-opus", "", 1).is_err());
        assert!(check_receipt_fields("claude-opus", "gpt-5", 0).is_err());
        assert!(check_receipt_fields("openai/claude-opus", "gpt-5", 1).is_err());
        assert!(check_receipt_fields("claude-opus", "google/gpt-5", 1).is_err());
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
            reviewer_model: "gpt-5".to_string(),
            impl_family: model_family("claude-opus"),
            reviewer_family: model_family("gpt-5"),
            verdict: ReviewVerdict::Accept,
            rounds: 1,
            summary: String::new(),
            base: "main".to_string(),
            fingerprint: "fp".to_string(),
            recorded_at_unix: 0,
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
