mod backlog;
mod gate_lint;
mod git_hygiene;

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::{Error, Result};
use crate::git::ensure_worktree_root;

use backlog::check_backlog;
use gate_lint::check_gate;
use git_hygiene::{check_base_branch, check_git_hygiene};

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
}
