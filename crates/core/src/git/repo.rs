use std::fs;
use std::path::{Path, PathBuf};

use crate::config::CONFIG_FILE_NAME;
use crate::error::{Error, Result};
use crate::git::process::{git_output, git_run, run_git};
use crate::git::rules::is_valid_trailer_token;

/// Read-only Git facts used to detect `base_branch` during `kalibr init`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BaseBranchFacts {
    /// Target ref of `refs/remotes/origin/HEAD` (e.g. `refs/remotes/origin/main`), if symbolic.
    pub origin_head_ref: Option<String>,
    /// Short names of local branches under `refs/heads/`.
    pub local_branches: Vec<String>,
    /// Short name of the currently checked-out branch (`HEAD`), if not detached.
    pub current_branch: Option<String>,
}

/// Gather [`BaseBranchFacts`] for `repo_root`. Returns default (empty) facts when `repo_root`
/// is not inside a Git repository so `kalibr init` works in uninitialized directories too.
pub fn query_base_branch_facts(repo_root: &Path) -> BaseBranchFacts {
    if ensure_git_repo(repo_root).is_err() {
        return BaseBranchFacts::default();
    }

    let origin_head_ref = git_run(
        repo_root,
        &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"],
        &[],
    )
    .ok()
    .filter(crate::git::GitRun::success)
    .map(|run| run.stdout.trim().to_string())
    .filter(|s| !s.is_empty());

    let local_branches = git_output(
        repo_root,
        &["for-each-ref", "--format=%(refname)", "refs/heads/"],
    )
    .map(|out| {
        out.lines()
            .filter_map(|line| line.trim().strip_prefix("refs/heads/"))
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default();

    let current_branch = git_run(repo_root, &["symbolic-ref", "-q", "HEAD"], &[])
        .ok()
        .filter(crate::git::GitRun::success)
        .and_then(|run| {
            run.stdout
                .trim()
                .strip_prefix("refs/heads/")
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });

    BaseBranchFacts {
        origin_head_ref,
        local_branches,
        current_branch,
    }
}

/// Fails with `Error::Git` unless `repo_root` is inside a Git repository.
pub fn ensure_git_repo(repo_root: &Path) -> Result<()> {
    git_output(repo_root, &["rev-parse", "--git-dir"]).map(|_| ())
}

/// Canonical top-level of the worktree at `repo_root`, which must itself be that top-level
/// (a subdirectory is rejected). Works for linked worktrees, where `.git` is a file.
pub fn ensure_worktree_root(repo_root: &Path) -> Result<PathBuf> {
    let command = "git rev-parse --show-toplevel".to_string();
    let top = git_output(repo_root, &["rev-parse", "--show-toplevel"])?;
    let canonicalize = |path: &Path| {
        fs::canonicalize(path).map_err(|source| Error::Git {
            command: command.clone(),
            message: format!("cannot resolve `{}`: {source}", path.display()),
        })
    };
    let top = canonicalize(Path::new(top.trim_end_matches(['\n', '\r'])))?;
    let given = canonicalize(repo_root)?;
    if top != given {
        return Err(Error::Git {
            command,
            message: format!(
                "`{}` is not the repository top-level (`{}`)",
                repo_root.display(),
                top.display()
            ),
        });
    }
    Ok(top)
}

/// `false` only on an unborn `HEAD`: `HEAD` is a symbolic ref whose target ref does not exist.
/// Every other failure (not a repository, detached `HEAD` or branch tip pointing at a missing
/// object, ...) is an `Error::Git`.
pub fn head_exists(repo_root: &Path) -> Result<bool> {
    // `symbolic-ref -q` exits 1 (silently) when HEAD is detached; outside a repository it fails
    // too, and the commit check below reports that. Two processes on the common path.
    let head_ref = match git_output(repo_root, &["symbolic-ref", "-q", "HEAD"]) {
        Ok(out) => Some(out.trim().to_string()),
        Err(Error::Git { .. }) => None,
        Err(other) => return Err(other),
    };
    // HEAD resolves to a ref (or is detached): the commit it names must be readable.
    let commit = git_output(
        repo_root,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    );
    let Err(err) = commit else {
        return Ok(true);
    };
    // Unlike `show-ref`, this still succeeds for a ref whose object is missing, so a corrupt
    // branch tip is an error below and only a ref that does not exist is "unborn".
    if let Some(head_ref) = head_ref
        && git_output(repo_root, &["rev-parse", "--verify", "--quiet", &head_ref]).is_err()
    {
        return Ok(false);
    }
    Err(match err {
        Error::Git { command, message } => Error::Git {
            command,
            message: if message.starts_with("exited with") {
                "HEAD does not resolve to a readable commit".to_string()
            } else {
                message
            },
        },
        other => other,
    })
}

/// Absolute locations of the Git storage a repository's checkout uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitPaths {
    /// Common Git directory, shared by the main checkout and every linked worktree.
    pub common_dir: PathBuf,
    /// This checkout's index file (it may not exist yet).
    pub index: PathBuf,
    /// Object database directory.
    pub objects: PathBuf,
}

/// Resolve [`GitPaths`] with a single `git rev-parse` (it does not read the index); relative
/// answers are taken against `repo_root`.
pub fn git_paths(repo_root: &Path) -> Result<GitPaths> {
    let out = git_output(
        repo_root,
        &[
            "rev-parse",
            "--git-common-dir",
            "--git-path",
            "index",
            "--git-path",
            "objects",
        ],
    )?;
    let absolute = |line: &str| {
        let path = PathBuf::from(line);
        if path.is_absolute() {
            path
        } else {
            repo_root.join(path)
        }
    };
    let mut lines = out.lines();
    let mut next = || {
        lines.next().map(absolute).ok_or_else(|| Error::Git {
            command: "git rev-parse --git-common-dir --git-path index --git-path objects"
                .to_string(),
            message: "unexpected output".to_string(),
        })
    };
    Ok(GitPaths {
        common_dir: next()?,
        index: next()?,
        objects: next()?,
    })
}

/// A parsed stanza from `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorktreeEntry {
    pub(crate) path: PathBuf,
    /// Full ref (`refs/heads/main`), `None` for a detached or bare worktree.
    pub(crate) branch: Option<String>,
    /// The commit HEAD resolves to (`HEAD <oid>`); all zeros for an unborn branch.
    pub(crate) head: Option<String>,
    pub(crate) prunable: bool,
}

/// Parse `git worktree list --porcelain -z`: NUL-terminated `key value` fields, a record ends
/// with an empty field.
pub(crate) fn parse_worktrees(raw: &[u8]) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;
    for field in raw.split(|b| *b == 0) {
        let field = String::from_utf8_lossy(field);
        if field.is_empty() {
            entries.extend(current.take());
        } else if let Some(path) = field.strip_prefix("worktree ") {
            entries.extend(current.take());
            current = Some(WorktreeEntry {
                path: PathBuf::from(path),
                branch: None,
                head: None,
                prunable: false,
            });
        } else if let Some(entry) = current.as_mut() {
            if let Some(oid) = field.strip_prefix("HEAD ") {
                entry.head = Some(oid.to_string());
            } else if let Some(branch) = field.strip_prefix("branch ") {
                entry.branch = Some(branch.to_string());
            } else if field == "prunable" || field.starts_with("prunable ") {
                entry.prunable = true;
            }
        }
    }
    entries.extend(current);
    entries
}

/// Facts about a single first-parent commit in `<since>..HEAD`, used by `check --since`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryCommit {
    pub oid: String,
    pub trailers: Vec<String>,
    pub deleted_paths: Vec<String>,
    pub changed_paths: Vec<String>,
}

/// Query first-parent commits in `<since_oid>..HEAD`, collecting each commit's oid,
/// values for `trailer`, deleted paths, and all changed paths.
pub fn query_delivery_commits(
    repo_root: &Path,
    since_oid: &str,
    trailer: &str,
) -> Result<Vec<DeliveryCommit>> {
    if !is_valid_trailer_token(trailer) {
        return Err(Error::InvalidConfig {
            path: repo_root.join(CONFIG_FILE_NAME),
            message: format!("`trailer` must match ^[A-Za-z0-9][A-Za-z0-9-]*$, got `{trailer}`"),
        });
    }
    let format_arg =
        format!("--format=%x1e%H%x00%(trailers:key={trailer},valueonly,unfold,separator=%x1f)");
    let range = format!("{since_oid}..HEAD");
    let raw = run_git(
        repo_root,
        &[],
        &[
            "log",
            "--first-parent",
            "-m",
            "--no-renames",
            "--ignore-submodules=none",
            "--name-status",
            "-z",
            &format_arg,
            &range,
            "--",
        ],
        &[],
        None,
    )?;
    Ok(parse_delivery_commits(&raw))
}

/// Parse NUL/RS-delimited `git log --name-status -z` output produced by [`query_delivery_commits`].
pub(crate) fn parse_delivery_commits(raw: &[u8]) -> Vec<DeliveryCommit> {
    let mut commits = Vec::new();
    for record in raw.split(|&b| b == 0x1e) {
        if record.is_empty() {
            continue;
        }
        let mut parts = record.split(|&b| b == 0);
        let Some(oid_raw) = parts.next() else {
            continue;
        };
        let oid = String::from_utf8_lossy(oid_raw).trim().to_string();
        if oid.is_empty() {
            continue;
        }
        let trailers = parts
            .next()
            .map(|raw_trailers| {
                String::from_utf8_lossy(raw_trailers)
                    .split('\x1f')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let mut deleted_paths = Vec::new();
        let mut changed_paths = Vec::new();
        while let Some(status_raw) = parts.next() {
            let status_str = String::from_utf8_lossy(status_raw);
            let status = status_str.trim();
            if status.is_empty() {
                continue;
            }
            let Some(path_raw) = parts.next() else {
                break;
            };
            let path = String::from_utf8_lossy(path_raw).into_owned();
            if path.is_empty() {
                continue;
            }
            if status == "D" {
                deleted_paths.push(path.clone());
            }
            changed_paths.push(path);
        }

        commits.push(DeliveryCommit {
            oid,
            trailers,
            deleted_paths,
            changed_paths,
        });
    }
    commits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_worktree_records_with_branch_detached_and_prunable_entries() {
        let raw = b"worktree /r/main\0HEAD aaa\0branch refs/heads/main\0\0\
worktree /r/wt\0HEAD bbb\0detached\0\0\
worktree /r/gone\0HEAD ccc\0branch refs/heads/old\0prunable gitdir file points to non-existent location\0\0";
        assert_eq!(
            parse_worktrees(raw),
            [
                WorktreeEntry {
                    path: PathBuf::from("/r/main"),
                    branch: Some("refs/heads/main".to_string()),
                    head: Some("aaa".to_string()),
                    prunable: false
                },
                WorktreeEntry {
                    path: PathBuf::from("/r/wt"),
                    branch: None,
                    head: Some("bbb".to_string()),
                    prunable: false
                },
                WorktreeEntry {
                    path: PathBuf::from("/r/gone"),
                    branch: Some("refs/heads/old".to_string()),
                    head: Some("ccc".to_string()),
                    prunable: true
                },
            ]
        );
    }

    #[test]
    fn worktree_parser_tolerates_a_missing_final_terminator_and_empty_input() {
        assert!(parse_worktrees(b"").is_empty());
        let entries = parse_worktrees(b"worktree /r\0branch refs/heads/x\0");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].branch.as_deref(), Some("refs/heads/x"));
    }

    #[test]
    fn parse_worktrees_handles_spaces_newlines_and_bare_prunable() {
        let sample = concat!(
            "worktree /repo/main\0HEAD 1111111\0branch refs/heads/main\0\0",
            "worktree /repo/wt with space\0HEAD 2222222\0branch refs/heads/feat/foo\0\0",
            "worktree /repo/wt\nnewline\0HEAD 3333333\0branch refs/heads/feat/nl\0\0",
            "worktree /repo/wt-detached\0HEAD 4444444\0detached\0\0",
            "worktree /repo/wt-moved\0HEAD 5555555\0branch refs/heads/feat/gone\0prunable gitdir file points to non-existent location\0\0",
            "worktree /repo/wt-bare-prunable\0HEAD 6666666\0branch refs/heads/feat/gone2\0prunable\0\0",
        );
        assert_eq!(
            parse_worktrees(sample.as_bytes()),
            vec![
                WorktreeEntry {
                    path: PathBuf::from("/repo/main"),
                    branch: Some("refs/heads/main".to_string()),
                    head: Some("1111111".to_string()),
                    prunable: false,
                },
                WorktreeEntry {
                    path: PathBuf::from("/repo/wt with space"),
                    branch: Some("refs/heads/feat/foo".to_string()),
                    head: Some("2222222".to_string()),
                    prunable: false,
                },
                WorktreeEntry {
                    path: PathBuf::from("/repo/wt\nnewline"),
                    branch: Some("refs/heads/feat/nl".to_string()),
                    head: Some("3333333".to_string()),
                    prunable: false,
                },
                WorktreeEntry {
                    path: PathBuf::from("/repo/wt-detached"),
                    branch: None,
                    head: Some("4444444".to_string()),
                    prunable: false,
                },
                WorktreeEntry {
                    path: PathBuf::from("/repo/wt-moved"),
                    branch: Some("refs/heads/feat/gone".to_string()),
                    head: Some("5555555".to_string()),
                    prunable: true,
                },
                WorktreeEntry {
                    path: PathBuf::from("/repo/wt-bare-prunable"),
                    branch: Some("refs/heads/feat/gone2".to_string()),
                    head: Some("6666666".to_string()),
                    prunable: true,
                },
            ]
        );
    }

    #[test]
    fn parses_delivery_commits_from_nul_and_rs_delimited_git_log() {
        assert!(parse_delivery_commits(b"").is_empty());

        let raw = concat!(
            "\x1e1111111111111111111111111111111111111111\0\0\nD\0docs/work-items/A.md\0M\0src/my file.rs\0",
            "\x1e2222222222222222222222222222222222222222\0  X-1 \x1f\x1f X-2 \0",
            "\x1e3333333333333333333333333333333333333333\0A-1\0\nA\0docs/work-items/B.md\0",
        );
        assert_eq!(
            parse_delivery_commits(raw.as_bytes()),
            vec![
                DeliveryCommit {
                    oid: "1111111111111111111111111111111111111111".to_string(),
                    trailers: vec![],
                    deleted_paths: vec!["docs/work-items/A.md".to_string()],
                    changed_paths: vec![
                        "docs/work-items/A.md".to_string(),
                        "src/my file.rs".to_string(),
                    ],
                },
                DeliveryCommit {
                    oid: "2222222222222222222222222222222222222222".to_string(),
                    trailers: vec!["X-1".to_string(), "X-2".to_string()],
                    deleted_paths: vec![],
                    changed_paths: vec![],
                },
                DeliveryCommit {
                    oid: "3333333333333333333333333333333333333333".to_string(),
                    trailers: vec!["A-1".to_string()],
                    deleted_paths: vec![],
                    changed_paths: vec!["docs/work-items/B.md".to_string()],
                },
            ]
        );
    }
}
