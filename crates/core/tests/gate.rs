#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::time::{Duration, Instant};

use crate::common::{
    TempDir, gate_cmd_exit, gate_cmd_large_concurrent, gate_cmd_seq, gate_cmd_stderr,
    gate_cmd_stdout, normalize_newlines, toml_quote,
};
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

fn gate_dir_with_command(prefix: &str, base_branch: Option<&str>, command: &str) -> TempDir {
    let mut toml = String::new();
    if let Some(base) = base_branch {
        toml.push_str(&format!("base_branch = {}\n\n", toml_quote(base)));
    }
    toml.push_str(&format!("[gate]\ncommand = {}\n", toml_quote(command)));
    gate_dir(prefix, &toml)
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

#[test]
fn passing_command_succeeds_and_captures_output() {
    let cmd = gate_cmd_seq(&[&gate_cmd_stdout("ok-out"), &gate_cmd_stderr("ok-err")]);
    let dir = gate_dir_with_command("gate-pass", Some("main"), &cmd);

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
    assert_eq!(normalize_newlines(&report.stdout_tail), "ok-out\n");
    assert_eq!(normalize_newlines(&report.stderr_tail), "ok-err\n");
    assert!(!report.stdout_truncated);
    assert!(!report.stderr_truncated);
}

#[test]
fn failing_command_returns_ok_report_with_exit_code() {
    let cmd = gate_cmd_seq(&[&gate_cmd_stderr("failing"), &gate_cmd_exit(3)]);
    let dir = gate_dir_with_command("gate-fail", None, &cmd);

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

#[test]
fn buffer_overflow_truncation_tracks_stdout_and_stderr_independently() {
    let out_long = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef-OUT-END";
    let cmd_out = gate_cmd_seq(&[&gate_cmd_stdout(out_long), &gate_cmd_stderr("err-ok")]);
    let dir = gate_dir_with_command("gate-asym-truncate", None, &cmd_out);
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
    assert!(normalize_newlines(&report.stdout_tail).ends_with("-OUT-END\n"));
    assert_eq!(normalize_newlines(&report.stderr_tail), "err-ok\n");

    // Mirror: stderr overflows while stdout stays within budget.
    let err_long = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef-ERR-END";
    let cmd_err = gate_cmd_seq(&[&gate_cmd_stdout("out-ok"), &gate_cmd_stderr(err_long)]);
    dir.write_config(&format!("[gate]\ncommand = {}\n", toml_quote(&cmd_err)));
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
    assert_eq!(normalize_newlines(&report.stdout_tail), "out-ok\n");
    assert!(report.stderr_tail.len() <= tail_bytes);
    assert!(normalize_newlines(&report.stderr_tail).ends_with("-ERR-END\n"));
}

#[test]
fn captures_large_concurrent_stdout_and_stderr_and_records_duration() {
    let cmd = gate_cmd_large_concurrent(2000);
    let dir = gate_dir_with_command("gate-concurrent-pipes", None, &cmd);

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
        normalize_newlines(&report.stdout_tail)
            .ends_with("OUT-1999-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n"),
        "stdout_tail was {:?}",
        report.stdout_tail
    );
    assert!(
        normalize_newlines(&report.stderr_tail)
            .ends_with("ERR-1999-yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\n"),
        "stderr_tail was {:?}",
        report.stderr_tail
    );
}

#[test]
fn inherit_mode_leaves_tails_empty() {
    let dir = gate_dir_with_command("gate-inherit", None, &gate_cmd_exit(0));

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
#[ignore = "slow"]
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
