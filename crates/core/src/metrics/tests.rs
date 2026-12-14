use crate::git::NumstatEntry;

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
    prod: (u32, u32),
    test: (u32, u32),
) -> DeliveryRecord {
    DeliveryRecord {
        commit: format!("oid-{id}"),
        delivered_at_unix: ts,
        work_item: id.to_string(),
        lane: lane.to_string(),
        impl_model: impl_model.map(str::to_string),
        reviewer_model: reviewer_model.map(str::to_string),
        review_rounds,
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
            by_lane: vec![],
            by_reviewer: vec![],
        }
    );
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
            (0, 4),
            (40, 2),
        ),
        // Exact upper boundary, unrecorded review -> null model bucket
        record("C-1", now, "cli", None, None, None, (20, 5), (10, 0)),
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
                first_round_accepts: 1,
                median_review_rounds: Some(1.5),
                prod_lines_added: 200,
                prod_lines_deleted: 30,
                test_lines_added: 200,
                test_lines_deleted: 15,
                test_to_prod_ratio: Some(1.0),
            },
            ModelStats {
                model: Some("gemini-4-neon".to_string()),
                deliveries: 1,
                reviewed: 1,
                first_round_accepts: 0,
                median_review_rounds: Some(3.0),
                prod_lines_added: 0,
                prod_lines_deleted: 4,
                test_lines_added: 40,
                test_lines_deleted: 2,
                test_to_prod_ratio: None,
            },
            ModelStats {
                model: None,
                deliveries: 1,
                reviewed: 0,
                first_round_accepts: 0,
                median_review_rounds: None,
                prod_lines_added: 20,
                prod_lines_deleted: 5,
                test_lines_added: 10,
                test_lines_deleted: 0,
                test_to_prod_ratio: Some(0.5),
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
