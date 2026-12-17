//! Tool execution: each tool is one `kalibr-core` call returning the same report type as the
//! matching `--json` command, so a tool's payload is that command's `data`.

use std::path::Path;

use kalibr_core::check::run_check;
use kalibr_core::config::ProjectConfig;
use kalibr_core::finish::{FinishRequest, finish};
use kalibr_core::gate::run_gate;
use kalibr_core::metrics::{
    DEFAULT_RETRO_DAYS, DEFAULT_STATS_DAYS, compute_retro, compute_stats, now_unix,
};
use kalibr_core::review::{ReviewInput, check_review_policy, record_review};
use serde::Serialize;
use serde_json::Value;

use super::tools::ToolCall;
use crate::gate_cmd::gate_output;
use crate::output::Envelope;
use crate::work_items_cmd::{ReadyData, load_board, show_item};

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

/// The `.delivery.toml` as one call sees it: the parsed config, or why it could not be parsed.
pub type ConfigSnapshot = std::result::Result<ProjectConfig, String>;

impl From<kalibr_core::error::Error> for ToolOutput {
    fn from(err: kalibr_core::error::Error) -> Self {
        Self::error(err.to_string())
    }
}

/// Load `.delivery.toml`.
pub fn load_config(repo: &Path) -> ConfigSnapshot {
    ProjectConfig::load(repo).map_err(|err| err.to_string())
}

/// The config of one `tools/call`, read on first use and then fixed: whoever asks again (the
/// `run_gate` policy check, then its execution) sees the same snapshot, and a call that never asks
/// (`board`, `show_item`, ...) reads nothing.
pub struct CallConfig<'a> {
    load: &'a mut dyn FnMut() -> ConfigSnapshot,
    snapshot: Option<ConfigSnapshot>,
}

impl<'a> CallConfig<'a> {
    pub fn new(load: &'a mut dyn FnMut() -> ConfigSnapshot) -> Self {
        Self {
            load,
            snapshot: None,
        }
    }

    pub fn get(&mut self) -> &ConfigSnapshot {
        self.snapshot.get_or_insert_with(|| (self.load)())
    }
}

/// The call's config, or its load error as the tool's result.
fn snapshot<'c>(
    config: &'c mut CallConfig<'_>,
) -> std::result::Result<&'c ProjectConfig, ToolOutput> {
    config.get().as_ref().map_err(ToolOutput::error)
}

/// Run a validated call against `repo`. Never panics and never writes to stdout: the gate runs
/// with captured output and every failure becomes an `isError` payload.
pub fn execute(repo: &Path, call: ToolCall, config: &mut CallConfig<'_>) -> ToolOutput {
    run(repo, call, config).unwrap_or_else(|output| output)
}

fn run(
    repo: &Path,
    call: ToolCall,
    config: &mut CallConfig<'_>,
) -> std::result::Result<ToolOutput, ToolOutput> {
    Ok(match call {
        ToolCall::ListReadyItems => {
            let items = load_board(repo)?.ready();
            ToolOutput::report(&ReadyData { items }, false)
        }
        ToolCall::Board => ToolOutput::report(&load_board(repo)?, false),
        ToolCall::ShowItem(args) => ToolOutput::report(&show_item(repo, &args.id)?, false),
        ToolCall::Check => {
            let report = run_check(repo)?;
            ToolOutput::report(&report, !report.ok)
        }
        ToolCall::RunGate(args) => {
            let report = run_gate(
                repo,
                snapshot(config)?,
                args.base.as_deref(),
                gate_output(true),
            )?;
            ToolOutput::report(&report, !report.passed)
        }
        ToolCall::ReviewStatus(args) => {
            let report =
                check_review_policy(repo, snapshot(config)?, &args.id, args.base.as_deref())?;
            ToolOutput::report(&report, false)
        }
        ToolCall::ReviewRecord(args) => {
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
            let report = record_review(
                repo,
                snapshot(config)?,
                &args.id,
                input,
                args.base.as_deref(),
            )?;
            ToolOutput::report(&report, false)
        }
        ToolCall::FinishItem(args) => {
            let request = FinishRequest {
                work_item_id: &args.id,
                message: &args.message,
                dry_run: args.dry_run.unwrap_or(false),
                impl_model: args.impl_model.as_deref(),
                impl_thinking: args.impl_thinking.as_deref(),
                waive_review: args.waive_review.as_deref(),
            };
            let report = finish(repo, snapshot(config)?, &request, gate_output(true))?;
            ToolOutput::report(&report, !report.success)
        }
        ToolCall::DeliveryStats(args) => {
            let days = args.days.unwrap_or(DEFAULT_STATS_DAYS);
            let report = compute_stats(repo, snapshot(config)?, days, now_unix())?;
            ToolOutput::report(&report, false)
        }
        ToolCall::DeliveryRetro(args) => {
            let days = args.days.unwrap_or(DEFAULT_RETRO_DAYS);
            let report = compute_retro(repo, snapshot(config)?, days, now_unix())?;
            ToolOutput::report(&report, false)
        }
    })
}
