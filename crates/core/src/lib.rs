pub mod check;
pub mod config;
pub mod error;
pub mod finish;
pub mod gate;
pub mod git;
mod markdown;
pub mod metrics;
pub mod review;
pub mod work_item;

/// Stable wire version for every `--json` CLI output and MCP payload.
pub const SCHEMA_VERSION: u32 = 2;
