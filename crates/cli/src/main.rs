mod check_cmd;
mod finish_cmd;
mod gate_cmd;
mod output;
mod review_cmd;
mod work_items_cmd;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use kalibr_core::config::ProjectConfig;
use kalibr_core::error::{Error, Result};

use crate::output::{Envelope, output_failed, wants_json, write_err_line, write_json, write_line};

#[derive(Debug, Parser)]
#[command(
    name = "kalibr",
    version,
    about = "Git-native, model-agnostic delivery engine (work items, gates, cross-review, atomic finish, metrics)."
)]
struct Cli {
    /// Repository root directory (defaults to current working directory).
    #[arg(long, global = true, default_value = ".")]
    repo: PathBuf,

    /// Emit stable versioned JSON output for adapters, scripts and CI.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Initialize `.delivery.toml` and the work-items directory in a repository.
    Init {
        /// Overwrite an existing `.delivery.toml`.
        #[arg(long)]
        force: bool,
    },
    /// Show the parsed project delivery contract (`.delivery.toml`).
    Config,
    /// Run read-only repository health and delivery contract checks.
    Check,
    /// List ready work items (dependencies satisfied, not yet delivered).
    Ready,
    /// Show the full work-item board grouped by priority and state.
    Board,
    /// Show details of one work item by ID.
    Show { id: String },
    /// Run the repository quality gate configured in `.delivery.toml`.
    Gate {
        /// Override base ref passed to `{{base}}`.
        #[arg(long)]
        base: Option<String>,
    },
    /// Record and inspect deterministic cross-family review receipts.
    Review {
        #[command(subcommand)]
        action: review_cmd::ReviewAction,
    },
    /// Run the gate and the review check, then close the work item with a Git trailer and integrate it.
    Finish {
        id: String,
        /// Conventional Commit message (`<type>(<scope>): <subject>`); repeat `-m` for body paragraphs.
        #[arg(short = 'm', long = "message", required = true)]
        message: Vec<String>,
        /// Run the read-only checks (pre-flight, review, behind count) and report the plan.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show empirical delivery metrics (throughput, per-model success/speed, review verdicts, diff ratio).
    Stats {
        #[arg(long, default_value_t = 14)]
        days: u32,
    },
    /// Start the synchronous JSON-RPC stdio MCP server for AI coding agents.
    Mcp,
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => return usage_error(&err),
    };
    let code = match run(&cli) {
        Ok(code) => code,
        Err(err) => {
            if cli.json {
                let _ = write_json(&Envelope::err(err.to_string()));
            } else {
                let _ = write_err_line(&format!("error: {err}"));
            }
            ExitCode::FAILURE
        }
    };
    if output_failed() {
        // The caller never received the result: report it and override any other exit code.
        let _ = write_err_line("error: failed to write output to stdout");
        return ExitCode::FAILURE;
    }
    code
}

/// Report a clap parse error. Help and version keep clap's behaviour. Other errors become a
/// single `ok: false` envelope on stdout when `--json` was requested, else clap's stderr output.
fn usage_error(err: &clap::Error) -> ExitCode {
    use clap::error::ErrorKind;

    let passthrough = matches!(
        err.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    );
    if passthrough || !wants_json(std::env::args_os()) {
        err.exit();
    }
    let _ = write_json(&Envelope::err(err.render().to_string().trim()));
    if output_failed() {
        let _ = write_err_line("error: failed to write output to stdout");
        return ExitCode::FAILURE;
    }
    ExitCode::from(2)
}

fn run(cli: &Cli) -> Result<ExitCode> {
    match &cli.command {
        Command::Init { force } => {
            let report = ProjectConfig::init_in(&cli.repo, *force)?;
            if cli.json {
                let _ = write_json(&Envelope::ok(&report));
            } else {
                let _ = write_line(&format!(
                    "initialized {} and {}",
                    report.config_path.display(),
                    report.work_items_path.display()
                ));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Config => {
            let cfg = ProjectConfig::load(&cli.repo)?;
            if cli.json {
                let _ = write_json(&Envelope::ok(&cfg));
            } else {
                let _ = write_line(&format!(
                    "work_items_dir={} trailer={} base_branch={} finish_mode={:?}",
                    cfg.work_items_dir, cfg.trailer, cfg.base_branch, cfg.finish_mode
                ));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Check => check_cmd::check(&cli.repo, cli.json),
        Command::Ready => work_items_cmd::ready(&cli.repo, cli.json).map(|()| ExitCode::SUCCESS),
        Command::Board => work_items_cmd::board(&cli.repo, cli.json).map(|()| ExitCode::SUCCESS),
        Command::Show { id } => {
            work_items_cmd::show(&cli.repo, cli.json, id).map(|()| ExitCode::SUCCESS)
        }
        Command::Gate { base } => gate_cmd::gate(&cli.repo, cli.json, base.as_deref()),
        Command::Review { action } => review_cmd::review(&cli.repo, cli.json, action),
        Command::Finish {
            id,
            message,
            dry_run,
        } => finish_cmd::finish(&cli.repo, cli.json, id, message, *dry_run),
        Command::Stats { .. } => Err(not_implemented("stats", "CORE-METRICS-LEDGER")),
        Command::Mcp => Err(not_implemented("mcp", "CLI-MCP-SERVER")),
    }
}

fn not_implemented(command: &str, work_item: &str) -> Error {
    Error::NotImplemented {
        command: command.to_string(),
        work_item: work_item.to_string(),
    }
}
