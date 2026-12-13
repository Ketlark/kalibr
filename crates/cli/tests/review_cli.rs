use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use kalibr_core::git::scrub_git_env;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Temporary directory (`<base>/repo` plus `<base>/gitconfig`) removed on drop.
struct TempRepo {
    base: PathBuf,
    root: PathBuf,
}

impl TempRepo {
    /// Allocate `<tmp>/kalibr-<suite>-<label>-<pid>-<seq>` exclusively (`create_dir` fails with
    /// `AlreadyExists` on a collision, in which case the next sequence number is tried). The Drop
    /// guard is only constructed once the directory is ours.
    fn allocate(label: &str) -> Self {
        loop {
            let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let base = std::env::temp_dir()
                .join(format!("kalibr-cli-{label}-{}-{seq}", std::process::id()));
            match fs::create_dir(&base) {
                Ok(()) => {
                    let repo = Self {
                        root: base.join("repo"),
                        base,
                    };
                    assert!(fs::create_dir(&repo.root).is_ok());
                    // Empty global config outside the worktree (so `git add -A` never sees it).
                    assert!(fs::write(repo.base.join("gitconfig"), "").is_ok());
                    return repo;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => panic!("cannot create {}: {err}", base.display()),
            }
        }
    }

    /// Directory layout only: no `git init`, no `.delivery.toml`.
    fn uninitialized(label: &str) -> Self {
        let repo = Self::allocate(label);
        assert!(fs::create_dir_all(repo.root.join("docs/work-items")).is_ok());
        repo
    }

    fn new(label: &str) -> Self {
        let repo = Self::uninitialized(label);
        let config = "[review]\ncross_family = true\nrequired_on = [\"crates/core/**\"]\n";
        assert!(fs::write(repo.root.join(".delivery.toml"), config).is_ok());
        repo.git(&["init", "-q", "--template="]);
        // One config write and a HEAD file instead of five more git processes.
        let config_path = repo.root.join(".git/config");
        let existing = fs::read_to_string(&config_path).unwrap_or_default();
        let identity = "[user]\n\tname = Kalibr Test\n\temail = test@example.invalid\n[commit]\n\tgpgsign = false\n";
        assert!(fs::write(&config_path, format!("{existing}{identity}")).is_ok());
        repo.set_head("main");
        repo
    }

    fn set_head(&self, branch: &str) {
        let head = self.root.join(".git/HEAD");
        assert!(fs::write(head, format!("ref: refs/heads/{branch}\n")).is_ok());
    }

    /// Strip repository-selection variables and config overrides, then isolate from
    /// user/system Git configuration.
    fn isolate(&self, cmd: &mut Command) {
        scrub_git_env(cmd);
        // The env var would override the `--template=` passed to `git init`.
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

    fn write(&self, rel: &str, content: &str) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            assert!(fs::create_dir_all(parent).is_ok());
        }
        assert!(fs::write(path, content).is_ok());
    }

    fn kalibr(&self, args: &[&str]) -> Output {
        self.kalibr_with_env(args, &[])
    }

    fn kalibr_with_env(&self, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kalibr"));
        self.isolate(&mut cmd);
        cmd.envs(env.iter().copied());
        match cmd.arg("--repo").arg(&self.root).args(args).output() {
            Ok(out) => out,
            Err(err) => panic!("failed to run kalibr: {err}"),
        }
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let out = self.kalibr(args);
        match serde_json::from_slice(&out.stdout) {
            Ok(value) => value,
            Err(err) => panic!(
                "invalid JSON ({err}): {}",
                String::from_utf8_lossy(&out.stdout)
            ),
        }
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// Repo on branch `feature` with open item `A` and a change under `crates/core/`.
fn changed_repo(label: &str) -> TempRepo {
    let repo = TempRepo::new(label);
    repo.write(
        "docs/work-items/A.md",
        "+++\nid = \"A\"\ntitle = \"T\"\npriority = \"p0\"\nrank = 1\n+++\n\nBody\n",
    );
    repo.write("crates/core/a.rs", "fn a() {}\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "chore: seed"]);
    // Branch `feature` at the same commit, as a loose ref, then switch to it.
    let tip = fs::read_to_string(repo.root.join(".git/refs/heads/main")).unwrap_or_default();
    assert!(fs::write(repo.root.join(".git/refs/heads/feature"), tip).is_ok());
    repo.set_head("feature");
    repo.write("crates/core/a.rs", "fn changed() {}\n");
    repo
}

const RECORD: [&str; 9] = [
    "review",
    "record",
    "A",
    "--impl",
    "claude-opus",
    "--reviewer",
    "codex/gpt-6.2-sol",
    "--verdict",
    "accept",
];

#[test]
fn status_json_reports_required_with_the_documented_shape() {
    let repo = changed_repo("status");
    let value = repo.json(&["--json", "review", "status", "A"]);
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["ok"], true);
    let data = &value["data"];
    assert_eq!(data["work_item"], "A");
    assert_eq!(data["base"], "main");
    assert_eq!(data["status"], "required");
    assert_eq!(
        data["changed_paths"],
        serde_json::json!(["crates/core/a.rs"])
    );
    assert_eq!(
        data["matched_paths"],
        serde_json::json!(["crates/core/a.rs"])
    );
    assert!(data["merge_base"].is_string());
    assert!(data["fingerprint"].is_string());
    assert!(data["receipt"].is_null());
}

#[test]
fn record_json_returns_the_receipt_and_status_agrees() {
    let repo = changed_repo("record");
    let mut args = vec!["--json"];
    args.extend(RECORD);
    args.extend(["--rounds", "2", "--summary", "all good"]);
    let value = repo.json(&args);
    assert_eq!(value["ok"], true);
    let data = &value["data"];
    assert_eq!(data["status"], "approved");
    let receipt = &data["receipt"];
    assert_eq!(receipt["work_item"], "A");
    assert_eq!(receipt["impl_model"], "claude-opus");
    assert_eq!(receipt["reviewer_model"], "codex/gpt-6.2-sol");
    assert_eq!(receipt["impl_family"], "anthropic");
    assert_eq!(receipt["reviewer_family"], "openai");
    assert_eq!(receipt["verdict"], "accept");
    assert_eq!(receipt["rounds"], 2);
    assert_eq!(receipt["summary"], "all good");
    assert_eq!(receipt["base"], "main");
    assert!(receipt["recorded_at_unix"].is_u64());
    assert_eq!(receipt["fingerprint"], data["fingerprint"]);

    let status = repo.json(&["--json", "review", "status", "A"]);
    assert_eq!(status["data"], *data);
}

#[test]
fn human_output_and_exit_codes_for_non_approved_statuses() {
    let repo = changed_repo("human");
    let out = repo.kalibr(&RECORD);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.starts_with("review A: approved (base main, merge-base "),
        "{text}"
    );
    assert!(text.contains("crates/core/a.rs"), "{text}");
    assert!(text.contains("verdict accept"), "{text}");

    // A blocking verdict is data, not a failure: still exit 0.
    let out = repo.kalibr(&[
        "review",
        "record",
        "A",
        "--impl",
        "claude-opus",
        "--reviewer",
        "gpt-5",
        "--verdict",
        "fix_before_merge",
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains(": blocked "));
}

#[test]
fn errors_exit_nonzero_with_an_error_envelope() {
    let repo = changed_repo("errors");
    for args in [
        vec!["--json", "review", "status", "NOPE"],
        vec!["--json", "review", "status", "A", "--base=-x"],
        vec![
            "--json",
            "review",
            "record",
            "A",
            "--impl",
            "",
            "--reviewer",
            "gpt-5",
            "--verdict",
            "accept",
        ],
    ] {
        let out = repo.kalibr(&args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
            panic!("error output is not JSON for {args:?}");
        };
        assert_eq!(value["ok"], false);
        assert!(value["error"].is_string());
    }
    // A verdict outside the allowed set is a usage error (clap exit code 2).
    let out = repo.kalibr(&[
        "review",
        "record",
        "A",
        "--impl",
        "a",
        "--reviewer",
        "b",
        "--verdict",
        "maybe",
    ]);
    assert_eq!(out.status.code(), Some(2));
}

#[cfg(unix)]
#[test]
fn a_temp_dir_inside_the_worktree_is_rejected() {
    let repo = changed_repo("tmpdir");
    let scratch = repo.root.join("scratch");
    assert!(fs::create_dir(&scratch).is_ok());
    let out = repo.kalibr_with_env(
        &["--json", "review", "status", "A"],
        &[("TMPDIR", scratch.as_path())],
    );
    assert_eq!(out.status.code(), Some(1));
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        panic!("error output is not JSON");
    };
    assert_eq!(value["ok"], false);
    let message = value["error"].as_str().unwrap_or_default();
    assert!(message.contains("not supported by review"), "{message}");
    assert!(message.contains("TMPDIR"), "{message}");
    // No snapshot directory was created inside the repository. (The macOS `/usr/bin/git`
    // launcher may drop an `xcrun_db` cache into TMPDIR, so the directory itself can be
    // non-empty; validation runs before any git process in this tool.)
    let created: Vec<String> = fs::read_dir(&scratch)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("kalibr-review-snap-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(created.is_empty(), "{created:?}");
}
