use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::check::{CheckFinding, Severity};
use crate::config::ProjectConfig;
use crate::git::git_output;
use crate::work_item::Board;

pub(super) fn check_backlog(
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
