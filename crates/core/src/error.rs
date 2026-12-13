use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("configuration file not found at {path}; run `kalibr init` first")]
    ConfigNotFound { path: PathBuf },

    #[error("failed to read {path}: {source}")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to write {path}: {source}")]
    WriteFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("invalid TOML in {path}: {source}")]
    InvalidToml {
        path: PathBuf,
        // Boxed: `toml::de::Error` is large, and with Windows' wider `PathBuf` it would push
        // every `Result<_, Error>` past clippy's `result_large_err` threshold.
        #[source]
        source: Box<toml::de::Error>,
    },

    #[error("configuration error in {path}: {message}")]
    InvalidConfig { path: PathBuf, message: String },

    #[error("invalid work item {path}: {message}")]
    InvalidWorkItem { path: PathBuf, message: String },

    #[error("duplicate work item id `{id}` in {first} and {second}")]
    DuplicateWorkItem {
        id: String,
        first: PathBuf,
        second: PathBuf,
    },

    #[error("work item `{id}` not found")]
    WorkItemNotFound { id: String },

    #[error("git command `{command}` failed: {message}")]
    Git { command: String, message: String },

    #[error("command `{command}` is planned for work item {work_item} and not yet implemented")]
    NotImplemented { command: String, work_item: String },

    #[error("no [gate] configured in {path}; add `[gate]` with `command = \"...\"`")]
    GateNotConfigured { path: PathBuf },

    #[error(
        "invalid gate base ref `{base}`: must be non-empty, not start with `-` or `~`, and contain only `[A-Za-z0-9._/@~-]`"
    )]
    InvalidGateBase { base: String },

    #[error("failed to execute gate command `{command}`: {source}")]
    GateSpawn {
        command: String,
        #[source]
        source: std::io::Error,
    },

    #[error("gate I/O error: {message}")]
    GateIo { message: String },

    #[error(
        "invalid review base ref `{base}`: must be non-empty, not start with `-` or `~`, and contain only `[A-Za-z0-9._/@~-]`"
    )]
    InvalidReviewBase { base: String },

    #[error("invalid review input: {message}")]
    InvalidReviewInput { message: String },

    #[error("invalid review receipt {path}: {message}")]
    InvalidReviewReceipt { path: PathBuf, message: String },

    #[error("unresolved merge conflicts in the index ({}); resolve them first", .paths.join(", "))]
    UnmergedIndex { paths: Vec<String> },

    #[error("repository state not supported by review: {reason}")]
    UnsupportedRepoState { reason: String },
}

pub type Result<T> = std::result::Result<T, Error>;
