use super::*;
use crate::config::starter_families;
use crate::error::Error;

fn family(model: &str) -> ModelFamily {
    model_family(&starter_families(), model)
}

fn classify(model: &str) -> std::result::Result<ModelFamily, String> {
    classify_model(&starter_families(), model)
}

fn declared(name: &str) -> ModelFamily {
    ModelFamily::declared(name)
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
        assert_eq!(family(model), declared("anthropic"), "{model}");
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
        assert_eq!(family(model), declared("openai"), "{model}");
    }
    for model in [
        "gemini-pro",
        "gemini2",
        "gemini-flash",
        "antigravity/gemini-4-hydrogen",
        "gemma-3",
        "google/anything",
    ] {
        assert_eq!(family(model), declared("google"), "{model}");
    }
}

#[test]
fn classifier_falls_back_to_the_first_token() {
    assert_eq!(family("Mistral-Large"), other("mistral"));
    assert_eq!(family("deepseek/v3"), other("deepseek"));
    // `o2` is not in the o-series prefixes; `palm` is not declared at all.
    for model in ["o2", "palmyra", "bard"] {
        assert_eq!(family(model), other(model), "{model}");
    }
    assert_eq!(family("palm-2"), other("palm"));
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
fn family_prefix_help_renders_the_declared_table_and_nothing_else() {
    let table: FamilyTable = [
        (
            "acme".to_string(),
            vec!["zorkon".to_string(), "wibble".to_string()],
        ),
        ("beta".to_string(), vec!["quux".to_string()]),
    ]
    .into();
    let help = family_prefix_help(&table);
    assert!(
        help.contains("acme = zorkon, wibble; beta = quux"),
        "{help}"
    );
    assert!(!help.contains("claude"), "{help}");
    // Every rendered prefix classifies to the family it is listed under.
    assert_eq!(classify_model(&table, "wibble-2"), Ok(declared("acme")));
    assert_eq!(classify_model(&table, "quux"), Ok(declared("beta")));

    let none = family_prefix_help(&FamilyTable::new());
    assert!(none.contains("No families are declared"), "{none}");
}

#[test]
fn a_model_joins_a_family_by_a_table_entry_alone() {
    let mut table = starter_families();
    assert_eq!(classify_model(&table, "zorkon-9"), Ok(other("zorkon")));
    table.insert("zork".to_string(), vec!["zorkon".to_string()]);
    assert_eq!(classify_model(&table, "zorkon-9"), Ok(declared("zork")));
    // A prefix shared by two families makes the token (and so the identifier) ambiguous.
    table
        .entry("openai".to_string())
        .or_default()
        .push("zorkon".to_string());
    assert!(
        classify_model(&table, "zorkon-9")
            .is_err_and(|e| e.contains("conflicting families (openai, zork)")),
    );
}

#[test]
fn strict_classification_rejects_empty_control_chars_and_conflicting_identifiers() {
    assert_eq!(classify("codex/gpt-6.2-sol"), Ok(declared("openai")));
    assert_eq!(classify("claude-opus"), Ok(declared("anthropic")));
    assert_eq!(classify("mistral-large"), Ok(other("mistral")));
    for bad in [
        "",
        "  /- ",
        "openai/claude-opus",
        "google/gpt-5",
        "gemini-sonnet",
        "claude-opus\nImpl-Model: evil",
        "gpt-5\r",
        "claude\0opus",
        "gpt-5\tfast",
    ] {
        assert!(classify(bad).is_err(), "{bad:?}");
    }
    assert!(classify("claude-opus\nfoo").is_err_and(|msg| msg.contains("control characters")));
    // The lenient classifier still answers for a conflict: first recognized token wins.
    assert_eq!(family("openai/claude-opus"), declared("openai"));
}

#[test]
fn impl_attribution_combines_the_model_and_thinking_rules() {
    assert_eq!(
        check_impl_attribution(&starter_families(), "claude-opus", None),
        Ok(())
    );
    assert_eq!(
        check_impl_attribution(&starter_families(), "claude-opus", Some("high")),
        Ok(())
    );
    assert!(
        check_impl_attribution(&starter_families(), "", None)
            .is_err_and(|e| e == "implementer: model identifier must not be empty")
    );
    assert!(
        check_impl_attribution(&starter_families(), "openai/claude-opus", None)
            .is_err_and(|e| e.starts_with("implementer: ") && e.contains("conflicting families"))
    );
    assert!(
        check_impl_attribution(&starter_families(), "claude-opus", Some("High"))
            .is_err_and(|e| e.starts_with("implementer thinking level `High`"))
    );
}

#[test]
fn thinking_level_validation_enforces_token_and_control_character_rules() {
    let max_len = "a".repeat(32);
    let too_long = "a".repeat(33);
    for ok in [
        "low",
        "medium",
        "high",
        "xhigh",
        "max",
        "minimal",
        "0",
        "a",
        "v1.2_rc-3",
        max_len.as_str(),
    ] {
        assert!(is_valid_thinking_level(ok), "{ok:?}");
        assert_eq!(check_thinking_level("implementer", Some(ok)), Ok(()));
    }
    assert_eq!(check_thinking_level("implementer", None), Ok(()));
    for bad in [
        "",
        "High",
        "-high",
        ".high",
        "_high",
        "high low",
        "high/low",
        "é",
        too_long.as_str(),
        "high\nImpl-Thinking: low",
        "high\r",
        "high\0",
        "high\t",
    ] {
        assert!(!is_valid_thinking_level(bad), "{bad:?}");
        assert!(
            check_thinking_level("reviewer", Some(bad)).is_err(),
            "{bad:?}"
        );
    }
    assert!(check_thinking_level("reviewer", Some("high\n")).is_err_and(|m| m.contains("control")));
}

#[test]
fn family_serializes_as_a_string() {
    for family in [
        declared("anthropic"),
        declared("openai"),
        declared("google"),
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
fn review_status_as_str_and_is_satisfied_cover_all_variants() {
    for (status, expected_str, satisfied) in [
        (ReviewStatus::NotRequired, "not_required", true),
        (ReviewStatus::Required, "required", false),
        (ReviewStatus::Stale, "stale", false),
        (ReviewStatus::AmbiguousFamily, "ambiguous_family", false),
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

fn receipt(impl_model: &str, reviewer: &str, verdict: ReviewVerdict) -> ReviewReceipt {
    ReviewReceipt {
        work_item: "X".to_string(),
        impl_model: impl_model.to_string(),
        impl_thinking: None,
        reviewer_model: reviewer.to_string(),
        reviewer_thinking: None,
        impl_family: model_family(&starter_families(), impl_model),
        reviewer_family: model_family(&starter_families(), reviewer),
        verdict,
        rounds: 1,
        summary: String::new(),
        base: "main".to_string(),
        fingerprint: "fp".to_string(),
        recorded_at_unix: 0,
        issues: Vec::new(),
        history: Vec::new(),
    }
}

fn matched() -> Vec<String> {
    vec!["a.rs".to_string()]
}

fn config(cross_family: bool) -> ReviewConfig {
    ReviewConfig {
        cross_family,
        required_on: Vec::new(),
        families: starter_families(),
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
        Err(Error::Review(ReviewError::InvalidInput { .. }))
    ));
    // Running the result through again changes nothing.
    let once = canon(&both, "main").unwrap_or_default();
    assert_eq!(canon(&both, &once).ok(), Some(once));
}

#[test]
fn status_precedence() {
    let good = receipt("claude-opus", "gpt-5", ReviewVerdict::Accept);
    assert_eq!(
        status_of(&config(true), &[], None, "main", "fp"),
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
fn a_receipt_for_the_base_engages_the_review_without_a_required_on_match() {
    let none = |receipt: Option<&ReviewReceipt>, base: &str, fp: &str| {
        status_of(&config(true), &[], receipt, base, fp)
    };
    let good = receipt("claude-opus", "gpt-5", ReviewVerdict::Accept);
    assert_eq!(none(Some(&good), "main", "fp"), ReviewStatus::Approved);
    // The edit after an accepted review makes it stale, not unrequired.
    assert_eq!(none(Some(&good), "main", "edited"), ReviewStatus::Stale);
    for verdict in [ReviewVerdict::FixBeforeMerge, ReviewVerdict::Block] {
        let r = receipt("claude-opus", "gpt-5", verdict);
        assert_eq!(none(Some(&r), "main", "fp"), ReviewStatus::Blocked);
        assert_eq!(none(Some(&r), "main", "edited"), ReviewStatus::Stale);
    }
    let same = receipt("claude-opus", "claude-sonnet", ReviewVerdict::Accept);
    assert_eq!(
        none(Some(&same), "main", "fp"),
        ReviewStatus::SameFamilyViolation
    );
    let unknown = receipt("claude-opus", "mistral", ReviewVerdict::Accept);
    assert_eq!(
        none(Some(&unknown), "main", "fp"),
        ReviewStatus::UnknownFamily
    );
    // A receipt recorded for another base does not engage this one.
    assert_eq!(
        none(Some(&good), "develop", "fp"),
        ReviewStatus::NotRequired
    );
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
fn a_model_naming_two_declared_families_is_ambiguous_only_under_cross_family() {
    let mut families = starter_families();
    families
        .entry("google".to_string())
        .or_default()
        .push("opus".to_string());
    // `opus-3` now names `anthropic` and `google`; `gpt-5` is unambiguous.
    for (imp, rev) in [("opus-3", "gpt-5"), ("gpt-5", "opus-3")] {
        for verdict in [ReviewVerdict::Accept, ReviewVerdict::Block] {
            let r = receipt(imp, rev, verdict);
            let judge = |cross_family| {
                let review = ReviewConfig {
                    cross_family,
                    required_on: Vec::new(),
                    families: families.clone(),
                };
                status_of(&review, &matched(), Some(&r), "main", "fp")
            };
            assert_eq!(judge(true), ReviewStatus::AmbiguousFamily, "{imp} {rev}");
            assert_ne!(judge(false), ReviewStatus::AmbiguousFamily);
        }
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
