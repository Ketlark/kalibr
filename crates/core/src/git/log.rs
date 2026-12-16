//! Commit-history and object queries: `check --since` deliveries, `metrics` delivery and
//! commit logs, and batched blob reads.

use std::collections::BTreeSet;
use std::path::Path;

use crate::error::Result;
use crate::git::process::run_git;
use crate::git::repo::head_exists;
use crate::git::rules::{
    IMPL_MODEL_TRAILER, IMPL_THINKING_TRAILER, REVIEW_ISSUES_TRAILER, REVIEW_ROUNDS_TRAILER,
    REVIEW_WAIVED_TRAILER, REVIEWER_MODEL_TRAILER, REVIEWER_THINKING_TRAILER, check_trailer_config,
};

/// Facts about a single first-parent commit in `<since>..HEAD`, used by `check --since`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryCommit {
    pub oid: String,
    pub trailers: Vec<String>,
    pub deleted_paths: Vec<String>,
    pub changed_paths: Vec<String>,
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

/// A commit reachable from `HEAD` and the unfolded values of one trailer key on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrailerCommit {
    pub oid: String,
    pub values: Vec<String>,
}

/// Commits reachable from `HEAD`, newest first, with their non-empty `trailer` values.
/// Purely NUL-delimited (`%x00` record leader + `-z`), like [`query_delivery_commits`], so no
/// byte inside a trailer value can pose as a record boundary. Errors on an unborn `HEAD`.
pub fn query_trailer_commits(repo_root: &Path, trailer: &str) -> Result<Vec<TrailerCommit>> {
    check_trailer_config(repo_root, trailer)?;
    let format_arg =
        format!("--format=%x00%H%x00%(trailers:key={trailer},valueonly,unfold,separator=%x0a)");
    // The trailing `--` keeps a file named `HEAD` from making the revision ambiguous.
    let raw = run_git(
        repo_root,
        &[],
        &["log", "-z", &format_arg, "HEAD", "--"],
        &[],
        None,
    )?;
    Ok(parse_log_records(&raw, 2)
        .into_iter()
        .map(|record| TrailerCommit {
            oid: record.fields[0].trim().to_string(),
            values: parse_nl_trailer_values(record.fields[1].as_bytes()),
        })
        .collect())
}

/// Query first-parent commits in `<since_oid>..HEAD`, collecting each commit's oid,
/// values for `trailer`, deleted paths, and all changed paths.
pub fn query_delivery_commits(
    repo_root: &Path,
    since_oid: &str,
    trailer: &str,
) -> Result<Vec<DeliveryCommit>> {
    check_trailer_config(repo_root, trailer)?;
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
    /// The `Review-Waived` reason: the lot's required review was waived, not done.
    pub review_waived: Option<String>,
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
    check_trailer_config(repo_root, trailer)?;
    let format_arg = format!(
        "--format=%x00%H%x00%ct%x00\
         %(trailers:key={trailer},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={IMPL_MODEL_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={REVIEWER_MODEL_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={REVIEW_ROUNDS_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={REVIEW_ISSUES_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={IMPL_THINKING_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={REVIEWER_THINKING_TRAILER},valueonly,unfold,separator=%x0a)%x00\
         %(trailers:key={REVIEW_WAIVED_TRAILER},valueonly,unfold,separator=%x0a)"
    );
    let raw = run_numstat_log(repo_root, &format_arg, since_unix, until_unix)?;
    let mut entries = parse_delivery_log(&raw);
    entries.retain(|entry| !entry.work_items.is_empty());
    Ok(entries)
}

/// Run `git log --numstat -z` with `format_arg` over the non-merge commits reachable from `HEAD`
/// whose committer date is in `[since_unix, until_unix]`, newest first; empty on an unborn
/// `HEAD`.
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
    let listing = match run_git(
        repo_root,
        &[],
        &["log", "--no-merges", "-z", "--format=%H%x00%ct", "HEAD"],
        &[],
        None,
    ) {
        Ok(listing) => listing,
        // Only on failure: is `HEAD` unborn (no history) or broken (`head_exists` says why)?
        Err(err) => {
            return if head_exists(repo_root)? {
                Err(err)
            } else {
                Ok(Vec::new())
            };
        }
    };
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
    let raw = run_numstat_log(
        repo_root,
        "--format=%x00%H%x00%ct%x00%B",
        since_unix,
        until_unix,
    )?;
    Ok(parse_commit_log(&raw))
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
    // Fields: oid, timestamp, then the eight trailer fields in `query_delivery_log` order.
    parse_log_records(raw, 10)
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
                review_waived: first(9),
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
mod tests;
