use std::path::Path;
use std::process::ExitCode;

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::finish::{FinishReport, FinishRequest, finish as run_finish};
use kalibr_core::gate::{DEFAULT_TAIL_BYTES, GateOutput};

use crate::output::{Envelope, write_err_line, write_json, write_line};

/// Exit `0` when the finish (or its dry run) succeeded, `1` when a step failed. A failed step is
/// a computed result: in `--json` mode it is still an `ok: true` envelope with
/// `data.success = false`. `Err` (an `ok: false` envelope) is reserved for problems before the
/// state machine can run: configuration, not a repository, not a worktree top-level.
pub fn finish(
    repo: &Path,
    json: bool,
    work_item_id: &str,
    messages: &[String],
    dry_run: bool,
) -> Result<ExitCode> {
    let config = ProjectConfig::load(repo)?;
    // Like `git commit -m a -m b`: every `-m` is one paragraph.
    let message = messages.join("\n\n");
    let request = FinishRequest {
        work_item_id,
        message: &message,
        dry_run,
    };
    let gate_output = if json {
        GateOutput::Capture {
            tail_bytes: DEFAULT_TAIL_BYTES,
        }
    } else {
        GateOutput::Inherit
    };
    let report = run_finish(repo, &config, &request, gate_output)?;

    if json {
        let _ = write_json(&Envelope::ok(&report));
    } else {
        print_report(&report);
    }
    Ok(if report.success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn print_report(report: &FinishReport) {
    for step in &report.steps {
        let line = match &step.detail {
            Some(detail) if !detail.is_empty() => {
                format!(
                    "{:<11} {}: {detail}",
                    step.status.as_str(),
                    step.step.as_str()
                )
            }
            _ => format!("{:<11} {}", step.status.as_str(), step.step.as_str()),
        };
        let _ = write_line(&line);
    }
    if report.success {
        let _ = write_line(&report.message);
        return;
    }
    let _ = write_err_line(&format!("error: {}", report.message));
    if let Some(hint) = &report.recovery_hint {
        let _ = write_err_line(&format!("hint: {hint}"));
    }
}
