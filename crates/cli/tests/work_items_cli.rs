mod common;

use std::fs;
use std::process::Output;

use common::{TempDir, TempRepo, git_command, kalibr, kalibr_command, parse_json};
use serde_json::Value;

fn write_ranked_item(repo: &TempRepo, id: &str, rank: u32, deps: &str) {
    let extra = format!("title = \"Title {id}\"\nrank = {rank}\ndepends_on = [{deps}]\n");
    repo.write_item(id, &extra, &format!("Body {id}\n"));
}

fn seeded() -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config("");
    write_ranked_item(&repo, "A", 1, "");
    write_ranked_item(&repo, "B", 2, "\"A\"");
    repo.commit_empty("chore: seed");
    repo
}

fn json(repo: &TempRepo, args: &[&str]) -> Value {
    parse_json(&kalibr(repo, args))
}

fn kalibr_with_env(repo: &TempRepo, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = kalibr_command(repo);
    // Applied after isolation so a test can deliberately leak a variable.
    cmd.envs(env.iter().copied());
    match cmd.args(args).output() {
        Ok(out) => out,
        Err(err) => panic!("failed to run kalibr: {err}"),
    }
}

#[test]
fn ready_json_lists_ready_items_in_envelope() {
    let repo = seeded();
    let value = json(&repo, &["--json", "ready"]);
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
    let value = json(&repo, &["--json", "board"]);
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
    let (ok_out, err_out) = std::thread::scope(|s| {
        let ok = s.spawn(|| kalibr(&repo, &["--json", "show", "B"]));
        let err = s.spawn(|| kalibr(&repo, &["--json", "show", "NOPE"]));
        let Ok(ok) = ok.join() else {
            panic!("show B worker panicked");
        };
        let Ok(err) = err.join() else {
            panic!("show NOPE worker panicked");
        };
        (ok, err)
    });
    let value = parse_json(&ok_out);
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["meta"]["id"], "B");
    assert_eq!(value["data"]["body"], "Body B\n");

    assert!(!err_out.status.success());
    let err = parse_json(&err_out);
    assert_eq!(err["schema_version"], 1);
    assert_eq!(err["ok"], false);
    assert!(err["error"].as_str().is_some_and(|m| m.contains("NOPE")));
}

#[test]
fn human_output_is_readable() {
    let repo = seeded();
    let (ready_out, board_out, show_out) = std::thread::scope(|s| {
        let r = s.spawn(|| kalibr(&repo, &["ready"]));
        let b = s.spawn(|| kalibr(&repo, &["board"]));
        let sh = s.spawn(|| kalibr(&repo, &["show", "B"]));
        let Ok(r) = r.join() else {
            panic!("ready worker panicked");
        };
        let Ok(b) = b.join() else {
            panic!("board worker panicked");
        };
        let Ok(sh) = sh.join() else {
            panic!("show worker panicked");
        };
        (r, b, sh)
    });
    let ready = String::from_utf8_lossy(&ready_out.stdout).into_owned();
    assert!(ready.contains("A [p0/1] ready Title A"), "{ready}");
    assert!(!ready.contains("Title B"), "{ready}");

    let board = String::from_utf8_lossy(&board_out.stdout).into_owned();
    assert!(board.contains("READY (1)"), "{board}");
    assert!(board.contains("BLOCKED (1)"), "{board}");
    assert!(board.contains("(waiting on: A)"), "{board}");

    let show = String::from_utf8_lossy(&show_out.stdout).into_owned();
    assert!(show.contains("depends_on: A"), "{show}");
    assert!(show.contains("Body B"), "{show}");
}

#[test]
fn board_reports_cycles() {
    let repo = TempRepo::new();
    repo.write_config("");
    write_ranked_item(&repo, "A", 1, "\"B\"");
    write_ranked_item(&repo, "B", 2, "\"A\"");
    let (json_out, human_out) = std::thread::scope(|s| {
        let j = s.spawn(|| kalibr(&repo, &["--json", "board"]));
        let h = s.spawn(|| kalibr(&repo, &["board"]));
        let Ok(j) = j.join() else {
            panic!("json board worker panicked");
        };
        let Ok(h) = h.join() else {
            panic!("human board worker panicked");
        };
        (j, h)
    });
    let value = parse_json(&json_out);
    assert_eq!(value["data"]["cycles"], serde_json::json!([["A", "B"]]));
    let human = String::from_utf8_lossy(&human_out.stdout).into_owned();
    assert!(human.contains("CYCLES (1)"), "{human}");
    assert!(human.contains("A <-> B"), "{human}");
}

#[test]
fn ambient_git_environment_does_not_redirect_the_repository() {
    let repo = TempRepo::new();
    repo.write_config("");
    write_ranked_item(&repo, "A", 1, "");
    write_ranked_item(&repo, "B", 2, "\"A\"");
    repo.commit_all("feat: deliver A\n\nWork-Item: A");
    let decoy = TempRepo::new();
    let Some(decoy_git) = decoy.root().join(".git").to_str().map(str::to_string) else {
        panic!("non-UTF-8 temp path");
    };

    // The kalibr process is started with GIT_DIR pointing at an unrelated (empty) repository.
    let out = kalibr_with_env(
        &repo,
        &["--json", "board"],
        &[("GIT_DIR", decoy_git.as_str())],
    );
    let value = parse_json(&out);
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
    let out = kalibr_with_env(&repo, &["--json", "ready"], &leaks);
    let value = parse_json(&out);
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!(value["data"]["items"][0]["meta"]["id"], "A");
}

#[test]
fn non_repository_directory_reports_the_git_error_not_init_hint() {
    let dir = TempDir::new("cli-work-items-nogit");
    let inside_repo = git_command()
        .arg("-C")
        .arg(dir.path())
        .args(["rev-parse", "--git-dir"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(true);
    if inside_repo {
        return; // The OS temp dir lives inside a repository: nothing to assert.
    }
    for cmd in ["ready", "board"] {
        let out = kalibr(&dir, &["--json", cmd]);
        assert!(!out.status.success());
        let value = parse_json(&out);
        assert_eq!(value["ok"], false);
        let message = value["error"].as_str().unwrap_or_default();
        assert!(message.contains("git"), "{message}");
        assert!(!message.contains("kalibr init"), "{message}");
    }
}

#[test]
fn subdirectory_with_its_own_config_is_rejected() {
    let repo = seeded();
    let sub = repo.root().join("sub");
    assert!(fs::create_dir_all(sub.join("docs/work-items")).is_ok());
    assert!(fs::write(sub.join(".delivery.toml"), "").is_ok());
    let out = kalibr(repo.at(&sub), &["--json", "ready"]);
    assert!(!out.status.success());
    let value = parse_json(&out);
    assert_eq!(value["ok"], false);
    let message = value["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("not the repository top-level"),
        "{message}"
    );
}
