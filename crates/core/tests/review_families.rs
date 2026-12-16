//! Model families are declared by the repository in `[review.families]`: the core only enforces
//! separation. Receipts are judged against the table active at `review status` / `finish`.

use crate::common::TempRepo;
use kalibr_core::config::ProjectConfig;
use kalibr_core::error::Error;
use kalibr_core::review::{
    ReviewError, ReviewInput, ReviewReport, ReviewStatus, ReviewVerdict, check_review_policy,
    record_review,
};

const ID: &str = "FEAT-1";

/// Repository on `main` with one open work item and a committed tree. A recorded receipt
/// engages the review, so no changed path is needed to get a verdict.
fn repo() -> TempRepo {
    let repo = TempRepo::new();
    repo.write_item(ID, "title = \"T\"\nrank = 1\n", "Body\n");
    repo.commit_all("chore: base");
    repo
}

/// Write `.delivery.toml` with `cross_family = true` and `families` as the family table body
/// (`name = ["prefix"]` lines), commit it (the config is part of the diff a receipt
/// fingerprints), then load it like the CLI does.
fn load(repo: &TempRepo, families: &str) -> ProjectConfig {
    repo.write_config(&format!(
        "[review]\ncross_family = true\n\n[review.families]\n{families}\n"
    ));
    repo.commit_all("chore: families");
    match ProjectConfig::load(repo.root()) {
        Ok(config) => config,
        Err(err) => panic!("config must load: {err}"),
    }
}

fn input(impl_model: &str, reviewer: &str) -> ReviewInput {
    ReviewInput {
        impl_model: impl_model.to_string(),
        impl_thinking: None,
        reviewer_model: reviewer.to_string(),
        reviewer_thinking: None,
        verdict: ReviewVerdict::Accept,
        rounds: 1,
        summary: "looks fine".to_string(),
        issues: Vec::new(),
    }
}

fn record(repo: &TempRepo, config: &ProjectConfig, imp: &str, rev: &str) -> ReviewReport {
    match record_review(repo.root(), config, ID, input(imp, rev), None) {
        Ok(report) => report,
        Err(err) => panic!("record failed: {err}"),
    }
}

fn status(repo: &TempRepo, config: &ProjectConfig) -> ReviewStatus {
    match check_review_policy(repo.root(), config, ID, None) {
        Ok(report) => report.status,
        Err(err) => panic!("status failed: {err}"),
    }
}

#[test]
fn a_new_model_is_accepted_once_its_prefix_is_in_the_table_with_no_code_change() {
    let repo = repo();
    let before = load(&repo, "anthropic = [\"claude\"]\nopenai = [\"gpt\"]");
    // `zork` is declared nowhere: independence cannot be established.
    let unknown = record(&repo, &before, "claude-opus", "zork-9");
    assert_eq!(unknown.status, ReviewStatus::UnknownFamily);

    let after = load(
        &repo,
        "anthropic = [\"claude\"]\nopenai = [\"gpt\"]\nzork = [\"zork\"]",
    );
    // The same receipt, judged against the new table.
    assert_eq!(status(&repo, &after), ReviewStatus::Approved);
}

#[test]
fn an_identifier_naming_two_declared_families_is_refused() {
    let repo = repo();
    let config = load(&repo, "acme = [\"acme\"]\nzeta = [\"zeta\"]");
    for (imp, rev, role, named) in [
        ("acme-1", "acme/zeta-2", "reviewer", "(acme, zeta)"),
        ("zeta/acme-2", "acme-1", "implementer", "(zeta, acme)"),
    ] {
        match record_review(repo.root(), &config, ID, input(imp, rev), None) {
            Err(Error::Review(ReviewError::InvalidInput { message })) => {
                assert!(
                    message.contains(&format!("conflicting families {named}")),
                    "{message}"
                );
                assert!(message.contains(role), "{role}: {message}");
            }
            other => panic!("{imp} / {rev} must be refused, got {other:?}"),
        }
    }
}

#[test]
fn an_identifier_matching_no_declared_family_is_refused_under_cross_family() {
    let repo = repo();
    // The table does not know `claude`: it is not an Anthropic model here.
    let config = load(&repo, "acme = [\"acme\"]\nzeta = [\"zeta\"]");
    let report = record(&repo, &config, "claude-opus", "zeta-2");
    assert_eq!(report.status, ReviewStatus::UnknownFamily);
    let report = record(&repo, &config, "acme-1", "zeta-2");
    assert_eq!(report.status, ReviewStatus::Approved);
}

#[test]
fn an_edited_table_applies_to_a_receipt_recorded_earlier() {
    let repo = repo();
    let split = load(&repo, "anthropic = [\"claude\"]\nopenai = [\"gpt\"]");
    assert_eq!(
        record(&repo, &split, "claude-opus", "gpt-5").status,
        ReviewStatus::Approved
    );

    // The repository now files both under one family: the same receipt is a violation.
    let merged = load(&repo, "one = [\"claude\", \"gpt\"]");
    assert_eq!(status(&repo, &merged), ReviewStatus::SameFamilyViolation);
    // And back.
    assert_eq!(status(&repo, &split), ReviewStatus::Approved);
}

#[test]
fn cross_family_without_a_families_table_is_a_config_error_with_a_starter_table() {
    let repo = repo();
    for toml in [
        "[review]\ncross_family = true\n",
        "[review]\nrequired_on = [\"a/**\"]\n",
        "",
    ] {
        repo.write(".delivery.toml", toml);
        match ProjectConfig::load(repo.root()) {
            Err(Error::InvalidConfig { message, .. }) => {
                assert!(message.contains("[review.families]"), "{message}");
                assert!(message.contains("anthropic = ["), "{message}");
                assert!(message.contains("cross_family = false"), "{message}");
            }
            other => panic!("{toml:?}: expected InvalidConfig, got {other:?}"),
        }
    }
    // Opting out of cross-family review needs no table.
    repo.write(".delivery.toml", "[review]\ncross_family = false\n");
    assert!(ProjectConfig::load(repo.root()).is_ok());
}

#[test]
fn malformed_family_declarations_are_config_errors() {
    let repo = repo();
    for (families, needle) in [
        ("a = []", "at least one prefix"),
        ("a = [\"\"]", "prefix"),
        ("a = [\"Claude\"]", "lowercase"),
        ("a = [\"gpt-5\"]", "alphanumeric"),
        ("\"A b\" = [\"x\"]", "name"),
    ] {
        repo.write_config(&format!(
            "[review]\ncross_family = true\n[review.families]\n{families}\n"
        ));
        match ProjectConfig::load(repo.root()) {
            Err(Error::InvalidConfig { message, .. }) => {
                assert!(message.contains(needle), "{families}: {message}");
            }
            other => panic!("{families}: expected InvalidConfig, got {other:?}"),
        }
    }
}

#[test]
fn init_writes_a_loadable_starter_table() {
    let repo = TempRepo::new();
    assert!(ProjectConfig::init_in(repo.root(), false).is_ok());
    let config = match ProjectConfig::load(repo.root()) {
        Ok(config) => config,
        Err(err) => panic!("the config `init` writes must load: {err}"),
    };
    let raw = std::fs::read_to_string(repo.root().join(".delivery.toml")).unwrap_or_default();
    assert!(raw.contains("[review.families]"), "{raw}");
    // Today's vendors are expressed as data, including the o-series.
    let rendered = serde_json::to_value(&config.review).unwrap_or_default();
    for (family, prefix) in [("anthropic", "opus"), ("openai", "o4"), ("google", "gemma")] {
        let prefixes = rendered["families"][family].to_string();
        assert!(
            prefixes.contains(&format!("\"{prefix}\"")),
            "{family}: {prefixes}"
        );
    }
}

/// `acme` and `zeta` split `acme-1` / `zeta-2` apart; the second table also files `acme` under
/// `zeta`, which makes `acme-1` name two families. `openai` and `anthropic` give a valid
/// replacement review.
const SPLIT: &str =
    "acme = [\"acme\"]\nzeta = [\"zeta\"]\nopenai = [\"gpt\"]\nanthropic = [\"claude\"]";
const OVERLAPPING: &str =
    "acme = [\"acme\"]\nzeta = [\"zeta\", \"acme\"]\nopenai = [\"gpt\"]\nanthropic = [\"claude\"]";

fn status_name(repo: &TempRepo, config: &ProjectConfig) -> String {
    status(repo, config).as_str().to_string()
}

#[test]
fn a_current_receipt_made_ambiguous_by_the_table_does_not_approve_and_can_be_replaced() {
    let repo = repo();
    let split = load(&repo, SPLIT);
    assert_eq!(
        record(&repo, &split, "acme-1", "zeta-2").status,
        ReviewStatus::Approved
    );

    // `acme-1` now names `acme` and `zeta`: the receipt is not approved, and says why.
    let overlapping = load(&repo, OVERLAPPING);
    assert_eq!(status_name(&repo, &overlapping), "ambiguous_family");

    // A corrected review replaces it; the ambiguous round is kept in the history.
    let replaced = record(&repo, &overlapping, "claude-opus", "gpt-5");
    assert_eq!(replaced.status, ReviewStatus::Approved);
    let history = replaced.receipt.map(|r| r.history).unwrap_or_default();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].impl_model, "acme-1");
    assert_eq!(history[0].reviewer_model, "zeta-2");
}

#[test]
fn a_historical_round_made_ambiguous_by_the_table_does_not_block_the_receipt() {
    let repo = repo();
    let split = load(&repo, SPLIT);
    record(&repo, &split, "acme-1", "zeta-2");
    assert_eq!(
        record(&repo, &split, "claude-opus", "gpt-5").status,
        ReviewStatus::Approved
    );

    // Only history[0] names two families under this table; the current receipt is fine.
    let overlapping = load(&repo, OVERLAPPING);
    assert_eq!(status_name(&repo, &overlapping), "approved");
    let third = record(&repo, &overlapping, "claude-opus", "gpt-6");
    assert_eq!(third.status, ReviewStatus::Approved);
    let history = third.receipt.map(|r| r.history).unwrap_or_default();
    assert_eq!(
        history
            .iter()
            .map(|r| r.impl_model.as_str())
            .collect::<Vec<_>>(),
        ["acme-1", "claude-opus"]
    );
}
