//! Outcome-only delivery metrics read strictly from Git trailers and `--numstat`.
//!
//! Git collection (`collect_deliveries`, `compute_stats`, `compute_retro`) lives here; pure
//! path classification and aggregation live in `aggregate.rs` and `retro.rs`.

mod aggregate;
mod retro;
mod rework;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::{Error, Result};
use crate::git::{
    ensure_worktree_root, is_valid_trailer_token, query_commit_log, query_delivery_log,
    read_git_blobs,
};
use crate::work_item::{parse_work_item, portable_path, work_items_dir_problem};

pub use aggregate::{
    LineCounts, aggregate_stats, classify_numstat, is_test_path, is_work_item_path, median_f64,
    median_u32, share_ratio, test_to_prod_ratio, window_start,
};
pub use retro::{
    DEFAULT_RETRO_DAYS, MIN_SAMPLES, ModelLaneRow, RetroAlert, RetroReport, ReviewerEffectiveness,
    TOOLING_LANE, TOOLING_SHARE_THRESHOLD, aggregate_retro,
};
pub use rework::{REWORK_DAYS, ReworkOutcome, find_rework, is_fix_subject, rework_deadline};

/// Default lookback window for `kalibr stats` and MCP `delivery_stats`.
pub const DEFAULT_STATS_DAYS: u32 = 14;

/// Lane fallback when the deleted work-item fiche is missing or unparseable.
pub const UNKNOWN_LANE: &str = "unknown";

#[derive(Debug, Error)]
pub enum MetricsError {
    #[error("`days` must be at least 1")]
    InvalidDays,
}

/// Outcome-only telemetry record reconstructed from a delivery commit's Git trailers,
/// `--numstat` churn, and deleted work-item fiche.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub commit: String,
    pub delivered_at_unix: u64,
    pub work_item: String,
    pub lane: String,
    pub impl_model: Option<String>,
    #[serde(default)]
    pub impl_thinking: Option<String>,
    pub reviewer_model: Option<String>,
    #[serde(default)]
    pub reviewer_thinking: Option<String>,
    pub review_rounds: Option<u32>,
    #[serde(default)]
    pub review_issues: Vec<String>,
    /// The `Review-Waived` reason; the delivery counts as waived.
    #[serde(default)]
    pub review_waived: Option<String>,
    pub prod_lines_added: u32,
    pub prod_lines_deleted: u32,
    pub test_lines_added: u32,
    pub test_lines_deleted: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatsWindow {
    pub days: u32,
    pub since_unix: u64,
    pub until_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelStats {
    /// Implementer model identifier, or `None` (`null` in JSON) for deliveries without review
    /// trailers.
    pub model: Option<String>,
    pub deliveries: u32,
    pub reviewed: u32,
    /// Deliveries whose required review was waived (`Review-Waived`): neither reviewed nor
    /// unreviewed.
    pub waived: u32,
    pub first_round_accepts: u32,
    /// Median `review_rounds` among reviewed deliveries, or `None` when none carry rounds.
    pub median_review_rounds: Option<f64>,
    pub prod_lines_added: u64,
    pub prod_lines_deleted: u64,
    pub test_lines_added: u64,
    pub test_lines_deleted: u64,
    /// `test_lines_added / prod_lines_added`, or `None` when `prod_lines_added == 0`.
    pub test_to_prod_ratio: Option<f64>,
    /// Count of deliveries carrying each `Review-Issues` category for this implementer model.
    pub review_issues: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LaneStats {
    pub lane: String,
    pub deliveries: u32,
    pub prod_lines_added: u64,
    pub prod_lines_deleted: u64,
    pub test_lines_added: u64,
    pub test_lines_deleted: u64,
    /// `test_lines_added / prod_lines_added`, or `None` when `prod_lines_added == 0`.
    pub test_to_prod_ratio: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewerStats {
    pub model: String,
    pub reviews: u32,
    pub first_round_accepts: u32,
}

/// A [`ModelStats`] row split by implementer thinking level (`null` when unrecorded).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelThinkingStats {
    pub thinking: Option<String>,
    #[serde(flatten)]
    pub stats: ModelStats,
}

/// A [`ReviewerStats`] row split by reviewer thinking level (`null` when unrecorded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewerThinkingStats {
    pub thinking: Option<String>,
    #[serde(flatten)]
    pub stats: ReviewerStats,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatsReport {
    pub window: StatsWindow,
    pub deliveries: u32,
    pub by_model: Vec<ModelStats>,
    pub by_model_thinking: Vec<ModelThinkingStats>,
    pub by_lane: Vec<LaneStats>,
    pub by_reviewer: Vec<ReviewerStats>,
    pub by_reviewer_thinking: Vec<ReviewerThinkingStats>,
}

/// Current wall-clock time as Unix seconds (for CLI/MCP callers; tests inject a fixed timestamp).
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Read all delivery records from non-merge commits reachable from `HEAD` within the last `days`
/// days ending at `now_unix` (committer date). Reused by both `stats` and `retro`.
pub fn collect_deliveries(
    repo_root: &Path,
    config: &ProjectConfig,
    days: u32,
    now_unix: u64,
) -> Result<Vec<DeliveryRecord>> {
    collect_deliveries_at_root(repo_root, config, days, now_unix).map(|(_, records)| records)
}

/// [`collect_deliveries`] that also returns the resolved worktree root, so callers needing a
/// second Git query do not resolve it twice.
fn collect_deliveries_at_root(
    repo_root: &Path,
    config: &ProjectConfig,
    days: u32,
    now_unix: u64,
) -> Result<(PathBuf, Vec<DeliveryRecord>)> {
    if days == 0 {
        return Err(MetricsError::InvalidDays.into());
    }
    let invalid = |message: String| Error::InvalidConfig {
        path: repo_root.join(CONFIG_FILE_NAME),
        message,
    };
    if !is_valid_trailer_token(&config.trailer) {
        return Err(invalid(format!(
            "`trailer` must match ^[A-Za-z0-9][A-Za-z0-9-]*$, got `{}`",
            config.trailer
        )));
    }
    if let Some(problem) = work_items_dir_problem(&config.work_items_dir) {
        return Err(invalid(problem));
    }

    let top = ensure_worktree_root(repo_root)?;
    let since_unix = window_start(days, now_unix);
    let entries = query_delivery_log(&top, &config.trailer, since_unix, now_unix)?;
    if entries.is_empty() {
        return Ok((top, Vec::new()));
    }

    let work_items_dir = portable_path(Path::new(&config.work_items_dir));
    let specs: Vec<String> = entries
        .iter()
        .map(|entry| {
            let id = entry.work_items.first().map(String::as_str).unwrap_or("");
            format!("{}^:{work_items_dir}/{id}.md", entry.oid)
        })
        .collect();
    let blobs = read_git_blobs(&top, &specs)?;

    let mut records = Vec::with_capacity(entries.len());
    for (entry, blob) in entries.into_iter().zip(blobs) {
        let Some(work_item) = entry.work_items.into_iter().next() else {
            continue;
        };
        let fiche_path = format!("{work_items_dir}/{work_item}.md");
        let lane = lane_from_fiche_blob(&fiche_path, blob.as_deref());
        let counts = classify_numstat(&entry.numstat, &work_items_dir);
        records.push(DeliveryRecord {
            commit: entry.oid,
            delivered_at_unix: entry.committed_at_unix,
            work_item,
            lane,
            impl_model: entry.impl_model,
            impl_thinking: entry.impl_thinking,
            reviewer_model: entry.reviewer_model,
            reviewer_thinking: entry.reviewer_thinking,
            review_rounds: entry.review_rounds,
            review_issues: entry.review_issues,
            review_waived: entry.review_waived,
            prod_lines_added: counts.prod_added,
            prod_lines_deleted: counts.prod_deleted,
            test_lines_added: counts.test_added,
            test_lines_deleted: counts.test_deleted,
        });
    }
    Ok((top, records))
}

/// Collect deliveries for the window `[now_unix - days * 86400, now_unix]` and aggregate them into
/// a [`StatsReport`].
pub fn compute_stats(
    repo_root: &Path,
    config: &ProjectConfig,
    days: u32,
    now_unix: u64,
) -> Result<StatsReport> {
    let records = collect_deliveries(repo_root, config, days, now_unix)?;
    Ok(aggregate_stats(&records, days, now_unix))
}

/// Collect deliveries for the window `[now_unix - days * 86400, now_unix]` and compute steering
/// signals into a [`RetroReport`]. Reuses the [`collect_deliveries`] query plus one extra
/// `git log` over the window plus [`REWORK_DAYS`] days for the rework signals (skipped when the
/// window holds no delivery).
pub fn compute_retro(
    repo_root: &Path,
    config: &ProjectConfig,
    days: u32,
    now_unix: u64,
) -> Result<RetroReport> {
    let (top, records) = collect_deliveries_at_root(repo_root, config, days, now_unix)?;
    let rework = if records.is_empty() {
        BTreeMap::new()
    } else {
        let since_unix = window_start(days, now_unix);
        let until_unix = rework_deadline(now_unix);
        let commits = query_commit_log(&top, since_unix, until_unix)?;
        let work_items_dir = portable_path(Path::new(&config.work_items_dir));
        find_rework(&records, &commits, &work_items_dir)
    };
    Ok(aggregate_retro(&records, &rework, days, now_unix))
}

fn lane_from_fiche_blob(path: &str, blob: Option<&[u8]>) -> String {
    let Some(raw) = blob.and_then(|bytes| std::str::from_utf8(bytes).ok()) else {
        return UNKNOWN_LANE.to_string();
    };
    match parse_work_item(Path::new(path), raw) {
        Ok((meta, _)) if !meta.lane.trim().is_empty() => meta.lane,
        _ => UNKNOWN_LANE.to_string(),
    }
}
