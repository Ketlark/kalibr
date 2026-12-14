use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::{Error, Result};
use crate::git::{
    check_existing_ancestors, ensure_worktree_root, git_output, head_exists,
    is_valid_trailer_token, refuse_symlink_file, work_item_id_problem,
};
use crate::work_item::parse::parse_work_item;
use crate::work_item::{Board, Priority, WorkItem, WorkItemError, WorkItemMeta};

/// Parameters for scaffolding a new work item with [`create_work_item`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkItemInput {
    pub id: String,
    pub title: String,
    pub priority: Priority,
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
    if let Some(message) = work_item_id_problem(&input.id) {
        return Err(WorkItemError::Invalid {
            path: rel_path,
            message,
        }
        .into());
    }
    for dep in &input.depends_on {
        if let Some(message) = work_item_id_problem(dep) {
            return Err(WorkItemError::Invalid {
                path: rel_path,
                message: format!("invalid `depends_on` id `{dep}`: {message}"),
            }
            .into());
        }
    }
    if input.title.contains(['\n', '\r']) {
        return Err(WorkItemError::Invalid {
            path: rel_path,
            message: "`title` must not contain line breaks".to_string(),
        }
        .into());
    }
    if input.title.trim().is_empty() {
        return Err(WorkItemError::Invalid {
            path: rel_path,
            message: "`title` must not be empty".to_string(),
        }
        .into());
    }

    let meta = WorkItemMeta {
        id: input.id.clone(),
        title: input.title,
        priority: input.priority,
        rank: input.rank,
        lane: input.lane,
        depends_on: input.depends_on,
        source: Vec::new(),
    };
    let mut toml_src = toml::to_string(&meta).map_err(|source| WorkItemError::Invalid {
        path: rel_path.clone(),
        message: format!("failed to serialize frontmatter: {source}"),
    })?;
    if !toml_src.ends_with('\n') {
        toml_src.push('\n');
    }
    let doc = format!("+++\n{toml_src}+++\n\n## Acceptance criteria\n");
    let (parsed_meta, _) = parse_work_item(&rel_path, &doc)?;
    if parsed_meta != meta {
        return Err(WorkItemError::Invalid {
            path: rel_path,
            message: "serialized work item failed round-trip validation".to_string(),
        }
        .into());
    }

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
    if !resolved_dir.starts_with(&top_level) {
        return Err(Error::InvalidConfig {
            path: repo_root.join(CONFIG_FILE_NAME),
            message: format!(
                "`work_items_dir` resolves to `{}`, outside the repository (`{}`)",
                resolved_dir.display(),
                top_level.display()
            ),
        });
    }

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
    if !head_exists(repo_root)? {
        return Ok(BTreeMap::new());
    }
    // `\x1e` marks the commit line; the trailer values of that commit follow.
    let format = format!("--format=%x1e%H%n%(trailers:key={trailer},valueonly,unfold)");
    // The trailing `--` keeps a file named `HEAD` from making the revision ambiguous.
    let out = git_output(repo_root, &["log", &format, "HEAD", "--"])?;
    let mut commits = BTreeMap::new();
    let mut current = "";
    for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(hash) = line.strip_prefix('\x1e') {
            current = hash;
        } else {
            // Newest commit first: the first sighting is the delivering commit.
            commits
                .entry(line.to_string())
                .or_insert_with(|| current.to_string());
        }
    }
    Ok(commits)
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
