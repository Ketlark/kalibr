use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::CONFIG_FILE_NAME;
use crate::error::{Error, Result};

/// Environment variables that select a repository or object store. They are removed from every
/// spawned `git` so that `-C <repo_root>` is authoritative even when the caller runs inside a
/// hook or a wrapper that exported them. User and global Git configuration stays intact.
pub const GIT_REPO_SELECTION_ENV: [&str; 10] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CEILING_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
];

/// Command-scoped configuration overrides that Git reads from the environment.
/// `GIT_CONFIG_KEY_<n>` / `GIT_CONFIG_VALUE_<n>` are matched by prefix.
pub const GIT_CONFIG_OVERRIDE_ENV: [&str; 3] =
    ["GIT_CONFIG", "GIT_CONFIG_COUNT", "GIT_CONFIG_PARAMETERS"];

/// `true` iff `name` is a `GIT_CONFIG_KEY_<n>` or `GIT_CONFIG_VALUE_<n>` env var.
fn is_indexed_git_config_var(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|n| n.starts_with("GIT_CONFIG_KEY_") || n.starts_with("GIT_CONFIG_VALUE_"))
}

/// Remove repository-selection variables and command-scoped config overrides from `cmd`.
/// User global and system configuration (`~/.gitconfig`, `/etc/gitconfig`) stays honoured.
pub fn scrub_git_env(cmd: &mut Command) {
    for var in GIT_REPO_SELECTION_ENV
        .iter()
        .chain(&GIT_CONFIG_OVERRIDE_ENV)
    {
        cmd.env_remove(var);
    }
    for (name, _) in std::env::vars_os() {
        if is_indexed_git_config_var(&name) {
            cmd.env_remove(name);
        }
    }
}

/// `true` iff `trailer` matches `^[A-Za-z0-9][A-Za-z0-9-]*$`.
pub fn is_valid_trailer_token(trailer: &str) -> bool {
    let mut chars = trailer.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-')
}

#[cfg(test)]
mod trailer_tests {
    use super::is_valid_trailer_token;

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
}

/// Run `git -C <repo_root> <args>` and return stdout.
/// Fails with `Error::Git` on spawn failure or non-zero exit (stderr trimmed in the message).
pub fn git_output(repo_root: &Path, args: &[&str]) -> Result<String> {
    let command = format!("git {}", args.join(" "));
    let mut cmd = Command::new("git");
    scrub_git_env(&mut cmd);
    let output = cmd
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .output()
        .map_err(|source| Error::Git {
            command: command.clone(),
            message: format!("failed to spawn git: {source}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        return Err(Error::Git {
            command,
            message: if message.is_empty() {
                format!("exited with {}", output.status)
            } else {
                message.to_string()
            },
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Fails with `Error::Git` unless `repo_root` is inside a Git repository.
pub fn ensure_git_repo(repo_root: &Path) -> Result<()> {
    git_output(repo_root, &["rev-parse", "--git-dir"]).map(|_| ())
}

/// Canonical top-level of the worktree at `repo_root`, which must itself be that top-level
/// (a subdirectory is rejected). Works for linked worktrees, where `.git` is a file.
pub fn ensure_worktree_root(repo_root: &Path) -> Result<PathBuf> {
    let command = "git rev-parse --show-toplevel".to_string();
    let top = git_output(repo_root, &["rev-parse", "--show-toplevel"])?;
    let canonicalize = |path: &Path| {
        fs::canonicalize(path).map_err(|source| Error::Git {
            command: command.clone(),
            message: format!("cannot resolve `{}`: {source}", path.display()),
        })
    };
    let top = canonicalize(Path::new(top.trim_end_matches(['\n', '\r'])))?;
    let given = canonicalize(repo_root)?;
    if top != given {
        return Err(Error::Git {
            command,
            message: format!(
                "`{}` is not the repository top-level (`{}`)",
                repo_root.display(),
                top.display()
            ),
        });
    }
    Ok(top)
}

/// `false` only on an unborn `HEAD`: `HEAD` is a symbolic ref whose target ref does not exist.
/// Every other failure (not a repository, detached `HEAD` or branch tip pointing at a missing
/// object, ...) is an `Error::Git`.
pub fn head_exists(repo_root: &Path) -> Result<bool> {
    // `symbolic-ref -q` exits 1 (silently) when HEAD is detached; outside a repository it fails
    // too, and the commit check below reports that. Two processes on the common path.
    let head_ref = match git_output(repo_root, &["symbolic-ref", "-q", "HEAD"]) {
        Ok(out) => Some(out.trim().to_string()),
        Err(Error::Git { .. }) => None,
        Err(other) => return Err(other),
    };
    // HEAD resolves to a ref (or is detached): the commit it names must be readable.
    let commit = git_output(
        repo_root,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    );
    let Err(err) = commit else {
        return Ok(true);
    };
    // Unlike `show-ref`, this still succeeds for a ref whose object is missing, so a corrupt
    // branch tip is an error below and only a ref that does not exist is "unborn".
    if let Some(head_ref) = head_ref
        && git_output(repo_root, &["rev-parse", "--verify", "--quiet", &head_ref]).is_err()
    {
        return Ok(false);
    }
    Err(match err {
        Error::Git { command, message } => Error::Git {
            command,
            message: if message.starts_with("exited with") {
                "HEAD does not resolve to a readable commit".to_string()
            } else {
                message
            },
        },
        other => other,
    })
}

/// IDs carried by `<trailer>: <ID>` trailers on commits reachable from `HEAD`.
/// Empty on an unborn `HEAD`. `trailer` must match `^[A-Za-z0-9][A-Za-z0-9-]*$`.
pub fn delivered_ids(repo_root: &Path, trailer: &str) -> Result<BTreeSet<String>> {
    if !is_valid_trailer_token(trailer) {
        return Err(Error::InvalidConfig {
            path: repo_root.join(CONFIG_FILE_NAME),
            message: format!("`trailer` must match ^[A-Za-z0-9][A-Za-z0-9-]*$, got `{trailer}`"),
        });
    }
    if !head_exists(repo_root)? {
        return Ok(BTreeSet::new());
    }
    let format = format!("--format=%(trailers:key={trailer},valueonly,unfold)");
    // The trailing `--` keeps a file named `HEAD` from making the revision ambiguous.
    let out = git_output(repo_root, &["log", &format, "HEAD", "--"])?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// Spawn `git -C <repo_root> <config> <args>` (`config` is a list of `-c key=value` arguments,
/// kept out of error messages) with `env` applied *after* the environment scrub, optionally
/// feeding `stdin`, and return raw stdout.
fn run_git(
    repo_root: &Path,
    config: &[String],
    args: &[&str],
    env: &[(&str, &OsStr)],
    stdin: Option<&[u8]>,
) -> Result<Vec<u8>> {
    use std::io::{ErrorKind, Write};
    use std::process::Stdio;

    let command = format!("git {}", args.join(" "));
    let mut cmd = Command::new("git");
    scrub_git_env(&mut cmd);
    cmd.envs(env.iter().copied())
        .arg("-C")
        .arg(repo_root)
        .args(config)
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|source| Error::Git {
        command: command.clone(),
        message: format!("failed to spawn git: {source}"),
    })?;
    if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // Git only answers after reading all input, so writing first cannot deadlock. A broken
        // pipe means git exited early; its exit status below carries the real failure.
        if let Err(source) = pipe.write_all(bytes)
            && source.kind() != ErrorKind::BrokenPipe
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Git {
                command,
                message: format!("failed to write to git stdin: {source}"),
            });
        }
    }
    let output = child.wait_with_output().map_err(|source| Error::Git {
        command: command.clone(),
        message: format!("failed to wait for git: {source}"),
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        return Err(Error::Git {
            command,
            message: if message.is_empty() {
                format!("exited with {}", output.status)
            } else {
                message.to_string()
            },
        });
    }
    Ok(output.stdout)
}

/// Absolute locations of the Git storage a repository's checkout uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitPaths {
    /// Common Git directory, shared by the main checkout and every linked worktree.
    pub common_dir: PathBuf,
    /// This checkout's index file (it may not exist yet).
    pub index: PathBuf,
    /// Object database directory.
    pub objects: PathBuf,
}

/// Resolve [`GitPaths`] with a single `git rev-parse` (it does not read the index); relative
/// answers are taken against `repo_root`.
pub fn git_paths(repo_root: &Path) -> Result<GitPaths> {
    let out = git_output(
        repo_root,
        &[
            "rev-parse",
            "--git-common-dir",
            "--git-path",
            "index",
            "--git-path",
            "objects",
        ],
    )?;
    let absolute = |line: &str| {
        let path = PathBuf::from(line);
        if path.is_absolute() {
            path
        } else {
            repo_root.join(path)
        }
    };
    let mut lines = out.lines();
    let mut next = || {
        lines.next().map(absolute).ok_or_else(|| Error::Git {
            command: "git rev-parse --git-common-dir --git-path index --git-path objects"
                .to_string(),
            message: "unexpected output".to_string(),
        })
    };
    Ok(GitPaths {
        common_dir: next()?,
        index: next()?,
        objects: next()?,
    })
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

/// Fails with [`Error::UnsupportedRepoState`] when the OS temp directory lies inside the
/// working tree rooted at `repo_root`: the private snapshot directory would then be part of
/// the tree being snapshotted. Pure filesystem check, no Git process is spawned.
pub fn ensure_temp_dir_outside_worktree(repo_root: &Path) -> Result<()> {
    let temp = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let root = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    if temp.starts_with(&root) {
        return Err(unsupported(format!(
            "the temporary directory `{}` is inside the working tree `{}`; set TMPDIR (TEMP/TMP on Windows) to a directory outside the repository",
            temp.display(),
            root.display()
        )));
    }
    Ok(())
}

/// Fails with [`Error::UnsupportedRepoState`] for sparse checkout or `core.splitIndex`,
/// read from the repository configuration (which must not be overridden here).
fn ensure_config_supported(repo_root: &Path) -> Result<()> {
    let config = git_output_bytes(repo_root, &["config", "--list", "--null"])?;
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

/// `-c` arguments that keep a Git process that reads the index from running a configured
/// fsmonitor hook or hook scripts, or from writing the untracked cache.
fn inert_config(hooks_dir: &Path) -> Vec<String> {
    vec![
        "-c".to_string(),
        format!("core.hooksPath={}", hooks_dir.display()),
        "-c".to_string(),
        "core.fsmonitor=false".to_string(),
        "-c".to_string(),
        "core.untrackedCache=false".to_string(),
    ]
}

/// `git -C <repo_root> <args>` returning raw stdout, without any extra configuration.
fn git_output_bytes(repo_root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    run_git(repo_root, &[], args, &[], None)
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
    tree: String,
    // Declared last: removed after nothing else needs it.
    _dir: PrivateDir,
}

impl WorkTreeSnapshot {
    /// Fails with [`Error::UnsupportedRepoState`] for split-index, sparse-checkout and
    /// temp-dir-inside-worktree setups, and with [`Error::UnmergedIndex`] while the index has
    /// unresolved conflicts (`git add -A` would silently stage the conflicted files).
    pub fn capture(repo_root: &Path, paths: &GitPaths) -> Result<Self> {
        ensure_temp_dir_outside_worktree(repo_root)?;
        ensure_config_supported(repo_root)?;
        let dir = PrivateDir::create()?;
        let index = dir.path.join("index");
        let objects = dir.path.join("objects");
        let hooks = dir.path.join("hooks");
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
            &inert_config(&hooks),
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
        let mut config = inert_config(&hooks);
        config.extend(["-c".to_string(), "core.splitIndex=false".to_string()]);
        let mut snapshot = Self {
            repo_root: repo_root.to_path_buf(),
            index,
            objects,
            alternates: alternate_entry(&paths.objects),
            config,
            tree: String::new(),
            _dir: dir,
        };
        snapshot.normalize_index()?;
        snapshot.run(&["add", "-A", "--", "."], None)?;
        let tree = snapshot.run(&["write-tree"], None)?;
        snapshot.tree = String::from_utf8_lossy(&tree).trim().to_string();
        Ok(snapshot)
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
            return Err(Error::UnmergedIndex {
                paths: conflicted.into_iter().collect(),
            });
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
        run_git(
            &self.repo_root,
            &self.config,
            args,
            &[
                ("GIT_INDEX_FILE", self.index.as_os_str()),
                ("GIT_OBJECT_DIRECTORY", self.objects.as_os_str()),
                ("GIT_ALTERNATE_OBJECT_DIRECTORIES", self.alternates.as_ref()),
            ],
            stdin,
        )
    }

    /// Object id of the snapshot tree.
    pub fn tree_id(&self) -> &str {
        &self.tree
    }

    /// Raw `git diff-tree -r -z --raw --no-renames --no-abbrev <commit> <tree>` output: for
    /// each changed path, `:<old mode> <new mode> <old oid> <new oid> <status>\0<path>\0`.
    pub fn diff_tree_raw(&self, commit: &str) -> Result<Vec<u8>> {
        self.run(
            &[
                "diff-tree",
                "-r",
                "-z",
                "--raw",
                "--no-renames",
                "--no-abbrev",
                commit,
                &self.tree,
            ],
            None,
        )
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

/// Outcome of a `git` invocation that is allowed to exit non-zero (see [`git_run`]).
#[derive(Debug, Clone)]
pub struct GitRun {
    /// Exit code, `None` when the process was terminated by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl GitRun {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// Trimmed stderr, falling back to stdout, for human-readable failure messages.
    pub fn diagnostic(&self) -> String {
        let stderr = self.stderr.trim();
        let text = if stderr.is_empty() {
            self.stdout.trim()
        } else {
            stderr
        };
        if text.is_empty() {
            match self.code {
                Some(code) => format!("exited with code {code}"),
                None => "terminated by a signal".to_string(),
            }
        } else {
            text.to_string()
        }
    }
}

/// Run `git -C <repo_root> <args>` with `env` applied after the environment scrub and a null
/// stdin. A non-zero exit is data (`Ok`), because callers such as `merge-base --is-ancestor`
/// or `update-ref` branch on it; only a spawn failure is an `Error::Git`.
pub fn git_run(repo_root: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<GitRun> {
    git_run_stdin(repo_root, args, env, &[])
}

/// Like [`git_run`] but feeds `stdin` to the process (`update-ref --stdin`). The input is
/// small and written before the output is read, so there is no pipe deadlock.
pub fn git_run_stdin(
    repo_root: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    stdin: &[u8],
) -> Result<GitRun> {
    use std::io::Write;
    let failed = |what: &str, source: std::io::Error| Error::Git {
        command: format!("git {}", args.join(" ")),
        message: format!("{what}: {source}"),
    };
    let mut cmd = Command::new("git");
    scrub_git_env(&mut cmd);
    let mut child = cmd
        .envs(env.iter().copied())
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|source| failed("failed to spawn git", source))?;
    if let Some(mut pipe) = child.stdin.take() {
        // A process that exits early closes the pipe: its exit code is the answer.
        let _ = pipe.write_all(stdin);
    }
    let output = child
        .wait_with_output()
        .map_err(|source| failed("failed to wait for git", source))?;
    Ok(GitRun {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// The `-c` arguments the review snapshot uses so that no configured program runs while Git
/// reads the index: `core.hooksPath=<hooks_dir>` (point it at an empty directory),
/// `core.fsmonitor=false` and `core.untrackedCache=false`. Shared so every kalibr component that
/// inspects a repository is inert in exactly the same way.
pub fn inert_git_config(hooks_dir: &Path) -> Vec<String> {
    inert_config(hooks_dir)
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

#[cfg(test)]
mod unit_tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn is_indexed_git_config_var_matches_key_and_value_prefixes_only() {
        for matched in [
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_KEY_42",
            "GIT_CONFIG_VALUE_0",
            "GIT_CONFIG_VALUE_42",
        ] {
            assert!(
                is_indexed_git_config_var(OsStr::new(matched)),
                "{matched:?} must match"
            );
        }
        for ignored in [
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_KEY",
            "GIT_CONFIG_VALUE",
            "GIT_DIR",
            "PATH",
            "",
        ] {
            assert!(
                !is_indexed_git_config_var(OsStr::new(ignored)),
                "{ignored:?} must not match"
            );
        }
    }

    #[test]
    fn scrub_git_env_marks_repo_selection_and_config_override_vars_for_removal() {
        let mut cmd = Command::new("git");
        scrub_git_env(&mut cmd);
        let removed: BTreeMap<&OsStr, Option<&OsStr>> = cmd.get_envs().collect();
        for var in GIT_REPO_SELECTION_ENV
            .iter()
            .chain(&GIT_CONFIG_OVERRIDE_ENV)
        {
            assert_eq!(
                removed.get(OsStr::new(var)),
                Some(&None),
                "{var} must be explicitly removed"
            );
        }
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
    fn git_run_success_and_diagnostic_cover_stderr_stdout_exit_and_signal() {
        let ok = GitRun {
            code: Some(0),
            stdout: "ok".to_string(),
            stderr: String::new(),
        };
        assert!(ok.success());

        let from_stderr = GitRun {
            code: Some(1),
            stdout: "stdout msg".to_string(),
            stderr: "  fatal: oops \n".to_string(),
        };
        assert!(!from_stderr.success());
        assert_eq!(from_stderr.diagnostic(), "fatal: oops");

        let from_stdout = GitRun {
            code: Some(1),
            stdout: "  stdout fallback \n".to_string(),
            stderr: "   \n".to_string(),
        };
        assert_eq!(from_stdout.diagnostic(), "stdout fallback");

        let from_code = GitRun {
            code: Some(128),
            stdout: String::new(),
            stderr: String::new(),
        };
        assert_eq!(from_code.diagnostic(), "exited with code 128");

        let from_signal = GitRun {
            code: None,
            stdout: String::new(),
            stderr: String::new(),
        };
        assert_eq!(from_signal.diagnostic(), "terminated by a signal");
    }
}
