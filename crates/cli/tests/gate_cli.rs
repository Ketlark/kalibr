use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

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
    empty_gitconfig: PathBuf,
}

impl TempRepo {
    fn new(label: &str, delivery_toml: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kalibr-cli-gate-test-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        assert!(fs::create_dir_all(&path).is_ok(), "create temp repo dir");
        let empty_gitconfig = path.join(".empty-gitconfig");
        let repo = Self {
            path,
            empty_gitconfig,
        };

        assert!(
            fs::write(&repo.empty_gitconfig, "").is_ok(),
            "write empty gitconfig"
        );

        let mut git_cmd = Command::new("git");
        scrub_git_env(&mut git_cmd, &repo.empty_gitconfig)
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

        let config_path = repo.path.join(".delivery.toml");
        assert!(
            fs::write(&config_path, delivery_toml).is_ok(),
            "write .delivery.toml"
        );

        repo
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn empty_gitconfig(&self) -> &Path {
        &self.empty_gitconfig
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn kalibr_cmd(repo: &TempRepo) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kalibr"));
    scrub_git_env(&mut cmd, repo.empty_gitconfig());
    cmd
}

#[cfg(unix)]
#[test]
fn json_gate_pass_emits_single_envelope() {
    let repo = TempRepo::new(
        "json-pass",
        r#"
base_branch = "main"

[gate]
command = "echo hello-from-gate-{{base}}; echo err-from-gate >&2"
"#,
    );

    let Ok(output) = kalibr_cmd(&repo)
        .arg("--repo")
        .arg(repo.path())
        .arg("--json")
        .arg("gate")
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Ok(parsed): Result<Value, _> = serde_json::from_str(&stdout) else {
        panic!("stdout is not a single valid JSON object: {stdout}");
    };

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["passed"], true);
    assert_eq!(parsed["data"]["exit_code"], 0);
    assert_eq!(parsed["data"]["base"], "main");
    assert_eq!(
        parsed["data"]["command"],
        "echo hello-from-gate-main; echo err-from-gate >&2"
    );
    assert_eq!(parsed["data"]["stdout_tail"], "hello-from-gate-main\n");
    assert_eq!(parsed["data"]["stderr_tail"], "err-from-gate\n");
}

#[cfg(unix)]
#[test]
fn json_gate_failure_propagates_exit_code_with_ok_true_envelope() {
    let repo = TempRepo::new(
        "json-fail",
        r#"
[gate]
command = "echo noisy-stdout; echo boom >&2; exit 3"
"#,
    );

    let Ok(output) = kalibr_cmd(&repo)
        .arg("--repo")
        .arg(repo.path())
        .arg("--json")
        .arg("gate")
        .arg("--base")
        .arg("origin/main")
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert_eq!(output.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Ok(parsed): Result<Value, _> = serde_json::from_str(&stdout) else {
        panic!("stdout is not a single valid JSON object: {stdout}");
    };

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["passed"], false);
    assert_eq!(parsed["data"]["exit_code"], 3);
    assert_eq!(parsed["data"]["base"], "origin/main");
    assert_eq!(parsed["data"]["stdout_tail"], "noisy-stdout\n");
    assert_eq!(parsed["data"]["stderr_tail"], "boom\n");
}

#[test]
fn json_missing_gate_returns_ok_false_and_nonzero_exit() {
    let repo = TempRepo::new(
        "missing-gate",
        r#"
base_branch = "main"
"#,
    );

    let Ok(output) = kalibr_cmd(&repo)
        .arg("--repo")
        .arg(repo.path())
        .arg("--json")
        .arg("gate")
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Ok(parsed): Result<Value, _> = serde_json::from_str(&stdout) else {
        panic!("stdout is not a single valid JSON object: {stdout}");
    };

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], false);
    assert!(
        parsed["error"]
            .as_str()
            .is_some_and(|e| e.contains("[gate]"))
    );
}

#[test]
fn json_invalid_base_returns_ok_false_and_nonzero_exit() {
    let repo = TempRepo::new(
        "invalid-base",
        r#"
[gate]
command = "echo {{base}}"
"#,
    );

    let Ok(output) = kalibr_cmd(&repo)
        .arg("--repo")
        .arg(repo.path())
        .arg("--json")
        .arg("gate")
        .arg("--base")
        .arg("main; id")
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Ok(parsed): Result<Value, _> = serde_json::from_str(&stdout) else {
        panic!("stdout is not a single valid JSON object: {stdout}");
    };

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], false);
    assert!(parsed["error"].as_str().is_some());
}

#[test]
fn hyphen_base_separate_arg_is_rejected_by_clap() {
    let repo = TempRepo::new(
        "hyphen-base-sep",
        r#"
[gate]
command = "echo {{base}}"
"#,
    );

    let Ok(output) = kalibr_cmd(&repo)
        .arg("--repo")
        .arg(repo.path())
        .arg("--json")
        .arg("gate")
        .arg("--base")
        .arg("-main")
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert!(!output.status.success());
}

#[test]
fn json_hyphen_base_equals_arg_returns_ok_false_and_exit_one() {
    let repo = TempRepo::new(
        "hyphen-base-eq",
        r#"
[gate]
command = "echo {{base}}"
"#,
    );

    let Ok(output) = kalibr_cmd(&repo)
        .arg("--repo")
        .arg(repo.path())
        .arg("--json")
        .arg("gate")
        .arg("--base=-main")
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Ok(parsed): Result<Value, _> = serde_json::from_str(&stdout) else {
        panic!("stdout is not a single valid JSON object: {stdout}");
    };

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], false);
    assert!(
        parsed["error"]
            .as_str()
            .is_some_and(|e| e.contains("-main"))
    );
}

#[cfg(unix)]
#[test]
fn human_mode_streams_output_and_writes_summary_to_stderr() {
    let repo = TempRepo::new(
        "human-fail",
        r#"
[gate]
command = "echo live-stdout; exit 4"
"#,
    );

    let Ok(output) = kalibr_cmd(&repo)
        .arg("--repo")
        .arg(repo.path())
        .arg("gate")
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert_eq!(output.status.code(), Some(4));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stdout, "live-stdout\n");
    assert!(stderr.contains("gate FAILED (exit 4) in "));
}

#[cfg(unix)]
#[test]
fn gate_accepts_tilde_base_and_scrubs_inherited_git_env() {
    let repo = TempRepo::new(
        "tilde-and-git-env",
        r#"
[gate]
command = "printf 'base={{base}} git_dir=%s' \"${GIT_DIR:-unset}\""
"#,
    );

    let Ok(output) = kalibr_cmd(&repo)
        .env("GIT_DIR", "/nonexistent/injected.git")
        .arg("--repo")
        .arg(repo.path())
        .arg("--json")
        .arg("gate")
        .arg("--base")
        .arg("HEAD~1")
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Ok(parsed): Result<Value, _> = serde_json::from_str(&stdout) else {
        panic!("stdout is not a single valid JSON object: {stdout}");
    };
    assert_eq!(parsed["data"]["passed"], true);
    assert_eq!(parsed["data"]["base"], "HEAD~1");
    assert_eq!(parsed["data"]["stdout_tail"], "base=HEAD~1 git_dir=unset");
}

#[cfg(windows)]
#[test]
fn windows_json_gate_preserves_embedded_quotes_and_exit_code() {
    let repo = TempRepo::new(
        "win-cli",
        r#"
[gate]
command = "echo \"two words\" && exit /b 3"
"#,
    );

    let Ok(output) = kalibr_cmd(&repo)
        .arg("--repo")
        .arg(repo.path())
        .arg("--json")
        .arg("gate")
        .output()
    else {
        panic!("failed to run kalibr");
    };

    assert_eq!(output.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Ok(parsed): Result<Value, _> = serde_json::from_str(&stdout) else {
        panic!("stdout is not a single valid JSON object: {stdout}");
    };

    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["passed"], false);
    assert_eq!(parsed["data"]["exit_code"], 3);
    assert!(
        parsed["data"]["stdout_tail"]
            .as_str()
            .is_some_and(|s| s.contains("\"two words\""))
    );
}
