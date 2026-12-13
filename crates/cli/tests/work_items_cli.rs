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
        assert!(fs::write(repo.root.join(".delivery.toml"), "").is_ok());
        repo.git(&["init", "-q", "--template="]);
        repo.git(&["config", "user.name", "Kalibr Test"]);
        repo.git(&["config", "user.email", "test@example.invalid"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo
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

    fn write_item(&self, id: &str, rank: u32, deps: &str) {
        let content = format!(
            "+++\nid = \"{id}\"\ntitle = \"Title {id}\"\npriority = \"p0\"\nrank = {rank}\ndepends_on = [{deps}]\n+++\n\nBody {id}\n"
        );
        let path = self.root.join("docs/work-items").join(format!("{id}.md"));
        assert!(fs::write(path, content).is_ok());
    }

    fn kalibr(&self, args: &[&str]) -> Output {
        self.kalibr_with_env(args, &[])
    }

    fn kalibr_with_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.kalibr_at(&self.root, args, env)
    }

    fn kalibr_at(&self, repo: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kalibr"));
        self.isolate(&mut cmd);
        // Applied after isolation so a test can deliberately leak a variable.
        cmd.envs(env.iter().copied());
        match cmd.arg("--repo").arg(repo).args(args).output() {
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

fn seeded() -> TempRepo {
    let repo = TempRepo::new("seeded");
    repo.write_item("A", 1, "");
    repo.write_item("B", 2, "\"A\"");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "chore: seed"]);
    repo
}

#[test]
fn ready_json_lists_ready_items_in_envelope() {
    let repo = seeded();
    let value = repo.json(&["--json", "ready"]);
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["ok"], true);
    let items = &value["data"]["items"];
    assert_eq!(items.as_array().map(Vec::len), Some(1));
    assert_eq!(items[0]["meta"]["id"], "A");
    assert_eq!(items[0]["state"], "ready");
    assert_eq!(items[0]["path"], "docs/work-items/A.md");
}

#[test]
fn board_json_contains_items_delivered_and_cycles() {
    let repo = seeded();
    let value = repo.json(&["--json", "board"]);
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["items"].as_array().map(Vec::len), Some(2));
    assert_eq!(value["data"]["items"][1]["state"], "blocked");
    assert_eq!(value["data"]["items"][1]["unmet_dependencies"][0], "A");
    assert_eq!(value["data"]["delivered"], serde_json::json!([]));
    assert_eq!(value["data"]["cycles"], serde_json::json!([]));
}

#[test]
fn show_json_returns_item_and_unknown_id_fails_with_error_envelope() {
    let repo = seeded();
    let value = repo.json(&["--json", "show", "B"]);
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["meta"]["id"], "B");
    assert_eq!(value["data"]["body"], "Body B\n");

    let out = repo.kalibr(&["--json", "show", "NOPE"]);
    assert!(!out.status.success());
    let Ok(err) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        panic!("error output is not JSON");
    };
    assert_eq!(err["schema_version"], 1);
    assert_eq!(err["ok"], false);
    assert!(err["error"].as_str().is_some_and(|m| m.contains("NOPE")));
}

#[test]
fn human_output_is_readable() {
    let repo = seeded();
    let ready = String::from_utf8_lossy(&repo.kalibr(&["ready"]).stdout).into_owned();
    assert!(ready.contains("A [p0/1] ready Title A"), "{ready}");
    assert!(!ready.contains("Title B"), "{ready}");

    let board = String::from_utf8_lossy(&repo.kalibr(&["board"]).stdout).into_owned();
    assert!(board.contains("READY (1)"), "{board}");
    assert!(board.contains("BLOCKED (1)"), "{board}");
    assert!(board.contains("(waiting on: A)"), "{board}");

    let show = String::from_utf8_lossy(&repo.kalibr(&["show", "B"]).stdout).into_owned();
    assert!(show.contains("depends_on: A"), "{show}");
    assert!(show.contains("Body B"), "{show}");
}

#[test]
fn board_reports_cycles() {
    let repo = TempRepo::new("cycle");
    repo.write_item("A", 1, "\"B\"");
    repo.write_item("B", 2, "\"A\"");
    let value = repo.json(&["--json", "board"]);
    assert_eq!(value["data"]["cycles"], serde_json::json!([["A", "B"]]));
    let human = String::from_utf8_lossy(&repo.kalibr(&["board"]).stdout).into_owned();
    assert!(human.contains("CYCLES (1)"), "{human}");
    assert!(human.contains("A <-> B"), "{human}");
}

#[test]
fn ambient_git_environment_does_not_redirect_the_repository() {
    let repo = TempRepo::new("env-leak");
    repo.write_item("A", 1, "");
    repo.write_item("B", 2, "\"A\"");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "feat: deliver A\n\nWork-Item: A"]);
    let decoy = TempRepo::new("env-decoy");
    let Some(decoy_git) = decoy.root.join(".git").to_str().map(str::to_string) else {
        panic!("non-UTF-8 temp path");
    };

    // The kalibr process is started with GIT_DIR pointing at an unrelated (empty) repository.
    let out = repo.kalibr_with_env(&["--json", "board"], &[("GIT_DIR", decoy_git.as_str())]);
    let value = parse(&out);
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!(value["data"]["delivered"], serde_json::json!(["A"]));
}

#[test]
fn ambient_git_config_overrides_are_ignored() {
    let repo = seeded();
    // `core.bare=true` injected through the environment would make `--show-toplevel` fail.
    let leaks = [
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "core.bare"),
        ("GIT_CONFIG_VALUE_0", "true"),
        ("GIT_CONFIG_PARAMETERS", "'core.bare=true'"),
    ];
    let out = repo.kalibr_with_env(&["--json", "ready"], &leaks);
    let value = parse(&out);
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!(value["data"]["items"][0]["meta"]["id"], "A");
}

fn parse(out: &Output) -> serde_json::Value {
    match serde_json::from_slice(&out.stdout) {
        Ok(value) => value,
        Err(err) => panic!(
            "invalid JSON ({err}): {}",
            String::from_utf8_lossy(&out.stdout)
        ),
    }
}

#[test]
fn non_repository_directory_reports_the_git_error_not_init_hint() {
    let dir = TempRepo::uninitialized("nogit");
    let inside_repo = {
        let mut cmd = Command::new("git");
        dir.isolate(&mut cmd);
        cmd.arg("-C")
            .arg(&dir.root)
            .args(["rev-parse", "--git-dir"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(true)
    };
    if inside_repo {
        return; // The OS temp dir lives inside a repository: nothing to assert.
    }
    for cmd in ["ready", "board"] {
        let out = dir.kalibr(&["--json", cmd]);
        assert!(!out.status.success());
        let value = parse(&out);
        assert_eq!(value["ok"], false);
        let message = value["error"].as_str().unwrap_or_default();
        assert!(message.contains("git"), "{message}");
        assert!(!message.contains("kalibr init"), "{message}");
    }
}

#[test]
fn subdirectory_with_its_own_config_is_rejected() {
    let repo = seeded();
    let sub = repo.root.join("sub");
    assert!(fs::create_dir_all(sub.join("docs/work-items")).is_ok());
    assert!(fs::write(sub.join(".delivery.toml"), "").is_ok());
    let out = repo.kalibr_at(&sub, &["--json", "ready"], &[]);
    assert!(!out.status.success());
    let value = parse(&out);
    assert_eq!(value["ok"], false);
    let message = value["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("not the repository top-level"),
        "{message}"
    );
}

#[test]
fn linked_worktree_works() {
    let repo = seeded();
    let linked = repo.base.join("linked-wt");
    let Some(linked_str) = linked.to_str() else {
        panic!("non-UTF-8 temp path");
    };
    repo.git(&["worktree", "add", "-q", "-b", "wt-branch", linked_str]);
    assert!(linked.join(".git").is_file());
    let value = parse(&repo.kalibr_at(&linked, &["--json", "ready"], &[]));
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!(value["data"]["items"][0]["meta"]["id"], "A");
}
