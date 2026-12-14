//! Pure post-delivery rework matching over plain commit facts.
//!
//! No Git subprocess, no filesystem I/O, no wall-clock reads. The caller supplies deliveries and
//! every non-merge commit of the window plus [`REWORK_DAYS`] (see `git::query_commit_log`).
//!
//! - **Reverted (exact):** a commit whose message contains `This reverts commit <oid>`.
//! - **Reworked (approximate):** a later Conventional Commit `fix` committed within
//!   [`REWORK_DAYS`] days that changes at least one prod path the delivery changed. A later
//!   delivery commit can count. No line-level attribution.

use std::collections::{BTreeMap, BTreeSet};

use crate::git::CommitLogEntry;

use super::aggregate::SECONDS_PER_DAY;
use super::{DeliveryRecord, is_test_path, is_work_item_path};

/// Days after a delivery during which a matching `fix` counts as rework (inclusive).
pub const REWORK_DAYS: u32 = 14;

const REVERT_MARKER: &str = "This reverts commit ";

/// Last instant (inclusive) at which a `fix` committed after `delivered_at_unix` counts as rework.
pub fn rework_deadline(delivered_at_unix: u64) -> u64 {
    delivered_at_unix.saturating_add(u64::from(REWORK_DAYS) * SECONDS_PER_DAY)
}

/// Whether a delivery was reverted (exact) and/or reworked (approximate).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReworkOutcome {
    pub reverted: bool,
    pub reworked: bool,
}

/// `true` iff the first line of `message` is a Conventional Commit `fix:` / `fix(<scope>):`
/// (an optional `!` breaking marker before the colon is accepted).
pub fn is_fix_subject(message: &str) -> bool {
    let subject = message.lines().next().unwrap_or("");
    let Some(rest) = subject.strip_prefix("fix") else {
        return false;
    };
    let rest = match rest.strip_prefix('(') {
        Some(scoped) => match scoped.split_once(')') {
            Some((scope, after)) if !scope.is_empty() && !scope.contains('(') => after,
            _ => return false,
        },
        None => rest,
    };
    rest.strip_prefix('!').unwrap_or(rest).starts_with(':')
}

/// Commit ids named by `This reverts commit <hex>` lines of `message`.
fn reverted_oids(message: &str) -> impl Iterator<Item = &str> {
    message.match_indices(REVERT_MARKER).map(|(idx, marker)| {
        let rest = &message[idx + marker.len()..];
        let end = rest
            .find(|c: char| !c.is_ascii_hexdigit())
            .unwrap_or(rest.len());
        &rest[..end]
    })
}

/// Prod paths of `commit`: test paths and work-item fiches excluded (same rule as `stats`).
fn prod_paths<'a>(commit: &'a CommitLogEntry, work_items_dir: &str) -> BTreeSet<&'a str> {
    commit
        .numstat
        .iter()
        .map(|entry| entry.path.as_str())
        .filter(|path| !is_work_item_path(path, work_items_dir) && !is_test_path(path))
        .collect()
}

/// Match `deliveries` against `commits`; returns one entry per delivery that was reverted and/or
/// reworked (absent = neither). A delivery whose own commit is missing from `commits` can still
/// be reverted but cannot be reworked (no known paths).
pub fn find_rework(
    deliveries: &[DeliveryRecord],
    commits: &[CommitLogEntry],
    work_items_dir: &str,
) -> BTreeMap<String, ReworkOutcome> {
    let reverted: BTreeSet<&str> = commits
        .iter()
        .flat_map(|commit| reverted_oids(&commit.message))
        .collect();
    let fixes: Vec<(&CommitLogEntry, BTreeSet<&str>)> = commits
        .iter()
        .filter(|commit| is_fix_subject(&commit.message))
        .map(|commit| (commit, prod_paths(commit, work_items_dir)))
        .filter(|(_, paths)| !paths.is_empty())
        .collect();
    let by_oid: BTreeMap<&str, &CommitLogEntry> = commits
        .iter()
        .map(|commit| (commit.oid.as_str(), commit))
        .collect();

    let mut out = BTreeMap::new();
    for delivery in deliveries {
        let delivered = delivery.delivered_at_unix;
        let deadline = rework_deadline(delivered);
        let delivery_paths = by_oid
            .get(delivery.commit.as_str())
            .map(|commit| prod_paths(commit, work_items_dir))
            .unwrap_or_default();
        let outcome = ReworkOutcome {
            reverted: reverted.contains(delivery.commit.as_str()),
            reworked: fixes.iter().any(|(fix, paths)| {
                fix.oid != delivery.commit
                    && fix.committed_at_unix > delivered
                    && fix.committed_at_unix <= deadline
                    && !paths.is_disjoint(&delivery_paths)
            }),
        };
        if outcome != ReworkOutcome::default() {
            out.insert(delivery.commit.clone(), outcome);
        }
    }
    out
}
