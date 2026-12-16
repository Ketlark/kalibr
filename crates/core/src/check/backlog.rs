use std::collections::BTreeSet;
use std::path::Path;

use crate::check::{CheckFinding, Severity};
use crate::config::ProjectConfig;
use crate::error::Error;
use crate::git::git_output;
use crate::markdown::{is_closing_fence, parse_opening_fence};
use crate::work_item::{
    Board, RemovedPriority, WorkItemError, path_glob_problem, removed_priority_items,
};

pub(super) fn check_backlog(
    repo_root: &Path,
    top_level: &Path,
    config: &ProjectConfig,
    findings: &mut Vec<CheckFinding>,
) {
    let board = match Board::load_with_top_level(repo_root, top_level, config) {
        Ok(board) => board,
        Err(err) => {
            // `Board::load` stops at the first invalid file: name every item still on a
            // removed `priority` instead of the first one only.
            let removed = removed_priority_items(repo_root, top_level, config).unwrap_or_default();
            for (id, path, value) in removed {
                let (code, message, fix_hint) = match value {
                    RemovedPriority::Waiting => (
                        "item_priority_waiting",
                        format!(
                            "work item `{id}` has `priority = \"waiting\"`, which no longer exists: a hold is not a priority"
                        ),
                        format!(
                            "in `{}`, set the real priority and `on_hold = \"<reason>\"`",
                            path.display()
                        ),
                    ),
                    RemovedPriority::Later => (
                        "item_priority_later",
                        format!(
                            "work item `{id}` has `priority = \"later\"`, which was removed in 0.3.0: priority only orders ready work"
                        ),
                        format!(
                            "in `{}`, use `priority = \"p3\"`, and `on_hold = \"<reason>\"` if the item must not be offered",
                            path.display()
                        ),
                    ),
                };
                findings.push(CheckFinding::new(
                    code,
                    Severity::Error,
                    id.as_str(),
                    message,
                    fix_hint,
                ));
            }
            // The load stopped on a removed priority: its finding above says it all. Any other
            // error is a second problem of the backlog and is reported as well.
            if !matches!(err, Error::WorkItem(WorkItemError::RemovedPriority { .. })) {
                findings.push(CheckFinding::new(
                    "backlog_invalid",
                    Severity::Error,
                    config.work_items_dir.clone(),
                    err.to_string(),
                    "fix the invalid work item or backlog directory error",
                ));
            }
            return;
        }
    };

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
        findings.push(CheckFinding::new(
            "dependency_cycle",
            Severity::Error,
            subject,
            message,
            "break the cycle by removing one of the `depends_on` edges",
        ));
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
            findings.push(CheckFinding::new(
                "item_reopened",
                Severity::Warn,
                id,
                format!(
                    "open work item `{id}` already appears in delivered `{}` Git trailers",
                    config.trailer
                ),
                format!(
                    "delete `{}` if delivery forgot to remove it, or keep it if intentionally reopened",
                    item.path.display()
                ),
            ));
        }

        for glob in item.meta.paths.iter().flatten() {
            if let Some(problem) = path_glob_problem(glob) {
                findings.push(CheckFinding::new(
                    "item_paths_invalid",
                    Severity::Error,
                    id,
                    format!("work item `{id}` has an invalid `paths` glob `{glob}`: {problem}"),
                    format!(
                        "fix the glob in `paths` of `{}`: it can never match a path of the tree (globs are `/`-separated, relative, with no empty, `.` or `..` segment; `\\` is not a separator)",
                        item.path.display()
                    ),
                ));
            }
        }

        if item.body.trim().is_empty() {
            findings.push(CheckFinding::new(
                "item_body_empty",
                Severity::Warn,
                id,
                format!("work item `{id}` has an empty Markdown body"),
                format!(
                    "add context and an `## Acceptance criteria` section to `{}`",
                    item.path.display()
                ),
            ));
        } else if !has_acceptance_heading(&item.body) {
            findings.push(CheckFinding::new(
                "item_missing_acceptance",
                Severity::Warn,
                id,
                format!("work item `{id}` has no Markdown heading matching `acceptance criteria`"),
                format!(
                    "add an `## Acceptance criteria` heading to `{}`",
                    item.path.display()
                ),
            ));
        }
    }

    if !dangling_deps.is_empty() {
        let is_shallow = git_output(repo_root, &["rev-parse", "--is-shallow-repository"])
            .ok()
            .is_some_and(|out| out.trim() == "true");

        if is_shallow {
            findings.push(CheckFinding::new(
                "history_shallow",
                Severity::Warn,
                "git",
                "repository is a shallow clone; delivery history is incomplete so unresolved dependencies cannot be confirmed as typos",
                "git fetch --unshallow",
            ));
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
            findings.push(CheckFinding::new(
                "dependency_dangling",
                severity,
                format!("{id} -> {dep}"),
                message,
                fix_hint,
            ));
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
