use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Error, Result};

/// `true` iff `trailer` matches `^[A-Za-z0-9][A-Za-z0-9-]*$`.
pub fn is_valid_trailer_token(trailer: &str) -> bool {
    let mut chars = trailer.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Invalid base-ref syntax detected by [`validate_base_ref`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InvalidBaseRef {
    pub(crate) base: String,
}

impl InvalidBaseRef {
    /// Format the invalid-base diagnostic with the caller's historical wording (`kind` = `"gate"`
    /// or `"review"`).
    pub(crate) fn message(&self, kind: &str) -> String {
        format!(
            "invalid {kind} base ref `{}`: must be non-empty, not start with `-` or `~`, and contain only `[A-Za-z0-9._/@~-]`",
            self.base
        )
    }
}

/// Validate a base ref name: non-empty, does not start with `-` or `~` (a leading `~` would
/// undergo shell tilde expansion; embedded tildes such as `HEAD~1` stay literal and are
/// allowed), and contains only `[A-Za-z0-9._/@~-]`.
pub(crate) fn validate_base_ref(base: &str) -> std::result::Result<(), InvalidBaseRef> {
    let valid = !base.is_empty()
        && !base.starts_with('-')
        && !base.starts_with('~')
        && base.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'@' | b'-' | b'~')
        });
    if valid {
        Ok(())
    } else {
        Err(InvalidBaseRef {
            base: base.to_string(),
        })
    }
}

/// Shell-quote `value` for safe interpolation into copy-pasteable hints, leaving already-safe
/// tokens unchanged.
pub(crate) fn shell_quote(value: &str) -> String {
    let is_safe = !value.is_empty()
        && !value.starts_with('=')
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'.' | b'_' | b'/' | b'@' | b'+' | b'=' | b':' | b',' | b'-'
                )
        });
    if is_safe {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

static NEXT_SNAPSHOT_DIR: AtomicU64 = AtomicU64::new(0);

/// A private directory under the OS temp dir, removed (recursively) on drop. The guard exists
/// only once this process created the directory, so it never deletes something it does not own.
struct PrivateDir {
    path: PathBuf,
}

/// Directory builder for the private snapshot directory: mode `0700` on Unix; on Windows
/// the directory inherits the temp directory's ACLs.
#[cfg(unix)]
fn private_dir_builder() -> fs::DirBuilder {
    let mut builder = fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
}

#[cfg(not(unix))]
fn private_dir_builder() -> fs::DirBuilder {
    fs::DirBuilder::new()
}

impl PrivateDir {
    fn create() -> Result<Self> {
        Self::create_in(&std::env::temp_dir())
    }

    fn create_in(base: &Path) -> Result<Self> {
        loop {
            let seq = NEXT_SNAPSHOT_DIR.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("kalibr-review-snap-{}-{seq}", std::process::id()));
            match private_dir_builder().create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(Error::WriteFile { path, source }),
            }
        }
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// A private scratch directory under the OS temp dir (mode `0700` on Unix), removed on drop.
pub struct ScratchDir(PrivateDir);

impl ScratchDir {
    pub fn create() -> Result<Self> {
        PrivateDir::create().map(Self)
    }

    pub fn path(&self) -> &Path {
        &self.0.path
    }
}

/// Fails with [`Error::UnsupportedRepoState`] when the OS temp directory lies inside the
/// working tree rooted at `repo_root`: the private snapshot directory would then be part of
/// the tree being snapshotted. Pure filesystem check, no Git process is spawned.
pub fn ensure_temp_dir_outside_worktree(repo_root: &Path) -> Result<()> {
    let temp = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let root = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    if temp.starts_with(&root) {
        return Err(Error::UnsupportedRepoState {
            reason: format!(
                "the temporary directory `{}` is inside the working tree `{}`; set TMPDIR (TEMP/TMP on Windows) to a directory outside the repository",
                temp.display(),
                root.display()
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_valid_trailer_token_accepts_and_rejects_expected_tokens() {
        for ok in ["Work-Item", "Closes-Item2", "A", "x-1-y"] {
            assert!(is_valid_trailer_token(ok), "{ok:?} should be valid");
        }
        for bad in [
            "Work-Item)%nGHOST%n",
            "",
            "-Work",
            "Work_Item",
            "Work Item",
            "Work-Item:",
            "Wörk",
        ] {
            assert!(!is_valid_trailer_token(bad), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn validate_base_accepts_and_rejects_expected_refs() {
        assert_eq!(validate_base_ref("main"), Ok(()));
        assert_eq!(validate_base_ref("HEAD~1"), Ok(()));
        assert_eq!(validate_base_ref("origin/feat_1.2-rc@head"), Ok(()));
        for bad in ["~/example", "~", "", "-main", "main; rm -rf /", "main$(id)"] {
            let err = validate_base_ref(bad);
            assert_eq!(
                err,
                Err(InvalidBaseRef {
                    base: bad.to_string()
                }),
                "{bad:?}"
            );
            let msg = err.err().map(|e| e.message("gate")).unwrap_or_default();
            assert_eq!(
                msg,
                format!(
                    "invalid gate base ref `{bad}`: must be non-empty, not start with `-` or `~`, and contain only `[A-Za-z0-9._/@~-]`"
                )
            );
        }
    }

    #[test]
    fn shell_quote_leaves_safe_names_unchanged_and_quotes_metacharacters() {
        assert_eq!(shell_quote("feat/delivered"), "feat/delivered");
        assert_eq!(
            shell_quote("/tmp/repo-1_2.3@a+b=c:d,e"),
            "/tmp/repo-1_2.3@a+b=c:d,e"
        );
        assert_eq!(shell_quote("=ls"), "'=ls'");
        assert_eq!(shell_quote("a=b"), "a=b");
        assert_eq!(shell_quote("feat;echo"), "'feat;echo'");
        assert_eq!(shell_quote("/tmp/my worktree"), "'/tmp/my worktree'");
        assert_eq!(shell_quote("it's/a'branch"), "'it'\\''s/a'\\''branch'");
        assert_eq!(shell_quote("/tmp/wt\nline2"), "'/tmp/wt\nline2'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn scratch_dir_retries_already_exists_errors_on_missing_parent_and_cleans_up_on_drop() {
        let outer = match ScratchDir::create() {
            Ok(dir) => dir,
            Err(err) => panic!("ScratchDir::create failed: {err}"),
        };
        let outer_path = outer.path().to_path_buf();
        assert!(outer_path.is_dir());

        // Pre-occupy the exact next candidate path to force AlreadyExists retry.
        let next_seq = NEXT_SNAPSHOT_DIR.load(Ordering::Relaxed);
        let colliding = outer_path.join(format!(
            "kalibr-review-snap-{}-{next_seq}",
            std::process::id()
        ));
        assert!(fs::create_dir(&colliding).is_ok());

        let inner = match PrivateDir::create_in(&outer_path) {
            Ok(dir) => dir,
            Err(err) => panic!("PrivateDir::create_in should retry past collision: {err}"),
        };
        assert_ne!(inner.path, colliding);
        assert!(inner.path.is_dir());

        // A missing parent directory is not AlreadyExists and must return Error::WriteFile.
        let missing_parent = outer_path.join("does-not-exist");
        assert!(matches!(
            PrivateDir::create_in(&missing_parent),
            Err(Error::WriteFile { .. })
        ));

        let inner_path = inner.path.clone();
        drop(inner);
        assert!(!inner_path.exists());

        drop(outer);
        assert!(!outer_path.exists());
    }
}
