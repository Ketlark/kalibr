use std::cell::OnceCell;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::git::{
    GitPaths, ScratchDir, ensure_temp_dir_outside_worktree, inert_git_config, run_git,
};
use crate::review::ReviewError;

/// Prefix of the byte stream hashed into a fingerprint; bump it when the recipe changes.
pub(super) const FINGERPRINT_PREFIX: &[u8] = b"kalibr-review-fp-v2\0";

fn unsupported(reason: impl Into<String>) -> Error {
    Error::UnsupportedRepoState {
        reason: reason.into(),
    }
}

/// Last value of the boolean config `key` (lowercased `section.name`) in `git config --list
/// --null` output, `false` when unset.
fn config_flag(list: &[u8], key: &str) -> bool {
    let mut value = false;
    for entry in list.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let (name, raw) = match entry.iter().position(|b| *b == b'\n') {
            Some(i) => (&entry[..i], Some(&entry[i + 1..])),
            None => (entry, None),
        };
        if name == key.as_bytes() {
            value = match raw {
                // A key without `=` is boolean true.
                None => true,
                Some(raw) => {
                    let raw = String::from_utf8_lossy(raw).trim().to_ascii_lowercase();
                    match raw.as_str() {
                        "true" | "yes" | "on" => true,
                        "false" | "no" | "off" | "" => false,
                        number => number.parse::<i64>().is_ok_and(|n| n != 0),
                    }
                }
            };
        }
    }
    value
}

/// Fails with [`Error::UnsupportedRepoState`] for sparse checkout or `core.splitIndex`,
/// read from the repository configuration (which must not be overridden here).
fn ensure_config_supported(repo_root: &Path) -> Result<()> {
    let config = run_git(repo_root, &[], &["config", "--list", "--null"], &[], None)?;
    if config_flag(&config, "core.splitindex") {
        return Err(unsupported(
            "`core.splitIndex` is enabled; set it to false (and `git update-index --no-split-index`)",
        ));
    }
    if config_flag(&config, "core.sparsecheckout") {
        return Err(unsupported(
            "sparse checkout is active (`core.sparseCheckout=true`); review needs a full checkout (`git sparse-checkout disable`)",
        ));
    }
    Ok(())
}

/// Tree of the *effective working tree*, built without touching the repository: the real
/// index is copied into a private temporary directory, `git add -A -- .` runs against the copy,
/// and every object it writes lands in a private object directory (the real object database
/// is only an alternate, i.e. read-only). Seeding from the real index keeps staged-only state
/// (force-added ignored files, staged modes under `core.fileMode=false`, staged gitlinks), so
/// the result is the same whether a change is untracked, staged or committed.
///
/// On the copy, `assume-unchanged` and fsmonitor-valid bits are cleared for every entry and
/// `skip-worktree` for entries whose file exists, so the working tree is read as it is.
/// Every command runs with `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY` and
/// `GIT_ALTERNATE_OBJECT_DIRECTORIES` set after the environment scrub, and with
/// `core.hooksPath` pointing at an empty directory and `core.fsmonitor`,
/// `core.untrackedCache` and `core.splitIndex` disabled, so no hook runs and no cache, daemon
/// or shared-index file is touched. Configured clean filters may still run while files are
/// normalized. The private directory is removed on drop.
pub struct WorkTreeSnapshot {
    repo_root: PathBuf,
    index: PathBuf,
    objects: PathBuf,
    alternates: String,
    config: Vec<String>,
    /// A copy of the index as it was before `git add -A`: what is staged.
    staged_index: PathBuf,
    /// Tree of `staged_index`, written on first use.
    staged_tree: OnceCell<Option<String>>,
    tree: String,
    // Declared last: removed after nothing else needs it.
    _dir: ScratchDir,
}

impl WorkTreeSnapshot {
    /// Fails with [`Error::UnsupportedRepoState`] for split-index, sparse-checkout and
    /// temp-dir-inside-worktree setups, and with [`ReviewError::UnmergedIndex`] while the index
    /// has unresolved conflicts (`git add -A` would silently stage the conflicted files).
    pub fn capture(repo_root: &Path, paths: &GitPaths) -> Result<Self> {
        ensure_temp_dir_outside_worktree(repo_root)?;
        ensure_config_supported(repo_root)?;
        let dir = ScratchDir::create()?;
        let index = dir.path().join("index");
        let objects = dir.path().join("objects");
        let hooks = dir.path().join("hooks");
        for sub in [&objects, &hooks] {
            fs::create_dir(sub).map_err(|source| Error::WriteFile {
                path: sub.clone(),
                source,
            })?;
        }
        // A split index is detected on the real index; `core.splitIndex` is deliberately not
        // overridden here. Nothing configured may run while Git reads it.
        let shared = run_git(
            repo_root,
            &inert_git_config(&hooks),
            &["rev-parse", "--shared-index-path"],
            &[],
            None,
        )?;
        if !String::from_utf8_lossy(&shared).trim().is_empty() {
            return Err(unsupported(
                "the repository uses a split index (`sharedindex.*`); run `git update-index --no-split-index` and set `core.splitIndex=false`",
            ));
        }
        match fs::copy(&paths.index, &index) {
            Ok(_) => {}
            // No index yet (fresh repository): start empty.
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(Error::ReadFile {
                    path: paths.index.clone(),
                    source,
                });
            }
        }
        let mut config = inert_git_config(&hooks);
        config.extend(["-c".to_string(), "core.splitIndex=false".to_string()]);
        let mut snapshot = Self {
            repo_root: repo_root.to_path_buf(),
            staged_index: dir.path().join("index.staged"),
            staged_tree: OnceCell::new(),
            index,
            objects,
            alternates: alternate_entry(&paths.objects),
            config,
            tree: String::new(),
            _dir: dir,
        };
        snapshot.normalize_index()?;
        if snapshot.index.exists() {
            fs::copy(&snapshot.index, &snapshot.staged_index).map_err(|source| {
                Error::WriteFile {
                    path: snapshot.staged_index.clone(),
                    source,
                }
            })?;
        }
        snapshot.run(&["add", "-A", "--", "."], None)?;
        snapshot.tree = snapshot.write_tree()?;
        Ok(snapshot)
    }

    /// The snapshot tree: the working tree as `git add -A` would commit it.
    pub fn tree(&self) -> &str {
        &self.tree
    }

    fn write_tree(&self) -> Result<String> {
        let tree = self.run(&["write-tree"], None)?;
        Ok(String::from_utf8_lossy(&tree).trim().to_string())
    }

    /// Reject conflicts and sparse-directory entries, then clear the flags that would make
    /// `git add -A` skip files that differ from the index.
    fn normalize_index(&self) -> Result<()> {
        let listing = self.run(&["ls-files", "-v", "-f", "--sparse", "-z"], None)?;
        let mut conflicted = std::collections::BTreeSet::new();
        let mut sparse_dirs = Vec::new();
        // NUL-separated list of paths for `update-index --stdin -z`.
        let (mut clear_valid, mut clear_skip) = (Vec::new(), Vec::new());
        for entry in listing.split(|b| *b == 0).filter(|e| e.len() > 2) {
            let (tag, path) = (entry[0], &entry[2..]);
            if path.ends_with(b"/") {
                sparse_dirs.push(String::from_utf8_lossy(path).into_owned());
            }
            if tag == b'M' {
                conflicted.insert(String::from_utf8_lossy(path).into_owned());
            }
            if tag.is_ascii_lowercase() {
                // assume-unchanged or fsmonitor-valid (lowercase variants of every tag).
                clear_valid.extend_from_slice(path);
                clear_valid.push(0);
            }
            if matches!(tag, b'S' | b's') && self.worktree_has(path) {
                clear_skip.extend_from_slice(path);
                clear_skip.push(0);
            }
        }
        if !sparse_dirs.is_empty() {
            return Err(unsupported(format!(
                "the index has sparse-directory entries ({}); review needs a full checkout (`git sparse-checkout disable`)",
                sparse_dirs.join(", ")
            )));
        }
        if !conflicted.is_empty() {
            return Err(ReviewError::UnmergedIndex {
                paths: conflicted.into_iter().collect(),
            }
            .into());
        }
        if !clear_valid.is_empty() {
            self.run(
                &[
                    "update-index",
                    "--no-assume-unchanged",
                    "--no-fsmonitor-valid",
                    "-z",
                    "--stdin",
                ],
                Some(&clear_valid),
            )?;
        }
        if !clear_skip.is_empty() {
            self.run(
                &["update-index", "--no-skip-worktree", "-z", "--stdin"],
                Some(&clear_skip),
            )?;
        }
        Ok(())
    }

    /// `true` when `path` (raw bytes from Git, `/`-separated) exists in the working tree.
    fn worktree_has(&self, path: &[u8]) -> bool {
        let path = String::from_utf8_lossy(path).into_owned();
        fs::symlink_metadata(self.repo_root.join(path)).is_ok()
    }

    fn run(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>> {
        self.run_with(&self.index, &self.alternates, args, stdin)
    }

    fn run_with(
        &self,
        index: &Path,
        alternates: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        run_git(
            &self.repo_root,
            &self.config,
            args,
            &[
                ("GIT_INDEX_FILE", index.as_os_str()),
                ("GIT_OBJECT_DIRECTORY", self.objects.as_os_str()),
                ("GIT_ALTERNATE_OBJECT_DIRECTORIES", alternates.as_ref()),
            ],
            stdin,
        )
    }

    /// Raw `git diff-tree -r -z --raw --no-renames --no-abbrev <commit> <tree>` output: for
    /// each changed path, `:<old mode> <new mode> <old oid> <new oid> <status>\0<path>\0`.
    pub fn diff_tree_raw(&self, commit: &str) -> Result<Vec<u8>> {
        self.diff_raw(&self.alternates, commit, &self.tree)
    }

    /// The same raw listing between two commits or trees of the repository.
    pub fn diff_raw_between(&self, from: &str, to: &str) -> Result<Vec<u8>> {
        self.diff_raw(&self.alternates, from, to)
    }

    fn diff_raw(&self, alternates: &str, from: &str, to: &str) -> Result<Vec<u8>> {
        let args = [
            "diff-tree",
            "-r",
            "-z",
            "--raw",
            "--no-renames",
            "--no-abbrev",
            // A submodule with `ignore = all` would otherwise hide a gitlink change.
            "--ignore-submodules=none",
            from,
            to,
        ];
        self.run_with(&self.index, alternates, &args, None)
    }

    /// Sorted paths that differ between two trees of this snapshot (or `HEAD`).
    fn diff_paths(&self, from: &str, to: &str) -> Result<Vec<String>> {
        raw_diff_paths(&self.diff_raw(&self.alternates, from, to)?)
    }

    /// Paths whose content differs between the `earlier` snapshot and this one. The earlier
    /// tree's objects live in its private directory, which is exposed read-only here.
    pub fn changed_since(&self, earlier: &Self) -> Result<Vec<String>> {
        let separator = if cfg!(windows) { ';' } else { ':' };
        let alternates = format!(
            "{}{separator}{}",
            self.alternates,
            alternate_entry(&earlier.objects)
        );
        raw_diff_paths(&self.diff_raw(&alternates, &earlier.tree, &self.tree)?)
    }

    /// Paths that are staged (they differ between `head` and the index) *and* whose working-tree
    /// content differs from the staged one: `git add -A` would silently replace the staged
    /// version, so a caller that commits with it must refuse them.
    pub fn restaged_paths(&self, head: &str) -> Result<Vec<String>> {
        let Some(staged) = self.staged_tree()? else {
            return Ok(Vec::new());
        };
        if staged == self.tree {
            return Ok(Vec::new());
        }
        let mut paths = self.diff_paths(head, staged)?;
        if paths.is_empty() {
            return Ok(paths);
        }
        let unstaged = self.diff_paths(staged, &self.tree)?;
        paths.retain(|path| unstaged.contains(path));
        Ok(paths)
    }

    /// Tree of what is staged (the index before `git add -A`); `None` when the repository has
    /// no index file yet, so nothing is staged. [`Self::restaged_paths`] is a function of this
    /// tree, [`Self::tree`] and `head` alone.
    pub fn staged_tree(&self) -> Result<Option<&str>> {
        if self.staged_tree.get().is_none() {
            let tree = if self.staged_index.exists() {
                let out =
                    self.run_with(&self.staged_index, &self.alternates, &["write-tree"], None)?;
                Some(String::from_utf8_lossy(&out).trim().to_string())
            } else {
                None
            };
            let _ = self.staged_tree.set(tree);
        }
        Ok(self.staged_tree.get().and_then(Option::as_deref))
    }

    /// Sorted paths that differ between `head` and the snapshot tree.
    pub fn changed_paths(&self, head: &str) -> Result<Vec<String>> {
        self.diff_paths(head, &self.tree)
    }

    /// The snapshot tree minus `path`: what a commit of the snapshot holds once the file is
    /// removed. The path is dropped from the private index, so call it last;
    /// [`WorkTreeSnapshot::tree`] is unchanged.
    pub fn without(&self, path: &str) -> Result<String> {
        self.run(&["update-index", "--force-remove", "--", path], None)?;
        self.write_tree()
    }

    /// Blob id of `bytes` (`git hash-object --stdin`; nothing is written).
    pub fn hash_object(&self, bytes: &[u8]) -> Result<String> {
        let out = self.run(&["hash-object", "--stdin"], Some(bytes))?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }
}

/// One `GIT_ALTERNATE_OBJECT_DIRECTORIES` entry: C-style quoted when the path would otherwise
/// be split or misread.
fn alternate_entry(objects: &Path) -> String {
    let raw = objects.to_string_lossy().into_owned();
    let separator = if cfg!(windows) { ';' } else { ':' };
    if raw.contains(separator) || raw.contains(['"', '\n']) || raw.starts_with('"') {
        let escaped = raw
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n");
        format!("\"{escaped}\"")
    } else {
        raw
    }
}

/// Paths of a `git diff-tree -r -z --raw --no-renames` listing (`:<meta>\0<path>\0` entries),
/// in Git's byte order. A path that is not valid UTF-8 is an error: it cannot be represented
/// in the JSON report or matched against globs without substitution.
pub(super) fn raw_diff_paths(raw: &[u8]) -> Result<Vec<String>> {
    let malformed = |message: &str| Error::Git {
        command: "git diff-tree".to_string(),
        message: message.to_string(),
    };
    let mut parts = raw.split(|b| *b == 0).filter(|part| !part.is_empty());
    let mut paths = Vec::new();
    while let Some(meta) = parts.next() {
        if !meta.starts_with(b":") {
            return Err(malformed("unexpected raw diff entry"));
        }
        let Some(path) = parts.next() else {
            return Err(malformed("raw diff entry without a path"));
        };
        let path = String::from_utf8(path.to_vec()).map_err(|_| ReviewError::InvalidInput {
            message: format!(
                "changed path `{}` is not valid UTF-8 and cannot be reviewed",
                String::from_utf8_lossy(path)
            ),
        })?;
        paths.push(path);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_flag_parses_booleans_integers_bare_keys_and_last_value_wins() {
        assert!(!config_flag(b"", "core.splitindex"));
        assert!(config_flag(b"core.splitindex\0", "core.splitindex"));
        for truthy in ["true", "YES", " on ", "1", "-2"] {
            let list = format!("core.splitindex\n{truthy}\0");
            assert!(
                config_flag(list.as_bytes(), "core.splitindex"),
                "{truthy:?} must be true"
            );
        }
        for falsy in ["false", "No", " off ", "", "0", "not-a-bool"] {
            let list = format!("core.splitindex\n{falsy}\0");
            assert!(
                !config_flag(list.as_bytes(), "core.splitindex"),
                "{falsy:?} must be false"
            );
        }
        assert!(!config_flag(
            b"core.splitindex\ntrue\0core.splitindex\nfalse\0",
            "core.splitindex"
        ));
        assert!(config_flag(
            b"core.splitindex\n0\0core.splitindex\n1\0",
            "core.splitindex"
        ));
    }

    #[test]
    fn alternate_entry_quotes_separator_quotes_and_newlines() {
        assert_eq!(
            alternate_entry(Path::new("/tmp/repo/objects")),
            "/tmp/repo/objects"
        );
        let sep = if cfg!(windows) { ';' } else { ':' };
        let with_sep = format!("/tmp/a{sep}b/objects");
        assert_eq!(
            alternate_entry(Path::new(&with_sep)),
            format!("\"{with_sep}\"")
        );
        assert_eq!(
            alternate_entry(Path::new("/tmp/a\"b/objects")),
            "\"/tmp/a\\\"b/objects\""
        );
        assert_eq!(
            alternate_entry(Path::new("/tmp/a\nb/objects")),
            "\"/tmp/a\\nb/objects\""
        );
    }

    #[test]
    fn raw_diff_paths_are_parsed_in_order_and_non_utf8_is_rejected() {
        let meta = b":100644 100644 aaaa bbbb M";
        let mut raw = Vec::new();
        for path in [&b"a b.rs"[..], &b"dir/back\\slash"[..], &b"z.rs"[..]] {
            raw.extend_from_slice(meta);
            raw.push(0);
            raw.extend_from_slice(path);
            raw.push(0);
        }
        assert_eq!(
            raw_diff_paths(&raw).ok(),
            Some(vec![
                "a b.rs".to_string(),
                "dir/back\\slash".to_string(),
                "z.rs".to_string()
            ])
        );
        assert_eq!(raw_diff_paths(&[]).ok(), Some(Vec::new()));

        let mut bad = meta.to_vec();
        bad.push(0);
        bad.extend_from_slice(b"bad\xff.rs");
        bad.push(0);
        assert!(matches!(
            raw_diff_paths(&bad),
            Err(Error::Review(ReviewError::InvalidInput { .. }))
        ));
        // Truncated or malformed listings are Git errors, never silently accepted.
        assert!(matches!(
            raw_diff_paths(b":100644 M\0"),
            Err(Error::Git { .. })
        ));
        assert!(matches!(
            raw_diff_paths(b"junk\0x\0"),
            Err(Error::Git { .. })
        ));
    }
}
