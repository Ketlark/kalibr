use std::path::Path;
use std::process::ExitCode;

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::metrics::{RetroAlert, RetroReport, compute_retro, now_unix};

use crate::output::{Envelope, write_json, write_line};
use crate::stats_cmd::{format_rounds, plural};

pub fn retro(repo: &Path, json: bool, days: u32) -> Result<ExitCode> {
    let config = ProjectConfig::load(repo)?;
    let report = compute_retro(repo, &config, days, now_unix())?;
    if json {
        let _ = write_json(&Envelope::ok(&report));
    } else {
        print_report(&report);
    }
    Ok(ExitCode::SUCCESS)
}

fn print_report(report: &RetroReport) {
    let share = report
        .tooling_share
        .map_or_else(|| "-".to_string(), |s| format!("{:.1}%", s * 100.0));
    let _ = write_line(&format!(
        "retro (last {} {}): {} {} (tooling: {}/{}, {})",
        report.window.days,
        plural(report.window.days, "day", "days"),
        report.deliveries,
        plural(report.deliveries, "delivery", "deliveries"),
        report.tooling_deliveries,
        report.deliveries,
        share,
    ));
    if report.insufficient_data {
        let _ = write_line("status: insufficient_data (< 5 deliveries in window)");
    }
    if report.deliveries == 0 {
        return;
    }

    if !report.alerts.is_empty() {
        let _ = write_line("");
        let _ = write_line("alerts:");
        for alert in &report.alerts {
            match alert {
                RetroAlert::ToolingShareHigh { share, threshold } => {
                    let _ = write_line(&format!(
                        "  tooling_share_high: {:.1}% exceeds {:.1}% threshold",
                        share * 100.0,
                        threshold * 100.0
                    ));
                }
            }
        }
    }

    if !report.matrix.is_empty() {
        let _ = write_line("");
        let _ = write_line("model x lane:");
        let _ = write_line(&format!(
            "  {:<24} {:<12} {:>4} {:>6} {:>6} {:>7} {:>4} {:>4} {}",
            "model", "lane", "del", "med-r", "1st", "med-t/p", "rev", "rwk~", "note"
        ));
        for row in &report.matrix {
            let model = row.impl_model.as_deref().unwrap_or("(unrecorded)");
            let med_r = row
                .median_review_rounds
                .map_or_else(|| "-".to_string(), format_rounds);
            let accept = format_pct(row.first_round_accept_rate);
            let med_tp = row
                .median_test_to_prod_ratio
                .map_or_else(|| "-".to_string(), |r| format!("{r:.2}"));
            let note = if row.insufficient_data {
                "insufficient_data"
            } else {
                ""
            };
            let _ = write_line(&format!(
                "  {:<24} {:<12} {:>4} {:>6} {:>6} {:>7} {:>4} {:>4} {}",
                model,
                row.lane,
                row.deliveries,
                med_r,
                accept,
                med_tp,
                row.deliveries_reverted,
                row.deliveries_reworked,
                note
            ));
        }
    }

    if !report.reviewers.is_empty() {
        let _ = write_line("");
        let _ = write_line("review effectiveness:");
        let _ = write_line(&format!(
            "  {:<24} {:>4} {:>6} {:>6} {}",
            "reviewer", "rev", "1st", ">1r", "note"
        ));
        for rev in &report.reviewers {
            let note = if rev.insufficient_data {
                "insufficient_data"
            } else {
                ""
            };
            let _ = write_line(&format!(
                "  {:<24} {:>4} {:>6} {:>6} {}",
                rev.reviewer_model,
                rev.reviews,
                format_pct(rev.first_round_accept_rate),
                format_pct(rev.multi_round_rate),
                note,
            ));
        }
    }
}

fn format_pct(rate: Option<f64>) -> String {
    rate.map_or_else(|| "-".to_string(), |r| format!("{:.0}%", r * 100.0))
}
