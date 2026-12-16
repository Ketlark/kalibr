use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::CONFIG_FILE_NAME;
use crate::error::{Error, Result};

/// Review-fact Git trailer keys written by `finish` when a current accepted receipt exists
/// and read back by `metrics`.
pub const IMPL_MODEL_TRAILER: &str = "Impl-Model";
pub const REVIEWER_MODEL_TRAILER: &str = "Reviewer-Model";
pub const REVIEW_ROUNDS_TRAILER: &str = "Review-Rounds";
pub const REVIEW_ISSUES_TRAILER: &str = "Review-Issues";
pub const IMPL_THINKING_TRAILER: &str = "Impl-Thinking";
pub const REVIEWER_THINKING_TRAILER: &str = "Reviewer-Thinking";
/// Written by `finish --waive-review` instead of the receipt's trailers: a required review that
/// was waived, with its reason.
pub const REVIEW_WAIVED_TRAILER: &str = "Review-Waived";
pub const REVIEW_TRAILERS: [&str; 7] = [
    IMPL_MODEL_TRAILER,
    REVIEWER_MODEL_TRAILER,
    REVIEW_ROUNDS_TRAILER,
    REVIEW_ISSUES_TRAILER,
    IMPL_THINKING_TRAILER,
    REVIEWER_THINKING_TRAILER,
    REVIEW_WAIVED_TRAILER,
];

/// `true` iff `trailer` matches `^[A-Za-z0-9][A-Za-z0-9-]*$`.
pub fn is_valid_trailer_token(trailer: &str) -> bool {
    let mut chars = trailer.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// [`Error::InvalidConfig`] (on the config file of `repo_root`) unless `trailer` is a valid
/// trailer token.
pub(crate) fn check_trailer_config(repo_root: &Path, trailer: &str) -> Result<()> {
    if is_valid_trailer_token(trailer) {
        return Ok(());
    }
    Err(Error::InvalidConfig {
        path: repo_root.join(CONFIG_FILE_NAME),
        message: format!("`trailer` must match ^[A-Za-z0-9][A-Za-z0-9-]*$, got `{trailer}`"),
    })
}

/// Why `reason` is unusable as a free-text reason recorded in a commit trailer or a work item
/// (`--waive-review`, `on_hold`), or `None` when it is one non-empty line without control
/// characters. `what` names the reason in the message.
pub(crate) fn line_reason_problem(what: &str, reason: &str) -> Option<String> {
    if reason.trim().is_empty() {
        return Some(format!("{what} is empty"));
    }
    if reason.chars().any(char::is_control) {
        return Some(format!(
            "{what} must be one line without control characters (no newline, tab, ...)"
        ));
    }
    None
}

/// Why `id` is unusable as a work-item ID / file stem, or `None` when valid.
/// Enforced identically on every OS: rejects empty/whitespace-padded IDs, trailing dots,
/// path separators, `:`, control chars, non-single-normal-component paths, and Windows
/// reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`).
pub(crate) fn work_item_id_problem(id: &str) -> Option<String> {
    if id.trim().is_empty() {
        return Some("work item `id` must not be empty".to_string());
    }
    if id.trim() != id {
        return Some(format!(
            "work item `id` `{id}` must not have leading or trailing whitespace"
        ));
    }
    if id.ends_with('.') {
        return Some(format!("work item id `{id}` must not end with a dot"));
    }
    if id.contains(['/', '\\', ':']) || id.chars().any(char::is_control) {
        return Some(format!("work item id `{id}` cannot be used as a file name"));
    }
    let mut components = Path::new(id).components();
    if !matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    ) {
        return Some(format!("work item id `{id}` cannot be used as a file name"));
    }
    let stem = id.split('.').next().unwrap_or(id);
    if is_windows_reserved_device_name(stem) {
        return Some(format!("work item id `{id}` uses a reserved device name"));
    }
    None
}

fn is_windows_reserved_device_name(stem: &str) -> bool {
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Refuse writing through an existing symlink (including a dangling symlink).
pub(crate) fn refuse_symlink_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(Error::InvalidConfig {
            path: path.to_path_buf(),
            message: "refusing to write through a symlink".to_string(),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::ReadFile {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Verify that every existing ancestor component of `relative_dir` under `repo_root` is a
/// directory (not a file) and does not resolve via symlink outside `top_level`.
pub(crate) fn check_existing_ancestors(
    repo_root: &Path,
    top_level: &Path,
    relative_dir: &Path,
) -> Result<()> {
    let mut prefix = PathBuf::new();
    for component in relative_dir.components() {
        prefix.push(component);
        let path = repo_root.join(&prefix);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(source) if source.kind() == ErrorKind::NotFound => return Ok(()),
            Err(source) => return Err(Error::ReadFile { path, source }),
        };
        if !meta.file_type().is_symlink() {
            if !meta.is_dir() {
                return Err(Error::ReadFile {
                    path,
                    source: std::io::Error::from(ErrorKind::NotADirectory),
                });
            }
            continue;
        }
        let resolved = fs::canonicalize(&path).map_err(|source| Error::ReadFile {
            path: path.clone(),
            source,
        })?;
        if !resolved.starts_with(top_level) {
            return Err(Error::InvalidConfig {
                path: repo_root.join(CONFIG_FILE_NAME),
                message: format!(
                    "`work_items_dir` component `{}` resolves to `{}`, outside the repository (`{}`)",
                    prefix.display(),
                    resolved.display(),
                    top_level.display()
                ),
            });
        }
    }
    Ok(())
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

static NEXT_SCRATCH_DIR: AtomicU64 = AtomicU64::new(0);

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

/// A private scratch directory under the OS temp dir (mode `0700` on Unix; on Windows it
/// inherits the temp directory's ACLs), removed recursively on drop. It exists only once this
/// process created the directory, so it never deletes something it does not own.
pub struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    pub fn create() -> Result<Self> {
        Self::create_in(&std::env::temp_dir())
    }

    fn create_in(base: &Path) -> Result<Self> {
        loop {
            let seq = NEXT_SCRATCH_DIR.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("kalibr-review-snap-{}-{seq}", std::process::id()));
            match private_dir_builder().create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(source) if source.kind() == ErrorKind::AlreadyExists => {}
                Err(source) => return Err(Error::WriteFile { path, source }),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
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
    fn work_item_id_problem_enforces_portable_and_windows_device_rules() {
        for ok in [
            "CORE-1",
            "CLI-INIT-ONBOARDING",
            "a.b",
            "item_2",
            "CONSOLE",
            "COM10",
            "LPT0",
        ] {
            assert_eq!(work_item_id_problem(ok), None, "{ok:?} must be accepted");
        }
        for bad in [
            "",
            "   ",
            " FEAT",
            "FEAT ",
            "FEAT.",
            ".",
            "..",
            "a/b",
            "a\\b",
            "a\0b",
            "a\nb",
            "a\x1fb",
            "a\x1eb",
            "C:FEAT",
            "foo:bar",
            "CON",
            "con",
            "prn.md",
            "Aux.txt",
            "NUL",
            "com1",
            "COM9.md",
            "lpt1",
            "LPT9.extra.md",
        ] {
            assert!(
                work_item_id_problem(bad).is_some(),
                "{bad:?} must be rejected"
            );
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
        let next_seq = NEXT_SCRATCH_DIR.load(Ordering::Relaxed);
        let colliding = outer_path.join(format!(
            "kalibr-review-snap-{}-{next_seq}",
            std::process::id()
        ));
        assert!(fs::create_dir(&colliding).is_ok());

        let inner = match ScratchDir::create_in(&outer_path) {
            Ok(dir) => dir,
            Err(err) => panic!("ScratchDir::create_in should retry past collision: {err}"),
        };
        assert_ne!(inner.path, colliding);
        assert!(inner.path.is_dir());

        // A missing parent directory is not AlreadyExists and must return Error::WriteFile.
        let missing_parent = outer_path.join("does-not-exist");
        assert!(matches!(
            ScratchDir::create_in(&missing_parent),
            Err(Error::WriteFile { .. })
        ));

        let inner_path = inner.path.clone();
        drop(inner);
        assert!(!inner_path.exists());

        drop(outer);
        assert!(!outer_path.exists());
    }
}
