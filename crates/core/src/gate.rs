use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::{CONFIG_FILE_NAME, ProjectConfig};
use crate::error::{Error, Result};

pub const DEFAULT_TAIL_BYTES: usize = 16 * 1024;
pub const DRAIN_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateOutput {
    /// Human mode: child inherits stdin/stdout/stderr (live streaming); tails stay empty.
    Inherit,
    /// JSON mode: null stdin; capture stdout/stderr, keeping only the last `tail_bytes` bytes of each.
    Capture { tail_bytes: usize },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GateReport {
    pub command: String,
    pub base: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// Replace every `{{base}}` occurrence.
pub fn expand_command(template: &str, base: &str) -> String {
    template.replace("{{base}}", base)
}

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
        return Err(Error::GateNotConfigured {
            path: repo_root.join(CONFIG_FILE_NAME),
        });
    };

    let base = base_override.unwrap_or(&config.base_branch);
    validate_base(base)?;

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
    let mut child = cmd.spawn().map_err(|source| Error::GateSpawn {
        command: command.clone(),
        source,
    })?;

    let (status, stdout_tail, stdout_truncated, stderr_tail, stderr_truncated) = match output {
        GateOutput::Inherit => {
            let status = child.wait().map_err(|err| Error::GateIo {
                message: format!("failed waiting for gate process: {err}"),
            })?;
            (status, String::new(), false, String::new(), false)
        }
        GateOutput::Capture { tail_bytes } => {
            let stdout = child.stdout.take().ok_or_else(|| Error::GateIo {
                message: "missing captured stdout pipe".to_string(),
            })?;
            let stderr = child.stderr.take().ok_or_else(|| Error::GateIo {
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
                return Err(Error::GateIo {
                    message: format!("failed spawning stdout reader thread: {err}"),
                });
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
                return Err(Error::GateIo {
                    message: format!("failed spawning stderr reader thread: {err}"),
                });
            }

            // Wait for the direct child process first so a background grandchild that
            // inherited stdout/stderr does not hang Capture mode indefinitely.
            let status = child.wait().map_err(|err| Error::GateIo {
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
                            return Err(Error::GateIo {
                                message: format!("failed reading gate stdout: {err}"),
                            });
                        }
                    }
                    Ok((StreamKind::Stderr, res)) => {
                        stderr_done = true;
                        if let Err(err) = res {
                            return Err(Error::GateIo {
                                message: format!("failed reading gate stderr: {err}"),
                            });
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

pub(crate) fn validate_base(base: &str) -> Result<()> {
    // A leading `~` would undergo shell tilde expansion (`~/x` -> `$HOME/x`); embedded
    // tildes such as `HEAD~1` stay literal and are allowed.
    let valid = !base.is_empty()
        && !base.starts_with('-')
        && !base.starts_with('~')
        && base.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'@' | b'-' | b'~')
        });
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidGateBase {
            base: base.to_string(),
        })
    }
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

fn read_tail_into<R: Read>(mut reader: R, tail: &Arc<Mutex<TailBuffer>>) -> std::io::Result<()> {
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                let Ok(mut guard) = tail.lock() else {
                    return Err(std::io::Error::other("tail buffer mutex poisoned"));
                };
                guard.push(&chunk[..n]);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

fn snapshot_tail(buf: &Arc<Mutex<TailBuffer>>, stream: &str) -> Result<(String, bool)> {
    let guard = buf.lock().map_err(|_| Error::GateIo {
        message: format!("{stream} tail buffer mutex poisoned"),
    })?;
    Ok(guard.snapshot())
}

#[derive(Debug)]
struct TailBuffer {
    cap: usize,
    buf: VecDeque<u8>,
    truncated: bool,
}

impl TailBuffer {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            buf: VecDeque::with_capacity(cap.min(16 * 1024)),
            truncated: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.cap == 0 {
            self.truncated = true;
            return;
        }
        if bytes.len() >= self.cap {
            if !self.buf.is_empty() || bytes.len() > self.cap {
                self.truncated = true;
            }
            self.buf.clear();
            self.buf.extend(&bytes[bytes.len() - self.cap..]);
            return;
        }
        let overflow = (self.buf.len() + bytes.len()).saturating_sub(self.cap);
        if overflow > 0 {
            self.truncated = true;
            self.buf.drain(..overflow);
        }
        self.buf.extend(bytes);
    }

    fn snapshot(&self) -> (String, bool) {
        if self.cap == 0 || self.buf.is_empty() {
            return (String::new(), self.truncated);
        }
        let (head, tail) = self.buf.as_slices();
        let mut bytes = Vec::with_capacity(self.buf.len());
        bytes.extend_from_slice(head);
        bytes.extend_from_slice(tail);

        let mut skip = 0usize;
        if self.truncated {
            while skip < bytes.len() && skip < 3 && (bytes[skip] & 0b1100_0000) == 0b1000_0000 {
                skip += 1;
            }
        }
        let mut decoded = String::from_utf8_lossy(&bytes[skip..]).into_owned();
        let mut truncated = self.truncated;
        if decoded.len() > self.cap {
            let mut start = decoded.len() - self.cap;
            while start < decoded.len() && !decoded.is_char_boundary(start) {
                start += 1;
            }
            decoded.drain(..start);
            truncated = true;
        }
        (decoded, truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_grace_constant_is_two_seconds() {
        assert_eq!(DRAIN_GRACE, Duration::from_secs(2));
    }

    #[test]
    fn default_tail_bytes_constant_is_16_kib() {
        assert_eq!(DEFAULT_TAIL_BYTES, 16 * 1024);
    }

    #[test]
    fn read_tail_into_retries_interrupted_buffers_data_and_returns_permanent_error() {
        use std::io::ErrorKind;

        enum Step {
            Bytes(&'static [u8]),
            Err(ErrorKind),
        }

        struct ScriptedReader {
            steps: VecDeque<Step>,
            panic_when_exhausted: bool,
        }

        impl Read for ScriptedReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                match self.steps.pop_front() {
                    Some(Step::Bytes(bytes)) => {
                        let n = bytes.len().min(buf.len());
                        buf[..n].copy_from_slice(&bytes[..n]);
                        Ok(n)
                    }
                    Some(Step::Err(kind)) => Err(std::io::Error::from(kind)),
                    None if self.panic_when_exhausted => {
                        panic!("read_tail_into retried after permanent error")
                    }
                    None => Ok(0),
                }
            }
        }

        // Interrupted -> data -> permanent BrokenPipe error.
        let tail = Arc::new(Mutex::new(TailBuffer::new(64)));
        let reader = ScriptedReader {
            steps: VecDeque::from([
                Step::Err(ErrorKind::Interrupted),
                Step::Bytes(b"hello"),
                Step::Err(ErrorKind::BrokenPipe),
            ]),
            panic_when_exhausted: true,
        };
        let err = read_tail_into(reader, &tail);
        assert!(
            matches!(err, Err(ref e) if e.kind() == ErrorKind::BrokenPipe),
            "expected BrokenPipe, got {err:?}"
        );
        assert_eq!(
            snapshot_tail(&tail, "stdout").ok(),
            Some(("hello".to_string(), false))
        );

        // Interrupted -> data -> clean EOF.
        let tail_ok = Arc::new(Mutex::new(TailBuffer::new(64)));
        let reader_ok = ScriptedReader {
            steps: VecDeque::from([Step::Err(ErrorKind::Interrupted), Step::Bytes(b"world")]),
            panic_when_exhausted: false,
        };
        assert!(read_tail_into(reader_ok, &tail_ok).is_ok());
        assert_eq!(
            snapshot_tail(&tail_ok, "stdout").ok(),
            Some(("world".to_string(), false))
        );
    }

    #[test]
    fn tail_buffer_matches_reference_oracle_across_grid_and_continuation_bytes() {
        fn reference_tail(input: &[u8], cap: usize) -> (String, bool) {
            if cap == 0 {
                return (String::new(), !input.is_empty());
            }
            let raw_truncated = input.len() > cap;
            let raw_tail = if raw_truncated {
                &input[input.len() - cap..]
            } else {
                input
            };
            let skip = if raw_truncated {
                raw_tail
                    .iter()
                    .take(3)
                    .take_while(|&&b| (b & 0b1100_0000) == 0b1000_0000)
                    .count()
            } else {
                0
            };
            let decoded = String::from_utf8_lossy(&raw_tail[skip..]);
            if decoded.len() <= cap {
                return (decoded.into_owned(), raw_truncated);
            }
            let start = decoded
                .char_indices()
                .map(|(idx, _)| idx)
                .find(|&idx| decoded.len() - idx <= cap)
                .unwrap_or(decoded.len());
            (decoded[start..].to_string(), true)
        }

        // Valid UTF-8 oracle for verifying UTF-8 suffix maximality independently.
        fn utf8_suffix_oracle(text: &str, cap: usize) -> (String, bool) {
            if text.len() <= cap {
                return (text.to_string(), false);
            }
            let start = text
                .char_indices()
                .map(|(idx, _)| idx)
                .find(|&idx| text.len() - idx <= cap)
                .unwrap_or(text.len());
            (text[start..].to_string(), true)
        }

        // Explicit 4-continuation-byte check: at most 3 leading continuation bytes are skipped,
        // so the 4th is preserved as U+FFFD rather than silently dropped.
        let mut four_cont = TailBuffer::new(4);
        four_cont.push(&[b'x', 0x80, 0x80, 0x80, 0x80]);
        assert!(four_cont.buf.len() <= 4);
        assert_eq!(four_cont.snapshot(), ("\u{FFFD}".to_string(), true));

        let ascii = b"abcdefghijklmnop";
        let multibyte = "aé€🦀b€éa"; // 1 + 2 + 3 + 4 + 1 + 3 + 2 + 1 = 17 bytes
        let all_cont = [0x80u8; 16];
        let invalid_mix: [u8; 16] = [
            0xFF, 0xFF, b'a', b'b', b'c', 0x80, 0xFF, b'x', b'y', b'z', 0x80, 0x80, 0x80, 0x80,
            0xFF, b'q',
        ];

        for cap in 0..=8 {
            for sample in [
                &ascii[..],
                &multibyte.as_bytes()[..16],
                &all_cont[..],
                &invalid_mix[..],
            ] {
                for len in 0..=16 {
                    let input = &sample[..len];
                    let expected = reference_tail(input, cap);
                    if let Ok(utf8) = std::str::from_utf8(input) {
                        assert_eq!(expected, utf8_suffix_oracle(utf8, cap));
                    }
                    for split in 0..=len {
                        let mut tb = TailBuffer::new(cap);
                        tb.push(&input[..split]);
                        assert!(
                            tb.buf.len() <= cap,
                            "cap={cap} len={len} split={split} after chunk 1: buf.len()={}",
                            tb.buf.len()
                        );
                        tb.push(&input[split..]);
                        assert!(
                            tb.buf.len() <= cap,
                            "cap={cap} len={len} split={split} after chunk 2: buf.len()={}",
                            tb.buf.len()
                        );
                        let actual = tb.snapshot();
                        assert!(
                            actual.0.len() <= cap,
                            "cap={cap} len={len} split={split}: out.len()={}",
                            actual.0.len()
                        );
                        assert_eq!(
                            actual, expected,
                            "cap={cap} len={len} split={split} input={input:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn expand_command_replaces_all_occurrences() {
        assert_eq!(
            expand_command("git diff {{base}}..HEAD && echo {{base}}", "origin/main"),
            "git diff origin/main..HEAD && echo origin/main"
        );
        assert_eq!(expand_command("cargo test", "main"), "cargo test");
    }

    #[test]
    fn tail_buffer_keeps_untruncated_input() {
        let mut tb = TailBuffer::new(16);
        tb.push(b"hello ");
        tb.push(b"world");
        assert_eq!(tb.snapshot(), ("hello world".to_string(), false));
    }

    #[test]
    fn tail_buffer_truncates_to_end_and_respects_utf8_boundaries() {
        let mut tb = TailBuffer::new(5);
        tb.push(b"hello");
        tb.push("🦀".as_bytes()); // 4 bytes: total 9 bytes -> last 5 bytes = "o🦀"
        assert_eq!(tb.snapshot(), ("o🦀".to_string(), true));

        // 4-byte emoji split at start of 4-byte buffer followed by 'b' -> keeps "b" cleanly.
        let mut tb2 = TailBuffer::new(4);
        tb2.push("a🦀b".as_bytes());
        let (out, truncated) = tb2.snapshot();
        assert!(truncated);
        assert!(out.len() <= 4);
        assert_eq!(out, "b");
    }

    #[test]
    fn tail_buffer_handles_zero_capacity_and_invalid_utf8_bound() {
        let mut tb_zero = TailBuffer::new(0);
        tb_zero.push(b"abc");
        assert_eq!(tb_zero.snapshot(), (String::new(), true));

        let mut tb_zero_empty = TailBuffer::new(0);
        tb_zero_empty.push(b"");
        assert_eq!(tb_zero_empty.snapshot(), (String::new(), false));

        // Invalid byte expands to 3-byte U+FFFD; bound of 2 trims it to stay <= 2 bytes.
        let mut tb_invalid = TailBuffer::new(2);
        tb_invalid.push(&[b'a', 0xFF, b'z']);
        let (out, truncated) = tb_invalid.snapshot();
        assert!(truncated);
        assert!(out.len() <= 2);
        assert_eq!(out, "z");
    }

    #[test]
    fn validate_base_accepts_and_rejects_expected_refs() {
        assert!(validate_base("main").is_ok());
        assert!(validate_base("HEAD~1").is_ok());
        assert!(matches!(
            validate_base("~/example"),
            Err(Error::InvalidGateBase { .. })
        ));
        assert!(matches!(
            validate_base("~"),
            Err(Error::InvalidGateBase { .. })
        ));
        assert!(validate_base("origin/feat_1.2-rc@head").is_ok());
        assert!(matches!(
            validate_base(""),
            Err(Error::InvalidGateBase { .. })
        ));
        assert!(matches!(
            validate_base("-main"),
            Err(Error::InvalidGateBase { .. })
        ));
        assert!(matches!(
            validate_base("main; rm -rf /"),
            Err(Error::InvalidGateBase { .. })
        ));
        assert!(matches!(
            validate_base("main$(id)"),
            Err(Error::InvalidGateBase { .. })
        ));
    }
}
