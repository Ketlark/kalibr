use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::check::{CheckFinding, Severity};
use crate::config::ProjectConfig;
use crate::git::{DeliveryCommit, work_item_id_problem};
use crate::work_item::portable_path;

/// Audit first-parent delivery commits against `config` (`work_items_dir`, `trailer`,
/// and `[review].required_on`). Pure over the provided Git commit facts.
pub(crate) fn audit_delivery_commits(
    commits: &[DeliveryCommit],
    config: &ProjectConfig,
) -> Vec<CheckFinding> {
    let dir_prefix = work_items_dir_prefix(&config.work_items_dir);
    let mut findings = Vec::new();

    for commit in commits {
        let short: String = commit.oid.chars().take(7).collect();
        let mut valid_trailers: BTreeSet<&str> = BTreeSet::new();
        let mut invalid_trailers: BTreeMap<&str, String> = BTreeMap::new();
        for raw_trailer in commit
            .trailers
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            if let Some(problem) = work_item_id_problem(raw_trailer) {
                invalid_trailers.entry(raw_trailer).or_insert(problem);
            } else {
                valid_trailers.insert(raw_trailer);
            }
        }

        let mut deleted_items: BTreeMap<&str, &str> = BTreeMap::new();
        for path in &commit.deleted_paths {
            if let Some(id) = extract_work_item_id(path, &dir_prefix) {
                deleted_items.insert(id, path.as_str());
            }
        }

        for (id, deleted_path) in &deleted_items {
            if !valid_trailers.contains(id) {
                findings.push(CheckFinding::new(
                    "delivery_without_trailer",
                    Severity::Error,
                    format!("{short} ({id})"),
                    format!(
                        "commit {short} deleted `{deleted_path}` without carrying `{}: {id}` (if superseded or intentionally dropped, carry the trailer or audit from a newer `--since` ref)",
                        config.trailer
                    ),
                    format!(
                        "deliver work items via `kalibr finish {id} -m ...`; to acknowledge an intentional backlog cleanup, audit after {short} (`--since <ref>`)"
                    ),
                ));
            }
        }

        for id in &valid_trailers {
            if !deleted_items.contains_key(id) {
                let expected_path = format!("{dir_prefix}{id}.md");
                findings.push(CheckFinding::new(
                    "trailer_without_delivery",
                    Severity::Error,
                    format!("{short} ({id})"),
                    format!(
                        "commit {short} carries `{}: {id}` without deleting `{expected_path}`",
                        config.trailer
                    ),
                    format!(
                        "remove `{expected_path}` in the delivery commit (use `kalibr finish {id} -m ...`) or drop `{}: {id}` from non-delivery commits",
                        config.trailer
                    ),
                ));
            }
        }

        for (val, problem) in &invalid_trailers {
            findings.push(CheckFinding::new(
                "trailer_id_invalid",
                Severity::Error,
                format!("{short} ({val})"),
                format!(
                    "commit {short} carries `{}: {val}` which is not a valid work-item ID ({problem})",
                    config.trailer
                ),
                format!(
                    "use a valid work-item ID with `kalibr finish <ID> -m ...`, or drop `{}: {val}` from non-delivery commits",
                    config.trailer
                ),
            ));
        }

        if valid_trailers.is_empty() && !config.review.required_on.is_empty() {
            let matched: BTreeSet<&str> = commit
                .changed_paths
                .iter()
                .map(String::as_str)
                .filter(|path| config.review.matches_path(path))
                .collect();
            if !matched.is_empty() {
                let matched_display = format_matched_paths(&matched);
                findings.push(CheckFinding::new(
                    "unreviewed_path_change",
                    Severity::Warn,
                    short.clone(),
                    format!(
                        "commit {short} touches `[review].required_on` paths ({matched_display}) without any `{}` delivery trailer",
                        config.trailer
                    ),
                    "deliver changes touching `[review].required_on` paths through `kalibr finish` after recording a review receipt",
                ));
            }
        }
    }

    findings
}

fn work_items_dir_prefix(work_items_dir: &str) -> String {
    let normalized = portable_path(Path::new(work_items_dir));
    if normalized.is_empty() {
        String::new()
    } else {
        format!("{normalized}/")
    }
}

fn extract_work_item_id<'a>(path: &'a str, dir_prefix: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(dir_prefix)?;
    if rest.contains('/') {
        return None;
    }
    let id = rest.strip_suffix(".md")?;
    if id.is_empty() {
        return None;
    }
    Some(id)
}

fn format_matched_paths(matched: &BTreeSet<&str>) -> String {
    const MAX_SHOWN: usize = 3;
    let shown: Vec<&str> = matched.iter().copied().take(MAX_SHOWN).collect();
    if matched.len() > MAX_SHOWN {
        format!("{} (+{} more)", shown.join(", "), matched.len() - MAX_SHOWN)
    } else {
        shown.join(", ")
    }
}

#[cfg(test)]
mod tests;
