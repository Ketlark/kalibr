use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::Result;
use crate::gate::tail::{TailBuffer, read_tail_into, snapshot_tail};
use crate::gate::{GateError, GateItem, GateOutput, GateReport, expand_command};

pub const DRAIN_GRACE: Duration = Duration::from_secs(2);

const ENV_WORK_ITEM: &str = "KALIBR_WORK_ITEM";
const ENV_WORK_ITEM_PATH: &str = "KALIBR_WORK_ITEM_PATH";

/// Run `[gate].command` from `repo_root` with `{{base}}` = `base_override` or `config.base_branch`.
/// A failing gate is `Ok(report)` with `passed = false`, NOT an `Err`.
pub fn run_gate(
    repo_root: &Path,
    config: &ProjectConfig,
    base_override: Option<&str>,
    output: GateOutput,
) -> Result<GateReport> {
    run(repo_root, config, base_override, output, None, DRAIN_GRACE)
}

/// [`run_gate`] for `finish`: the gate process also gets `KALIBR_WORK_ITEM` and
/// `KALIBR_WORK_ITEM_PATH` (see [`GateItem`]).
pub fn run_gate_for_item(
    repo_root: &Path,
    config: &ProjectConfig,
    output: GateOutput,
    item: &GateItem,
) -> Result<GateReport> {
    run(repo_root, config, None, output, Some(item), DRAIN_GRACE)
}

/// Internal test seam for injecting a shorter pipe-drain grace period in integration tests.
/// Not part of the stable public API; production callers must use [`run_gate`].
#[doc(hidden)]
pub fn run_gate_with_grace(
    repo_root: &Path,
    config: &ProjectConfig,
    base_override: Option<&str>,
    output: GateOutput,
    drain_grace: Duration,
) -> Result<GateReport> {
    run(repo_root, config, base_override, output, None, drain_grace)
}

fn run(
    repo_root: &Path,
    config: &ProjectConfig,
    base_override: Option<&str>,
    output: GateOutput,
    item: Option<&GateItem>,
    drain_grace: Duration,
) -> Result<GateReport> {
    let Some(gate) = &config.gate else {
        return Err(GateError::NotConfigured {
            path: repo_root.join(CONFIG_FILE_NAME),
        }
        .into());
    };

    let base = base_override.unwrap_or(&config.base_branch);
    validate_gate_base(base)?;

    let command = expand_command(&gate.command, base);
    let mut cmd = shell_command(&command);
    crate::git::scrub_git_env(&mut cmd);
    cmd.current_dir(repo_root);
    // Always set or removed: a gate that is not delivering an item must not see the variables of
    // an enclosing `finish` (this repository's own gate runs tests that call `run_gate`).
    match item {
        Some(item) => {
            cmd.env(ENV_WORK_ITEM, &item.id);
            cmd.env(ENV_WORK_ITEM_PATH, &item.path);
        }
        None => {
            cmd.env_remove(ENV_WORK_ITEM);
            cmd.env_remove(ENV_WORK_ITEM_PATH);
        }
    }

    match output {
        GateOutput::Inherit => {
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        }
        GateOutput::Capture { .. } => {
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        }
    }

    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|source| GateError::Spawn {
        command: command.clone(),
        source,
    })?;

    let (status, stdout_tail, stdout_truncated, stderr_tail, stderr_truncated) = match output {
        GateOutput::Inherit => {
            let status = wait_gate(&mut child)?;
            (status, String::new(), false, String::new(), false)
        }
        GateOutput::Capture { tail_bytes } => capture_tails(&mut child, tail_bytes, drain_grace)?,
    };

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    Ok(GateReport {
        command,
        base: base.to_string(),
        passed: status.success(),
        exit_code: status.code(),
        duration_ms,
        stdout_tail,
        stderr_tail,
        stdout_truncated,
        stderr_truncated,
    })
}

/// Outcome of a repository command that is not the gate (`[commit].message_check`): the keys
/// of [`GateReport`] without `base`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandReport {
    pub command: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// Run `command` from `repo_root` the way the gate runs its own (same shell, same Git
/// environment scrub), with `stdin` as its standard input. A command that exits non-zero is
/// `Ok(report)` with `passed = false`, NOT an `Err`; a command that ignores its input is fine.
pub fn run_shell_with_stdin(
    repo_root: &Path,
    command: &str,
    stdin: &str,
    output: GateOutput,
) -> Result<CommandReport> {
    let mut cmd = shell_command(command);
    crate::git::scrub_git_env(&mut cmd);
    cmd.current_dir(repo_root);
    cmd.stdin(Stdio::piped());
    match output {
        GateOutput::Inherit => {
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        }
        GateOutput::Capture { .. } => {
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        }
    }

    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|source| GateError::Spawn {
        command: command.to_string(),
        source,
    })?;
    // A thread, so that a command that never reads its input cannot block on a full pipe; a
    // write error only means the command stopped reading.
    if let Some(mut pipe) = child.stdin.take() {
        let bytes = stdin.as_bytes().to_vec();
        std::thread::Builder::new()
            .name("kalibr-command-stdin".to_string())
            .spawn(move || {
                let _ = pipe.write_all(&bytes);
            })
            .map_err(|err| GateError::Io {
                message: format!("failed spawning the stdin writer thread: {err}"),
            })?;
    }

    let (status, stdout_tail, stdout_truncated, stderr_tail, stderr_truncated) = match output {
        GateOutput::Inherit => {
            let status = wait_gate(&mut child)?;
            (status, String::new(), false, String::new(), false)
        }
        GateOutput::Capture { tail_bytes } => capture_tails(&mut child, tail_bytes, DRAIN_GRACE)?,
    };
    Ok(CommandReport {
        command: command.to_string(),
        passed: status.success(),
        exit_code: status.code(),
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        stdout_tail,
        stderr_tail,
        stdout_truncated,
        stderr_truncated,
    })
}

#[derive(Clone, Copy)]
enum StreamKind {
    Stdout,
    Stderr,
}

impl StreamKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

fn wait_gate(child: &mut Child) -> Result<ExitStatus> {
    child.wait().map_err(|err| {
        GateError::Io {
            message: format!("failed waiting for gate process: {err}"),
        }
        .into()
    })
}

/// Drain the child's piped stdout/stderr into bounded tail buffers on reader threads, wait for
/// the child, then give the readers `drain_grace` to finish (a background grandchild holding the
/// pipes open must not hang the gate). Returns `(status, stdout_tail, stdout_truncated,
/// stderr_tail, stderr_truncated)`; a stream that did not finish draining counts as truncated.
fn capture_tails(
    child: &mut Child,
    tail_bytes: usize,
    drain_grace: Duration,
) -> Result<(ExitStatus, String, bool, String, bool)> {
    let missing = |name: &str| GateError::Io {
        message: format!("missing captured {name} pipe"),
    };
    let stdout = child.stdout.take().ok_or_else(|| missing("stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| missing("stderr"))?;

    let (tx, rx) = mpsc::channel();
    let stdout_buf = Arc::new(Mutex::new(TailBuffer::new(tail_bytes)));
    let stderr_buf = Arc::new(Mutex::new(TailBuffer::new(tail_bytes)));
    let spawn_reader =
        |kind: StreamKind, pipe: Box<dyn Read + Send>, buf: &Arc<Mutex<TailBuffer>>| {
            let (buf, tx) = (Arc::clone(buf), tx.clone());
            std::thread::Builder::new()
                .name(format!("kalibr-gate-{}", kind.name()))
                .spawn(move || {
                    let _ = tx.send((kind, read_tail_into(pipe, &buf)));
                })
                .map(|_| ())
                .map_err(|err| GateError::Io {
                    message: format!("failed spawning {} reader thread: {err}", kind.name()),
                })
        };
    let spawned = spawn_reader(StreamKind::Stdout, Box::new(stdout), &stdout_buf)
        .and_then(|()| spawn_reader(StreamKind::Stderr, Box::new(stderr), &stderr_buf));
    drop(tx);
    if let Err(err) = spawned {
        let _ = child.kill();
        let _ = child.wait();
        return Err(err.into());
    }

    // Wait for the direct child first, then bound the drain.
    let status = wait_gate(child)?;

    let deadline = Instant::now() + drain_grace;
    let (mut stdout_done, mut stderr_done) = (false, false);
    while !(stdout_done && stderr_done) {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let Ok((kind, res)) = rx.recv_timeout(remaining) else {
            break;
        };
        match kind {
            StreamKind::Stdout => stdout_done = true,
            StreamKind::Stderr => stderr_done = true,
        }
        if let Err(err) = res {
            return Err(GateError::Io {
                message: format!("failed reading gate {}: {err}", kind.name()),
            }
            .into());
        }
    }

    let (stdout_tail, stdout_cut) = snapshot_tail(&stdout_buf, "stdout")?;
    let (stderr_tail, stderr_cut) = snapshot_tail(&stderr_buf, "stderr")?;
    Ok((
        status,
        stdout_tail,
        stdout_cut || !stdout_done,
        stderr_tail,
        stderr_cut || !stderr_done,
    ))
}

fn validate_gate_base(base: &str) -> Result<()> {
    crate::git::validate_base_ref(base).map_err(|err| GateError::InvalidBase { base: err.base })?;
    Ok(())
}

#[cfg(not(windows))]
fn shell_command(command: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(command);
    cmd
}

#[cfg(windows)]
fn shell_command(command: &str) -> Command {
    use std::os::windows::process::CommandExt;

    let mut cmd = Command::new("cmd");
    cmd.arg("/S").arg("/C").raw_arg(format!("\"{command}\""));
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_grace_constant_is_two_seconds() {
        assert_eq!(DRAIN_GRACE, Duration::from_secs(2));
    }

    #[test]
    fn validate_gate_base_maps_invalid_refs_to_gate_error() {
        use crate::error::Error;

        assert!(validate_gate_base("main").is_ok());
        assert!(validate_gate_base("HEAD~1").is_ok());
        assert!(validate_gate_base("origin/feat_1.2-rc@head").is_ok());
        for bad in ["~/example", "~", "", "-main", "main; rm -rf /", "main$(id)"] {
            let err = validate_gate_base(bad);
            assert!(
                matches!(err, Err(Error::Gate(GateError::InvalidBase { ref base })) if base == bad),
                "{bad:?}: got {err:?}"
            );
            assert_eq!(
                err.err().map(|e| e.to_string()).unwrap_or_default(),
                format!(
                    "invalid gate base ref `{bad}`: must be non-empty, not start with `-` or `~`, and contain only `[A-Za-z0-9._/@~-]`"
                )
            );
        }
    }
}
