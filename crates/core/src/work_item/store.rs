use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::{Error, Result};
use crate::git::{
    check_existing_ancestors, ensure_worktree_root, head_exists, is_valid_trailer_token,
    query_trailer_commits, refuse_symlink_file, work_item_id_problem,
};
use crate::work_item::parse::{parse_work_item, work_items_dir_problem};
use crate::work_item::{Board, Priority, RemovedPriority, WorkItem, WorkItemError, WorkItemMeta};

/// Parameters for scaffolding a new work item with [`create_work_item`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkItemInput {
    pub id: String,
    pub title: String,
    pub priority: Priority,
    pub on_hold: Option<String>,
    pub rank: u32,
    pub lane: String,
    pub depends_on: Vec<String>,
}

/// Scaffold `<work_items_dir>/<ID>.md` with TOML-serialized frontmatter and return the
/// resulting [`WorkItem`] as seen by [`Board`].
pub fn create_work_item(repo_root: &Path, input: NewWorkItemInput) -> Result<WorkItem> {
    let top_level = ensure_worktree_root(repo_root)?;
    let config = ProjectConfig::load(repo_root)?;

    let relative_dir: PathBuf = Path::new(&config.work_items_dir).components().collect();
    let rel_path = relative_dir.join(format!("{}.md", input.id));
    let invalid = |message: String| WorkItemError::Invalid {
        path: rel_path.clone(),
        message,
    };
    if let Some(message) = work_item_id_problem(&input.id) {
        return Err(invalid(message).into());
    }
    for dep in &input.depends_on {
        if let Some(message) = work_item_id_problem(dep) {
            return Err(invalid(format!("invalid `depends_on` id `{dep}`: {message}")).into());
        }
    }
    if input.title.contains(['\n', '\r']) {
        return Err(invalid("`title` must not contain line breaks".to_string()).into());
    }
    if input.title.trim().is_empty() {
        return Err(invalid("`title` must not be empty".to_string()).into());
    }

    let meta = WorkItemMeta {
        id: input.id.clone(),
        title: input.title,
        priority: input.priority,
        on_hold: input.on_hold,
        rank: input.rank,
        lane: input.lane,
        depends_on: input.depends_on,
        source: Vec::new(),
        paths: None,
    };
    let toml_src = toml::to_string(&meta)
        .map_err(|source| invalid(format!("failed to serialize frontmatter: {source}")))?;
    let doc = format!("+++\n{toml_src}+++\n\n## Acceptance criteria\n");
    // Validate what we are about to write with the same parser the board uses.
    parse_work_item(&rel_path, &doc)?;

    check_existing_ancestors(repo_root, &top_level, &relative_dir)?;
    let dir = repo_root.join(&relative_dir);
    fs::create_dir_all(&dir).map_err(|source| Error::WriteFile {
        path: dir.clone(),
        source,
    })?;
    let resolved_dir = fs::canonicalize(&dir).map_err(|source| Error::ReadFile {
        path: dir.clone(),
        source,
    })?;
    ensure_dir_inside_repo(repo_root, &top_level, &resolved_dir)?;

    let abs_path = repo_root.join(&rel_path);
    refuse_symlink_file(&abs_path)?;
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&abs_path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            return Err(WorkItemError::AlreadyExists {
                id: input.id,
                path: rel_path,
            }
            .into());
        }
        Err(source) => {
            return Err(Error::WriteFile {
                path: abs_path,
                source,
            });
        }
    };
    if let Err(source) = file.write_all(doc.as_bytes()) {
        let _ = fs::remove_file(&abs_path);
        return Err(Error::WriteFile {
            path: abs_path,
            source,
        });
    }
    drop(file);

    match Board::load_with_top_level(repo_root, &top_level, &config).and_then(|b| b.get(&input.id))
    {
        Ok(item) => Ok(item),
        Err(err) => {
            let _ = fs::remove_file(&abs_path);
            Err(err)
        }
    }
}

fn ensure_dir_inside_repo(repo_root: &Path, top_level: &Path, resolved_dir: &Path) -> Result<()> {
    if resolved_dir.starts_with(top_level) {
        return Ok(());
    }
    Err(Error::InvalidConfig {
        path: repo_root.join(CONFIG_FILE_NAME),
        message: format!(
            "`work_items_dir` resolves to `{}`, outside the repository (`{}`)",
            resolved_dir.display(),
            top_level.display()
        ),
    })
}

/// IDs carried by `<trailer>: <ID>` trailers on commits reachable from `HEAD`.
/// Empty on an unborn `HEAD`. `trailer` must match `^[A-Za-z0-9][A-Za-z0-9-]*$`.
pub fn delivered_ids(repo_root: &Path, trailer: &str) -> Result<BTreeSet<String>> {
    Ok(delivered_commits(repo_root, trailer)?.into_keys().collect())
}

/// Delivered ID -> the most recent commit (full hash) carrying its trailer, in one `git log`.
pub(super) fn delivered_commits(
    repo_root: &Path,
    trailer: &str,
) -> Result<BTreeMap<String, String>> {
    if !is_valid_trailer_token(trailer) {
        return Err(Error::InvalidConfig {
            path: repo_root.join(CONFIG_FILE_NAME),
            message: format!("`trailer` must match ^[A-Za-z0-9][A-Za-z0-9-]*$, got `{trailer}`"),
        });
    }
    // One process on the common path; the unborn-HEAD probe only runs once `log` has failed.
    let log = match query_trailer_commits(repo_root, trailer) {
        Ok(log) => log,
        Err(err) => {
            return if head_exists(repo_root)? {
                Err(err)
            } else {
                Ok(BTreeMap::new())
            };
        }
    };
    let mut commits = BTreeMap::new();
    for commit in log {
        for value in commit.values {
            // Newest commit first: the first sighting is the delivering commit.
            commits.entry(value).or_insert_with(|| commit.oid.clone());
        }
    }
    Ok(commits)
}

/// Validate `work_items_dir` and list its `*.md` files, with the normalized relative directory.
pub(super) fn open_item_files(
    repo_root: &Path,
    top_level: &Path,
    config: &ProjectConfig,
) -> Result<(PathBuf, Vec<PathBuf>)> {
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
    Ok((relative_dir, files))
}

/// Open items whose frontmatter still carries a removed `priority` (`later`, `waiting`), as
/// `(id taken from the file stem, repository-relative path, removed value)`, sorted.
/// `Board::load` stops at the first invalid file; `check` uses this to name every such item.
/// Other invalid files are skipped.
pub fn removed_priority_items(
    repo_root: &Path,
    top_level: &Path,
    config: &ProjectConfig,
) -> Result<Vec<(String, PathBuf, RemovedPriority)>> {
    let (relative_dir, files) = open_item_files(repo_root, top_level, config)?;
    let mut found = Vec::new();
    for file in files {
        let (Some(name), Some(stem)) = (file.file_name(), file.file_stem()) else {
            continue;
        };
        let raw = fs::read_to_string(&file).map_err(|source| Error::ReadFile {
            path: file.clone(),
            source,
        })?;
        let rel_path = relative_dir.join(name);
        if let Err(Error::WorkItem(WorkItemError::RemovedPriority { value, .. })) =
            parse_work_item(&rel_path, &raw)
        {
            found.push((stem.to_string_lossy().into_owned(), rel_path, value));
        }
    }
    Ok(found)
}

/// List `*.md` files directly under `dir`, sorted. A missing directory is an empty
/// backlog: Git does not track empty directories, so it disappears once the last open
/// item is delivered and is absent from fresh clones. A dangling symlink is still an error.
pub(super) fn scan_work_items_dir(
    repo_root: &Path,
    top_level: &Path,
    relative_dir: &Path,
    dir: &Path,
) -> Result<Vec<PathBuf>> {
    match fs::symlink_metadata(dir) {
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            check_existing_ancestors(repo_root, top_level, relative_dir)?;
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
    ensure_dir_inside_repo(repo_root, top_level, &resolved_dir)?;
    let read_err = |source| Error::ReadFile {
        path: dir.to_path_buf(),
        source,
    };

    let mut files: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(dir).map_err(read_err)? {
        let entry = entry.map_err(read_err)?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "md") && path.is_file() {
            let resolved = fs::canonicalize(&path).map_err(|source| Error::ReadFile {
                path: path.clone(),
                source,
            })?;
            if !resolved.starts_with(top_level) {
                let name = entry.file_name();
                return Err(WorkItemError::Invalid {
                    path: relative_dir.join(name),
                    message: format!(
                        "symlink resolves to `{}`, outside the repository",
                        resolved.display()
                    ),
                }
                .into());
            }
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// Read and parse `files`, validating unique IDs and matching filename stems.
pub(super) fn load_parsed_items(
    relative_dir: &Path,
    files: Vec<PathBuf>,
) -> Result<Vec<(WorkItemMeta, String, PathBuf)>> {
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
            return Err(WorkItemError::Duplicate {
                id: meta.id,
                first: first.clone(),
                second: rel_path,
            }
            .into());
        }
        seen.insert(meta.id.clone(), rel_path.clone());
        parsed.push((meta, body, rel_path));
    }

    // Duplicates are reported before stem mismatches so that a copied file
    // (`B.md` carrying `id = "A"`) is diagnosed as a duplicate of `A`.
    for (meta, _, rel_path) in &parsed {
        let stem = rel_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if stem != meta.id {
            return Err(WorkItemError::Invalid {
                path: rel_path.clone(),
                message: format!("filename stem `{stem}` does not match id `{}`", meta.id),
            }
            .into());
        }
    }

    Ok(parsed)
}
