use std::path::Path;
use std::process::ExitCode;

use kalibr_core::check::{CheckFinding, run_check, run_check_since};
use kalibr_core::error::Result;

use crate::output::{Envelope, write_json, write_line};

pub fn check(repo: &Path, json: bool, since: Option<&str>) -> Result<ExitCode> {
    let report = match since {
        Some(rev) => run_check_since(repo, rev)?,
        None => run_check(repo)?,
    };

    if json {
        let _ = write_json(&Envelope::ok(&report));
    } else {
        for finding in &report.findings {
            let _ = write_line(&format_finding(finding));
        }
        let status = if report.ok { "passed" } else { "FAILED" };
        let _ = write_line(&format!(
            "check {status}: {}, {}",
            plural(report.errors, "error"),
            plural(report.warnings, "warning")
        ));
    }

    if report.ok {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

fn format_finding(finding: &CheckFinding) -> String {
    let base = format!(
        "{} {} {}: {}",
        finding.severity.as_str(),
        finding.code,
        finding.subject,
        finding.message
    );
    match &finding.fix_hint {
        Some(hint) => format!("{base} (hint: {hint})"),
        None => base,
    }
}

fn plural(count: u32, singular: &str) -> String {
    if count == 1 {
        format!("{count} {singular}")
    } else {
        format!("{count} {singular}s")
    }
}
