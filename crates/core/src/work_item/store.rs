use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::CONFIG_FILE_NAME;
use crate::error::{Error, Result};
use crate::git::{git_output, head_exists, is_valid_trailer_token};
use crate::work_item::parse::parse_work_item;
use crate::work_item::{WorkItemError, WorkItemMeta};

/// IDs carried by `<trailer>: <ID>` trailers on commits reachable from `HEAD`.
/// Empty on an unborn `HEAD`. `trailer` must match `^[A-Za-z0-9][A-Za-z0-9-]*$`.
pub fn delivered_ids(repo_root: &Path, trailer: &str) -> Result<BTreeSet<String>> {
    if !is_valid_trailer_token(trailer) {
        return Err(Error::InvalidConfig {
            path: repo_root.join(CONFIG_FILE_NAME),
            message: format!("`trailer` must match ^[A-Za-z0-9][A-Za-z0-9-]*$, got `{trailer}`"),
        });
    }
    if !head_exists(repo_root)? {
        return Ok(BTreeSet::new());
    }
    let format = format!("--format=%(trailers:key={trailer},valueonly,unfold)");
    // The trailing `--` keeps a file named `HEAD` from making the revision ambiguous.
    let out = git_output(repo_root, &["log", &format, "HEAD", "--"])?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// For a missing work-items directory, every existing ancestor must be a real path or a
/// symlink that resolves inside the repository: a dangling or escaping symlink is a
/// misconfiguration, not an empty backlog.
fn check_existing_ancestors(repo_root: &Path, top_level: &Path, relative_dir: &Path) -> Result<()> {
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
