//! Tool execution: each tool is one `kalibr-core` call returning the same report type as the
//! matching `--json` command, so a tool's payload is that command's `data`.

use std::path::Path;

use kalibr_core::check::run_check;
use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::finish::{FinishRequest, finish};
use kalibr_core::gate::{DEFAULT_TAIL_BYTES, GateOutput, run_gate};
use kalibr_core::metrics::{
    DEFAULT_RETRO_DAYS, DEFAULT_STATS_DAYS, compute_retro, compute_stats, now_unix,
};
use kalibr_core::review::{ReviewInput, check_review_policy, record_review};
use serde::Serialize;
use serde_json::Value;

use super::tools::ToolCall;
use crate::output::Envelope;
use crate::work_items_cmd::{ReadyData, load_board};

/// What a tool call produced: a JSON payload, and whether it is a failure.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub payload: Value,
    pub is_error: bool,
}

impl ToolOutput {
    /// A computed report. `is_error` marks a report that says "failed" (a failing gate, a
    /// failed finish step): the payload is still the report, exactly as `--json` prints it.
    fn report<T: Serialize>(report: &T, is_error: bool) -> Self {
        match serde_json::to_value(report) {
            Ok(payload) => Self { payload, is_error },
            Err(err) => Self::error(format!("cannot serialize the result: {err}")),
        }
    }

    /// A failure with no report: the `ok: false` envelope the CLI prints under `--json`.
    pub fn error(message: impl Into<String>) -> Self {
        let envelope = Envelope::err(message);
        Self {
            payload: serde_json::to_value(&envelope).unwrap_or(Value::Null),
            is_error: true,
        }
    }
}

/// Run a validated call against `repo`. Never panics and never writes to stdout: the gate runs
/// with captured output and every failure becomes an `isError` payload.
pub fn execute(repo: &Path, call: ToolCall) -> ToolOutput {
    run(repo, call).unwrap_or_else(|err| ToolOutput::error(err.to_string()))
}

fn run(repo: &Path, call: ToolCall) -> Result<ToolOutput> {
    Ok(match call {
        ToolCall::ListReadyItems => {
            let items = load_board(repo)?.ready();
            ToolOutput::report(&ReadyData { items }, false)
        }
        ToolCall::Board => ToolOutput::report(&load_board(repo)?, false),
        ToolCall::ShowItem(args) => ToolOutput::report(&load_board(repo)?.get(&args.id)?, false),
        ToolCall::Check => {
            let report = run_check(repo)?;
            ToolOutput::report(&report, !report.ok)
        }
        ToolCall::RunGate(args) => {
            let config = ProjectConfig::load(repo)?;
            let output = GateOutput::Capture {
                tail_bytes: DEFAULT_TAIL_BYTES,
            };
            let report = run_gate(repo, &config, args.base.as_deref(), output)?;
            ToolOutput::report(&report, !report.passed)
        }
        ToolCall::ReviewStatus(args) => {
            let config = ProjectConfig::load(repo)?;
            let report = check_review_policy(repo, &config, &args.id, args.base.as_deref())?;
            ToolOutput::report(&report, false)
        }
        ToolCall::ReviewRecord(args) => {
            let config = ProjectConfig::load(repo)?;
            let input = ReviewInput {
                impl_model: args.impl_model,
                impl_thinking: args.impl_thinking,
                reviewer_model: args.reviewer_model,
                reviewer_thinking: args.reviewer_thinking,
                verdict: args.verdict,
                rounds: args.rounds.unwrap_or(1),
                summary: args.summary.unwrap_or_default(),
                issues: args.issues.unwrap_or_default(),
            };
            let report = record_review(repo, &config, &args.id, input, args.base.as_deref())?;
            ToolOutput::report(&report, false)
        }
        ToolCall::FinishItem(args) => {
            let config = ProjectConfig::load(repo)?;
            let request = FinishRequest {
                work_item_id: &args.id,
                message: &args.message,
                dry_run: args.dry_run.unwrap_or(false),
            };
            let output = GateOutput::Capture {
                tail_bytes: DEFAULT_TAIL_BYTES,
            };
            let report = finish(repo, &config, &request, output)?;
            ToolOutput::report(&report, !report.success)
        }
        ToolCall::DeliveryStats(args) => {
            let config = ProjectConfig::load(repo)?;
            let days = args.days.unwrap_or(DEFAULT_STATS_DAYS);
            let report = compute_stats(repo, &config, days, now_unix())?;
            ToolOutput::report(&report, false)
        }
        ToolCall::DeliveryRetro(args) => {
            let config = ProjectConfig::load(repo)?;
            let days = args.days.unwrap_or(DEFAULT_RETRO_DAYS);
            let report = compute_retro(repo, &config, days, now_unix())?;
            ToolOutput::report(&report, false)
        }
    })
}
