use std::path::Path;
use std::process::ExitCode;

use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::gate::{DEFAULT_TAIL_BYTES, GateOutput, run_gate};

use crate::output::{Envelope, write_err_line, write_json};

pub fn gate(repo: &Path, json: bool, base: Option<&str>) -> Result<ExitCode> {
    let config = ProjectConfig::load(repo)?;
    let output = if json {
        GateOutput::Capture {
            tail_bytes: DEFAULT_TAIL_BYTES,
        }
    } else {
        GateOutput::Inherit
    };

    let report = run_gate(repo, &config, base, output)?;

    if json {
        let _ = write_json(&Envelope::ok(&report));
    } else {
        let summary = if report.passed {
            format!("gate passed in {} ms", report.duration_ms)
        } else if let Some(code) = report.exit_code {
            format!("gate FAILED (exit {code}) in {} ms", report.duration_ms)
        } else {
            format!("gate FAILED (signal) in {} ms", report.duration_ms)
        };
        let _ = write_err_line(&summary);
    }

    let exit_code = if report.passed {
        ExitCode::SUCCESS
    } else {
        let code = match report.exit_code {
            Some(c) if (1..=255).contains(&c) => u8::try_from(c).unwrap_or(1),
            _ => 1,
        };
        ExitCode::from(code)
    };

    Ok(exit_code)
}
