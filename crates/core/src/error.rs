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

    #[error(transparent)]
    WorkItem(#[from] crate::work_item::WorkItemError),

    #[error("git command `{command}` failed: {message}")]
    Git { command: String, message: String },

    #[error("command `{command}` is planned for work item {work_item} and not yet implemented")]
    NotImplemented { command: String, work_item: String },

    #[error(transparent)]
    Gate(#[from] crate::gate::GateError),

    #[error(transparent)]
    Review(#[from] crate::review::ReviewError),

    #[error(transparent)]
    Check(#[from] crate::check::CheckError),

    #[error(transparent)]
    Metrics(#[from] crate::metrics::MetricsError),

    #[error("repository state not supported by review: {reason}")]
    UnsupportedRepoState { reason: String },
}

pub type Result<T> = std::result::Result<T, Error>;
