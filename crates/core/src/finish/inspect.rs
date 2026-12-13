use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::git::WorktreeEntry;

/// Working-tree state for the strict clean rule: nothing may be unstaged, staged, untracked
/// or unmerged.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct StatusSummary {
    pub(super) unmerged: Vec<String>,
    pub(super) untracked: Vec<String>,
    pub(super) unstaged: Vec<String>,
    pub(super) staged: Vec<String>,
}

impl StatusSummary {
    pub(super) fn is_dirty(&self) -> bool {
        !(self.unmerged.is_empty()
            && self.untracked.is_empty()
            && self.unstaged.is_empty()
            && self.staged.is_empty())
    }

    /// One line naming every kind of change (at most five paths each).
    pub(super) fn describe(&self) -> String {
        let mut parts = Vec::new();
        for (label, paths) in [
            ("unmerged paths", &self.unmerged),
            ("unstaged changes", &self.unstaged),
            ("staged changes", &self.staged),
            ("untracked files", &self.untracked),
        ] {
            if paths.is_empty() {
                continue;
            }
            parts.push(format!("{label}: {}", capped(paths, 5)));
        }
        parts.join("; ")
    }
}

/// At most `limit` items joined by `, `, then `(+N more)`.
pub(super) fn capped<S: AsRef<str>>(items: &[S], limit: usize) -> String {
    let shown = items
        .iter()
        .take(limit)
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(", ");
    match items.len().saturating_sub(limit) {
        0 => shown,
        more => format!("{shown} (+{more} more)"),
    }
}

/// Classify `git status --porcelain=v2 -z` output (ignored files are not requested).
pub(super) fn classify_status(raw: &str) -> StatusSummary {
    let mut summary = StatusSummary::default();
    let mut fields = raw.split('\0').filter(|field| !field.is_empty());
    while let Some(entry) = fields.next() {
        let (xy, path, unmerged) = match entry.chars().next() {
            Some('?') => {
                summary
                    .untracked
                    .push(entry.get(2..).unwrap_or_default().to_string());
                continue;
            }
            Some('1') => {
                let parts: Vec<&str> = entry.splitn(9, ' ').collect();
                (parts.get(1).copied(), parts.get(8).copied(), false)
            }
            Some('2') => {
                // A rename/copy entry is followed by its origin path.
                fields.next();
                let parts: Vec<&str> = entry.splitn(10, ' ').collect();
                (parts.get(1).copied(), parts.get(9).copied(), false)
            }
            Some('u') => {
                let parts: Vec<&str> = entry.splitn(11, ' ').collect();
                (parts.get(1).copied(), parts.get(10).copied(), true)
            }
            _ => continue,
        };
        let (Some(xy), Some(path)) = (xy, path) else {
            continue;
        };
        let mut chars = xy.chars();
        let (x, y) = (chars.next().unwrap_or('.'), chars.next().unwrap_or('.'));
        let path = path.to_string();
        if unmerged {
            summary.unmerged.push(path);
        } else if y != '.' {
            summary.unstaged.push(path);
        } else if x != '.' {
            summary.staged.push(path);
        }
    }
    summary
}

/// `for-each-ref` output as a table: name → (object id, symref target or empty).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct RefTable {
    pub(super) entries: BTreeMap<String, (String, String)>,
}

impl RefTable {
    pub(super) fn parse(raw: &str) -> Self {
        let mut entries = BTreeMap::new();
        for line in raw.lines() {
            let mut fields = line.split('\0');
            if let (Some(name), Some(oid)) = (fields.next(), fields.next()) {
                entries.insert(
                    name.to_string(),
                    (
                        oid.to_string(),
                        fields.next().unwrap_or_default().to_string(),
                    ),
                );
            }
        }
        Self { entries }
    }

    pub(super) fn oid(&self, name: &str) -> Option<&str> {
        self.entries.get(name).map(|(oid, _)| oid.as_str())
    }

    pub(super) fn is_symbolic(&self, name: &str) -> bool {
        self.entries
            .get(name)
            .is_some_and(|(_, symref)| !symref.is_empty())
    }

    pub(super) fn replace_refs(&self) -> Vec<&str> {
        self.entries
            .keys()
            .filter(|name| name.starts_with("refs/replace/"))
            .map(String::as_str)
            .collect()
    }

    /// `+name` added, `-name` removed, `~name` changed, compared to `before`.
    pub(super) fn diff(before: &Self, after: &Self) -> Vec<String> {
        let mut changes = Vec::new();
        for (name, value) in &after.entries {
            match before.entries.get(name) {
                None => changes.push(format!("+{name}")),
                Some(old) if old != value => changes.push(format!("~{name}")),
                Some(_) => {}
            }
        }
        for name in before.entries.keys() {
            if !after.entries.contains_key(name) {
                changes.push(format!("-{name}"));
            }
        }
        changes
    }
}

/// One `git ls-files -s -v -z` entry: `<tag> <mode> <oid> <stage>\t<path>`.
pub(super) struct IndexEntry<'a> {
    pub(super) tag: char,
    pub(super) path: &'a str,
}

pub(super) fn parse_index(raw: &str) -> Vec<IndexEntry<'_>> {
    raw.split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            Some(IndexEntry {
                tag: meta.chars().next()?,
                path,
            })
        })
        .collect()
}

/// One index entry's identity: `<mode> <oid> <stage>`.
pub(super) struct IndexIdentity<'a> {
    pub(super) mode: &'a str,
    pub(super) oid: &'a str,
    pub(super) stage: &'a str,
}

/// Entries of `ls-files -s -v -z` by path (the first stage seen for a path wins).
pub(super) fn index_entries(raw: &str) -> BTreeMap<&str, IndexIdentity<'_>> {
    let mut entries = BTreeMap::new();
    for entry in raw.split('\0') {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split(' ').skip(1);
        if let (Some(mode), Some(oid), Some(stage)) = (fields.next(), fields.next(), fields.next())
        {
            entries
                .entry(path)
                .or_insert(IndexIdentity { mode, oid, stage });
        }
    }
    entries
}

/// Paths whose index entry has the `assume-unchanged` (lowercase tag) or `skip-worktree` (`S`)
/// flag, with the flag named.
pub(super) fn index_flagged_paths(raw: &str) -> Vec<String> {
    parse_index(raw)
        .into_iter()
        .filter_map(|e| {
            if e.tag.is_ascii_lowercase() {
                Some(format!("{} (assume-unchanged)", e.path))
            } else if e.tag == 'S' {
                Some(format!("{} (skip-worktree)", e.path))
            } else {
                None
            }
        })
        .collect()
}

/// Paths whose index line (tag, mode, object, stage) differs between two listings.
pub(super) fn index_diff_paths(before: &str, after: &str) -> Vec<String> {
    let lines = |raw: &str| -> BTreeMap<String, String> {
        raw.split('\0')
            .filter_map(|entry| {
                let (_, path) = entry.split_once('\t')?;
                Some((path.to_string(), entry.to_string()))
            })
            .collect()
    };
    let (old, new) = (lines(before), lines(after));
    let mut paths: BTreeSet<&String> = BTreeSet::new();
    for (path, line) in &new {
        if old.get(path) != Some(line) {
            paths.insert(path);
        }
    }
    for path in old.keys() {
        if !new.contains_key(path) {
            paths.insert(path);
        }
    }
    paths.into_iter().cloned().collect()
}

/// One entry of `git config --list --show-scope -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ConfigEntry {
    pub(super) scope: String,
    pub(super) key: String,
    pub(super) value: Option<String>,
}

/// Parse `scope NUL key NL value NUL` records (a key without a value has no newline).
pub(super) fn parse_config(raw: &str) -> Vec<ConfigEntry> {
    let mut fields = raw.split('\0');
    let mut entries = Vec::new();
    while let (Some(scope), Some(pair)) = (fields.next(), fields.next()) {
        if scope.is_empty() && pair.is_empty() {
            continue;
        }
        let (key, value) = match pair.split_once('\n') {
            Some((key, value)) => (key, Some(value.to_string())),
            None => (pair, None),
        };
        entries.push(ConfigEntry {
            scope: scope.to_string(),
            key: key.to_string(),
            value,
        });
    }
    entries
}

/// Value of the last entry named `key` in any scope (Git's own precedence).
pub(super) fn config_last<'a>(entries: &'a [ConfigEntry], key: &str) -> Option<&'a str> {
    entries
        .iter()
        .rev()
        .find(|e| e.key == key)
        .map(|e| e.value.as_deref().unwrap_or_default())
}

pub(super) fn config_values<'a>(entries: &'a [ConfigEntry], key: &str) -> Vec<&'a str> {
    entries
        .iter()
        .filter(|e| e.key == key)
        .map(|e| e.value.as_deref().unwrap_or_default())
        .collect()
}

/// Git's boolean spelling; a key without a value is `true`.
pub(super) fn config_is_true(entries: &[ConfigEntry], key: &str) -> bool {
    entries
        .iter()
        .rev()
        .find(|e| e.key == key)
        .is_some_and(|e| {
            e.value.as_deref().is_none_or(|v| {
                matches!(
                    v.to_ascii_lowercase().as_str(),
                    "" | "true" | "yes" | "on" | "1"
                )
            })
        })
}

/// The repository-local and worktree-scope configuration, one `key=value` line per entry.
pub(super) fn local_config_text(entries: &[ConfigEntry]) -> String {
    entries
        .iter()
        .filter(|e| matches!(e.scope.as_str(), "local" | "worktree"))
        .map(|e| format!("{}={}", e.key, e.value.as_deref().unwrap_or("")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Git state markers that mean an operation is in progress in a worktree (relative to its
/// git dir, so linked worktrees are right).
pub(super) const OPERATION_MARKERS: [&str; 7] = [
    "rebase-merge",
    "rebase-apply",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "sequencer",
];

/// The markers `exists` reports, in `OPERATION_MARKERS` order.
pub(super) fn markers_where(exists: impl Fn(&str) -> bool) -> Vec<String> {
    OPERATION_MARKERS
        .iter()
        .filter(|marker| exists(marker))
        .map(|marker| (*marker).to_string())
        .collect()
}

pub(super) fn present_markers(git_dir: &Path) -> Vec<String> {
    markers_where(|marker| git_dir.join(marker).exists())
}

/// `true` when a `head-name` file of an interrupted rebase names `branch`.
pub(super) fn rebase_targets(head_names: &[String], branch: &str) -> bool {
    head_names.iter().any(|name| name.trim() == branch)
}

/// What a verification compares: one worktree's HEAD, index (with flags) and status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub(super) git_dir: PathBuf,
    /// `git rev-parse --git-common-dir`, absolute.
    pub(super) common_dir: PathBuf,
    /// Full ref, or `(detached HEAD)`.
    pub(super) head_ref: String,
    /// Empty on an unborn HEAD.
    pub(super) head_oid: String,
    /// `git ls-files -s -v -z`.
    pub(super) index: String,
    /// `git status --porcelain=v2 -z --ignore-submodules=none --untracked-files=all`.
    pub(super) status: String,
}

/// The repository-wide state the gate must leave alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Capture {
    pub(super) top: Snapshot,
    /// `for-each-ref` over every namespace (stash and notes included).
    pub(super) refs: String,
    pub(super) markers: Vec<String>,
    /// `git worktree list --porcelain -z`.
    pub(super) worktrees: String,
    /// Local and worktree scope configuration.
    pub(super) config: String,
}

/// Human-readable differences between two captures (empty when equal), one per category.
pub(super) fn describe_changes(before: &Capture, after: &Capture) -> Vec<String> {
    let mut changes = Vec::new();
    let (b, a) = (&before.top, &after.top);
    if b.head_ref != a.head_ref {
        changes.push(format!(
            "the checked-out branch changed from `{}` to `{}`",
            b.head_ref, a.head_ref
        ));
    }
    if b.head_oid != a.head_oid {
        changes.push(format!("HEAD moved from {} to {}", b.head_oid, a.head_oid));
    }
    if before.refs != after.refs {
        let diff = RefTable::diff(
            &RefTable::parse(&before.refs),
            &RefTable::parse(&after.refs),
        );
        changes.push(format!("refs changed: {}", capped(&diff, 5)));
    }
    if b.index != a.index {
        changes.push(format!(
            "the index changed: {}",
            capped(&index_diff_paths(&b.index, &a.index), 5)
        ));
    }
    if b.status != a.status {
        let summary = classify_status(&a.status);
        let detail = if summary.is_dirty() {
            summary.describe()
        } else {
            "a change that is clean now".to_string()
        };
        changes.push(format!("the working tree status changed: {detail}"));
    }
    if before.markers != after.markers {
        changes.push(format!(
            "operation markers changed (now: {})",
            if after.markers.is_empty() {
                "none".to_string()
            } else {
                after.markers.join(", ")
            }
        ));
    }
    if before.worktrees != after.worktrees {
        changes.push("worktrees changed (`git worktree list`)".to_string());
    }
    if before.config != after.config {
        let old: BTreeSet<&str> = before.config.lines().collect();
        let new: BTreeSet<&str> = after.config.lines().collect();
        let keys: Vec<&str> = old
            .symmetric_difference(&new)
            .map(|line| line.split('=').next().unwrap_or(line))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        changes.push(format!(
            "repository configuration changed (local/worktree scope): {}",
            capped(&keys, 5)
        ));
    }
    changes
}

/// Differences between two snapshots of one worktree, for rollback verification.
pub(super) fn snapshot_differences(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let mut diffs = Vec::new();
    if before.head_ref != after.head_ref {
        diffs.push(format!(
            "HEAD is `{}`, expected `{}`",
            after.head_ref, before.head_ref
        ));
    }
    if before.head_oid != after.head_oid {
        diffs.push(format!(
            "HEAD is {}, expected {}",
            after.head_oid, before.head_oid
        ));
    }
    if before.index != after.index {
        diffs.push(format!(
            "index differs: {}",
            capped(&index_diff_paths(&before.index, &after.index), 5)
        ));
    }
    if before.status != after.status {
        let summary = classify_status(&after.status);
        diffs.push(format!(
            "status differs: {}",
            if summary.is_dirty() {
                summary.describe()
            } else {
                "clean now".to_string()
            }
        ));
    }
    diffs
}

/// Facts about the repository that decide whether it is supported.
pub(super) struct RepoFacts<'a> {
    pub(super) refs: &'a RefTable,
    pub(super) head_ref: &'a str,
    pub(super) base_ref: &'a str,
    pub(super) index: &'a str,
    pub(super) config: &'a [ConfigEntry],
    /// Worktrees (not prunable) that have the base branch checked out.
    pub(super) base_holders: usize,
    /// Worktrees other than this one that have the current branch checked out.
    pub(super) feature_elsewhere: usize,
    /// An active graft file (`info/grafts` or `GIT_GRAFT_FILE`), by path.
    pub(super) graft_file: Option<&'a str>,
    /// A worktree whose HEAD names a branch the filesystem resolves but no ref spells exactly.
    pub(super) aliased_worktree: Option<String>,
}

/// The first repository feature outside the supported set, as a precise message.
pub(super) fn unsupported_feature(facts: &RepoFacts<'_>) -> Option<String> {
    let replaced = facts.refs.replace_refs();
    if !replaced.is_empty() {
        return Some(format!(
            "replacement refs are active ({}); finish does not emulate `git replace`",
            capped(&replaced, 3)
        ));
    }
    if let Some(file) = facts.graft_file {
        return Some(format!(
            "the graft file `{file}` is active: grafts rewrite history behind `git replace`'s back and are not emulated"
        ));
    }
    if let Some(why) = &facts.aliased_worktree {
        return Some(why.clone());
    }
    for (what, name) in [("current branch", facts.head_ref), ("base", facts.base_ref)] {
        if facts.refs.is_symbolic(name) {
            return Some(format!("the {what} `{name}` is a symbolic ref"));
        }
    }
    let flagged = index_flagged_paths(facts.index);
    if !flagged.is_empty() {
        return Some(format!(
            "the index has entries with the assume-unchanged or skip-worktree flag: {}",
            capped(&flagged, 3)
        ));
    }
    if config_is_true(facts.config, "core.sparsecheckout") {
        return Some("sparse checkout is enabled (`core.sparseCheckout`)".to_string());
    }
    if facts.base_holders > 1 {
        return Some(format!(
            "`{}` is checked out in {} worktrees",
            facts.base_ref, facts.base_holders
        ));
    }
    if facts.feature_elsewhere > 0 {
        return Some(format!(
            "`{}` is also checked out in {} other worktree(s): finish only moves a branch that this worktree alone holds",
            facts.head_ref, facts.feature_elsewhere
        ));
    }
    None
}

/// `Some(path)` when `path` is a graft file with at least one effective line (unreadable counts:
/// finish fails closed).
pub(super) fn active_graft_file(path: &Path) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .map(str::trim)
            .any(|line| !line.is_empty() && !line.starts_with('#'))
            .then(|| path.display().to_string()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(path.display().to_string()),
    }
}

/// Worktrees (not prunable) whose HEAD names exactly `branch`. Spellings that merely resolve
/// to the same branch on this filesystem are not matched here: [`aliased_head`] refuses them.
pub(super) fn holders_of<'a>(
    worktrees: &'a [WorktreeEntry],
    branch: &str,
) -> Vec<&'a WorktreeEntry> {
    worktrees
        .iter()
        .filter(|w| !w.prunable && w.branch.as_deref() == Some(branch))
        .collect()
}

/// A worktree (not prunable) whose HEAD names a branch that resolves to a commit although no
/// ref is spelled exactly like that (`refs/heads/\u{17f}table` reaching `refs/heads/stable`
/// through a case-folding filesystem, `Main`, a normalization alias, ...). Such a worktree
/// holds a branch finish cannot attribute by name, so it is refused. Detached HEADs and
/// genuinely unborn branches (all-zero object id) are not aliases.
pub(super) fn aliased_head(worktrees: &[WorktreeEntry], refs: &RefTable) -> Option<String> {
    worktrees.iter().find_map(|w| {
        let branch = w.branch.as_deref()?;
        let resolves = w
            .head
            .as_deref()
            .is_some_and(|oid| !oid.is_empty() && oid.chars().any(|c| c != '0'));
        (!w.prunable && resolves && refs.oid(branch).is_none()).then(|| {
            format!(
                "the worktree {} has HEAD on `{branch}`, which the filesystem resolves to a commit although no ref is spelled exactly like that (a letter-case or Unicode alias of another branch)",
                w.path.display()
            )
        })
    })
}
