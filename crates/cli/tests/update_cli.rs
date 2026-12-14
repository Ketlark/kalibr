mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{TempDir, TempRepo, git_command, kalibr_command, parse_json};
use kalibr_core::git::scrub_git_env;

fn bare_repo_with_tags(tags: &[&str]) -> (TempDir, PathBuf) {
    let dir = TempDir::new("update-remote");
    let bare = dir.path().join("remote.git");
    let bare_str = bare.to_str().unwrap_or_default();
    let out = git_command()
        .args(["init", "-q", "--bare", bare_str])
        .output();
    match out {
        Ok(o) if o.status.success() => {}
        Ok(o) => panic!(
            "git init --bare failed: {}",
            String::from_utf8_lossy(&o.stderr)
        ),
        Err(err) => panic!("failed to spawn git init --bare: {err}"),
    }

    if !tags.is_empty() {
        let seed = TempRepo::new();
        seed.commit_empty("seed");
        for tag in tags {
            seed.git(&["tag", tag]);
        }
        seed.git(&["push", "-q", bare_str, "HEAD:refs/heads/main", "--tags"]);
    }

    (dir, bare)
}

fn current_is_prerelease() -> bool {
    env!("CARGO_PKG_VERSION").contains('-')
}

fn copy_isolated_kalibr_bin(dir: &Path) -> PathBuf {
    let name = if cfg!(windows) {
        "kalibr.exe"
    } else {
        "kalibr"
    };
    let dest = dir.join(name);
    if let Err(err) = fs::copy(env!("CARGO_BIN_EXE_kalibr"), &dest) {
        panic!("failed to copy kalibr binary to {}: {err}", dest.display());
    }
    dest
}

fn isolated_kalibr_command(exe: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(exe);
    scrub_git_env(&mut cmd);
    cmd.env_remove("GIT_TEMPLATE_DIR");
    cmd.env_remove("GIT_DEFAULT_REF_FORMAT");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    cmd.env("GIT_CONFIG_GLOBAL", "");
    cmd.arg("--repo").arg(cwd);
    cmd
}

#[test]
fn update_check_json_against_local_bare_repo() {
    let work_dir = TempDir::new("update-work");

    // 1. Newer stable tag present.
    let (_d1, bare1) = bare_repo_with_tags(&["v0.0.1", "v99.0.0", "latest"]);
    let out = kalibr_command(&work_dir)
        .env("KALIBR_UPDATE_REPO", &bare1)
        .args(["--json", "update", "--check"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let val = parse_json(&out);
    assert_eq!(val["schema_version"], 1);
    assert_eq!(val["ok"], true);
    assert_eq!(val["data"]["current"], env!("CARGO_PKG_VERSION"));
    assert_eq!(val["data"]["latest"], "99.0.0");
    assert_eq!(val["data"]["update_available"], true);
    assert!(
        matches!(
            val["data"]["install_method"].as_str(),
            Some("installer" | "cargo" | "unknown")
        ),
        "{val}"
    );

    // 2. Only prerelease newer (with an older stable tag v0.0.1).
    let (_d2, bare2) = bare_repo_with_tags(&["v0.0.1", "v99.0.0-rc.1"]);
    let out = kalibr_command(&work_dir)
        .env("KALIBR_UPDATE_REPO", &bare2)
        .args(["--json", "update", "--check"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(0));
    let val = parse_json(&out);
    if current_is_prerelease() {
        assert_eq!(val["data"]["latest"], "99.0.0-rc.1");
        assert_eq!(val["data"]["update_available"], true);
    } else {
        assert_eq!(val["data"]["latest"], "0.0.1");
        assert_eq!(val["data"]["update_available"], false);
    }

    // 3. Only prerelease tags in remote (no stable tag).
    let (_d3, bare3) = bare_repo_with_tags(&["v99.0.0-rc.1"]);
    let out = kalibr_command(&work_dir)
        .env("KALIBR_UPDATE_REPO", &bare3)
        .args(["--json", "update", "--check"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(0));
    let val = parse_json(&out);
    if current_is_prerelease() {
        assert_eq!(val["data"]["latest"], "99.0.0-rc.1");
        assert_eq!(val["data"]["update_available"], true);
    } else {
        assert_eq!(val["data"]["latest"], serde_json::Value::Null);
        assert_eq!(val["data"]["update_available"], false);
    }

    // 4. None newer (current tag matches running version).
    let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let (_d4, bare4) = bare_repo_with_tags(&["v0.0.1", &current_tag]);
    let out = kalibr_command(&work_dir)
        .env("KALIBR_UPDATE_REPO", &bare4)
        .args(["--json", "update", "--check"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(0));
    let val = parse_json(&out);
    assert_eq!(val["data"]["latest"], env!("CARGO_PKG_VERSION"));
    assert_eq!(val["data"]["update_available"], false);

    // 5. Empty bare repo (no tags).
    let (_d5, bare5) = bare_repo_with_tags(&[]);
    let out = kalibr_command(&work_dir)
        .env("KALIBR_UPDATE_REPO", &bare5)
        .args(["--json", "update", "--check"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(0));
    let val = parse_json(&out);
    assert_eq!(val["data"]["latest"], serde_json::Value::Null);
    assert_eq!(val["data"]["update_available"], false);

    // 6. Unreachable URL -> clean error envelope, non-zero exit.
    let missing_repo = work_dir.path().join("does-not-exist.git");
    let out = kalibr_command(&work_dir)
        .env("KALIBR_UPDATE_REPO", &missing_repo)
        .args(["--json", "update", "--check"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let err = parse_json(&out);
    assert_eq!(err["schema_version"], 1);
    assert_eq!(err["ok"], false);
    assert!(
        err["error"].as_str().is_some_and(|m| !m.trim().is_empty()),
        "{err}"
    );

    // 7. Leading-dash KALIBR_UPDATE_REPO is passed after `--` and not parsed as a git flag.
    let out = kalibr_command(&work_dir)
        .env("KALIBR_UPDATE_REPO", "--upload-pack=sh")
        .args(["--json", "update", "--check"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(1));
    let err = parse_json(&out);
    assert_eq!(err["ok"], false);
    let msg = err["error"].as_str().unwrap_or_default();
    assert!(
        !msg.contains("unknown option"),
        "repo override must follow `--`: {msg}"
    );
}

#[test]
fn update_human_mode_and_missing_updater_guidance() {
    let work_dir = TempDir::new("update-human");
    // Isolated binary directory guaranteed to contain no sibling `kalibr-update`.
    let bin_dir = TempDir::new("update-isolated-bin");
    let isolated_exe = copy_isolated_kalibr_bin(bin_dir.path());

    // Up to date.
    let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let (_d1, bare1) = bare_repo_with_tags(&[&current_tag]);
    let out = isolated_kalibr_command(&isolated_exe, work_dir.path())
        .env("KALIBR_UPDATE_REPO", &bare1)
        .args(["update"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("up to date"), "{stdout}");

    // Update available without updater binary -> prints exact cargo install command pointing at
    // compiled-in CARGO_PKG_REPOSITORY (never the KALIBR_UPDATE_REPO tag-source override).
    let (_d2, bare2) = bare_repo_with_tags(&["v99.0.0"]);
    let out = isolated_kalibr_command(&isolated_exe, work_dir.path())
        .env("KALIBR_UPDATE_REPO", &bare2)
        .args(["update"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let expected_cmd = format!(
        "cargo install --git {} kalibr --force",
        env!("CARGO_PKG_REPOSITORY")
    );
    assert!(
        stdout.contains(&expected_cmd),
        "expected `{expected_cmd}` in stdout: {stdout}"
    );
    assert!(
        !stdout.contains(&bare2.display().to_string()),
        "cargo install command must not use KALIBR_UPDATE_REPO override: {stdout}"
    );

    // A symlinked updater next to kalibr is rejected (treated as absent).
    #[cfg(unix)]
    {
        let dummy_target = bin_dir.path().join("dummy-target");
        assert!(fs::write(&dummy_target, "#!/bin/sh\nexit 99\n").is_ok());
        let symlink_updater = bin_dir.path().join("kalibr-update");
        assert!(std::os::unix::fs::symlink(&dummy_target, &symlink_updater).is_ok());

        let check_out = isolated_kalibr_command(&isolated_exe, work_dir.path())
            .env("KALIBR_UPDATE_REPO", &bare2)
            .args(["--json", "update", "--check"])
            .output()
            .unwrap_or_else(|e| panic!("spawn failed: {e}"));
        assert_eq!(check_out.status.code(), Some(0));
        let check_json = parse_json(&check_out);
        assert_eq!(check_json["data"]["install_method"], "unknown");

        let run_out = isolated_kalibr_command(&isolated_exe, work_dir.path())
            .env("KALIBR_UPDATE_REPO", &bare2)
            .args(["update"])
            .output()
            .unwrap_or_else(|e| panic!("spawn failed: {e}"));
        assert_eq!(run_out.status.code(), Some(0));
        let run_stdout = String::from_utf8_lossy(&run_out.stdout);
        assert!(run_stdout.contains(&expected_cmd), "{run_stdout}");
    }

    // `--json` without `--check` emits a clean error envelope.
    let out = isolated_kalibr_command(&isolated_exe, work_dir.path())
        .env("KALIBR_UPDATE_REPO", &bare2)
        .args(["--json", "update"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let err = parse_json(&out);
    assert_eq!(err["schema_version"], 1);
    assert_eq!(err["ok"], false);
    assert!(
        err["error"].as_str().is_some_and(|m| m.contains("--check")),
        "{err}"
    );
}

#[test]
fn old_self_update_command_is_not_aliased() {
    let dir = TempDir::new("no-self-update-alias");
    let out = kalibr_command(&dir)
        .args(["--json", "self-update", "--check"])
        .output()
        .unwrap_or_else(|e| panic!("spawn failed: {e}"));
    assert_eq!(out.status.code(), Some(2));
    let err = parse_json(&out);
    assert_eq!(err["ok"], false);
}

#[test]
fn json_and_non_tty_runs_emit_no_notice_and_make_no_network_attempt() {
    let dir = TempDir::new("update-no-notice");
    assert_eq!(
        kalibr_command(&dir)
            .args(["init"])
            .output()
            .unwrap_or_else(|e| panic!("spawn failed: {e}"))
            .status
            .code(),
        Some(0)
    );

    let state_home = TempDir::new("update-state-home");
    let failing_repo = dir.path().join("unreachable-repo.git");

    for args in [vec!["--json", "config"], vec!["config"]] {
        let out = kalibr_command(&dir)
            .env_remove("CI")
            .env_remove("KALIBR_NO_UPDATE_CHECK")
            .env("XDG_CONFIG_HOME", state_home.path())
            .env("APPDATA", state_home.path())
            .env("KALIBR_UPDATE_REPO", &failing_repo)
            .args(&args)
            .output()
            .unwrap_or_else(|e| panic!("spawn failed: {e}"));
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert!(
            out.stderr.is_empty(),
            "{args:?} stderr was not empty: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        if args.contains(&"--json") {
            let val = parse_json(&out);
            assert_eq!(val["schema_version"], 1);
            assert_eq!(val["ok"], true);
        }
    }

    // No state directory or check timestamp file was created because eligibility stopped before I/O.
    assert!(
        fs::read_dir(state_home.path())
            .map(|mut d| d.next().is_none())
            .unwrap_or(false),
        "expected no update state file to be written in --json or non-TTY runs"
    );
}
