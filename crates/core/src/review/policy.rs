use serde::{Deserialize, Serialize};

use crate::config::{FamilyTable, ReviewConfig};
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

/// Model family of an identifier. Serialized as a string: the family name declared in
/// `[review.families]`, or `other:<token>` when no declared family matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum ModelFamily {
    /// A family named in `[review.families]`.
    Declared(String),
    /// No declared family matched; carries the identifier's first token.
    Other(String),
}

impl ModelFamily {
    pub fn declared(name: &str) -> Self {
        Self::Declared(name.to_string())
    }
}

impl std::fmt::Display for ModelFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Declared(name) => f.write_str(name),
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
        match raw.strip_prefix("other:") {
            Some(token) => Self::Other(token.to_string()),
            None => Self::Declared(raw),
        }
    }
}

/// Declared families (table order, deduplicated) that `model` names, and the first token of the
/// identifier. The identifier is lowercased and split on non-alphanumeric characters; a token
/// names a family when it starts with one of the family's prefixes.
fn scan_model<'a>(families: &'a FamilyTable, model: &str) -> (Vec<&'a str>, Option<String>) {
    let lowered = model.to_lowercase();
    let mut first = None;
    let mut found: Vec<&str> = Vec::new();
    for token in lowered
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
    {
        first.get_or_insert_with(|| token.to_string());
        for (name, prefixes) in families {
            if prefixes.iter().any(|p| token.starts_with(p.as_str())) && !found.contains(&&**name) {
                found.push(name);
            }
        }
    }
    (found, first)
}

/// `true` iff `model` names more than one declared family.
fn names_several_families(families: &FamilyTable, model: &str) -> bool {
    scan_model(families, model).0.len() > 1
}

/// Classify a model identifier by the families the repository declares. Tokens are matched by
/// prefix so version-suffixed aliases work. If no token names a declared family the family is
/// `Other(<first token>)`. When tokens name several families the first one wins here;
/// [`crate::review::record_review`] refuses such an identifier, and a stored receipt that has one
/// under the active table loads but evaluates to `ambiguous_family`.
pub fn model_family(families: &FamilyTable, model: &str) -> ModelFamily {
    let (found, first) = scan_model(families, model);
    found.first().map_or_else(
        || ModelFamily::Other(first.unwrap_or_default()),
        |name| ModelFamily::declared(name),
    )
}

/// Strict classification: an error message for an empty identifier, one with control characters,
/// or one whose tokens name different declared families.
pub(super) fn classify_model(
    families: &FamilyTable,
    model: &str,
) -> std::result::Result<ModelFamily, String> {
    if model.chars().any(char::is_control) {
        return Err("model identifier must not contain control characters".to_string());
    }
    let (found, first) = scan_model(families, model);
    match (found.as_slice(), first) {
        (_, None) => Err("model identifier must not be empty".to_string()),
        ([], Some(first)) => Ok(ModelFamily::Other(first)),
        ([name], _) => Ok(ModelFamily::declared(name)),
        (many, _) => Err(format!(
            "model `{model}` names conflicting families ({})",
            many.join(", ")
        )),
    }
}

/// The declared family table, rendered for `review record --help`.
pub fn family_prefix_help(families: &FamilyTable) -> String {
    let rule = "Model identifiers are split on non-alphanumerics and each token is matched by \
prefix against the families declared in `[review.families]` of .delivery.toml.";
    if families.is_empty() {
        return format!(
            "{rule} No families are declared: add a `[review.families]` table (`kalibr init` \
writes a starter one); a cross-family review refuses every identifier without it."
        );
    }
    let table = families
        .iter()
        .map(|(name, prefixes)| format!("{name} = {}", prefixes.join(", ")))
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "{rule} Declared: {table}. Any other identifier is an unknown family, which a \
cross-family review refuses."
    )
}

/// `true` iff `level` matches `^[a-z0-9][a-z0-9._-]{0,31}$`.
pub fn is_valid_thinking_level(level: &str) -> bool {
    let bytes = level.as_bytes();
    (1..=32).contains(&bytes.len())
        && matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9')
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

/// The implementer's attribution as `review record` and `finish --impl-model` accept it: a
/// classifiable model identifier (non-empty, no control characters, no conflicting vendor
/// families) and an optional valid thinking level.
pub fn check_impl_attribution(
    families: &FamilyTable,
    impl_model: &str,
    impl_thinking: Option<&str>,
) -> std::result::Result<(), String> {
    classify_model(families, impl_model).map_err(|e| format!("implementer: {e}"))?;
    check_thinking_level("implementer", impl_thinking)
}

pub(super) fn check_thinking_level(
    role: &str,
    level: Option<&str>,
) -> std::result::Result<(), String> {
    let Some(level) = level else {
        return Ok(());
    };
    if level.chars().any(char::is_control) {
        return Err(format!(
            "{role} thinking level must not contain control characters"
        ));
    }
    if !is_valid_thinking_level(level) {
        return Err(format!(
            "{role} thinking level `{level}` must match ^[a-z0-9][a-z0-9._-]{{0,31}}$"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    /// No changed path matches `[review].required_on` and no receipt exists for the base.
    NotRequired,
    /// A review is required and no receipt exists.
    Required,
    /// A receipt exists but the diff (or base) changed since it was recorded.
    Stale,
    /// `cross_family = true` and a model of the receipt names two declared families under the
    /// table active now (the table changed since it was recorded), so its family is not
    /// defined.
    AmbiguousFamily,
    /// `cross_family = true` and implementer and reviewer share a model family.
    SameFamilyViolation,
    /// `cross_family = true` and a model matches no declared family (`other:*`), so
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
            Self::AmbiguousFamily => "ambiguous_family",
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

/// Why a review is required. `RequiredOn` wins when both hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewRequirement {
    /// A changed path matches `[review].required_on`.
    RequiredOn,
    /// No path matches, but a receipt for this work item and base exists: whatever its verdict
    /// or freshness, a recorded review is never silently dropped.
    Receipt,
}

/// `None`: no review is required. `receipt` is compared by canonical `base`.
pub(super) fn requirement_of(
    matched_paths: &[String],
    receipt: Option<&ReviewReceipt>,
    base: &str,
) -> Option<ReviewRequirement> {
    if !matched_paths.is_empty() {
        Some(ReviewRequirement::RequiredOn)
    } else if receipt.is_some_and(|r| r.base == base) {
        Some(ReviewRequirement::Receipt)
    } else {
        None
    }
}

pub(super) fn status_of(
    review: &ReviewConfig,
    matched_paths: &[String],
    receipt: Option<&ReviewReceipt>,
    base: &str,
    fingerprint: &str,
) -> ReviewStatus {
    if requirement_of(matched_paths, receipt, base).is_none() {
        return ReviewStatus::NotRequired;
    }
    let Some(receipt) = receipt else {
        return ReviewStatus::Required;
    };
    if receipt.fingerprint != fingerprint || receipt.base != base {
        return ReviewStatus::Stale;
    }
    if review.cross_family {
        if [&receipt.impl_model, &receipt.reviewer_model]
            .into_iter()
            .any(|model| names_several_families(&review.families, model))
        {
            return ReviewStatus::AmbiguousFamily;
        }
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

#[cfg(test)]
mod tests;
