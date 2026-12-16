use std::collections::BTreeMap;

use crate::git::{CommitLogEntry, NumstatEntry};

use super::*;

#[test]
fn test_path_classification_matrix() {
    let test_paths = [
        // Directory components: tests, test, __tests__, spec
        "tests/integration.rs",
        "crates/core/tests/metrics.rs",
        "src/test/helper.go",
        "packages/web/__tests__/App.tsx",
        "ruby/spec/user.rb",
        "a/b/spec/c/d.ts",
        // Exact filename `tests.rs`
        "tests.rs",
        "crates/core/src/finish/tests.rs",
        // `*_test.*`, `*.test.*`, `*_spec.*`, `*.spec.*`, `test_*.py`
        "pkg/foo_test.go",
        "src/foo_test.rs",
        "_test.go",
        "web/app.test.ts",
        "web/app.test.tsx",
        "web/app.bar.test.js",
        "ruby/user_spec.rb",
        "web/user.spec.ts",
        "py/test_auth.py",
        "test_smoke.py",
    ];
    for path in test_paths {
        assert!(is_test_path(path), "expected test path: {path:?}");
    }

    let prod_paths = [
        "src/main.rs",
        "crates/core/src/metrics/mod.rs",
        "Cargo.toml",
        "README.md",
        // Near-miss directory names
        "src/testing/util.rs",
        "src/contest/entry.rs",
        "src/my_tests/lib.rs",
        "docs/specs/design.md",
        // Near-miss file names
        "docs/spec.md",
        "tests",
        "src/mytests.rs",
        "src/tests.rs.bak",
        "src/foo_testing.rs",
        "src/foo_test",
        "src/foo_test.",
        "src/test.ts",
        "src/spec.ts",
        "src/my_test_auth.py",
        "src/test_auth.rs",
        "src/test_auth.pyc",
        "",
    ];
    for path in prod_paths {
        assert!(!is_test_path(path), "expected prod path: {path:?}");
    }
}

#[test]
fn work_item_path_exclusion_and_numstat_split() {
    assert!(is_work_item_path(
        "docs/work-items/CORE-1.md",
        "docs/work-items"
    ));
    assert!(is_work_item_path(
        "docs/work-items/sub/CORE-1.md",
        "docs/work-items/"
    ));
    assert!(!is_work_item_path(
        "docs/work-items-extra/CORE-1.md",
        "docs/work-items"
    ));
    assert!(!is_work_item_path("docs/work-items", "docs/work-items"));

    let entries = vec![
        NumstatEntry {
            added: 40,
            deleted: 10,
            path: "crates/core/src/metrics/mod.rs".to_string(),
        },
        NumstatEntry {
            added: 25,
            deleted: 5,
            path: "crates/core/src/metrics/tests.rs".to_string(),
        },
        NumstatEntry {
            added: 15,
            deleted: 0,
            path: "crates/core/tests/metrics.rs".to_string(),
        },
        NumstatEntry {
            added: 0,
            deleted: 30,
            path: "docs/work-items/CORE-1.md".to_string(),
        },
        // Binary entry already decoded as 0/0.
        NumstatEntry {
            added: 0,
            deleted: 0,
            path: "assets/diagram.png".to_string(),
        },
    ];
    assert_eq!(
        classify_numstat(&entries, "docs/work-items"),
        LineCounts {
            prod_added: 40,
            prod_deleted: 10,
            test_added: 40,
            test_deleted: 5,
        }
    );
}

#[test]
fn median_and_ratio_handle_empty_odd_even_and_zero_prod() {
    assert_eq!(median_u32(&mut []), None);
    assert_eq!(median_u32(&mut [2]), Some(2.0));
    assert_eq!(median_u32(&mut [3, 1, 2]), Some(2.0));
    assert_eq!(median_u32(&mut [4, 1, 2, 1]), Some(1.5));

    assert_eq!(median_f64(&mut []), None);
    assert_eq!(median_f64(&mut [1.25]), Some(1.25));
    assert_eq!(median_f64(&mut [2.0, 0.5, 1.0]), Some(1.0));
    assert_eq!(median_f64(&mut [3.0, 1.0, 2.0, 0.5]), Some(1.5));

    assert_eq!(share_ratio(1, 0), None);
    assert_eq!(share_ratio(0, 5), Some(0.0));
    assert_eq!(share_ratio(1, 5), Some(0.2));

    assert_eq!(test_to_prod_ratio(10, 0), None);
    assert_eq!(test_to_prod_ratio(0, 0), None);
    assert_eq!(test_to_prod_ratio(0, 20), Some(0.0));
    assert_eq!(test_to_prod_ratio(30, 20), Some(1.5));
}

#[allow(clippy::too_many_arguments)]
fn record(
    id: &str,
    ts: u64,
    lane: &str,
    impl_model: Option<&str>,
    reviewer_model: Option<&str>,
    review_rounds: Option<u32>,
    review_issues: &[&str],
    prod: (u32, u32),
    test: (u32, u32),
) -> DeliveryRecord {
    DeliveryRecord {
        commit: format!("oid-{id}"),
        delivered_at_unix: ts,
        work_item: id.to_string(),
        lane: lane.to_string(),
        impl_model: impl_model.map(str::to_string),
        impl_thinking: None,
        reviewer_model: reviewer_model.map(str::to_string),
        reviewer_thinking: None,
        review_rounds,
        review_issues: review_issues.iter().map(|s| (*s).to_string()).collect(),
        review_waived: None,
        prod_lines_added: prod.0,
        prod_lines_deleted: prod.1,
        test_lines_added: test.0,
        test_lines_deleted: test.1,
    }
}

#[test]
fn aggregate_stats_empty_input() {
    let now = 1_700_000_000;
    let report = aggregate_stats(&[], 14, now);
    assert_eq!(
        report,
        StatsReport {
            window: StatsWindow {
                days: 14,
                since_unix: now - 14 * 86_400,
                until_unix: now,
            },
            deliveries: 0,
            by_model: vec![],
            by_model_thinking: vec![],
            by_lane: vec![],
            by_reviewer: vec![],
            by_reviewer_thinking: vec![],
        }
    );
}

fn with_thinking(
    mut rec: DeliveryRecord,
    impl_thinking: Option<&str>,
    reviewer_thinking: Option<&str>,
) -> DeliveryRecord {
    rec.impl_thinking = impl_thinking.map(str::to_string);
    rec.reviewer_thinking = reviewer_thinking.map(str::to_string);
    rec
}

#[test]
fn stats_thinking_views_split_the_same_model_by_level_and_keep_the_model_views_unchanged() {
    let now = 1_750_000_000;
    let rec = |id: &str, rounds: u32, thinking: (Option<&str>, Option<&str>)| {
        with_thinking(
            record(
                id,
                now - 100,
                "core",
                Some("claude-opus"),
                Some("gpt-5"),
                Some(rounds),
                &[],
                (10, 0),
                (5, 0),
            ),
            thinking.0,
            thinking.1,
        )
    };
    let records = vec![
        rec("H-1", 1, (Some("high"), Some("medium"))),
        rec("H-2", 1, (Some("high"), Some("medium"))),
        rec("L-1", 2, (Some("low"), Some("high"))),
        rec("N-1", 3, (None, None)),
    ];

    let stats = aggregate_stats(&records, 14, now);

    // Model-only views: one row each, exactly as before the thinking levels existed.
    assert_eq!(stats.by_model.len(), 1);
    assert_eq!(stats.by_model[0].deliveries, 4);
    assert_eq!(stats.by_reviewer.len(), 1);
    assert_eq!(stats.by_reviewer[0].reviews, 4);
    assert_eq!(stats.by_reviewer[0].first_round_accepts, 2);

    // Detail views: same model at two levels gives two rows, a missing level is its own `null`
    // row sorted after the named ones.
    let levels: Vec<(Option<&str>, u32)> = stats
        .by_model_thinking
        .iter()
        .map(|r| (r.thinking.as_deref(), r.stats.deliveries))
        .collect();
    assert_eq!(levels, [(Some("high"), 2), (Some("low"), 1), (None, 1)]);
    assert_eq!(
        stats.by_model_thinking[0].stats.median_review_rounds,
        Some(1.0)
    );
    let reviewer_levels: Vec<(Option<&str>, u32, u32)> = stats
        .by_reviewer_thinking
        .iter()
        .map(|r| {
            (
                r.thinking.as_deref(),
                r.stats.reviews,
                r.stats.first_round_accepts,
            )
        })
        .collect();
    assert_eq!(
        reviewer_levels,
        [(Some("medium"), 2, 2), (Some("high"), 1, 0), (None, 1, 0)]
    );

    // The detail rows add back up to the model rows.
    let total: u32 = stats
        .by_model_thinking
        .iter()
        .map(|r| r.stats.deliveries)
        .sum();
    assert_eq!(total, stats.by_model[0].deliveries);

    // JSON: `thinking` sits next to the flattened model fields, `null` when missing.
    let json = serde_json::to_value(&stats).unwrap_or_default();
    assert_eq!(json["by_model_thinking"][0]["model"], "claude-opus");
    assert_eq!(json["by_model_thinking"][0]["thinking"], "high");
    assert_eq!(json["by_model_thinking"][0]["deliveries"], 2);
    assert_eq!(
        json["by_model_thinking"][2]["thinking"],
        serde_json::Value::Null
    );
    assert_eq!(
        json["by_reviewer_thinking"][2]["thinking"],
        serde_json::Value::Null
    );
    assert!(json["by_model"][0].get("thinking").is_none());
    assert!(json["by_reviewer"][0].get("thinking").is_none());

    let mut reversed = records;
    reversed.reverse();
    assert_eq!(aggregate_stats(&reversed, 14, now), stats);
}

#[test]
fn aggregate_stats_filters_window_computes_medians_ratios_and_is_order_invariant() {
    let now = 1_700_000_000;
    let since = now - 14 * 86_400;

    let records = vec![
        // Outside window (1s too old) -> excluded
        record(
            "OLD",
            since - 1,
            "core",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(1),
            &["bug"],
            (100, 0),
            (50, 0),
        ),
        // Outside window (1s in the future relative to `now`) -> excluded
        record(
            "FUTURE",
            now + 1,
            "core",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(1),
            &["scope"],
            (100, 0),
            (50, 0),
        ),
        // Exact lower boundary -> included
        record(
            "A-1",
            since,
            "core",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(1),
            &[],
            (100, 10),
            (50, 5),
        ),
        // Same model, 2 rounds -> even median = 1.5
        record(
            "A-2",
            now - 86_400,
            "core",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(2),
            &["bug", "tests"],
            (100, 20),
            (150, 10),
        ),
        // Second model, 0 prod lines added -> ratio is None
        record(
            "B-1",
            now - 3600,
            "cli",
            Some("gemini-4-neon"),
            Some("claude-opus"),
            Some(3),
            &["tests"],
            (0, 4),
            (40, 2),
        ),
        // Exact upper boundary, unrecorded review -> null model bucket
        record("C-1", now, "cli", None, None, None, &[], (20, 5), (10, 0)),
    ];

    let report = aggregate_stats(&records, 14, now);
    assert_eq!(report.deliveries, 4);
    assert_eq!(
        report.window,
        StatsWindow {
            days: 14,
            since_unix: since,
            until_unix: now,
        }
    );

    assert_eq!(
        report.by_model,
        vec![
            ModelStats {
                model: Some("claude-opus".to_string()),
                deliveries: 2,
                reviewed: 2,
                waived: 0,
                first_round_accepts: 1,
                median_review_rounds: Some(1.5),
                prod_lines_added: 200,
                prod_lines_deleted: 30,
                test_lines_added: 200,
                test_lines_deleted: 15,
                test_to_prod_ratio: Some(1.0),
                review_issues: BTreeMap::from([("bug".to_string(), 1), ("tests".to_string(), 1),]),
            },
            ModelStats {
                model: Some("gemini-4-neon".to_string()),
                deliveries: 1,
                reviewed: 1,
                waived: 0,
                first_round_accepts: 0,
                median_review_rounds: Some(3.0),
                prod_lines_added: 0,
                prod_lines_deleted: 4,
                test_lines_added: 40,
                test_lines_deleted: 2,
                test_to_prod_ratio: None,
                review_issues: BTreeMap::from([("tests".to_string(), 1)]),
            },
            ModelStats {
                model: None,
                deliveries: 1,
                reviewed: 0,
                waived: 0,
                first_round_accepts: 0,
                median_review_rounds: None,
                prod_lines_added: 20,
                prod_lines_deleted: 5,
                test_lines_added: 10,
                test_lines_deleted: 0,
                test_to_prod_ratio: Some(0.5),
                review_issues: BTreeMap::new(),
            },
        ]
    );

    assert_eq!(
        report.by_lane,
        vec![
            LaneStats {
                lane: "cli".to_string(),
                deliveries: 2,
                prod_lines_added: 20,
                prod_lines_deleted: 9,
                test_lines_added: 50,
                test_lines_deleted: 2,
                test_to_prod_ratio: Some(2.5),
            },
            LaneStats {
                lane: "core".to_string(),
                deliveries: 2,
                prod_lines_added: 200,
                prod_lines_deleted: 30,
                test_lines_added: 200,
                test_lines_deleted: 15,
                test_to_prod_ratio: Some(1.0),
            },
        ]
    );

    assert_eq!(
        report.by_reviewer,
        vec![
            ReviewerStats {
                model: "gpt-5".to_string(),
                reviews: 2,
                first_round_accepts: 1,
            },
            ReviewerStats {
                model: "claude-opus".to_string(),
                reviews: 1,
                first_round_accepts: 0,
            },
        ]
    );

    // Order invariance: reversing the input produces the exact same StatsReport.
    let mut reversed = records;
    reversed.reverse();
    assert_eq!(aggregate_stats(&reversed, 14, now), report);
}

#[test]
fn aggregate_retro_empty_input() {
    let now = 1_700_000_000;
    let report = aggregate_retro(&[], &BTreeMap::new(), DEFAULT_RETRO_DAYS, now);
    assert_eq!(
        report,
        RetroReport {
            window: StatsWindow {
                days: 30,
                since_unix: now - 30 * 86_400,
                until_unix: now,
            },
            deliveries: 0,
            insufficient_data: true,
            tooling_deliveries: 0,
            tooling_share: None,
            matrix: vec![],
            reviewers: vec![],
            alerts: vec![],
        }
    );
}

#[test]
fn aggregate_retro_signals_matrix_reviewers_and_order_invariance() {
    let now = 1_750_000_000;
    let since = now - 30 * 86_400;

    let records = vec![
        // Outside window (excluded from all signals).
        record(
            "OLD",
            since - 1,
            "tooling",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(3),
            &[],
            (10, 0),
            (10, 0),
        ),
        record(
            "FUTURE",
            now + 1,
            "tooling",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(3),
            &[],
            (10, 0),
            (10, 0),
        ),
        // (claude-opus, core): 5 deliveries -> sufficient data.
        // Ratios: 0.5, 1.0, 2.0, (prod=0 skipped!), 1.5 -> sorted [0.5, 1.0, 1.5, 2.0] -> median 1.25.
        // Rounds: 1, 1, 2, 1, 3 -> sorted [1, 1, 1, 2, 3] -> median 1.0, first-round accept rate 3/5 = 0.6.
        record(
            "C-1",
            since,
            "core",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(1),
            &[],
            (100, 0),
            (50, 0),
        ),
        record(
            "C-2",
            now - 10_000,
            "core",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(1),
            &[],
            (20, 0),
            (20, 0),
        ),
        record(
            "C-3",
            now - 8_000,
            "core",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(2),
            &[],
            (10, 0),
            (20, 0),
        ),
        record(
            "C-4",
            now - 6_000,
            "core",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(1),
            &[],
            (0, 5), // 0 prod added -> excluded from median_test_to_prod_ratio!
            (500, 0),
        ),
        record(
            "C-5",
            now - 4_000,
            "core",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(3),
            &[],
            (40, 0),
            (60, 0),
        ),
        // (None, cli): 1 unreviewed delivery with 0 prod lines -> insufficient_data=true, all rates None.
        record("U-1", now, "cli", None, None, None, &[], (0, 2), (10, 0)),
        // (gemini-4-neon, cli): 1 reviewed delivery with reviewer but missing review_rounds.
        record(
            "G-1",
            now - 100,
            "cli",
            Some("gemini-4-neon"),
            Some("claude-sonnet"),
            None,
            &[],
            (10, 0),
            (10, 0),
        ),
    ];

    // Rework facts: C-2 reverted, C-3 reworked, C-4 both, G-1 reworked; OLD is outside the window
    // so its outcome must not leak into any row.
    let outcome = |reverted, reworked| ReworkOutcome { reverted, reworked };
    let rework = BTreeMap::from([
        ("oid-OLD".to_string(), outcome(true, true)),
        ("oid-C-2".to_string(), outcome(true, false)),
        ("oid-C-3".to_string(), outcome(false, true)),
        ("oid-C-4".to_string(), outcome(true, true)),
        ("oid-G-1".to_string(), outcome(false, true)),
    ]);
    let report = aggregate_retro(&records, &rework, 30, now);
    assert_eq!(report.deliveries, 7);
    assert!(!report.insufficient_data);
    assert_eq!(report.tooling_deliveries, 0);
    assert_eq!(report.tooling_share, Some(0.0));
    assert!(report.alerts.is_empty());

    assert_eq!(
        report.matrix,
        vec![
            ModelLaneRow {
                impl_model: Some("claude-opus".to_string()),
                lane: "core".to_string(),
                deliveries: 5,
                reviewed: 5,
                waived: 0,
                first_round_accepts: 3,
                median_review_rounds: Some(1.0),
                first_round_accept_rate: Some(0.6),
                median_test_to_prod_ratio: Some(1.25),
                deliveries_reverted: 2,
                deliveries_reworked: 2,
                rework_is_approximate: true,
                insufficient_data: false,
            },
            ModelLaneRow {
                impl_model: Some("gemini-4-neon".to_string()),
                lane: "cli".to_string(),
                deliveries: 1,
                reviewed: 1,
                waived: 0,
                first_round_accepts: 0,
                median_review_rounds: None,
                first_round_accept_rate: None,
                median_test_to_prod_ratio: Some(1.0),
                deliveries_reverted: 0,
                deliveries_reworked: 1,
                rework_is_approximate: true,
                insufficient_data: true,
            },
            ModelLaneRow {
                impl_model: None,
                lane: "cli".to_string(),
                deliveries: 1,
                reviewed: 0,
                waived: 0,
                first_round_accepts: 0,
                median_review_rounds: None,
                first_round_accept_rate: None,
                median_test_to_prod_ratio: None,
                deliveries_reverted: 0,
                deliveries_reworked: 0,
                rework_is_approximate: true,
                insufficient_data: true,
            },
        ]
    );

    assert_eq!(
        report.reviewers,
        vec![
            ReviewerEffectiveness {
                reviewer_model: "gpt-5".to_string(),
                reviews: 5,
                first_round_accepts: 3,
                multi_round_reviews: 2,
                first_round_accept_rate: Some(0.6),
                multi_round_rate: Some(0.4),
                insufficient_data: false,
            },
            ReviewerEffectiveness {
                reviewer_model: "claude-sonnet".to_string(),
                reviews: 1,
                first_round_accepts: 0,
                multi_round_reviews: 0,
                first_round_accept_rate: None,
                multi_round_rate: None,
                insufficient_data: true,
            },
        ]
    );

    let mut reversed = records;
    reversed.reverse();
    assert_eq!(aggregate_retro(&reversed, &rework, 30, now), report);
}

#[test]
fn aggregate_retro_insufficient_data_boundary_4_vs_5() {
    let now = 1_750_000_000;
    let make = |n: usize| -> Vec<DeliveryRecord> {
        (0..n)
            .map(|i| {
                record(
                    &format!("T-{i}"),
                    now - i as u64,
                    "tooling", // 100% tooling!
                    Some("claude-opus"),
                    Some("gpt-5"),
                    Some(1),
                    &[],
                    (10, 0),
                    (10, 0),
                )
            })
            .collect()
    };

    // 4 deliveries: window insufficient_data=true, matrix row insufficient_data=true,
    // reviewer insufficient_data=true, and NO alert even at 100% tooling share.
    let four = aggregate_retro(&make(4), &BTreeMap::new(), DEFAULT_RETRO_DAYS, now);
    assert_eq!(four.deliveries, 4);
    assert!(four.insufficient_data);
    assert_eq!(four.tooling_deliveries, 4);
    assert_eq!(four.tooling_share, Some(1.0));
    assert!(four.matrix[0].insufficient_data);
    assert!(four.reviewers[0].insufficient_data);
    assert!(four.alerts.is_empty());

    // 5 deliveries: window, matrix row, and reviewer all cross MIN_SAMPLES (5) -> sufficient,
    // and tooling share (100% > 20%) now raises the alert.
    let five = aggregate_retro(&make(5), &BTreeMap::new(), DEFAULT_RETRO_DAYS, now);
    assert_eq!(five.deliveries, 5);
    assert!(!five.insufficient_data);
    assert!(!five.matrix[0].insufficient_data);
    assert!(!five.reviewers[0].insufficient_data);
    assert_eq!(
        five.alerts,
        vec![RetroAlert::ToolingShareHigh {
            share: 1.0,
            threshold: TOOLING_SHARE_THRESHOLD,
        }]
    );
}

#[test]
fn aggregate_retro_tooling_share_threshold_exact_20_percent_vs_above() {
    let now = 1_750_000_000;
    let build = |tooling: usize, core: usize| -> Vec<DeliveryRecord> {
        (0..tooling)
            .map(|i| {
                record(
                    &format!("TL-{i}"),
                    now - i as u64,
                    "tooling",
                    Some("claude-opus"),
                    Some("gpt-5"),
                    Some(1),
                    &[],
                    (10, 0),
                    (10, 0),
                )
            })
            .chain((0..core).map(|i| {
                record(
                    &format!("CR-{i}"),
                    now - (tooling + i) as u64,
                    "core",
                    Some("claude-opus"),
                    Some("gpt-5"),
                    Some(1),
                    &[],
                    (10, 0),
                    (10, 0),
                )
            }))
            .collect()
    };

    // Exactly 20% (1/5 and 2/10): must NOT raise an alert.
    let exact_5 = aggregate_retro(&build(1, 4), &BTreeMap::new(), DEFAULT_RETRO_DAYS, now);
    assert_eq!(exact_5.tooling_deliveries, 1);
    assert_eq!(exact_5.tooling_share, Some(0.20));
    assert!(exact_5.alerts.is_empty());

    let exact_10 = aggregate_retro(&build(2, 8), &BTreeMap::new(), DEFAULT_RETRO_DAYS, now);
    assert_eq!(exact_10.tooling_deliveries, 2);
    assert_eq!(exact_10.tooling_share, Some(0.20));
    assert!(exact_10.alerts.is_empty());

    // Just above 20%: 5/24 (~20.83%) and 6/29 (~20.69%).
    let above_24 = aggregate_retro(&build(5, 19), &BTreeMap::new(), DEFAULT_RETRO_DAYS, now);
    assert_eq!(above_24.tooling_deliveries, 5);
    assert_eq!(above_24.deliveries, 24);
    assert_eq!(
        above_24.alerts,
        vec![RetroAlert::ToolingShareHigh {
            share: 5.0 / 24.0,
            threshold: 0.20,
        }]
    );

    let above_29 = aggregate_retro(&build(6, 23), &BTreeMap::new(), DEFAULT_RETRO_DAYS, now);
    assert_eq!(
        above_29.alerts,
        vec![RetroAlert::ToolingShareHigh {
            share: 6.0 / 29.0,
            threshold: 0.20,
        }]
    );

    // Typed alert serializes in snake_case.
    let serialized = serde_json::to_value(&above_24.alerts[0]);
    assert_eq!(
        serialized.ok(),
        Some(serde_json::json!({
            "tooling_share_high": {
                "share": 5.0 / 24.0,
                "threshold": 0.20,
            }
        }))
    );
}

const DAY: u64 = 86_400;
const WORK_ITEMS: &str = "docs/work-items";

fn commit(oid: &str, at: u64, message: &str, paths: &[&str]) -> CommitLogEntry {
    CommitLogEntry {
        oid: oid.to_string(),
        committed_at_unix: at,
        message: message.to_string(),
        numstat: paths
            .iter()
            .map(|path| NumstatEntry {
                added: 1,
                deleted: 0,
                path: (*path).to_string(),
            })
            .collect(),
    }
}

const D1_OID: &str = "d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1";
const OTHER_OID: &str = "0123456789abcdef0123456789abcdef01234567";

/// Delivery `d1` at `T0` touching `src/a.rs`, a test file and its deleted fiche, plus `later`
/// commits; returns `d1`'s outcome (`None` when neither signal fired).
fn outcome_of_d1(later: Vec<CommitLogEntry>) -> Option<ReworkOutcome> {
    let at = 1_700_000_000;
    let mut delivery = record("D1", at, "core", None, None, None, &[], (1, 0), (1, 0));
    delivery.commit = D1_OID.to_string();
    let mut commits = vec![commit(
        D1_OID,
        at,
        "feat(core): add a\n\nWork-Item: D1",
        &["src/a.rs", "tests/a.rs", "docs/work-items/D1.md"],
    )];
    commits.extend(later);
    find_rework(&[delivery], &commits, WORK_ITEMS)
        .get(D1_OID)
        .copied()
}

const REWORKED: ReworkOutcome = ReworkOutcome {
    reverted: false,
    reworked: true,
};

#[test]
fn fix_subject_is_a_conventional_commit_fix_type_only() {
    for yes in [
        "fix: x",
        "fix(core): x",
        "fix(core)!: x",
        "fix!: x",
        "fix(a-b/c): x\n\nbody",
    ] {
        assert!(is_fix_subject(yes), "{yes}");
    }
    for no in [
        "feat: x",
        "fixup! fix: x",
        "fixes: x",
        "fix x",
        "fix(): x",
        "fix(core: x",
        "Fix: x",
        "Revert \"fix: x\"",
        "chore: x\n\nfix: y",
        "",
    ] {
        assert!(!is_fix_subject(no), "{no}");
    }
}

#[test]
fn revert_naming_the_exact_delivery_sha_counts_as_reverted() {
    let at = 1_700_000_000;
    let revert = |oid: &str, target: &str| {
        commit(
            oid,
            at + DAY,
            &format!("Revert \"feat(core): add a\"\n\nThis reverts commit {target}."),
            &["src/other.rs"],
        )
    };
    // Exact: touches no delivery path, yet counts.
    assert_eq!(
        outcome_of_d1(vec![revert("r1", D1_OID)]),
        Some(ReworkOutcome {
            reverted: true,
            reworked: false
        })
    );
    // A different sha or a mere prefix of the delivery sha is not a revert of it.
    assert_eq!(outcome_of_d1(vec![revert("r2", OTHER_OID)]), None);
    assert_eq!(outcome_of_d1(vec![revert("r3", &D1_OID[..39])]), None);
    // A revert sitting beyond the 14-day rework horizon is still a revert.
    let mut late = revert("r4", D1_OID);
    late.committed_at_unix = at + 40 * DAY;
    assert_eq!(
        outcome_of_d1(vec![late]),
        Some(ReworkOutcome {
            reverted: true,
            reworked: false
        })
    );
}

#[test]
fn fix_on_a_delivery_prod_path_counts_on_day_13_not_day_15() {
    let at = 1_700_000_000;
    let fix = |oid: &str, delay: u64| commit(oid, at + delay, "fix(core): patch a", &["src/a.rs"]);
    assert_eq!(outcome_of_d1(vec![fix("f13", 13 * DAY)]), Some(REWORKED));
    // The 14-day boundary is inclusive to the second.
    assert_eq!(outcome_of_d1(vec![fix("f14", 14 * DAY)]), Some(REWORKED));
    assert_eq!(outcome_of_d1(vec![fix("f14b", 14 * DAY + 1)]), None);
    assert_eq!(outcome_of_d1(vec![fix("f15", 15 * DAY)]), None);
    // Only commits strictly after the delivery count.
    assert_eq!(outcome_of_d1(vec![fix("f0", 0)]), None);
}

#[test]
fn fix_touching_only_tests_fiches_or_another_lots_files_does_not_count() {
    let at = 1_700_000_000 + DAY;
    let fix = |paths: &[&str]| commit("f1", at, "fix(core): patch", paths);
    // Test files and fiches are excluded on both sides.
    assert_eq!(outcome_of_d1(vec![fix(&["tests/a.rs"])]), None);
    assert_eq!(outcome_of_d1(vec![fix(&["docs/work-items/D1.md"])]), None);
    // Another lot's files only.
    assert_eq!(outcome_of_d1(vec![fix(&["src/b.rs", "tests/b.rs"])]), None);
    // One shared prod path among unrelated ones is enough.
    assert_eq!(
        outcome_of_d1(vec![fix(&["src/b.rs", "tests/a.rs", "src/a.rs"])]),
        Some(REWORKED)
    );
}

#[test]
fn feat_or_other_non_fix_commit_on_the_same_file_does_not_count() {
    let at = 1_700_000_000 + DAY;
    for message in [
        "feat(core): extend a",
        "refactor: a",
        "chore: touch a",
        "docs: a",
        "Revert \"fix: a\"",
    ] {
        let later = commit("c1", at, message, &["src/a.rs"]);
        assert_eq!(outcome_of_d1(vec![later]), None, "{message}");
    }
}

#[test]
fn a_later_delivery_commit_with_a_fix_subject_counts_as_rework() {
    let at = 1_700_000_000;
    let d1 = record("D1", at, "core", None, None, None, &[], (1, 0), (1, 0));
    let d2 = record(
        "D2",
        at + 2 * DAY,
        "core",
        None,
        None,
        None,
        &[],
        (1, 0),
        (0, 0),
    );
    let commits = vec![
        commit("oid-D1", at, "feat(core): a", &["src/a.rs"]),
        commit(
            "oid-D2",
            at + 2 * DAY,
            "fix(core): b\n\nWork-Item: D2",
            &["src/a.rs"],
        ),
    ];
    let found = find_rework(&[d1, d2], &commits, WORK_ITEMS);
    // D1 is reworked by D2; D2 is not reworked by D1 (earlier) nor by itself.
    assert_eq!(found.get("oid-D1"), Some(&REWORKED));
    assert_eq!(found.get("oid-D2"), None);
}

fn waived(mut rec: DeliveryRecord, reason: &str) -> DeliveryRecord {
    rec.review_waived = Some(reason.to_string());
    rec
}

/// Three deliveries of one implementer: reviewed, waived, and with neither trailer. The waived
/// one is its own bucket: it adds to `waived`, never to `reviewed`, and `deliveries` is the sum.
fn reviewed_waived_and_plain() -> Vec<DeliveryRecord> {
    let now = 1_750_000_000;
    let rec = |id: &str, reviewer: Option<&str>, rounds: Option<u32>| {
        record(
            id,
            now - 100,
            "core",
            Some("claude-opus"),
            reviewer,
            rounds,
            &[],
            (10, 0),
            (5, 0),
        )
    };
    vec![
        rec("R-1", Some("gpt-5"), Some(1)),
        waived(rec("W-1", None, None), "data only"),
        rec("P-1", None, None),
    ]
}

#[test]
fn stats_count_a_waived_delivery_in_its_own_bucket() {
    let report = aggregate_stats(&reviewed_waived_and_plain(), 14, 1_750_000_000);

    assert_eq!(report.by_model.len(), 1, "{report:?}");
    let row = &report.by_model[0];
    assert_eq!((row.deliveries, row.reviewed, row.waived), (3, 1, 1));
    // Same split under the thinking view.
    let split = &report.by_model_thinking[0].stats;
    assert_eq!((split.deliveries, split.reviewed, split.waived), (3, 1, 1));
}

#[test]
fn a_delivery_with_a_waiver_is_never_also_counted_as_reviewed() {
    // A hand-made commit with both a waiver and review trailers: the waiver wins the bucket.
    let now = 1_750_000_000;
    let both = waived(
        record(
            "B-1",
            now - 100,
            "core",
            Some("claude-opus"),
            Some("gpt-5"),
            Some(2),
            &[],
            (10, 0),
            (5, 0),
        ),
        "data only",
    );

    let stats = aggregate_stats(std::slice::from_ref(&both), 14, now);
    let retro = aggregate_retro(&[both], &BTreeMap::new(), 14, now);

    let row = &stats.by_model[0];
    assert_eq!((row.deliveries, row.reviewed, row.waived), (1, 0, 1));
    let cell = &retro.matrix[0];
    assert_eq!((cell.deliveries, cell.reviewed, cell.waived), (1, 0, 1));
}

#[test]
fn retro_counts_a_waived_delivery_in_its_own_bucket() {
    let report = aggregate_retro(
        &reviewed_waived_and_plain(),
        &BTreeMap::new(),
        14,
        1_750_000_000,
    );

    assert_eq!(report.matrix.len(), 1, "{report:?}");
    let cell = &report.matrix[0];
    assert_eq!(
        (cell.deliveries, cell.reviewed, cell.waived),
        (3, 1, 1),
        "{cell:?}"
    );
}
