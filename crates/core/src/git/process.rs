use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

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

/// The `-c` arguments the review snapshot uses so that no configured program runs while Git
/// reads the index: `core.hooksPath=<hooks_dir>` (point it at an empty directory),
/// `core.fsmonitor=false` and `core.untrackedCache=false`. Shared so every kalibr component that
/// inspects a repository is inert in exactly the same way.
pub fn inert_git_config(hooks_dir: &Path) -> Vec<String> {
    vec![
        "-c".to_string(),
        format!("core.hooksPath={}", hooks_dir.display()),
        "-c".to_string(),
        "core.fsmonitor=false".to_string(),
        "-c".to_string(),
        "core.untrackedCache=false".to_string(),
    ]
}

/// The `xcrun` shim macOS installs as `/usr/bin/git`.
const MACOS_GIT_SHIM: &str = "/usr/bin/git";

/// Bound on the one-time `git --exec-path` probe behind [`git_program`].
const EXEC_PATH_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The `git` executable every spawn runs, resolved once per process. On macOS `/usr/bin/git` is
/// an `xcrun` shim that execs the developer-tools Git, roughly doubling the cost of each call;
/// when `PATH` resolves `git` to that shim, `<git --exec-path>/git` is the same Git without it.
/// In every other case (another `git` first on `PATH`, such as a user wrapper or Homebrew, a
/// probe that fails or exceeds its bound, a missing exec-path binary, any other OS) it is plain
/// `git` from `PATH`: Git for Windows' `cmd/git.exe` wrapper sets up `PATH` for its helpers and
/// must not be bypassed.
pub fn git_program() -> &'static OsStr {
    static PROGRAM: OnceLock<OsString> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        let plain = OsString::from("git");
        let first_on_path = std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("git"))
                .find(|candidate| candidate.is_file())
        });
        if !cfg!(target_os = "macos") || first_on_path.as_deref() != Some(Path::new(MACOS_GIT_SHIM))
        {
            return plain;
        }
        let mut cmd = Command::new(MACOS_GIT_SHIM);
        scrub_git_env(&mut cmd);
        cmd.arg("--exec-path")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let Ok(child) = cmd.spawn() else {
            return plain;
        };
        let Ok(out) = wait_for_git(child, "git --exec-path", Some(EXEC_PATH_PROBE_TIMEOUT)) else {
            return plain;
        };
        let exec_path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let resolved = Path::new(&exec_path).join("git");
        if out.status.success() && !exec_path.is_empty() && resolved.is_file() {
            resolved.into_os_string()
        } else {
            plain
        }
    })
}

/// Single private spawn core for every `git` subprocess in `kalibr-core`: `stdin` is piped from a
/// helper thread when given (null otherwise), and `timeout` bounds the wall-clock wait.
fn spawn_git<V: AsRef<OsStr>>(
    repo_root: Option<&Path>,
    config: &[String],
    args: &[&str],
    env: &[(&str, V)],
    stdin: Option<&[u8]>,
    timeout: Option<Duration>,
) -> Result<Output> {
    let command = format!("git {}", args.join(" "));
    let mut cmd = Command::new(git_program());
    scrub_git_env(&mut cmd);
    for (key, value) in env {
        cmd.env(key, value);
    }
    if let Some(root) = repo_root {
        cmd.arg("-C").arg(root);
    }
    cmd.args(config).args(args);
    let spawn_error = |source: std::io::Error| Error::Git {
        command: command.clone(),
        message: format!("failed to spawn git: {source}"),
    };
    if stdin.is_none() && timeout.is_none() {
        // `output()` gives the child a null stdin and drains both pipes.
        return cmd.output().map_err(spawn_error);
    }
    let stdin_mode = if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    cmd.stdin(stdin_mode)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(spawn_error)?;

    let Some((bytes, pipe)) = stdin.zip(child.stdin.take()) else {
        return wait_for_git(child, &command, timeout);
    };
    // Feed stdin from a scoped thread while this thread drains stdout and stderr: a request
    // stream larger than the stdin pipe buffer would otherwise block `git cat-file --batch`
    // on a full stdout pipe while we are still blocked writing (deadlock).
    std::thread::scope(|scope| {
        let writer = std::thread::Builder::new()
            .name("kalibr-git-stdin".to_string())
            .spawn_scoped(scope, move || {
                let mut pipe = pipe;
                pipe.write_all(bytes)
            });
        let writer = match writer {
            Ok(writer) => writer,
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Git {
                    command,
                    message: format!("failed to spawn git stdin writer thread: {source}"),
                });
            }
        };
        let output = wait_for_git(child, &command, timeout);
        // A broken pipe means git exited early; its exit status carries the real failure.
        match writer.join() {
            Ok(Err(source)) if source.kind() != ErrorKind::BrokenPipe => Err(Error::Git {
                command,
                message: format!("failed to write to git stdin: {source}"),
            }),
            Err(_) => Err(Error::Git {
                command,
                message: "git stdin writer thread panicked".to_string(),
            }),
            _ => output,
        }
    })
}

fn wait_for_git(child: Child, command: &str, timeout: Option<Duration>) -> Result<Output> {
    match timeout {
        Some(limit) => wait_with_timeout(child, command, limit),
        None => child.wait_with_output().map_err(|source| Error::Git {
            command: command.to_string(),
            message: format!("failed to wait for git: {source}"),
        }),
    }
}

enum PipeStream {
    Stdout,
    Stderr,
}

fn spawn_pipe_reader(
    name: &str,
    pipe: Option<impl Read + Send + 'static>,
    stream: PipeStream,
    tx: mpsc::Sender<(PipeStream, Vec<u8>)>,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut reader) = pipe {
                let _ = reader.read_to_end(&mut buf);
            }
            let _ = tx.send((stream, buf));
        })
        .map(|_| ())
}

fn wait_with_timeout(mut child: Child, command: &str, timeout: Duration) -> Result<Output> {
    let (tx, rx) = mpsc::channel();
    if let Err(err) = spawn_pipe_reader(
        "kalibr-git-stdout",
        child.stdout.take(),
        PipeStream::Stdout,
        tx.clone(),
    ) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::Git {
            command: command.to_string(),
            message: format!("failed to spawn git stdout reader thread: {err}"),
        });
    }
    if let Err(err) = spawn_pipe_reader(
        "kalibr-git-stderr",
        child.stderr.take(),
        PipeStream::Stderr,
        tx,
    ) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::Git {
            command: command.to_string(),
            message: format!("failed to spawn git stderr reader thread: {err}"),
        });
    }

    let deadline = Instant::now() + timeout;
    let mut poll_interval = Duration::from_millis(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Git {
                        command: command.to_string(),
                        message: format!("timed out after {} ms", timeout.as_millis()),
                    });
                }
                std::thread::sleep(poll_interval.min(deadline - now));
                poll_interval = (poll_interval * 2).min(Duration::from_millis(25));
            }
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Git {
                    command: command.to_string(),
                    message: format!("failed to wait for git: {source}"),
                });
            }
        }
    };

    let mut stdout = None;
    let mut stderr = None;
    while stdout.is_none() || stderr.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok((PipeStream::Stdout, buf)) => stdout = Some(buf),
            Ok((PipeStream::Stderr, buf)) => stderr = Some(buf),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(Error::Git {
                    command: command.to_string(),
                    message: format!("timed out after {} ms", timeout.as_millis()),
                });
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    Ok(Output {
        status,
        stdout: stdout.unwrap_or_default(),
        stderr: stderr.unwrap_or_default(),
    })
}

fn require_success(args: &[&str], output: Output) -> Result<Vec<u8>> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        return Err(Error::Git {
            command: format!("git {}", args.join(" ")),
            message: if message.is_empty() {
                format!("exited with {}", output.status)
            } else {
                message.to_string()
            },
        });
    }
    Ok(output.stdout)
}

/// Spawn `git -C <repo_root> <config> <args>` (`config` is a list of `-c key=value` arguments,
/// kept out of error messages) with `env` applied *after* the environment scrub, optionally
/// feeding `stdin`, and return raw stdout.
pub(crate) fn run_git(
    repo_root: &Path,
    config: &[String],
    args: &[&str],
    env: &[(&str, &OsStr)],
    stdin: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let output = spawn_git(Some(repo_root), config, args, env, stdin, None)?;
    require_success(args, output)
}

/// Run `git -C <repo_root> <args>` and return stdout.
/// Fails with `Error::Git` on spawn failure or non-zero exit (stderr trimmed in the message).
pub fn git_output(repo_root: &Path, args: &[&str]) -> Result<String> {
    let stdout = run_git(repo_root, &[], args, &[], None)?;
    Ok(String::from_utf8_lossy(&stdout).into_owned())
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

impl From<Output> for GitRun {
    fn from(output: Output) -> Self {
        Self {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

/// Run `git -C <repo_root> <args>` with `env` applied after the environment scrub and a null
/// stdin. A non-zero exit is data (`Ok`), because callers such as `merge-base --is-ancestor` or
/// `git commit` branch on it; only a spawn failure is an `Error::Git`.
pub fn git_run(repo_root: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<GitRun> {
    spawn_git(Some(repo_root), &[], args, env, None, None).map(GitRun::from)
}

/// Run `git` (with `-C <repo_root>` when provided) with `env` applied after the environment scrub,
/// null stdin, and a wall-clock `timeout`. On timeout, kills the child and returns `Error::Git`.
pub fn git_run_with_timeout(
    repo_root: Option<&Path>,
    args: &[&str],
    env: &[(&str, &str)],
    timeout: Duration,
) -> Result<GitRun> {
    spawn_git(repo_root, &[], args, env, None, Some(timeout)).map(GitRun::from)
}

#[cfg(test)]
mod tests {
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
