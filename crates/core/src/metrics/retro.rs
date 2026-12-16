//! Pure retrospective steering signals computed over `&[DeliveryRecord]`.
//!
//! No Git subprocess, no filesystem I/O, no wall-clock reads: every function here is
//! deterministic and order-invariant given its inputs.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use serde::Serialize;

use super::{
    DeliveryRecord, ReworkOutcome, StatsWindow, median_f64, median_u32, share_ratio,
    test_to_prod_ratio, window_start,
};

/// Default lookback window for `kalibr retro` and MCP `delivery_retro`.
pub const DEFAULT_RETRO_DAYS: u32 = 30;

/// Maximum `lane == "tooling"` share in a window before raising [`RetroAlert::ToolingShareHigh`].
pub const TOOLING_SHARE_THRESHOLD: f64 = 0.20;

/// Minimum sample count required before a window, matrix row, or reviewer is considered
/// statistically sufficient (`insufficient_data = false`).
pub const MIN_SAMPLES: u32 = 5;

/// Lane name tracked by [`RetroAlert::ToolingShareHigh`].
pub const TOOLING_LANE: &str = "tooling";

/// Typed steering alerts emitted by [`aggregate_retro`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetroAlert {
    /// Raised when the window has at least [`MIN_SAMPLES`] deliveries and the share of
    /// `lane == "tooling"` deliveries strictly exceeds [`TOOLING_SHARE_THRESHOLD`].
    ToolingShareHigh { share: f64, threshold: f64 },
}

/// Signal 1: `(impl_model, lane)` performance summary.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelLaneRow {
    pub impl_model: Option<String>,
    pub lane: String,
    pub deliveries: u32,
    pub reviewed: u32,
    /// Deliveries whose required review was waived (`Review-Waived`): neither reviewed nor
    /// unreviewed.
    pub waived: u32,
    pub first_round_accepts: u32,
    /// Median `review_rounds` among deliveries carrying `Review-Rounds`, or `None`.
    pub median_review_rounds: Option<f64>,
    /// `first_round_accepts / rounds_recorded`, or `None` when no delivery carries `Review-Rounds`.
    pub first_round_accept_rate: Option<f64>,
    /// Median per-delivery `test_lines_added / prod_lines_added`, counting only deliveries with
    /// `prod_lines_added > 0`.
    pub median_test_to_prod_ratio: Option<f64>,
    /// Deliveries of this row reverted by a later commit naming them in `This reverts commit`
    /// (exact).
    pub deliveries_reverted: u32,
    /// Deliveries of this row followed within 14 days by a Conventional Commit `fix` touching at
    /// least one of their prod paths (approximate: no line-level attribution).
    pub deliveries_reworked: u32,
    /// Always `true`: `deliveries_reworked` is a path-overlap heuristic, not proof of a defect.
    pub rework_is_approximate: bool,
    /// `true` when `deliveries < MIN_SAMPLES`.
    pub insufficient_data: bool,
}

/// Signal 2: per-reviewer multi-round vs. first-round accept breakdown.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReviewerEffectiveness {
    pub reviewer_model: String,
    pub reviews: u32,
    pub first_round_accepts: u32,
    pub multi_round_reviews: u32,
    /// `first_round_accepts / rounds_recorded`, or `None` when no review carries `Review-Rounds`.
    pub first_round_accept_rate: Option<f64>,
    /// `multi_round_reviews / rounds_recorded` (`review_rounds > 1`), or `None` when no review
    /// carries `Review-Rounds`.
    pub multi_round_rate: Option<f64>,
    /// `true` when `reviews < MIN_SAMPLES`.
    pub insufficient_data: bool,
}

/// Steering report produced by `kalibr retro` and MCP `delivery_retro`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RetroReport {
    pub window: StatsWindow,
    pub deliveries: u32,
    /// `true` when `deliveries < MIN_SAMPLES`.
    pub insufficient_data: bool,
    pub tooling_deliveries: u32,
    /// `tooling_deliveries / deliveries`, or `None` when `deliveries == 0`.
    pub tooling_share: Option<f64>,
    pub matrix: Vec<ModelLaneRow>,
    pub reviewers: Vec<ReviewerEffectiveness>,
    pub alerts: Vec<RetroAlert>,
}

#[derive(Default)]
struct MatrixAcc {
    deliveries: u32,
    reviewed: u32,
    waived: u32,
    rounds_recorded: u32,
    first_round_accepts: u32,
    rounds: Vec<u32>,
    test_to_prod_ratios: Vec<f64>,
    reverted: u32,
    reworked: u32,
}

#[derive(Default)]
struct ReviewerAcc {
    reviews: u32,
    rounds_recorded: u32,
    first_round_accepts: u32,
    multi_round_reviews: u32,
}

/// Aggregate `records` falling in `[now_unix - days * 86400, now_unix]` into a [`RetroReport`].
/// `rework` maps delivery commit ids to their [`ReworkOutcome`] (absent = neither). Pure and
/// order-invariant over `records`.
pub fn aggregate_retro(
    records: &[DeliveryRecord],
    rework: &BTreeMap<String, ReworkOutcome>,
    days: u32,
    now_unix: u64,
) -> RetroReport {
    let since_unix = window_start(days, now_unix);
    let mut deliveries: u32 = 0;
    let mut tooling_deliveries: u32 = 0;
    let mut matrix_map: BTreeMap<(Option<String>, String), MatrixAcc> = BTreeMap::new();
    let mut reviewer_map: BTreeMap<String, ReviewerAcc> = BTreeMap::new();

    for rec in records {
        if rec.delivered_at_unix < since_unix || rec.delivered_at_unix > now_unix {
            continue;
        }
        deliveries = deliveries.saturating_add(1);
        if rec.lane == TOOLING_LANE {
            tooling_deliveries = tooling_deliveries.saturating_add(1);
        }

        let cell = matrix_map
            .entry((rec.impl_model.clone(), rec.lane.clone()))
            .or_default();
        cell.deliveries = cell.deliveries.saturating_add(1);
        if rec.review_waived.is_some() {
            cell.waived = cell.waived.saturating_add(1);
        } else if rec.review_rounds.is_some() || rec.reviewer_model.is_some() {
            cell.reviewed = cell.reviewed.saturating_add(1);
        }
        if let Some(rounds) = rec.review_rounds {
            cell.rounds_recorded = cell.rounds_recorded.saturating_add(1);
            if rounds == 1 {
                cell.first_round_accepts = cell.first_round_accepts.saturating_add(1);
            }
            cell.rounds.push(rounds);
        }
        if let Some(ratio) = test_to_prod_ratio(
            u64::from(rec.test_lines_added),
            u64::from(rec.prod_lines_added),
        ) {
            cell.test_to_prod_ratios.push(ratio);
        }
        let outcome = rework.get(&rec.commit).copied().unwrap_or_default();
        cell.reverted = cell.reverted.saturating_add(u32::from(outcome.reverted));
        cell.reworked = cell.reworked.saturating_add(u32::from(outcome.reworked));

        if let Some(ref reviewer) = rec.reviewer_model {
            let rev = reviewer_map.entry(reviewer.clone()).or_default();
            rev.reviews = rev.reviews.saturating_add(1);
            if let Some(rounds) = rec.review_rounds {
                rev.rounds_recorded = rev.rounds_recorded.saturating_add(1);
                if rounds == 1 {
                    rev.first_round_accepts = rev.first_round_accepts.saturating_add(1);
                } else if rounds > 1 {
                    rev.multi_round_reviews = rev.multi_round_reviews.saturating_add(1);
                }
            }
        }
    }

    let mut matrix: Vec<ModelLaneRow> = matrix_map
        .into_iter()
        .map(|((impl_model, lane), mut acc)| ModelLaneRow {
            impl_model,
            lane,
            deliveries: acc.deliveries,
            reviewed: acc.reviewed,
            waived: acc.waived,
            first_round_accepts: acc.first_round_accepts,
            median_review_rounds: median_u32(&mut acc.rounds),
            first_round_accept_rate: share_ratio(acc.first_round_accepts, acc.rounds_recorded),
            median_test_to_prod_ratio: median_f64(&mut acc.test_to_prod_ratios),
            deliveries_reverted: acc.reverted,
            deliveries_reworked: acc.reworked,
            rework_is_approximate: true,
            insufficient_data: acc.deliveries < MIN_SAMPLES,
        })
        .collect();
    matrix.sort_by(|a, b| {
        (
            Reverse(a.deliveries),
            a.impl_model.is_none(),
            a.impl_model.as_deref(),
            a.lane.as_str(),
        )
            .cmp(&(
                Reverse(b.deliveries),
                b.impl_model.is_none(),
                b.impl_model.as_deref(),
                b.lane.as_str(),
            ))
    });

    let mut reviewers: Vec<ReviewerEffectiveness> = reviewer_map
        .into_iter()
        .map(|(reviewer_model, acc)| ReviewerEffectiveness {
            reviewer_model,
            reviews: acc.reviews,
            first_round_accepts: acc.first_round_accepts,
            multi_round_reviews: acc.multi_round_reviews,
            first_round_accept_rate: share_ratio(acc.first_round_accepts, acc.rounds_recorded),
            multi_round_rate: share_ratio(acc.multi_round_reviews, acc.rounds_recorded),
            insufficient_data: acc.reviews < MIN_SAMPLES,
        })
        .collect();
    reviewers.sort_by(|a, b| {
        (Reverse(a.reviews), a.reviewer_model.as_str())
            .cmp(&(Reverse(b.reviews), b.reviewer_model.as_str()))
    });

    let insufficient_data = deliveries < MIN_SAMPLES;
    let tooling_share = share_ratio(tooling_deliveries, deliveries);
    let mut alerts = Vec::new();
    if !insufficient_data
        && let Some(share) = tooling_share
        && share > TOOLING_SHARE_THRESHOLD
    {
        alerts.push(RetroAlert::ToolingShareHigh {
            share,
            threshold: TOOLING_SHARE_THRESHOLD,
        });
    }

    RetroReport {
        window: StatsWindow {
            days,
            since_unix,
            until_unix: now_unix,
        },
        deliveries,
        insufficient_data,
        tooling_deliveries,
        tooling_share,
        matrix,
        reviewers,
        alerts,
    }
}
