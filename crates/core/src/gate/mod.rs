mod shell;
mod tail;

use std::path::PathBuf;

use serde::Serialize;
use thiserror::Error;

pub use shell::{
    CommandReport, DRAIN_GRACE, run_gate, run_gate_for_item, run_gate_with_grace,
    run_shell_with_stdin,
};
pub use tail::DEFAULT_TAIL_BYTES;

#[derive(Debug, Error)]
pub enum GateError {
    #[error("no [gate] configured in {path}; add `[gate]` with `command = \"...\"`")]
    NotConfigured { path: PathBuf },

    #[error(
        "invalid gate base ref `{base}`: must be non-empty, not start with `-` or `~`, and contain only `[A-Za-z0-9._/@~-]`"
    )]
    InvalidBase { base: String },

    #[error("failed to execute gate command `{command}`: {source}")]
    Spawn {
        command: String,
        #[source]
        source: std::io::Error,
    },

    #[error("gate I/O error: {message}")]
    Io { message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateOutput {
    /// Human mode: child inherits stdin/stdout/stderr (live streaming); tails stay empty.
    Inherit,
    /// JSON mode: null stdin; capture stdout/stderr, keeping only the last `tail_bytes` bytes of each.
    Capture { tail_bytes: usize },
}

/// The work item `finish` delivers, exported to the gate process as `KALIBR_WORK_ITEM` (the ID)
/// and `KALIBR_WORK_ITEM_PATH` (the item file, relative to the top level, `/`-separated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateItem {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GateReport {
    pub command: String,
    pub base: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// Replace every `{{base}}` occurrence.
pub fn expand_command(template: &str, base: &str) -> String {
    template.replace("{{base}}", base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_command_replaces_all_occurrences() {
        assert_eq!(
            expand_command("git diff {{base}}..HEAD && echo {{base}}", "origin/main"),
            "git diff origin/main..HEAD && echo origin/main"
        );
        assert_eq!(expand_command("cargo test", "main"), "cargo test");
    }
}
