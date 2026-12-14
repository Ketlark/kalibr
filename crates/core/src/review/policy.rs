use serde::{Deserialize, Serialize};

use crate::config::ReviewConfig;
use crate::error::Result;
use crate::review::{ReviewError, ReviewReceipt};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Accept,
    FixBeforeMerge,
    Block,
}

/// Closed taxonomy of reviewer-assigned issues for non-accept verdicts (`fix_before_merge` /
/// `block`). `scope` means under-delivering the fiche; `spec_drift` means doing something the
/// fiche did not ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewIssue {
    Bug,
    Complexity,
    Scope,
    SpecDrift,
    Tests,
}

impl ReviewIssue {
    pub const ALL: [Self; 5] = [
        Self::Bug,
        Self::Tests,
        Self::Scope,
        Self::Complexity,
        Self::SpecDrift,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Complexity => "complexity",
            Self::Scope => "scope",
            Self::SpecDrift => "spec_drift",
            Self::Tests => "tests",
        }
    }
}

/// Coarse model vendor family. Serialized as a string: `anthropic`, `openai`, `google` or
/// `other:<token>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum ModelFamily {
    Anthropic,
    OpenAi,
    Google,
    Other(String),
}

impl std::fmt::Display for ModelFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Anthropic => f.write_str("anthropic"),
            Self::OpenAi => f.write_str("openai"),
            Self::Google => f.write_str("google"),
            Self::Other(token) => write!(f, "other:{token}"),
        }
    }
}

impl From<ModelFamily> for String {
    fn from(family: ModelFamily) -> Self {
        family.to_string()
    }
}

impl From<String> for ModelFamily {
    fn from(raw: String) -> Self {
        match raw.as_str() {
            "anthropic" => Self::Anthropic,
            "openai" => Self::OpenAi,
            "google" => Self::Google,
            other => Self::Other(other.strip_prefix("other:").unwrap_or(other).to_string()),
        }
    }
}

/// Recognized families (in order of first appearance, deduplicated) and the first token of a
/// model identifier, which is lowercased and split on non-alphanumeric characters.
fn scan_model(model: &str) -> (Vec<ModelFamily>, Option<String>) {
    let lowered = model.to_lowercase();
    let mut first = None;
    let mut found: Vec<ModelFamily> = Vec::new();
    for token in lowered
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
    {
        first.get_or_insert_with(|| token.to_string());
        if let Some(family) = family_of_token(token)
            && !found.contains(&family)
        {
            found.push(family);
        }
    }
    (found, first)
}

/// Classify a model identifier (`claude-sonnet-5-5`, `codex/gpt-6.2-sol`, ...) by its vendor
/// family. Tokens are matched by prefix so version-suffixed aliases (`claude3`, `gpt5`) work.
/// If no token names a known family the family is `Other(<first token>)`. When tokens name
/// several families (`openai/claude-opus`) the first one wins here; [`crate::review::record_review`]
/// and receipt loading reject such identifiers.
pub fn model_family(model: &str) -> ModelFamily {
    let (found, first) = scan_model(model);
    found
        .into_iter()
        .next()
        .unwrap_or_else(|| ModelFamily::Other(first.unwrap_or_default()))
}

/// Strict classification: an error message for an empty identifier or one whose tokens name
/// different recognized families.
pub(super) fn classify_model(model: &str) -> std::result::Result<ModelFamily, String> {
    let (found, first) = scan_model(model);
    match (found.as_slice(), first) {
        (_, None) => Err("model identifier must not be empty".to_string()),
        ([], Some(first)) => Ok(ModelFamily::Other(first)),
        ([family], _) => Ok(family.clone()),
        (many, _) => Err(format!(
            "model `{model}` names conflicting families ({})",
            many.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

const ANTHROPIC: [&str; 6] = ["claude", "anthropic", "opus", "sonnet", "haiku", "fable"];
const OPENAI: [&str; 4] = ["gpt", "openai", "chatgpt", "codex"];
const GOOGLE: [&str; 4] = ["gemini", "gemma", "google", "antigravity"];

/// The recognised model-family prefixes, rendered from the constants `classify_model` matches
/// against (for `review record --help`). `oN` is the OpenAI o-series (`o1`, `o3`, `o4`).
pub fn family_prefix_help() -> String {
    format!(
        "Model identifiers are split on non-alphanumerics and each token is matched by prefix. \
Recognised: anthropic = {}; openai = {}, o1/o3/o4; google = {}. \
Any other identifier is an unknown family, which a cross-family review refuses.",
        ANTHROPIC.join(", "),
        OPENAI.join(", "),
        GOOGLE.join(", ")
    )
}

fn family_of_token(token: &str) -> Option<ModelFamily> {
    if ANTHROPIC.iter().any(|p| token.starts_with(p)) {
        Some(ModelFamily::Anthropic)
    } else if OPENAI.iter().any(|p| token.starts_with(p)) || is_o_series(token) {
        Some(ModelFamily::OpenAi)
    } else if GOOGLE.iter().any(|p| token.starts_with(p)) || matches!(token, "palm" | "bard") {
        Some(ModelFamily::Google)
    } else {
        None
    }
}

/// `o1`, `o3`, `o4`, optionally followed by letters (`o4mini`), but not `o10` or `o3000`.
fn is_o_series(token: &str) -> bool {
    let mut chars = token.chars();
    chars.next() == Some('o')
        && matches!(chars.next(), Some('1' | '3' | '4'))
        && chars.next().is_none_or(char::is_alphabetic)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    /// No changed path matches `[review].required_on`.
    NotRequired,
    /// A review is required and no receipt exists.
    Required,
    /// A receipt exists but the diff (or base) changed since it was recorded.
    Stale,
    /// `cross_family = true` and implementer and reviewer share a model family.
    SameFamilyViolation,
    /// `cross_family = true` and a model family could not be identified (`other:*`), so
    /// independence cannot be established.
    UnknownFamily,
    /// The receipt verdict is `fix_before_merge` or `block`.
    Blocked,
    /// A current, accepted, policy-compliant receipt exists.
    Approved,
}

impl ReviewStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRequired => "not_required",
            Self::Required => "required",
            Self::Stale => "stale",
            Self::SameFamilyViolation => "same_family_violation",
            Self::UnknownFamily => "unknown_family",
            Self::Blocked => "blocked",
            Self::Approved => "approved",
        }
    }

    /// `true` when closure may proceed: no review needed, or a valid approval.
    pub fn is_satisfied(self) -> bool {
        matches!(self, Self::NotRequired | Self::Approved)
    }
}

pub(super) fn status_of(
    review: &ReviewConfig,
    matched_paths: &[String],
    receipt: Option<&ReviewReceipt>,
    base: &str,
    fingerprint: &str,
) -> ReviewStatus {
    if matched_paths.is_empty() {
        return ReviewStatus::NotRequired;
    }
    let Some(receipt) = receipt else {
        return ReviewStatus::Required;
    };
    if receipt.fingerprint != fingerprint || receipt.base != base {
        return ReviewStatus::Stale;
    }
    if review.cross_family {
        if receipt.impl_family == receipt.reviewer_family {
            return ReviewStatus::SameFamilyViolation;
        }
        if matches!(receipt.impl_family, ModelFamily::Other(_))
            || matches!(receipt.reviewer_family, ModelFamily::Other(_))
        {
            return ReviewStatus::UnknownFamily;
        }
    }
    match receipt.verdict {
        ReviewVerdict::FixBeforeMerge | ReviewVerdict::Block => ReviewStatus::Blocked,
        ReviewVerdict::Accept => ReviewStatus::Approved,
    }
}

/// The identity of `base`: `refs/heads/<base>` when that is exactly one of `heads`, else
/// `base` unchanged. Idempotent: a name that already is an exact local branch ref
/// (`refs/heads/main`) is used as is and never prefixed again, even when a branch literally
/// named `refs/heads/main` (the ref `refs/heads/refs/heads/main`) exists. A `refs/heads/...`
/// spelling that is *only* the short name of such a branch is ambiguous and refused.
pub(super) fn canonical_base_in(heads: &[String], base: &str) -> Result<String> {
    let full = format!("refs/heads/{base}");
    if base.starts_with("refs/heads/") {
        if heads.iter().any(|h| h == base) {
            return Ok(base.to_string());
        }
        if heads.contains(&full) {
            return Err(ReviewError::InvalidInput {
                message: format!(
                    "base `{base}` is ambiguous: only the branch `{full}` exists, not `{base}`; spell it `{full}`"
                ),
            }
            .into());
        }
        return Ok(base.to_string());
    }
    Ok(if heads.contains(&full) {
        full
    } else {
        base.to_string()
    })
}

/// Pure-std glob matcher for `required_on` patterns over `/`-separated repo-relative paths.
///
/// - `*` matches any run of characters except `/`
/// - `?` matches exactly one character except `/`
/// - a path segment that is exactly `**` matches zero or more whole segments
pub(super) mod glob {
    pub(in crate::review) fn is_match(pattern: &str, path: &str) -> bool {
        let pat: Vec<&str> = pattern.split('/').collect();
        let segs: Vec<&str> = path.split('/').collect();
        let (p, s) = (pat.len(), segs.len());
        // table[i][j]: pat[i..] matches segs[j..]
        let mut table = vec![vec![false; s + 1]; p + 1];
        table[p][s] = true;
        for i in (0..p).rev() {
            for j in (0..=s).rev() {
                table[i][j] = if pat[i] == "**" {
                    table[i + 1][j] || (j < s && table[i][j + 1])
                } else {
                    j < s && segment_match(pat[i], segs[j]) && table[i + 1][j + 1]
                };
            }
        }
        table[0][0]
    }

    /// Match one segment: `*` any run of characters, `?` exactly one.
    fn segment_match(pattern: &str, text: &str) -> bool {
        let p: Vec<char> = pattern.chars().collect();
        let t: Vec<char> = text.chars().collect();
        let (mut pi, mut ti) = (0, 0);
        // Position of the last `*` in the pattern and the text index it currently covers up to.
        let mut star: Option<(usize, usize)> = None;
        while ti < t.len() {
            match p.get(pi) {
                Some('*') => {
                    star = Some((pi, ti));
                    pi += 1;
                }
                Some(&c) if c == '?' || Some(&c) == t.get(ti) => {
                    pi += 1;
                    ti += 1;
                }
                _ => match star {
                    Some((star_pi, star_ti)) => {
                        pi = star_pi + 1;
                        ti = star_ti + 1;
                        star = Some((star_pi, star_ti + 1));
                    }
                    None => return false,
                },
            }
        }
        while p.get(pi) == Some(&'*') {
            pi += 1;
        }
        pi == p.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;

    fn family(model: &str) -> ModelFamily {
        model_family(model)
    }

    fn other(token: &str) -> ModelFamily {
        ModelFamily::Other(token.to_string())
    }

    #[test]
    fn classifier_covers_bare_provider_qualified_and_versioned_names() {
        for model in [
            "claude-sonnet",
            "claude-opus",
            "Claude-Sonnet-5-5",
            "claude/claude-sonnet-5-5",
            "claude3",
            "claude35-sonnet",
            "opus",
            "opus4",
            "sonnet45",
            "haiku-5.5",
            "fable",
            "anthropic/whatever",
        ] {
            assert_eq!(family(model), ModelFamily::Anthropic, "{model}");
        }
        for model in [
            "gpt-5",
            "gpt5",
            "gpt-5.1-codex",
            "codex",
            "codex/gpt-6.2-sol",
            "openai/o3",
            "o1",
            "o3-mini",
            "o4mini",
            "chatgpt-4o",
        ] {
            assert_eq!(family(model), ModelFamily::OpenAi, "{model}");
        }
        for model in [
            "gemini-pro",
            "gemini2",
            "gemini-flash",
            "antigravity/gemini-4-hydrogen",
            "gemma-3",
            "google/anything",
            "palm-2",
            "bard",
        ] {
            assert_eq!(family(model), ModelFamily::Google, "{model}");
        }
    }

    #[test]
    fn classifier_falls_back_to_the_first_token() {
        assert_eq!(family("Mistral-Large"), other("mistral"));
        assert_eq!(family("deepseek/v3"), other("deepseek"));
        // Not o-series: `o2`, `o10`, `o3000`; `palmyra` is not `palm`.
        for model in ["o2", "o10", "o3000", "palmyra"] {
            assert_eq!(family(model), other(model), "{model}");
        }
        assert_eq!(family(""), other(""));
    }

    #[test]
    fn same_family_is_value_equality() {
        assert_eq!(family("claude-sonnet"), family("claude-opus"));
        assert_eq!(family("gpt-5"), family("codex"));
        assert_eq!(family("gemini-pro"), family("gemini-flash"));
        assert_eq!(family("mistral-a"), family("mistral-b"));
        assert_ne!(family("claude-sonnet"), family("gpt-5"));
        assert_ne!(family("mistral-a"), family("deepseek-a"));
    }

    #[test]
    fn family_prefix_help_lists_exactly_the_prefixes_classification_uses() {
        let help = family_prefix_help();
        for (prefixes, expected) in [
            (ANTHROPIC.as_slice(), ModelFamily::Anthropic),
            (OPENAI.as_slice(), ModelFamily::OpenAi),
            (GOOGLE.as_slice(), ModelFamily::Google),
        ] {
            for prefix in prefixes {
                assert!(help.contains(prefix), "{prefix}");
                assert_eq!(classify_model(prefix), Ok(expected.clone()), "{prefix}");
            }
        }
    }

    #[test]
    fn strict_classification_rejects_empty_and_conflicting_identifiers() {
        assert_eq!(classify_model("codex/gpt-6.2-sol"), Ok(ModelFamily::OpenAi));
        assert_eq!(classify_model("claude-opus"), Ok(ModelFamily::Anthropic));
        assert_eq!(classify_model("mistral-large"), Ok(other("mistral")));
        for bad in [
            "",
            "  /- ",
            "openai/claude-opus",
            "google/gpt-5",
            "gemini-sonnet",
        ] {
            assert!(classify_model(bad).is_err(), "{bad:?}");
        }
        // The lenient classifier still answers for a conflict: first recognized token wins.
        assert_eq!(family("openai/claude-opus"), ModelFamily::OpenAi);
    }

    #[test]
    fn family_serializes_as_a_string() {
        for family in [
            ModelFamily::Anthropic,
            ModelFamily::OpenAi,
            ModelFamily::Google,
            ModelFamily::Other("mistral".to_string()),
        ] {
            let json = serde_json::to_string(&family);
            assert!(json.is_ok());
            let json = json.unwrap_or_default();
            assert_eq!(
                serde_json::from_str::<ModelFamily>(&json).ok(),
                Some(family.clone())
            );
        }
        assert_eq!(
            serde_json::to_string(&ModelFamily::Other("x".to_string())).ok(),
            Some("\"other:x\"".to_string())
        );
    }

    #[test]
    fn glob_single_star_stays_inside_a_segment() {
        assert!(glob::is_match("*.rs", "main.rs"));
        assert!(!glob::is_match("*.rs", "src/main.rs"));
        assert!(glob::is_match("src/*.rs", "src/main.rs"));
        assert!(!glob::is_match("src/*.rs", "src/a/main.rs"));
        assert!(glob::is_match("a*b*c", "aXXbYYc"));
        assert!(glob::is_match("a*b*c", "abc"));
        assert!(!glob::is_match("a*b*c", "aXXbYY"));
        assert!(glob::is_match("*", "anything"));
        assert!(!glob::is_match("*", "a/b"));
        assert!(glob::is_match("a*", "a"));
    }

    #[test]
    fn glob_question_mark_is_one_char() {
        assert!(glob::is_match("a?c", "abc"));
        assert!(!glob::is_match("a?c", "ac"));
        assert!(!glob::is_match("a?c", "abbc"));
        assert!(!glob::is_match("a?c", "a/c"));
        assert!(glob::is_match("?", "é"));
    }

    #[test]
    fn glob_double_star_at_end() {
        assert!(glob::is_match("crates/core/**", "crates/core/src/lib.rs"));
        assert!(glob::is_match("crates/core/**", "crates/core/Cargo.toml"));
        assert!(!glob::is_match("crates/core/**", "crates/cli/src/main.rs"));
        assert!(!glob::is_match("crates/core/**", "crates/corex/a"));
    }

    #[test]
    fn glob_double_star_at_start_and_middle() {
        assert!(glob::is_match("**/*.rs", "main.rs"));
        assert!(glob::is_match("**/*.rs", "a/b/c.rs"));
        assert!(!glob::is_match("**/*.rs", "a/b/c.toml"));
        assert!(glob::is_match("a/**/z", "a/z"));
        assert!(glob::is_match("a/**/z", "a/b/c/z"));
        assert!(!glob::is_match("a/**/z", "a/b/c/y"));
        assert!(glob::is_match("**/tests/**", "crates/core/tests/x.rs"));
        assert!(glob::is_match("**", "any/path/at/all"));
    }

    #[test]
    fn glob_double_star_inside_a_segment_acts_like_a_single_star() {
        assert!(glob::is_match("a**b", "aXb"));
        assert!(!glob::is_match("a**b", "a/b"));
    }

    #[test]
    fn glob_literal_paths_match_exactly() {
        assert!(glob::is_match("Cargo.toml", "Cargo.toml"));
        assert!(!glob::is_match("Cargo.toml", "crates/Cargo.toml"));
        assert!(!glob::is_match("docs", "docs/a.md"));
    }

    #[test]
    fn glob_backtracking_and_trailing_stars_stay_exact_and_linear() {
        assert!(glob::is_match("a*ab", "aaaab"));
        assert!(glob::is_match("a*ab", "aab"));
        assert!(!glob::is_match("a*ab", "aaac"));
        assert!(glob::is_match("*ab", "abab"));
        assert!(glob::is_match("a**", "a"));
        assert!(!glob::is_match(
            "a*a*a*a*a*b",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ));
        assert!(!glob::is_match("**/**/**/**/**/z", "a/b/c/d/e/f/g/y"));
    }

    #[test]
    fn review_status_as_str_and_is_satisfied_cover_all_variants() {
        for (status, expected_str, satisfied) in [
            (ReviewStatus::NotRequired, "not_required", true),
            (ReviewStatus::Required, "required", false),
            (ReviewStatus::Stale, "stale", false),
            (
                ReviewStatus::SameFamilyViolation,
                "same_family_violation",
                false,
            ),
            (ReviewStatus::UnknownFamily, "unknown_family", false),
            (ReviewStatus::Blocked, "blocked", false),
            (ReviewStatus::Approved, "approved", true),
        ] {
            assert_eq!(status.as_str(), expected_str);
            assert_eq!(status.is_satisfied(), satisfied, "{expected_str}");
        }
    }

    fn receipt(impl_model: &str, reviewer: &str, verdict: ReviewVerdict) -> ReviewReceipt {
        ReviewReceipt {
            work_item: "X".to_string(),
            impl_model: impl_model.to_string(),
            reviewer_model: reviewer.to_string(),
            impl_family: model_family(impl_model),
            reviewer_family: model_family(reviewer),
            verdict,
            rounds: 1,
            summary: String::new(),
            base: "main".to_string(),
            fingerprint: "fp".to_string(),
            recorded_at_unix: 0,
            issues: Vec::new(),
            history: Vec::new(),
        }
    }

    fn matched() -> Vec<String> {
        vec!["a.rs".to_string()]
    }

    fn config(cross_family: bool) -> ReviewConfig {
        ReviewConfig {
            cross_family,
            required_on: Vec::new(),
        }
    }

    fn status(cross_family: bool, receipt: Option<&ReviewReceipt>) -> ReviewStatus {
        status_of(&config(cross_family), &matched(), receipt, "main", "fp")
    }

    #[test]
    fn a_base_is_identified_by_the_exact_local_branch_it_names() {
        let heads = vec!["refs/heads/main".to_string(), "refs/heads/Dev".to_string()];
        let canon = |base: &str| canonical_base_in(&heads, base).unwrap_or_default();
        assert_eq!(canon("main"), "refs/heads/main");
        assert_eq!(canon("refs/heads/main"), "refs/heads/main");
        // Case-sensitive, never a prefix or a revision expression.
        assert_eq!(canon("dev"), "dev");
        assert_eq!(canon("Dev"), "refs/heads/Dev");
        assert_eq!(canon("main~1"), "main~1");
        assert_eq!(canon("origin/main"), "origin/main");
    }

    #[test]
    fn canonicalization_is_idempotent_and_never_selects_a_branch_named_like_a_full_ref() {
        // `git branch refs/heads/main` is legal: the ref `refs/heads/refs/heads/main`.
        let both = vec![
            "refs/heads/main".to_string(),
            "refs/heads/refs/heads/main".to_string(),
        ];
        let canon = |heads: &[String], base: &str| canonical_base_in(heads, base);
        assert_eq!(
            canon(&both, "refs/heads/main").ok().as_deref(),
            Some("refs/heads/main")
        );
        assert_eq!(
            canon(&both, "main").ok().as_deref(),
            Some("refs/heads/main")
        );
        // Only the oddly named branch exists: `refs/heads/main` is its short name, ambiguous.
        let odd = vec!["refs/heads/refs/heads/main".to_string()];
        assert!(matches!(
            canon(&odd, "refs/heads/main"),
            Err(Error::Review(ReviewError::InvalidInput { .. }))
        ));
        // Running the result through again changes nothing.
        let once = canon(&both, "main").unwrap_or_default();
        assert_eq!(canon(&both, &once).ok(), Some(once));
    }

    #[test]
    fn status_precedence() {
        let good = receipt("claude-opus", "gpt-5", ReviewVerdict::Accept);
        assert_eq!(
            status_of(&config(true), &[], Some(&good), "main", "fp"),
            ReviewStatus::NotRequired
        );
        assert_eq!(status(true, None), ReviewStatus::Required);
        assert_eq!(
            status_of(&config(true), &matched(), Some(&good), "main", "other"),
            ReviewStatus::Stale
        );
        assert_eq!(
            status_of(&config(true), &matched(), Some(&good), "develop", "fp"),
            ReviewStatus::Stale
        );
        assert_eq!(status(true, Some(&good)), ReviewStatus::Approved);
        for verdict in [ReviewVerdict::FixBeforeMerge, ReviewVerdict::Block] {
            let r = receipt("claude-opus", "gpt-5", verdict);
            assert_eq!(status(true, Some(&r)), ReviewStatus::Blocked);
        }
    }

    #[test]
    fn same_family_and_unknown_family_matrix() {
        // The fiche's same-family pairs, plus identical unknown families.
        for (a, b) in [
            ("claude-sonnet", "claude-opus"),
            ("gpt-5", "codex"),
            ("gemini-pro", "gemini-flash"),
            ("mistral-large", "mistral-small"),
        ] {
            let r = receipt(a, b, ReviewVerdict::Accept);
            assert_eq!(status(true, Some(&r)), ReviewStatus::SameFamilyViolation);
            assert_eq!(status(false, Some(&r)), ReviewStatus::Approved);
        }
        // Different but unidentifiable families cannot satisfy cross-family review.
        for (a, b) in [
            ("mistral-large", "gpt-5"),
            ("claude-opus", "deepseek-v3"),
            ("mistral-large", "deepseek-v3"),
        ] {
            let r = receipt(a, b, ReviewVerdict::Accept);
            assert_eq!(
                status(true, Some(&r)),
                ReviewStatus::UnknownFamily,
                "{a} {b}"
            );
            assert_eq!(status(false, Some(&r)), ReviewStatus::Approved);
        }
        for (a, b) in [
            ("claude-sonnet", "gpt-5"),
            ("gpt-5", "gemini-pro"),
            ("gemini-pro", "claude-opus"),
        ] {
            let r = receipt(a, b, ReviewVerdict::Accept);
            assert_eq!(status(true, Some(&r)), ReviewStatus::Approved, "{a} {b}");
        }
    }

    #[test]
    fn family_violations_outrank_blocking_verdicts() {
        let same = receipt("claude-opus", "claude-sonnet", ReviewVerdict::Block);
        assert_eq!(status(true, Some(&same)), ReviewStatus::SameFamilyViolation);
        let unknown = receipt("claude-opus", "mistral", ReviewVerdict::Block);
        assert_eq!(status(true, Some(&unknown)), ReviewStatus::UnknownFamily);
        assert!(!ReviewStatus::UnknownFamily.is_satisfied());
        assert_eq!(ReviewStatus::UnknownFamily.as_str(), "unknown_family");
        assert_eq!(
            serde_json::to_string(&ReviewStatus::UnknownFamily).ok(),
            Some("\"unknown_family\"".to_string())
        );
    }

    #[test]
    fn glob_matches_recursive_reference_oracle_across_segment_grid() {
        fn ref_seg(p: &[char], s: &[char]) -> bool {
            match (p.first(), s.first()) {
                (None, None) => true,
                (Some('*'), _) => ref_seg(&p[1..], s) || (!s.is_empty() && ref_seg(p, &s[1..])),
                (Some('?'), Some(_)) => ref_seg(&p[1..], &s[1..]),
                (Some(&pc), Some(&sc)) if pc == sc => ref_seg(&p[1..], &s[1..]),
                _ => false,
            }
        }

        fn ref_match_segs(pat: &[&str], segs: &[&str]) -> bool {
            match (pat.first(), segs.first()) {
                (None, None) => true,
                (Some(&"**"), _) => {
                    ref_match_segs(&pat[1..], segs)
                        || (!segs.is_empty() && ref_match_segs(pat, &segs[1..]))
                }
                (Some(&p), Some(&s)) => {
                    let pc: Vec<char> = p.chars().collect();
                    let sc: Vec<char> = s.chars().collect();
                    ref_seg(&pc, &sc) && ref_match_segs(&pat[1..], &segs[1..])
                }
                _ => false,
            }
        }

        let pat_tokens = [
            "", "a", "b", "*", "?", "**", "a*", "*a", "a?b", "a*b", "a**", "*?a", "é",
        ];
        let mut patterns: Vec<String> = pat_tokens.iter().map(|s| (*s).to_string()).collect();
        for a in pat_tokens {
            for b in pat_tokens {
                patterns.push(format!("{a}/{b}"));
            }
        }
        patterns.extend([
            "a/**/b".to_string(),
            "**/a/**".to_string(),
            "**/**/**".to_string(),
            "a/*/b".to_string(),
            "*/**/é".to_string(),
            "a/**/b/c".to_string(),
        ]);

        let path_tokens = ["", "a", "b", "ab", "é"];
        let mut paths: Vec<String> = path_tokens.iter().map(|s| (*s).to_string()).collect();
        for a in path_tokens {
            for b in path_tokens {
                paths.push(format!("{a}/{b}"));
                for c in ["a", "b", "é"] {
                    paths.push(format!("{a}/{b}/{c}"));
                }
            }
        }

        for pattern in &patterns {
            let pat_segs: Vec<&str> = pattern.split('/').collect();
            for path in &paths {
                let path_segs: Vec<&str> = path.split('/').collect();
                assert_eq!(
                    glob::is_match(pattern, path),
                    ref_match_segs(&pat_segs, &path_segs),
                    "pattern={pattern:?} path={path:?}"
                );
            }
        }

        let start = std::time::Instant::now();
        assert!(!glob::is_match(
            "a*a*a*a*a*a*a*a*a*a*a*a*b",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ));
        assert!(!glob::is_match(
            "**/**/**/**/**/**/**/**/**/**/**/z",
            "a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/a/y"
        ));
        // Generous 1 s bound avoids CI/Windows/mutants timing flakes while still catching catastrophic backtracking.
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }
}
