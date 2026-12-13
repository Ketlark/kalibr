//! Atomic work-item closure as a plumbing transaction.
//!
//! The pipeline is `PreFlight → Gate → ReviewCheck → Commit → Integrate` and always ends in a
//! structured [`FinishReport`]; once the machine has started, a failure is a computed result.
//!
//! Design rules (see `docs/architecture.md`, "Atomic finish" and its threat model):
//! - finish never rewrites history: the base must already be an ancestor of `HEAD`;
//! - every step before `Integrate` leaves refs, index and working tree alone (the gate is
//!   verified against a full snapshot, never trusted); `Commit` only writes unreachable objects;
//! - refs are always canonical (`refs/heads/...`) and every ref move is a compare-and-swap
//!   that can be reverted by the opposite compare-and-swap;
//! - the commit is built with plumbing (`commit-tree`), so hooks and porcelain configuration
//!   cannot shape it, and every git call runs with inert configuration, literal pathspecs and
//!   replacement objects disabled;
//! - repository features finish cannot reason about are refused in `PreFlight`, never emulated;
//! - a rollback never forces: it uses guarded two-tree updates and reports what it could not
//!   attribute to itself.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::check::shell_quote;
use crate::config::{CONFIG_FILE_NAME, FinishMode, ProjectConfig};
use crate::error::{Error, Result};
use crate::gate::{GateOutput, GateReport, run_gate, validate_base};
use crate::git::{
    GitRun, ScratchDir, ensure_temp_dir_outside_worktree, ensure_worktree_root, git_run_stdin,
    inert_git_config, is_valid_trailer_token,
};
use crate::review::{ReviewStatus, check_review_policy_in};
use crate::work_item::{Board, portable_path, work_items_dir_problem};

const HEADS: &str = "refs/heads/";

/// `for-each-ref` format: name, object id and symref target, NUL separated.
const REFS_FORMAT: &str = "--format=%(refname)%00%(objectname)%00%(symref)";

/// The strictly ordered steps of a finish. There is no rebase step: finish never rewrites
/// history, a branch that is behind its base is refused in `PreFlight`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishStep {
    PreFlight,
    Gate,
    ReviewCheck,
    Commit,
    Integrate,
}

impl FinishStep {
    pub const ALL: [Self; 5] = [
        Self::PreFlight,
        Self::Gate,
        Self::ReviewCheck,
        Self::Commit,
        Self::Integrate,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreFlight => "pre_flight",
            Self::Gate => "gate",
            Self::ReviewCheck => "review_check",
            Self::Commit => "commit",
            Self::Integrate => "integrate",
        }
    }

    /// The step that follows `self`, `None` after `Integrate`.
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::PreFlight => Some(Self::Gate),
            Self::Gate => Some(Self::ReviewCheck),
            Self::ReviewCheck => Some(Self::Commit),
            Self::Commit => Some(Self::Integrate),
            Self::Integrate => None,
        }
    }

    /// Only the read-only steps run in a dry run; the others are reported as planned.
    pub const fn runs_in_dry_run(self) -> bool {
        matches!(self, Self::PreFlight | Self::ReviewCheck)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Done,
    /// Dry run only: the step would run.
    Planned,
    Failed,
    /// `Integrate` only: ref moves had started, were reverted, and the revert was verified.
    RolledBack,
    /// An earlier step failed.
    NotRun,
}

impl StepStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Planned => "planned",
            Self::Failed => "failed",
            Self::RolledBack => "rolled_back",
            Self::NotRun => "not_run",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepReport {
    pub step: FinishStep,
    pub status: StepStatus,
    pub detail: Option<String>,
}

/// Why a finish stopped. Stable, snake_case in JSON; new values may be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    // PreFlight
    InvalidMessage,
    TrailerInMessage,
    GateNotConfigured,
    WorkItemUnavailable,
    HeadUnavailable,
    BaseNotLocalBranch,
    OnBaseBranch,
    /// A repository feature outside the supported set (see the threat model).
    UnsupportedRepository,
    OperationInProgress,
    DirtyWorkingTree,
    BehindBase,
    MergeCommitsInBranch,
    // Gate
    GateFailed,
    GateError,
    GateSideEffects,
    // ReviewCheck
    ReviewNotSatisfied,
    ReviewUnavailable,
    // Commit
    CommitFailed,
    // Integrate
    RemoteUnavailable,
    RefMoved,
    RefUpdateFailed,
    IntegrateTargetDirty,
    IntegrateTargetBusy,
    IntegrateTargetCollision,
    /// A worktree did not end up on the finish commit after `read-tree -m -u`.
    SyncFailed,
    PushRejected,
    PushOutcomeUnknown,
    /// A revert after a failed integrate could not be verified: manual commands are in the hint.
    RollbackFailed,
    /// An unexpected Git failure while inspecting the repository.
    GitError,
}

impl FailureReason {
    /// Every reason; keep in sync with the enum (the unit tests check names and hints).
    pub const ALL: [Self; 29] = [
        Self::InvalidMessage,
        Self::TrailerInMessage,
        Self::GateNotConfigured,
        Self::WorkItemUnavailable,
        Self::HeadUnavailable,
        Self::BaseNotLocalBranch,
        Self::OnBaseBranch,
        Self::UnsupportedRepository,
        Self::OperationInProgress,
        Self::DirtyWorkingTree,
        Self::BehindBase,
        Self::MergeCommitsInBranch,
        Self::GateFailed,
        Self::GateError,
        Self::GateSideEffects,
        Self::ReviewNotSatisfied,
        Self::ReviewUnavailable,
        Self::CommitFailed,
        Self::RemoteUnavailable,
        Self::RefMoved,
        Self::RefUpdateFailed,
        Self::IntegrateTargetDirty,
        Self::IntegrateTargetBusy,
        Self::IntegrateTargetCollision,
        Self::SyncFailed,
        Self::PushRejected,
        Self::PushOutcomeUnknown,
        Self::RollbackFailed,
        Self::GitError,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    /// The current branch is `base_branch`: the branch transaction itself integrated.
    CurrentBranch,
    /// `base_branch` is checked out in another worktree: ref moved by CAS, that worktree
    /// synchronized with `read-tree -m -u`.
    WorktreeSync,
    /// `base_branch` is checked out nowhere: ref moved by CAS.
    UpdateRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeIntegration {
    pub base: String,
    pub branch: String,
    pub commit: String,
    pub method: MergeMethod,
    /// Value of the base branch before it moved.
    pub previous_base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrIntegration {
    pub remote: String,
    pub branch: String,
    pub base: String,
    pub commit: String,
}

/// Mode-specific payload; the variant matches `FinishReport::mode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Integration {
    Merge(MergeIntegration),
    Pr(PrIntegration),
}

#[derive(Debug, Clone, Serialize)]
pub struct FinishReport {
    pub work_item: String,
    pub mode: FinishMode,
    pub dry_run: bool,
    /// `true` when every step that was supposed to run succeeded.
    pub success: bool,
    /// One entry per [`FinishStep`], in pipeline order.
    pub steps: Vec<StepReport>,
    pub failed_step: Option<FinishStep>,
    pub reason: Option<FailureReason>,
    /// Review status seen by the review check, when one ran.
    pub review_status: Option<ReviewStatus>,
    pub message: String,
    pub recovery_hint: Option<String>,
    /// Present whenever the gate ran, passed or not.
    pub gate: Option<GateReport>,
    /// Oid of the finish commit while a ref points at it (success, `push_outcome_unknown`,
    /// `rollback_failed`); `null` when nothing references it.
    pub commit: Option<String>,
    pub integration: Option<Integration>,
}

#[derive(Debug, Clone, Copy)]
pub struct FinishRequest<'a> {
    pub work_item_id: &'a str,
    /// Commit message; its first line is the Conventional Commit header.
    pub message: &'a str,
    pub dry_run: bool,
}

/// Run the finish pipeline for `request.work_item_id` in the worktree rooted at `repo_root`.
///
/// `Err` is reserved for problems that prevent the state machine from starting: an invalid
/// `config`, `repo_root` not being a Git worktree top-level, or an OS temp directory inside the
/// worktree (finish needs a private scratch directory outside it). Everything after that is
/// reported in the returned [`FinishReport`].
pub fn finish(
    repo_root: &Path,
    config: &ProjectConfig,
    request: &FinishRequest<'_>,
    gate_output: GateOutput,
) -> Result<FinishReport> {
    let invalid = |message: String| Error::InvalidConfig {
        path: repo_root.join(CONFIG_FILE_NAME),
        message,
    };
    if !is_valid_trailer_token(&config.trailer) {
        return Err(invalid(format!(
            "`trailer` must match ^[A-Za-z0-9][A-Za-z0-9-]*$, got `{}`",
            config.trailer
        )));
    }
    if let Some(problem) = work_items_dir_problem(&config.work_items_dir) {
        return Err(invalid(problem));
    }
    let top = ensure_worktree_root(repo_root)?;
    ensure_temp_dir_outside_worktree(&top)?;
    let scratch = ScratchDir::create()?;
    let hooks = scratch.path().join("hooks");
    std::fs::create_dir(&hooks).map_err(|source| Error::WriteFile {
        path: hooks.clone(),
        source,
    })?;
    // Every finish git call is pointed at a graft file that does not exist: grafts that are
    // present are refused in PreFlight, and one created later cannot reshape the history
    // finish reasons about.
    let grafts = scratch.path().join("no-grafts");
    Ok(Run::new(top, scratch, &hooks, &grafts, config, request, gate_output).run())
}

// ---------------------------------------------------------------------------------------------
// Pure helpers: message
// ---------------------------------------------------------------------------------------------

/// Validate the Conventional Commit header (first line) of `message`:
/// `<type>[(<scope>)][!]: <subject>` with a lowercase `<type>`, a non-empty scope without
/// whitespace, parentheses or colons, and a non-blank subject. A body must be separated from
/// the header by a blank line.
pub fn validate_commit_message(message: &str) -> std::result::Result<(), String> {
    const SHAPE: &str =
        "expected `<type>(<scope>): <subject>`, for example `feat(core): add atomic finish`";
    let mut lines = message.lines();
    let header = lines.next().unwrap_or("");
    if header.trim().is_empty() {
        return Err(format!("commit message is empty; {SHAPE}"));
    }
    if header.chars().any(char::is_control) {
        return Err("commit header contains control characters".to_string());
    }
    if lines.next().is_some_and(|second| !second.trim().is_empty()) {
        return Err("commit header must be followed by a blank line before the body".to_string());
    }
    let Some((head, subject)) = header.split_once(": ") else {
        return Err(format!("invalid commit header `{header}`; {SHAPE}"));
    };
    if subject.trim().is_empty() || subject.starts_with(char::is_whitespace) {
        return Err(format!("commit header `{header}` has no subject; {SHAPE}"));
    }
    let head = head.strip_suffix('!').unwrap_or(head);
    let (kind, scope) = match head.split_once('(') {
        Some((kind, rest)) => match rest.strip_suffix(')') {
            Some(scope) => (kind, Some(scope)),
            None => return Err(format!("invalid commit header `{header}`; {SHAPE}")),
        },
        None => (head, None),
    };
    if kind.is_empty() || !kind.chars().all(|c| c.is_ascii_lowercase()) {
        return Err(format!(
            "invalid commit type `{kind}` in `{header}`: use lowercase letters, {SHAPE}"
        ));
    }
    if let Some(scope) = scope
        && (scope.is_empty()
            || scope
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | ':')))
    {
        return Err(format!(
            "invalid commit scope `{scope}` in `{header}`: it must be non-empty without whitespace, parentheses or colons"
        ));
    }
    Ok(())
}

/// 1-based number of the first line of `message` that matches `^\s*<trailer>\s*:` (ASCII
/// case-insensitive): user text must not be able to forge, or look like, a delivery trailer.
pub fn find_trailer_injection(message: &str, trailer: &str) -> Option<usize> {
    let key = trailer.to_ascii_lowercase();
    message
        .lines()
        .position(|line| {
            let lower = line.trim_start().to_ascii_lowercase();
            lower
                .strip_prefix(&key)
                .is_some_and(|rest| rest.trim_start().starts_with(':'))
        })
        .map(|index| index + 1)
}

/// The commit message: the validated user text, then the delivery trailer appended by kalibr.
fn build_commit_message(message: &str, trailer: &str, work_item: &str) -> String {
    format!("{}\n\n{trailer}: {work_item}\n", message.trim_end())
}

/// `url` with any `user:password@` / token part of its authority replaced, so that a
/// credential embedded in a remote URL never reaches a report, a hint or a log.
fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    match authority.rsplit_once('@') {
        Some((_, host)) => format!("{scheme}://***@{host}{tail}"),
        None => url.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Pure helpers: parsed repository state
// ---------------------------------------------------------------------------------------------

/// Working-tree state for the strict clean rule: nothing may be unstaged, staged, untracked
/// or unmerged.
#[derive(Debug, Default, PartialEq, Eq)]
struct StatusSummary {
    unmerged: Vec<String>,
    untracked: Vec<String>,
    unstaged: Vec<String>,
    staged: Vec<String>,
}

impl StatusSummary {
    fn is_dirty(&self) -> bool {
        !(self.unmerged.is_empty()
            && self.untracked.is_empty()
            && self.unstaged.is_empty()
            && self.staged.is_empty())
    }

    /// One line naming every kind of change (at most five paths each).
    fn describe(&self) -> String {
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
fn capped<S: AsRef<str>>(items: &[S], limit: usize) -> String {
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
fn classify_status(raw: &str) -> StatusSummary {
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
struct RefTable {
    entries: BTreeMap<String, (String, String)>,
}

impl RefTable {
    fn parse(raw: &str) -> Self {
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

    fn oid(&self, name: &str) -> Option<&str> {
        self.entries.get(name).map(|(oid, _)| oid.as_str())
    }

    fn is_symbolic(&self, name: &str) -> bool {
        self.entries
            .get(name)
            .is_some_and(|(_, symref)| !symref.is_empty())
    }

    fn replace_refs(&self) -> Vec<&str> {
        self.entries
            .keys()
            .filter(|name| name.starts_with("refs/replace/"))
            .map(String::as_str)
            .collect()
    }

    /// `+name` added, `-name` removed, `~name` changed, compared to `before`.
    fn diff(before: &Self, after: &Self) -> Vec<String> {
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
struct IndexEntry<'a> {
    tag: char,
    path: &'a str,
}

fn parse_index(raw: &str) -> Vec<IndexEntry<'_>> {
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
struct IndexIdentity<'a> {
    mode: &'a str,
    oid: &'a str,
    stage: &'a str,
}

/// Entries of `ls-files -s -v -z` by path (the first stage seen for a path wins).
fn index_entries(raw: &str) -> BTreeMap<&str, IndexIdentity<'_>> {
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
fn index_flagged_paths(raw: &str) -> Vec<String> {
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
fn index_diff_paths(before: &str, after: &str) -> Vec<String> {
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
struct ConfigEntry {
    scope: String,
    key: String,
    value: Option<String>,
}

/// Parse `scope NUL key NL value NUL` records (a key without a value has no newline).
fn parse_config(raw: &str) -> Vec<ConfigEntry> {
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
fn config_last<'a>(entries: &'a [ConfigEntry], key: &str) -> Option<&'a str> {
    entries
        .iter()
        .rev()
        .find(|e| e.key == key)
        .map(|e| e.value.as_deref().unwrap_or_default())
}

fn config_values<'a>(entries: &'a [ConfigEntry], key: &str) -> Vec<&'a str> {
    entries
        .iter()
        .filter(|e| e.key == key)
        .map(|e| e.value.as_deref().unwrap_or_default())
        .collect()
}

/// Git's boolean spelling; a key without a value is `true`.
fn config_is_true(entries: &[ConfigEntry], key: &str) -> bool {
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
fn local_config_text(entries: &[ConfigEntry]) -> String {
    entries
        .iter()
        .filter(|e| matches!(e.scope.as_str(), "local" | "worktree"))
        .map(|e| format!("{}={}", e.key, e.value.as_deref().unwrap_or("")))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorktreeEntry {
    path: PathBuf,
    /// Full ref (`refs/heads/main`), `None` for a detached or bare worktree.
    branch: Option<String>,
    /// The commit HEAD resolves to (`HEAD <oid>`); all zeros for an unborn branch.
    head: Option<String>,
    prunable: bool,
}

/// Parse `git worktree list --porcelain -z`: NUL-terminated `key value` fields, a record ends
/// with an empty field.
fn parse_worktrees(raw: &[u8]) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;
    for field in raw.split(|b| *b == 0) {
        let field = String::from_utf8_lossy(field);
        if field.is_empty() {
            entries.extend(current.take());
        } else if let Some(path) = field.strip_prefix("worktree ") {
            entries.extend(current.take());
            current = Some(WorktreeEntry {
                path: PathBuf::from(path),
                branch: None,
                head: None,
                prunable: false,
            });
        } else if let Some(entry) = current.as_mut() {
            if let Some(oid) = field.strip_prefix("HEAD ") {
                entry.head = Some(oid.to_string());
            } else if let Some(branch) = field.strip_prefix("branch ") {
                entry.branch = Some(branch.to_string());
            } else if field == "prunable" || field.starts_with("prunable ") {
                entry.prunable = true;
            }
        }
    }
    entries.extend(current);
    entries
}

/// Git state markers that mean an operation is in progress in a worktree (relative to its
/// git dir, so linked worktrees are right).
const OPERATION_MARKERS: [&str; 7] = [
    "rebase-merge",
    "rebase-apply",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "sequencer",
];

/// The markers `exists` reports, in `OPERATION_MARKERS` order.
fn markers_where(exists: impl Fn(&str) -> bool) -> Vec<String> {
    OPERATION_MARKERS
        .iter()
        .filter(|marker| exists(marker))
        .map(|marker| (*marker).to_string())
        .collect()
}

fn present_markers(git_dir: &Path) -> Vec<String> {
    markers_where(|marker| git_dir.join(marker).exists())
}

/// `true` when a `head-name` file of an interrupted rebase names `branch`.
fn rebase_targets(head_names: &[String], branch: &str) -> bool {
    head_names.iter().any(|name| name.trim() == branch)
}

/// What a verification compares: one worktree's HEAD, index (with flags) and status.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    git_dir: PathBuf,
    /// `git rev-parse --git-common-dir`, absolute.
    common_dir: PathBuf,
    /// Full ref, or `(detached HEAD)`.
    head_ref: String,
    /// Empty on an unborn HEAD.
    head_oid: String,
    /// `git ls-files -s -v -z`.
    index: String,
    /// `git status --porcelain=v2 -z --ignore-submodules=none --untracked-files=all`.
    status: String,
}

/// The repository-wide state the gate must leave alone.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Capture {
    top: Snapshot,
    /// `for-each-ref` over every namespace (stash and notes included).
    refs: String,
    markers: Vec<String>,
    /// `git worktree list --porcelain -z`.
    worktrees: String,
    /// Local and worktree scope configuration.
    config: String,
}

/// Human-readable differences between two captures (empty when equal), one per category.
fn describe_changes(before: &Capture, after: &Capture) -> Vec<String> {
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
fn snapshot_differences(before: &Snapshot, after: &Snapshot) -> Vec<String> {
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
struct RepoFacts<'a> {
    refs: &'a RefTable,
    head_ref: &'a str,
    base_ref: &'a str,
    index: &'a str,
    config: &'a [ConfigEntry],
    /// Worktrees (not prunable) that have the base branch checked out.
    base_holders: usize,
    /// Worktrees other than this one that have the current branch checked out.
    feature_elsewhere: usize,
    /// An active graft file (`info/grafts` or `GIT_GRAFT_FILE`), by path.
    graft_file: Option<&'a str>,
    /// A worktree whose HEAD names a branch the filesystem resolves but no ref spells exactly.
    aliased_worktree: Option<String>,
}

/// The first repository feature outside the supported set, as a precise message.
fn unsupported_feature(facts: &RepoFacts<'_>) -> Option<String> {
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
fn active_graft_file(path: &Path) -> Option<String> {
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
fn holders_of<'a>(worktrees: &'a [WorktreeEntry], branch: &str) -> Vec<&'a WorktreeEntry> {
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
fn aliased_head(worktrees: &[WorktreeEntry], refs: &RefTable) -> Option<String> {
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

/// `diff-tree` arguments for a raw listing that cannot be shaped by configuration: object ids
/// in full, submodule changes never hidden (`submodule.<name>.ignore` cannot drop a gitlink).
const RAW_DIFF_ARGS: [&str; 7] = [
    "diff-tree",
    "-r",
    "-z",
    "--raw",
    "--no-renames",
    "--no-abbrev",
    "--ignore-submodules=none",
];

/// Paths of `changes` with mode `160000` (a gitlink) on either side.
fn gitlink_paths(changes: &[PathChange]) -> Vec<String> {
    changes
        .iter()
        .filter(|c| c.is_gitlink())
        .map(|c| c.path.clone())
        .collect()
}

/// `branch.<name>.remote`, else `origin`.
fn remote_name_for(config: &[ConfigEntry], branch: &str) -> String {
    config_last(config, &format!("branch.{branch}.remote"))
        .filter(|name| !name.is_empty())
        .unwrap_or("origin")
        .to_string()
}

/// Does a fetch refspec write into `refs/heads/`?
fn fetch_maps_into_heads(spec: &str) -> bool {
    let spec = spec.trim_start_matches('+');
    spec.split_once(':')
        .is_some_and(|(_, dst)| dst.starts_with("refs/heads/") || dst == "refs/heads")
}

/// A remote name finish can push to: not `.`, listed by `git remote`, and whose fetch refspecs
/// never write into `refs/heads/` (a push to it could not leave local branches alone).
fn check_remote_name(
    name: &str,
    known: &[String],
    config: &[ConfigEntry],
) -> std::result::Result<(), String> {
    if name == "." || name.starts_with('-') {
        return Err(format!("remote `{name}` is not a pushable remote"));
    }
    if !known.iter().any(|k| k == name) {
        return Err(format!("remote `{name}` is not configured (`git remote`)"));
    }
    for spec in config_values(config, &format!("remote.{name}.fetch")) {
        if fetch_maps_into_heads(spec) {
            return Err(format!(
                "remote `{name}` fetches into refs/heads/ (`{spec}`): a mirror of local branches is not supported"
            ));
        }
    }
    Ok(())
}

/// The one push URL of a remote (`git remote get-url --push --all`), never an option.
fn single_push_url(urls: &[String]) -> std::result::Result<String, String> {
    match urls {
        [url] if !url.is_empty() && !url.starts_with('-') => Ok(url.clone()),
        [] => Err("the remote has no push URL".to_string()),
        [url] => Err(format!("unusable push URL `{}`", redact_url(url))),
        many => Err(format!(
            "the remote has {} push URLs; finish pushes to exactly one",
            many.len()
        )),
    }
}

/// One entry of `diff-tree -r -z --raw --no-renames --no-abbrev`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PathChange {
    /// `A`, `D`, `M` or `T`.
    kind: char,
    path: String,
    old_mode: String,
    new_mode: String,
    old_oid: String,
    new_oid: String,
}

impl PathChange {
    fn is_gitlink(&self) -> bool {
        self.old_mode == "160000" || self.new_mode == "160000"
    }

    /// The same change seen from the other tree.
    fn inverse(&self) -> Self {
        Self {
            kind: match self.kind {
                'A' => 'D',
                'D' => 'A',
                other => other,
            },
            path: self.path.clone(),
            old_mode: self.new_mode.clone(),
            new_mode: self.old_mode.clone(),
            old_oid: self.new_oid.clone(),
            new_oid: self.old_oid.clone(),
        }
    }

    /// The index entry (mode, object id) the path has after the change, `None` when removed.
    fn after(&self) -> Option<(&str, &str)> {
        (self.kind != 'D').then_some((self.new_mode.as_str(), self.new_oid.as_str()))
    }
}

/// Parse a `diff-tree -r -z --raw` listing: `:<old mode> <new mode> <old> <new> <status>\0<path>\0`.
fn parse_raw_changes(raw: &str) -> Vec<PathChange> {
    let mut fields = raw.split('\0').filter(|f| !f.is_empty());
    let mut changes = Vec::new();
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        if let [old_mode, new_mode, old_oid, new_oid, status, ..] = parts[..]
            && let Some(kind) = status.chars().next()
        {
            changes.push(PathChange {
                kind,
                path: path.to_string(),
                old_mode: old_mode.to_string(),
                new_mode: new_mode.to_string(),
                old_oid: old_oid.to_string(),
                new_oid: new_oid.to_string(),
            });
        }
    }
    changes
}

/// Entries of a directory; only `NotFound` proves absence, any other failure is an error.
fn list_dir(dir: &Path) -> std::result::Result<Vec<OsString>, String> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|entry| {
                entry
                    .map(|e| e.file_name())
                    .map_err(|e| format!("cannot list `{}`: {e}", dir.display()))
            })
            .collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(format!("cannot list `{}`: {err}", dir.display())),
    }
}

/// Everything below `dir` (relative path `rel`) that the tracked tree does not account for.
/// A directory that is replaced by a file takes all of its contents with it, ignored files
/// included, so each of them must be tracked.
fn untracked_below(
    dir: &Path,
    rel: &str,
    tracked: &BTreeSet<String>,
    found: &mut BTreeSet<String>,
) {
    let names = match list_dir(dir) {
        Ok(names) => names,
        Err(why) => {
            found.insert(why);
            return;
        }
    };
    for name in names {
        if found.len() >= 8 {
            return;
        }
        let name_text = name.to_string_lossy();
        let child_rel = format!("{rel}/{name_text}");
        if !tracked.contains(&child_rel) {
            found.insert(format!(
                "`{child_rel}` is not tracked and would be deleted with `{rel}`"
            ));
            continue;
        }
        let child = dir.join(&name);
        match child.symlink_metadata() {
            Ok(meta) if meta.is_dir() => untracked_below(&child, &child_rel, tracked, found),
            Ok(_) => {}
            Err(err) => {
                found.insert(format!("cannot inspect `{child_rel}`: {err}"));
            }
        }
    }
}

/// Is `alias` (an existing tracked entry spelled in a different letter case) going away
/// entirely with `changes`? Then a case-only rename is safe even on a case-insensitive disk.
fn alias_is_removed(alias: &str, changes: &[PathChange], tracked: &BTreeSet<String>) -> bool {
    if !tracked.contains(alias) {
        return false;
    }
    let removed: BTreeSet<&str> = changes
        .iter()
        .filter(|c| c.kind == 'D')
        .map(|c| c.path.as_str())
        .collect();
    let prefix = format!("{alias}/");
    let below: Vec<&String> = tracked
        .range(prefix.clone()..)
        .take_while(|p| p.starts_with(&prefix))
        .collect();
    let is_file = |path: &str| {
        let child = format!("{path}/");
        !below.iter().any(|p| p.starts_with(&child))
    };
    below
        .iter()
        .all(|p| !is_file(p) || removed.contains(p.as_str()))
        && (!below.is_empty() || removed.contains(alias))
}

/// What the filesystem says about one path component of an incoming path.
#[derive(Debug, PartialEq, Eq)]
enum NameVerdict {
    /// A directory entry with exactly these bytes exists.
    Exact,
    /// No entry has this name and the filesystem does not resolve it to another one.
    Absent,
    /// No entry has exactly this name, yet the filesystem resolves it to an existing entry:
    /// the two spellings are equivalent to it (letter case, Unicode normalisation, final
    /// sigma, ...). The payload is the on-disk spelling when it differs from the incoming one
    /// by ASCII letter case alone, the only equivalence finish can attribute.
    Alias(Option<String>),
    /// The filesystem could not answer.
    Unreadable(String),
}

/// Probe, never model: `names` is the listing of the parent, `stat` asks the filesystem about
/// the component itself. Only an exact byte-equal name or a `NotFound` answer proves what is
/// there; a successful stat of a name the listing does not hold is an alias.
fn classify_name(
    names: &[OsString],
    component: &str,
    stat: impl FnOnce() -> std::io::Result<()>,
) -> NameVerdict {
    if names.iter().any(|n| n.as_os_str() == component) {
        return NameVerdict::Exact;
    }
    match stat() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => NameVerdict::Absent,
        Err(err) => NameVerdict::Unreadable(err.to_string()),
        Ok(()) => NameVerdict::Alias(
            names
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .find(|n| n.eq_ignore_ascii_case(component)),
        ),
    }
}

/// Paths of `changes` that applying them to `holder` could not do without replacing something
/// finish cannot attribute to the tree currently checked out there. `tracked` lists the files
/// and directories of that tree (`ls-tree -r -t`). Every path is walked component by component
/// and each component is probed on the real filesystem ([`classify_name`]): only a `NotFound`
/// proves absence, any other error is itself a refusal, and a name the listing does not hold
/// but the filesystem resolves is an alias. An alias is accepted only when it is an ASCII-case
/// spelling of a tracked entry that the same change removes entirely, with nothing untracked
/// or ignored below it; every other alias is a collision. A directory replaced by a file must
/// hold nothing untracked.
fn find_collisions(
    holder: &Path,
    changes: &[PathChange],
    tracked: &BTreeSet<String>,
) -> Vec<String> {
    find_collisions_with(holder, changes, tracked, &|path| {
        path.symlink_metadata().map(|_| ())
    })
}

/// [`find_collisions`] with the filesystem's answer to "does this path exist" injected, so the
/// decision can be covered on every platform.
fn find_collisions_with(
    holder: &Path,
    changes: &[PathChange],
    tracked: &BTreeSet<String>,
    stat: &dyn Fn(&Path) -> std::io::Result<()>,
) -> Vec<String> {
    let mut listings: HashMap<PathBuf, std::result::Result<Vec<OsString>, String>> = HashMap::new();
    let mut found = BTreeSet::new();
    for change in changes {
        let components: Vec<&str> = change.path.split('/').collect();
        let mut dir = holder.to_path_buf();
        let mut rel = String::new();
        for (index, component) in components.iter().enumerate() {
            let last = index + 1 == components.len();
            let parent_rel = rel.clone();
            if !rel.is_empty() {
                rel.push('/');
            }
            rel.push_str(component);
            let names = match listings
                .entry(dir.clone())
                .or_insert_with(|| list_dir(&dir))
            {
                Ok(names) => names,
                Err(why) => {
                    found.insert(why.clone());
                    break;
                }
            };
            match classify_name(names, component, || stat(&dir.join(component))) {
                NameVerdict::Exact => {}
                NameVerdict::Absent => break,
                NameVerdict::Unreadable(why) => {
                    found.insert(format!("cannot inspect `{rel}`: {why}"));
                    break;
                }
                NameVerdict::Alias(None) => {
                    found.insert(format!(
                        "`{rel}` does not exist under that spelling, but the filesystem treats it as an existing, differently spelled entry"
                    ));
                    break;
                }
                NameVerdict::Alias(Some(alias)) => {
                    let alias_dir = dir.join(&alias);
                    let alias_rel = if parent_rel.is_empty() {
                        alias
                    } else {
                        format!("{parent_rel}/{alias}")
                    };
                    if !alias_is_removed(&alias_rel, changes, tracked) {
                        found.insert(format!(
                            "`{rel}` differs only by letter case from the existing `{alias_rel}`"
                        ));
                    } else if alias_dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                        // The disk will write into the alias: whatever is on it must be a
                        // tracked entry that this very change removes.
                        untracked_below(&alias_dir, &alias_rel, tracked, &mut found);
                    }
                    break;
                }
            }
            let next = dir.join(component);
            let meta = match next.symlink_metadata() {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(err) => {
                    found.insert(format!("cannot inspect `{rel}`: {err}"));
                    break;
                }
            };
            let is_tracked = tracked.contains(&rel);
            if last {
                if change.kind == 'A' && !is_tracked {
                    found.insert(format!("`{rel}` already exists and is not tracked"));
                } else if matches!(change.kind, 'A' | 'T') && meta.is_dir() {
                    untracked_below(&next, &rel, tracked, &mut found);
                }
            } else if meta.file_type().is_symlink() && !is_tracked {
                found.insert(format!(
                    "`{rel}` is a symlink in the path of `{}`",
                    change.path
                ));
            } else if meta.is_file() && !is_tracked {
                found.insert(format!(
                    "`{rel}` is an untracked file in the way of the directory needed by `{}`",
                    change.path
                ));
            }
            if !last && !meta.is_dir() {
                break;
            }
            dir = next;
        }
    }
    found.into_iter().collect()
}

/// What a push looked like from the remote after it failed or succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushOutcome {
    /// The remote branch is at the pushed commit.
    Pushed,
    /// The remote branch is exactly where it was before the push.
    NotUpdated,
    /// Anything else, or the remote could not be read.
    Unknown,
}

/// `post` is `None` when the remote could not be queried after the push.
fn classify_push_outcome(pre: Option<&str>, post: Option<Option<&str>>, new: &str) -> PushOutcome {
    match post {
        Some(Some(tip)) if tip == new => PushOutcome::Pushed,
        Some(tip) if tip == pre => PushOutcome::NotUpdated,
        _ => PushOutcome::Unknown,
    }
}

/// `git ls-remote` output reduced to the value of exactly `refname`.
fn remote_ref_value(listing: &str, refname: &str) -> Option<String> {
    listing.lines().find_map(|line| {
        let (oid, name) = line.split_once('\t')?;
        (name.trim() == refname).then(|| oid.trim().to_string())
    })
}

/// Rejected lines (`!\t<from>:<to>\t<summary> (<reason>)`) of `git push --porcelain`.
fn rejected_push_lines(porcelain: &str) -> Vec<String> {
    porcelain
        .lines()
        .filter(|line| line.starts_with("!\t"))
        .map(|line| line.trim_start_matches("!\t").replace('\t', " "))
        .collect()
}

fn short_ref(full: &str) -> &str {
    full.strip_prefix(HEADS).unwrap_or(full)
}

/// Verify the raw bytes of a commit object: exactly the pinned tree and parent, no extra
/// header that changes how the message is read (`encoding`, signatures), and the message
/// byte-for-byte as built.
fn check_raw_commit(
    raw: &str,
    tree: &str,
    parent: &str,
    message: &str,
) -> std::result::Result<(), String> {
    let Some((headers, body)) = raw.split_once("\n\n") else {
        return Err("the commit object has no message".to_string());
    };
    let mut parents = Vec::new();
    let mut found_tree = None;
    for line in headers.lines() {
        match line.split_once(' ') {
            Some(("tree", oid)) => found_tree = Some(oid),
            Some(("parent", oid)) => parents.push(oid),
            Some(("author" | "committer", _)) => {}
            Some((other, _)) => return Err(format!("unexpected `{other}` header")),
            None => return Err(format!("malformed header line `{line}`")),
        }
    }
    if found_tree != Some(tree) {
        return Err(format!("tree is {found_tree:?}, expected {tree}"));
    }
    if parents != [parent] {
        return Err(format!("parents are {parents:?}, expected [{parent}]"));
    }
    if body != message {
        return Err("the stored message differs from the message that was built".to_string());
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Pure helpers: recovery hints and repair commands
// ---------------------------------------------------------------------------------------------

/// Facts a recovery hint may mention. Every value is observed state, never an assumption.
#[derive(Debug, Clone, Default)]
struct HintContext {
    work_item: String,
    trailer: String,
    head_ref: String,
    base_ref: String,
    items_dir: String,
    remote: String,
    base_worktree: String,
    review_status: Option<ReviewStatus>,
    /// The remote branch tip before the push, when it was readable.
    remote_tip: Option<String>,
    /// Exact commands that repair what is left after a failed rollback, from observed state.
    manual_commands: Vec<String>,
    /// What the rollback preserved or could not touch (competing writers, changed ownership).
    notes: Vec<String>,
    /// Observed after a failed rollback: what the refs look like now.
    observed: String,
    commit: String,
    /// The rollback was attempted and verified, and nothing had to be preserved.
    rolled_back: bool,
    /// The remote has the finish commit: it is published, whatever the local state is.
    published: bool,
}

/// The recovery hint for every failure reason (pure).
fn recovery_hint(reason: FailureReason, ctx: &HintContext) -> String {
    use FailureReason as R;
    let branch = shell_quote(short_ref(&ctx.head_ref));
    let base = shell_quote(short_ref(&ctx.base_ref));
    let base_ref = shell_quote(&ctx.base_ref);
    let head_ref = shell_quote(&ctx.head_ref);
    let remote = shell_quote(&ctx.remote);
    let items_dir = &ctx.items_dir;
    let mut hint = match reason {
        R::InvalidMessage => {
            "pass -m \"<type>(<scope>): <subject>\", for example -m \"feat(core): add atomic finish\"".to_string()
        }
        R::TrailerInMessage => format!(
            "remove the `{}:` line from the message: kalibr adds the delivery trailer itself",
            ctx.trailer
        ),
        R::GateNotConfigured => {
            "add a `[gate]` section with `command = \"...\"` to .delivery.toml".to_string()
        }
        R::WorkItemUnavailable => format!(
            "`kalibr board` lists the open work items; `{}` needs a committed file under `{items_dir}` and a backlog that parses",
            ctx.work_item
        ),
        R::HeadUnavailable => {
            "check out a branch that has at least one commit (git switch <branch>)".to_string()
        }
        R::BaseNotLocalBranch => {
            "set `base_branch` in .delivery.toml to the exact name of an existing local branch (git branch --list), not a tag, a remote ref, a revision expression or a `refs/...` path".to_string()
        }
        R::OnBaseBranch => format!(
            "pr mode never finishes on {base}; switch to a feature branch (git switch -c <feature>)"
        ),
        R::UnsupportedRepository => {
            "finish supports plain repositories only (see \"Threat model and supported repositories\" in docs/architecture.md): remove the feature named in the message (for example git replace -d, git update-index --no-assume-unchanged / --no-skip-worktree, git sparse-checkout disable, a single push URL for the remote), or deliver this item by hand".to_string()
        }
        R::OperationInProgress => {
            "finish or abort the Git operation in progress (git rebase --abort, git merge --abort, git cherry-pick --abort, git revert --abort, git bisect reset), then retry".to_string()
        }
        R::DirtyWorkingTree => {
            "finish needs a completely clean tree: commit or stash every change first, including edits to work items".to_string()
        }
        R::BehindBase => format!(
            "{branch} does not contain {base}: rebase it (git rebase {base_ref}), re-run the gate and the review on the result, then finish again. finish never rewrites history"
        ),
        R::MergeCommitsInBranch => format!(
            "{branch} contains merge commits that are not on {base}; linearize it (git rebase {base_ref}), re-run the gate and the review, then finish again"
        ),
        R::GateFailed => {
            "fix what the gate reported (see the gate output), then finish again; if the message lists repository changes, undo them first: the gate must be side-effect free. finish itself changed nothing".to_string()
        }
        R::GateError => {
            "the gate command could not be run; check `[gate].command` in .delivery.toml and retry".to_string()
        }
        R::GateSideEffects => format!(
            "the gate must not change the repository: make it side-effect free, restore what it changed (for example git switch {branch}, git reset, remove the files it wrote), then finish again. finish itself changed nothing"
        ),
        R::ReviewNotSatisfied => review_hint(ctx),
        R::ReviewUnavailable => {
            "resolve the repository problem above (unmerged index, split index, temp directory inside the worktree, unreadable receipt, a reviewed tree that is not HEAD's tree) and retry".to_string()
        }
        R::CommitFailed => {
            "no ref, index or file was changed; fix the problem above (identity, object database) and retry".to_string()
        }
        R::RemoteUnavailable => format!(
            "the remote could not be read (see the message); check it with git ls-remote {remote} and your credentials, then run finish again. Nothing was changed"
        ),
        R::RefMoved => format!(
            "a ref changed while finish was running (see the message); look at it with git log --oneline -5 {head_ref} {base_ref}, then run finish again"
        ),
        R::RefUpdateFailed => {
            "git could not update the ref (a stale `.lock` file under .git/refs, permissions, or a read-only repository); fix that and run finish again".to_string()
        }
        R::IntegrateTargetDirty => format!(
            "{base} is checked out in {} and that worktree is not clean; commit or stash its changes there, then run finish again",
            shell_quote(&ctx.base_worktree)
        ),
        R::IntegrateTargetBusy => {
            "a worktree has a Git operation in progress on the base branch; finish or abort it there (for example git rebase --abort), then run finish again".to_string()
        }
        R::IntegrateTargetCollision => format!(
            "the base worktree {} holds entries (probably ignored files or a symlink) that the incoming commits would replace; move or delete them, then run finish again",
            shell_quote(&ctx.base_worktree)
        ),
        R::SyncFailed => {
            "git did not leave a worktree on the finish commit (see the message); fix the cause (permissions, a locked file), then run finish again".to_string()
        }
        R::PushRejected => {
            let mut text = format!(
                "{remote} did not take {head_ref} (see the message) and the local commit was rolled back. Fetch it and inspect how the remote branch diverges (git fetch {remote}; git log --oneline {head_ref} FETCH_HEAD), then reconcile and run finish again"
            );
            if let Some(tip) = &ctx.remote_tip {
                text.push_str(&format!(
                    ". Only if you intend to replace the remote history, make it explicit yourself: git push --force-with-lease={}:{} --no-follow-tags {remote} {head_ref}:{head_ref}. kalibr never forces",
                    shell_quote(&ctx.head_ref),
                    shell_quote(tip)
                ));
            }
            text
        }
        R::PushOutcomeUnknown => format!(
            "the push result could not be determined and the finish commit {} stays on {branch}. Check the remote: git ls-remote {remote} {head_ref}. If it shows {}, nothing more is needed. If it shows the old value, run: git push --no-follow-tags {remote} {head_ref}:{head_ref}. {}",
            shell_quote(&ctx.commit),
            shell_quote(&ctx.commit),
            if ctx.manual_commands.is_empty() {
                "No command to undo the local commit is generated: finish no longer owns that state, inspect it with git status and git for-each-ref refs/heads"
            } else {
                "To undo the local commit instead, run the commands below"
            }
        ),
        R::RollbackFailed => {
            let mut text = format!(
                "finish could not restore the repository (observed: {})",
                ctx.observed
            );
            if ctx.manual_commands.is_empty() {
                text.push_str("; no safe repair command can be generated from what was observed, inspect it with git status and git for-each-ref");
            } else {
                text.push_str("; repair it with the commands below, in order, then check git status and git for-each-ref");
            }
            text
        }
        R::GitError => {
            "inspect the repository (git status, git log --oneline -5) and retry".to_string()
        }
    };
    if ctx.published {
        // Published: undoing the local commit would diverge from the remote, and the local
        // state is not one finish can vouch for. Inspection only.
        hint = format!(
            "{remote} already has the finish commit {} on {head_ref}, so it is published; do not undo it locally unless you also mean to remove it from the remote. The local repository changed while finish was running (see the message): inspect it with git status and git for-each-ref refs/heads, then reconcile it by hand. No repair command is generated because finish no longer owns that state",
            shell_quote(&ctx.commit)
        );
    }
    if ctx.rolled_back {
        hint.push_str(". Every ref, the index and the working tree were restored and verified: the repository is as before finish started");
    }
    for note in &ctx.notes {
        hint.push_str(". ");
        hint.push_str(note);
    }
    if !ctx.manual_commands.is_empty() {
        hint.push_str(". Commands: ");
        hint.push_str(&ctx.manual_commands.join(" && "));
    }
    hint
}

fn review_hint(ctx: &HintContext) -> String {
    let id = shell_quote(&ctx.work_item);
    let base_ref = shell_quote(&ctx.base_ref);
    let record = format!(
        "kalibr review record {id} --impl <model> --reviewer <model> --verdict accept --base {base_ref}"
    );
    match ctx.review_status {
        Some(ReviewStatus::Required) => {
            format!("get a cross-family review of this exact tree, then run: {record}")
        }
        Some(ReviewStatus::Stale) => format!(
            "the reviewed diff or base changed since the receipt was recorded; have the current tree re-reviewed, then run: {record}"
        ),
        Some(ReviewStatus::SameFamilyViolation) => {
            "ask a reviewer from a different model family, then record the receipt again".to_string()
        }
        Some(ReviewStatus::UnknownFamily) => {
            "use model identifiers whose family kalibr recognizes so independence can be established, then record the receipt again".to_string()
        }
        Some(ReviewStatus::Blocked) => format!(
            "address the review findings, then record a new receipt with --verdict accept (kalibr review status {id} --base {base_ref} shows the current one)"
        ),
        Some(ReviewStatus::NotRequired | ReviewStatus::Approved) | None => {
            format!("run kalibr review status {id} --base {base_ref}")
        }
    }
}

/// A ref finish moved and what was observed afterwards.
#[derive(Debug, Clone)]
struct RefObservation {
    name: String,
    old: String,
    new: String,
    /// `None` when the ref could not be read or no longer exists.
    observed: Option<String>,
}

/// A worktree finish synchronized and what was observed afterwards.
#[derive(Debug, Clone)]
struct WorktreeObservation {
    dir: PathBuf,
    /// The branch ref whose value HEAD of this worktree follows.
    ref_name: String,
    before: Snapshot,
    /// `None` when it could not be inspected.
    now: Option<Snapshot>,
    /// Commit the worktree was moved to.
    new: String,
    /// What finish changed in this worktree (old tree → new tree): the only paths a repair
    /// may touch.
    owned: Vec<PathChange>,
}

/// The verdict of [`Run::tree_revert_check`].
#[derive(Default)]
struct RevertCheck {
    owned: Vec<PathChange>,
    /// Why the worktree must not be written to, `None` when finish owns the change.
    problem: Option<String>,
}

/// Repair commands and notes computed only from the differences observed after a rollback:
/// a CAS step that already completed is omitted, and a worktree whose HEAD no longer belongs
/// to finish is never touched. Index repairs are path-scoped and leave files alone.
fn repair_plan(
    refs: &[RefObservation],
    worktrees: &[WorktreeObservation],
) -> (Vec<String>, Vec<String>) {
    let mut commands = Vec::new();
    let mut notes = Vec::new();
    for r in refs {
        match r.observed.as_deref() {
            Some(value) if value == r.old => {}
            Some(value) if value == r.new => commands.push(format!(
                "git update-ref --no-deref {} {} {}",
                shell_quote(&r.name),
                shell_quote(&r.old),
                shell_quote(&r.new)
            )),
            Some(value) => notes.push(format!(
                "{} was moved to {value} by another writer and was left alone",
                r.name
            )),
            None => notes.push(format!("{} could not be read after the rollback", r.name)),
        }
    }
    for w in worktrees {
        let dir = shell_quote(&w.dir.to_string_lossy());
        let Some(now) = &w.now else {
            notes.push(format!(
                "{} could not be inspected after the rollback",
                w.dir.display()
            ));
            continue;
        };
        // The branch HEAD follows must still be the direct ref finish moved (or moved back): a
        // symbolic replacement resolves to the same commit and would look owned otherwise.
        let ref_is_direct = refs.iter().any(|r| {
            r.name == w.ref_name
                && r.observed
                    .as_deref()
                    .is_some_and(|v| v == r.old || v == r.new)
        });
        let owned = ref_is_direct
            && now.head_ref == w.before.head_ref
            && (now.head_oid == w.before.head_oid || now.head_oid == w.new);
        if !owned {
            notes.push(format!(
                "HEAD of {} is now `{}` at {}; finish no longer owns that worktree and left it alone",
                w.dir.display(),
                now.head_ref,
                now.head_oid
            ));
            continue;
        }
        let paths = index_diff_paths(&w.before.index, &now.index);
        if !paths.is_empty() {
            // Only a path finish changed, whose index entry is still exactly what finish wrote,
            // is repaired; any other index change belongs to somebody else.
            let current = index_entries(&now.index);
            let (mine, theirs): (Vec<&String>, Vec<&String>) = paths.iter().partition(|path| {
                w.owned.iter().any(|c| {
                    &c.path == *path
                        && match (c.after(), current.get(path.as_str())) {
                            (None, None) => true,
                            (Some((mode, oid)), Some(entry)) => {
                                entry.mode == mode && entry.oid == oid && entry.stage == "0"
                            }
                            _ => false,
                        }
                })
            });
            for chunk in mine.chunks(50) {
                let quoted: Vec<String> = chunk.iter().map(|p| shell_quote(p)).collect();
                commands.push(format!(
                    "git --literal-pathspecs -C {dir} reset -q {} -- {}",
                    shell_quote(&w.before.head_oid),
                    quoted.join(" ")
                ));
            }
            if !theirs.is_empty() {
                notes.push(format!(
                    "the index of {} has changes finish did not make ({}); they were left alone",
                    w.dir.display(),
                    capped(&theirs, 5)
                ));
            }
        }
        if paths.is_empty() && w.before.status != now.status {
            let summary = classify_status(&now.status);
            if summary.is_dirty() {
                notes.push(format!(
                    "{} still differs from its state before finish ({}); inspect it with git status, finish does not discard files",
                    w.dir.display(),
                    summary.describe()
                ));
            }
        }
    }
    (commands, notes)
}

// ---------------------------------------------------------------------------------------------
// The state machine
// ---------------------------------------------------------------------------------------------

/// A failed step: the reason is typed, the hint is derived from observed state afterwards.
struct Failure {
    reason: FailureReason,
    message: String,
}

impl Failure {
    fn new(reason: FailureReason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }

    fn git(err: &Error) -> Self {
        Self::new(FailureReason::GitError, err.to_string())
    }
}

type StepResult = std::result::Result<StepOk, Failure>;

struct StepOk {
    status: StepStatus,
    detail: Option<String>,
}

fn done(detail: impl Into<String>) -> StepResult {
    Ok(StepOk {
        status: StepStatus::Done,
        detail: Some(detail.into()),
    })
}

/// A ref move of the feature branch that may need reverting.
struct FeatureMove {
    old: String,
    new: String,
    /// `read-tree -m -u <old> <new>` was attempted in this worktree (it may have partly run).
    synced: bool,
}

/// A ref move of the base branch that may need reverting.
struct BaseMove {
    old: String,
    new: String,
    holder: Option<PathBuf>,
    /// The holder worktree before the move.
    holder_before: Option<Snapshot>,
    synced: bool,
}

/// What `plan_base_update` found out about the worktree that holds the base branch.
struct BasePlan {
    holder: Option<PathBuf>,
    holder_before: Option<Snapshot>,
}

/// The verified outcome of a revert attempt.
enum RollbackState {
    NotNeeded,
    /// Everything finish changed was restored and verified. `notes` name changes by other
    /// writers that were preserved on purpose; when non-empty the repository is not "as before".
    Verified {
        notes: Vec<String>,
    },
    Failed {
        problems: Vec<String>,
        commands: Vec<String>,
        notes: Vec<String>,
        observed: String,
        /// Some ref still points at the finish commit.
        commit_referenced: bool,
    },
}

/// What happened to a ref when finish tried to put it back.
enum RefFate {
    Restored,
    /// Someone else moved the ref: finish leaves it alone.
    Preserved(String),
    Failed(String),
}

struct Run {
    top: PathBuf,
    git_dir: PathBuf,
    scratch: ScratchDir,
    inert: Vec<String>,
    config: ProjectConfig,
    work_item: String,
    message: String,
    dry_run: bool,
    gate_output: GateOutput,
    items_dir: String,
    // Pinned by PreFlight: nothing re-reads these after the gate.
    item_path: String,
    head_ref: String,
    head_oid: String,
    base_ref: String,
    base_oid: String,
    remote: String,
    push_url: String,
    /// The other worktree that has the base branch checked out, if any.
    base_holder: Option<PathBuf>,
    /// The backlog loaded once in PreFlight and reused by the review check (the gate may not
    /// change a tracked file: that is verified).
    board: Option<Board>,
    /// Does the filesystem ignore letter case (probed once in PreFlight)?
    /// `GIT_GRAFT_FILE` value for every git call: an empty file.
    graft_env: String,
    // Progress.
    baseline: Option<Capture>,
    review_status: Option<ReviewStatus>,
    gate: Option<GateReport>,
    commit: Option<String>,
    commit_tree: String,
    integration: Option<Integration>,
    feature_move: Option<FeatureMove>,
    base_move: Option<BaseMove>,
    base_worktree: String,
    remote_tip: Option<String>,
    heads_before: Option<RefTable>,
    keep_commit: bool,
    /// The remote took the finish commit (PR mode): it is published, whatever happens locally.
    published: bool,
    steps: Vec<StepReport>,
}

impl Run {
    fn new(
        top: PathBuf,
        scratch: ScratchDir,
        hooks_dir: &Path,
        grafts: &Path,
        config: &ProjectConfig,
        request: &FinishRequest<'_>,
        gate_output: GateOutput,
    ) -> Self {
        let items_dir = portable_path(
            &Path::new(&config.work_items_dir)
                .components()
                .collect::<PathBuf>(),
        );
        Self {
            top,
            git_dir: PathBuf::new(),
            scratch,
            inert: inert_git_config(hooks_dir),
            config: config.clone(),
            work_item: request.work_item_id.to_string(),
            message: request.message.to_string(),
            dry_run: request.dry_run,
            gate_output,
            items_dir,
            item_path: String::new(),
            head_ref: String::new(),
            head_oid: String::new(),
            base_ref: String::new(),
            base_oid: String::new(),
            remote: String::new(),
            push_url: String::new(),
            base_holder: None,
            board: None,
            graft_env: grafts.to_string_lossy().into_owned(),
            baseline: None,
            review_status: None,
            gate: None,
            commit: None,
            commit_tree: String::new(),
            integration: None,
            feature_move: None,
            base_move: None,
            base_worktree: String::new(),
            remote_tip: None,
            heads_before: None,
            keep_commit: false,
            published: false,
            steps: Vec::new(),
        }
    }

    fn run(mut self) -> FinishReport {
        let mut cursor = Some(FinishStep::PreFlight);
        while let Some(step) = cursor {
            let result = if self.dry_run && !step.runs_in_dry_run() {
                Ok(self.plan(step))
            } else {
                self.execute(step)
            };
            match result {
                Ok(ok) => {
                    self.steps.push(StepReport {
                        step,
                        status: ok.status,
                        detail: ok.detail,
                    });
                    cursor = step.next();
                }
                Err(failure) => return self.fail(step, failure),
            }
        }
        self.succeed()
    }

    fn execute(&mut self, step: FinishStep) -> StepResult {
        match step {
            FinishStep::PreFlight => self.pre_flight(),
            FinishStep::Gate => self.gate_step(),
            FinishStep::ReviewCheck => self.review_check(),
            FinishStep::Commit => self.commit_step(),
            FinishStep::Integrate => self.integrate(),
        }
    }

    /// What a dry run reports for a step it does not execute.
    fn plan(&self, step: FinishStep) -> StepOk {
        let detail = match step {
            FinishStep::Gate => self
                .config
                .gate
                .as_ref()
                .map_or_else(String::new, |gate| format!("run `{}`", gate.command)),
            FinishStep::Commit => format!(
                "build a commit without `{}` on top of {} with `{}: {}`, using plumbing (no hooks)",
                self.item_path, self.head_oid, self.config.trailer, self.work_item
            ),
            FinishStep::Integrate => match self.config.finish_mode {
                FinishMode::Merge if self.head_ref == self.base_ref => format!(
                    "move `{}` (the base branch) by compare-and-swap and sync this worktree",
                    short_ref(&self.head_ref)
                ),
                FinishMode::Merge => format!(
                    "move `{}` then `{}` by compare-and-swap, never a merge commit",
                    short_ref(&self.head_ref),
                    short_ref(&self.base_ref)
                ),
                FinishMode::Pr => format!(
                    "move `{}` by compare-and-swap, then push it to `{}`",
                    short_ref(&self.head_ref),
                    self.remote
                ),
            },
            FinishStep::PreFlight | FinishStep::ReviewCheck => String::new(),
        };
        StepOk {
            status: StepStatus::Planned,
            detail: Some(detail),
        }
    }

    // ----- git plumbing helpers ----------------------------------------------------------

    /// `git -C <dir> <inert -c> <args>` with literal pathspecs and replacement objects
    /// disabled; a non-zero exit is data.
    fn exec(
        &self,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> std::result::Result<GitRun, Failure> {
        self.exec_stdin(dir, args, env, &[])
    }

    fn exec_stdin(
        &self,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        stdin: &[u8],
    ) -> std::result::Result<GitRun, Failure> {
        let mut full: Vec<&str> = self.inert.iter().map(String::as_str).collect();
        full.extend_from_slice(args);
        let mut envs = vec![
            ("GIT_LITERAL_PATHSPECS", "1"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_GRAFT_FILE", self.graft_env.as_str()),
        ];
        envs.extend_from_slice(env);
        git_run_stdin(dir, &full, &envs, stdin).map_err(|e| Failure::git(&e))
    }

    fn git(&self, args: &[&str]) -> std::result::Result<GitRun, Failure> {
        self.exec(&self.top, args, &[])
    }

    /// Like [`Run::git`] but a non-zero exit is a [`FailureReason::GitError`].
    fn git_ok(&self, args: &[&str]) -> std::result::Result<String, Failure> {
        let run = self.git(args)?;
        if run.success() {
            Ok(run.stdout)
        } else {
            Err(Failure::new(
                FailureReason::GitError,
                format!("git {} failed: {}", args.join(" "), run.diagnostic()),
            ))
        }
    }

    /// HEAD, index (with flags) and status of the worktree at `dir`: three git processes.
    /// HEAD's *first* target, so a symbolic current branch is still visible as one
    /// (`rev-parse --symbolic-full-name` would resolve it to the final ref). The file is read
    /// directly; only a layout it cannot explain falls back to `symbolic-ref`.
    fn first_head_target(&self, dir: &Path, git_dir: &str) -> std::result::Result<String, Failure> {
        Ok(
            match parse_head_file(
                std::fs::read_to_string(Path::new(git_dir).join("HEAD"))
                    .ok()
                    .as_deref(),
            ) {
                HeadFile::Symbolic(target) => target,
                HeadFile::Detached => "(detached HEAD)".to_string(),
                HeadFile::Unknown => {
                    let symbolic =
                        self.exec(dir, &["symbolic-ref", "-q", "--no-recurse", "HEAD"], &[])?;
                    if symbolic.code == Some(129) {
                        return Err(Failure::new(
                            FailureReason::UnsupportedRepository,
                            format!(
                                "finish needs Git 2.39 or newer (`git symbolic-ref --no-recurse`): {}",
                                symbolic.diagnostic()
                            ),
                        ));
                    }
                    if symbolic.success() {
                        symbolic.stdout.trim().to_string()
                    } else {
                        "(detached HEAD)".to_string()
                    }
                }
            },
        )
    }

    fn snapshot(&self, dir: &Path) -> std::result::Result<Snapshot, Failure> {
        let cannot = |run: &GitRun| {
            Failure::new(
                FailureReason::GitError,
                format!("cannot inspect {}: {}", dir.display(), run.diagnostic()),
            )
        };
        // `symbolic-ref` names the *first* target of HEAD, so a symbolic current branch is still
        // visible as one (`rev-parse --symbolic-full-name` would resolve it to the final ref).
        let head = self.exec(
            dir,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--absolute-git-dir",
                "--git-common-dir",
                "HEAD",
            ],
            &[],
        )?;
        let (git_dir, common_dir, head_oid) = if head.success() {
            let mut lines = head.stdout.lines();
            (
                lines.next().unwrap_or_default().to_string(),
                lines.next().unwrap_or_default().to_string(),
                lines.next().unwrap_or_default().to_string(),
            )
        } else {
            // An unborn HEAD: no commit to name, but the branch still exists.
            let dirs = self.exec(
                dir,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--absolute-git-dir",
                    "--git-common-dir",
                ],
                &[],
            )?;
            if !dirs.success() {
                return Err(cannot(&dirs));
            }
            let mut lines = dirs.stdout.lines();
            (
                lines.next().unwrap_or_default().to_string(),
                lines.next().unwrap_or_default().to_string(),
                String::new(),
            )
        };
        let head_ref = self.first_head_target(dir, &git_dir)?;
        let index = self.exec(dir, &["ls-files", "-s", "-v", "-z"], &[])?;
        if !index.success() {
            return Err(cannot(&index));
        }
        let status = self.exec(dir, &STATUS_ARGS, &[])?;
        if !status.success() {
            return Err(cannot(&status));
        }
        Ok(Snapshot {
            git_dir: PathBuf::from(git_dir),
            common_dir: PathBuf::from(common_dir),
            head_ref,
            head_oid,
            index: index.stdout,
            status: status.stdout,
        })
    }

    /// The full repository state the gate must leave alone, plus every configuration entry
    /// (all scopes) for the PreFlight decisions.
    fn capture(&self) -> std::result::Result<(Capture, Vec<ConfigEntry>), Failure> {
        let top = self.snapshot(&self.top)?;
        let refs = self.git_ok(&["for-each-ref", REFS_FORMAT])?;
        let worktrees = self.git_ok(&["worktree", "list", "--porcelain", "-z"])?;
        let config = parse_config(&self.git_ok(&["config", "--list", "--show-scope", "-z"])?);
        let capture = Capture {
            markers: present_markers(&top.git_dir),
            config: local_config_text(&config),
            top,
            refs,
            worktrees,
        };
        Ok((capture, config))
    }

    // ----- PreFlight ---------------------------------------------------------------------

    fn pre_flight(&mut self) -> StepResult {
        use FailureReason as R;
        if let Err(problem) = validate_commit_message(&self.message) {
            return Err(Failure::new(R::InvalidMessage, problem));
        }
        if let Some(line) = find_trailer_injection(&self.message, &self.config.trailer) {
            return Err(Failure::new(
                R::TrailerInMessage,
                format!(
                    "line {line} of the message starts with `{}:`; the delivery trailer is added by kalibr and cannot be supplied",
                    self.config.trailer
                ),
            ));
        }
        if self.config.gate.is_none() {
            return Err(Failure::new(
                R::GateNotConfigured,
                "no `[gate]` configured: finish refuses to close a work item without running the gate",
            ));
        }
        self.check_git_version()?;
        self.base_ref = base_ref_of(&self.config.base_branch)?;
        if self.work_item.chars().any(char::is_control) {
            return Err(Failure::new(
                R::WorkItemUnavailable,
                "work item id contains control characters",
            ));
        }

        let (capture, config) = self.capture()?;
        self.git_dir = capture.top.git_dir.clone();
        let refs = RefTable::parse(&capture.refs);
        let top = &capture.top;
        if !top.head_ref.starts_with(HEADS) {
            let why = if top.head_ref.starts_with('(') {
                "HEAD is detached: finish needs a branch".to_string()
            } else {
                format!("HEAD points at `{}`, not at a local branch", top.head_ref)
            };
            return Err(Failure::new(R::HeadUnavailable, why));
        }
        if top.head_oid.is_empty() {
            return Err(Failure::new(
                R::HeadUnavailable,
                format!("`{}` has no commit yet (unborn HEAD)", top.head_ref),
            ));
        }
        self.head_ref = top.head_ref.clone();
        self.head_oid = top.head_oid.clone();

        // An exact, case-sensitive match against the enumerated branches: tags, revision
        // expressions and a case-insensitive filesystem cannot make another ref pass.
        self.base_oid = pinned_base_oid(&refs, &self.base_ref)?;
        if refs.oid(&self.head_ref) != Some(self.head_oid.as_str()) {
            return Err(Failure::new(
                R::HeadUnavailable,
                format!("`{}` is not a local branch holding HEAD", self.head_ref),
            ));
        }
        if self.config.finish_mode == FinishMode::Pr && self.head_ref == self.base_ref {
            return Err(Failure::new(
                R::OnBaseBranch,
                format!(
                    "pr mode: the current branch `{}` is the base branch",
                    short_ref(&self.head_ref)
                ),
            ));
        }

        let worktrees = parse_worktrees(capture.worktrees.as_bytes());
        let base_holders = holders_of(&worktrees, &self.base_ref);
        let feature_holders = holders_of(&worktrees, &self.head_ref);
        // A worktree whose path cannot be resolved is never assumed to be this one.
        let is_elsewhere = |entry: &WorktreeEntry| {
            std::fs::canonicalize(&entry.path).map_or(true, |path| path != self.top)
        };
        let feature_elsewhere = feature_holders.iter().filter(|w| is_elsewhere(w)).count();
        let graft = [
            Some(top.common_dir.join("info").join("grafts")),
            std::env::var_os("GIT_GRAFT_FILE").map(PathBuf::from),
        ]
        .into_iter()
        .flatten()
        .find_map(|path| active_graft_file(&path));
        if let Some(why) = unsupported_feature(&RepoFacts {
            refs: &refs,
            head_ref: &self.head_ref,
            base_ref: &self.base_ref,
            index: &top.index,
            config: &config,
            base_holders: base_holders.len(),
            feature_elsewhere,
            graft_file: graft.as_deref(),
            aliased_worktree: aliased_head(&worktrees, &refs),
        }) {
            return Err(Failure::new(R::UnsupportedRepository, why));
        }
        self.base_holder = base_holders
            .iter()
            .filter(|w| is_elsewhere(w))
            .map(|w| w.path.clone())
            .next();

        if let Some(marker) = capture.markers.first() {
            return Err(Failure::new(
                R::OperationInProgress,
                format!("a Git operation is in progress in this worktree ({marker} exists)"),
            ));
        }
        let status = classify_status(&top.status);
        if status.is_dirty() {
            return Err(Failure::new(R::DirtyWorkingTree, status.describe()));
        }
        // The tree is clean, so the index is HEAD's tree: the item must be in it. (The backlog is
        // loaded here, after the cheap repository checks: it costs several git processes.)
        self.load_work_item()?;
        if !parse_index(&top.index)
            .iter()
            .any(|e| e.path == self.item_path)
        {
            return Err(Failure::new(
                R::WorkItemUnavailable,
                format!("`{}` is not committed in HEAD", self.item_path),
            ));
        }

        // finish never rewrites history: the base must already be part of this branch.
        let ancestry = self.git(&[
            "merge-base",
            "--is-ancestor",
            &self.base_oid,
            &self.head_oid,
        ])?;
        match ancestry.code {
            Some(0) => {}
            Some(1) => {
                return Err(Failure::new(
                    R::BehindBase,
                    format!(
                        "`{}` does not contain `{}` ({}): the base moved ahead of this branch",
                        short_ref(&self.head_ref),
                        short_ref(&self.base_ref),
                        self.base_oid
                    ),
                ));
            }
            _ => {
                return Err(Failure::new(
                    R::GitError,
                    format!(
                        "git merge-base --is-ancestor failed: {}",
                        ancestry.diagnostic()
                    ),
                ));
            }
        }
        let range = format!("{}..{}", self.base_oid, self.head_oid);
        let merges = self.git_ok(&["rev-list", "--merges", "--count", &range])?;
        if merges.trim() != "0" {
            return Err(Failure::new(
                R::MergeCommitsInBranch,
                format!(
                    "{} merge commit(s) between `{}` and `{}`",
                    merges.trim(),
                    short_ref(&self.base_ref),
                    short_ref(&self.head_ref)
                ),
            ));
        }
        let mut diff_args = RAW_DIFF_ARGS.to_vec();
        diff_args.extend([self.base_oid.as_str(), self.head_oid.as_str()]);
        let raw_diff = self.git_ok(&diff_args)?;
        let gitlinks = gitlink_paths(&parse_raw_changes(&raw_diff));
        if !gitlinks.is_empty() {
            return Err(Failure::new(
                R::UnsupportedRepository,
                format!(
                    "the branch changes submodules (gitlinks): {}",
                    capped(&gitlinks, 3)
                ),
            ));
        }

        if self.config.finish_mode == FinishMode::Pr {
            self.resolve_remote(&config)?;
        }
        self.baseline = Some(capture);
        done(format!(
            "branch `{}` at {} contains `{}`, tree clean",
            short_ref(&self.head_ref),
            self.head_oid,
            short_ref(&self.base_ref)
        ))
    }

    /// finish needs Git 2.39 or newer: older versions lack options it relies on
    /// (`symbolic-ref --no-recurse`, `rev-parse --path-format`).
    fn check_git_version(&self) -> std::result::Result<(), Failure> {
        // The installed git does not change while this process runs: ask once.
        static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let text = match VERSION.get() {
            Some(text) => text.clone(),
            None => {
                let run = self.git(&["--version"])?;
                VERSION
                    .get_or_init(|| run.stdout.trim().to_string())
                    .clone()
            }
        };
        git_version_failure(&text).map_or(Ok(()), Err)
    }

    fn load_work_item(&mut self) -> std::result::Result<(), Failure> {
        use FailureReason as R;
        if self.work_item.chars().any(char::is_control) {
            return Err(Failure::new(
                R::WorkItemUnavailable,
                "work item id contains control characters",
            ));
        }
        let board = Board::load_with_top_level(&self.top, &self.top, &self.config)
            .map_err(|e| Failure::new(R::WorkItemUnavailable, e.to_string()))?;
        let item = board
            .get(&self.work_item)
            .map_err(|e| Failure::new(R::WorkItemUnavailable, e.to_string()))?;
        self.item_path = portable_path(&item.path);
        self.board = Some(board);
        Ok(())
    }

    /// Resolve and pin the remote: `branch.<name>.remote`, else `origin`, listed by
    /// `git remote`, with exactly one push URL and no fetch mapping into `refs/heads/`.
    fn resolve_remote(&mut self, config: &[ConfigEntry]) -> std::result::Result<(), Failure> {
        let unsupported = |why: String| Failure::new(FailureReason::UnsupportedRepository, why);
        let name = remote_name_for(config, short_ref(&self.head_ref));
        let known: Vec<String> = self
            .git_ok(&["remote"])?
            .lines()
            .map(str::to_string)
            .collect();
        check_remote_name(&name, &known, config).map_err(unsupported)?;
        let urls = self.git_ok(&["remote", "get-url", "--push", "--all", &name])?;
        let urls: Vec<String> = urls.lines().map(str::to_string).collect();
        self.push_url =
            single_push_url(&urls).map_err(|why| unsupported(format!("remote `{name}`: {why}")))?;
        self.remote = name;
        Ok(())
    }

    // ----- Gate --------------------------------------------------------------------------

    fn gate_step(&mut self) -> StepResult {
        let Some(before) = self.baseline.clone() else {
            return Err(Failure::new(
                FailureReason::GitError,
                "no PreFlight snapshot to compare the gate against",
            ));
        };
        let report = run_gate(
            &self.top,
            &self.config,
            Some(&self.base_ref),
            self.gate_output,
        )
        .map_err(|e| Failure::new(FailureReason::GateError, e.to_string()))?;
        let passed = report.passed;
        let exit = report
            .exit_code
            .map_or_else(|| "signal".to_string(), |code| format!("exit {code}"));
        let duration = report.duration_ms;
        self.gate = Some(report);
        // The gate is the one step that runs arbitrary code: verify it left everything alone,
        // whether it passed or not.
        let (after, _) = self.capture()?;
        let changes = describe_changes(&before, &after);
        if !passed {
            let mut message = format!("gate failed ({exit}) after {duration} ms");
            if !changes.is_empty() {
                message.push_str(&format!(
                    "; it also changed the repository: {}",
                    changes.join("; ")
                ));
            }
            return Err(Failure::new(FailureReason::GateFailed, message));
        }
        if !changes.is_empty() {
            return Err(Failure::new(
                FailureReason::GateSideEffects,
                format!("the gate changed the repository: {}", changes.join("; ")),
            ));
        }
        self.baseline = Some(after);
        done(format!(
            "gate passed in {duration} ms, repository unchanged"
        ))
    }

    // ----- ReviewCheck -------------------------------------------------------------------

    fn review_check(&mut self) -> StepResult {
        let Some(board) = self.board.as_ref() else {
            return Err(Failure::new(
                FailureReason::ReviewUnavailable,
                "the backlog was not loaded in PreFlight",
            ));
        };
        let report = check_review_policy_in(
            &self.top,
            board,
            &self.config,
            &self.work_item,
            Some(&self.base_ref),
            Some(&self.base_oid),
        )
        .map_err(|e| Failure::new(FailureReason::ReviewUnavailable, e.to_string()))?;
        self.review_status = Some(report.status);
        // The review was computed against whatever the refs resolved to *then*: prove they are
        // still the pinned values, and that the reviewed tree is the commit candidate.
        let pins = self.git_ok(&[
            "rev-parse",
            &format!("{}^{{tree}}", self.head_oid),
            &self.base_ref,
            &self.head_ref,
        ])?;
        let mut pins = pins.lines();
        let head_tree = pins.next().unwrap_or_default();
        let (base_now, head_now) = (
            pins.next().unwrap_or_default(),
            pins.next().unwrap_or_default(),
        );
        if base_now != self.base_oid || head_now != self.head_oid {
            return Err(Failure::new(
                FailureReason::RefMoved,
                format!(
                    "`{}` or `{}` moved while the review was checked (now {base_now} and {head_now}, pinned {} and {})",
                    short_ref(&self.base_ref),
                    short_ref(&self.head_ref),
                    self.base_oid,
                    self.head_oid
                ),
            ));
        }
        if let Some(why) = candidate_mismatch(&report.snapshot_tree, head_tree) {
            return Err(Failure::new(FailureReason::ReviewUnavailable, why));
        }
        if report.status.is_satisfied() {
            done(format!("review {}", report.status.as_str()))
        } else {
            Err(Failure::new(
                FailureReason::ReviewNotSatisfied,
                format!(
                    "review of `{}` is `{}` ({} changed path(s) match `[review].required_on`)",
                    self.work_item,
                    report.status.as_str(),
                    report.matched_paths.len()
                ),
            ))
        }
    }

    // ----- Commit ------------------------------------------------------------------------

    /// Build the finish commit with plumbing. Only unreachable objects are written: no ref,
    /// index or working-tree file changes, and no hook runs. The commit is unsigned whatever
    /// `commit.gpgSign` says (`commit-tree` does not consult it), and author and committer come
    /// from Git's normal identity rules, including `GIT_AUTHOR_*` / `GIT_COMMITTER_*`.
    fn commit_step(&mut self) -> StepResult {
        use FailureReason as R;
        let fail = |what: String| Failure::new(R::CommitFailed, what);
        let index = self.scratch.path().join("index");
        let index_str = index.to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", index_str.as_str())];
        let step = |args: &[&str]| -> std::result::Result<String, Failure> {
            let run = self.exec(&self.top, args, &env)?;
            if run.success() {
                Ok(run.stdout)
            } else {
                Err(fail(format!(
                    "git {} failed: {}",
                    args.join(" "),
                    run.diagnostic()
                )))
            }
        };
        step(&["read-tree", &self.head_oid])?;
        step(&["update-index", "--force-remove", "--", &self.item_path])?;
        let tree = step(&["write-tree"])?.trim().to_string();

        // Exactly the work-item file is deleted, nothing else differs.
        let diff = self.git_ok(&[
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--no-renames",
            &self.head_oid,
            &tree,
        ])?;
        let expected = format!("D\0{}\0", self.item_path);
        if diff != expected {
            return Err(fail(format!(
                "the expected tree must differ from HEAD only by the removal of `{}`, got `{}`",
                self.item_path,
                diff.replace('\0', " ").trim()
            )));
        }

        let message = build_commit_message(&self.message, &self.config.trailer, &self.work_item);
        let message_file = self.scratch.path().join("message");
        std::fs::write(&message_file, &message)
            .map_err(|e| fail(format!("cannot write the commit message: {e}")))?;
        let message_arg = message_file.to_string_lossy().into_owned();
        let created = self.git(&[
            "-c",
            "i18n.commitEncoding=UTF-8",
            "commit-tree",
            &tree,
            "-p",
            &self.head_oid,
            "-F",
            &message_arg,
        ])?;
        if !created.success() {
            return Err(fail(format!(
                "git commit-tree failed: {}",
                created.diagnostic()
            )));
        }
        let oid = created.stdout.trim().to_string();
        self.verify_commit(&oid, &tree, &message)?;
        self.commit = Some(oid.clone());
        self.commit_tree = tree;
        done(format!(
            "built {oid} (parent {}, trailer `{}: {}`); no ref moved",
            self.head_oid, self.config.trailer, self.work_item
        ))
    }

    fn verify_commit(
        &self,
        oid: &str,
        tree: &str,
        message: &str,
    ) -> std::result::Result<(), Failure> {
        let wrong = |problem: String| {
            Failure::new(
                FailureReason::CommitFailed,
                format!("the built commit {oid} failed verification: {problem}"),
            )
        };
        let raw = self.git_ok(&["cat-file", "commit", oid])?;
        check_raw_commit(&raw, tree, &self.head_oid, message).map_err(wrong)?;
        let format = format!(
            "--format=%(trailers:key={},valueonly,unfold)",
            self.config.trailer
        );
        let shown = self.git_ok(&["log", "-1", &format, oid])?;
        let trailers: Vec<&str> = shown
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if trailers != [self.work_item.as_str()] {
            return Err(wrong(format!(
                "`{}` trailers are {trailers:?}, expected exactly [{}]",
                self.config.trailer, self.work_item
            )));
        }
        Ok(())
    }

    // ----- Integrate ---------------------------------------------------------------------

    fn integrate(&mut self) -> StepResult {
        let (Some(commit), Some(_)) = (self.commit.clone(), self.baseline.clone()) else {
            return Err(Failure::new(
                FailureReason::GitError,
                "no verified finish commit to integrate",
            ));
        };
        self.recheck_before_mutation()?;
        match self.config.finish_mode {
            FinishMode::Merge => self.integrate_merge(&commit),
            FinishMode::Pr => self.integrate_pr(&commit),
        }
    }

    /// Right before the first ref moves: both branches are still direct refs holding the pinned
    /// values and the worktree list is the one the gate verified. (The transaction that
    /// follows is the real guard.)
    fn recheck_before_mutation(&mut self) -> std::result::Result<(), Failure> {
        let heads = RefTable::parse(&self.git_ok(&["for-each-ref", REFS_FORMAT, "refs/heads/"])?);
        for (name, pinned) in [
            (&self.head_ref, &self.head_oid),
            (&self.base_ref, &self.base_oid),
        ] {
            if heads.is_symbolic(name) || heads.oid(name) != Some(pinned.as_str()) {
                return Err(Failure::new(
                    FailureReason::RefMoved,
                    format!(
                        "{name} changed before finish could integrate: pinned {pinned}, now {}",
                        describe_ref(&heads, name)
                    ),
                ));
            }
        }
        let worktrees = self.git_ok(&["worktree", "list", "--porcelain", "-z"])?;
        if self
            .baseline
            .as_ref()
            .is_some_and(|b| b.worktrees != worktrees)
        {
            return Err(Failure::new(
                FailureReason::RefMoved,
                "the list of worktrees changed since the gate was verified",
            ));
        }
        self.heads_before = Some(heads);
        Ok(())
    }

    /// Move one or more branches in ONE `git update-ref --stdin` transaction (`start`,
    /// `update <ref> <new> <old>` per ref, `prepare`, `commit`) with `--no-deref`: every ref
    /// moves or none does, and a ref that turned into a symbolic ref is overwritten itself,
    /// never its target.
    fn ref_transaction(&self, updates: &[(&str, &str, &str)]) -> std::result::Result<(), Failure> {
        let message = format!("kalibr finish {}", self.work_item);
        let mut input = String::from("start\0");
        for (name, new, old) in updates {
            input.push_str(&format!("update {name}\0{new}\0{old}\0"));
        }
        input.push_str("prepare\0commit\0");
        let run = self.exec_stdin(
            &self.top,
            &["update-ref", "--no-deref", "-z", "--stdin", "-m", &message],
            &[],
            input.as_bytes(),
        )?;
        if run.success() {
            Ok(())
        } else {
            Err(self.transaction_failure(updates, &run))
        }
    }

    /// Classify a failed transaction: a ref really changed (value or kind), or git could not
    /// lock or write it.
    fn transaction_failure(&self, updates: &[(&str, &str, &str)], run: &GitRun) -> Failure {
        let heads = self
            .git_ok(&["for-each-ref", REFS_FORMAT, "refs/heads/"])
            .map(|raw| RefTable::parse(&raw));
        if let Ok(heads) = heads {
            for (name, _, old) in updates {
                if heads.is_symbolic(name) || heads.oid(name) != Some(*old) {
                    return Failure::new(
                        FailureReason::RefMoved,
                        format!(
                            "{name} changed while finish was running: expected {old}, now {} ({})",
                            describe_ref(&heads, name),
                            run.diagnostic()
                        ),
                    );
                }
            }
        }
        Failure::new(
            FailureReason::RefUpdateFailed,
            format!(
                "git could not update {}: {}",
                updates
                    .iter()
                    .map(|(name, _, _)| *name)
                    .collect::<Vec<_>>()
                    .join(" and "),
                run.diagnostic()
            ),
        )
    }

    /// Every named branch is a direct ref holding the given value.
    fn verify_refs(&self, expected: &[(&str, &str)]) -> std::result::Result<(), Failure> {
        let heads = RefTable::parse(&self.git_ok(&["for-each-ref", REFS_FORMAT, "refs/heads/"])?);
        match unexpected_ref(&heads, expected) {
            Some(why) => Err(Failure::new(FailureReason::RefMoved, why)),
            None => Ok(()),
        }
    }

    /// After `read-tree -m -u`: the item is gone from the disk of `dir`, its index is exactly
    /// the finish commit's tree and, when `with_status`, nothing else differs. (`read-tree -u`
    /// only warns when it cannot unlink or write a file, so a zero exit proves nothing.)
    fn verify_synced(&self, dir: &Path, with_status: bool) -> std::result::Result<(), Failure> {
        let wrong = |why: String| Failure::new(FailureReason::SyncFailed, why);
        if dir.join(&self.item_path).symlink_metadata().is_ok() {
            return Err(wrong(format!(
                "`{}` still exists in {} after the update",
                self.item_path,
                dir.display()
            )));
        }
        let tree = self.exec(dir, &["write-tree"], &[])?;
        if !tree.success() || tree.stdout.trim() != self.commit_tree {
            return Err(wrong(format!(
                "the index of {} is not the tree of the finish commit ({})",
                dir.display(),
                if tree.success() {
                    tree.stdout.trim().to_string()
                } else {
                    tree.diagnostic()
                }
            )));
        }
        if with_status {
            let status = self.exec(dir, &STATUS_ARGS, &[])?;
            let summary = classify_status(&status.stdout);
            if !status.success() || summary.is_dirty() {
                return Err(wrong(format!(
                    "{} does not match the finish commit after the update ({})",
                    dir.display(),
                    if status.success() {
                        summary.describe()
                    } else {
                        status.diagnostic()
                    }
                )));
            }
        }
        Ok(())
    }

    /// Record the feature move in the ledger and sync this worktree (index and files) with
    /// `read-tree -m -u`, then verify the delivery. A failure leaves the ledger so `rollback`
    /// can revert it.
    fn sync_this_worktree(&mut self, new: &str) -> std::result::Result<(), Failure> {
        let old = self.head_oid.clone();
        self.feature_move = Some(FeatureMove {
            old: old.clone(),
            new: new.to_string(),
            synced: true,
        });
        let sync = self.git(&["read-tree", "-m", "-u", &old, new])?;
        if !sync.success() {
            return Err(Failure::new(
                FailureReason::SyncFailed,
                format!(
                    "git read-tree -m -u failed in this worktree: {}",
                    sync.diagnostic()
                ),
            ));
        }
        self.verify_synced(&self.top, false)
    }

    /// Move only the feature branch (a transaction of one) and sync this worktree.
    fn move_feature(&mut self, new: &str) -> std::result::Result<(), Failure> {
        let (head_ref, old) = (self.head_ref.clone(), self.head_oid.clone());
        self.ref_transaction(&[(&head_ref, new, &old)])?;
        self.sync_this_worktree(new)
    }

    fn integrate_merge(&mut self, commit: &str) -> StepResult {
        let base_short = short_ref(&self.base_ref).to_string();
        let branch_short = short_ref(&self.head_ref).to_string();
        let (head_ref, base_ref) = (self.head_ref.clone(), self.base_ref.clone());
        let mut payload = MergeIntegration {
            base: base_short.clone(),
            branch: branch_short.clone(),
            commit: commit.to_string(),
            method: MergeMethod::CurrentBranch,
            previous_base: Some(self.base_oid.clone()),
        };
        if head_ref == base_ref {
            self.move_feature(commit)?;
            self.verify_refs(&[(&head_ref, commit)])?;
            self.integration = Some(Integration::Merge(payload));
            return done(format!("`{base_short}` moved to {commit}"));
        }

        // Everything that can refuse the base update is checked before any ref moves.
        let plan = self.plan_base_update(commit)?;
        let (head_old, base_old) = (self.head_oid.clone(), self.base_oid.clone());
        self.ref_transaction(&[
            (&head_ref, commit, &head_old),
            (&base_ref, commit, &base_old),
        ])?;
        self.base_move = Some(BaseMove {
            old: base_old.clone(),
            new: commit.to_string(),
            holder: plan.holder.clone(),
            holder_before: plan.holder_before,
            synced: false,
        });
        self.sync_this_worktree(commit)?;
        payload.method = MergeMethod::UpdateRef;
        if let Some(holder) = plan.holder {
            payload.method = MergeMethod::WorktreeSync;
            if let Some(moved) = self.base_move.as_mut() {
                moved.synced = true;
            }
            let sync = self.exec(&holder, &["read-tree", "-m", "-u", &base_old, commit], &[])?;
            if !sync.success() {
                return Err(Failure::new(
                    FailureReason::SyncFailed,
                    format!(
                        "git read-tree -m -u failed in {}: {}",
                        holder.display(),
                        sync.diagnostic()
                    ),
                ));
            }
            self.verify_synced(&holder, true)?;
        }
        // Both branches must still be where the transaction put them.
        self.verify_refs(&[(&head_ref, commit), (&base_ref, commit)])?;
        self.integration = Some(Integration::Merge(payload));
        done(format!(
            "`{branch_short}` and `{base_short}` moved to {commit} (fast-forward by construction)"
        ))
    }

    /// Inspect the incoming range and the worktree that holds the base branch before anything
    /// moves.
    fn plan_base_update(&mut self, commit: &str) -> std::result::Result<BasePlan, Failure> {
        use FailureReason as R;
        let listing = self
            .baseline
            .as_ref()
            .map(|b| b.worktrees.clone())
            .unwrap_or_default();
        for entry in parse_worktrees(listing.as_bytes()) {
            let is_top = std::fs::canonicalize(&entry.path).is_ok_and(|p| p == self.top);
            // A worktree that is rebasing the base branch is detached: its `head-name` says so.
            if entry.prunable || is_top || entry.branch.is_some() {
                continue;
            }
            let git_dir = self.exec(&entry.path, &["rev-parse", "--absolute-git-dir"], &[])?;
            if !git_dir.success() {
                continue;
            }
            let git_dir = PathBuf::from(git_dir.stdout.trim());
            let head_names: Vec<String> = ["rebase-merge/head-name", "rebase-apply/head-name"]
                .iter()
                .filter_map(|name| std::fs::read_to_string(git_dir.join(name)).ok())
                .collect();
            if rebase_targets(&head_names, &self.base_ref) {
                return Err(Failure::new(
                    R::IntegrateTargetBusy,
                    format!(
                        "{} is rebasing `{}`",
                        entry.path.display(),
                        short_ref(&self.base_ref)
                    ),
                ));
            }
        }
        // The documented second gitlink check, against the real candidate: what the base
        // would receive, with submodule changes never hidden by configuration.
        let mut diff_args = RAW_DIFF_ARGS.to_vec();
        diff_args.extend([self.base_oid.as_str(), commit]);
        let changes = parse_raw_changes(&self.git_ok(&diff_args)?);
        let gitlinks = gitlink_paths(&changes);
        if !gitlinks.is_empty() {
            return Err(Failure::new(
                R::UnsupportedRepository,
                format!(
                    "the incoming commits change submodules (gitlinks): {}",
                    capped(&gitlinks, 3)
                ),
            ));
        }
        let Some(holder) = self.base_holder.clone() else {
            return Ok(BasePlan {
                holder: None,
                holder_before: None,
            });
        };
        self.base_worktree = holder.display().to_string();
        let before = self.snapshot(&holder)?;
        let marker = present_markers(&before.git_dir);
        if let Some(marker) = marker.first() {
            return Err(Failure::new(
                R::IntegrateTargetBusy,
                format!(
                    "`{}` is checked out in {} with a Git operation in progress ({marker})",
                    short_ref(&self.base_ref),
                    holder.display()
                ),
            ));
        }
        let status = classify_status(&before.status);
        if status.is_dirty() {
            return Err(Failure::new(
                R::IntegrateTargetDirty,
                format!(
                    "`{}` is checked out in {}: {}",
                    short_ref(&self.base_ref),
                    holder.display(),
                    status.describe()
                ),
            ));
        }
        // The same support rules apply to every worktree finish writes to.
        let sparse = self.exec(
            &holder,
            &["config", "--bool", "--get", "core.sparsecheckout"],
            &[],
        )?;
        if let Some(why) = holder_problem(
            &holder,
            &before,
            &self.base_ref,
            sparse.stdout.trim() == "true",
        ) {
            return Err(Failure::new(R::UnsupportedRepository, why));
        }
        // What the incoming commits would write must not meet anything on disk that the base
        // tree does not account for: a clean status does not cover ignored files.
        let tracked = self.tracked_in(&self.base_oid)?;
        let collisions = find_collisions(&holder, &changes, &tracked);
        if !collisions.is_empty() {
            return Err(Failure::new(
                R::IntegrateTargetCollision,
                format!(
                    "{} holds entries the incoming commits would replace: {}",
                    holder.display(),
                    capped(&collisions, 5)
                ),
            ));
        }
        Ok(BasePlan {
            holder: Some(holder),
            holder_before: Some(before),
        })
    }

    /// Files and directories of `tree` (`ls-tree -r -t`).
    fn tracked_in(&self, tree: &str) -> std::result::Result<BTreeSet<String>, Failure> {
        Ok(self
            .git_ok(&["ls-tree", "-r", "-t", "-z", "--name-only", tree])?
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect())
    }

    fn integrate_pr(&mut self, commit: &str) -> StepResult {
        use FailureReason as R;
        let url = self.push_url.clone();
        let shown = redact_url(&url);
        let head_ref = self.head_ref.clone();
        // Read the remote before anything moves: an unreachable remote changes nothing.
        let pre = self.ls_remote(&url, &head_ref).map_err(|why| {
            Failure::new(
                R::RemoteUnavailable,
                format!("cannot read `{shown}`: {why}"),
            )
        })?;
        self.move_feature(commit)?;
        // The pinned commit by object id, not the branch name: whatever the branch is made to
        // point at meanwhile, the push can only publish what finish built.
        let refspec = format!("{commit}:{head_ref}");
        let push = self.exec(
            &self.top,
            &[
                "-c",
                "push.followTags=false",
                "push",
                "--no-follow-tags",
                "--porcelain",
                "--",
                &url,
                &refspec,
            ],
            &[("GIT_TERMINAL_PROMPT", "0")],
        )?;
        let outcome = if push.success() {
            PushOutcome::Pushed
        } else {
            let post = self.ls_remote(&url, &head_ref).ok();
            classify_push_outcome(pre.as_deref(), post.as_ref().map(Option::as_deref), commit)
        };
        match outcome {
            PushOutcome::Pushed => {
                // Published: recorded before anything fallible, so no later failure can be
                // reported as if the commit were only local.
                self.published = true;
                self.keep_commit = true;
                // The push went to a URL, so no tracking ref may have been written: no local
                // branch other than the feature branch may have changed either, and this
                // worktree must still be on the feature branch with the finish tree.
                let heads =
                    RefTable::parse(&self.git_ok(&["for-each-ref", REFS_FORMAT, "refs/heads/"])?);
                if let Some(why) =
                    post_push_problem(self.heads_before.as_ref(), &heads, &head_ref, commit)
                {
                    return Err(Failure::new(R::RefMoved, why));
                }
                let git_dir = self
                    .baseline
                    .as_ref()
                    .map(|b| b.top.git_dir.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let head_now = self.first_head_target(&self.top, &git_dir)?;
                if head_now != head_ref {
                    return Err(Failure::new(
                        R::RefMoved,
                        format!(
                            "the push succeeded but HEAD of this worktree is now `{head_now}`, no longer `{head_ref}`"
                        ),
                    ));
                }
                self.verify_synced(&self.top, false).map_err(|f| {
                    Failure::new(R::RefMoved, format!("the push succeeded but {}", f.message))
                })?;
                self.integration = Some(Integration::Pr(PrIntegration {
                    remote: self.remote.clone(),
                    branch: short_ref(&head_ref).to_string(),
                    base: short_ref(&self.base_ref).to_string(),
                    commit: commit.to_string(),
                }));
                done(format!(
                    "pushed `{}` to `{}`",
                    short_ref(&head_ref),
                    self.remote
                ))
            }
            PushOutcome::NotUpdated => {
                self.remote_tip = pre;
                let rejected = rejected_push_lines(&push.stdout);
                let why = if rejected.is_empty() {
                    push.diagnostic()
                } else {
                    rejected.join("; ")
                };
                Err(Failure::new(
                    R::PushRejected,
                    format!("`{shown}` did not take `{}`: {why}", short_ref(&head_ref)),
                ))
            }
            PushOutcome::Unknown => {
                self.keep_commit = true;
                Err(Failure::new(
                    R::PushOutcomeUnknown,
                    format!(
                        "git push to `{shown}` failed ({}) and the remote branch could not be shown to be unchanged",
                        push.diagnostic()
                    ),
                ))
            }
        }
    }

    /// Value of exactly `refname` at `url`, `Ok(None)` when absent.
    fn ls_remote(&self, url: &str, refname: &str) -> std::result::Result<Option<String>, String> {
        let run = self
            .exec(
                &self.top,
                &["ls-remote", "--", url, refname],
                &[("GIT_TERMINAL_PROMPT", "0")],
            )
            .map_err(|f| f.message)?;
        if run.success() {
            Ok(remote_ref_value(&run.stdout, refname))
        } else {
            Err(run.diagnostic())
        }
    }

    // ----- Outcome -----------------------------------------------------------------------

    /// How `name` looks right now: `None` when it does not exist.
    fn read_ref(&self, name: &str) -> std::result::Result<Option<(String, String)>, Failure> {
        let table = RefTable::parse(&self.git_ok(&["for-each-ref", REFS_FORMAT, name])?);
        Ok(table.entries.get(name).cloned())
    }

    /// `name` as an observation string: its value, or a note when it is a symbolic ref.
    fn observe_ref(&self, name: &str) -> Option<String> {
        match self.read_ref(name) {
            Ok(Some((_, symref))) if !symref.is_empty() => {
                Some(format!("a symbolic ref to {symref}"))
            }
            Ok(Some((oid, _))) => Some(oid),
            Ok(None) | Err(_) => None,
        }
    }

    /// Move `name` from `new` back to `old` only while it is still the direct ref finish moved;
    /// anything else (another value, a symbolic ref, a missing ref) is somebody else's and is
    /// left alone. The update itself is a CAS with `--no-deref`.
    fn revert_ref(&self, name: &str, old: &str, new: &str) -> RefFate {
        let message = format!("kalibr finish rollback {}", self.work_item);
        match self.read_ref(name) {
            Err(failure) => RefFate::Failed(failure.message),
            Ok(None) => RefFate::Failed(format!("{name} no longer exists")),
            Ok(Some((_, symref))) if !symref.is_empty() => {
                RefFate::Preserved(format!("a symbolic ref to {symref}"))
            }
            Ok(Some((oid, _))) if oid == old => RefFate::Restored,
            Ok(Some((oid, _))) if oid != new => RefFate::Preserved(oid),
            Ok(Some(_)) => {
                match self.git(&["update-ref", "--no-deref", "-m", &message, name, old, new]) {
                    Ok(run) if run.success() => RefFate::Restored,
                    Ok(run) => RefFate::Failed(format!(
                        "cannot move {name} back to {old}: {}",
                        run.diagnostic()
                    )),
                    Err(failure) => RefFate::Failed(failure.message),
                }
            }
        }
    }

    /// Can finish put `dir` back from tree `new` to tree `old` without destroying anything it
    /// cannot attribute to itself? Checked *before* any write: the worktree must still be on
    /// the branch finish moved, and nothing untracked or ignored may sit where the restore
    /// would write.
    fn tree_revert_check(&self, dir: &Path, branch_ref: &str, old: &str, new: &str) -> RevertCheck {
        let mut check = RevertCheck::default();
        let mut diff_args = RAW_DIFF_ARGS.to_vec();
        diff_args.extend([old, new]);
        let changes = match self.git_ok(&diff_args) {
            Ok(raw) => parse_raw_changes(&raw),
            Err(failure) => {
                check.problem = Some(format!(
                    "cannot compute what finish changed: {}",
                    failure.message
                ));
                return check;
            }
        };
        check.owned = changes.clone();
        match self.snapshot(dir) {
            Err(failure) => {
                check.problem = Some(failure.message);
                return check;
            }
            Ok(now) => {
                if now.head_ref != branch_ref || (now.head_oid != new && now.head_oid != old) {
                    check.problem = Some(format!(
                        "HEAD of {} is now `{}` at {}: finish no longer owns that worktree",
                        dir.display(),
                        now.head_ref,
                        now.head_oid
                    ));
                    return check;
                }
            }
        }
        let inverse: Vec<PathChange> = changes.iter().map(PathChange::inverse).collect();
        match self.tracked_in(new) {
            Err(failure) => check.problem = Some(failure.message),
            Ok(tracked) => {
                let found = find_collisions(dir, &inverse, &tracked);
                if !found.is_empty() {
                    check.problem = Some(format!(
                        "restoring {} would overwrite what finish did not write: {}",
                        dir.display(),
                        capped(&found, 5)
                    ));
                }
            }
        }
        check
    }

    /// Put `dir` back from tree `new` to tree `old` with a guarded two-tree update: git refuses
    /// when a file it would overwrite is not what it expects, and finish never forces.
    fn revert_tree(&self, dir: &Path, old: &str, new: &str, problems: &mut Vec<String>) {
        match self.exec(dir, &["read-tree", "-m", "-u", new, old], &[]) {
            Ok(run) if run.success() => {}
            Ok(run) => problems.push(format!(
                "the guarded restore of {} was refused: {}",
                dir.display(),
                run.diagnostic()
            )),
            Err(failure) => problems.push(failure.message),
        }
    }

    /// Revert one recorded ref move and, when its worktree was synchronized, that worktree:
    /// ownership and occupants are verified before the first write.
    fn revert_move(
        &self,
        name: &str,
        old: &str,
        new: &str,
        worktree: Option<&Path>,
        problems: &mut Vec<String>,
    ) -> Vec<PathChange> {
        let check = worktree.map(|dir| self.tree_revert_check(dir, name, old, new));
        let fate = self.revert_ref(name, old, new);
        match (&fate, worktree, &check) {
            (RefFate::Restored, Some(dir), Some(check)) => match &check.problem {
                None => self.revert_tree(dir, old, new, problems),
                Some(why) => problems.push(why.clone()),
            },
            (RefFate::Preserved(now), Some(dir), _) => problems.push(format!(
                "`{name}` was moved to {now} by another writer, but {} was already synchronized to the finish commit; finish does not touch it",
                dir.display()
            )),
            (RefFate::Failed(why), _, _) => problems.push(why.clone()),
            _ => {}
        }
        check.map(|c| c.owned).unwrap_or_default()
    }

    /// Revert every ref move recorded in the ledger (base first), then verify refs, HEAD, index
    /// and status of every affected worktree. Anything that cannot be read counts as failed.
    fn rollback(&mut self) -> RollbackState {
        if self.feature_move.is_none() && self.base_move.is_none() {
            return RollbackState::NotNeeded;
        }
        let mut problems = Vec::new();
        let mut refs: Vec<RefObservation> = Vec::new();
        // (worktree, the ref that moves its HEAD, whether finish synchronized it)
        let mut worktrees: Vec<(WorktreeObservation, String, bool)> = Vec::new();

        if let Some(moved) = self.base_move.take() {
            let synced_holder = if moved.synced {
                moved.holder.as_deref()
            } else {
                None
            };
            let owned = self.revert_move(
                &self.base_ref,
                &moved.old,
                &moved.new,
                synced_holder,
                &mut problems,
            );
            refs.push(RefObservation {
                name: self.base_ref.clone(),
                old: moved.old.clone(),
                new: moved.new.clone(),
                observed: None,
            });
            if let (Some(dir), Some(before)) = (moved.holder, moved.holder_before) {
                worktrees.push((
                    WorktreeObservation {
                        dir,
                        ref_name: self.base_ref.clone(),
                        before,
                        now: None,
                        new: moved.new,
                        owned,
                    },
                    self.base_ref.clone(),
                    moved.synced,
                ));
            }
        }
        if let Some(moved) = self.feature_move.take() {
            let synced_top = moved.synced.then_some(self.top.as_path());
            let owned = self.revert_move(
                &self.head_ref,
                &moved.old,
                &moved.new,
                synced_top,
                &mut problems,
            );
            refs.push(RefObservation {
                name: self.head_ref.clone(),
                old: moved.old.clone(),
                new: moved.new.clone(),
                observed: None,
            });
            if let Some(before) = self.baseline.as_ref().map(|b| b.top.clone()) {
                worktrees.push((
                    WorktreeObservation {
                        dir: self.top.clone(),
                        ref_name: self.head_ref.clone(),
                        before,
                        now: None,
                        new: moved.new,
                        owned,
                    },
                    self.head_ref.clone(),
                    moved.synced,
                ));
            }
        }

        // Verification: re-read everything; a failed read is a failed rollback.
        for r in &mut refs {
            r.observed = self.observe_ref(&r.name);
            match r.observed.as_deref() {
                Some(value) if value == r.old => {}
                Some(value) if value == r.new => {
                    problems.push(format!(
                        "`{}` is still at the finish commit {}",
                        r.name, r.new
                    ));
                }
                Some(_) => {}
                None => problems.push(format!("`{}` could not be read after the rollback", r.name)),
            }
        }
        for (w, ref_name, synced) in &mut worktrees {
            w.now = self.snapshot(&w.dir).ok();
            let preserved = refs.iter().any(|r| {
                r.name == *ref_name
                    && r.observed
                        .as_deref()
                        .is_some_and(|v| v != r.old && v != r.new)
            });
            match &w.now {
                None => problems.push(format!("{} could not be inspected", w.dir.display())),
                Some(_) if preserved && !*synced => {}
                Some(now) => {
                    let diffs = snapshot_differences(&w.before, now);
                    if !diffs.is_empty() {
                        problems.push(format!(
                            "{} is not as before finish ({})",
                            w.dir.display(),
                            diffs.join("; ")
                        ));
                    }
                }
            }
        }
        let commit_referenced = refs
            .iter()
            .any(|r| r.observed.as_deref() == Some(r.new.as_str()));
        let observations: Vec<WorktreeObservation> =
            worktrees.into_iter().map(|(w, _, _)| w).collect();
        let (commands, notes) = repair_plan(&refs, &observations);
        if problems.is_empty() {
            return RollbackState::Verified { notes };
        }
        let observed = refs
            .iter()
            .map(|r| {
                format!(
                    "{} at {}",
                    r.name,
                    r.observed.as_deref().unwrap_or("(unreadable)")
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        RollbackState::Failed {
            problems,
            commands,
            notes,
            observed,
            commit_referenced,
        }
    }

    /// `None` when the feature branch is still the direct ref finish moved to `new` and this
    /// worktree's HEAD still names it; otherwise why a repair command would not be safe.
    fn ownership_problem(&self, new: &str) -> Option<String> {
        match self.read_ref(&self.head_ref) {
            Ok(Some((oid, symref))) if symref.is_empty() && oid == new => {}
            Ok(Some((_, symref))) if !symref.is_empty() => {
                return Some(format!(
                    "{} is now a symbolic ref to {symref}; it was left alone",
                    self.head_ref
                ));
            }
            Ok(Some((oid, _))) => {
                return Some(format!(
                    "{} is now at {oid}, not at the finish commit; it was left alone",
                    self.head_ref
                ));
            }
            Ok(None) => return Some(format!("{} no longer exists", self.head_ref)),
            Err(failure) => return Some(failure.message),
        }
        let git_dir = self
            .baseline
            .as_ref()
            .map(|b| b.top.git_dir.to_string_lossy().into_owned())
            .unwrap_or_default();
        match self.first_head_target(&self.top, &git_dir) {
            Ok(head) if head == self.head_ref => None,
            Ok(head) => Some(format!(
                "HEAD of {} is now `{head}`; finish no longer owns that worktree and left it alone",
                self.top.display()
            )),
            Err(failure) => Some(failure.message),
        }
    }

    fn hint_context(&self) -> HintContext {
        HintContext {
            work_item: self.work_item.clone(),
            trailer: self.config.trailer.clone(),
            head_ref: self.head_ref.clone(),
            base_ref: self.base_ref.clone(),
            items_dir: self.items_dir.clone(),
            remote: self.remote.clone(),
            base_worktree: self.base_worktree.clone(),
            review_status: self.review_status,
            remote_tip: self.remote_tip.clone(),
            commit: self.commit.clone().unwrap_or_default(),
            ..HintContext::default()
        }
    }

    fn fail(mut self, step: FinishStep, failure: Failure) -> FinishReport {
        let mut reason = failure.reason;
        let mut message = failure.message;
        let mut ctx = self.hint_context();
        let rollback = if self.keep_commit {
            // The push may have succeeded: the local commit is deliberately kept. A command
            // that undoes it is offered only when the push is not known to have published it
            // and the feature ref and this worktree's HEAD are verifiably still finish's.
            ctx.published = self.published;
            ctx.manual_commands = Vec::new();
            if let Some(moved) = &self.feature_move {
                match self.ownership_problem(&moved.new) {
                    None if !self.published => {
                        ctx.manual_commands =
                            manual_revert(&self.head_ref, &moved.old, &moved.new, &self.top);
                    }
                    None => {}
                    Some(why) => ctx.notes.push(why),
                }
            }
            RollbackState::NotNeeded
        } else {
            self.rollback()
        };
        let mut status = StepStatus::Failed;
        match rollback {
            RollbackState::NotNeeded => {
                if !self.keep_commit {
                    self.commit = None;
                }
            }
            RollbackState::Verified { notes } => {
                status = StepStatus::RolledBack;
                ctx.rolled_back = notes.is_empty();
                ctx.notes = notes;
                self.commit = None;
            }
            RollbackState::Failed {
                problems,
                commands,
                notes,
                observed,
                commit_referenced,
            } => {
                if !commit_referenced {
                    self.commit = None;
                }
                reason = FailureReason::RollbackFailed;
                message = format!("{message}; ROLLBACK FAILED: {}", problems.join("; "));
                ctx.manual_commands = commands;
                ctx.notes = notes;
                ctx.observed = observed;
            }
        }
        self.steps.push(StepReport {
            step,
            status,
            detail: Some(message.clone()),
        });
        let mut next = step.next();
        while let Some(pending) = next {
            self.steps.push(StepReport {
                step: pending,
                status: StepStatus::NotRun,
                detail: None,
            });
            next = pending.next();
        }
        let hint = recovery_hint(reason, &ctx);
        self.report(false, Some((step, reason)), message, Some(hint))
    }

    fn succeed(self) -> FinishReport {
        let message = if self.dry_run {
            format!(
                "dry run: `{}` can be finished ({} mode); no ref, index or file was changed",
                self.work_item,
                mode_name(&self.config.finish_mode)
            )
        } else {
            let commit = self.commit.clone().unwrap_or_default();
            match self.config.finish_mode {
                FinishMode::Merge => format!(
                    "finished `{}`: commit {commit} integrated into `{}`",
                    self.work_item,
                    short_ref(&self.base_ref)
                ),
                FinishMode::Pr => format!(
                    "finished `{}`: commit {commit} pushed on `{}`; open the pull request against `{}`",
                    self.work_item,
                    short_ref(&self.head_ref),
                    short_ref(&self.base_ref)
                ),
            }
        };
        self.report(true, None, message, None)
    }

    fn report(
        self,
        success: bool,
        failed: Option<(FinishStep, FailureReason)>,
        message: String,
        recovery_hint: Option<String>,
    ) -> FinishReport {
        FinishReport {
            work_item: self.work_item,
            mode: self.config.finish_mode,
            dry_run: self.dry_run,
            success,
            steps: self.steps,
            failed_step: failed.map(|(step, _)| step),
            reason: failed.map(|(_, reason)| reason),
            review_status: self.review_status,
            message,
            recovery_hint,
            gate: self.gate,
            commit: if self.dry_run { None } else { self.commit },
            integration: self.integration,
        }
    }
}

/// `git status` arguments shared by every status read: no optional locks, ignored files not
/// listed, submodule changes never hidden.
const STATUS_ARGS: [&str; 6] = [
    "--no-optional-locks",
    "status",
    "--porcelain=v2",
    "-z",
    "--ignore-submodules=none",
    "--untracked-files=all",
];

/// Why a worktree that holds the base branch is not supported as the target of the base
/// update: its HEAD is not spelled exactly like the base (a letter-case alias or a symbolic
/// HEAD), its index hides modifications behind assume-unchanged or skip-worktree flags, or it
/// uses sparse checkout. `None` when it is a plain checkout of the base.
fn holder_problem(
    holder: &Path,
    snapshot: &Snapshot,
    base_ref: &str,
    sparse: bool,
) -> Option<String> {
    if snapshot.head_ref != base_ref {
        return Some(format!(
            "HEAD of {} is `{}`, not exactly `{base_ref}` (a letter-case alias or a symbolic HEAD)",
            holder.display(),
            snapshot.head_ref
        ));
    }
    let flagged = index_flagged_paths(&snapshot.index);
    if !flagged.is_empty() {
        return Some(format!(
            "the index of {} has entries with the assume-unchanged or skip-worktree flag: {}",
            holder.display(),
            capped(&flagged, 3)
        ));
    }
    sparse.then(|| format!("sparse checkout is enabled in {}", holder.display()))
}

/// After a push that the remote took: the feature branch must still be the direct ref finish
/// moved, and no other local branch may have changed while the push was running (a push to a
/// URL writes no local ref).
fn post_push_problem(
    before: Option<&RefTable>,
    after: &RefTable,
    head_ref: &str,
    commit: &str,
) -> Option<String> {
    if after.is_symbolic(head_ref) || after.oid(head_ref) != Some(commit) {
        return Some(format!(
            "the push succeeded but {head_ref} no longer matches the finish commit {commit}: it is {}",
            describe_ref(after, head_ref)
        ));
    }
    let before = before?;
    let mut others_before = before.clone();
    let mut others_now = after.clone();
    others_before.entries.remove(head_ref);
    others_now.entries.remove(head_ref);
    let changed = RefTable::diff(&others_before, &others_now);
    (!changed.is_empty()).then(|| {
        format!(
            "the push succeeded but local branches changed during it: {}",
            capped(&changed, 5)
        )
    })
}

/// The first of `expected` (ref, object id) that is not a direct ref holding that object id.
/// A symbolic ref that happens to resolve to the right object is still not the ref finish wrote.
fn unexpected_ref(heads: &RefTable, expected: &[(&str, &str)]) -> Option<String> {
    expected.iter().find_map(|(name, oid)| {
        (heads.is_symbolic(name) || heads.oid(name) != Some(*oid)).then(|| {
            format!(
                "{name} changed after finish moved it: expected {oid}, now {}",
                describe_ref(heads, name)
            )
        })
    })
}

/// What `.git/HEAD` says.
#[derive(Debug, PartialEq, Eq)]
enum HeadFile {
    /// `ref: <target>`: the first (and only the first) target.
    Symbolic(String),
    /// A bare object id.
    Detached,
    /// Missing, unreadable or a layout this parser does not know (reftable placeholder).
    Unknown,
}

fn parse_head_file(text: Option<&str>) -> HeadFile {
    let Some(text) = text else {
        return HeadFile::Unknown;
    };
    let text = text.trim_end();
    if let Some(target) = text.strip_prefix("ref: ") {
        if target.starts_with("refs/") && !target.ends_with(".invalid") {
            HeadFile::Symbolic(target.to_string())
        } else {
            HeadFile::Unknown
        }
    } else if text.len() >= 40 && text.chars().all(|c| c.is_ascii_hexdigit()) {
        HeadFile::Detached
    } else {
        HeadFile::Unknown
    }
}

/// `refs/heads/<base_branch>`, or why the configured name cannot be a local branch spelling
/// (a full ref, an option, a revision expression character).
fn base_ref_of(base_branch: &str) -> std::result::Result<String, Failure> {
    let base_ref = format!("{HEADS}{base_branch}");
    if base_branch.starts_with("refs/") {
        return Err(Failure::new(
            FailureReason::BaseNotLocalBranch,
            format!("`base_branch` `{base_branch}` is a full ref; use a local branch name"),
        ));
    }
    validate_base(&base_ref)
        .map_err(|e| Failure::new(FailureReason::BaseNotLocalBranch, e.to_string()))?;
    Ok(base_ref)
}

/// The object id of `base_ref` from an exact, case-sensitive enumeration of the local branches:
/// tags, revision expressions and a case-insensitive filesystem cannot make another ref pass.
fn pinned_base_oid(refs: &RefTable, base_ref: &str) -> std::result::Result<String, Failure> {
    refs.oid(base_ref).map(str::to_string).ok_or_else(|| {
        Failure::new(
            FailureReason::BaseNotLocalBranch,
            format!(
                "`{base_ref}` is not one of the local branches (`git for-each-ref refs/heads/`): `base_branch` must name one exactly"
            ),
        )
    })
}

/// The refusal for a Git older than 2.39: an unsupported environment, not a Git failure.
fn git_version_failure(text: &str) -> Option<Failure> {
    parse_git_version(text)
        .filter(|version| *version < (2, 39))
        .map(|_| {
            Failure::new(
                FailureReason::UnsupportedRepository,
                format!("finish needs Git 2.39 or newer, found {text}"),
            )
        })
}

/// `(major, minor)` of `git --version` output (`git version 2.54.0 (Apple Git-157)`).
fn parse_git_version(text: &str) -> Option<(u32, u32)> {
    let version = text.trim().strip_prefix("git version ")?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// What `refname` looks like in `heads`, for messages.
fn describe_ref(heads: &RefTable, refname: &str) -> String {
    match heads.entries.get(refname) {
        None => "(missing)".to_string(),
        Some((_, symref)) if !symref.is_empty() => format!("a symbolic ref to {symref}"),
        Some((oid, _)) => oid.clone(),
    }
}

/// `Some(why)` when the tree the review fingerprinted is not the tree that will be committed.
fn candidate_mismatch(reviewed_tree: &str, head_tree: &str) -> Option<String> {
    (reviewed_tree != head_tree).then(|| {
        format!(
            "the reviewed tree {reviewed_tree} is not the tree of HEAD ({head_tree}): the working tree changed after the gate"
        )
    })
}

/// The exact, shell-quoted commands that revert a *kept* feature commit by hand: the ref by
/// compare-and-swap, then the worktree with the same guarded two-tree update finish uses.
fn manual_revert(refname: &str, old: &str, new: &str, worktree: &Path) -> Vec<String> {
    vec![
        format!(
            "git update-ref --no-deref {} {} {}",
            shell_quote(refname),
            shell_quote(old),
            shell_quote(new)
        ),
        format!(
            "git -C {} read-tree -m -u {} {}",
            shell_quote(&worktree.to_string_lossy()),
            shell_quote(new),
            shell_quote(old)
        ),
    ]
}

fn mode_name(mode: &FinishMode) -> &'static str {
    match mode {
        FinishMode::Merge => "merge",
        FinishMode::Pr => "pr",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A case-sensitive filesystem, as a stat answer.
    fn exact_only(path: &Path) -> std::io::Result<()> {
        folding(path, |entry, name| entry == name)
    }

    /// A filesystem that ignores ASCII letter case, as a stat answer.
    fn ascii_fold(path: &Path) -> std::io::Result<()> {
        folding(path, |entry, name| entry.eq_ignore_ascii_case(name))
    }

    /// `path` exists when some entry of its parent is `same` as its name (what a case-folding or
    /// normalizing filesystem does); `NotFound` otherwise.
    fn folding(path: &Path, same: impl Fn(&str, &str) -> bool) -> std::io::Result<()> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let parent = path.parent();
        if let (Some(name), Some(parent)) = (name, parent) {
            for entry in std::fs::read_dir(parent)?.flatten() {
                if same(&entry.file_name().to_string_lossy(), &name) {
                    return Ok(());
                }
            }
        }
        Err(std::io::ErrorKind::NotFound.into())
    }

    #[test]
    fn steps_run_in_the_documented_order_and_only_two_are_read_only() {
        let mut order = Vec::new();
        let mut cursor = Some(FinishStep::PreFlight);
        while let Some(step) = cursor {
            order.push(step);
            cursor = step.next();
        }
        assert_eq!(order, FinishStep::ALL.to_vec());
        assert_eq!(
            order.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            ["pre_flight", "gate", "review_check", "commit", "integrate"]
        );
        let read_only: Vec<_> = order.iter().filter(|s| s.runs_in_dry_run()).collect();
        assert_eq!(
            read_only,
            [&FinishStep::PreFlight, &FinishStep::ReviewCheck]
        );
    }

    #[test]
    fn step_names_match_their_serialized_form() {
        for step in FinishStep::ALL {
            assert_eq!(
                serde_json::to_string(&step).ok(),
                Some(format!("\"{}\"", step.as_str()))
            );
        }
        for status in [
            StepStatus::Done,
            StepStatus::Planned,
            StepStatus::Failed,
            StepStatus::RolledBack,
            StepStatus::NotRun,
        ] {
            assert_eq!(
                serde_json::to_string(&status).ok(),
                Some(format!("\"{}\"", status.as_str()))
            );
        }
    }

    #[test]
    fn accepts_conventional_headers() {
        for ok in [
            "feat(core): add atomic finish",
            "fix: handle empty input",
            "feat(core)!: drop the old flag",
            "chore(ci/deps): bump actions",
            "docs(backlog): add item\n\nBody paragraph.\n\nMore.",
            "feat(core): subject with: colon",
        ] {
            assert_eq!(validate_commit_message(ok), Ok(()), "{ok:?}");
        }
    }

    #[test]
    fn rejects_malformed_headers_with_a_specific_reason() {
        let cases = [
            ("", "empty"),
            ("   ", "empty"),
            ("add x", "invalid commit header"),
            ("feat(core) add", "invalid commit header"),
            ("feat(core):x", "invalid commit header"),
            ("feat(core): ", "no subject"),
            ("feat(core):  padded", "no subject"),
            ("feat(): x", "invalid commit scope"),
            ("feat(a b): x", "invalid commit scope"),
            ("feat(a:b): x", "invalid commit scope"),
            ("feat(core: x", "invalid commit header"),
            ("Feat(core): x", "invalid commit type"),
            ("(core): x", "invalid commit type"),
            ("feat2(core): x", "invalid commit type"),
            ("feat(core): x\nbody without blank line", "blank line"),
            ("feat(core): bell\u{7}", "control characters"),
        ];
        for (message, expected) in cases {
            match validate_commit_message(message) {
                Err(problem) => assert!(
                    problem.contains(expected),
                    "{message:?}: `{problem}` should mention `{expected}`"
                ),
                Ok(()) => panic!("{message:?} must be rejected"),
            }
        }
    }

    #[test]
    fn trailer_injection_is_found_case_insensitively_on_any_line() {
        let key = "Work-Item";
        assert_eq!(
            find_trailer_injection("feat: x\n\nbody\nWork-Item: B", key),
            Some(4)
        );
        assert_eq!(
            find_trailer_injection("feat: x\n\nwork-item : B", key),
            Some(3)
        );
        assert_eq!(
            find_trailer_injection("feat: x\n\nWORK-ITEM:B", key),
            Some(3)
        );
        assert_eq!(
            find_trailer_injection("Work-Item: first line", key),
            Some(1)
        );
        // A leading-whitespace lookalike is refused too.
        assert_eq!(
            find_trailer_injection("feat: x\n\n Work-Item: B", key),
            Some(3)
        );
        assert_eq!(
            find_trailer_injection("feat: x\n\n\t  work-item:B", key),
            Some(3)
        );
    }

    #[test]
    fn text_that_merely_mentions_the_trailer_is_not_an_injection() {
        let key = "Work-Item";
        for ok in [
            "feat(core): add Work-Item support",
            "feat: x\n\nThe Work-Item: trailer is added later",
            "feat: x\n\nWork-Items: other key",
            "feat: x\n\nSigned-off-by: Someone <a@b.c>",
        ] {
            assert_eq!(find_trailer_injection(ok, key), None, "{ok:?}");
        }
    }

    #[test]
    fn the_commit_message_ends_with_exactly_one_kalibr_trailer_paragraph() {
        assert_eq!(
            build_commit_message("feat(core): x\n\nBody.\n\n", "Work-Item", "A-1"),
            "feat(core): x\n\nBody.\n\nWork-Item: A-1\n"
        );
        assert_eq!(
            build_commit_message("feat(core): x", "Ship-It", "A-1"),
            "feat(core): x\n\nShip-It: A-1\n"
        );
    }

    #[test]
    fn credentials_in_a_url_never_survive_redaction() {
        assert_eq!(
            redact_url("https://user:s3cret@host.example/org/repo.git"),
            "https://***@host.example/org/repo.git"
        );
        assert_eq!(
            redact_url("https://token@host.example"),
            "https://***@host.example"
        );
        for plain in [
            "https://host.example/repo.git",
            "git@host.example:org/repo.git",
            "/srv/git/repo.git",
            "https://host.example/a@b",
        ] {
            assert_eq!(redact_url(plain), plain);
        }
    }

    fn status(raw: &str) -> StatusSummary {
        classify_status(raw)
    }

    #[test]
    fn clean_status_is_not_dirty() {
        assert!(!status("").is_dirty());
    }

    #[test]
    fn every_porcelain_v2_state_is_a_violation_in_exactly_one_bucket() {
        let s = status(
            "? new.txt\x001 .M N... 100644 100644 100644 a b edit.rs\x001 MM N... 100644 100644 100644 a b both.rs\x001 A. N... 000000 100644 100644 a b docs/work-items/A.md\x001 M. N... 100644 100644 100644 a b src/staged.rs\0u UU N... 100644 100644 100644 100644 a b c conflict.rs\0",
        );
        assert_eq!(s.untracked, ["new.txt"]);
        assert_eq!(s.unstaged, ["edit.rs", "both.rs"]);
        assert_eq!(s.staged, ["docs/work-items/A.md", "src/staged.rs"]);
        assert_eq!(s.unmerged, ["conflict.rs"]);
        assert!(s.is_dirty());
    }

    #[test]
    fn a_rename_entry_consumes_its_origin_field_and_submodule_changes_count() {
        let s = status(
            "2 R. N... 100644 100644 100644 a b R100 b.md\0a.md\0? c.txt\x001 .M S.M. 160000 160000 160000 a b sub\0",
        );
        assert_eq!(s.staged, ["b.md"]);
        assert_eq!(s.untracked, ["c.txt"]);
        assert_eq!(s.unstaged, ["sub"]);
    }

    #[test]
    fn describe_names_every_violation_and_caps_the_path_list() {
        let raw: String =
            (0..7).map(|i| format!("? f{i}\0")).collect::<String>() + "1 .M N... 1 1 1 a b a.rs\0";
        let text = status(&raw).describe();
        assert!(text.contains("unstaged changes: a.rs"), "{text}");
        assert!(
            text.contains("untracked files: f0, f1, f2, f3, f4 (+2 more)"),
            "{text}"
        );
    }

    #[test]
    fn parses_worktree_records_with_branch_detached_and_prunable_entries() {
        let raw = b"worktree /r/main\0HEAD aaa\0branch refs/heads/main\0\0\
worktree /r/wt\0HEAD bbb\0detached\0\0\
worktree /r/gone\0HEAD ccc\0branch refs/heads/old\0prunable gitdir file points to non-existent location\0\0";
        assert_eq!(
            parse_worktrees(raw),
            [
                WorktreeEntry {
                    path: PathBuf::from("/r/main"),
                    branch: Some("refs/heads/main".to_string()),
                    head: Some("aaa".to_string()),
                    prunable: false
                },
                WorktreeEntry {
                    path: PathBuf::from("/r/wt"),
                    branch: None,
                    head: Some("bbb".to_string()),
                    prunable: false
                },
                WorktreeEntry {
                    path: PathBuf::from("/r/gone"),
                    branch: Some("refs/heads/old".to_string()),
                    head: Some("ccc".to_string()),
                    prunable: true
                },
            ]
        );
    }

    #[test]
    fn worktree_parser_tolerates_a_missing_final_terminator_and_empty_input() {
        assert!(parse_worktrees(b"").is_empty());
        let entries = parse_worktrees(b"worktree /r\0branch refs/heads/x\0");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].branch.as_deref(), Some("refs/heads/x"));
    }

    #[test]
    fn operation_markers_are_selected_in_a_fixed_order() {
        assert_eq!(markers_where(|_| false), Vec::<String>::new());
        assert_eq!(
            markers_where(|m| matches!(m, "BISECT_LOG" | "rebase-apply")),
            ["rebase-apply", "BISECT_LOG"]
        );
        assert_eq!(markers_where(|_| true).len(), OPERATION_MARKERS.len());
        assert!(rebase_targets(
            &["refs/heads/main\n".to_string()],
            "refs/heads/main"
        ));
        assert!(!rebase_targets(
            &["refs/heads/other\n".to_string()],
            "refs/heads/main"
        ));
        assert!(!rebase_targets(&[], "refs/heads/main"));
    }

    fn err_of<T: std::fmt::Debug, E>(result: std::result::Result<T, E>) -> E {
        match result {
            Err(err) => err,
            Ok(value) => panic!("expected an error, got {value:?}"),
        }
    }

    fn refs(lines: &[(&str, &str, &str)]) -> RefTable {
        RefTable::parse(
            &lines
                .iter()
                .map(|(n, o, s)| format!("{n}\0{o}\0{s}\n"))
                .collect::<String>(),
        )
    }

    fn config(raw: &[(&str, &str, &str)]) -> Vec<ConfigEntry> {
        raw.iter()
            .map(|(scope, key, value)| ConfigEntry {
                scope: (*scope).to_string(),
                key: (*key).to_string(),
                value: Some((*value).to_string()),
            })
            .collect()
    }

    fn facts<'a>(
        refs: &'a RefTable,
        index: &'a str,
        config: &'a [ConfigEntry],
        holders: usize,
    ) -> RepoFacts<'a> {
        RepoFacts {
            refs,
            head_ref: "refs/heads/feature",
            base_ref: "refs/heads/main",
            index,
            config,
            base_holders: holders,
            feature_elsewhere: 0,
            graft_file: None,
            aliased_worktree: None,
        }
    }

    const PLAIN_REFS: [(&str, &str, &str); 2] = [
        ("refs/heads/feature", "a", ""),
        ("refs/heads/main", "b", ""),
    ];

    #[test]
    fn a_plain_repository_is_supported() {
        let table = refs(&PLAIN_REFS);
        let index = "H 100644 abc 0\tdocs/x.md\0";
        assert_eq!(unsupported_feature(&facts(&table, index, &[], 1)), None);
    }

    #[test]
    fn every_unsupported_feature_is_named_precisely() {
        let plain = refs(&PLAIN_REFS);
        let index = "H 100644 abc 0\tf\0";
        let message = |table: &RefTable, index: &str, config: &[ConfigEntry], holders| {
            unsupported_feature(&facts(table, index, config, holders)).unwrap_or_default()
        };

        let mut with_replace = PLAIN_REFS.to_vec();
        with_replace.push(("refs/replace/abc", "c", ""));
        assert!(message(&refs(&with_replace), index, &[], 1).contains("refs/replace/abc"),);

        let symbolic_head = refs(&[
            ("refs/heads/feature", "a", "refs/heads/other"),
            ("refs/heads/main", "b", ""),
        ]);
        assert!(message(&symbolic_head, index, &[], 1).contains("current branch"));
        let symbolic_base = refs(&[
            ("refs/heads/feature", "a", ""),
            ("refs/heads/main", "b", "refs/heads/other"),
        ]);
        assert!(message(&symbolic_base, index, &[], 1).contains("base"));

        let flagged = "h 100644 abc 0\ta.rs\0S 100644 abc 0\tb.rs\0H 100644 abc 0\tc.rs\0";
        let text = message(&plain, flagged, &[], 1);
        assert!(text.contains("a.rs (assume-unchanged)"), "{text}");
        assert!(text.contains("b.rs (skip-worktree)"), "{text}");
        assert!(!text.contains("c.rs"), "{text}");

        let sparse = config(&[("local", "core.sparsecheckout", "true")]);
        assert!(message(&plain, index, &sparse, 1).contains("sparse checkout"));
        let sparse_off = config(&[("local", "core.sparsecheckout", "false")]);
        assert_eq!(
            unsupported_feature(&facts(&plain, index, &sparse_off, 1)),
            None
        );

        assert!(message(&plain, index, &[], 2).contains("2 worktrees"));

        let elsewhere = RepoFacts {
            feature_elsewhere: 1,
            ..facts(&plain, index, &[], 1)
        };
        let text = unsupported_feature(&elsewhere).unwrap_or_default();
        assert!(
            text.contains("also checked out in 1 other worktree"),
            "{text}"
        );
        let grafted = RepoFacts {
            graft_file: Some("/r/.git/info/grafts"),
            ..facts(&plain, index, &[], 1)
        };
        let text = unsupported_feature(&grafted).unwrap_or_default();
        assert!(
            text.contains("graft file `/r/.git/info/grafts` is active"),
            "{text}"
        );
    }

    #[test]
    fn head_files_and_git_versions_are_read_exactly() {
        let head = |text: &str| parse_head_file(Some(text));
        assert_eq!(
            head("ref: refs/heads/feature\n"),
            HeadFile::Symbolic("refs/heads/feature".to_string())
        );
        // Only the first target: an alias is not resolved.
        assert_eq!(
            head("ref: refs/heads/alias"),
            HeadFile::Symbolic("refs/heads/alias".to_string())
        );
        assert_eq!(head(&format!("{}\n", "a".repeat(40))), HeadFile::Detached);
        assert_eq!(head(&format!("{}\n", "b".repeat(64))), HeadFile::Detached);
        for unknown in [
            "ref: refs/heads/.invalid\n",
            "ref: nowhere\n",
            "garbage",
            "",
        ] {
            assert_eq!(head(unknown), HeadFile::Unknown, "{unknown}");
        }
        assert_eq!(parse_head_file(None), HeadFile::Unknown);

        assert_eq!(
            parse_git_version("git version 2.54.0 (Apple Git-157)\n"),
            Some((2, 54))
        );
        assert_eq!(parse_git_version("git version 2.39.5\n"), Some((2, 39)));
        assert_eq!(parse_git_version("git version 2.7"), Some((2, 7)));
        assert!((2, 38) < (2, 39) && parse_git_version("git version 2.38.1") < Some((2, 39)));
        assert_eq!(parse_git_version("something else"), None);
    }

    #[test]
    fn a_base_holder_must_be_a_plain_exact_checkout() {
        let holder = Path::new("/w");
        let with = |head_ref: &str, index: &str| Snapshot {
            head_ref: head_ref.to_string(),
            index: index.to_string(),
            ..snapshot()
        };
        let plain = "H 100644 a 0\tf\0";
        let check =
            |snap: &Snapshot, sparse| holder_problem(holder, snap, "refs/heads/main", sparse);
        assert_eq!(check(&with("refs/heads/main", plain), false), None);
        let alias = check(&with("refs/heads/Main", plain), false).unwrap_or_default();
        assert!(
            alias.contains("`refs/heads/Main`, not exactly `refs/heads/main`"),
            "{alias}"
        );
        let hidden =
            check(&with("refs/heads/main", "h 100644 a 0\tf\0"), false).unwrap_or_default();
        assert!(hidden.contains("f (assume-unchanged)"), "{hidden}");
        assert!(check(&with("refs/heads/main", "S 100644 a 0\tf\0"), false).is_some());
        let sparse = check(&with("refs/heads/main", plain), true).unwrap_or_default();
        assert!(sparse.contains("sparse checkout"), "{sparse}");
    }

    #[test]
    fn after_a_push_the_feature_ref_and_every_other_branch_must_be_unchanged() {
        let heads = |feature: (&str, &str), main: &str| {
            refs(&[
                ("refs/heads/feature", feature.0, feature.1),
                ("refs/heads/main", main, ""),
            ])
        };
        let before = heads(("old", ""), "m0");
        let problem =
            |after: &RefTable| post_push_problem(Some(&before), after, "refs/heads/feature", "new");
        assert_eq!(problem(&heads(("new", ""), "m0")), None);
        // Another writer moved the feature branch, or turned it into a symbolic ref.
        let moved = problem(&heads(("other", ""), "m0")).unwrap_or_default();
        assert!(
            moved.contains("no longer matches the finish commit new: it is other"),
            "{moved}"
        );
        let symref = problem(&heads(("new", "refs/heads/x"), "m0")).unwrap_or_default();
        assert!(
            symref.contains("a symbolic ref to refs/heads/x"),
            "{symref}"
        );
        // The push wrote a local branch.
        let others = problem(&heads(("new", ""), "m1")).unwrap_or_default();
        assert!(
            others.contains("local branches changed during it: ~refs/heads/main"),
            "{others}"
        );
        // Without a pre-push table only the feature ref can be judged.
        assert_eq!(
            post_push_problem(None, &heads(("new", ""), "m1"), "refs/heads/feature", "new"),
            None
        );
    }

    #[test]
    fn a_moved_ref_is_unexpected_even_when_a_symbolic_ref_resolves_to_the_right_object() {
        let heads = refs(&[
            ("refs/heads/a", "n1", ""),
            ("refs/heads/b", "n2", "refs/heads/a"),
            ("refs/heads/c", "other", ""),
        ]);
        assert_eq!(unexpected_ref(&heads, &[("refs/heads/a", "n1")]), None);
        let symbolic = unexpected_ref(&heads, &[("refs/heads/b", "n2")]).unwrap_or_default();
        assert!(
            symbolic.contains("a symbolic ref to refs/heads/a"),
            "{symbolic}"
        );
        let moved = unexpected_ref(&heads, &[("refs/heads/a", "n1"), ("refs/heads/c", "n3")])
            .unwrap_or_default();
        assert!(
            moved.contains("refs/heads/c changed") && moved.contains("other"),
            "{moved}"
        );
    }

    #[test]
    fn worktree_holders_are_matched_by_the_exact_branch_name() {
        let entry = |branch: Option<&str>, prunable: bool| WorktreeEntry {
            path: PathBuf::from("/w"),
            branch: branch.map(str::to_string),
            head: Some("a".to_string()),
            prunable,
        };
        let all = [
            entry(Some("refs/heads/main"), false),
            entry(Some("refs/heads/Main"), false),
            entry(Some("refs/heads/main"), true),
            entry(None, false),
        ];
        assert_eq!(holders_of(&all, "refs/heads/main").len(), 1);
        assert!(holders_of(&all, "refs/heads/other").is_empty());
    }

    #[test]
    fn a_worktree_on_a_branch_only_the_filesystem_resolves_is_refused() {
        let heads = refs(&[
            ("refs/heads/stable", "a", ""),
            ("refs/heads/feature", "b", ""),
        ]);
        let zero = "0".repeat(40);
        let wt = |branch: Option<&str>, head: Option<&str>, prunable: bool| WorktreeEntry {
            path: PathBuf::from("/w/second"),
            branch: branch.map(str::to_string),
            head: head.map(str::to_string),
            prunable,
        };
        // `refs/heads/\u{17f}table` resolves (to `stable`, through a folding disk): refused.
        let aliased = [wt(Some("refs/heads/\u{17f}table"), Some("a"), false)];
        let why = aliased_head(&aliased, &heads).unwrap_or_default();
        assert!(
            why.contains("/w/second") && why.contains("\u{17f}table"),
            "{why}"
        );
        // The same for a letter-case spelling and a final-sigma spelling of another branch.
        assert!(aliased_head(&[wt(Some("refs/heads/Stable"), Some("a"), false)], &heads).is_some());
        assert!(
            aliased_head(&[wt(Some("refs/heads/\u{3c2}"), Some("a"), false)], &heads).is_some()
        );
        // Exact spellings, a detached HEAD, a genuinely unborn branch and a prunable entry are not.
        for fine in [
            wt(Some("refs/heads/stable"), Some("a"), false),
            wt(None, Some("a"), false),
            wt(Some("refs/heads/new"), Some(&zero), false),
            wt(Some("refs/heads/new"), None, false),
            wt(Some("refs/heads/\u{17f}table"), Some("a"), true),
        ] {
            assert_eq!(
                aliased_head(std::slice::from_ref(&fine), &heads),
                None,
                "{fine:?}"
            );
        }
        // It is a repository feature: `unsupported_feature` names it.
        let mut f = facts(&heads, "H 100644 a 0\tf\0", &[], 1);
        f.aliased_worktree = Some(why.clone());
        assert_eq!(unsupported_feature(&f), Some(why));
    }

    #[test]
    fn only_a_graft_file_with_an_effective_line_is_active() {
        let fs = Scratch::new();
        let write = |name: &str, text: &str| {
            assert!(std::fs::write(fs.0.join(name), text).is_ok());
            fs.0.join(name)
        };
        assert!(active_graft_file(&fs.0.join("missing")).is_none());
        assert!(active_graft_file(&write("empty", "")).is_none());
        assert!(active_graft_file(&write("comments", "# note\n\n  \n")).is_none());
        assert!(active_graft_file(&write("live", "# note\nabc def\n")).is_some());
        // Unreadable (a directory) fails closed.
        assert!(std::fs::create_dir(fs.0.join("dir")).is_ok());
        assert!(active_graft_file(&fs.0.join("dir")).is_some());
    }

    #[test]
    fn raw_listings_are_parsed_with_modes_and_gitlinks_by_mode() {
        let raw = ":100644 100644 a1 b1 M\0docs/x.md\0:160000 160000 a2 b2 M\0vendor/sub\0:000000 160000 0 b3 A\0new-sub\0:100644 000000 a4 0 D\0gone.md\0";
        let changes = parse_raw_changes(raw);
        assert_eq!(changes.len(), 4);
        assert_eq!(gitlink_paths(&changes), ["vendor/sub", "new-sub"]);
        assert!(gitlink_paths(&parse_raw_changes(":100644 100644 a b M\0x\0")).is_empty());
        assert!(parse_raw_changes("").is_empty());
        // Seen from the other tree: kinds swap, modes and ids swap, and `after` follows.
        let deleted = &changes[3];
        assert_eq!(deleted.after(), None);
        let restored = deleted.inverse();
        assert_eq!(restored.kind, 'A');
        assert_eq!(restored.after(), Some(("100644", "a4")));
        assert_eq!(restored.inverse(), *deleted);
        assert_eq!(changes[0].inverse().kind, 'M');
    }

    #[test]
    fn config_is_parsed_with_scopes_and_last_value_wins() {
        let raw = "global\0core.sparsecheckout\nfalse\0local\0core.sparsecheckout\nTrue\0local\0remote.o.fetch\n+refs/heads/*:refs/remotes/o/*\0local\0flag\0";
        let entries = parse_config(raw);
        assert_eq!(entries.len(), 4);
        assert_eq!(config_last(&entries, "core.sparsecheckout"), Some("True"));
        assert!(config_is_true(&entries, "core.sparsecheckout"));
        assert!(config_is_true(&entries, "flag"), "a bare key is true");
        assert!(!config_is_true(&entries, "missing"));
        assert_eq!(
            config_values(&entries, "remote.o.fetch"),
            ["+refs/heads/*:refs/remotes/o/*"]
        );
        let text = local_config_text(&entries);
        assert!(text.contains("core.sparsecheckout=True"), "{text}");
        assert!(
            !text.contains("=false"),
            "global scope is not part of the snapshot: {text}"
        );
    }

    #[test]
    fn the_remote_name_comes_from_the_branch_then_origin() {
        let entries = config(&[("local", "branch.a/b.remote", "up")]);
        assert_eq!(remote_name_for(&entries, "a/b"), "up");
        assert_eq!(remote_name_for(&entries, "other"), "origin");
    }

    #[test]
    fn a_remote_must_be_listed_pushable_and_not_mirror_local_branches() {
        let known = vec!["origin".to_string(), "team/up".to_string()];
        let entries = config(&[
            (
                "local",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ),
            ("local", "remote.mirror.fetch", "+refs/heads/*:refs/heads/*"),
        ]);
        assert_eq!(check_remote_name("origin", &known, &entries), Ok(()));
        // A name that contains `/` is validated against `git remote`, not by its shape.
        assert_eq!(check_remote_name("team/up", &known, &entries), Ok(()));
        for (name, expected) in [
            (".", "not a pushable remote"),
            ("-x", "not a pushable remote"),
            ("nope", "not configured"),
        ] {
            let err = err_of(check_remote_name(name, &known, &entries));
            assert!(err.contains(expected), "{name}: {err}");
        }
        let mirror = vec!["mirror".to_string()];
        let err = err_of(check_remote_name("mirror", &mirror, &entries));
        assert!(err.contains("fetches into refs/heads/"), "{err}");
        assert!(fetch_maps_into_heads("refs/heads/x:refs/heads/y"));
        assert!(!fetch_maps_into_heads("+refs/tags/*:refs/tags/*"));
        assert!(!fetch_maps_into_heads("refs/heads/main"));
    }

    #[test]
    fn exactly_one_usable_push_url_is_required() {
        assert_eq!(
            single_push_url(&["/srv/a.git".to_string()]),
            Ok("/srv/a.git".to_string())
        );
        assert!(err_of(single_push_url(&[])).contains("no push URL"));
        let two = ["/a".to_string(), "/b".to_string()];
        assert!(err_of(single_push_url(&two)).contains("2 push URLs"));
        let dash = err_of(single_push_url(&["--upload-pack=x".to_string()]));
        assert!(dash.contains("unusable"), "{dash}");
        assert!(single_push_url(&[String::new()]).is_err());
        // Credentials never reach the message.
        let secret = err_of(single_push_url(&["-https://u:p@h/x".to_string()]));
        assert!(!secret.contains("u:p"), "{secret}");
    }

    #[test]
    fn index_flags_and_differences_are_read_per_path() {
        let a = "H 100644 a 0\tx\0H 100644 b 0\ty\0";
        let b = "h 100644 a 0\tx\0H 100644 b 0\ty\0H 100644 c 0\tz\0";
        assert_eq!(index_diff_paths(a, a), Vec::<String>::new());
        assert_eq!(index_diff_paths(a, b), ["x", "z"]);
        assert_eq!(index_diff_paths(b, a), ["x", "z"]);
        assert_eq!(index_flagged_paths(b), ["x (assume-unchanged)"]);
    }

    #[test]
    fn ref_tables_diff_by_name_and_kind() {
        let before = refs(&[("refs/heads/a", "1", ""), ("refs/stash", "s", "")]);
        let after = refs(&[("refs/heads/a", "2", ""), ("refs/notes/commits", "n", "")]);
        assert_eq!(
            RefTable::diff(&before, &after),
            ["~refs/heads/a", "+refs/notes/commits", "-refs/stash"]
        );
        assert!(RefTable::diff(&before, &before).is_empty());
    }

    fn snapshot() -> Snapshot {
        Snapshot {
            git_dir: PathBuf::from("/r/.git"),
            common_dir: PathBuf::from("/r/.git"),
            head_ref: "refs/heads/feature".to_string(),
            head_oid: "aaa".to_string(),
            index: "H 100644 abc 0\tf\0".to_string(),
            status: String::new(),
        }
    }

    fn capture() -> Capture {
        Capture {
            top: snapshot(),
            refs: "refs/heads/feature\0aaa\0\n".to_string(),
            markers: Vec::new(),
            worktrees: "worktree /r\0\0".to_string(),
            config: "core.bare=false".to_string(),
        }
    }

    #[test]
    fn identical_captures_have_no_changes() {
        assert!(describe_changes(&capture(), &capture()).is_empty());
    }

    #[test]
    fn each_gate_side_effect_category_is_named() {
        let before = capture();
        let mut after = capture();
        after.top.head_ref = "refs/heads/other".to_string();
        after.top.head_oid = "bbb".to_string();
        after.top.index = "h 100644 abc 0\tf\0".to_string();
        after.top.status = "? junk\0".to_string();
        after.refs = "refs/heads/feature\0aaa\0\nrefs/stash\0s\0\n".to_string();
        after.markers = vec!["MERGE_HEAD".to_string()];
        after.worktrees = "worktree /r\0\0worktree /x\0\0".to_string();
        after.config = "core.bare=false\nuser.name=x".to_string();
        let changes = describe_changes(&before, &after);
        let joined = changes.join("\n");
        assert_eq!(changes.len(), 8, "{joined}");
        for expected in [
            "`refs/heads/feature` to `refs/heads/other`",
            "aaa to bbb",
            "refs changed: +refs/stash",
            "the index changed: f",
            "untracked files: junk",
            "operation markers changed (now: MERGE_HEAD)",
            "worktrees changed",
            "configuration changed (local/worktree scope): user.name",
        ] {
            assert!(joined.contains(expected), "{expected} not in\n{joined}");
        }
    }

    #[test]
    fn snapshot_differences_name_head_index_and_status() {
        assert!(snapshot_differences(&snapshot(), &snapshot()).is_empty());
        let mut now = snapshot();
        now.head_oid = "zzz".to_string();
        now.index = String::new();
        now.status = "? stray\0".to_string();
        let text = snapshot_differences(&snapshot(), &now).join("; ");
        assert!(text.contains("HEAD is zzz, expected aaa"), "{text}");
        assert!(text.contains("index differs: f"), "{text}");
        assert!(text.contains("untracked files: stray"), "{text}");
    }

    #[test]
    fn the_reviewed_tree_must_be_the_commit_candidate() {
        assert_eq!(candidate_mismatch("t1", "t1"), None);
        let why = candidate_mismatch("t1", "t2").unwrap_or_default();
        assert!(why.contains("t1") && why.contains("t2"), "{why}");
    }

    #[test]
    fn a_raw_commit_must_match_the_built_message_byte_for_byte() {
        let message = "feat: x\n\nWork-Item: A\n";
        let good =
            format!("tree T\nparent P\nauthor a <a> 1 +0000\ncommitter c <c> 1 +0000\n\n{message}");
        assert_eq!(check_raw_commit(&good, "T", "P", message), Ok(()));
        let cases = [
            (good.replace("tree T", "tree U"), "tree"),
            (good.replace("parent P", "parent Q"), "parents"),
            (
                good.replace("parent P\n", "parent P\nparent Q\n"),
                "parents",
            ),
            (
                good.replace("\n\nfeat", "\nencoding ISO-8859-1\n\nfeat"),
                "encoding",
            ),
            (good.replace("committer", "gpgsig x\ncommitter"), "gpgsig"),
            (good.replace("Work-Item: A", "Work-Item: B"), "differs"),
            (good.replace("x\n\nWork", "x\r\n\nWork"), "differs"),
            ("tree T\nparent P\n".to_string(), "no message"),
        ];
        for (raw, expected) in cases {
            let err = err_of(check_raw_commit(&raw, "T", "P", message));
            assert!(err.contains(expected), "{expected}: {err}");
        }
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("kalibr-finish-unit-{}-{seq}", std::process::id()));
            assert!(std::fs::create_dir_all(&path).is_ok());
            Self(path)
        }

        fn touch(&self, rel: &str) {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                assert!(std::fs::create_dir_all(parent).is_ok());
            }
            assert!(std::fs::write(path, "x").is_ok());
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn change(kind: char, path: &str) -> PathChange {
        let (old_mode, old_oid) = if kind == 'A' {
            ("000000", "0")
        } else {
            ("100644", "o")
        };
        let (new_mode, new_oid) = if kind == 'D' {
            ("000000", "0")
        } else {
            ("100644", "n")
        };
        PathChange {
            kind,
            path: path.to_string(),
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            old_oid: old_oid.to_string(),
            new_oid: new_oid.to_string(),
        }
    }

    fn tracked(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|p| (*p).to_string()).collect()
    }

    #[test]
    fn collisions_cover_the_path_every_ancestor_and_letter_case() {
        let fs = Scratch::new();
        fs.touch("docs/new.md");
        fs.touch("flat");
        fs.touch("Mixed/x.md");
        fs.touch("docs/kept.md");
        let changes = [
            change('A', "docs/new.md"),
            change('A', "flat/inside.md"),
            change('A', "mixed/y.md"),
            change('M', "docs/kept.md"),
            change('D', "docs/gone.md"),
            change('A', "docs/fresh.md"),
        ];
        let found = find_collisions_with(
            &fs.0,
            &changes,
            &tracked(&["docs", "docs/kept.md", "Mixed", "Mixed/x.md"]),
            &ascii_fold,
        );
        let text = found.join("\n");
        assert!(
            text.contains("`docs/new.md` already exists and is not tracked"),
            "{text}"
        );
        assert!(
            text.contains("`flat` is an untracked file in the way"),
            "{text}"
        );
        assert!(
            text.contains("`mixed` differs only by letter case"),
            "{text}"
        );
        assert_eq!(found.len(), 3, "{text}");
        assert!(find_collisions_with(&fs.0, &[], &BTreeSet::new(), &ascii_fold).is_empty());
        // A case-sensitive disk has no alias: `mixed` simply does not exist.
        let exact = find_collisions_with(
            &fs.0,
            &changes,
            &tracked(&["docs", "docs/kept.md"]),
            &exact_only,
        );
        assert_eq!(exact.len(), 2, "{exact:?}");
    }

    #[test]
    fn a_directory_that_becomes_a_file_may_hold_nothing_untracked() {
        let fs = Scratch::new();
        fs.touch("folder/a");
        fs.touch("folder/secret");
        fs.touch("folder/sub/b");
        fs.touch("folder/sub/ignored");
        // The feature replaces `folder` by a file: `folder/a` is deleted, `folder` added.
        let changes = [
            change('D', "folder/a"),
            change('D', "folder/sub/b"),
            change('A', "folder"),
        ];
        let base = tracked(&["folder", "folder/a", "folder/sub", "folder/sub/b"]);
        let found = find_collisions(&fs.0, &changes, &base);
        let text = found.join("\n");
        assert!(text.contains("`folder/secret` is not tracked"), "{text}");
        assert!(
            text.contains("`folder/sub/ignored` is not tracked"),
            "{text}"
        );
        assert_eq!(found.len(), 2, "{text}");
        // With only tracked contents the replacement is fine.
        assert!(std::fs::remove_file(fs.0.join("folder/secret")).is_ok());
        assert!(std::fs::remove_file(fs.0.join("folder/sub/ignored")).is_ok());
        assert!(find_collisions(&fs.0, &changes, &base).is_empty());
    }

    #[test]
    fn a_path_component_is_exact_absent_an_alias_or_unreadable_as_the_filesystem_answers() {
        use std::io::{Error, ErrorKind};
        let names = |list: &[&str]| -> Vec<OsString> { list.iter().map(OsString::from).collect() };
        let listed = names(&["Code", "caf\u{65}\u{301}", "\u{3c2}"]);
        // Byte-equal name: no question is asked of the filesystem.
        let exact = classify_name(&listed, "Code", || panic!("an exact name needs no stat"));
        assert_eq!(exact, NameVerdict::Exact);
        // Not listed and `NotFound`: truly absent.
        let absent = classify_name(&listed, "docs", || Err(ErrorKind::NotFound.into()));
        assert_eq!(absent, NameVerdict::Absent);
        // Not listed but the filesystem resolves it: an alias. Only ASCII-case aliases are named.
        assert_eq!(
            classify_name(&listed, "code", || Ok(())),
            NameVerdict::Alias(Some("Code".to_string()))
        );
        // Unicode normalisation and final sigma are aliases finish cannot attribute.
        assert_eq!(
            classify_name(&listed, "caf\u{e9}", || Ok(())),
            NameVerdict::Alias(None)
        );
        assert_eq!(
            classify_name(&listed, "\u{3c3}", || Ok(())),
            NameVerdict::Alias(None)
        );
        // Any other error proves nothing.
        let denied = classify_name(&listed, "x", || {
            Err(Error::from(ErrorKind::PermissionDenied))
        });
        assert!(matches!(denied, NameVerdict::Unreadable(_)), "{denied:?}");
    }

    #[test]
    fn an_alias_that_is_not_an_ascii_case_spelling_of_removed_tracked_content_is_refused() {
        let fs = Scratch::new();
        // On disk (as a normalizing, folding filesystem would have it): NFD `café` and `ς`,
        // each holding an ignored `secret`. Incoming: the NFC `café/secret` and `σ/secret`.
        let (nfd, nfc) = ("caf\u{65}\u{301}", "caf\u{e9}");
        let (final_sigma, sigma) = ("\u{3c2}", "\u{3c3}");
        fs.touch(&format!("{nfd}/secret"));
        fs.touch(&format!("{final_sigma}/secret"));
        let same = |entry: &str, name: &str| {
            let canon = |s: &str| s.replace(nfd, nfc).replace(final_sigma, sigma);
            canon(entry) == canon(name)
        };
        let stat = |path: &Path| folding(path, same);
        for (incoming, existing) in [(nfc, nfd), (sigma, final_sigma)] {
            let changes = [change('A', &format!("{incoming}/secret"))];
            let found = find_collisions_with(&fs.0, &changes, &BTreeSet::new(), &stat);
            assert_eq!(found.len(), 1, "{incoming}: {found:?}");
            assert!(
                found[0].contains(&format!("`{incoming}`"))
                    && found[0].contains("filesystem treats it as an existing"),
                "{existing}: {found:?}"
            );
            // Even when the existing entry is tracked and removed: not an ASCII-case spelling.
            let tracked = tracked(&[existing, &format!("{existing}/secret")]);
            let removed = [
                change('D', &format!("{existing}/secret")),
                changes[0].clone(),
            ];
            assert_eq!(
                find_collisions_with(&fs.0, &removed, &tracked, &stat).len(),
                1,
                "{incoming}"
            );
        }
    }

    #[test]
    fn a_letter_case_alias_that_goes_away_must_hold_nothing_untracked() {
        // Base: tracked `folder/a`, ignored `folder/secret`. The feature removes `folder/a` and
        // adds `FOLDER/secret`: on a disk that folds case it would be written over `secret`.
        let fs = Scratch::new();
        fs.touch("folder/a");
        fs.touch("folder/secret");
        let changes = [change('D', "folder/a"), change('A', "FOLDER/secret")];
        let base = tracked(&["folder", "folder/a"]);
        let found = find_collisions_with(&fs.0, &changes, &base, &ascii_fold);
        let text = found.join("\n");
        assert!(text.contains("`folder/secret` is not tracked"), "{text}");
        // Every entry below the alias is a tracked file the change removes: a plain rename.
        assert!(std::fs::remove_file(fs.0.join("folder/secret")).is_ok());
        assert!(find_collisions_with(&fs.0, &changes, &base, &ascii_fold).is_empty());
        // A file alias needs no listing, and an untracked one is not "going away".
        fs.touch("code");
        let rename = [change('D', "code"), change('A', "CODE")];
        assert!(find_collisions_with(&fs.0, &rename, &tracked(&["code"]), &ascii_fold).is_empty());
        assert_eq!(
            find_collisions_with(&fs.0, &rename, &BTreeSet::new(), &ascii_fold).len(),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_entry_that_cannot_be_inspected_is_a_refusal_not_an_absence() {
        use std::os::unix::fs::PermissionsExt;
        let fs = Scratch::new();
        fs.touch("ignored/file.md");
        let dir = fs.0.join("ignored");
        // Traversable but not listable: the file is there, the listing fails.
        assert!(std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o311)).is_ok());
        let listable = std::fs::read_dir(&dir).is_ok();
        let found = find_collisions(&fs.0, &[change('A', "ignored/file.md")], &BTreeSet::new());
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
        if listable {
            return; // running as root: permissions do not apply
        }
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("cannot list"), "{found:?}");
        // A directory that does not exist proves absence.
        assert!(
            find_collisions(&fs.0, &[change('A', "nowhere/file.md")], &BTreeSet::new(),).is_empty()
        );
    }

    #[test]
    fn a_case_only_rename_is_a_collision_only_when_the_old_entry_stays() {
        let fs = Scratch::new();
        fs.touch("code/x.rs");
        fs.touch("code/y.rs");
        let rename = [
            change('D', "code/x.rs"),
            change('D', "code/y.rs"),
            change('A', "CODE/x.rs"),
        ];
        let all_files = tracked(&["code", "code/x.rs", "code/y.rs"]);
        // The whole old directory goes away: fine on either kind of disk.
        assert!(find_collisions_with(&fs.0, &rename, &all_files, &ascii_fold).is_empty());
        assert!(find_collisions(&fs.0, &rename, &all_files).is_empty());
        // `code/y.rs` stays, so `CODE` really collides with `code` on a folding disk.
        let stays = [change('D', "code/x.rs"), change('A', "CODE/x.rs")];
        let found = find_collisions_with(&fs.0, &stays, &all_files, &ascii_fold);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("differs only by letter case"),
            "{found:?}"
        );
        assert!(find_collisions_with(&fs.0, &stays, &all_files, &exact_only).is_empty());
        // An entry the base does not track would be written over: also a collision.
        let untracked = find_collisions_with(
            &fs.0,
            &rename,
            &tracked(&["code", "code/x.rs"]),
            &ascii_fold,
        );
        assert_eq!(untracked.len(), 1, "{untracked:?}");
        assert!(
            untracked[0].contains("`code/y.rs` is not tracked"),
            "{untracked:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_the_ancestry_is_a_collision_unless_the_base_tracks_it() {
        let fs = Scratch::new();
        assert!(std::os::unix::fs::symlink("/tmp", fs.0.join("link")).is_ok());
        let changes = [change('A', "link/file.md")];
        let found = find_collisions(&fs.0, &changes, &BTreeSet::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("`link` is a symlink"), "{found:?}");
        assert!(find_collisions(&fs.0, &changes, &tracked(&["link"])).is_empty());
    }

    #[test]
    fn push_outcome_follows_the_remote_not_the_exit_code() {
        let new = "n";
        assert_eq!(
            classify_push_outcome(Some("p"), Some(Some("n")), new),
            PushOutcome::Pushed
        );
        assert_eq!(
            classify_push_outcome(None, Some(Some("n")), new),
            PushOutcome::Pushed
        );
        assert_eq!(
            classify_push_outcome(Some("p"), Some(Some("p")), new),
            PushOutcome::NotUpdated
        );
        assert_eq!(
            classify_push_outcome(None, Some(None), new),
            PushOutcome::NotUpdated
        );
        for (pre, post) in [
            (Some("p"), Some(Some("x"))),
            (Some("p"), Some(None)),
            (None, Some(Some("x"))),
            (Some("p"), None),
        ] {
            assert_eq!(classify_push_outcome(pre, post, new), PushOutcome::Unknown);
        }
    }

    #[test]
    fn remote_ref_value_matches_the_exact_ref_only() {
        let listing = "aaa\trefs/heads/feature-2\nbbb\trefs/heads/feature\nccc\trefs/tags/refs/heads/feature\n";
        assert_eq!(
            remote_ref_value(listing, "refs/heads/feature").as_deref(),
            Some("bbb")
        );
        assert_eq!(remote_ref_value(listing, "refs/heads/missing"), None);
        assert_eq!(remote_ref_value("", "refs/heads/feature"), None);
    }

    #[test]
    fn rejected_push_lines_come_from_the_porcelain_flag_column() {
        let porcelain = "To /r/remote.git\n*\trefs/heads/new:refs/heads/new\t[new branch]\n!\trefs/heads/feature:refs/heads/feature\t[rejected] (non-fast-forward)\nDone\n";
        assert_eq!(
            rejected_push_lines(porcelain),
            ["refs/heads/feature:refs/heads/feature [rejected] (non-fast-forward)"]
        );
        assert!(rejected_push_lines("Done\n").is_empty());
    }

    fn ctx() -> HintContext {
        HintContext {
            work_item: "ITEM-1".to_string(),
            trailer: "Work-Item".to_string(),
            head_ref: "refs/heads/feature".to_string(),
            base_ref: "refs/heads/main".to_string(),
            items_dir: "docs/work-items".to_string(),
            remote: "origin".to_string(),
            base_worktree: "/r/main".to_string(),
            review_status: Some(ReviewStatus::Required),
            commit: "def456".to_string(),
            ..HintContext::default()
        }
    }

    #[test]
    fn reason_names_are_distinct_snake_case_and_cover_the_contract() {
        let mut seen = BTreeSet::new();
        for reason in FailureReason::ALL {
            let json = serde_json::to_string(&reason).unwrap_or_default();
            let name = json.trim_matches('"');
            assert!(
                !name.is_empty()
                    && name.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                    && !name.starts_with('_')
                    && !name.ends_with('_'),
                "{json}"
            );
            assert!(seen.insert(name.to_string()), "duplicate {name}");
        }
        for required in [
            "behind_base",
            "merge_commits_in_branch",
            "base_not_local_branch",
            "operation_in_progress",
            "gate_side_effects",
            "trailer_in_message",
            "unsupported_repository",
            "sync_failed",
            "push_rejected",
            "push_outcome_unknown",
            "rollback_failed",
        ] {
            assert!(seen.contains(required), "{required}");
        }
    }

    #[test]
    fn every_reason_has_a_distinct_hint_without_unfilled_placeholders() {
        let mut seen = BTreeSet::new();
        for reason in FailureReason::ALL {
            let hint = recovery_hint(reason, &ctx());
            assert!(!hint.is_empty(), "{reason:?}");
            assert!(
                !hint.contains('{') && !hint.contains('}'),
                "{reason:?}: {hint}"
            );
            assert!(
                seen.insert(hint),
                "{reason:?} repeats another reason's hint"
            );
        }
    }

    #[test]
    fn hints_shell_quote_every_name_they_embed() {
        let mut c = ctx();
        c.head_ref = "refs/heads/it's a branch".to_string();
        c.base_worktree = "/tmp/my worktree".to_string();
        let behind = recovery_hint(FailureReason::BehindBase, &c);
        assert!(behind.contains("'it'\\''s a branch'"), "{behind}");
        let dirty = recovery_hint(FailureReason::IntegrateTargetDirty, &c);
        assert!(dirty.contains("'/tmp/my worktree'"), "{dirty}");
    }

    #[test]
    fn behind_base_hint_never_offers_to_rewrite_history_itself() {
        let hint = recovery_hint(FailureReason::BehindBase, &ctx());
        assert!(hint.contains("git rebase refs/heads/main"), "{hint}");
        assert!(hint.contains("re-run the gate and the review"), "{hint}");
        assert!(hint.contains("finish never rewrites history"), "{hint}");
    }

    #[test]
    fn a_rejected_push_says_fetch_and_inspect_and_never_claims_a_force_is_safe() {
        let plain = recovery_hint(FailureReason::PushRejected, &ctx());
        assert!(plain.contains("git fetch origin"), "{plain}");
        assert!(plain.contains("inspect"), "{plain}");
        assert!(!plain.contains("force"), "{plain}");
        let mut c = ctx();
        c.remote_tip = Some("abc123".to_string());
        let lease = recovery_hint(FailureReason::PushRejected, &c);
        assert!(
            lease.contains("Only if you intend to replace the remote history"),
            "{lease}"
        );
        assert!(
            lease.contains(
                "--force-with-lease=refs/heads/feature:abc123 --no-follow-tags origin refs/heads/feature:refs/heads/feature"
            ),
            "{lease}"
        );
        assert!(!lease.contains("safe"), "{lease}");
        for reason in FailureReason::ALL {
            assert!(
                !recovery_hint(reason, &c).contains("--force "),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn the_hint_reports_a_rollback_only_when_it_was_verified_and_nothing_was_preserved() {
        let mut c = ctx();
        assert!(!recovery_hint(FailureReason::RefMoved, &c).contains("restored and verified"));
        c.rolled_back = true;
        assert!(recovery_hint(FailureReason::RefMoved, &c).contains("restored and verified"));
        c.rolled_back = false;
        c.notes =
            vec!["refs/heads/main was moved to X by another writer and was left alone".to_string()];
        let hint = recovery_hint(FailureReason::RefMoved, &c);
        assert!(!hint.contains("restored and verified"), "{hint}");
        assert!(hint.contains("another writer"), "{hint}");
    }

    fn snapshot_with(index: &str, head_oid: &str) -> Snapshot {
        Snapshot {
            index: index.to_string(),
            head_oid: head_oid.to_string(),
            ..snapshot()
        }
    }

    #[test]
    fn repair_commands_come_only_from_what_is_observed_after_the_rollback() {
        let refs = [
            RefObservation {
                name: "refs/heads/feature".to_string(),
                old: "old".to_string(),
                new: "new".to_string(),
                observed: Some("old".to_string()),
            },
            RefObservation {
                name: "refs/heads/main".to_string(),
                old: "m0".to_string(),
                new: "new".to_string(),
                observed: Some("new".to_string()),
            },
        ];
        let before = snapshot_with("H 100644 a 0\tdocs/f.md\0H 100644 b 0\titem.md\0", "old");
        let wt = WorktreeObservation {
            ref_name: "refs/heads/feature".to_string(),
            dir: PathBuf::from("/r/wt 1"),
            before: before.clone(),
            now: Some(snapshot_with("H 100644 a 0\tdocs/f.md\0", "old")),
            new: "new".to_string(),
            owned: vec![change('D', "item.md")],
        };
        let (commands, notes) = repair_plan(&refs, std::slice::from_ref(&wt));
        // The feature CAS already completed: omitted. The base CAS did not: present.
        assert_eq!(
            commands,
            [
                "git update-ref --no-deref refs/heads/main m0 new",
                "git --literal-pathspecs -C '/r/wt 1' reset -q old -- item.md",
            ]
        );
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn repair_never_touches_a_worktree_finish_no_longer_owns_or_a_ref_someone_else_moved() {
        let refs = [RefObservation {
            name: "refs/heads/main".to_string(),
            old: "m0".to_string(),
            new: "new".to_string(),
            observed: Some("theirs".to_string()),
        }];
        let before = snapshot_with("H 100644 a 0\tf\0", "m0");
        let moved_head = WorktreeObservation {
            ref_name: "refs/heads/main".to_string(),
            dir: PathBuf::from("/r/main"),
            before: before.clone(),
            now: Some(snapshot_with("", "theirs")),
            new: "new".to_string(),
            owned: vec![change('D', "f")],
        };
        let unreadable = WorktreeObservation {
            ref_name: "refs/heads/main".to_string(),
            dir: PathBuf::from("/r/gone"),
            before,
            now: None,
            new: "new".to_string(),
            owned: Vec::new(),
        };
        let (commands, notes) = repair_plan(&refs, &[moved_head, unreadable]);
        assert!(commands.is_empty(), "{commands:?}");
        let text = notes.join("\n");
        assert!(
            text.contains("refs/heads/main was moved to theirs by another writer"),
            "{text}"
        );
        assert!(text.contains("no longer owns"), "{text}");
        assert!(text.contains("could not be inspected"), "{text}");
    }

    #[test]
    fn repair_touches_only_paths_finish_changed_and_still_owns_and_never_replaces_the_index() {
        let refs = [RefObservation {
            name: "refs/heads/feature".to_string(),
            old: "old".to_string(),
            new: "new".to_string(),
            observed: Some("old".to_string()),
        }];
        // Before: three tracked entries. Now: the item is gone (finish's doing), `theirs.md`
        // was unstaged by another writer, and `kept.md` was restaged with different content.
        let before = snapshot_with(
            "H 100644 a 0\ttheirs.md\0H 100644 b 0\titem.md\0H 100644 c 0\tkept.md\0",
            "old",
        );
        let now = snapshot_with("H 100644 z 0\tkept.md\0", "old");
        let mut modified = change('M', "kept.md");
        modified.new_oid = "c2".to_string();
        let wt = WorktreeObservation {
            ref_name: "refs/heads/feature".to_string(),
            dir: PathBuf::from("/r"),
            before,
            now: Some(now),
            new: "new".to_string(),
            owned: vec![change('D', "item.md"), modified],
        };
        let (commands, notes) = repair_plan(&refs, std::slice::from_ref(&wt));
        assert_eq!(
            commands,
            ["git --literal-pathspecs -C /r reset -q old -- item.md"]
        );
        let text = notes.join("\n");
        assert!(text.contains("has changes finish did not make"), "{text}");
        assert!(
            text.contains("theirs.md") && text.contains("kept.md"),
            "{text}"
        );
        assert!(commands.iter().all(|c| !c.contains("read-tree")));

        // A long list is chunked, never replaced by a whole-index command.
        let many: Vec<PathChange> = (0..120).map(|n| change('D', &format!("p{n}"))).collect();
        let index: String = (0..120).map(|n| format!("H 100644 a 0\tp{n}\0")).collect();
        let wide = WorktreeObservation {
            ref_name: "refs/heads/feature".to_string(),
            dir: PathBuf::from("/r"),
            before: snapshot_with(&index, "old"),
            now: Some(snapshot_with("", "old")),
            new: "new".to_string(),
            owned: many,
        };
        let (commands, notes) = repair_plan(&refs, &[wide]);
        assert_eq!(commands.len(), 3, "{commands:?}");
        assert!(commands.iter().all(|c| c.contains("reset -q old --")));
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn repair_after_a_ref_that_is_still_ours_orders_the_cas_before_the_index_repair() {
        let refs = [RefObservation {
            name: "refs/heads/feature".to_string(),
            old: "old".to_string(),
            new: "new".to_string(),
            observed: Some("new".to_string()),
        }];
        let wt = WorktreeObservation {
            ref_name: "refs/heads/feature".to_string(),
            dir: PathBuf::from("/r"),
            before: snapshot_with("H 100644 a 0\tf\0", "old"),
            now: Some(snapshot_with("", "new")),
            new: "new".to_string(),
            owned: vec![change('D', "f")],
        };
        let (commands, _) = repair_plan(&refs, &[wt]);
        assert_eq!(commands.len(), 2, "{commands:?}");
        assert!(commands[0].starts_with("git update-ref --no-deref refs/heads/feature old new"));
        assert!(commands[1].contains("reset -q old -- f"), "{commands:?}");
    }

    #[test]
    fn a_kept_commit_is_undone_with_a_cas_and_a_guarded_two_tree_update() {
        let commands = manual_revert("refs/heads/feature", "old", "new", Path::new("/r/wt 1"));
        assert_eq!(
            commands,
            [
                "git update-ref --no-deref refs/heads/feature old new",
                "git -C '/r/wt 1' read-tree -m -u new old"
            ]
        );
        assert!(commands.iter().all(|c| !c.contains("--reset")));
    }

    #[test]
    fn push_outcome_unknown_names_the_remote_check_and_the_local_undo() {
        let mut c = ctx();
        c.manual_commands = manual_revert("refs/heads/feature", "old", "new", Path::new("/r"));
        let hint = recovery_hint(FailureReason::PushOutcomeUnknown, &c);
        assert!(
            hint.contains("git ls-remote origin refs/heads/feature"),
            "{hint}"
        );
        assert!(
            hint.contains("git update-ref --no-deref refs/heads/feature old new"),
            "{hint}"
        );
    }

    #[test]
    fn a_published_commit_is_never_undone_by_a_hint_and_an_unowned_state_gets_no_command() {
        let mut c = ctx();
        c.commit = "abc".to_string();
        c.published = true;
        let hint = recovery_hint(FailureReason::RefMoved, &c);
        assert!(hint.contains("already has the finish commit abc"), "{hint}");
        assert!(
            !hint.contains("update-ref") && !hint.contains("read-tree") && !hint.contains("reset"),
            "{hint}"
        );
        // Outcome unknown and nothing owned: the remote check stays, the undo does not.
        let unknown = recovery_hint(FailureReason::PushOutcomeUnknown, &ctx());
        assert!(unknown.contains("git ls-remote"), "{unknown}");
        assert!(
            unknown.contains("No command to undo the local commit is generated"),
            "{unknown}"
        );
        assert!(!unknown.contains("Commands:"), "{unknown}");
    }

    #[test]
    fn repair_never_resets_a_worktree_whose_branch_became_a_symbolic_ref() {
        // The feature ref is now a symbolic ref: HEAD still resolves to the finish commit, but
        // the branch is not finish's to move and the checkout behind it is not either.
        let refs = [RefObservation {
            name: "refs/heads/feature".to_string(),
            old: "old".to_string(),
            new: "new".to_string(),
            observed: Some("a symbolic ref to refs/heads/other".to_string()),
        }];
        let wt = WorktreeObservation {
            dir: PathBuf::from("/r"),
            ref_name: "refs/heads/feature".to_string(),
            before: snapshot_with("H 100644 a 0\titem.md\0", "old"),
            now: Some(snapshot_with("", "new")),
            new: "new".to_string(),
            owned: vec![change('D', "item.md")],
        };
        let (commands, notes) = repair_plan(&refs, &[wt]);
        assert!(commands.is_empty(), "{commands:?}");
        let text = notes.join("\n");
        assert!(
            text.contains("a symbolic ref to refs/heads/other"),
            "{text}"
        );
        assert!(text.contains("no longer owns"), "{text}");
    }

    #[test]
    fn a_git_older_than_2_39_is_an_unsupported_repository_not_a_git_error() {
        let failure = git_version_failure("git version 2.38.1").map(|f| (f.reason, f.message));
        assert_eq!(
            failure.as_ref().map(|f| f.0),
            Some(FailureReason::UnsupportedRepository)
        );
        assert!(failure.is_some_and(|f| f.1.contains("2.39")));
        assert!(git_version_failure("git version 2.39.0").is_none());
        assert!(git_version_failure("git version 3.0.0").is_none());
        assert!(git_version_failure("not git output").is_none());
    }

    #[test]
    fn the_base_must_be_spelled_as_exactly_one_local_branch() {
        let heads = refs(&[
            ("refs/heads/main", "m", ""),
            ("refs/heads/Dev", "d", ""),
            ("refs/heads/feature/x", "f", ""),
        ]);
        let reason = |base: &str| {
            base_ref_of(base)
                .and_then(|base_ref| pinned_base_oid(&heads, &base_ref))
                .map_err(|f| (f.reason, f.message))
        };
        assert_eq!(reason("main").ok().as_deref(), Some("m"));
        assert_eq!(reason("Dev").ok().as_deref(), Some("d"));
        assert_eq!(reason("feature/x").ok().as_deref(), Some("f"));
        // A full ref, a tag or remote branch, another letter case, a revision expression, an
        // option, an unknown name and a prefix of a real branch: all `base_not_local_branch`.
        for base in [
            "refs/heads/main",
            "v1.0",
            "origin/main",
            "Main",
            "dev",
            "main~1",
            "main^",
            "-main",
            "~main",
            "nope",
            "feature",
            "",
        ] {
            assert_eq!(
                reason(base).map_err(|e| e.0),
                Err(FailureReason::BaseNotLocalBranch),
                "`{base}`"
            );
        }
        let full = reason("refs/heads/main")
            .err()
            .map(|e| e.1)
            .unwrap_or_default();
        assert!(full.contains("is a full ref"), "{full}");
        let unknown = reason("Main").err().map(|e| e.1).unwrap_or_default();
        assert!(
            unknown.contains("not one of the local branches"),
            "{unknown}"
        );
    }

    #[test]
    fn reasons_and_methods_serialize_in_snake_case() {
        assert_eq!(
            serde_json::to_string(&FailureReason::GateSideEffects)
                .ok()
                .as_deref(),
            Some("\"gate_side_effects\"")
        );
        assert_eq!(
            serde_json::to_string(&MergeMethod::WorktreeSync)
                .ok()
                .as_deref(),
            Some("\"worktree_sync\"")
        );
    }
}
