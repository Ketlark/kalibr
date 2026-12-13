use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::Result;
use crate::gate::tail::{TailBuffer, read_tail_into, snapshot_tail};
use crate::gate::{GateError, GateOutput, GateReport, expand_command};

pub const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Run `[gate].command` from `repo_root` with `{{base}}` = `base_override` or `config.base_branch`.
/// A failing gate is `Ok(report)` with `passed = false`, NOT an `Err`.
pub fn run_gate(
    repo_root: &Path,
    config: &ProjectConfig,
    base_override: Option<&str>,
    output: GateOutput,
) -> Result<GateReport> {
    run_gate_with_grace(repo_root, config, base_override, output, DRAIN_GRACE)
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
            let status = child.wait().map_err(|err| GateError::Io {
                message: format!("failed waiting for gate process: {err}"),
            })?;
            (status, String::new(), false, String::new(), false)
        }
        GateOutput::Capture { tail_bytes } => {
            let stdout = child.stdout.take().ok_or_else(|| GateError::Io {
                message: "missing captured stdout pipe".to_string(),
            })?;
            let stderr = child.stderr.take().ok_or_else(|| GateError::Io {
                message: "missing captured stderr pipe".to_string(),
            })?;

            let stdout_buf = Arc::new(Mutex::new(TailBuffer::new(tail_bytes)));
            let stderr_buf = Arc::new(Mutex::new(TailBuffer::new(tail_bytes)));
            let (tx, rx) = mpsc::channel();

            let stdout_buf_reader = Arc::clone(&stdout_buf);
            let tx_out = tx.clone();
            if let Err(err) = std::thread::Builder::new()
                .name("kalibr-gate-stdout".to_string())
                .spawn(move || {
                    let res = read_tail_into(stdout, &stdout_buf_reader);
                    let _ = tx_out.send((StreamKind::Stdout, res));
                })
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GateError::Io {
                    message: format!("failed spawning stdout reader thread: {err}"),
                }
                .into());
            }

            let stderr_buf_reader = Arc::clone(&stderr_buf);
            if let Err(err) = std::thread::Builder::new()
                .name("kalibr-gate-stderr".to_string())
                .spawn(move || {
                    let res = read_tail_into(stderr, &stderr_buf_reader);
                    let _ = tx.send((StreamKind::Stderr, res));
                })
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GateError::Io {
                    message: format!("failed spawning stderr reader thread: {err}"),
                }
                .into());
            }

            // Wait for the direct child process first so a background grandchild that
            // inherited stdout/stderr does not hang Capture mode indefinitely.
            let status = child.wait().map_err(|err| GateError::Io {
                message: format!("failed waiting for gate process: {err}"),
            })?;

            let deadline = Instant::now() + drain_grace;
            let mut stdout_done = false;
            let mut stderr_done = false;
            while !(stdout_done && stderr_done) {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                match rx.recv_timeout(remaining) {
                    Ok((StreamKind::Stdout, res)) => {
                        stdout_done = true;
                        if let Err(err) = res {
                            return Err(GateError::Io {
                                message: format!("failed reading gate stdout: {err}"),
                            }
                            .into());
                        }
                    }
                    Ok((StreamKind::Stderr, res)) => {
                        stderr_done = true;
                        if let Err(err) = res {
                            return Err(GateError::Io {
                                message: format!("failed reading gate stderr: {err}"),
                            }
                            .into());
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout)
                    | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }

            let (stdout_tail, stdout_buf_truncated) = snapshot_tail(&stdout_buf, "stdout")?;
            let (stderr_tail, stderr_buf_truncated) = snapshot_tail(&stderr_buf, "stderr")?;
            let stdout_truncated = stdout_buf_truncated || !stdout_done;
            let stderr_truncated = stderr_buf_truncated || !stderr_done;

            (
                status,
                stdout_tail,
                stdout_truncated,
                stderr_tail,
                stderr_truncated,
            )
        }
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

enum StreamKind {
    Stdout,
    Stderr,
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
