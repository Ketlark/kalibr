use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::{Error, Result};
use crate::git::ensure_worktree_root;
use crate::work_item::parse::work_items_dir_problem;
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

    /// Open items whose dependencies are all satisfied, in board order.
    pub fn ready(&self) -> Vec<WorkItem> {
        self.items
            .iter()
            .filter(|item| item.state == WorkItemState::Ready)
            .cloned()
            .collect()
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
mod tests {
    use super::*;
    use crate::work_item::Priority;

    #[test]
    fn find_cycles_reports_two_cycle_and_self_loop() {
        fn item(id: &str, deps: &[&str]) -> WorkItem {
            WorkItem {
                meta: WorkItemMeta {
                    id: id.to_string(),
                    title: id.to_string(),
                    priority: Priority::P0,
                    rank: 0,
                    lane: "core".to_string(),
                    depends_on: deps.iter().map(|d| (*d).to_string()).collect(),
                    source: Vec::new(),
                },
                body: String::new(),
                path: PathBuf::from(format!("{id}.md")),
                state: WorkItemState::Blocked,
                unmet_dependencies: Vec::new(),
            }
        }
        let items = vec![
            item("A", &["B"]),
            item("B", &["A"]),
            item("C", &["C"]),
            item("D", &["A"]),
        ];
        assert_eq!(
            find_cycles(&items),
            vec![
                vec!["A".to_string(), "B".to_string()],
                vec!["C".to_string()]
            ]
        );
    }

    fn parsed_item(
        id: &str,
        priority: Priority,
        rank: u32,
        deps: &[&str],
    ) -> (WorkItemMeta, String, PathBuf) {
        (
            WorkItemMeta {
                id: id.to_string(),
                title: format!("Title of {id}"),
                priority,
                rank,
                lane: "feature".to_string(),
                depends_on: deps.iter().map(|d| (*d).to_string()).collect(),
                source: Vec::new(),
            },
            format!("Body of {id}\n"),
            PathBuf::from(format!("docs/work-items/{id}.md")),
        )
    }

    fn board_ids(items: &[WorkItem]) -> Vec<&str> {
        items.iter().map(|i| i.meta.id.as_str()).collect()
    }

    #[test]
    fn resolve_board_lists_unmet_dependencies_sorted_and_deduplicated() {
        let board = resolve_board(
            vec![
                parsed_item("A", Priority::P0, 1, &[]),
                parsed_item("B", Priority::P0, 2, &[]),
                parsed_item("C", Priority::P0, 3, &["B", "A", "B"]),
            ],
            BTreeSet::new(),
        );
        let Ok(c) = board.get("C") else {
            panic!("expected C on board");
        };
        assert_eq!(c.state, WorkItemState::Blocked);
        assert_eq!(c.unmet_dependencies, vec!["A".to_string(), "B".to_string()]);
        assert_eq!(board_ids(&board.ready()), vec!["A", "B"]);
    }

    #[test]
    fn resolve_board_marks_unknown_dependency_as_unmet_without_cycle() {
        let board = resolve_board(
            vec![parsed_item("A", Priority::P0, 1, &["GHOST"])],
            BTreeSet::new(),
        );
        assert_eq!(board.items[0].state, WorkItemState::Blocked);
        assert_eq!(board.items[0].unmet_dependencies, vec!["GHOST".to_string()]);
        assert!(board.cycles.is_empty());
    }

    #[test]
    fn resolve_board_sorts_items_by_priority_rank_then_id() {
        let board = resolve_board(
            vec![
                parsed_item("Z", Priority::P0, 1, &[]),
                parsed_item("B", Priority::P1, 1, &[]),
                parsed_item("A", Priority::P1, 1, &[]),
                parsed_item("C", Priority::P0, 0, &[]),
                parsed_item("W", Priority::Later, 0, &[]),
                parsed_item("P2", Priority::P2, 5, &[]),
            ],
            BTreeSet::new(),
        );
        assert_eq!(board_ids(&board.items), vec!["C", "Z", "A", "B", "P2", "W"]);
    }

    #[test]
    fn resolve_board_detects_two_cycle_and_self_loop() {
        let board = resolve_board(
            vec![
                parsed_item("A", Priority::P0, 1, &["B"]),
                parsed_item("B", Priority::P0, 2, &["A"]),
                parsed_item("S", Priority::P0, 3, &["S"]),
                parsed_item("T", Priority::P0, 4, &["A"]),
                parsed_item("OK", Priority::P0, 5, &[]),
            ],
            BTreeSet::new(),
        );
        assert_eq!(
            board.cycles,
            vec![
                vec!["A".to_string(), "B".to_string()],
                vec!["S".to_string()]
            ]
        );
        assert_eq!(board_ids(&board.ready()), vec!["OK"]);
        for id in ["A", "B", "S", "T"] {
            let Ok(item) = board.get(id) else {
                panic!("expected {id} on board");
            };
            assert_eq!(item.state, WorkItemState::Blocked, "{id}");
        }
    }

    #[test]
    fn find_cycles_matches_reachability_oracle_for_all_512_three_vertex_graphs() {
        const NODES: [&str; 3] = ["A", "B", "C"];

        for mask in 0..512u16 {
            let mut adj = [[false; 3]; 3];
            for (u, row) in adj.iter_mut().enumerate() {
                for (v, cell) in row.iter_mut().enumerate() {
                    let bit = u * 3 + v;
                    *cell = (mask & (1u16 << bit)) != 0;
                }
            }

            // Independent Floyd-Warshall transitive closure for >=1-step reachability.
            let mut reach = adj;
            for k in 0..3 {
                for i in 0..3 {
                    for j in 0..3 {
                        if reach[i][k] && reach[k][j] {
                            reach[i][j] = true;
                        }
                    }
                }
            }

            let mut expected: BTreeSet<Vec<String>> = BTreeSet::new();
            for (u, reach_u) in reach.iter().enumerate() {
                if !reach_u[u] {
                    continue;
                }
                let mut component = Vec::new();
                for (v, reach_v) in reach.iter().enumerate() {
                    if reach_u[v] && reach_v[u] {
                        component.push(NODES[v].to_string());
                    }
                }
                expected.insert(component);
            }
            let expected: Vec<Vec<String>> = expected.into_iter().collect();

            let items: Vec<WorkItem> = (0..3)
                .map(|u| {
                    let deps: Vec<String> = (0..3)
                        .filter(|&v| adj[u][v])
                        .map(|v| NODES[v].to_string())
                        .collect();
                    WorkItem {
                        meta: WorkItemMeta {
                            id: NODES[u].to_string(),
                            title: NODES[u].to_string(),
                            priority: Priority::P0,
                            rank: 0,
                            lane: "core".to_string(),
                            depends_on: deps,
                            source: Vec::new(),
                        },
                        body: String::new(),
                        path: PathBuf::from(format!("{}.md", NODES[u])),
                        state: WorkItemState::Blocked,
                        unmet_dependencies: Vec::new(),
                    }
                })
                .collect();

            assert_eq!(find_cycles(&items), expected, "graph mask={mask:#011b}");
        }
    }

    #[test]
    fn board_get_returns_item_or_not_found() {
        let board = resolve_board(
            vec![parsed_item("A", Priority::P0, 1, &[])],
            BTreeSet::new(),
        );
        assert!(matches!(
            board.get("NOPE"),
            Err(Error::WorkItem(WorkItemError::NotFound { ref id })) if id == "NOPE"
        ));
        assert!(matches!(board.get("A"), Ok(ref item) if item.meta.id == "A"));
    }
}
