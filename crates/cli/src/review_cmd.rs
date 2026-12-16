use std::path::Path;
use std::process::ExitCode;

use clap::{Subcommand, ValueEnum};
use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Result;
use kalibr_core::review::{
    ReviewInput, ReviewIssue, ReviewReport, ReviewRequirement, ReviewVerdict, check_review_policy,
    record_review,
};

use crate::output::{Envelope, write_json, write_line};
use crate::stats_cmd::format_model_label;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum VerdictArg {
    #[value(name = "accept")]
    Accept,
    #[value(name = "fix_before_merge", alias = "fix-before-merge")]
    FixBeforeMerge,
    #[value(name = "block")]
    Block,
}

impl From<VerdictArg> for ReviewVerdict {
    fn from(arg: VerdictArg) -> Self {
        match arg {
            VerdictArg::Accept => Self::Accept,
            VerdictArg::FixBeforeMerge => Self::FixBeforeMerge,
            VerdictArg::Block => Self::Block,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum IssueArg {
    #[value(name = "bug")]
    Bug,
    #[value(name = "tests")]
    Tests,
    #[value(name = "scope")]
    Scope,
    #[value(name = "complexity")]
    Complexity,
    #[value(name = "spec_drift", alias = "spec-drift")]
    SpecDrift,
}

impl From<IssueArg> for ReviewIssue {
    fn from(arg: IssueArg) -> Self {
        match arg {
            IssueArg::Bug => Self::Bug,
            IssueArg::Tests => Self::Tests,
            IssueArg::Scope => Self::Scope,
            IssueArg::Complexity => Self::Complexity,
            IssueArg::SpecDrift => Self::SpecDrift,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum ReviewAction {
    /// Record a review receipt for a work item, bound to the current diff.
    Record {
        id: String,
        /// Model that implemented the work (e.g. `claude-opus`).
        #[arg(long = "impl")]
        impl_model: String,
        /// Optional thinking level of the implementing model (e.g. `high`).
        #[arg(long = "impl-thinking")]
        impl_thinking: Option<String>,
        /// Model that reviewed the work (e.g. `gpt-5`).
        #[arg(long)]
        reviewer: String,
        /// Optional thinking level of the reviewing model (e.g. `medium`).
        #[arg(long = "reviewer-thinking")]
        reviewer_thinking: Option<String>,
        #[arg(long, value_enum)]
        verdict: VerdictArg,
        /// Number of review rounds it took.
        #[arg(long, default_value_t = 1)]
        rounds: u32,
        #[arg(long, default_value = "")]
        summary: String,
        /// Base ref for the diff (defaults to `base_branch`).
        #[arg(long)]
        base: Option<String>,
        /// Issue category for non-accept verdicts (repeatable; refused with `--verdict accept`).
        #[arg(long = "issue", value_enum)]
        issues: Vec<IssueArg>,
    },
    /// Show the review status of a work item against the current diff.
    Status {
        id: String,
        /// Base ref for the diff (defaults to `base_branch`).
        #[arg(long)]
        base: Option<String>,
    },
}

/// Both actions exit `0` whenever the report is computed: the status is data, enforced by `finish`.
pub fn review(repo: &Path, json: bool, action: &ReviewAction) -> Result<ExitCode> {
    let config = ProjectConfig::load(repo)?;
    let report = match action {
        ReviewAction::Record {
            id,
            impl_model,
            impl_thinking,
            reviewer,
            reviewer_thinking,
            verdict,
            rounds,
            summary,
            base,
            issues,
        } => {
            let input = ReviewInput {
                impl_model: impl_model.clone(),
                impl_thinking: impl_thinking.clone(),
                reviewer_model: reviewer.clone(),
                reviewer_thinking: reviewer_thinking.clone(),
                verdict: (*verdict).into(),
                rounds: *rounds,
                summary: summary.clone(),
                issues: issues.iter().copied().map(ReviewIssue::from).collect(),
            };
            record_review(repo, &config, id, input, base.as_deref())?
        }
        ReviewAction::Status { id, base } => {
            check_review_policy(repo, &config, id, base.as_deref())?
        }
    };
    if json {
        write_json(&Envelope::ok(&report));
    } else {
        print_report(&report);
    }
    Ok(ExitCode::SUCCESS)
}

fn print_report(report: &ReviewReport) {
    write_line(&format!(
        "review {}: {} (base {}, merge-base {})",
        report.work_item,
        report.status.as_str(),
        report.base,
        report.merge_base
    ));
    match report.required_by {
        Some(ReviewRequirement::RequiredOn) => write_line("required by: a `required_on` match"),
        Some(ReviewRequirement::Receipt) => write_line("required by: an existing receipt"),
        None => {}
    }
    if !report.matched_paths.is_empty() {
        write_line(&format!(
            "matched required_on ({}):",
            report.matched_paths.len()
        ));
        for path in &report.matched_paths {
            write_line(&format!("  {path}"));
        }
    }
    if let Some(receipt) = &report.receipt {
        let impl_label =
            format_model_label(Some(&receipt.impl_model), receipt.impl_thinking.as_deref());
        let reviewer_label = format_model_label(
            Some(&receipt.reviewer_model),
            receipt.reviewer_thinking.as_deref(),
        );
        write_line(&format!(
            "receipt: impl {} ({}) / reviewer {} ({}) / verdict {} / rounds {}",
            impl_label,
            receipt.impl_family,
            reviewer_label,
            receipt.reviewer_family,
            serde_verdict(receipt.verdict),
            receipt.rounds
        ));
        if !receipt.issues.is_empty() {
            let joined: Vec<&str> = receipt.issues.iter().map(|i| i.as_str()).collect();
            write_line(&format!("issues: {}", joined.join(", ")));
        }
        if !receipt.summary.is_empty() {
            write_line(&format!("summary: {}", receipt.summary));
        }
        if !receipt.history.is_empty() {
            write_line(&format!(
                "history: {} prior round(s)",
                receipt.history.len()
            ));
        }
    }
}

fn serde_verdict(verdict: ReviewVerdict) -> &'static str {
    match verdict {
        ReviewVerdict::Accept => "accept",
        ReviewVerdict::FixBeforeMerge => "fix_before_merge",
        ReviewVerdict::Block => "block",
    }
}
