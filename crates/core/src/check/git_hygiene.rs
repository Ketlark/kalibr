use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::check::{CheckFinding, Severity};
use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::Result;
use crate::git::{git_output, parse_worktrees, shell_quote, validate_base_ref};

pub(super) fn check_base_branch(
    repo_root: &Path,
    config: &ProjectConfig,
    findings: &mut Vec<CheckFinding>,
) -> Option<(String, String)> {
    if let Err(err) = validate_base_ref(&config.base_branch) {
        findings.push(CheckFinding::new(
            "config_invalid",
            Severity::Error,
            CONFIG_FILE_NAME,
            format!("invalid `base_branch`: {}", err.message("gate")),
            format!(
                "set `base_branch` in `{CONFIG_FILE_NAME}` to a valid ref (must not start with `-` or `~`, and contain only `[A-Za-z0-9._/@~-]`)"
            ),
        ));
        return None;
    }

    let resolve = |spec: &str| {
        let spec = format!("{spec}^{{commit}}");
        git_output(repo_root, &["rev-parse", "--verify", "--quiet", &spec])
            .ok()
            .map(|oid| oid.trim().to_string())
    };
    // Prefer the local branch over a same-named tag or remote ref.
    if !config.base_branch.starts_with("refs/") {
        let local_ref = format!("refs/heads/{}", config.base_branch);
        if let Some(oid) = resolve(&local_ref) {
            return Some((local_ref, oid));
        }
    }
    if let Some(oid) = resolve(&config.base_branch) {
        return Some((config.base_branch.clone(), oid));
    }

    findings.push(CheckFinding::new(
        "base_branch_missing",
        Severity::Error,
        config.base_branch.clone(),
        format!(
            "base branch `{}` does not resolve to an existing commit",
            config.base_branch
        ),
        format!(
            "create branch `{}` or update `base_branch` in `{CONFIG_FILE_NAME}`",
            config.base_branch
        ),
    ));
    None
}

pub(super) fn check_git_hygiene(
    repo_root: &Path,
    top_level: &Path,
    config: &ProjectConfig,
    resolved_base: &str,
    base_oid: &str,
    findings: &mut Vec<CheckFinding>,
) -> Result<()> {
    let merged_arg = format!("--merged={resolved_base}");
    let format_arg = format!(
        "--format=%(HEAD)%09%(refname)%09%(objectname)%09%(trailers:key={},valueonly,unfold,separator=%x1f)",
        config.trailer
    );
    let branches_out = git_output(repo_root, &["branch", &merged_arg, &format_arg])?;

    let mut delivered_branches: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in branches_out.lines() {
        let mut parts = line.splitn(4, '\t');
        let (Some(head_marker), Some(refname), Some(tip_oid), Some(raw_trailers)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if head_marker == "*" || tip_oid.trim() == base_oid {
            continue;
        }
        let Some(branch) = refname.strip_prefix("refs/heads/") else {
            continue;
        };
        if branch == config.base_branch || refname == config.base_branch || refname == resolved_base
        {
            continue;
        }
        let ids: Vec<String> = raw_trailers
            .split('\x1f')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect();
        if ids.is_empty() {
            continue;
        }
        delivered_branches.insert(branch.to_string(), ids);
    }

    if delivered_branches.is_empty() {
        return Ok(());
    }

    let worktrees_out = git_output(repo_root, &["worktree", "list", "--porcelain", "-z"])?;
    let mut worktree_findings = Vec::new();
    // The first stanza in `git worktree list --porcelain -z` is always the main worktree (or bare
    // repository); linked worktrees are entries 1..N.
    for (idx, entry) in parse_worktrees(worktrees_out.as_bytes())
        .into_iter()
        .enumerate()
    {
        if entry.prunable {
            continue;
        }
        let is_current = fs::canonicalize(&entry.path)
            .map(|p| p == top_level)
            .unwrap_or_else(|_| entry.path == top_level);
        if is_current {
            continue;
        }
        let Some(branch) = entry
            .branch
            .as_deref()
            .and_then(|b| b.strip_prefix("refs/heads/"))
            .map(str::to_string)
        else {
            continue;
        };
        let path = entry.path.to_string_lossy().into_owned();
        let Some(ids) = delivered_branches.get(&branch).cloned() else {
            continue;
        };
        if worktree_has_local_changes(&entry.path) {
            delivered_branches.remove(&branch);
            continue;
        }
        if idx > 0 {
            worktree_findings.push(CheckFinding::new(
                "worktree_delivered",
                Severity::Warn,
                path.clone(),
                format!(
                    "linked worktree `{path}` is checked out on delivered branch `{branch}` ({})",
                    ids.join(", ")
                ),
                format!("git worktree remove {}", shell_quote(&path)),
            ));
        }
    }

    for (branch, ids) in &delivered_branches {
        findings.push(CheckFinding::new(
            "branch_delivered",
            Severity::Warn,
            branch.clone(),
            format!(
                "merged branch `{branch}` carries delivered `{}` trailer ({}) on its tip commit",
                config.trailer,
                ids.join(", ")
            ),
            format!("git branch -d {}", shell_quote(branch)),
        ));
    }
    findings.extend(worktree_findings);

    Ok(())
}

fn worktree_has_local_changes(wt_path: &Path) -> bool {
    git_output(
        wt_path,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            // Explicit: `status.showUntrackedFiles=no` must not hide untracked files here.
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    )
    .map(|out| !out.is_empty())
    .unwrap_or(true)
}
