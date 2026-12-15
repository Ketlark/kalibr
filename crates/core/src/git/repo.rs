use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::CONFIG_FILE_NAME;
use crate::error::{Error, Result};
use crate::git::process::{git_output, git_run, run_git};
use crate::git::rules::{
    IMPL_MODEL_TRAILER, IMPL_THINKING_TRAILER, REVIEW_ISSUES_TRAILER, REVIEW_ROUNDS_TRAILER,
    REVIEWER_MODEL_TRAILER, REVIEWER_THINKING_TRAILER, is_valid_trailer_token,
};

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

fn validate_trailer_config(repo_root: &Path, trailer: &str) -> Result<()> {
    if !is_valid_trailer_token(trailer) {
        return Err(Error::InvalidConfig {
            path: repo_root.join(CONFIG_FILE_NAME),
            message: format!("`trailer` must match ^[A-Za-z0-9][A-Za-z0-9-]*$, got `{trailer}`"),
        });
    }
    Ok(())
}

/// Split `\n`-delimited unfolded trailer values from `%(trailers:...,unfold,separator=%x0a)`.
fn parse_nl_trailer_values(raw: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(raw)
        .split('\n')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .collect()
}

/// One `git log -z` record: `fields` are the fixed `--format` fields after the `%x00` record
/// leader, `items` the non-empty NUL-terminated `--name-status` / `--numstat` tokens after them.
struct LogRecord {
    fields: Vec<String>,
    items: Vec<String>,
}

/// Split purely NUL-delimited `git log -z` output whose format is `%x00` + `field_count` fields
/// separated by `%x00`. Git forbids NUL in paths and commit messages, so no other byte can split
/// a record. Fields are taken by count, so empty fields never read as a record leader; item
/// tokens are never empty, so an empty token after the fields is the next record's leader.
/// Records cut short of `field_count` fields are dropped.
fn parse_log_records(raw: &[u8], field_count: usize) -> Vec<LogRecord> {
    let lossy = |token: &[u8]| String::from_utf8_lossy(token).into_owned();
    let mut records = Vec::new();
    let mut tokens = raw.split(|&b| b == 0).peekable();
    while let Some(leader) = tokens.next() {
        if !leader.is_empty() {
            continue;
        }
        let fields: Vec<String> = tokens.by_ref().take(field_count).map(lossy).collect();
        if fields.len() < field_count {
            break;
        }
        let mut items = Vec::new();
        while let Some(token) = tokens.next_if(|t| !t.is_empty()) {
            items.push(lossy(token));
        }
        records.push(LogRecord { fields, items });
    }
    records
}

/// Query first-parent commits in `<since_oid>..HEAD`, collecting each commit's oid,
/// values for `trailer`, deleted paths, and all changed paths.
pub fn query_delivery_commits(
    repo_root: &Path,
    since_oid: &str,
    trailer: &str,
) -> Result<Vec<DeliveryCommit>> {
    validate_trailer_config(repo_root, trailer)?;
    // Purely NUL-delimited fields (`%x00` record leader + `-z`), with `%x0a` between unfolded
    // trailer values: Git forbids NUL in paths and commit messages, and `unfold` forbids `\n`
    // inside a single trailer value, so control bytes (`0x1e`, `0x1f`) in paths or trailers
    // cannot split records.
    let format_arg =
        format!("--format=%x00%H%x00%(trailers:key={trailer},valueonly,unfold,separator=%x0a)");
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

/// Parse NUL-delimited `git log --name-status -z` output produced by [`query_delivery_commits`].
pub(crate) fn parse_delivery_commits(raw: &[u8]) -> Vec<DeliveryCommit> {
    let mut commits = Vec::new();
    // Fields: oid, trailer values (`\n`-joined). Items: `status, path` pairs.
    for record in parse_log_records(raw, 2) {
        let oid = record.fields[0].trim().to_string();
        if oid.is_empty() {
            continue;
        }
        let trailers = parse_nl_trailer_values(record.fields[1].as_bytes());

        let mut deleted_paths = Vec::new();
        let mut changed_paths = Vec::new();
        let (pairs, _) = record.items.as_chunks::<2>();
        for [status, path] in pairs {
            let status = status.trim();
            if status.is_empty() || path.is_empty() {
                continue;
            }
            if status == "D" {
                deleted_paths.push(path.clone());
            }
            changed_paths.push(path.clone());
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

/// One path's line churn from `git log --numstat -z`. Binary entries (`-`) report `0, 0`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NumstatEntry {
    pub added: u32,
    pub deleted: u32,
    pub path: String,
}

/// Non-merge delivery commit facts from `git log --numstat -z`, used by `metrics`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryLogEntry {
    pub oid: String,
    pub committed_at_unix: u64,
    pub work_items: Vec<String>,
    pub impl_model: Option<String>,
    pub impl_thinking: Option<String>,
    pub reviewer_model: Option<String>,
    pub reviewer_thinking: Option<String>,
    pub review_rounds: Option<u32>,
    pub review_issues: Vec<String>,
    pub numstat: Vec<NumstatEntry>,
}

/// Query non-merge commits reachable from `HEAD` within `[since_unix, until_unix]` (committer
/// date) carrying at least one `<trailer>` value, together with optional review trailers and
/// `--numstat` entries. Returns an empty list on an unborn `HEAD`.
pub fn query_delivery_log(
    repo_root: &Path,
    trailer: &str,
    since_unix: u64,
    until_unix: u64,
) -> Result<Vec<DeliveryLogEntry>> {
    validate_trailer_config(repo_root, trailer)?;
    if !head_exists(repo_root)? {
        return Ok(Vec::new());
    }
    let format_arg = format!(
        "--format=%x00%H%x00%ct%x00\
         %(trailers:key={trailer},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={IMPL_MODEL_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={REVIEWER_MODEL_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={REVIEW_ROUNDS_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={REVIEW_ISSUES_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={IMPL_THINKING_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={REVIEWER_THINKING_TRAILER},valueonly,unfold,separator=%x0a)"
    );
    let raw = run_numstat_log(repo_root, &format_arg, since_unix, until_unix)?;
    Ok(parse_delivery_log(&raw)
        .into_iter()
        .filter(|entry| {
            !entry.work_items.is_empty()
                && entry.committed_at_unix >= since_unix
                && entry.committed_at_unix <= until_unix
        })
        .collect())
}

/// Run `git log --numstat -z` with `format_arg` over the non-merge commits reachable from `HEAD`
/// whose committer date is in `[since_unix, until_unix]`, newest first.
///
/// Two passes, both plain Git: a cheap one without diffs lists every commit's committer date, the
/// window is selected here on those exact dates, and only the selected commits are diffed (oids
/// fed through stdin to `--no-walk=unsorted`). There is deliberately no `--since`: Git stops the
/// whole traversal at the first commit older than it, which drops newer commits behind it when
/// committer dates are not monotonic (rebases, clock skew). Diffing the whole history instead
/// would grow linearly with its size.
fn run_numstat_log(
    repo_root: &Path,
    format_arg: &str,
    since_unix: u64,
    until_unix: u64,
) -> Result<Vec<u8>> {
    let listing = run_git(
        repo_root,
        &[],
        &["log", "--no-merges", "-z", "--format=%H%x00%ct", "HEAD"],
        &[],
        None,
    )?;
    let tokens: Vec<&[u8]> = listing.split(|&b| b == 0).collect();
    let (pairs, _) = tokens.as_chunks::<2>();
    let mut stdin = String::new();
    for [oid, committed_at] in pairs {
        let Ok(committed_at) = String::from_utf8_lossy(committed_at).trim().parse::<u64>() else {
            continue;
        };
        if committed_at >= since_unix && committed_at <= until_unix {
            stdin.push_str(String::from_utf8_lossy(oid).trim());
            stdin.push('\n');
        }
    }
    if stdin.is_empty() {
        // Without revisions `git log --stdin` would fall back to `HEAD`.
        return Ok(Vec::new());
    }
    run_git(
        repo_root,
        &[],
        &[
            "log",
            "--no-walk=unsorted",
            "--stdin",
            "--no-merges",
            "--no-renames",
            "--root",
            "--ignore-submodules=none",
            "--numstat",
            "-z",
            format_arg,
        ],
        &[],
        Some(stdin.as_bytes()),
    )
}

/// Parse the trailing `--numstat -z` items of one `git log` record (leading newlines skipped,
/// binary `-` counts read as `0`).
fn parse_numstat_items(items: &[String]) -> Vec<NumstatEntry> {
    let mut numstat = Vec::new();
    for item in items {
        let stripped = item.trim_start_matches(['\n', '\r']);
        let mut fields = stripped.splitn(3, '\t');
        let (Some(added_raw), Some(deleted_raw), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        numstat.push(NumstatEntry {
            added: added_raw.trim().parse::<u32>().unwrap_or(0),
            deleted: deleted_raw.trim().parse::<u32>().unwrap_or(0),
            path: path.to_string(),
        });
    }
    numstat
}

/// Any non-merge commit's facts from `git log --numstat -z`, used by the `metrics` rework signal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitLogEntry {
    pub oid: String,
    pub committed_at_unix: u64,
    /// Full commit message (`%B`), subject first.
    pub message: String,
    pub numstat: Vec<NumstatEntry>,
}

/// Query every non-merge commit reachable from `HEAD` within `[since_unix, until_unix]`
/// (committer date) with its full message and `--numstat` entries. Returns an empty list on an
/// unborn `HEAD`.
pub fn query_commit_log(
    repo_root: &Path,
    since_unix: u64,
    until_unix: u64,
) -> Result<Vec<CommitLogEntry>> {
    if !head_exists(repo_root)? {
        return Ok(Vec::new());
    }
    let raw = run_numstat_log(
        repo_root,
        "--format=%x00%H%x00%ct%x00%B",
        since_unix,
        until_unix,
    )?;
    Ok(parse_commit_log(&raw)
        .into_iter()
        .filter(|entry| {
            entry.committed_at_unix >= since_unix && entry.committed_at_unix <= until_unix
        })
        .collect())
}

/// Parse NUL-delimited `git log --numstat -z` output produced by [`query_commit_log`].
pub(crate) fn parse_commit_log(raw: &[u8]) -> Vec<CommitLogEntry> {
    // Fields: oid, committer timestamp, full message.
    parse_log_records(raw, 3)
        .into_iter()
        .filter_map(|record| {
            let oid = record.fields[0].trim().to_string();
            let committed_at_unix = record.fields[1].trim().parse::<u64>().ok()?;
            if oid.is_empty() {
                return None;
            }
            Some(CommitLogEntry {
                oid,
                committed_at_unix,
                message: record.fields[2].clone(),
                numstat: parse_numstat_items(&record.items),
            })
        })
        .collect()
}

/// Parse NUL-delimited `git log --numstat -z` output produced by [`query_delivery_log`].
pub(crate) fn parse_delivery_log(raw: &[u8]) -> Vec<DeliveryLogEntry> {
    // Fields: oid, timestamp, then the seven trailer fields in `query_delivery_log` order.
    parse_log_records(raw, 9)
        .into_iter()
        .filter_map(|record| {
            let oid = record.fields[0].trim().to_string();
            let committed_at_unix = record.fields[1].trim().parse::<u64>().ok()?;
            if oid.is_empty() {
                return None;
            }
            let first = |idx: usize| {
                parse_nl_trailer_values(record.fields[idx].as_bytes())
                    .into_iter()
                    .next()
            };
            Some(DeliveryLogEntry {
                oid,
                committed_at_unix,
                work_items: parse_nl_trailer_values(record.fields[2].as_bytes()),
                impl_model: first(3),
                impl_thinking: first(7),
                reviewer_model: first(4),
                reviewer_thinking: first(8),
                review_rounds: first(5)
                    .and_then(|val| val.parse::<u32>().ok())
                    .filter(|&rounds| rounds >= 1),
                review_issues: parse_review_issues(record.fields[6].as_bytes()),
                numstat: parse_numstat_items(&record.items),
            })
        })
        .collect()
}

/// Parse comma-separated `Review-Issues` trailer values into a sorted, deduplicated list.
fn parse_review_issues(raw: &[u8]) -> Vec<String> {
    let mut issues = BTreeSet::new();
    for line in parse_nl_trailer_values(raw) {
        for token in line.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            issues.insert(token.to_string());
        }
    }
    issues.into_iter().collect()
}

/// Read multiple Git blob objects (`<rev>:<path>`) in a single `git cat-file --batch` call.
/// Each output slot matches the corresponding entry of `specs` (`None` if missing, non-blob,
/// or if the spec contains a newline/NUL).
pub fn read_git_blobs(repo_root: &Path, specs: &[String]) -> Result<Vec<Option<Vec<u8>>>> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    let mut valid_indices = Vec::with_capacity(specs.len());
    let mut stdin = String::new();
    for (idx, spec) in specs.iter().enumerate() {
        if !spec.is_empty() && !spec.contains(['\n', '\r', '\0']) {
            valid_indices.push(idx);
            stdin.push_str(spec);
            stdin.push('\n');
        }
    }
    let mut results = vec![None; specs.len()];
    if valid_indices.is_empty() {
        return Ok(results);
    }
    let raw = run_git(
        repo_root,
        &[],
        &["cat-file", "--batch"],
        &[],
        Some(stdin.as_bytes()),
    )?;
    let parsed = parse_cat_file_batch(&raw);
    for (idx, blob) in valid_indices.into_iter().zip(parsed) {
        results[idx] = blob;
    }
    Ok(results)
}

/// Parse `git cat-file --batch` output into one `Option<Vec<u8>>` per queried object
/// (`Some` only for `blob` objects; missing/ambiguous/non-blob entries become `None`).
pub(crate) fn parse_cat_file_batch(raw: &[u8]) -> Vec<Option<Vec<u8>>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(nl_rel) = raw[pos..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let header_end = pos + nl_rel;
        let header = String::from_utf8_lossy(&raw[pos..header_end]);
        let header = header.trim_end_matches('\r');
        pos = header_end + 1;

        let mut parts = header.split(' ');
        let found = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(oid), Some(kind), Some(size_str), None)
                if !oid.is_empty() && oid.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                size_str.parse::<usize>().ok().map(|size| (kind, size))
            }
            _ => None,
        };
        let Some((kind, size)) = found else {
            out.push(None);
            continue;
        };
        if pos.saturating_add(size) > raw.len() {
            out.push(None);
            break;
        }
        let content = &raw[pos..pos + size];
        pos += size;
        if raw.get(pos) == Some(&b'\n') {
            pos += 1;
        }
        if kind == "blob" {
            out.push(Some(content.to_vec()));
        } else {
            out.push(None);
        }
    }
    out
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
    fn parses_delivery_commits_from_nul_delimited_git_log() {
        assert!(parse_delivery_commits(b"").is_empty());

        let raw = concat!(
            "\01111111111111111111111111111111111111111\0\0\nD\0docs/work-items/A.md\0M\0src/my\x1efile.rs\0",
            "\02222222222222222222222222222222222222222\0  X-1\x1fA \n\n X-2 \0",
            "\03333333333333333333333333333333333333333\0A-1\0\nA\0docs/work-items/B.md\0M\0dir/line1\nline2\0",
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
                        "src/my\x1efile.rs".to_string(),
                    ],
                },
                DeliveryCommit {
                    oid: "2222222222222222222222222222222222222222".to_string(),
                    trailers: vec!["X-1\x1fA".to_string(), "X-2".to_string()],
                    deleted_paths: vec![],
                    changed_paths: vec![],
                },
                DeliveryCommit {
                    oid: "3333333333333333333333333333333333333333".to_string(),
                    trailers: vec!["A-1".to_string()],
                    deleted_paths: vec![],
                    changed_paths: vec![
                        "docs/work-items/B.md".to_string(),
                        "dir/line1\nline2".to_string(),
                    ],
                },
            ]
        );
    }

    #[test]
    fn parses_delivery_log_with_review_trailers_and_numstat_including_binary() {
        assert!(parse_delivery_log(b"").is_empty());

        let raw = concat!(
            "\01111111111111111111111111111111111111111\01700000100\0CORE-1\x1fx\n CORE-9 \0claude-opus\0gpt-5\02\0tests, bug , tests\0high\0medium\0",
            // Control bytes in a path (`0x1e`, `0x1f`) stay inside the numstat item.
            "\n12\t3\tsrc/li\x1eb\x1f.rs\0-\t-\tassets/logo.png\00\t15\tdocs/work-items/CORE-1.md\0",
            "\02222222222222222222222222222222222222222\01700000200\0CORE-2\0\0\0\0\0\0\0",
            "\n5\t0\ttests/a.rs\0",
            // Invalid rounds (0 or non-numeric) becomes None; empty diff stays empty.
            "\03333333333333333333333333333333333333333\01700000300\0CORE-3\0m1\0m2\00\0scope\nspec_drift\0low\0\0",
        );
        assert_eq!(
            parse_delivery_log(raw.as_bytes()),
            vec![
                DeliveryLogEntry {
                    oid: "1111111111111111111111111111111111111111".to_string(),
                    committed_at_unix: 1_700_000_100,
                    work_items: vec!["CORE-1\x1fx".to_string(), "CORE-9".to_string()],
                    impl_model: Some("claude-opus".to_string()),
                    impl_thinking: Some("high".to_string()),
                    reviewer_model: Some("gpt-5".to_string()),
                    reviewer_thinking: Some("medium".to_string()),
                    review_rounds: Some(2),
                    review_issues: vec!["bug".to_string(), "tests".to_string()],
                    numstat: vec![
                        NumstatEntry {
                            added: 12,
                            deleted: 3,
                            path: "src/li\x1eb\x1f.rs".to_string(),
                        },
                        NumstatEntry {
                            added: 0,
                            deleted: 0,
                            path: "assets/logo.png".to_string(),
                        },
                        NumstatEntry {
                            added: 0,
                            deleted: 15,
                            path: "docs/work-items/CORE-1.md".to_string(),
                        },
                    ],
                },
                DeliveryLogEntry {
                    oid: "2222222222222222222222222222222222222222".to_string(),
                    committed_at_unix: 1_700_000_200,
                    work_items: vec!["CORE-2".to_string()],
                    impl_model: None,
                    impl_thinking: None,
                    reviewer_model: None,
                    reviewer_thinking: None,
                    review_rounds: None,
                    review_issues: vec![],
                    numstat: vec![NumstatEntry {
                        added: 5,
                        deleted: 0,
                        path: "tests/a.rs".to_string(),
                    }],
                },
                DeliveryLogEntry {
                    oid: "3333333333333333333333333333333333333333".to_string(),
                    committed_at_unix: 1_700_000_300,
                    work_items: vec!["CORE-3".to_string()],
                    impl_model: Some("m1".to_string()),
                    impl_thinking: Some("low".to_string()),
                    reviewer_model: Some("m2".to_string()),
                    reviewer_thinking: None,
                    review_rounds: None,
                    review_issues: vec!["scope".to_string(), "spec_drift".to_string()],
                    numstat: vec![],
                },
            ]
        );
    }

    #[test]
    fn parses_commit_log_with_multiline_messages_numstat_and_empty_commits() {
        assert!(parse_commit_log(b"").is_empty());

        let raw = concat!(
            // Real framing: `%B` ends with a newline, then the `-z` terminator; control bytes in the
            // message or a path stay inside their field.
            "\01111111111111111111111111111111111111111\01700000100\0feat: a\x1e\n\nbody\x1f\n\nThis reverts commit abc.\n\0\n3\t1\tsrc/a b\x1e.rs\0-\t-\tlogo.png\0",
            "\02222222222222222222222222222222222222222\01700000200\0chore: empty\n\0",
            // Unparseable timestamp: record skipped.
            "\03333333333333333333333333333333333333333\0nope\0fix: x\n\0",
        );
        assert_eq!(
            parse_commit_log(raw.as_bytes()),
            vec![
                CommitLogEntry {
                    oid: "1111111111111111111111111111111111111111".to_string(),
                    committed_at_unix: 1_700_000_100,
                    message: "feat: a\x1e\n\nbody\x1f\n\nThis reverts commit abc.\n".to_string(),
                    numstat: vec![
                        NumstatEntry {
                            added: 3,
                            deleted: 1,
                            path: "src/a b\x1e.rs".to_string(),
                        },
                        NumstatEntry {
                            added: 0,
                            deleted: 0,
                            path: "logo.png".to_string(),
                        },
                    ],
                },
                CommitLogEntry {
                    oid: "2222222222222222222222222222222222222222".to_string(),
                    committed_at_unix: 1_700_000_200,
                    message: "chore: empty\n".to_string(),
                    numstat: vec![],
                },
            ]
        );
    }

    #[test]
    fn parses_cat_file_batch_blobs_missing_and_non_blobs() {
        assert!(parse_cat_file_batch(b"").is_empty());

        let raw = concat!(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa blob 5\nhello\n",
            "1111^:docs/work-items/NOPE.md missing\n",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb tree 4\ntree\n",
            "cccccccccccccccccccccccccccccccccccccccc blob 3\na\nb\n",
        );
        assert_eq!(
            parse_cat_file_batch(raw.as_bytes()),
            vec![Some(b"hello".to_vec()), None, None, Some(b"a\nb".to_vec()),]
        );
    }
}
