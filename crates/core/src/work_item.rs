use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::{Error, Result};
use crate::git::{delivered_ids, ensure_worktree_root};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    P0,
    P1,
    P2,
    Later,
    Waiting,
}

impl Priority {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "p0",
            Self::P1 => "p1",
            Self::P2 => "p2",
            Self::Later => "later",
            Self::Waiting => "waiting",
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
    /// Repository-relative path. Serialized with `/` separators on every platform so the
    /// JSON contract does not depend on the host OS.
    #[serde(serialize_with = "serialize_portable_path")]
    pub path: PathBuf,
    pub state: WorkItemState,
    pub unmet_dependencies: Vec<String>,
}

/// Render a relative path with `/` separators regardless of the host platform.
pub fn portable_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn serialize_portable_path<S: serde::Serializer>(
    path: &Path,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&portable_path(path))
}

/// Why `dir` is unusable as `work_items_dir`, or `None` when it is a non-empty relative path
/// made only of normal components (no `..`, root, prefix or `.`).
pub fn work_items_dir_problem(dir: &str) -> Option<String> {
    if dir.trim().is_empty() {
        return Some("`work_items_dir` must not be empty".to_string());
    }
    let normal_only = Path::new(dir)
        .components()
        .all(|c| matches!(c, Component::Normal(_)));
    if normal_only {
        None
    } else {
        Some(format!(
            "`work_items_dir` must be a relative path inside the repository without `..`, `.`, root or prefix components, got `{dir}`"
        ))
    }
}

const FRONTMATTER_DELIMITER: &str = "+++";

/// Parse `+++\n<toml>\n+++\n<body>` (tolerates CRLF line endings and a UTF-8 BOM).
/// `path` is only used for error messages.
pub fn parse_work_item(path: &Path, raw: &str) -> Result<(WorkItemMeta, String)> {
    let invalid = |message: &str| Error::InvalidWorkItem {
        path: path.to_path_buf(),
        message: message.to_string(),
    };

    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let text = text.replace("\r\n", "\n");

    let mut lines = text.split_inclusive('\n');
    match lines.next() {
        Some(first) if first.trim_end() == FRONTMATTER_DELIMITER => {}
        _ => {
            return Err(invalid(
                "missing frontmatter: file must start with a `+++` line",
            ));
        }
    }

    let mut toml_src = String::new();
    let mut closed = false;
    let mut body = String::new();
    for line in lines.by_ref() {
        if line.trim_end() == FRONTMATTER_DELIMITER {
            closed = true;
            break;
        }
        toml_src.push_str(line);
    }
    if !closed {
        return Err(invalid(
            "unterminated frontmatter: missing closing `+++` line",
        ));
    }
    for line in lines {
        body.push_str(line);
    }

    let meta: WorkItemMeta =
        toml::from_str(&toml_src).map_err(|source| Error::InvalidWorkItem {
            path: path.to_path_buf(),
            message: format!("invalid frontmatter: {}", source.message()),
        })?;
    if meta.id.trim().is_empty() {
        return Err(invalid("`id` must not be empty"));
    }

    Ok((meta, body.trim_start_matches('\n').to_string()))
}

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
        let files = Self::scan_work_items_dir(repo_root, top_level, &relative_dir, &dir)?;
        Self::from_files(repo_root, config, &relative_dir, files)
    }

    /// For a missing work-items directory, every existing ancestor must be a real path or a
    /// symlink that resolves inside the repository: a dangling or escaping symlink is a
    /// misconfiguration, not an empty backlog.
    fn check_existing_ancestors(
        repo_root: &Path,
        top_level: &Path,
        relative_dir: &Path,
    ) -> Result<()> {
        let mut prefix = PathBuf::new();
        for component in relative_dir.components() {
            prefix.push(component);
            let path = repo_root.join(&prefix);
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(source) => return Err(Error::ReadFile { path, source }),
            };
            if !meta.file_type().is_symlink() {
                if !meta.is_dir() {
                    return Err(Error::ReadFile {
                        path,
                        source: std::io::Error::from(std::io::ErrorKind::NotADirectory),
                    });
                }
                continue;
            }
            let resolved = fs::canonicalize(&path).map_err(|source| Error::ReadFile {
                path: path.clone(),
                source,
            })?;
            if !resolved.starts_with(top_level) {
                return Err(Error::InvalidConfig {
                    path: repo_root.join(CONFIG_FILE_NAME),
                    message: format!(
                        "`work_items_dir` component `{}` resolves to `{}`, outside the repository (`{}`)",
                        prefix.display(),
                        resolved.display(),
                        top_level.display()
                    ),
                });
            }
        }
        Ok(())
    }

    /// List `*.md` files directly under `dir`, sorted. A missing directory is an empty
    /// backlog: Git does not track empty directories, so it disappears once the last open
    /// item is delivered and is absent from fresh clones. A dangling symlink is still an error.
    fn scan_work_items_dir(
        repo_root: &Path,
        top_level: &Path,
        relative_dir: &Path,
        dir: &Path,
    ) -> Result<Vec<PathBuf>> {
        match fs::symlink_metadata(dir) {
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                Self::check_existing_ancestors(repo_root, top_level, relative_dir)?;
                return Ok(Vec::new());
            }
            Err(source) => {
                return Err(Error::ReadFile {
                    path: dir.to_path_buf(),
                    source,
                });
            }
            Ok(_) => {}
        }
        // A symlinked directory (or parent) must not lead outside the repository.
        let resolved_dir = fs::canonicalize(dir).map_err(|source| Error::ReadFile {
            path: dir.to_path_buf(),
            source,
        })?;
        if !resolved_dir.starts_with(top_level) {
            return Err(Error::InvalidConfig {
                path: repo_root.join(CONFIG_FILE_NAME),
                message: format!(
                    "`work_items_dir` resolves to `{}`, outside the repository (`{}`)",
                    resolved_dir.display(),
                    top_level.display()
                ),
            });
        }
        let read_err = |source| Error::ReadFile {
            path: dir.to_path_buf(),
            source,
        };

        let mut files: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(dir).map_err(read_err)? {
            let entry = entry.map_err(|source| Error::ReadFile {
                path: dir.to_path_buf(),
                source,
            })?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md") && path.is_file() {
                let resolved = fs::canonicalize(&path).map_err(|source| Error::ReadFile {
                    path: path.clone(),
                    source,
                })?;
                if !resolved.starts_with(top_level) {
                    let name = entry.file_name();
                    return Err(Error::InvalidWorkItem {
                        path: relative_dir.join(name),
                        message: format!(
                            "symlink resolves to `{}`, outside the repository",
                            resolved.display()
                        ),
                    });
                }
                files.push(path);
            }
        }
        files.sort();
        Ok(files)
    }

    /// Parse `files`, validate IDs and resolve dependencies against delivered trailers.
    fn from_files(
        repo_root: &Path,
        config: &ProjectConfig,
        relative_dir: &Path,
        files: Vec<PathBuf>,
    ) -> Result<Self> {
        let mut parsed: Vec<(WorkItemMeta, String, PathBuf)> = Vec::new();
        let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();
        for file in files {
            let Some(file_name) = file.file_name() else {
                continue;
            };
            let rel_path = relative_dir.join(file_name);
            let raw = fs::read_to_string(&file).map_err(|source| Error::ReadFile {
                path: file.clone(),
                source,
            })?;
            let (meta, body) = parse_work_item(&rel_path, &raw)?;

            if let Some(first) = seen.get(&meta.id) {
                return Err(Error::DuplicateWorkItem {
                    id: meta.id,
                    first: first.clone(),
                    second: rel_path,
                });
            }
            seen.insert(meta.id.clone(), rel_path.clone());
            parsed.push((meta, body, rel_path));
        }

        // Duplicates are reported before stem mismatches so that a copied file
        // (`B.md` carrying `id = "A"`) is diagnosed as a duplicate of `A`.
        for (meta, _, rel_path) in &parsed {
            let stem = rel_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if stem != meta.id {
                return Err(Error::InvalidWorkItem {
                    path: rel_path.clone(),
                    message: format!("filename stem `{stem}` does not match id `{}`", meta.id),
                });
            }
        }

        let delivered = delivered_ids(repo_root, &config.trailer)?;
        Ok(resolve_board(parsed, delivered))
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
            .ok_or_else(|| Error::WorkItemNotFound { id: id.to_string() })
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

    #[test]
    fn portable_path_uses_forward_slashes() {
        let path: PathBuf = ["docs", "work-items", "A.md"].iter().collect();
        assert_eq!(portable_path(&path), "docs/work-items/A.md");
        assert_eq!(portable_path(Path::new("A.md")), "A.md");
    }

    const VALID: &str = "+++\nid = \"A-1\"\ntitle = \"First\"\npriority = \"p1\"\nrank = 7\ndepends_on = [\"B\"]\n+++\n\nBody text\nmore\n";

    fn path() -> PathBuf {
        PathBuf::from("docs/work-items/A-1.md")
    }

    #[test]
    fn parses_valid_item() {
        let Ok((meta, body)) = parse_work_item(&path(), VALID) else {
            panic!("expected valid parse");
        };
        assert_eq!(meta.id, "A-1");
        assert_eq!(meta.title, "First");
        assert_eq!(meta.priority, Priority::P1);
        assert_eq!(meta.rank, 7);
        assert_eq!(meta.lane, "feature");
        assert_eq!(meta.depends_on, vec!["B".to_string()]);
        assert_eq!(body, "Body text\nmore\n");
    }

    #[test]
    fn tolerates_crlf_and_bom() {
        let raw = format!("\u{feff}{}", VALID.replace('\n', "\r\n"));
        let Ok((meta, body)) = parse_work_item(&path(), &raw) else {
            panic!("expected valid parse");
        };
        assert_eq!(meta.id, "A-1");
        assert_eq!(body, "Body text\nmore\n");
    }

    #[test]
    fn rejects_missing_frontmatter() {
        let err = parse_work_item(&path(), "# just markdown\n");
        assert!(matches!(
            err,
            Err(Error::InvalidWorkItem { ref message, .. }) if message.contains("missing frontmatter")
        ));
        let preamble = parse_work_item(
            &path(),
            "preamble\nid = \"A-1\"\ntitle = \"First\"\npriority = \"p0\"\n+++\nbody\n",
        );
        assert!(matches!(
            preamble,
            Err(Error::InvalidWorkItem { ref message, .. }) if message.contains("missing frontmatter")
        ));
    }

    #[test]
    fn rejects_unterminated_frontmatter() {
        let err = parse_work_item(&path(), "+++\nid = \"A-1\"\n");
        assert!(matches!(err, Err(Error::InvalidWorkItem { .. })));
    }

    #[test]
    fn rejects_bad_toml_and_missing_fields() {
        let bad = parse_work_item(&path(), "+++\nid = = \n+++\nbody\n");
        assert!(matches!(bad, Err(Error::InvalidWorkItem { .. })));
        let missing = parse_work_item(&path(), "+++\nid = \"A-1\"\n+++\nbody\n");
        assert!(matches!(missing, Err(Error::InvalidWorkItem { .. })));
    }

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
    fn priority_and_work_item_state_as_str_and_display_cover_all_variants() {
        for (priority, expected) in [
            (Priority::P0, "p0"),
            (Priority::P1, "p1"),
            (Priority::P2, "p2"),
            (Priority::Later, "later"),
            (Priority::Waiting, "waiting"),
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
            Err(Error::WorkItemNotFound { ref id }) if id == "NOPE"
        ));
        assert!(matches!(board.get("A"), Ok(ref item) if item.meta.id == "A"));
    }
}
