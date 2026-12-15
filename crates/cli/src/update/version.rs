use std::cmp::Ordering;
use std::fmt;

use serde::{Serialize, Serializer};

/// A single dot-separated prerelease identifier per SemVer 2.0.0 §9.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreId {
    Numeric(u64),
    AlphaNum(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNum(_)) => Ordering::Less,
            (Self::AlphaNum(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNum(a), Self::AlphaNum(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for PreId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Numeric(n) => write!(f, "{n}"),
            Self::AlphaNum(s) => f.write_str(s),
        }
    }
}

/// Parsed SemVer 2.0.0 version. Build metadata is validated and preserved for display,
/// and ignored during equality and ordering per SemVer 2.0.0 §10.
#[derive(Debug, Clone)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreId>,
    pub build: Option<String>,
}

impl Version {
    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.major == other.major
            && self.minor == other.minor
            && self.patch == other.patch
            && self.pre == other.pre
    }
}

impl Eq for Version {}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| cmp_pre(&self.pre, &other.pre))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (idx, id) in self.pre.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                write!(f, "{id}")?;
            }
        }
        if let Some(build) = &self.build {
            write!(f, "+{build}")?;
        }
        Ok(())
    }
}

fn cmp_pre(a: &[PreId], b: &[PreId]) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            for (left, right) in a.iter().zip(b.iter()) {
                let ord = left.cmp(right);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            a.len().cmp(&b.len())
        }
    }
}

fn parse_core_component(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if part.len() > 1 && part.starts_with('0') {
        return None;
    }
    part.parse::<u64>().ok()
}

fn is_valid_ident_chars(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn parse_pre_id(part: &str) -> Option<PreId> {
    if !is_valid_ident_chars(part) {
        return None;
    }
    if part.bytes().all(|b| b.is_ascii_digit()) {
        if part.len() > 1 && part.starts_with('0') {
            return None;
        }
        part.parse::<u64>().ok().map(PreId::Numeric)
    } else {
        Some(PreId::AlphaNum(part.to_string()))
    }
}

/// Parse a SemVer 2.0.0 version string without a leading `v`.
pub fn parse_version(input: &str) -> Option<Version> {
    let (ver_and_pre, build) = match input.split_once('+') {
        Some((head, tail)) => {
            if tail.is_empty() || !tail.split('.').all(is_valid_ident_chars) {
                return None;
            }
            (head, Some(tail.to_string()))
        }
        None => (input, None),
    };

    let (core, pre_raw) = match ver_and_pre.split_once('-') {
        Some((head, tail)) => {
            if tail.is_empty() {
                return None;
            }
            (head, Some(tail))
        }
        None => (ver_and_pre, None),
    };

    let mut core_parts = core.split('.');
    let major = parse_core_component(core_parts.next()?)?;
    let minor = parse_core_component(core_parts.next()?)?;
    let patch = parse_core_component(core_parts.next()?)?;
    if core_parts.next().is_some() {
        return None;
    }

    let pre = match pre_raw {
        Some(raw) => raw
            .split('.')
            .map(parse_pre_id)
            .collect::<Option<Vec<_>>>()?,
        None => Vec::new(),
    };

    Some(Version {
        major,
        minor,
        patch,
        pre,
        build,
    })
}

/// Parse a release tag of the form `vX.Y.Z[-pre][+build]`.
pub fn parse_release_tag(tag: &str) -> Option<Version> {
    tag.strip_prefix('v').and_then(parse_version)
}

/// Parse stdout from `git ls-remote --tags --refs <repo>` into release versions.
/// Non-tag refs, peeled refs (`^{}`), and non-`vX.Y.Z[-pre]` tags are ignored.
pub fn parse_ls_remote_tags(output: &str) -> Vec<Version> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (_oid, refname) = trimmed.split_once(['\t', ' '])?;
            let refname = refname.trim();
            if refname.ends_with("^{}") {
                return None;
            }
            let tag = refname.strip_prefix("refs/tags/")?;
            parse_release_tag(tag)
        })
        .collect()
}

/// Select the highest eligible version from `remote`.
/// Stable builds ignore prerelease tags; prerelease builds consider both stable and prerelease tags.
pub fn select_latest_version(current: &Version, remote: &[Version]) -> Option<Version> {
    let allow_prerelease = current.is_prerelease();
    remote
        .iter()
        .filter(|v| allow_prerelease || !v.is_prerelease())
        .max()
        .cloned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateEvaluation {
    pub latest: Option<Version>,
    pub update_available: bool,
}

pub fn evaluate_update(current: &Version, remote: &[Version]) -> UpdateEvaluation {
    let latest = select_latest_version(current, remote);
    let update_available = latest.as_ref().is_some_and(|v| v > current);
    UpdateEvaluation {
        latest,
        update_available,
    }
}
