use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    P0,
    P1,
    P2,
    Later,
    Waiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkItemState {
    Ready,
    Blocked,
    Delivered,
}

/// Frontmatter metadata parsed from a `+++ ... +++` block inside a work item Markdown file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItemMeta {
    pub id: String,
    pub title: String,
    pub priority: Priority,
    #[serde(default)]
    pub rank: u32,
    #[serde(default = "default_lane")]
    pub lane: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub source: Vec<String>,
}

fn default_lane() -> String {
    "feature".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    pub meta: WorkItemMeta,
    pub body: String,
    pub path: PathBuf,
    pub state: WorkItemState,
    pub unmet_dependencies: Vec<String>,
}
