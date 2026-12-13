use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use kalibr_core::git::scrub_git_env;
use serde_json::Value;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

const CLEAN_CONFIG: &str = r#"work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"

[gate]
command = "true"
"#;

/// Temporary directory (`<base>/repo` plus `<base>/gitconfig`) removed on drop.
struct TempRepo {
    base: PathBuf,
    root: PathBuf,
}

impl TempRepo {
    fn allocate(label: &str) -> Self {
        loop {
            let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let base = std::env::temp_dir().join(format!(
                "kalibr-cli-check-{label}-{}-{seq}",
                std::process::id()
            ));
            match fs::create_dir(&base) {
                Ok(()) => {
                    let repo = Self {
                        root: base.join("repo"),
                        base,
                    };
                    assert!(fs::create_dir(&repo.root).is_ok());
                    assert!(fs::write(repo.base.join("gitconfig"), "").is_ok());
                    return repo;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => panic!("cannot create {}: {err}", base.display()),
            }
        }
    }

    fn uninitialized(label: &str) -> Self {
        let repo = Self::allocate(label);
        assert!(fs::create_dir_all(repo.root.join("docs/work-items")).is_ok());
        repo
    }

    fn new_clean(label: &str) -> Self {
        let repo = Self::uninitialized(label);
        assert!(fs::write(repo.root.join(".delivery.toml"), CLEAN_CONFIG).is_ok());
        repo.git(&["init", "-q", "--template="]);
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        repo.git(&["config", "user.name", "Kalibr Test"]);
        repo.git(&["config", "user.email", "test@example.invalid"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo.write_item("OK-1", "Description.\n\n## Acceptance criteria\n- Works.\n");
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "-m", "chore: seed"]);
        repo
    }

    fn isolate(&self, cmd: &mut Command) {
        scrub_git_env(cmd);
        cmd.env_remove("GIT_TEMPLATE_DIR");
        cmd.env_remove("GIT_DEFAULT_REF_FORMAT");
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.base.join("gitconfig"));
    }

    fn git(&self, args: &[&str]) {
        let mut cmd = Command::new("git");
        self.isolate(&mut cmd);
        let Ok(out) = cmd.arg("-C").arg(&self.root).args(args).output() else {
            panic!("failed to spawn git {args:?}");
        };
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write_item(&self, id: &str, body: &str) {
        let content = format!(
            "+++\nid = \"{id}\"\ntitle = \"Title {id}\"\npriority = \"p1\"\nrank = 1\n+++\n\n{body}"
        );
        let path = self.root.join("docs/work-items").join(format!("{id}.md"));
        assert!(fs::write(path, content).is_ok());
    }

    fn kalibr(&self, args: &[&str]) -> Output {
        self.kalibr_at(&self.root, args)
    }

    fn kalibr_at(&self, repo: &Path, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kalibr"));
        self.isolate(&mut cmd);
        match cmd.arg("--repo").arg(repo).args(args).output() {
            Ok(out) => out,
            Err(err) => panic!("failed to run kalibr: {err}"),
        }
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn parse_json(out: &Output) -> Value {
    match serde_json::from_slice(&out.stdout) {
        Ok(val) => val,
        Err(err) => panic!(
            "invalid JSON ({err}): {}",
            String::from_utf8_lossy(&out.stdout)
        ),
    }
}

#[test]
fn check_json_envelope_shape_on_clean_repo() {
    let repo = TempRepo::new_clean("json-clean");
    let out = repo.kalibr(&["--json", "check"]);
    assert_eq!(out.status.code(), Some(0));

    let val = parse_json(&out);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["ok"], true);
    assert_eq!(val["data"]["errors"], 0);
    assert_eq!(val["data"]["warnings"], 0);
    assert_eq!(val["data"]["findings"], serde_json::json!([]));
}

#[test]
fn check_exits_zero_with_warnings_only() {
    let repo = TempRepo::new_clean("warn-only");
    repo.write_item("WARN-1", "Description without acceptance heading.\n");

    let json_out = repo.kalibr(&["--json", "check"]);
    assert_eq!(json_out.status.code(), Some(0));
    let val = parse_json(&json_out);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["ok"], true);
    assert_eq!(val["data"]["errors"], 0);
    assert_eq!(val["data"]["warnings"], 1);
    assert_eq!(
        val["data"]["findings"][0]["code"],
        "item_missing_acceptance"
    );
    assert_eq!(val["data"]["findings"][0]["severity"], "warn");
    assert_eq!(val["data"]["findings"][0]["subject"], "WARN-1");
    assert!(val["data"]["findings"][0]["fix_hint"].is_string());

    let human_out = repo.kalibr(&["check"]);
    assert_eq!(human_out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(stdout.contains("warn item_missing_acceptance WARN-1:"));
    assert!(stdout.contains("(hint:"));
    assert!(stdout.contains("check passed: 0 errors, 1 warning"));
}

#[test]
fn check_exits_one_with_errors_while_emitting_ok_envelope() {
    let repo = TempRepo::new_clean("errors");
    // Remove [gate] to produce a gate_missing error.
    assert!(
        fs::write(
            repo.root.join(".delivery.toml"),
            "work_items_dir = \"docs/work-items\"\ntrailer = \"Work-Item\"\nbase_branch = \"main\"\n"
        )
        .is_ok()
    );

    let json_out = repo.kalibr(&["--json", "check"]);
    assert_eq!(json_out.status.code(), Some(1));
    let val = parse_json(&json_out);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["ok"], false);
    assert_eq!(val["data"]["errors"], 1);
    assert_eq!(val["data"]["warnings"], 0);
    assert_eq!(val["data"]["findings"][0]["code"], "gate_missing");
    assert_eq!(val["data"]["findings"][0]["severity"], "error");

    let human_out = repo.kalibr(&["check"]);
    assert_eq!(human_out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(stdout.contains("error gate_missing [gate]:"));
    assert!(stdout.contains("check FAILED: 1 error, 0 warnings"));
}

#[test]
fn check_outside_git_repo_exits_one_with_error_envelope() {
    let repo = TempRepo::uninitialized("non-repo");
    let out = repo.kalibr(&["--json", "check"]);
    assert_eq!(out.status.code(), Some(1));
    let val = parse_json(&out);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], false);
    assert!(val["error"].is_string());
}
