use std::path::Path;
use std::process::ExitCode;

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::metrics::{RetroReport, compute_retro, now_unix};

use crate::output::{Envelope, write_json, write_line};
use crate::stats_cmd::{format_rounds, plural};

pub fn retro(repo: &Path, json: bool, days: u32) -> Result<ExitCode> {
    let config = ProjectConfig::load(repo)?;
    let report = compute_retro(repo, &config, days, now_unix())?;
    if json {
        write_json(&Envelope::ok(&report));
    } else {
        print_report(&report);
    }
    Ok(ExitCode::SUCCESS)
}

fn print_report(report: &RetroReport) {
    write_line(&format!(
        "retro (last {} {}): {} {}",
        report.window.days,
        plural(report.window.days, "day", "days"),
        report.deliveries,
        plural(report.deliveries, "delivery", "deliveries"),
    ));
    if report.insufficient_data {
        write_line("status: insufficient_data (< 5 deliveries in window)");
    }
    if report.deliveries == 0 {
        return;
    }

    if !report.matrix.is_empty() {
        write_line("");
        write_line("model x lane:");
        write_line(&format!(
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
            write_line(&format!(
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

    if !report.reviewer_rounds.is_empty() {
        write_line("");
        write_line("review rounds by reviewer:");
        write_line(&format!(
            "  {:<24} {:>4} {:>4} {:>6} {:>6} {}",
            "reviewer", "rev", "rec", "1st", ">1r", "note"
        ));
        for rev in &report.reviewer_rounds {
            let note = if rev.insufficient_data {
                "insufficient_data"
            } else {
                ""
            };
            write_line(&format!(
                "  {:<24} {:>4} {:>4} {:>6} {:>6} {}",
                rev.reviewer_model,
                rev.reviews,
                rev.rounds_recorded,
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
