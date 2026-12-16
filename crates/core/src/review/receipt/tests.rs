use crate::git::ScratchDir;

use super::*;
use crate::config::starter_families;

/// The arguments of [`check_receipt_fields`], so each case states only what it changes.
#[derive(Debug, Clone, Copy)]
struct Fields<'a> {
    imp: &'a str,
    imp_t: Option<&'a str>,
    rev: &'a str,
    rev_t: Option<&'a str>,
    rounds: u32,
    verdict: ReviewVerdict,
    issues: &'a [ReviewIssue],
}

const VALID: Fields<'static> = Fields {
    imp: "claude-opus",
    imp_t: None,
    rev: "gpt-5",
    rev_t: None,
    rounds: 1,
    verdict: ReviewVerdict::Accept,
    issues: &[],
};

fn check(f: Fields<'_>) -> std::result::Result<(), String> {
    check_receipt_fields(
        &starter_families(),
        &ReceiptFields {
            impl_model: f.imp,
            impl_thinking: f.imp_t,
            reviewer_model: f.rev,
            reviewer_thinking: f.rev_t,
            rounds: f.rounds,
            verdict: f.verdict,
            issues: f.issues,
        },
    )
}

#[test]
fn receipt_field_rules_are_shared_by_record_and_load() {
    use ReviewIssue as I;
    use ReviewVerdict as V;
    for ok in [
        Fields {
            imp_t: Some("high"),
            rev_t: Some("medium"),
            ..VALID
        },
        Fields {
            verdict: V::FixBeforeMerge,
            issues: &[I::Tests],
            ..VALID
        },
        Fields {
            verdict: V::Block,
            issues: &[I::Bug, I::SpecDrift],
            ..VALID
        },
    ] {
        assert_eq!(check(ok), Ok(()), "{ok:?}");
    }
    // (case, needle the message must contain; "" = any error)
    for (bad, needle) in [
        (
            Fields {
                issues: &[I::Bug],
                ..VALID
            },
            "accept",
        ),
        (Fields { imp: "", ..VALID }, ""),
        (Fields { rev: "", ..VALID }, ""),
        (
            Fields {
                imp: "claude-opus\nX: 1",
                ..VALID
            },
            "control",
        ),
        (
            Fields {
                imp_t: Some("HIGH"),
                ..VALID
            },
            "",
        ),
        (
            Fields {
                rev_t: Some("low\n"),
                ..VALID
            },
            "control",
        ),
        (Fields { rounds: 0, ..VALID }, ""),
        (
            Fields {
                imp: "openai/claude-opus",
                ..VALID
            },
            "",
        ),
        (
            Fields {
                rev: "google/gpt-5",
                ..VALID
            },
            "",
        ),
    ] {
        assert!(check(bad).is_err_and(|m| m.contains(needle)), "{bad:?}");
    }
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

    /// A valid accepted receipt for `X`; each case overrides what it is about.
    fn receipt() -> ReviewReceipt {
        ReviewReceipt {
            work_item: "X".to_string(),
            impl_model: "claude-opus".to_string(),
            impl_thinking: None,
            reviewer_model: "gpt-5".to_string(),
            reviewer_thinking: None,
            impl_family: ModelFamily::declared("anthropic"),
            reviewer_family: ModelFamily::declared("openai"),
            verdict: ReviewVerdict::Accept,
            rounds: 1,
            summary: String::new(),
            base: "refs/heads/main".to_string(),
            fingerprint: "fp".to_string(),
            recorded_at_unix: 0,
            issues: Vec::new(),
            history: Vec::new(),
        }
    }

    let r1 = ReviewReceipt {
        impl_thinking: Some("high".to_string()),
        reviewer_thinking: Some("medium".to_string()),
        verdict: ReviewVerdict::FixBeforeMerge,
        summary: "missing tests".to_string(),
        fingerprint: "fp1".to_string(),
        recorded_at_unix: 10,
        issues: normalize_issues(vec![
            ReviewIssue::Tests,
            ReviewIssue::Bug,
            ReviewIssue::Tests,
        ]),
        ..receipt()
    };
    assert_eq!(r1.issues, vec![ReviewIssue::Bug, ReviewIssue::Tests]);
    assert!(r1.history_issues().is_empty());

    let r2 = ReviewReceipt {
        impl_thinking: Some("xhigh".to_string()),
        verdict: ReviewVerdict::FixBeforeMerge,
        rounds: 2,
        summary: "overbuilt".to_string(),
        fingerprint: "fp2".to_string(),
        recorded_at_unix: 20,
        issues: vec![ReviewIssue::SpecDrift, ReviewIssue::Tests],
        history: r1.into_history(),
        ..receipt()
    };
    let r3 = ReviewReceipt {
        impl_thinking: Some("high".to_string()),
        reviewer_thinking: Some("low".to_string()),
        rounds: 3,
        summary: "ok".to_string(),
        fingerprint: "fp3".to_string(),
        recorded_at_unix: 30,
        history: r2.into_history(),
        ..receipt()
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

fn load(dir: &ScratchDir, text: &str) -> Result<Option<ReviewReceipt>> {
    let path = dir.path().join("X.json");
    assert!(fs::write(&path, text).is_ok());
    read_receipt(&path, "X", &starter_families())
}

#[test]
fn receipt_loading_accepts_valid_files_and_refreshes_families() {
    let Ok(dir) = ScratchDir::create() else {
        panic!("cannot create a scratch directory");
    };
    assert!(matches!(
        read_receipt(&dir.path().join("X.json"), "X", &starter_families()),
        Ok(None)
    ));
    let loaded = load(&dir, &valid_receipt_json().to_string());
    let Ok(Some(receipt)) = loaded else {
        panic!("valid receipt rejected: {loaded:?}");
    };
    // Stored families are derived data and are recomputed from the models.
    // Receipts written before history/issues existed default both to empty.
    assert_eq!(receipt.impl_family, ModelFamily::declared("anthropic"));
    assert_eq!(receipt.reviewer_family, ModelFamily::declared("openai"));
    assert_eq!(receipt.impl_thinking, None);
    assert_eq!(receipt.reviewer_thinking, None);
    assert_eq!(receipt.rounds, 2);
    assert!(receipt.issues.is_empty());
    assert!(receipt.history.is_empty());
}

/// Whether an identifier names two families is a question for the table active now, not for
/// the structure of a stored receipt: loading keeps it, in the current round and in history.
#[test]
fn receipt_loading_does_not_apply_the_family_table_to_identifiers() {
    let Ok(dir) = ScratchDir::create() else {
        panic!("cannot create a scratch directory");
    };
    let mut value = valid_receipt_json();
    value["reviewer_model"] = "openai/claude-opus".into();
    value["history"] = serde_json::json!([{
        "impl_model": "gemini-claude",
        "reviewer_model": "gpt-5",
        "verdict": "accept",
        "rounds": 1,
        "summary": "",
        "fingerprint": "fp0",
        "recorded_at_unix": 1
    }]);
    let Ok(Some(receipt)) = load(&dir, &value.to_string()) else {
        panic!("a receipt naming two families must still load");
    };
    assert_eq!(receipt.reviewer_model, "openai/claude-opus");
    assert_eq!(receipt.history[0].impl_model, "gemini-claude");
}

#[test]
fn receipt_loading_rejects_invalid_files() {
    let Ok(dir) = ScratchDir::create() else {
        panic!("cannot create a scratch directory");
    };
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
        ("control characters in a model", &|v| {
            v["reviewer_model"] = "gpt-5\nImpl-Model: evil".into();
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
    let Ok(dir) = ScratchDir::create() else {
        panic!("cannot create a scratch directory");
    };
    let path = dir.path().join("nested").join("X.json");
    let original = ReviewReceipt {
        work_item: "X".to_string(),
        impl_model: "claude-opus".to_string(),
        impl_thinking: Some("high".to_string()),
        reviewer_model: "gpt-5".to_string(),
        reviewer_thinking: Some("medium".to_string()),
        impl_family: model_family(&starter_families(), "claude-opus"),
        reviewer_family: model_family(&starter_families(), "gpt-5"),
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
    assert_eq!(
        read_receipt(&path, "X", &starter_families()).ok().flatten(),
        Some(original)
    );
    let names: Vec<_> = fs::read_dir(dir.path().join("nested"))
        .map(|entries| entries.filter_map(|e| e.ok()).count())
        .into_iter()
        .collect();
    assert_eq!(names, vec![1]);
}
