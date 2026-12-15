use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::git::process::{GitRun, git_output, git_run};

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
    // `symbolic-ref -q` of `name`, `None` when it is not a symbolic ref.
    let symbolic_ref = |name: &str| {
        git_run(repo_root, &["symbolic-ref", "-q", name], &[])
            .ok()
            .filter(GitRun::success)
            .map(|run| run.stdout.trim().to_string())
            .filter(|target| !target.is_empty())
    };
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
    BaseBranchFacts {
        origin_head_ref: symbolic_ref("refs/remotes/origin/HEAD"),
        local_branches,
        current_branch: symbolic_ref("HEAD").and_then(|target| {
            target
                .strip_prefix("refs/heads/")
                .filter(|name| !name.is_empty())
                .map(str::to_string)
        }),
    }
}

/// Fails with `Error::Git` unless `repo_root` is inside a Git repository.
pub fn ensure_git_repo(repo_root: &Path) -> Result<()> {
    git_output(repo_root, &["rev-parse", "--git-dir"]).map(|_| ())
}

/// Canonical top-level of the worktree at `repo_root`, which must itself be that top-level
/// (a subdirectory is rejected). Works for linked worktrees, where `.git` is a file.
pub fn ensure_worktree_root(repo_root: &Path) -> Result<PathBuf> {
    open_worktree(repo_root).map(|(top, _)| top)
}

/// [`ensure_worktree_root`] and the worktree's [`GitPaths`], from a single `git rev-parse`
/// (it does not read the index).
pub fn open_worktree(repo_root: &Path) -> Result<(PathBuf, GitPaths)> {
    let command = "git rev-parse --show-toplevel".to_string();
    let out = git_output(
        repo_root,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-common-dir",
            "--git-path",
            "index",
            "--git-path",
            "objects",
        ],
    )?;
    let mut lines = out.lines();
    let canonicalize = |path: &Path| {
        fs::canonicalize(path).map_err(|source| Error::Git {
            command: command.clone(),
            message: format!("cannot resolve `{}`: {source}", path.display()),
        })
    };
    let top = canonicalize(Path::new(lines.next().unwrap_or_default()))?;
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
    let paths = GitPaths::parse(&top, lines)?;
    Ok((top, paths))
}

/// `false` only on an unborn `HEAD`: `HEAD` is a symbolic ref whose target ref does not exist.
/// Every other failure (not a repository, detached `HEAD` or branch tip pointing at a missing
/// object, ...) is an `Error::Git`. One process when `HEAD` names a readable commit.
pub fn head_exists(repo_root: &Path) -> Result<bool> {
    let commit = git_output(
        repo_root,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    );
    let Err(err) = commit else {
        return Ok(true);
    };
    // `symbolic-ref -q` exits 1 (silently) when HEAD is detached; outside a repository it fails
    // too, and `err` reports that. `rev-parse --verify` of the ref, unlike `show-ref`, still
    // succeeds for a ref whose object is missing, so a corrupt branch tip is an error below and
    // only a ref that does not exist is "unborn".
    let head_ref = match git_output(repo_root, &["symbolic-ref", "-q", "HEAD"]) {
        Ok(out) => Some(out.trim().to_string()),
        Err(Error::Git { .. }) => None,
        Err(other) => return Err(other),
    };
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

impl GitPaths {
    /// The three lines answered by `git rev-parse --git-common-dir --git-path index --git-path
    /// objects`; relative answers are taken against `repo_root`.
    fn parse<'a>(repo_root: &Path, mut lines: impl Iterator<Item = &'a str>) -> Result<Self> {
        let mut next = || {
            let line = lines.next().ok_or_else(|| Error::Git {
                command: "git rev-parse --git-common-dir --git-path index --git-path objects"
                    .to_string(),
                message: "unexpected output".to_string(),
            })?;
            Ok::<_, Error>(repo_root.join(line))
        };
        Ok(Self {
            common_dir: next()?,
            index: next()?,
            objects: next()?,
        })
    }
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
    GitPaths::parse(repo_root, out.lines())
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
}
