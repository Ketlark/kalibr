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
        findings.push(CheckFinding {
            code: "config_invalid".to_string(),
            severity: Severity::Error,
            subject: CONFIG_FILE_NAME.to_string(),
            message: format!("invalid `base_branch`: {}", err.message("gate")),
            fix_hint: Some(format!(
                "set `base_branch` in `{CONFIG_FILE_NAME}` to a valid ref (must not start with `-` or `~`, and contain only `[A-Za-z0-9._/@~-]`)"
            )),
        });
        return None;
    }

    if !config.base_branch.starts_with("refs/") {
        let local_ref = format!("refs/heads/{}", config.base_branch);
        let local_spec = format!("{local_ref}^{{commit}}");
        if let Ok(oid) = git_output(
            repo_root,
            &["rev-parse", "--verify", "--quiet", &local_spec],
        ) {
            return Some((local_ref, oid.trim().to_string()));
        }
    }

    let base_spec = format!("{}^{{commit}}", config.base_branch);
    if let Ok(oid) = git_output(repo_root, &["rev-parse", "--verify", "--quiet", &base_spec]) {
        return Some((config.base_branch.clone(), oid.trim().to_string()));
    }

    findings.push(CheckFinding {
        code: "base_branch_missing".to_string(),
        severity: Severity::Error,
        subject: config.base_branch.clone(),
        message: format!(
            "base branch `{}` does not resolve to an existing commit",
            config.base_branch
        ),
        fix_hint: Some(format!(
            "create branch `{}` or update `base_branch` in `{CONFIG_FILE_NAME}`",
            config.base_branch
        )),
    });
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
    for (idx, entry) in checked_worktrees(&worktrees_out).into_iter().enumerate() {
        if entry.prunable {
            continue;
        }
        let is_current = fs::canonicalize(&entry.path)
            .map(|p| p == top_level)
            .unwrap_or_else(|_| Path::new(&entry.path) == top_level);
        if is_current {
            continue;
        }
        let Some(branch) = entry.branch else {
            continue;
        };
        let Some(ids) = delivered_branches.get(&branch).cloned() else {
            continue;
        };
        if worktree_has_local_changes(Path::new(&entry.path)) {
            delivered_branches.remove(&branch);
            continue;
        }
        if idx > 0 {
            worktree_findings.push(CheckFinding {
                code: "worktree_delivered".to_string(),
                severity: Severity::Warn,
                subject: entry.path.clone(),
                message: format!(
                    "linked worktree `{}` is checked out on delivered branch `{branch}` ({})",
                    entry.path,
                    ids.join(", ")
                ),
                fix_hint: Some(format!("git worktree remove {}", shell_quote(&entry.path))),
            });
        }
    }

    for (branch, ids) in &delivered_branches {
        findings.push(CheckFinding {
            code: "branch_delivered".to_string(),
            severity: Severity::Warn,
            subject: branch.clone(),
            message: format!(
                "merged branch `{branch}` carries delivered `{}` trailer ({}) on its tip commit",
                config.trailer,
                ids.join(", ")
            ),
            fix_hint: Some(format!("git branch -d {}", shell_quote(branch))),
        });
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

#[derive(Debug, PartialEq, Eq)]
struct CheckedWorktree {
    path: String,
    branch: Option<String>,
    prunable: bool,
}

fn checked_worktrees(output: &str) -> Vec<CheckedWorktree> {
    parse_worktrees(output.as_bytes())
        .into_iter()
        .map(|entry| CheckedWorktree {
            path: entry.path.to_string_lossy().into_owned(),
            branch: entry
                .branch
                .as_deref()
                .and_then(|b| b.strip_prefix("refs/heads/"))
                .map(str::to_string),
            prunable: entry.prunable,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_porcelain_z_parser_handles_spaces_newlines_and_prunable() {
        let sample = concat!(
            "worktree /repo/main\0HEAD 1111111\0branch refs/heads/main\0\0",
            "worktree /repo/wt with space\0HEAD 2222222\0branch refs/heads/feat/foo\0\0",
            "worktree /repo/wt\nnewline\0HEAD 3333333\0branch refs/heads/feat/nl\0\0",
            "worktree /repo/wt-detached\0HEAD 4444444\0detached\0\0",
            "worktree /repo/wt-moved\0HEAD 5555555\0branch refs/heads/feat/gone\0prunable gitdir file points to non-existent location\0\0",
            "worktree /repo/wt-bare-prunable\0HEAD 6666666\0branch refs/heads/feat/gone2\0prunable\0\0",
        );
        assert_eq!(
            checked_worktrees(sample),
            vec![
                CheckedWorktree {
                    path: "/repo/main".to_string(),
                    branch: Some("main".to_string()),
                    prunable: false,
                },
                CheckedWorktree {
                    path: "/repo/wt with space".to_string(),
                    branch: Some("feat/foo".to_string()),
                    prunable: false,
                },
                CheckedWorktree {
                    path: "/repo/wt\nnewline".to_string(),
                    branch: Some("feat/nl".to_string()),
                    prunable: false,
                },
                CheckedWorktree {
                    path: "/repo/wt-detached".to_string(),
                    branch: None,
                    prunable: false,
                },
                CheckedWorktree {
                    path: "/repo/wt-moved".to_string(),
                    branch: Some("feat/gone".to_string()),
                    prunable: true,
                },
                CheckedWorktree {
                    path: "/repo/wt-bare-prunable".to_string(),
                    branch: Some("feat/gone2".to_string()),
                    prunable: true,
                },
            ]
        );
    }
}
