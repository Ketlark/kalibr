mod common;

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::time::{Duration, Instant};

use common::TempDir;
use kalibr_core::config::{CONFIG_FILE_NAME, ProjectConfig};
use kalibr_core::error::Error;
#[cfg(unix)]
use kalibr_core::gate::run_gate_with_grace;
use kalibr_core::gate::{GateError, GateOutput, run_gate};

fn gate_dir(prefix: &str, delivery_toml: &str) -> TempDir {
    let dir = TempDir::new(prefix);
    dir.write_config(delivery_toml);
    dir
}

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

#[cfg(unix)]
#[test]
fn passing_command_succeeds_and_captures_output() {
    let dir = gate_dir(
        "gate-pass",
        r#"
base_branch = "main"

[gate]
command = "printf 'ok-out\n'; printf 'ok-err\n' >&2"
"#,
    );

    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };
    let Ok(report) = run_gate(
        dir.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes: 4096 },
    ) else {
        panic!("run_gate failed");
    };

    assert!(report.passed);
    assert_eq!(report.exit_code, Some(0));
    assert_eq!(report.base, "main");
    assert_eq!(report.stdout_tail, "ok-out\n");
    assert_eq!(report.stderr_tail, "ok-err\n");
    assert!(!report.stdout_truncated);
    assert!(!report.stderr_truncated);
}

#[cfg(unix)]
#[test]
fn failing_command_returns_ok_report_with_exit_code() {
    let dir = gate_dir(
        "gate-fail",
        r#"
[gate]
command = "echo failing >&2; exit 3"
"#,
    );

    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };
    let Ok(report) = run_gate(
        dir.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes: 4096 },
    ) else {
        panic!("run_gate should return Ok(report) on command failure");
    };

    assert!(!report.passed);
    assert_eq!(report.exit_code, Some(3));
    assert!(report.stderr_tail.contains("failing"));
    assert_eq!(report.stdout_tail, "");
}

#[test]
fn expands_base_from_config_default_and_override() {
    let dir = gate_dir(
        "gate-base",
        r#"
base_branch = "develop"

[gate]
command = "echo base={{base}}"
"#,
    );

    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };

    let Ok(default_report) = run_gate(
        dir.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes: 4096 },
    ) else {
        panic!("default base gate failed");
    };
    assert!(default_report.passed);
    assert_eq!(default_report.base, "develop");
    assert_eq!(default_report.command, "echo base=develop");
    assert_eq!(default_report.stdout_tail.trim(), "base=develop");

    let Ok(override_report) = run_gate(
        dir.path(),
        &config,
        Some("origin/release-1.0"),
        GateOutput::Capture { tail_bytes: 4096 },
    ) else {
        panic!("override base gate failed");
    };
    assert!(override_report.passed);
    assert_eq!(override_report.base, "origin/release-1.0");
    assert_eq!(override_report.command, "echo base=origin/release-1.0");
    assert_eq!(
        override_report.stdout_tail.trim(),
        "base=origin/release-1.0"
    );
}

#[test]
fn missing_gate_returns_gate_not_configured() {
    let dir = gate_dir(
        "gate-missing",
        r#"
base_branch = "main"
"#,
    );

    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };
    let err = run_gate(
        dir.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes: 1024 },
    );
    let expected_path = dir.path().join(CONFIG_FILE_NAME);
    assert!(
        matches!(err, Err(Error::Gate(GateError::NotConfigured { ref path })) if path == &expected_path),
        "expected GateNotConfigured, got: {err:?}"
    );
}

#[test]
fn rejects_invalid_base_ref_without_spawning_shell() {
    let dir = gate_dir(
        "gate-invalid-base",
        r#"
[gate]
command = "echo ran > sentinel && echo {{base}}"
"#,
    );

    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };

    let bad = "main; rm -rf x";
    let err = run_gate(
        dir.path(),
        &config,
        Some(bad),
        GateOutput::Capture { tail_bytes: 1024 },
    );
    assert!(
        matches!(err, Err(Error::Gate(GateError::InvalidBase { ref base })) if base == bad),
        "expected InvalidGateBase for {bad:?}, got: {err:?}"
    );
    assert!(
        !dir.path().join("sentinel").exists(),
        "shell must not be spawned when base ref is rejected"
    );
}

#[cfg(unix)]
#[test]
fn buffer_overflow_truncation_tracks_stdout_and_stderr_independently() {
    let dir = gate_dir(
        "gate-asym-truncate",
        r#"
[gate]
command = "printf '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef-OUT-END\n'; printf 'err-ok\n' >&2"
"#,
    );
    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };
    let tail_bytes = 64;
    let Ok(report) = run_gate(
        dir.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes },
    ) else {
        panic!("run_gate failed");
    };
    assert!(report.passed);
    assert!(report.stdout_truncated);
    assert!(!report.stderr_truncated);
    assert!(report.stdout_tail.len() <= tail_bytes);
    assert!(report.stdout_tail.ends_with("-OUT-END\n"));
    assert_eq!(report.stderr_tail, "err-ok\n");

    // Mirror: stderr overflows while stdout stays within budget.
    dir.write_config(
        r#"
[gate]
command = "printf 'out-ok\n'; printf '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef-ERR-END\n' >&2"
"#,
    );
    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };
    let Ok(report) = run_gate(
        dir.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes },
    ) else {
        panic!("run_gate failed");
    };
    assert!(report.passed);
    assert!(!report.stdout_truncated);
    assert!(report.stderr_truncated);
    assert_eq!(report.stdout_tail, "out-ok\n");
    assert!(report.stderr_tail.len() <= tail_bytes);
    assert!(report.stderr_tail.ends_with("-ERR-END\n"));
}

#[cfg(unix)]
#[test]
fn captures_large_concurrent_stdout_and_stderr_and_records_duration() {
    let dir = gate_dir(
        "gate-concurrent-pipes",
        r#"
[gate]
command = "i=0; while [ $i -lt 2000 ]; do printf 'OUT-%04d-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n' $i; printf 'ERR-%04d-yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\n' $i >&2; i=$((i+1)); done"
"#,
    );

    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };
    let tail_bytes = 256;
    let Ok(report) = run_gate(
        dir.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes },
    ) else {
        panic!("run_gate failed");
    };

    assert!(report.passed);
    assert!(
        report.duration_ms > 0,
        "duration_ms should be non-zero, was {}",
        report.duration_ms
    );
    assert!(report.stdout_truncated);
    assert!(report.stderr_truncated);
    assert!(report.stdout_tail.len() <= tail_bytes);
    assert!(report.stderr_tail.len() <= tail_bytes);
    assert!(
        report
            .stdout_tail
            .ends_with("OUT-1999-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n"),
        "stdout_tail was {:?}",
        report.stdout_tail
    );
    assert!(
        report
            .stderr_tail
            .ends_with("ERR-1999-yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\n"),
        "stderr_tail was {:?}",
        report.stderr_tail
    );
}

#[cfg(unix)]
#[test]
fn inherit_mode_leaves_tails_empty() {
    let dir = gate_dir(
        "gate-inherit",
        r#"
[gate]
command = "true"
"#,
    );

    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };
    let Ok(report) = run_gate(dir.path(), &config, None, GateOutput::Inherit) else {
        panic!("run_gate failed");
    };

    assert!(report.passed);
    assert_eq!(report.exit_code, Some(0));
    assert_eq!(report.stdout_tail, "");
    assert_eq!(report.stderr_tail, "");
    assert!(!report.stdout_truncated);
    assert!(!report.stderr_truncated);
}

#[cfg(unix)]
#[test]
fn background_process_holding_pipes_truncates_after_grace_and_omits_late_output() {
    let dir = gate_dir(
        "gate-bg-pipe",
        r#"
[gate]
command = "echo before; (sleep 2 & p=$!; trap \"kill $p 2>/dev/null; exit 0\" TERM; wait $p && printf late) 2>/dev/null & echo $! > bg.pid; exit 7"
"#,
    );
    let _bg_guard = BgPidGuard {
        pid_file: dir.path().join("bg.pid"),
    };

    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };
    let started = Instant::now();
    let Ok(report) = run_gate_with_grace(
        dir.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes: 4096 },
        Duration::from_millis(150),
    ) else {
        panic!("run_gate_with_grace failed");
    };
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(2),
        "capture hung waiting on background process: elapsed={elapsed:?}"
    );
    assert!(!report.passed);
    assert_eq!(report.exit_code, Some(7));
    assert!(report.stdout_truncated);
    assert!(!report.stderr_truncated);
    assert!(
        report.stdout_tail.contains("before"),
        "stdout_tail was {:?}",
        report.stdout_tail
    );
    assert!(
        !report.stdout_tail.contains("late"),
        "late output leaked into stdout_tail: {:?}",
        report.stdout_tail
    );
}

#[cfg(windows)]
#[test]
fn windows_preserves_embedded_quotes_and_captures_exit_code() {
    let dir = gate_dir(
        "gate-win-quotes",
        r#"
[gate]
command = "echo \"two words\" && exit /b 3"
"#,
    );

    let Ok(config) = ProjectConfig::load(dir.path()) else {
        panic!("config load failed");
    };
    let Ok(report) = run_gate(
        dir.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes: 4096 },
    ) else {
        panic!("run_gate failed");
    };

    assert!(!report.passed);
    assert_eq!(report.exit_code, Some(3));
    assert!(report.stdout_tail.contains("\"two words\""));
}
