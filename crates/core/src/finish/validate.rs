use std::path::Path;

use crate::git::validate_base_ref;

use super::inspect::{
    ConfigEntry, RefTable, Snapshot, capped, config_last, config_values, index_flagged_paths,
};
use super::{Failure, FailureReason, HEADS};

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
pub(super) fn build_commit_message(message: &str, trailer: &str, work_item: &str) -> String {
    format!("{}\n\n{trailer}: {work_item}\n", message.trim_end())
}

/// `url` with any `user:password@` / token part of its authority replaced, so that a
/// credential embedded in a remote URL never reaches a report, a hint or a log.
pub(super) fn redact_url(url: &str) -> String {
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

/// `branch.<name>.remote`, else `origin`.
pub(super) fn remote_name_for(config: &[ConfigEntry], branch: &str) -> String {
    config_last(config, &format!("branch.{branch}.remote"))
        .filter(|name| !name.is_empty())
        .unwrap_or("origin")
        .to_string()
}

/// Does a fetch refspec write into `refs/heads/`?
pub(super) fn fetch_maps_into_heads(spec: &str) -> bool {
    let spec = spec.trim_start_matches('+');
    spec.split_once(':')
        .is_some_and(|(_, dst)| dst.starts_with("refs/heads/") || dst == "refs/heads")
}

/// A remote name finish can push to: not `.`, listed by `git remote`, and whose fetch refspecs
/// never write into `refs/heads/` (a push to it could not leave local branches alone).
pub(super) fn check_remote_name(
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
pub(super) fn single_push_url(urls: &[String]) -> std::result::Result<String, String> {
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

/// What a push looked like from the remote after it failed or succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PushOutcome {
    /// The remote branch is at the pushed commit.
    Pushed,
    /// The remote branch is exactly where it was before the push.
    NotUpdated,
    /// Anything else, or the remote could not be read.
    Unknown,
}

/// `post` is `None` when the remote could not be queried after the push.
pub(super) fn classify_push_outcome(
    pre: Option<&str>,
    post: Option<Option<&str>>,
    new: &str,
) -> PushOutcome {
    match post {
        Some(Some(tip)) if tip == new => PushOutcome::Pushed,
        Some(tip) if tip == pre => PushOutcome::NotUpdated,
        _ => PushOutcome::Unknown,
    }
}

/// `git ls-remote` output reduced to the value of exactly `refname`.
pub(super) fn remote_ref_value(listing: &str, refname: &str) -> Option<String> {
    listing.lines().find_map(|line| {
        let (oid, name) = line.split_once('\t')?;
        (name.trim() == refname).then(|| oid.trim().to_string())
    })
}

/// Rejected lines (`!\t<from>:<to>\t<summary> (<reason>)`) of `git push --porcelain`.
pub(super) fn rejected_push_lines(porcelain: &str) -> Vec<String> {
    porcelain
        .lines()
        .filter(|line| line.starts_with("!\t"))
        .map(|line| line.trim_start_matches("!\t").replace('\t', " "))
        .collect()
}

pub(super) fn short_ref(full: &str) -> &str {
    full.strip_prefix(HEADS).unwrap_or(full)
}

/// Verify the raw bytes of a commit object: exactly the pinned tree and parent, no extra
/// header that changes how the message is read (`encoding`, signatures), and the message
/// byte-for-byte as built.
pub(super) fn check_raw_commit(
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

/// update: its HEAD is not spelled exactly like the base (a letter-case alias or a symbolic
/// HEAD), its index hides modifications behind assume-unchanged or skip-worktree flags, or it
/// uses sparse checkout. `None` when it is a plain checkout of the base.
pub(super) fn holder_problem(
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
pub(super) fn post_push_problem(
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
pub(super) fn unexpected_ref(heads: &RefTable, expected: &[(&str, &str)]) -> Option<String> {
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
pub(super) enum HeadFile {
    /// `ref: <target>`: the first (and only the first) target.
    Symbolic(String),
    /// A bare object id.
    Detached,
    /// Missing, unreadable or a layout this parser does not know (reftable placeholder).
    Unknown,
}

pub(super) fn parse_head_file(text: Option<&str>) -> HeadFile {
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
pub(super) fn base_ref_of(base_branch: &str) -> std::result::Result<String, Failure> {
    let base_ref = format!("{HEADS}{base_branch}");
    if base_branch.starts_with("refs/") {
        return Err(Failure::new(
            FailureReason::BaseNotLocalBranch,
            format!("`base_branch` `{base_branch}` is a full ref; use a local branch name"),
        ));
    }
    validate_base_ref(&base_ref)
        .map_err(|err| Failure::new(FailureReason::BaseNotLocalBranch, err.message("gate")))?;
    Ok(base_ref)
}

/// The object id of `base_ref` from an exact, case-sensitive enumeration of the local branches:
/// tags, revision expressions and a case-insensitive filesystem cannot make another ref pass.
pub(super) fn pinned_base_oid(
    refs: &RefTable,
    base_ref: &str,
) -> std::result::Result<String, Failure> {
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
pub(super) fn git_version_failure(text: &str) -> Option<Failure> {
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
pub(super) fn parse_git_version(text: &str) -> Option<(u32, u32)> {
    let version = text.trim().strip_prefix("git version ")?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// What `refname` looks like in `heads`, for messages.
pub(super) fn describe_ref(heads: &RefTable, refname: &str) -> String {
    match heads.entries.get(refname) {
        None => "(missing)".to_string(),
        Some((_, symref)) if !symref.is_empty() => format!("a symbolic ref to {symref}"),
        Some((oid, _)) => oid.clone(),
    }
}

/// `Some(why)` when the tree the review fingerprinted is not the tree that will be committed.
pub(super) fn candidate_mismatch(reviewed_tree: &str, head_tree: &str) -> Option<String> {
    (reviewed_tree != head_tree).then(|| {
        format!(
            "the reviewed tree {reviewed_tree} is not the tree of HEAD ({head_tree}): the working tree changed after the gate"
        )
    })
}
