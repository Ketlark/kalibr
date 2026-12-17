mod check_cmd;
mod finish_cmd;
mod gate_cmd;
mod mcp;
mod output;
mod retro_cmd;
mod review_cmd;
mod stats_cmd;
mod update;
mod work_items_cmd;

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use kalibr_core::config::{ProjectConfig, upsert_agents_md, workflow_text};
use kalibr_core::error::Error;
use kalibr_core::finish::FinishRequest;
use kalibr_core::metrics::{DEFAULT_RETRO_DAYS, DEFAULT_STATS_DAYS};
use kalibr_core::work_item::NewWorkItemInput;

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
        /// Write or update the kalibr workflow section in `AGENTS.md`.
        #[arg(long)]
        agents: bool,
    },
    /// Show the parsed project delivery contract (`.delivery.toml`).
    Config,
    /// Run read-only repository health and delivery contract checks.
    #[command(
        after_help = "Exit codes: 0 when no finding is an error, 1 otherwise. With --json the \
envelope is `ok: true` even on exit 1: read `data.ok` (false when a check failed)."
    )]
    Check {
        /// Audit first-parent delivery commits in `<REF>..HEAD`.
        #[arg(long, value_name = "REF")]
        since: Option<String>,
    },
    /// Scaffold a new work item Markdown file under `<work_items_dir>`.
    New {
        id: String,
        /// Short work-item title (single line).
        #[arg(long)]
        title: String,
        /// Work-item priority.
        #[arg(long, value_enum, default_value_t = work_items_cmd::CliPriority::P1)]
        priority: work_items_cmd::CliPriority,
        /// Hold the item with this reason (one non-empty line): it is never offered as ready work until the key is removed.
        #[arg(long, value_name = "REASON")]
        on_hold: Option<String>,
        /// Ordering rank within the same priority (lower comes first).
        #[arg(long, default_value_t = 0)]
        rank: u32,
        /// Workstream / lane name.
        #[arg(long, default_value = "feature")]
        lane: String,
        /// Work-item ID this item depends on (repeat for multiple dependencies).
        #[arg(long = "depends-on")]
        depends_on: Vec<String>,
    },
    /// List ready work items (dependencies satisfied, ordered by priority p0-p3; held items are excluded).
    Ready,
    /// Show the full work-item board: READY, ON HOLD, BLOCKED, DELIVERED and cycles.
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
    /// Deliver a work item in one commit: run the gate and the review check on the uncommitted working tree, commit it with the item removal and the Git trailer, then integrate.
    #[command(
        after_help = "A refusal (gate failed, review missing or stale, ...) exits 1. With --json \
it is still an `ok: true` envelope: read `data.success` (false) plus `data.reason` and \
`data.recovery_hint`. `ok: false` is reserved for problems before finish can run (bad \
configuration, not a repository)."
    )]
    Finish {
        id: String,
        /// Conventional Commit message (`<type>(<scope>): <subject>`); repeat `-m` for body paragraphs.
        #[arg(short = 'm', long = "message", required = true)]
        message: Vec<String>,
        /// Run the read-only checks (pre-flight, review) and report the plan, including `commit_paths`.
        #[arg(long)]
        dry_run: bool,
        /// Record `Impl-Model: <model>` on the delivery commit when no accepted review receipt exists (a receipt's trailers take precedence).
        #[arg(long)]
        impl_model: Option<String>,
        /// Record `Impl-Thinking: <level>` next to `--impl-model` (refused without it).
        #[arg(long)]
        impl_thinking: Option<String>,
        /// Waive a required review that has no receipt, recording `Review-Waived: <reason>` on the delivery commit (one non-empty line). Refused when a receipt exists or no review is required.
        #[arg(long, value_name = "REASON")]
        waive_review: Option<String>,
    },
    /// Show empirical delivery stats from Git trailers and numstat.
    Stats {
        /// Lookback window in days.
        #[arg(long, default_value_t = DEFAULT_STATS_DAYS)]
        days: u32,
    },
    /// Show evidence-based delivery steering signals from Git trailers and numstat.
    Retro {
        /// Lookback window in days.
        #[arg(long, default_value_t = DEFAULT_RETRO_DAYS)]
        days: u32,
    },
    /// Check for a newer kalibr release or run the installed updater.
    Update {
        /// Only check for updates without running the updater.
        #[arg(long)]
        check: bool,
    },
    /// Start the synchronous JSON-RPC stdio MCP server for AI coding agents (serves `--repo`).
    Mcp,
}

/// `config --json` payload: the parsed `.delivery.toml` plus the workflow text the binary serves.
#[derive(serde::Serialize)]
struct ConfigData<'a> {
    #[serde(flatten)]
    config: &'a ProjectConfig,
    workflow: String,
}

#[derive(Debug)]
enum CliError {
    Core(Error),
    Message(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(err) => err.fmt(f),
            Self::Message(msg) => f.write_str(msg),
        }
    }
}

impl From<Error> for CliError {
    fn from(err: Error) -> Self {
        Self::Core(err)
    }
}

impl From<String> for CliError {
    fn from(msg: String) -> Self {
        Self::Message(msg)
    }
}

/// `Cli::try_parse`, with the model families declared in the repository's `.delivery.toml`
/// appended to `review record --help`.
fn parse_cli() -> Result<Cli, clap::Error> {
    let mut command = Cli::command();
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        let help = family_help(&repo_arg(&args));
        command = command.mut_subcommand("review", |review| {
            review.mut_subcommand("record", |record| record.after_help(help))
        });
    }
    Cli::from_arg_matches(&command.try_get_matches_from(args)?)
}

/// The `--repo` value of `args` (`--repo X` or `--repo=X`), `.` when absent.
fn repo_arg(args: &[std::ffi::OsString]) -> PathBuf {
    let mut repo = PathBuf::from(".");
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "--repo" {
            if let Some(value) = iter.next() {
                repo = PathBuf::from(value);
            }
        } else if let Some(value) = arg.to_str().and_then(|a| a.strip_prefix("--repo=")) {
            repo = PathBuf::from(value);
        }
    }
    repo
}

fn family_help(repo: &std::path::Path) -> String {
    match ProjectConfig::load(repo) {
        Ok(config) => kalibr_core::review::family_prefix_help(&config.review.families),
        Err(err) => format!(
            "Model families are declared in `[review.families]` of .delivery.toml, which could not be loaded here: {err}"
        ),
    }
}

fn main() -> ExitCode {
    let cli = match parse_cli() {
        Ok(cli) => cli,
        Err(err) => return usage_error(&err),
    };
    let code = match run(&cli) {
        Ok(code) => code,
        Err(err) => {
            if cli.json {
                write_json(&Envelope::err(err.to_string()));
            } else {
                write_err_line(&format!("error: {err}"));
            }
            ExitCode::FAILURE
        }
    };
    if output_failed() {
        // The caller never received the result: report it and override any other exit code.
        write_err_line("error: failed to write output to stdout");
        return ExitCode::FAILURE;
    }
    if code == ExitCode::SUCCESS {
        update::maybe_run_update_notice(&cli.command, cli.json);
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
    write_json(&Envelope::err(err.render().to_string().trim()));
    if output_failed() {
        write_err_line("error: failed to write output to stdout");
        return ExitCode::FAILURE;
    }
    ExitCode::from(2)
}

fn run(cli: &Cli) -> std::result::Result<ExitCode, CliError> {
    match &cli.command {
        Command::Init { force, agents } => {
            let report = ProjectConfig::init_in(&cli.repo, *force)?;
            let agents_path = if *agents {
                Some(upsert_agents_md(&cli.repo)?)
            } else {
                None
            };
            if cli.json {
                write_json(&Envelope::ok(&report));
            } else {
                write_line(&format!(
                    "initialized {} and {}",
                    report.config_path.display(),
                    report.work_items_path.display()
                ));
                if let Some(path) = agents_path {
                    write_line(&format!("updated {}", path.display()));
                }
                write_line(&format!("base_branch: {}", report.base_branch));
                match &report.gate {
                    Some(cmd) => {
                        write_line(&format!("gate: {cmd}"));
                    }
                    None => {
                        write_line("gate: none detected");
                    }
                }
                write_line("");
                write_line("next steps:");
                let mut step = 1;
                if report.gate.is_none() {
                    write_line(&format!(
                        "  {step}. set `[gate].command` in {} (required before `kalibr finish`)",
                        report.config_path.display()
                    ));
                    step += 1;
                }
                write_line(&format!(
                    "  {step}. create a work item: kalibr new <ID> --title \"<title>\""
                ));
                step += 1;
                write_line(&format!("  {step}. inspect ready work: kalibr ready"));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Config => {
            let cfg = ProjectConfig::load(&cli.repo)?;
            if cli.json {
                write_json(&Envelope::ok(&ConfigData {
                    config: &cfg,
                    workflow: workflow_text(cfg.gate_run_by()),
                }));
            } else {
                write_line(&format!(
                    "work_items_dir={} trailer={} base_branch={} finish_mode={:?}",
                    cfg.work_items_dir, cfg.trailer, cfg.base_branch, cfg.finish_mode
                ));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Check { since } => Ok(check_cmd::check(&cli.repo, cli.json, since.as_deref())?),
        Command::New {
            id,
            title,
            priority,
            on_hold,
            rank,
            lane,
            depends_on,
        } => {
            work_items_cmd::new_item(
                &cli.repo,
                cli.json,
                NewWorkItemInput {
                    id: id.clone(),
                    title: title.clone(),
                    priority: (*priority).into(),
                    on_hold: on_hold.clone(),
                    rank: *rank,
                    lane: lane.clone(),
                    depends_on: depends_on.clone(),
                },
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Ready => {
            work_items_cmd::ready(&cli.repo, cli.json)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Board => {
            work_items_cmd::board(&cli.repo, cli.json)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Show { id } => {
            work_items_cmd::show(&cli.repo, cli.json, id)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Gate { base } => Ok(gate_cmd::gate(&cli.repo, cli.json, base.as_deref())?),
        Command::Review { action } => Ok(review_cmd::review(&cli.repo, cli.json, action)?),
        Command::Finish {
            id,
            message,
            dry_run,
            impl_model,
            impl_thinking,
            waive_review,
        } => {
            // Like `git commit -m a -m b`: every `-m` is one paragraph.
            let message = message.join("\n\n");
            let request = FinishRequest {
                work_item_id: id,
                message: &message,
                dry_run: *dry_run,
                impl_model: impl_model.as_deref(),
                impl_thinking: impl_thinking.as_deref(),
                waive_review: waive_review.as_deref(),
            };
            Ok(finish_cmd::finish(&cli.repo, cli.json, &request)?)
        }
        Command::Stats { days } => Ok(stats_cmd::stats(&cli.repo, cli.json, *days)?),
        Command::Retro { days } => Ok(retro_cmd::retro(&cli.repo, cli.json, *days)?),
        Command::Update { check } => Ok(update::update(cli.json, *check)?),
        Command::Mcp => match mcp::serve(&cli.repo) {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(err) => {
                write_err_line(&format!("error: mcp server stopped: {err}"));
                Ok(ExitCode::FAILURE)
            }
        },
    }
}
