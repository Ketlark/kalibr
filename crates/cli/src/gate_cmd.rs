use std::path::Path;
use std::process::ExitCode;

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::gate::{DEFAULT_TAIL_BYTES, GateOutput, run_gate};

use crate::output::{Envelope, write_err_line, write_json};

/// Capture the gate's output for `--json` (it must not pollute stdout), else show it live.
pub fn gate_output(json: bool) -> GateOutput {
    if json {
        GateOutput::Capture {
            tail_bytes: DEFAULT_TAIL_BYTES,
        }
    } else {
        GateOutput::Inherit
    }
}

pub fn gate(repo: &Path, json: bool, base: Option<&str>) -> Result<ExitCode> {
    let config = ProjectConfig::load(repo)?;
    let report = run_gate(repo, &config, base, gate_output(json))?;

    if json {
        write_json(&Envelope::ok(&report));
    } else {
        let ms = report.duration_ms;
        write_err_line(&match (report.passed, report.exit_code) {
            (true, _) => format!("gate passed in {ms} ms"),
            (false, Some(code)) => format!("gate FAILED (exit {code}) in {ms} ms"),
            (false, None) => format!("gate FAILED (signal) in {ms} ms"),
        });
    }

    Ok(if report.passed {
        ExitCode::SUCCESS
    } else {
        let code = report.exit_code.and_then(|c| u8::try_from(c).ok());
        ExitCode::from(code.filter(|&c| c != 0).unwrap_or(1))
    })
}
