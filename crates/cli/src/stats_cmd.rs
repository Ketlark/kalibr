use std::path::Path;
use std::process::ExitCode;

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::metrics::{StatsReport, compute_stats, now_unix};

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
        let _ = write_line(&format!(
            "  {:<24} {:>4} {:>4} {:>4} {:>6} {:>13} {:>13} {:>6}  {}",
            "model", "del", "rev", "1st", "med-r", "prod(+/-)", "test(+/-)", "t/p", "issues"
        ));
        for row in &report.by_model {
            let name = row.model.as_deref().unwrap_or("(unrecorded)");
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
            let _ = write_line(&format!(
                "  {:<24} {:>4} {:>4} {:>4} {:>6} {:>13} {:>13} {:>6}  {}",
                name,
                row.deliveries,
                row.reviewed,
                row.first_round_accepts,
                med,
                prod,
                test,
                ratio,
                issues
            ));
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
        let _ = write_line(&format!("  {:<24} {:>4} {:>4}", "reviewer", "rev", "1st"));
        for row in &report.by_reviewer {
            let _ = write_line(&format!(
                "  {:<24} {:>4} {:>4}",
                row.model, row.reviews, row.first_round_accepts
            ));
        }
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
