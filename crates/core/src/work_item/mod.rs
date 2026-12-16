mod board;
mod parse;
mod paths;
mod store;

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use board::Board;
pub use parse::{
    parse_historical_work_item, parse_work_item, portable_path, work_items_dir_problem,
};
pub use paths::{path_glob_problem, paths_outside};
pub use store::{NewWorkItemInput, create_work_item, delivered_ids, removed_priority_items};

#[derive(Debug, Error)]
pub enum WorkItemError {
    #[error("invalid work item {path}: {message}")]
    Invalid { path: PathBuf, message: String },

    #[error("work item `{id}` already exists at {path}")]
    AlreadyExists { id: String, path: PathBuf },

    #[error("duplicate work item id `{id}` in {first} and {second}")]
    Duplicate {
        id: String,
        first: PathBuf,
        second: PathBuf,
    },

    #[error("work item `{id}` not found")]
    NotFound { id: String },

    #[error(
        "work item `{id}` was already delivered{}: its file is gone from the backlog, `git show <commit>` has the delivery",
        .commit.as_deref().map(|c| format!(" by commit {c}")).unwrap_or_default()
    )]
    Delivered { id: String, commit: Option<String> },

    #[error("invalid work item {path}: {}", .value.hint())]
    RemovedPriority {
        path: PathBuf,
        value: RemovedPriority,
    },
}

/// A `priority` value that no longer exists. Refused on open items; a delivered item's
/// historical fiche is still read (see [`Board::show`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovedPriority {
    Later,
    Waiting,
}

impl RemovedPriority {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Later => "later",
            Self::Waiting => "waiting",
        }
    }

    /// The value written in a frontmatter `priority` key, if it is a removed one.
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "later" => Some(Self::Later),
            "waiting" => Some(Self::Waiting),
            _ => None,
        }
    }

    /// What to write instead.
    pub const fn hint(self) -> &'static str {
        match self {
            Self::Later => {
                "`later` was removed in 0.3.0: use `p3`, and `on_hold = \"<reason>\"` if the item must not be offered"
            }
            Self::Waiting => {
                "`priority = \"waiting\"` no longer exists: a hold is not a priority; set the real priority and `on_hold = \"<reason>\"`"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    P0,
    P1,
    P2,
    P3,
}

impl Priority {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "p0",
            Self::P1 => "p1",
            Self::P2 => "p2",
            Self::P3 => "p3",
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkItemState {
    Ready,
    Blocked,
    Delivered,
}

impl WorkItemState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Blocked => "blocked",
            Self::Delivered => "delivered",
        }
    }
}

impl fmt::Display for WorkItemState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Frontmatter metadata parsed from a `+++ ... +++` block inside a work item Markdown file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItemMeta {
    pub id: String,
    pub title: String,
    pub priority: Priority,
    /// Why the item cannot start until something outside the backlog happens (one non-empty
    /// line without control characters). `None` (key absent): not held. A held item is never
    /// offered as ready work, whatever its priority.
    #[serde(default)]
    pub on_hold: Option<String>,
    #[serde(default)]
    pub rank: u32,
    #[serde(default = "default_lane")]
    pub lane: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub source: Vec<String>,
    /// Globs (same syntax as `[review].required_on`) of the paths this item may change. `None`
    /// (key absent): no restriction; `Some(globs)`: `finish` refuses a change outside them.
    #[serde(default)]
    pub paths: Option<Vec<String>>,
}

impl WorkItemMeta {
    /// Whether the item may be offered as next work once its dependencies are met: no hold.
    /// Priority only orders offered work.
    pub fn is_offerable(&self) -> bool {
        self.on_hold.is_none()
    }
}

fn default_lane() -> String {
    "feature".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    pub meta: WorkItemMeta,
    pub body: String,
    /// Repository-relative path. Serialized with `/` separators on every platform so the
    /// JSON contract does not depend on the host OS.
    #[serde(serialize_with = "serialize_portable_path")]
    pub path: PathBuf,
    pub state: WorkItemState,
    pub unmet_dependencies: Vec<String>,
    /// Full oid of the delivering commit; `Some` only for a delivered item returned by
    /// [`Board::show`], `null` in JSON for every open item.
    pub delivered_commit: Option<String>,
}

fn serialize_portable_path<S: serde::Serializer>(
    path: &Path,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&portable_path(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_and_work_item_state_as_str_and_display_cover_all_variants() {
        for (priority, expected) in [
            (Priority::P0, "p0"),
            (Priority::P1, "p1"),
            (Priority::P2, "p2"),
            (Priority::P3, "p3"),
        ] {
            assert_eq!(priority.as_str(), expected);
            assert_eq!(priority.to_string(), expected);
        }

        for (state, expected) in [
            (WorkItemState::Ready, "ready"),
            (WorkItemState::Blocked, "blocked"),
            (WorkItemState::Delivered, "delivered"),
        ] {
            assert_eq!(state.as_str(), expected);
            assert_eq!(state.to_string(), expected);
        }
    }
}
