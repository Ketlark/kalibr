use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::time::{Duration, Instant};
use std::time::{SystemTime, UNIX_EPOCH};

use kalibr_core::config::{CONFIG_FILE_NAME, ProjectConfig};
use kalibr_core::error::Error;
use kalibr_core::gate::{GateOutput, run_gate};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const GIT_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CEILING_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
];

fn scrub_git_env<'a>(cmd: &'a mut Command, empty_gitconfig: &Path) -> &'a mut Command {
    for var in GIT_ENV_VARS {
        cmd.env_remove(var);
    }
    for (key, _) in std::env::vars_os() {
        if let Some(name) = key.to_str()
            && (name.starts_with("GIT_CONFIG_KEY_") || name.starts_with("GIT_CONFIG_VALUE_"))
        {
            cmd.env_remove(&key);
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    cmd.env("GIT_CONFIG_GLOBAL", empty_gitconfig);
    cmd
}

struct TempRepo {
    path: PathBuf,
}

impl TempRepo {
    fn new(label: &str, delivery_toml: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kalibr-gate-test-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        assert!(fs::create_dir_all(&path).is_ok(), "create temp repo dir");
        let repo = Self { path };

        let empty_gitconfig = repo.path.join(".empty-gitconfig");
        assert!(
            fs::write(&empty_gitconfig, "").is_ok(),
            "write empty gitconfig"
        );

        let mut git_cmd = Command::new("git");
        scrub_git_env(&mut git_cmd, &empty_gitconfig)
            .arg("-C")
            .arg(&repo.path)
            .arg("-c")
            .arg("init.templateDir=")
            .arg("init")
            .arg("-q")
            .arg("--template=");
        let git = git_cmd.status();
        assert!(
            matches!(git, Ok(status) if status.success()),
            "git init failed: {git:?}"
        );

        let config_path = repo.path.join(CONFIG_FILE_NAME);
        assert!(
            fs::write(&config_path, delivery_toml).is_ok(),
            "write .delivery.toml"
        );

        repo
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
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
    let repo = TempRepo::new(
        "pass",
        r#"
base_branch = "main"

[gate]
command = "printf 'ok-out\n'; printf 'ok-err\n' >&2"
"#,
    );

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };
    let Ok(report) = run_gate(
        repo.path(),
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
    let repo = TempRepo::new(
        "fail",
        r#"
[gate]
command = "echo failing >&2; exit 3"
"#,
    );

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };
    let Ok(report) = run_gate(
        repo.path(),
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
    let repo = TempRepo::new(
        "base",
        r#"
base_branch = "develop"

[gate]
command = "echo base={{base}}"
"#,
    );

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };

    let Ok(default_report) = run_gate(
        repo.path(),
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
        repo.path(),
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
    let repo = TempRepo::new(
        "missing-gate",
        r#"
base_branch = "main"
"#,
    );

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };
    let err = run_gate(
        repo.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes: 1024 },
    );
    let expected_path = repo.path().join(CONFIG_FILE_NAME);
    assert!(
        matches!(err, Err(Error::GateNotConfigured { ref path }) if path == &expected_path),
        "expected GateNotConfigured, got: {err:?}"
    );
}

#[test]
fn rejects_invalid_base_refs() {
    let repo = TempRepo::new(
        "invalid-base",
        r#"
[gate]
command = "echo {{base}}"
"#,
    );

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };

    for bad in ["main; rm -rf x", "-x", ""] {
        let err = run_gate(
            repo.path(),
            &config,
            Some(bad),
            GateOutput::Capture { tail_bytes: 1024 },
        );
        assert!(
            matches!(err, Err(Error::InvalidGateBase { ref base }) if base == bad),
            "expected InvalidGateBase for {bad:?}, got: {err:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn tail_truncation_keeps_the_end_and_bounds_length() {
    let repo = TempRepo::new(
        "truncate",
        r#"
[gate]
command = "i=0; while [ $i -lt 500 ]; do printf 'line-%04d\n' $i; i=$((i+1)); done"
"#,
    );

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };
    let tail_bytes = 64;
    let Ok(report) = run_gate(
        repo.path(),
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
    assert!(report.stdout_tail.ends_with("line-0499\n"));
}

#[cfg(unix)]
#[test]
fn captures_large_concurrent_stdout_and_stderr_and_records_duration() {
    let repo = TempRepo::new(
        "concurrent-pipes",
        r#"
[gate]
command = "sleep 0.02; i=0; while [ $i -lt 2000 ]; do printf 'OUT-%04d-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n' $i; printf 'ERR-%04d-yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\n' $i >&2; i=$((i+1)); done"
"#,
    );

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };
    let tail_bytes = 256;
    let Ok(report) = run_gate(
        repo.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes },
    ) else {
        panic!("run_gate failed");
    };

    assert!(report.passed);
    assert!(
        report.duration_ms >= 10,
        "duration_ms was {}",
        report.duration_ms
    );
    assert!(report.stdout_truncated);
    assert!(report.stderr_truncated);
    assert!(report.stdout_tail.len() <= tail_bytes);
    assert!(report.stderr_tail.len() <= tail_bytes);
    assert!(report.stdout_tail.contains("OUT-1999"));
    assert!(report.stderr_tail.contains("ERR-1999"));
}

#[cfg(unix)]
#[test]
fn inherit_mode_leaves_tails_empty() {
    let repo = TempRepo::new(
        "inherit",
        r#"
[gate]
command = "true"
"#,
    );

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };
    let Ok(report) = run_gate(repo.path(), &config, None, GateOutput::Inherit) else {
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
fn background_process_holding_pipes_does_not_hang_capture() {
    let repo = TempRepo::new(
        "bg-pipe",
        r#"
[gate]
command = "sleep 30 & echo $! > bg.pid; echo before; exit 7"
"#,
    );
    let _bg_guard = BgPidGuard {
        pid_file: repo.path().join("bg.pid"),
    };

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };
    let started = Instant::now();
    let Ok(report) = run_gate(
        repo.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes: 4096 },
    ) else {
        panic!("run_gate failed");
    };
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(10),
        "capture hung waiting on background process: elapsed={elapsed:?}"
    );
    assert!(!report.passed);
    assert_eq!(report.exit_code, Some(7));
    assert!(report.stdout_truncated);
    assert!(
        report.stdout_tail.contains("before"),
        "stdout_tail was {:?}",
        report.stdout_tail
    );
}

#[cfg(unix)]
#[test]
fn late_background_output_marks_truncated_and_omits_late_bytes() {
    let repo = TempRepo::new(
        "bg-late",
        r#"
[gate]
command = "(sleep 4 & p=$!; trap \"kill $p 2>/dev/null; exit 0\" TERM; wait $p && printf late) & echo $! > bg.pid; exit 7"
"#,
    );
    let _bg_guard = BgPidGuard {
        pid_file: repo.path().join("bg.pid"),
    };

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };
    let Ok(report) = run_gate(
        repo.path(),
        &config,
        None,
        GateOutput::Capture { tail_bytes: 4096 },
    ) else {
        panic!("run_gate failed");
    };

    assert!(!report.passed);
    assert_eq!(report.exit_code, Some(7));
    assert!(report.stdout_truncated);
    assert!(!report.stdout_tail.contains("late"));
}

#[cfg(windows)]
#[test]
fn windows_preserves_embedded_quotes_and_captures_exit_code() {
    let repo = TempRepo::new(
        "win-quotes",
        r#"
[gate]
command = "echo \"two words\" && exit /b 3"
"#,
    );

    let Ok(config) = ProjectConfig::load(repo.path()) else {
        panic!("config load failed");
    };
    let Ok(report) = run_gate(
        repo.path(),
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
