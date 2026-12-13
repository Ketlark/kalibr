use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Paths of `changes` with mode `160000` (a gitlink) on either side.
pub(super) fn gitlink_paths(changes: &[PathChange]) -> Vec<String> {
    changes
        .iter()
        .filter(|c| c.is_gitlink())
        .map(|c| c.path.clone())
        .collect()
}

/// One entry of `diff-tree -r -z --raw --no-renames --no-abbrev`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PathChange {
    /// `A`, `D`, `M` or `T`.
    pub(super) kind: char,
    pub(super) path: String,
    pub(super) old_mode: String,
    pub(super) new_mode: String,
    pub(super) old_oid: String,
    pub(super) new_oid: String,
}

impl PathChange {
    pub(super) fn is_gitlink(&self) -> bool {
        self.old_mode == "160000" || self.new_mode == "160000"
    }

    /// The same change seen from the other tree.
    pub(super) fn inverse(&self) -> Self {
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
    pub(super) fn after(&self) -> Option<(&str, &str)> {
        (self.kind != 'D').then_some((self.new_mode.as_str(), self.new_oid.as_str()))
    }
}

/// Parse a `diff-tree -r -z --raw` listing: `:<old mode> <new mode> <old> <new> <status>\0<path>\0`.
pub(super) fn parse_raw_changes(raw: &str) -> Vec<PathChange> {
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
pub(super) fn list_dir(dir: &Path) -> std::result::Result<Vec<OsString>, String> {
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
pub(super) fn untracked_below(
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
pub(super) fn alias_is_removed(
    alias: &str,
    changes: &[PathChange],
    tracked: &BTreeSet<String>,
) -> bool {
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
pub(super) enum NameVerdict {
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
pub(super) fn classify_name(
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
pub(super) fn find_collisions(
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
pub(super) fn find_collisions_with(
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
