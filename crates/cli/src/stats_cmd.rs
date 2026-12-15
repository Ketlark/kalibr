use std::path::Path;
use std::process::ExitCode;

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::metrics::{ModelStats, ReviewerStats, StatsReport, compute_stats, now_unix};

use crate::output::{Envelope, write_json, write_line};

pub fn stats(repo: &Path, json: bool, days: u32) -> Result<ExitCode> {
    let config = ProjectConfig::load(repo)?;
    let report = compute_stats(repo, &config, days, now_unix())?;
    if json {
        let _ = write_json(&Envelope::ok(&report));
    } else {
        print_report(&report);
    }
    Ok(ExitCode::SUCCESS)
}

fn print_report(report: &StatsReport) {
    let _ = write_line(&format!(
        "delivery stats (last {} {}): {} {}",
        report.window.days,
        plural(report.window.days, "day", "days"),
        report.deliveries,
        plural(report.deliveries, "delivery", "deliveries"),
    ));
    if report.deliveries == 0 {
        return;
    }

    if !report.by_model.is_empty() {
        let _ = write_line("");
        let _ = write_line("by model:");
        let _ = write_line(&model_header());
        for row in &report.by_model {
            let name = row.model.as_deref().unwrap_or("(unrecorded)");
            let _ = write_line(&model_line(name, row));
        }
    }
    if has_level(report.by_model_thinking.iter().map(|r| &r.thinking)) {
        let _ = write_line("");
        let _ = write_line("by model and thinking level:");
        let _ = write_line(&model_header());
        for row in &report.by_model_thinking {
            let label = format_model_label(row.stats.model.as_deref(), row.thinking.as_deref());
            let _ = write_line(&model_line(&label, &row.stats));
        }
    }

    if !report.by_lane.is_empty() {
        let _ = write_line("");
        let _ = write_line("by lane:");
        let _ = write_line(&format!(
            "  {:<16} {:>4} {:>13} {:>13} {:>6}",
            "lane", "del", "prod(+/-)", "test(+/-)", "t/p"
        ));
        for row in &report.by_lane {
            let prod = format!("+{}/-{}", row.prod_lines_added, row.prod_lines_deleted);
            let test = format!("+{}/-{}", row.test_lines_added, row.test_lines_deleted);
            let ratio = row
                .test_to_prod_ratio
                .map_or_else(|| "-".to_string(), |r| format!("{r:.2}"));
            let _ = write_line(&format!(
                "  {:<16} {:>4} {:>13} {:>13} {:>6}",
                row.lane, row.deliveries, prod, test, ratio
            ));
        }
    }

    if !report.by_reviewer.is_empty() {
        let _ = write_line("");
        let _ = write_line("by reviewer:");
        let _ = write_line(&reviewer_header());
        for row in &report.by_reviewer {
            let _ = write_line(&reviewer_line(&row.model, row));
        }
    }
    if has_level(report.by_reviewer_thinking.iter().map(|r| &r.thinking)) {
        let _ = write_line("");
        let _ = write_line("by reviewer and thinking level:");
        let _ = write_line(&reviewer_header());
        for row in &report.by_reviewer_thinking {
            let label = format_model_label(Some(&row.stats.model), row.thinking.as_deref());
            let _ = write_line(&reviewer_line(&label, &row.stats));
        }
    }
}

/// `true` when any row carries a thinking level (otherwise the detail table would only repeat
/// the model table).
fn has_level<'a>(mut levels: impl Iterator<Item = &'a Option<String>>) -> bool {
    levels.any(Option::is_some)
}

fn model_header() -> String {
    format!(
        "  {:<24} {:>4} {:>4} {:>4} {:>6} {:>13} {:>13} {:>6}  {}",
        "model", "del", "rev", "1st", "med-r", "prod(+/-)", "test(+/-)", "t/p", "issues"
    )
}

fn model_line(name: &str, row: &ModelStats) -> String {
    let med = row
        .median_review_rounds
        .map_or_else(|| "-".to_string(), format_rounds);
    let prod = format!("+{}/-{}", row.prod_lines_added, row.prod_lines_deleted);
    let test = format!("+{}/-{}", row.test_lines_added, row.test_lines_deleted);
    let ratio = row
        .test_to_prod_ratio
        .map_or_else(|| "-".to_string(), |r| format!("{r:.2}"));
    let issues = if row.review_issues.is_empty() {
        "-".to_string()
    } else {
        row.review_issues
            .iter()
            .map(|(k, v)| format!("{k}:{v}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "  {:<24} {:>4} {:>4} {:>4} {:>6} {:>13} {:>13} {:>6}  {}",
        name, row.deliveries, row.reviewed, row.first_round_accepts, med, prod, test, ratio, issues
    )
}

fn reviewer_header() -> String {
    format!("  {:<24} {:>4} {:>4}", "reviewer", "rev", "1st")
}

fn reviewer_line(name: &str, row: &ReviewerStats) -> String {
    format!(
        "  {:<24} {:>4} {:>4}",
        name, row.reviews, row.first_round_accepts
    )
}

pub(crate) fn format_model_label(model: Option<&str>, thinking: Option<&str>) -> String {
    let base = model.unwrap_or("(unrecorded)");
    match thinking {
        Some(level) => format!("{base}@{level}"),
        None => base.to_string(),
    }
}

pub(crate) fn format_rounds(val: f64) -> String {
    if (val - val.trunc()).abs() < f64::EPSILON {
        format!("{val:.0}")
    } else {
        format!("{val:.1}")
    }
}

pub(crate) fn plural<'a>(count: u32, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}
