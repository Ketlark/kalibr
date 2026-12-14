mod common;

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

#[cfg(unix)]
use common::TempDir;
#[cfg(unix)]
use kalibr_core::error::Error;
use kalibr_core::git::git_run_with_timeout;

#[cfg(unix)]
struct BgPidGuard {
    pid_file: PathBuf,
}

#[cfg(unix)]
impl Drop for BgPidGuard {
    fn drop(&mut self) {
        if let Ok(contents) = fs::read_to_string(&self.pid_file) {
            for pid in contents.split_whitespace() {
                if !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) {
                    let _ = Command::new("kill").arg(pid).status();
                }
            }
        }
    }
}

#[test]
fn git_run_with_timeout_succeeds_without_repo() {
    let fast = git_run_with_timeout(None, &["--version"], &[], Duration::from_secs(5));
    let ok = match fast {
        Ok(run) => run,
        Err(err) => panic!("expected git --version to succeed: {err}"),
    };
    assert!(ok.success());
    assert!(ok.stdout.contains("git version"));
}

#[cfg(unix)]
#[test]
fn git_run_with_timeout_bounds_hanging_child_and_open_descendant_pipe() {
    let dir = TempDir::new("git-timeout");
    let fifo = dir.path().join("hold.fifo");
    let status = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap_or_else(|e| panic!("mkfifo failed: {e}"));
    assert!(status.success());

    // Case 1: git itself hangs blocking on a FIFO -> killed at deadline.
    let pid_hang = dir.path().join("hang.pid");
    let _hang_guard = BgPidGuard {
        pid_file: pid_hang.clone(),
    };
    let hang_script = format!(
        "!sh -c 'echo $$ > \"{}\"; exec < \"{}\"; read line'",
        pid_hang.display(),
        fifo.display()
    );
    let hang_cfg = format!("alias.hang={hang_script}");
    let started = Instant::now();
    let res = git_run_with_timeout(
        None,
        &["-c", &hang_cfg, "hang"],
        &[],
        Duration::from_millis(30),
    );
    let elapsed = started.elapsed();
    assert!(
        matches!(&res, Err(Error::Git { message, .. }) if message.contains("timed out")),
        "expected timeout on hanging child, got {res:?}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "hanging child timeout took too long: {elapsed:?}"
    );

    // Case 2: git exits immediately (0), but a descendant keeps stdout open via the FIFO ->
    // the call must still time out at the deadline instead of blocking on pipe reader threads.
    let pid_pipe = dir.path().join("pipe.pid");
    let _pipe_guard = BgPidGuard {
        pid_file: pid_pipe.clone(),
    };
    let pipe_script = format!(
        "!sh -c '(exec 3< \"{}\"; read line <&3) 2>/dev/null & echo $! > \"{}\"; exit 0'",
        fifo.display(),
        pid_pipe.display()
    );
    let pipe_cfg = format!("alias.hold={pipe_script}");
    let started = Instant::now();
    let res = git_run_with_timeout(
        None,
        &["-c", &pipe_cfg, "hold"],
        &[],
        Duration::from_millis(30),
    );
    let elapsed = started.elapsed();
    assert!(
        matches!(&res, Err(Error::Git { message, .. }) if message.contains("timed out")),
        "expected timeout when descendant holds stdout pipe open, got {res:?}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "open-pipe timeout took too long: {elapsed:?}"
    );
}
