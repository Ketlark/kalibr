use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::check::{CheckFinding, Severity};
use crate::config::ProjectConfig;
use crate::git::{DeliveryCommit, work_item_id_problem};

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
                findings.push(CheckFinding {
                    code: "delivery_without_trailer".to_string(),
                    severity: Severity::Error,
                    subject: format!("{short} ({id})"),
                    message: format!(
                        "commit {short} deleted `{deleted_path}` without carrying `{}: {id}` (if superseded or intentionally dropped, carry the trailer or audit from a newer `--since` ref)",
                        config.trailer
                    ),
                    fix_hint: Some(format!(
                        "deliver work items via `kalibr finish {id} -m ...`; to acknowledge an intentional backlog cleanup, audit after {short} (`--since <ref>`)"
                    )),
                });
            }
        }

        for id in &valid_trailers {
            if !deleted_items.contains_key(id) {
                let expected_path = format!("{dir_prefix}{id}.md");
                findings.push(CheckFinding {
                    code: "trailer_without_delivery".to_string(),
                    severity: Severity::Error,
                    subject: format!("{short} ({id})"),
                    message: format!(
                        "commit {short} carries `{}: {id}` without deleting `{expected_path}`",
                        config.trailer
                    ),
                    fix_hint: Some(format!(
                        "remove `{expected_path}` in the delivery commit (use `kalibr finish {id} -m ...`) or drop `{}: {id}` from non-delivery commits",
                        config.trailer
                    )),
                });
            }
        }

        for (val, problem) in &invalid_trailers {
            findings.push(CheckFinding {
                code: "trailer_id_invalid".to_string(),
                severity: Severity::Error,
                subject: format!("{short} ({val})"),
                message: format!(
                    "commit {short} carries `{}: {val}` which is not a valid work-item ID ({problem})",
                    config.trailer
                ),
                fix_hint: Some(format!(
                    "use a valid work-item ID with `kalibr finish <ID> -m ...`, or drop `{}: {val}` from non-delivery commits",
                    config.trailer
                )),
            });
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
                findings.push(CheckFinding {
                    code: "unreviewed_path_change".to_string(),
                    severity: Severity::Warn,
                    subject: short.clone(),
                    message: format!(
                        "commit {short} touches `[review].required_on` paths ({matched_display}) without any `{}` delivery trailer",
                        config.trailer
                    ),
                    fix_hint: Some(
                        "deliver changes touching `[review].required_on` paths through `kalibr finish` after recording a review receipt"
                            .to_string(),
                    ),
                });
            }
        }
    }

    findings
}

fn work_items_dir_prefix(work_items_dir: &str) -> String {
    let normalized = Path::new(work_items_dir)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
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
mod tests {
    use super::*;
    use crate::config::ReviewConfig;

    fn cfg(required_on: &[&str]) -> ProjectConfig {
        ProjectConfig {
            work_items_dir: "docs/work-items".to_string(),
            trailer: "Work-Item".to_string(),
            review: ReviewConfig {
                cross_family: true,
                required_on: required_on.iter().map(|s| (*s).to_string()).collect(),
            },
            ..ProjectConfig::default()
        }
    }

    fn commit(oid: &str, trailers: &[&str], deleted: &[&str], changed: &[&str]) -> DeliveryCommit {
        DeliveryCommit {
            oid: oid.to_string(),
            trailers: trailers.iter().map(|s| (*s).to_string()).collect(),
            deleted_paths: deleted.iter().map(|s| (*s).to_string()).collect(),
            changed_paths: changed.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn audit_matrix_covers_clean_and_all_violation_rules() {
        let config = cfg(&["crates/core/**"]);

        // Empty history -> zero findings.
        assert!(audit_delivery_commits(&[], &config).is_empty());

        // Clean delivery touching required_on with matching deletion + trailer.
        let clean = commit(
            "1111111abcdef",
            &["CORE-1"],
            &["docs/work-items/CORE-1.md"],
            &["crates/core/src/lib.rs", "docs/work-items/CORE-1.md"],
        );
        assert!(audit_delivery_commits(&[clean], &config).is_empty());

        // Multi-item delivery + duplicate trailer value: still clean.
        let multi = commit(
            "2222222abcdef",
            &["CORE-1", "CORE-2", "CORE-1"],
            &["docs/work-items/CORE-1.md", "docs/work-items/CORE-2.md"],
            &[
                "crates/core/src/a.rs",
                "docs/work-items/CORE-1.md",
                "docs/work-items/CORE-2.md",
            ],
        );
        assert!(audit_delivery_commits(&[multi], &config).is_empty());

        // Non-item deletions (outside dir, nested subdir, non-.md, bare `.md`) and non-required changes -> clean.
        let non_item = commit(
            "3333333abcdef",
            &[],
            &[
                "README.md",
                "docs/work-items/archive/OLD.md",
                "docs/work-items/notes.txt",
                "docs/work-items/.md",
            ],
            &[
                "README.md",
                "docs/work-items/archive/OLD.md",
                "docs/work-items/notes.txt",
                "docs/work-items/.md",
                "crates/cli/src/main.rs",
            ],
        );
        assert!(audit_delivery_commits(&[non_item], &config).is_empty());

        // Rule 1: delivery_without_trailer (error), e.g. superseded fiche deleted manually.
        let del_no_trailer = commit(
            "4444444abcdef",
            &[],
            &["docs/work-items/SUP-1.md"],
            &["docs/work-items/SUP-1.md"],
        );
        let findings = audit_delivery_commits(&[del_no_trailer], &config);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code, "delivery_without_trailer");
        assert_eq!(findings[0].severity, Severity::Error);
        assert_eq!(findings[0].subject, "4444444 (SUP-1)");
        assert!(findings[0].message.contains("superseded"));
        assert!(
            findings[0]
                .fix_hint
                .as_deref()
                .is_some_and(|h| h.contains("--since"))
        );

        // Rule 2: trailer_without_delivery (error), and because a trailer is present,
        // unreviewed_path_change must NOT fire even when required_on is touched.
        let trailer_no_del = commit(
            "5555555abcdef",
            &["CORE-9"],
            &[],
            &["crates/core/src/lib.rs"],
        );
        let findings = audit_delivery_commits(&[trailer_no_del], &config);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code, "trailer_without_delivery");
        assert_eq!(findings[0].severity, Severity::Error);
        assert_eq!(findings[0].subject, "5555555 (CORE-9)");

        // Mismatched deletion and trailer -> both errors, no warning.
        let mismatch = commit(
            "6666666abcdef",
            &["CORE-B"],
            &["docs/work-items/CORE-A.md"],
            &["crates/core/src/lib.rs", "docs/work-items/CORE-A.md"],
        );
        let findings = audit_delivery_commits(&[mismatch], &config);
        assert_eq!(findings.len(), 2);
        let codes: Vec<&str> = findings.iter().map(|f| f.code.as_str()).collect();
        assert_eq!(
            codes,
            vec!["delivery_without_trailer", "trailer_without_delivery"]
        );

        // Rule 3: unreviewed_path_change (warning, never error) when touching required_on with no trailer,
        // including deleting a required_on path, and truncating display after 3 paths.
        let unreviewed = commit(
            "7777777abcdef",
            &[],
            &["crates/core/src/deleted.rs"],
            &[
                "crates/core/src/a.rs",
                "crates/core/src/b.rs",
                "crates/core/src/c.rs",
                "crates/core/src/deleted.rs",
            ],
        );
        let findings = audit_delivery_commits(&[unreviewed], &config);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code, "unreviewed_path_change");
        assert_eq!(findings[0].severity, Severity::Warn);
        assert_eq!(findings[0].subject, "7777777");
        assert!(findings[0].message.contains("(+1 more)"));
    }

    #[test]
    fn audit_respects_custom_config_and_combines_error_with_warning() {
        let mut config = cfg(&["src/**", "docs/work-items/**"]);
        config.work_items_dir = "items/".to_string();
        config.trailer = "Closes-Item".to_string();

        // Deleting items/X.md without trailer while docs/work-items/** is in required_on is
        // not matched, whereas items/X.md does not match `src/**` — test both together:
        let combined = commit(
            "abcdef123456",
            &["   "], // blank trailer is ignored as "no trailer"
            &["items/X.md"],
            &["items/X.md", "src/main.rs"],
        );
        let findings = audit_delivery_commits(&[combined], &config);
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].code, "delivery_without_trailer");
        assert_eq!(findings[0].severity, Severity::Error);
        assert!(findings[0].message.contains("Closes-Item: X"));
        assert_eq!(findings[1].code, "unreviewed_path_change");
        assert_eq!(findings[1].severity, Severity::Warn);
        assert!(findings[1].message.contains("Closes-Item"));

        // When required_on is empty, touching any path without a trailer emits no warning.
        let no_req = cfg(&[]);
        let plain = commit("9999999", &[], &[], &["crates/core/src/x.rs"]);
        assert!(audit_delivery_commits(&[plain], &no_req).is_empty());
    }

    #[test]
    fn audit_rejects_invalid_trailer_ids_without_hiding_unreviewed_path_change() {
        let config = cfg(&["crates/core/**"]);

        // Invalid ID (path separator) touching required_on emits trailer_id_invalid +
        // unreviewed_path_change, and does NOT emit trailer_without_delivery.
        let slash = commit("8888888abcdef", &["A/B"], &[], &["crates/core/src/lib.rs"]);
        let findings = audit_delivery_commits(&[slash], &config);
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].code, "trailer_id_invalid");
        assert_eq!(findings[0].severity, Severity::Error);
        assert_eq!(findings[0].subject, "8888888 (A/B)");
        assert_eq!(findings[1].code, "unreviewed_path_change");
        assert_eq!(findings[1].severity, Severity::Warn);

        // Windows reserved device name and trailing dot are also invalid IDs, and when paired
        // with a valid delivery trailer only trailer_id_invalid is emitted.
        let mixed = commit(
            "9999999abcdef",
            &["OK-1", "CON", "BAD."],
            &["docs/work-items/OK-1.md"],
            &["crates/core/src/lib.rs", "docs/work-items/OK-1.md"],
        );
        let findings = audit_delivery_commits(&[mixed], &config);
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].code, "trailer_id_invalid");
        assert_eq!(findings[0].subject, "9999999 (BAD.)");
        assert_eq!(findings[1].code, "trailer_id_invalid");
        assert_eq!(findings[1].subject, "9999999 (CON)");
    }
}
