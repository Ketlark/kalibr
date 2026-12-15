//! Single integration-test binary for the `kalibr` CLI: one process, so libtest runs every
//! scenario of every module in parallel instead of one binary after another.

mod common;

mod check_cli;
mod commands_cli;
mod contracts;
mod finish_cli;
mod gate_cli;
mod json_robustness;
#[cfg(unix)]
mod mcp_stdio;
mod review_cli;
mod update_cli;
mod work_items_cli;
