use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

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
        let is_indexed_override = name.to_str().is_some_and(|n| {
            n.starts_with("GIT_CONFIG_KEY_") || n.starts_with("GIT_CONFIG_VALUE_")
        });
        if is_indexed_override {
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
    ensure_git_repo(repo_root)?;
    // `symbolic-ref -q` exits 1 (silently) when HEAD is detached.
    match git_output(repo_root, &["symbolic-ref", "-q", "HEAD"]) {
        Ok(out) => {
            let head_ref = out.trim();
            // Unlike `show-ref`, this still succeeds for a ref whose object is missing, so a
            // corrupt branch tip falls through to the commit check below instead of "unborn".
            if git_output(repo_root, &["rev-parse", "--verify", "--quiet", head_ref]).is_err() {
                return Ok(false);
            }
        }
        Err(Error::Git { .. }) => {}
        Err(other) => return Err(other),
    }
    // HEAD resolves to a ref (or is detached): the commit it names must be readable.
    git_output(
        repo_root,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )
    .map_err(|err| match err {
        Error::Git { command, message } => Error::Git {
            command,
            message: if message.starts_with("exited with") {
                "HEAD does not resolve to a readable commit".to_string()
            } else {
                message
            },
        },
        other => other,
    })?;
    Ok(true)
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
