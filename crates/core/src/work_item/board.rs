use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::{Error, Result};
use crate::git::{ensure_worktree_root, read_git_blobs};
use crate::work_item::parse::{parse_work_item, portable_path, work_items_dir_problem};
use crate::work_item::store::{delivered_commits, load_parsed_items, scan_work_items_dir};
use crate::work_item::{WorkItem, WorkItemError, WorkItemMeta, WorkItemState};

/// The set of open work items plus delivery information derived from Git trailers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Board {
    /// Open items (files present), sorted by `(priority, rank, id)`.
    pub items: Vec<WorkItem>,
    /// Sorted IDs carried by `<trailer>: <ID>` trailers reachable from `HEAD`.
    pub delivered: Vec<String>,
    /// Dependency cycles among open items; each cycle is sorted and the list is sorted.
    /// A self-dependency counts as a cycle.
    pub cycles: Vec<Vec<String>>,
    /// Delivered ID -> delivering commit. Not part of the JSON contract.
    #[serde(skip)]
    pub delivered_commits: BTreeMap<String, String>,
}

impl Board {
    /// Discover `<repo_root>/<work_items_dir>/*.md`, parse them and resolve dependencies
    /// against the delivered IDs found in Git trailers.
    pub fn load(repo_root: &Path, config: &ProjectConfig) -> Result<Self> {
        if let Some(message) = work_items_dir_problem(&config.work_items_dir) {
            return Err(Error::InvalidConfig {
                path: repo_root.join(CONFIG_FILE_NAME),
                message,
            });
        }
        let top_level = ensure_worktree_root(repo_root)?;
        Self::load_with_top_level(repo_root, &top_level, config)
    }

    /// Same as [`Board::load`], reusing a canonical worktree root already verified by
    /// [`ensure_worktree_root`] so callers avoid a second `git rev-parse --show-toplevel`.
    pub fn load_with_top_level(
        repo_root: &Path,
        top_level: &Path,
        config: &ProjectConfig,
    ) -> Result<Self> {
        if let Some(message) = work_items_dir_problem(&config.work_items_dir) {
            return Err(Error::InvalidConfig {
                path: repo_root.join(CONFIG_FILE_NAME),
                message,
            });
        }
        // Normalized: `Path::components` drops trailing separators and `.` segments, so
        // `symlink_metadata` below inspects the final component itself, never its target.
        let relative_dir: PathBuf = Path::new(&config.work_items_dir).components().collect();
        let dir = repo_root.join(&relative_dir);
        let files = scan_work_items_dir(repo_root, top_level, &relative_dir, &dir)?;
        let parsed = load_parsed_items(&relative_dir, files)?;
        let commits = delivered_commits(repo_root, &config.trailer)?;
        let mut board = resolve_board(parsed, commits.keys().cloned().collect());
        board.delivered_commits = commits;
        Ok(board)
    }

    /// Actionable open items (`p0`, `p1`, `p2`) whose dependencies are all satisfied, in board
    /// order. `later` and `waiting` items are excluded even when their dependencies are met.
    pub fn ready(&self) -> Vec<WorkItem> {
        self.ready_items().cloned().collect()
    }

    /// Borrowed view of [`Board::ready`].
    pub fn ready_items(&self) -> impl Iterator<Item = &WorkItem> {
        self.items
            .iter()
            .filter(|item| item.state == WorkItemState::Ready && item.meta.priority.is_actionable())
    }

    /// `later` / `waiting` open items whose dependencies are all satisfied, in board order.
    pub fn deferred_items(&self) -> impl Iterator<Item = &WorkItem> {
        self.items.iter().filter(|item| {
            item.state == WorkItemState::Ready && !item.meta.priority.is_actionable()
        })
    }

    /// Look up a work item for display: the open item when its file exists (also for a
    /// reopened item), otherwise the fiche of a delivered item read from the first parent of
    /// its delivering commit, with `state = Delivered` and `delivered_commit` set. Unlike
    /// [`Board::get`], a delivered item is not an error; an unknown ID is `NotFound`.
    ///
    /// A delivered item whose fiche cannot be recovered (root delivering commit, no fiche in
    /// `<oid>^`, non-UTF-8 or unparsable fiche, or a fiche carrying another ID) is a
    /// `WorkItemError` naming the delivering commit.
    pub fn show(&self, repo_root: &Path, config: &ProjectConfig, id: &str) -> Result<WorkItem> {
        if let Some(item) = self.items.iter().find(|item| item.meta.id == id) {
            return Ok(item.clone());
        }
        let Some(commit) = self.delivered_commits.get(id) else {
            return Err(WorkItemError::NotFound { id: id.to_string() }.into());
        };
        let relative_dir: PathBuf = Path::new(&config.work_items_dir).components().collect();
        let path = relative_dir.join(format!("{id}.md"));
        let spec = format!("{commit}^:{}", portable_path(&path));
        let unavailable = || WorkItemError::Delivered {
            id: id.to_string(),
            commit: Some(commit.clone()),
        };
        let blob = read_git_blobs(repo_root, std::slice::from_ref(&spec))?
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(unavailable)?;
        let invalid = |message: String| WorkItemError::Invalid {
            path: PathBuf::from(&spec),
            message,
        };
        let raw = String::from_utf8(blob)
            .map_err(|_| invalid("historical fiche is not valid UTF-8".to_string()))?;
        let (meta, body) = parse_work_item(Path::new(&spec), &raw)?;
        if meta.id != id {
            return Err(invalid(format!("historical fiche carries id `{}`", meta.id)).into());
        }
        Ok(WorkItem {
            meta,
            body,
            path,
            state: WorkItemState::Delivered,
            unmet_dependencies: Vec::new(),
            delivered_commit: Some(commit.clone()),
        })
    }

    /// Look up an open work item by ID.
    pub fn get(&self, id: &str) -> Result<WorkItem> {
        self.items
            .iter()
            .find(|item| item.meta.id == id)
            .cloned()
            .ok_or_else(|| {
                if self.delivered.iter().any(|d| d == id) {
                    WorkItemError::Delivered {
                        id: id.to_string(),
                        commit: self.delivered_commits.get(id).cloned(),
                    }
                } else {
                    WorkItemError::NotFound { id: id.to_string() }
                }
                .into()
            })
    }
}

/// Pure dependency, state, ordering and cycle resolution over parsed open work items and the
/// set of delivered IDs.
pub(crate) fn resolve_board(
    parsed: Vec<(WorkItemMeta, String, PathBuf)>,
    delivered: BTreeSet<String>,
) -> Board {
    let open: BTreeSet<String> = parsed.iter().map(|(m, _, _)| m.id.clone()).collect();

    let mut items: Vec<WorkItem> = parsed
        .into_iter()
        .map(|(meta, body, path)| {
            let mut unmet: Vec<String> = meta
                .depends_on
                .iter()
                .filter(|dep| !delivered.contains(*dep) || open.contains(*dep))
                .cloned()
                .collect();
            unmet.sort();
            unmet.dedup();
            WorkItem {
                meta,
                body,
                path,
                state: if unmet.is_empty() {
                    WorkItemState::Ready
                } else {
                    WorkItemState::Blocked
                },
                unmet_dependencies: unmet,
                delivered_commit: None,
            }
        })
        .collect();
    items.sort_by(sort_key);

    let cycles = find_cycles(&items);
    Board {
        items,
        delivered: delivered.into_iter().collect(),
        cycles,
        delivered_commits: BTreeMap::new(),
    }
}

fn sort_key(a: &WorkItem, b: &WorkItem) -> std::cmp::Ordering {
    (a.meta.priority, a.meta.rank, &a.meta.id).cmp(&(b.meta.priority, b.meta.rank, &b.meta.id))
}

/// Strongly connected groups among open items (edges: item -> open dependency).
/// A group is a cycle when it has several members or a member depends on itself.
fn find_cycles(items: &[WorkItem]) -> Vec<Vec<String>> {
    let graph: BTreeMap<&str, Vec<&str>> = items
        .iter()
        .map(|item| {
            let deps = item
                .meta
                .depends_on
                .iter()
                .map(String::as_str)
                .filter(|dep| items.iter().any(|other| other.meta.id == *dep))
                .collect();
            (item.meta.id.as_str(), deps)
        })
        .collect();

    // reach[u] = nodes reachable from u through at least one edge.
    let reach: BTreeMap<&str, BTreeSet<&str>> = graph
        .keys()
        .map(|&start| {
            let mut visited: BTreeSet<&str> = BTreeSet::new();
            let mut stack: Vec<&str> = graph[start].clone();
            while let Some(node) = stack.pop() {
                if visited.insert(node) {
                    stack.extend(graph[node].iter().copied());
                }
            }
            (start, visited)
        })
        .collect();

    let mut cycles: BTreeSet<Vec<String>> = BTreeSet::new();
    for (&node, reachable) in &reach {
        if !reachable.contains(node) {
            continue;
        }
        let component: BTreeSet<String> = reachable
            .iter()
            .filter(|other| reach[**other].contains(node))
            .map(|other| (*other).to_string())
            .collect();
        cycles.insert(component.into_iter().collect());
    }
    cycles.into_iter().collect()
}

#[cfg(test)]
mod tests;
