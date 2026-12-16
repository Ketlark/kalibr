use std::fs;
use std::process::Output;

use crate::common::{TempDir, TempRepo, git_command, kalibr, kalibr_command, parse_json};
use serde_json::Value;

fn write_ranked_item(repo: &TempRepo, id: &str, rank: u32, deps: &str, source: &str) {
    let extra = format!(
        "title = \"Title {id}\"\nrank = {rank}\ndepends_on = [{deps}]\nsource = [{source}]\n"
    );
    repo.write_item(id, &extra, &format!("Body {id}\n"));
}

fn seeded() -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config("");
    write_ranked_item(&repo, "A", 1, "", "");
    write_ranked_item(&repo, "B", 2, "\"A\"", "\"docs/spec.md\", \"docs/adr.md\"");
    write_ranked_item(&repo, "C", 3, "\"A\"", "");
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
    assert_eq!(value["schema_version"], 2);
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
    assert_eq!(value["data"]["items"].as_array().map(Vec::len), Some(3));
    assert_eq!(value["data"]["items"][1]["state"], "blocked");
    assert_eq!(value["data"]["items"][1]["unmet_dependencies"][0], "A");
    assert_eq!(value["data"]["items"][2]["state"], "blocked");
    assert_eq!(value["data"]["items"][2]["unmet_dependencies"][0], "A");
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
    assert_eq!(err["schema_version"], 2);
    assert_eq!(err["ok"], false);
    assert!(err["error"].as_str().is_some_and(|m| m.contains("NOPE")));
}

#[test]
fn human_output_is_readable() {
    let repo = seeded();
    let (ready_out, board_out, show_a_out, show_b_out) = std::thread::scope(|s| {
        let r = s.spawn(|| kalibr(&repo, &["ready"]));
        let b = s.spawn(|| kalibr(&repo, &["board"]));
        let sha = s.spawn(|| kalibr(&repo, &["show", "A"]));
        let shb = s.spawn(|| kalibr(&repo, &["show", "B"]));
        let Ok(r) = r.join() else {
            panic!("ready worker panicked");
        };
        let Ok(b) = b.join() else {
            panic!("board worker panicked");
        };
        let Ok(sha) = sha.join() else {
            panic!("show A worker panicked");
        };
        let Ok(shb) = shb.join() else {
            panic!("show B worker panicked");
        };
        (r, b, sha, shb)
    });
    let ready = String::from_utf8_lossy(&ready_out.stdout).into_owned();
    assert!(ready.contains("A [p0/1] ready Title A"), "{ready}");
    assert!(!ready.contains("Title B"), "{ready}");
    assert!(!ready.contains("Title C"), "{ready}");

    let board = String::from_utf8_lossy(&board_out.stdout).into_owned();
    let ready_pos = board
        .find("READY (1)")
        .unwrap_or_else(|| panic!("missing READY (1) in:\n{board}"));
    let item_a_pos = board
        .find("  A [p0/1] ready Title A")
        .unwrap_or_else(|| panic!("missing ready A in:\n{board}"));
    let blocked_pos = board
        .find("BLOCKED (2)")
        .unwrap_or_else(|| panic!("missing BLOCKED (2) in:\n{board}"));
    let item_b_pos = board
        .find("  B [p0/2] blocked Title B (waiting on: A)")
        .unwrap_or_else(|| panic!("missing blocked B in:\n{board}"));
    let item_c_pos = board
        .find("  C [p0/3] blocked Title C (waiting on: A)")
        .unwrap_or_else(|| panic!("missing blocked C in:\n{board}"));
    assert!(
        ready_pos < item_a_pos
            && item_a_pos < blocked_pos
            && blocked_pos < item_b_pos
            && item_b_pos < item_c_pos,
        "{board}"
    );

    let show_a = String::from_utf8_lossy(&show_a_out.stdout).into_owned();
    assert!(show_a.contains("A [p0/1] ready Title A"), "{show_a}");
    assert!(!show_a.contains("depends_on:"), "{show_a}");
    assert!(!show_a.contains("source:"), "{show_a}");

    let show_b = String::from_utf8_lossy(&show_b_out.stdout).into_owned();
    assert!(show_b.contains("depends_on: A"), "{show_b}");
    assert!(
        show_b.contains("source: docs/spec.md, docs/adr.md"),
        "{show_b}"
    );
    assert!(show_b.contains("Body B"), "{show_b}");
}

#[test]
fn ready_empty_and_board_delivered_human_output() {
    let repo = TempRepo::new();
    repo.write_config("");
    repo.commit_empty("feat: deliver A\n\nWork-Item: A");
    let (ready_out, board_out) = std::thread::scope(|s| {
        let r = s.spawn(|| kalibr(&repo, &["ready"]));
        let b = s.spawn(|| kalibr(&repo, &["board"]));
        let Ok(r) = r.join() else {
            panic!("ready worker panicked");
        };
        let Ok(b) = b.join() else {
            panic!("board worker panicked");
        };
        (r, b)
    });
    assert_eq!(ready_out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&ready_out.stdout),
        "no ready work items\n"
    );

    assert_eq!(board_out.status.code(), Some(0));
    let board = String::from_utf8_lossy(&board_out.stdout);
    assert!(board.contains("READY (0)"), "{board}");
    assert!(board.contains("BLOCKED (0)"), "{board}");
    assert!(board.contains("DELIVERED (1)"), "{board}");
    assert!(board.lines().any(|line| line == "  A"), "{board}");
}

fn mixed_repo() -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config("");
    repo.write_item("A", "rank = 1\n", "Body A\n");
    repo.write_item("L", "priority = \"p3\"\nrank = 1\n", "Body L\n");
    repo.write_item(
        "W",
        "on_hold = \"owner decision pending\"\nrank = 2\n",
        "Body W\n",
    );
    repo.write_item(
        "D",
        "priority = \"p1\"\nrank = 3\ndepends_on = [\"L\"]\n",
        "Body D\n",
    );
    repo.commit_empty("chore: seed");
    repo
}

#[test]
fn ready_offers_p3_last_and_excludes_held_and_blocked_items_in_json_and_human_output() {
    let repo = mixed_repo();
    let (json_out, human_out) = std::thread::scope(|s| {
        let j = s.spawn(|| kalibr(&repo, &["--json", "ready"]));
        let h = s.spawn(|| kalibr(&repo, &["ready"]));
        let Ok(j) = j.join() else {
            panic!("ready --json worker panicked");
        };
        let Ok(h) = h.join() else {
            panic!("ready worker panicked");
        };
        (j, h)
    });
    let value = parse_json(&json_out);
    let ids: Vec<&str> = value["data"]["items"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|i| i["meta"]["id"].as_str())
        .collect();
    assert_eq!(ids, ["A", "L"]);
    let human = String::from_utf8_lossy(&human_out.stdout).into_owned();
    assert!(human.contains("A [p0/1] ready"), "{human}");
    assert!(human.contains("L [p3/1] ready"), "{human}");
    assert!(!human.contains("Title of W"), "{human}");
    assert!(!human.contains("Title of D"), "{human}");
}

#[test]
fn ready_is_empty_when_only_held_or_blocked_items_remain() {
    let repo = TempRepo::new();
    repo.write_config("");
    repo.write_item("W", "on_hold = \"owner decision pending\"\n", "Body W\n");
    repo.write_item("B", "depends_on = [\"W\"]\n", "Body B\n");
    repo.commit_empty("chore: seed");
    let (json_out, human_out) = std::thread::scope(|s| {
        let j = s.spawn(|| kalibr(&repo, &["--json", "ready"]));
        let h = s.spawn(|| kalibr(&repo, &["ready"]));
        let Ok(j) = j.join() else {
            panic!("ready --json worker panicked");
        };
        let Ok(h) = h.join() else {
            panic!("ready worker panicked");
        };
        (j, h)
    });
    assert_eq!(
        parse_json(&json_out)["data"],
        serde_json::json!({ "items": [] })
    );
    assert_eq!(human_out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&human_out.stdout),
        "no ready work items\n"
    );
}

#[test]
fn board_separates_held_items_from_ready_and_keeps_json_states() {
    let repo = mixed_repo();
    let (json_out, human_out) = std::thread::scope(|s| {
        let j = s.spawn(|| kalibr(&repo, &["--json", "board"]));
        let h = s.spawn(|| kalibr(&repo, &["board"]));
        let Ok(j) = j.join() else {
            panic!("board --json worker panicked");
        };
        let Ok(h) = h.join() else {
            panic!("board worker panicked");
        };
        (j, h)
    });
    // JSON: every open item, with its dependency-resolved state (no new state variant).
    let value = parse_json(&json_out);
    let states: Vec<(&str, &str)> = value["data"]["items"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|i| Some((i["meta"]["id"].as_str()?, i["state"].as_str()?)))
        .collect();
    assert_eq!(
        states,
        [
            ("A", "ready"),
            ("W", "ready"),
            ("D", "blocked"),
            ("L", "ready"),
        ]
    );
    let on_hold: Vec<(&str, &Value)> = value["data"]["items"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|i| Some((i["meta"]["id"].as_str()?, &i["meta"]["on_hold"])))
        .collect();
    assert_eq!(
        on_hold,
        [
            ("A", &Value::Null),
            ("W", &Value::from("owner decision pending")),
            ("D", &Value::Null),
            ("L", &Value::Null),
        ]
    );

    let board = String::from_utf8_lossy(&human_out.stdout).into_owned();
    let lines: Vec<&str> = board.lines().collect();
    assert_eq!(
        lines,
        [
            "READY (2)",
            "  A [p0/1] ready Title of A",
            "  L [p3/1] ready Title of L",
            "ON HOLD (1)",
            "  W [p0/2] ready Title of W (on hold: owner decision pending)",
            "BLOCKED (1)",
            "  D [p1/3] blocked Title of D (waiting on: L)",
            "DELIVERED (0)",
        ],
        "{board}"
    );
}

#[test]
#[ignore = "slow"]
fn new_on_hold_round_trips_through_show_and_only_p0_to_p3_are_priorities() {
    let repo = TempRepo::new();
    repo.write_config("");
    repo.commit_empty("chore: init");

    let created = json(
        &repo,
        &[
            "--json",
            "new",
            "HELD-1",
            "--title",
            "Held item",
            "--priority",
            "p0",
            "--on-hold",
            "owner decision: GO / NO-GO",
        ],
    );
    assert_eq!(created["data"]["meta"]["priority"], "p0");
    assert_eq!(
        created["data"]["meta"]["on_hold"],
        "owner decision: GO / NO-GO"
    );
    let shown = json(&repo, &["--json", "show", "HELD-1"]);
    assert_eq!(created["data"], shown["data"]);
    assert_eq!(shown["data"]["state"], "ready");
    assert_eq!(
        json(&repo, &["--json", "ready"])["data"],
        serde_json::json!({ "items": [] })
    );

    let plain = json(&repo, &["--json", "new", "PLAIN-1", "--title", "Plain"]);
    assert_eq!(plain["data"]["meta"]["on_hold"], Value::Null);

    let blank = kalibr(
        &repo,
        &["--json", "new", "BAD-1", "--title", "Bad", "--on-hold", " "],
    );
    assert_eq!(blank.status.code(), Some(1), "{:?}", blank.stderr);
    assert!(!repo.root().join("docs/work-items/BAD-1.md").exists());

    for (id, removed) in [("BAD-2", "waiting"), ("BAD-3", "later")] {
        let out = kalibr(&repo, &["new", id, "--title", "Bad", "--priority", removed]);
        assert_eq!(out.status.code(), Some(2), "{removed}");
        assert!(
            !repo
                .root()
                .join(format!("docs/work-items/{id}.md"))
                .exists()
        );
    }
    let low = json(
        &repo,
        &[
            "--json",
            "new",
            "LOW-1",
            "--title",
            "Low",
            "--priority",
            "p3",
        ],
    );
    assert_eq!(low["data"]["meta"]["priority"], "p3");
}

#[test]
fn board_reports_cycles() {
    let repo = TempRepo::new();
    repo.write_config("");
    write_ranked_item(&repo, "A", 1, "\"B\"", "");
    write_ranked_item(&repo, "B", 2, "\"A\"", "");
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
    write_ranked_item(&repo, "A", 1, "", "");
    write_ranked_item(&repo, "B", 2, "\"A\"", "");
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

#[test]
#[ignore = "slow"]
fn new_creates_item_matches_show_shape_and_refuses_invalid_inputs() {
    let repo = TempRepo::new();
    repo.write_config("");
    repo.commit_empty("chore: init");

    // JSON creation with optional flags
    let out = kalibr(
        &repo,
        &[
            "--json",
            "new",
            "FEAT-A",
            "--title",
            "Add feature \"A\"",
            "--priority",
            "p2",
            "--rank",
            "15",
            "--lane",
            "cli",
            "--depends-on",
            "BASE-1",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "new failed: {:?}", out.stderr);
    let created = parse_json(&out);
    assert_eq!(created["schema_version"], 2);
    assert_eq!(created["ok"], true);
    assert_eq!(created["data"]["meta"]["id"], "FEAT-A");
    assert_eq!(created["data"]["meta"]["title"], "Add feature \"A\"");
    assert_eq!(created["data"]["meta"]["priority"], "p2");
    assert_eq!(created["data"]["meta"]["rank"], 15);
    assert_eq!(created["data"]["meta"]["lane"], "cli");
    assert_eq!(
        created["data"]["meta"]["depends_on"],
        serde_json::json!(["BASE-1"])
    );
    assert_eq!(created["data"]["state"], "blocked");
    assert_eq!(created["data"]["path"], "docs/work-items/FEAT-A.md");

    // `show` returns the exact same payload
    let shown = json(&repo, &["--json", "show", "FEAT-A"]);
    assert_eq!(created["data"], shown["data"]);

    // Human mode creation
    let human_out = kalibr(&repo, &["new", "FEAT-B", "--title", "Second item"]);
    assert_eq!(human_out.status.code(), Some(0));
    let human_stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(human_stdout.contains("created "), "{human_stdout}");
    assert!(
        human_stdout.contains("FEAT-B [p1/0] ready Second item"),
        "{human_stdout}"
    );

    // Refuses existing file, invalid ID, and multiline title
    for bad_args in [
        vec!["--json", "new", "FEAT-A", "--title", "Duplicate"],
        vec!["--json", "new", "..", "--title", "Traversal"],
        vec!["--json", "new", "a/b", "--title", "Slash"],
        vec!["--json", "new", "FEAT-C", "--title", "line1\nline2"],
    ] {
        let err_out = kalibr(&repo, &bad_args);
        assert_eq!(err_out.status.code(), Some(1), "{bad_args:?}");
        let err_json = parse_json(&err_out);
        assert_eq!(err_json["ok"], false, "{bad_args:?}: {err_json}");
    }
}

#[test]
fn show_of_a_delivered_item_is_an_error_envelope_naming_the_commit() {
    let repo = seeded();
    repo.commit_empty("feat: deliver Z\n\nWork-Item: Z");
    let commit = repo.git(&["rev-parse", "HEAD"]);

    let out = kalibr(&repo, &["--json", "show", "Z"]);

    assert_eq!(out.status.code(), Some(1));
    let value = parse_json(&out);
    assert_eq!(value["ok"], false);
    let message = value["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("already delivered") && message.contains(&commit),
        "{message}"
    );
}

#[test]
fn show_of_a_delivered_item_prints_its_historical_fiche() {
    let repo = seeded();
    repo.commit_all("chore: track the fiches");
    repo.git(&["rm", "-q", "docs/work-items/A.md"]);
    let commit = repo.commit_all("feat: deliver A\n\nWork-Item: A");

    let out = kalibr(&repo, &["--json", "show", "A"]);
    assert_eq!(out.status.code(), Some(0));
    let value = parse_json(&out);
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["state"], "delivered");
    assert_eq!(value["data"]["delivered_commit"], commit);
    assert_eq!(value["data"]["meta"]["title"], "Title A");
    assert_eq!(value["data"]["path"], "docs/work-items/A.md");

    let human = kalibr(&repo, &["show", "A"]);
    assert_eq!(human.status.code(), Some(0));
    let text = String::from_utf8_lossy(&human.stdout).into_owned();
    assert!(text.contains("A [p0/1] delivered Title A"), "{text}");
    assert!(
        text.contains(&format!("delivered_commit: {commit}")),
        "{text}"
    );
    assert!(text.contains("Body A"), "{text}");

    // An open item has no delivered_commit line and a null JSON key.
    let open = json(&repo, &["--json", "show", "B"]);
    assert_eq!(open["data"]["delivered_commit"], Value::Null);
    let open_text = kalibr(&repo, &["show", "B"]);
    assert!(!String::from_utf8_lossy(&open_text.stdout).contains("delivered_commit"));
}

/// Human `show` prints the declared `paths` (an empty list as plain words, not an empty value),
/// and nothing for an item that declares none.
#[test]
fn show_prints_the_declared_item_paths() {
    let repo = seeded();
    repo.write_item("P1", "paths = [\"docs/**\", \"a.rs\"]\n", "Body\n");
    repo.write_item("P0", "paths = []\n", "Body\n");
    let text = |id: &str| {
        let out = kalibr(&repo, &["show", id]);
        assert_eq!(out.status.code(), Some(0));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    assert!(
        text("P1").contains("paths: docs/**, a.rs\n"),
        "{}",
        text("P1")
    );
    assert!(
        text("P0").contains("paths: (item file only)\n"),
        "{}",
        text("P0")
    );
    assert!(!text("A").contains("paths"), "{}", text("A"));
}
