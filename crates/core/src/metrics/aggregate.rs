//! Pure path classification and delivery stats aggregation over `&[DeliveryRecord]`.
//!
//! No Git subprocess, no filesystem I/O, no wall-clock reads: every function here is
//! deterministic given its inputs.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use crate::git::NumstatEntry;

use super::{DeliveryRecord, LaneStats, ModelStats, ReviewerStats, StatsReport, StatsWindow};

pub(super) const SECONDS_PER_DAY: u64 = 86_400;

/// Line churn split into production and test files (work-item paths excluded, binary = 0).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LineCounts {
    pub prod_added: u32,
    pub prod_deleted: u32,
    pub test_added: u32,
    pub test_deleted: u32,
}

/// Start of the inclusive `[since_unix, now_unix]` window for `days` days ending at `now_unix`.
pub fn window_start(days: u32, now_unix: u64) -> u64 {
    now_unix.saturating_sub(u64::from(days).saturating_mul(SECONDS_PER_DAY))
}

/// `true` iff `path` (repo-relative, `/`-separated) lies under `work_items_dir`.
pub fn is_work_item_path(path: &str, work_items_dir: &str) -> bool {
    let dir = work_items_dir.trim_matches('/');
    if dir.is_empty() {
        return false;
    }
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// `true` iff `path` (repo-relative, `/`-separated) is classified as a test file:
/// - a directory component is `tests`, `test`, `__tests__`, or `spec`, OR
/// - its file name is `tests.rs` or matches `*_test.*`, `*.test.*`, `*_spec.*`, `*.spec.*`,
///   or `test_*.py`.
pub fn is_test_path(path: &str) -> bool {
    let mut segments = path.split('/');
    let Some(file_name) = segments.next_back() else {
        return false;
    };
    if segments.any(|dir| matches!(dir, "tests" | "test" | "__tests__" | "spec")) {
        return true;
    }
    if file_name == "tests.rs" {
        return true;
    }
    if file_name.starts_with("test_") && file_name.ends_with(".py") {
        return true;
    }
    has_marker_with_ext(file_name, "_test.")
        || has_marker_with_ext(file_name, ".test.")
        || has_marker_with_ext(file_name, "_spec.")
        || has_marker_with_ext(file_name, ".spec.")
}

fn has_marker_with_ext(file_name: &str, marker: &str) -> bool {
    file_name
        .find(marker)
        .is_some_and(|idx| idx + marker.len() < file_name.len())
}

/// Split `entries` into production and test line counts, excluding paths under `work_items_dir`.
pub fn classify_numstat(entries: &[NumstatEntry], work_items_dir: &str) -> LineCounts {
    let mut counts = LineCounts::default();
    for entry in entries {
        if is_work_item_path(&entry.path, work_items_dir) {
            continue;
        }
        if is_test_path(&entry.path) {
            counts.test_added = counts.test_added.saturating_add(entry.added);
            counts.test_deleted = counts.test_deleted.saturating_add(entry.deleted);
        } else {
            counts.prod_added = counts.prod_added.saturating_add(entry.added);
            counts.prod_deleted = counts.prod_deleted.saturating_add(entry.deleted);
        }
    }
    counts
}

/// Compute `test_lines_added / prod_lines_added`, or `None` when `prod_lines_added == 0`.
pub fn test_to_prod_ratio(test_added: u64, prod_added: u64) -> Option<f64> {
    if prod_added == 0 {
        None
    } else {
        Some(test_added as f64 / prod_added as f64)
    }
}

/// Share `numerator / denominator`, or `None` when `denominator == 0`.
pub fn share_ratio(numerator: u32, denominator: u32) -> Option<f64> {
    if denominator == 0 {
        None
    } else {
        Some(f64::from(numerator) / f64::from(denominator))
    }
}

fn median_by<T: Copy>(
    values: &mut [T],
    sort: impl FnOnce(&mut [T]),
    to_f64: impl Fn(T) -> f64,
) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    sort(values);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(to_f64(values[mid]))
    } else {
        Some((to_f64(values[mid - 1]) + to_f64(values[mid])) / 2.0)
    }
}

/// Median of a non-empty slice of `u32` values (`None` when empty).
pub fn median_u32(values: &mut [u32]) -> Option<f64> {
    median_by(values, |s| s.sort_unstable(), f64::from)
}

/// Median of a non-empty slice of finite `f64` values (`None` when empty).
pub fn median_f64(values: &mut [f64]) -> Option<f64> {
    median_by(values, |s| s.sort_unstable_by(f64::total_cmp), |v| v)
}

#[derive(Default)]
struct ModelAcc {
    deliveries: u32,
    reviewed: u32,
    first_round_accepts: u32,
    rounds: Vec<u32>,
    review_issues: BTreeMap<String, u32>,
    prod_added: u64,
    prod_deleted: u64,
    test_added: u64,
    test_deleted: u64,
}

#[derive(Default)]
struct LaneAcc {
    deliveries: u32,
    prod_added: u64,
    prod_deleted: u64,
    test_added: u64,
    test_deleted: u64,
}

#[derive(Default)]
struct ReviewerAcc {
    reviews: u32,
    first_round_accepts: u32,
}

/// Aggregate `records` falling in `[now_unix - days * 86400, now_unix]` into a [`StatsReport`].
/// Pure and order-invariant over `records`.
pub fn aggregate_stats(records: &[DeliveryRecord], days: u32, now_unix: u64) -> StatsReport {
    let since_unix = window_start(days, now_unix);
    let mut deliveries: u32 = 0;
    let mut models: BTreeMap<Option<String>, ModelAcc> = BTreeMap::new();
    let mut lanes: BTreeMap<String, LaneAcc> = BTreeMap::new();
    let mut reviewers: BTreeMap<String, ReviewerAcc> = BTreeMap::new();

    for rec in records {
        if rec.delivered_at_unix < since_unix || rec.delivered_at_unix > now_unix {
            continue;
        }
        deliveries = deliveries.saturating_add(1);

        let model_acc = models.entry(rec.impl_model.clone()).or_default();
        model_acc.deliveries = model_acc.deliveries.saturating_add(1);
        if rec.review_rounds.is_some() || rec.reviewer_model.is_some() {
            model_acc.reviewed = model_acc.reviewed.saturating_add(1);
        }
        if let Some(rounds) = rec.review_rounds {
            if rounds == 1 {
                model_acc.first_round_accepts = model_acc.first_round_accepts.saturating_add(1);
            }
            model_acc.rounds.push(rounds);
        }
        for issue in &rec.review_issues {
            let count = model_acc.review_issues.entry(issue.clone()).or_insert(0);
            *count = count.saturating_add(1);
        }
        model_acc.prod_added = model_acc
            .prod_added
            .saturating_add(u64::from(rec.prod_lines_added));
        model_acc.prod_deleted = model_acc
            .prod_deleted
            .saturating_add(u64::from(rec.prod_lines_deleted));
        model_acc.test_added = model_acc
            .test_added
            .saturating_add(u64::from(rec.test_lines_added));
        model_acc.test_deleted = model_acc
            .test_deleted
            .saturating_add(u64::from(rec.test_lines_deleted));

        let lane_acc = lanes.entry(rec.lane.clone()).or_default();
        lane_acc.deliveries = lane_acc.deliveries.saturating_add(1);
        lane_acc.prod_added = lane_acc
            .prod_added
            .saturating_add(u64::from(rec.prod_lines_added));
        lane_acc.prod_deleted = lane_acc
            .prod_deleted
            .saturating_add(u64::from(rec.prod_lines_deleted));
        lane_acc.test_added = lane_acc
            .test_added
            .saturating_add(u64::from(rec.test_lines_added));
        lane_acc.test_deleted = lane_acc
            .test_deleted
            .saturating_add(u64::from(rec.test_lines_deleted));

        if let Some(ref reviewer) = rec.reviewer_model {
            let rev_acc = reviewers.entry(reviewer.clone()).or_default();
            rev_acc.reviews = rev_acc.reviews.saturating_add(1);
            if rec.review_rounds == Some(1) {
                rev_acc.first_round_accepts = rev_acc.first_round_accepts.saturating_add(1);
            }
        }
    }

    let mut by_model: Vec<ModelStats> = models
        .into_iter()
        .map(|(model, mut acc)| ModelStats {
            model,
            deliveries: acc.deliveries,
            reviewed: acc.reviewed,
            first_round_accepts: acc.first_round_accepts,
            median_review_rounds: median_u32(&mut acc.rounds),
            prod_lines_added: acc.prod_added,
            prod_lines_deleted: acc.prod_deleted,
            test_lines_added: acc.test_added,
            test_lines_deleted: acc.test_deleted,
            test_to_prod_ratio: test_to_prod_ratio(acc.test_added, acc.prod_added),
            review_issues: acc.review_issues,
        })
        .collect();
    by_model.sort_by(|a, b| {
        (Reverse(a.deliveries), a.model.is_none(), a.model.as_deref()).cmp(&(
            Reverse(b.deliveries),
            b.model.is_none(),
            b.model.as_deref(),
        ))
    });

    let mut by_lane: Vec<LaneStats> = lanes
        .into_iter()
        .map(|(lane, acc)| LaneStats {
            lane,
            deliveries: acc.deliveries,
            prod_lines_added: acc.prod_added,
            prod_lines_deleted: acc.prod_deleted,
            test_lines_added: acc.test_added,
            test_lines_deleted: acc.test_deleted,
            test_to_prod_ratio: test_to_prod_ratio(acc.test_added, acc.prod_added),
        })
        .collect();
    by_lane.sort_by(|a, b| {
        (Reverse(a.deliveries), a.lane.as_str()).cmp(&(Reverse(b.deliveries), b.lane.as_str()))
    });

    let mut by_reviewer: Vec<ReviewerStats> = reviewers
        .into_iter()
        .map(|(model, acc)| ReviewerStats {
            model,
            reviews: acc.reviews,
            first_round_accepts: acc.first_round_accepts,
        })
        .collect();
    by_reviewer.sort_by(|a, b| {
        (Reverse(a.reviews), a.model.as_str()).cmp(&(Reverse(b.reviews), b.model.as_str()))
    });

    StatsReport {
        window: StatsWindow {
            days,
            since_unix,
            until_unix: now_unix,
        },
        deliveries,
        by_model,
        by_lane,
        by_reviewer,
    }
}
