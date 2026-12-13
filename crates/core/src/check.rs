use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::{Error, Result};
use crate::git::{ensure_worktree_root, git_output};
use crate::work_item::Board;

/// Severity of a repository check finding.
/// Ordered with `Error` before `Warn` so findings sort errors-first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warn,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single finding reported by [`run_check`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckFinding {
    pub code: String,
    pub severity: Severity,
    pub subject: String,
    pub message: String,
    pub fix_hint: Option<String>,
}

/// Deterministic, read-only health report for a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckReport {
    pub ok: bool,
    pub errors: u32,
    pub warnings: u32,
    pub findings: Vec<CheckFinding>,
}

impl CheckReport {
    fn from_findings(mut findings: Vec<CheckFinding>) -> Self {
        findings.sort_by(|a, b| {
            (a.severity, &a.code, &a.subject, &a.message, &a.fix_hint).cmp(&(
                b.severity,
                &b.code,
                &b.subject,
                &b.message,
                &b.fix_hint,
            ))
        });

        let errors = u32::try_from(
            findings
                .iter()
                .filter(|f| f.severity == Severity::Error)
                .count(),
        )
        .unwrap_or(u32::MAX);
        let warnings = u32::try_from(
            findings
                .iter()
                .filter(|f| f.severity == Severity::Warn)
                .count(),
        )
        .unwrap_or(u32::MAX);

        Self {
            ok: errors == 0,
            errors,
            warnings,
            findings,
        }
    }
}

/// Run read-only repository health and delivery contract checks at `repo_root`.
///
/// Fails with `Err` only if `repo_root` is not a Git worktree top-level (or an unexpected Git
/// command fails). Every contract, backlog, and Git hygiene issue is reported as a finding so
/// independent checks still run.
pub fn run_check(repo_root: &Path) -> Result<CheckReport> {
    let top_level = ensure_worktree_root(repo_root)?;
    let mut findings = Vec::new();

    let config = match ProjectConfig::load(repo_root) {
        Ok(cfg) => cfg,
        Err(err) => {
            let fix_hint = match err {
                Error::ConfigNotFound { .. } => {
                    "run `kalibr init` to create `.delivery.toml`".to_string()
                }
                _ => "fix `.delivery.toml` so it parses and passes validation".to_string(),
            };
            findings.push(CheckFinding {
                code: "config_invalid".to_string(),
                severity: Severity::Error,
                subject: CONFIG_FILE_NAME.to_string(),
                message: err.to_string(),
                fix_hint: Some(fix_hint),
            });
            return Ok(CheckReport::from_findings(findings));
        }
    };

    check_gate(&config, &mut findings);

    let (backlog_findings, hygiene_result) = std::thread::scope(|scope| {
        let spawn_result = std::thread::Builder::new()
            .name("kalibr-check-hygiene".to_string())
            .spawn_scoped(scope, || -> Result<Vec<CheckFinding>> {
                let mut local = Vec::new();
                if let Some(resolved_base) = check_base_branch(repo_root, &config, &mut local) {
                    check_git_hygiene(repo_root, &top_level, &config, &resolved_base, &mut local)?;
                }
                Ok(local)
            });

        let mut backlog_local = Vec::new();
        check_backlog(repo_root, &top_level, &config, &mut backlog_local);

        let hygiene_res = match spawn_result {
            Ok(handle) => match handle.join() {
                Ok(res) => res,
                Err(_) => Err(Error::Git {
                    command: "git check hygiene".to_string(),
                    message: "worker thread panicked while checking Git hygiene".to_string(),
                }),
            },
            Err(err) => Err(Error::Git {
                command: "git check hygiene".to_string(),
                message: format!("failed to spawn Git hygiene worker thread: {err}"),
            }),
        };
        (backlog_local, hygiene_res)
    });

    findings.extend(backlog_findings);
    findings.extend(hygiene_result?);

    Ok(CheckReport::from_findings(findings))
}

fn check_gate(config: &ProjectConfig, findings: &mut Vec<CheckFinding>) {
    let Some(gate) = &config.gate else {
        findings.push(CheckFinding {
            code: "gate_missing".to_string(),
            severity: Severity::Error,
            subject: "[gate]".to_string(),
            message: format!("no `[gate]` configured in `{CONFIG_FILE_NAME}`"),
            fix_hint: Some("add `[gate]` with `command = \"...\"` in `.delivery.toml`".to_string()),
        });
        return;
    };

    for token in find_malformed_gate_placeholders(&gate.command) {
        findings.push(CheckFinding {
            code: "gate_placeholder_malformed".to_string(),
            severity: Severity::Warn,
            subject: token.clone(),
            message: format!(
                "unsupported placeholder `{token}` in `[gate].command`; only `{{{{base}}}}` is expanded"
            ),
            fix_hint: Some(format!(
                "replace `{token}` with `{{{{base}}}}` or confirm it is intended for the shell command"
            )),
        });
    }
}

fn find_malformed_gate_placeholders(command: &str) -> Vec<String> {
    let mut malformed = BTreeSet::new();
    let mut rest = command;
    while let Some(start) = rest.find("{{") {
        let after_open = &rest[start + 2..];
        let next_close = after_open.find("}}");
        let next_open = after_open.find("{{");
        match (next_close, next_open) {
            (Some(end), None) => {
                let token = format!("{{{{{}}}}}", &after_open[..end]);
                if token != "{{base}}" {
                    malformed.insert(token);
                }
                rest = &after_open[end + 2..];
            }
            (Some(end), Some(open)) if end < open => {
                let token = format!("{{{{{}}}}}", &after_open[..end]);
                if token != "{{base}}" {
                    malformed.insert(token);
                }
                rest = &after_open[end + 2..];
            }
            (_, Some(open)) => {
                let chunk = &after_open[..open];
                let len = chunk.find(char::is_whitespace).unwrap_or(chunk.len());
                malformed.insert(format!("{{{{{}", &chunk[..len]));
                rest = &after_open[open..];
            }
            (None, None) => {
                let len = after_open
                    .find(char::is_whitespace)
                    .unwrap_or(after_open.len());
                malformed.insert(format!("{{{{{}", &after_open[..len]));
                break;
            }
        }
    }
    malformed.into_iter().collect()
}

fn check_base_branch(
    repo_root: &Path,
    config: &ProjectConfig,
    findings: &mut Vec<CheckFinding>,
) -> Option<String> {
    if let Err(err) = crate::gate::validate_base(&config.base_branch) {
        findings.push(CheckFinding {
            code: "config_invalid".to_string(),
            severity: Severity::Error,
            subject: CONFIG_FILE_NAME.to_string(),
            message: format!("invalid `base_branch`: {err}"),
            fix_hint: Some(format!(
                "set `base_branch` in `{CONFIG_FILE_NAME}` to a valid ref (must not start with `-` or `~`, and contain only `[A-Za-z0-9._/@~-]`)"
            )),
        });
        return None;
    }

    if !config.base_branch.starts_with("refs/") {
        let local_ref = format!("refs/heads/{}", config.base_branch);
        let local_spec = format!("{local_ref}^{{commit}}");
        if git_output(
            repo_root,
            &["rev-parse", "--verify", "--quiet", &local_spec],
        )
        .is_ok()
        {
            return Some(local_ref);
        }
    }

    let base_spec = format!("{}^{{commit}}", config.base_branch);
    if git_output(repo_root, &["rev-parse", "--verify", "--quiet", &base_spec]).is_ok() {
        return Some(config.base_branch.clone());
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

fn check_backlog(
    repo_root: &Path,
    top_level: &Path,
    config: &ProjectConfig,
    findings: &mut Vec<CheckFinding>,
) {
    let relative_dir: PathBuf = Path::new(&config.work_items_dir).components().collect();
    let dir = repo_root.join(&relative_dir);
    let dir_missing = matches!(
        fs::symlink_metadata(&dir),
        Err(ref err) if err.kind() == ErrorKind::NotFound
    );

    let board = match Board::load_with_top_level(repo_root, top_level, config) {
        Ok(board) => board,
        Err(err) => {
            findings.push(CheckFinding {
                code: "backlog_invalid".to_string(),
                severity: Severity::Error,
                subject: config.work_items_dir.clone(),
                message: err.to_string(),
                fix_hint: Some("fix the invalid work item or backlog directory error".to_string()),
            });
            return;
        }
    };

    if dir_missing {
        findings.push(CheckFinding {
            code: "work_items_dir_missing".to_string(),
            severity: Severity::Warn,
            subject: config.work_items_dir.clone(),
            message: format!(
                "work items directory `{}` does not exist (treated as an empty backlog)",
                config.work_items_dir
            ),
            fix_hint: Some(format!(
                "Git drops empty directories once every item is delivered; create `{}` when adding new work items",
                config.work_items_dir
            )),
        });
    }

    let open_ids: BTreeSet<&str> = board.items.iter().map(|i| i.meta.id.as_str()).collect();
    let delivered_ids: BTreeSet<&str> = board.delivered.iter().map(String::as_str).collect();

    for cycle in &board.cycles {
        let (subject, message) = if cycle.len() == 1 {
            let id = &cycle[0];
            (id.clone(), format!("work item `{id}` depends on itself"))
        } else {
            let label = cycle.join(" <-> ");
            (
                label,
                format!("dependency cycle involving {}", cycle.join(", ")),
            )
        };
        findings.push(CheckFinding {
            code: "dependency_cycle".to_string(),
            severity: Severity::Error,
            subject,
            message,
            fix_hint: Some("break the cycle by removing one of the `depends_on` edges".to_string()),
        });
    }

    let mut dangling_deps: Vec<(&str, &Path, &str)> = Vec::new();
    for item in &board.items {
        let id = item.meta.id.as_str();

        let dangling: BTreeSet<&str> = item
            .meta
            .depends_on
            .iter()
            .map(String::as_str)
            .filter(|dep| !open_ids.contains(dep) && !delivered_ids.contains(dep))
            .collect();
        for dep in dangling {
            dangling_deps.push((id, item.path.as_path(), dep));
        }

        if delivered_ids.contains(id) {
            findings.push(CheckFinding {
                code: "item_reopened".to_string(),
                severity: Severity::Warn,
                subject: id.to_string(),
                message: format!(
                    "open work item `{id}` already appears in delivered `{}` Git trailers",
                    config.trailer
                ),
                fix_hint: Some(format!(
                    "delete `{}` if delivery forgot to remove it, or keep it if intentionally reopened",
                    item.path.display()
                )),
            });
        }

        if item.body.trim().is_empty() {
            findings.push(CheckFinding {
                code: "item_body_empty".to_string(),
                severity: Severity::Warn,
                subject: id.to_string(),
                message: format!("work item `{id}` has an empty Markdown body"),
                fix_hint: Some(format!(
                    "add context and an `## Acceptance criteria` section to `{}`",
                    item.path.display()
                )),
            });
        } else if !has_acceptance_heading(&item.body) {
            findings.push(CheckFinding {
                code: "item_missing_acceptance".to_string(),
                severity: Severity::Warn,
                subject: id.to_string(),
                message: format!(
                    "work item `{id}` has no Markdown heading matching `acceptance criteria`"
                ),
                fix_hint: Some(format!(
                    "add an `## Acceptance criteria` heading to `{}`",
                    item.path.display()
                )),
            });
        }
    }

    if !dangling_deps.is_empty() {
        let is_shallow = git_output(repo_root, &["rev-parse", "--is-shallow-repository"])
            .ok()
            .is_some_and(|out| out.trim() == "true");

        if is_shallow {
            findings.push(CheckFinding {
                code: "history_shallow".to_string(),
                severity: Severity::Warn,
                subject: "git".to_string(),
                message: "repository is a shallow clone; delivery history is incomplete so unresolved dependencies cannot be confirmed as typos".to_string(),
                fix_hint: Some("git fetch --unshallow".to_string()),
            });
        }

        for (id, item_path, dep) in dangling_deps {
            let (severity, message, fix_hint) = if is_shallow {
                (
                    Severity::Warn,
                    format!(
                        "work item `{id}` depends on `{dep}`, which is not open or in the shallow delivery history"
                    ),
                    format!(
                        "run `git fetch --unshallow` to verify whether `{dep}` was delivered earlier, or fix the ID in `{}`",
                        item_path.display()
                    ),
                )
            } else {
                (
                    Severity::Error,
                    format!(
                        "work item `{id}` depends on `{dep}`, which is neither open nor delivered"
                    ),
                    format!(
                        "fix the typo in `{}` or create `{}/{dep}.md`",
                        item_path.display(),
                        config.work_items_dir
                    ),
                )
            };
            findings.push(CheckFinding {
                code: "dependency_dangling".to_string(),
                severity,
                subject: format!("{id} -> {dep}"),
                message,
                fix_hint: Some(fix_hint),
            });
        }
    }
}

fn has_acceptance_heading(body: &str) -> bool {
    let mut open_fence: Option<(u8, usize)> = None;

    for line in body.lines() {
        if let Some((fence_char, open_len)) = open_fence {
            if is_closing_fence(line, fence_char, open_len) {
                open_fence = None;
            }
            continue;
        }
        if let Some(fence) = parse_opening_fence(line) {
            open_fence = Some(fence);
            continue;
        }

        let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
        if leading_spaces > 3 {
            continue;
        }
        let after_spaces = &line[leading_spaces..];
        let hashes = after_spaces.bytes().take_while(|&b| b == b'#').count();
        if !(1..=6).contains(&hashes) {
            continue;
        }
        let rest = &after_spaces[hashes..];
        if !rest.starts_with(' ') && !rest.starts_with('\t') {
            continue;
        }
        let title = rest
            .trim()
            .trim_end_matches('#')
            .trim_end_matches([' ', '\t']);
        if title.to_ascii_lowercase().contains("acceptance criteria") {
            return true;
        }
    }

    false
}

fn parse_opening_fence(line: &str) -> Option<(u8, usize)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let after_spaces = &line[leading_spaces..];
    let first = *after_spaces.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let run_len = after_spaces.bytes().take_while(|&b| b == first).count();
    if run_len < 3 {
        return None;
    }
    let info = &after_spaces[run_len..];
    if first == b'`' && info.as_bytes().contains(&b'`') {
        return None;
    }
    Some((first, run_len))
}

fn is_closing_fence(line: &str, fence_char: u8, open_len: usize) -> bool {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return false;
    }
    let after_spaces = &line[leading_spaces..];
    let run_len = after_spaces
        .bytes()
        .take_while(|&b| b == fence_char)
        .count();
    if run_len < open_len {
        return false;
    }
    after_spaces[run_len..].trim().is_empty()
}

pub(crate) fn shell_quote(value: &str) -> String {
    let is_safe = !value.is_empty()
        && !value.starts_with('=')
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'.' | b'_' | b'/' | b'@' | b'+' | b'=' | b':' | b',' | b'-'
                )
        });
    if is_safe {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn check_git_hygiene(
    repo_root: &Path,
    top_level: &Path,
    config: &ProjectConfig,
    resolved_base: &str,
    findings: &mut Vec<CheckFinding>,
) -> Result<()> {
    let merged_arg = format!("--merged={resolved_base}");
    let format_arg = format!(
        "--format=%(HEAD)%09%(refname)%09%(trailers:key={},valueonly,unfold,separator=%x1f)",
        config.trailer
    );
    let branches_out = git_output(repo_root, &["branch", &merged_arg, &format_arg])?;

    let mut delivered_branches: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in branches_out.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(head_marker), Some(refname), Some(raw_trailers)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if head_marker == "*" {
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

    if delivered_branches.is_empty() {
        return Ok(());
    }

    let worktrees_out = git_output(repo_root, &["worktree", "list", "--porcelain", "-z"])?;
    // The first stanza in `git worktree list --porcelain -z` is always the main worktree (or bare
    // repository); linked worktrees are entries 1..N.
    for entry in parse_worktree_porcelain_z(&worktrees_out)
        .into_iter()
        .skip(1)
    {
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
        let Some(ids) = delivered_branches.get(&branch) else {
            continue;
        };
        findings.push(CheckFinding {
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

    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct WorktreeEntry {
    path: String,
    branch: Option<String>,
    prunable: bool,
}

fn parse_worktree_porcelain_z(output: &str) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;

    for record in output.split('\0') {
        if record.is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }
        if let Some(path) = record.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            current = Some(WorktreeEntry {
                path: path.to_string(),
                branch: None,
                prunable: false,
            });
        } else if let Some(entry) = current.as_mut() {
            if let Some(branch_ref) = record.strip_prefix("branch ") {
                if let Some(branch) = branch_ref.strip_prefix("refs/heads/") {
                    entry.branch = Some(branch.to_string());
                }
            } else if record == "prunable" || record.starts_with("prunable ") {
                entry.prunable = true;
            }
        }
    }
    if let Some(entry) = current {
        entries.push(entry);
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_as_str_and_display_cover_all_variants() {
        for (severity, expected) in [(Severity::Error, "error"), (Severity::Warn, "warn")] {
            assert_eq!(severity.as_str(), expected);
            assert_eq!(severity.to_string(), expected);
        }
    }

    #[test]
    fn check_report_from_findings_sorts_deterministically_and_counts_asymmetrically() {
        let report = CheckReport::from_findings(vec![
            CheckFinding {
                code: "b".to_string(),
                severity: Severity::Warn,
                subject: "s2".to_string(),
                message: "m".to_string(),
                fix_hint: None,
            },
            CheckFinding {
                code: "a".to_string(),
                severity: Severity::Warn,
                subject: "s1".to_string(),
                message: "m".to_string(),
                fix_hint: None,
            },
            CheckFinding {
                code: "z".to_string(),
                severity: Severity::Error,
                subject: "s3".to_string(),
                message: "m".to_string(),
                fix_hint: None,
            },
        ]);
        assert!(!report.ok);
        assert_eq!(report.errors, 1);
        assert_eq!(report.warnings, 2);
        let codes: Vec<&str> = report.findings.iter().map(|f| f.code.as_str()).collect();
        assert_eq!(codes, vec!["z", "a", "b"]);

        let warn_only = CheckReport::from_findings(vec![CheckFinding {
            code: "w".to_string(),
            severity: Severity::Warn,
            subject: "s".to_string(),
            message: "m".to_string(),
            fix_hint: None,
        }]);
        assert!(warn_only.ok);
        assert_eq!(warn_only.errors, 0);
        assert_eq!(warn_only.warnings, 1);
    }

    #[test]
    fn shell_quote_leaves_safe_names_unchanged_and_quotes_metacharacters() {
        assert_eq!(shell_quote("feat/delivered"), "feat/delivered");
        assert_eq!(
            shell_quote("/tmp/repo-1_2.3@a+b=c:d,e"),
            "/tmp/repo-1_2.3@a+b=c:d,e"
        );
        assert_eq!(shell_quote("=ls"), "'=ls'");
        assert_eq!(shell_quote("a=b"), "a=b");
        assert_eq!(shell_quote("feat;echo"), "'feat;echo'");
        assert_eq!(shell_quote("/tmp/my worktree"), "'/tmp/my worktree'");
        assert_eq!(shell_quote("it's/a'branch"), "'it'\\''s/a'\\''branch'");
        assert_eq!(shell_quote("/tmp/wt\nline2"), "'/tmp/wt\nline2'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn malformed_placeholder_detector_catches_bad_and_unterminated_tokens() {
        assert!(find_malformed_gate_placeholders("cargo test --workspace").is_empty());
        assert!(find_malformed_gate_placeholders("git diff {{base}}..HEAD").is_empty());
        assert_eq!(
            find_malformed_gate_placeholders("git diff {{base_branch}}..HEAD && echo {{ base }}"),
            vec!["{{ base }}".to_string(), "{{base_branch}}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("echo {{foo}} {{foo}} {{}}"),
            vec!["{{foo}}".to_string(), "{{}}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("git diff {{base}"),
            vec!["{{base}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("git diff {{base} && echo {{base}}"),
            vec!["{{base}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("git diff {{base} && echo {{other}}"),
            vec!["{{base}".to_string(), "{{other}}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("echo {{"),
            vec!["{{".to_string()]
        );
        // Empty and multi-char tokens followed immediately by another token exercise `end + 2`
        // for both `end == 0` (underflow on `-`) and `end > 2` (overshoot on `*`).
        assert_eq!(
            find_malformed_gate_placeholders("echo {{}} {{foo}}"),
            vec!["{{foo}}".to_string(), "{{}}".to_string()]
        );
        assert_eq!(
            find_malformed_gate_placeholders("echo {{abcd}}{{foo}}"),
            vec!["{{abcd}}".to_string(), "{{foo}}".to_string()]
        );
    }

    #[test]
    fn acceptance_heading_matcher_handles_levels_case_and_nested_fences() {
        assert!(has_acceptance_heading("## Acceptance criteria\n- ok\n"));
        assert!(has_acceptance_heading("   ### ACCEPTANCE CRITERIA ##\n"));
        assert!(has_acceptance_heading("# Acceptance Criteria:\n"));
        assert!(!has_acceptance_heading(
            "Acceptance criteria without hash\n"
        ));
        assert!(!has_acceptance_heading("##Acceptance criteria\n"));
        assert!(!has_acceptance_heading("####### Acceptance criteria\n"));
        assert!(!has_acceptance_heading(
            "```markdown\n## Acceptance criteria\n```\n"
        ));
        // 4-backtick fence containing a 3-backtick fence and a heading inside.
        assert!(!has_acceptance_heading(
            "````markdown\n```\n## Acceptance criteria\n```\n````\n"
        ));
        // 4-tilde fence containing a 3-tilde fence and a heading inside.
        assert!(!has_acceptance_heading(
            "~~~~markdown\n~~~\n## Acceptance criteria\n~~~\n~~~~\n"
        ));
        // Closing fence with trailing non-whitespace text does not close the fence.
        assert!(!has_acceptance_heading(
            "```\n```not-closed\n## Acceptance criteria\n```\n"
        ));
        // Longer closing fence closes properly and allows headings afterwards.
        assert!(has_acceptance_heading(
            "```\ncode\n`````   \n## Acceptance criteria\n"
        ));
        assert!(has_acceptance_heading(
            "~~~~\n~~~\ncode\n~~~~~\n## Acceptance criteria\n"
        ));
        // Tab separator after hashes is valid ATX heading syntax.
        assert!(has_acceptance_heading("##\tAcceptance criteria\n"));
        // 4 leading spaces is an indented code block, never an ATX heading or fence delimiter.
        assert!(!has_acceptance_heading("    ## Acceptance criteria\n"));
        assert!(has_acceptance_heading("    ```\n## Acceptance criteria\n"));
        assert!(!has_acceptance_heading(
            "   ```\n## Acceptance criteria\n   ```\n"
        ));
        assert!(has_acceptance_heading(
            "   ```\ncode\n   ```\n## Acceptance criteria\n"
        ));
        assert!(!has_acceptance_heading(
            "```\n    ```\n## Acceptance criteria\n```\n"
        ));
        // Fewer than 3 fence chars or a backtick inside a backtick fence info string is not a fence;
        // a backtick inside a tilde fence info string still opens a tilde fence.
        assert!(has_acceptance_heading("``\n## Acceptance criteria\n"));
        assert!(has_acceptance_heading(
            "```foo`bar\n## Acceptance criteria\n"
        ));
        assert!(!has_acceptance_heading(
            "~~~foo`bar\n## Acceptance criteria\n~~~\n"
        ));
    }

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
            parse_worktree_porcelain_z(sample),
            vec![
                WorktreeEntry {
                    path: "/repo/main".to_string(),
                    branch: Some("main".to_string()),
                    prunable: false,
                },
                WorktreeEntry {
                    path: "/repo/wt with space".to_string(),
                    branch: Some("feat/foo".to_string()),
                    prunable: false,
                },
                WorktreeEntry {
                    path: "/repo/wt\nnewline".to_string(),
                    branch: Some("feat/nl".to_string()),
                    prunable: false,
                },
                WorktreeEntry {
                    path: "/repo/wt-detached".to_string(),
                    branch: None,
                    prunable: false,
                },
                WorktreeEntry {
                    path: "/repo/wt-moved".to_string(),
                    branch: Some("feat/gone".to_string()),
                    prunable: true,
                },
                WorktreeEntry {
                    path: "/repo/wt-bare-prunable".to_string(),
                    branch: Some("feat/gone2".to_string()),
                    prunable: true,
                },
            ]
        );
    }
}
