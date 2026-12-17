//! End-to-end tests for `kalibr mcp`: spawn the real binary on a temporary repository and drive
//! it over newline-delimited JSON-RPC. Framing, dispatch and argument-validation matrices are
//! owned by the unit tests in `crates/cli/src/mcp/`; this file proves the wiring: the real
//! process, stream routing (stdout carries only JSON-RPC lines), and the delivery loop.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

use serde_json::{Value, json};

use crate::common::{
    TempRepo, gate_cmd_exit, gate_cmd_seq, gate_cmd_stderr, gate_cmd_stdout, kalibr,
    kalibr_command, parse_json, toml_quote,
};

const ID: &str = "FEAT-1";
const MESSAGE: &str = "feat(core): deliver the feature";
const GATE_NOISE: &str = "GATE-NOISE-ON-STDOUT";

/// A running `kalibr mcp` with request/response helpers.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Session {
    fn start(repo: &TempRepo) -> Self {
        let mut cmd = kalibr_command(repo);
        cmd.arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => panic!("cannot spawn kalibr mcp: {err}"),
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            panic!("kalibr mcp pipes missing");
        };
        Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            next_id: 1,
        }
    }

    fn send_raw(&mut self, line: &str) {
        let Some(stdin) = self.stdin.as_mut() else {
            panic!("stdin already closed");
        };
        if let Err(err) = writeln!(stdin, "{line}").and_then(|()| stdin.flush()) {
            panic!("cannot write to kalibr mcp: {err}");
        }
    }

    /// Read one response line; every stdout line must be one JSON-RPC message.
    fn read(&mut self) -> Value {
        let mut line = String::new();
        match self.stdout.read_line(&mut line) {
            Ok(0) => panic!("kalibr mcp closed stdout"),
            Ok(_) => {}
            Err(err) => panic!("cannot read from kalibr mcp: {err}"),
        }
        match serde_json::from_str::<Value>(&line) {
            Ok(value) => {
                assert_eq!(value["jsonrpc"], "2.0", "{line}");
                value
            }
            Err(err) => panic!("stdout line is not JSON ({err}): {line:?}"),
        }
    }

    fn raw_request(&mut self, line: &str) -> Value {
        self.send_raw(line);
        self.read()
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let response = self.raw_request(
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string(),
        );
        assert_eq!(response["id"], id);
        response
    }

    /// `tools/call` that must come back as a result (never a protocol error).
    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    fn initialize(&mut self) -> Value {
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "0" },
            }),
        );
        self.send_raw(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        response
    }

    /// Close stdin, then assert a clean exit with nothing left on stdout and nothing on stderr.
    fn finish(mut self) {
        drop(self.stdin.take());
        let mut rest = String::new();
        assert!(self.stdout.read_to_string(&mut rest).is_ok());
        assert_eq!(rest, "", "stdout must hold only the responses read so far");
        let mut stderr = String::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            assert!(pipe.read_to_string(&mut stderr).is_ok());
        }
        let status = match self.child.wait() {
            Ok(status) => status,
            Err(err) => panic!("cannot wait for kalibr mcp: {err}"),
        };
        assert!(status.success(), "{status}: {stderr}");
        assert_eq!(stderr, "");
    }
}

/// `main` with the item, then `feature` one commit ahead, plus an uncommitted implementation
/// under `src/` (which the review policy covers). The gate writes to stdout and stderr.
fn feature_repo(gate: &str) -> TempRepo {
    let repo = TempRepo::new();
    repo.write_config(&format!(
        "base_branch = \"main\"\nfinish_mode = \"merge\"\n\n[gate]\ncommand = {}\n\n\
         [review]\ncross_family = true\nrequired_on = [\"src/**\"]\n",
        toml_quote(gate)
    ));
    repo.write_item(ID, "", "Body\n");
    repo.commit_all("chore: base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("docs/f.md", "feature\n");
    repo.commit_all("feat(core): work on the feature");
    repo.write("src/wip.rs", "fn wip() {}\n");
    repo
}

fn noisy_gate(exit: &str) -> String {
    gate_cmd_seq(&[
        &gate_cmd_stdout(GATE_NOISE),
        &gate_cmd_stderr("gate noise on stderr"),
        exit,
    ])
}

fn payload(result: &Value) -> &Value {
    &result["structuredContent"]
}

/// The text block carries the same JSON as `structuredContent`.
fn assert_text_matches_structured(result: &Value) {
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert_eq!(result["content"][0]["type"], "text");
    assert_eq!(
        serde_json::from_str::<Value>(text).ok().as_ref(),
        Some(payload(result))
    );
}

/// The workflow text is served by the binary alone: `config --json` (`data.workflow`), the MCP
/// `initialize` `instructions` and the `init --agents` section are the same string, and its review
/// step is the one rule the owner fixed: ask `review status`, only two statuses let `finish` go.
#[test]
fn workflow_text_is_identical_in_config_json_mcp_instructions_and_init_agents() {
    let repo = TempRepo::new();
    repo.write_config("");

    let config = parse_json(&kalibr(&repo, &["--json", "config"]));
    let workflow = config["data"]["workflow"].as_str().unwrap_or_default();
    assert!(
        workflow.contains(
            "ask `kalibr review status`; only `not_required` and `approved` let `finish` proceed"
        ),
        "config.data.workflow: {:?}",
        config["data"]["workflow"]
    );
    assert!(
        !workflow.contains("required_on"),
        "the review step must not be conditioned on paths: {workflow}"
    );
    // What to do per status: every non-passing status the policy can return is covered, and the
    // waiver is the host's decision (`ReviewStatus` in `crates/core/src/review/policy.rs`).
    for needle in [
        "`required`",
        "`stale`",
        "`blocked`",
        "`same_family_violation`",
        "`unknown_family`",
        "`ambiguous_family`",
        "`fix_before_merge`",
        "`block`",
        "`finish --waive-review`",
        "host's decision, never the agent's",
        "hand back to the host",
    ] {
        assert!(workflow.contains(needle), "missing {needle}: {workflow}");
    }
    assert!(
        !workflow.contains("get the review it asks for"),
        "that advice is wrong for blocked and family statuses: {workflow}"
    );

    let mut session = Session::start(&repo);
    let init = session.initialize();
    assert_eq!(init["result"]["instructions"], workflow, "{init}");
    session.finish();

    let out = kalibr(&repo, &["--json", "init", "--agents", "--force"]);
    assert_eq!(out.status.code(), Some(0));
    let agents = std::fs::read_to_string(repo.root().join("AGENTS.md")).unwrap_or_default();
    assert_eq!(
        agents,
        format!("<!-- kalibr:start -->\n{workflow}\n<!-- kalibr:end -->\n")
    );
}

/// `.delivery.toml` with a passing gate and the given `[gate] run_by` line.
fn run_by_config(run_by_line: &str) -> String {
    format!(
        "[gate]\ncommand = {}\n{run_by_line}\n",
        toml_quote(&gate_cmd_exit(0))
    )
}

fn lists_run_gate(session: &mut Session) -> bool {
    let list = session.request("tools/list", json!({}));
    list["result"]["tools"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .any(|tool| tool["name"] == "run_gate")
}

/// One running server follows `.delivery.toml`: when `[gate] run_by` switches from the default to
/// `"host"`, `tools/list` stops offering `run_gate`, a call is refused naming the key, and the
/// instructions are the host workflow text `config --json` serves.
#[test]
fn a_running_server_follows_gate_run_by_in_delivery_toml() {
    let repo = TempRepo::new();
    repo.write_config(&run_by_config(""));
    let mut session = Session::start(&repo);

    let init = session.initialize();
    let agent_workflow =
        parse_json(&kalibr(&repo, &["--json", "config"]))["data"]["workflow"].clone();
    assert_eq!(init["result"]["instructions"], agent_workflow, "{init}");
    assert!(lists_run_gate(&mut session));
    let gate = session.call("run_gate", json!({}));
    assert_eq!(payload(&gate)["passed"], true, "{gate}");

    repo.write_config(&run_by_config("run_by = \"host\""));
    let config = parse_json(&kalibr(&repo, &["--json", "config"]));
    assert_eq!(config["data"]["gate"]["run_by"], "host", "{config}");
    assert_ne!(config["data"]["workflow"], agent_workflow);

    assert!(!lists_run_gate(&mut session));
    let refused = session.call("run_gate", json!({}));
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(
        payload(&refused)["error"]
            .as_str()
            .is_some_and(|e| e.contains("[gate] run_by")),
        "{refused}"
    );
    let init = session.initialize();
    assert_eq!(
        init["result"]["instructions"], config["data"]["workflow"],
        "{init}"
    );
    session.finish();
}

#[test]
#[ignore = "slow"]
fn full_delivery_loop_over_stdio() {
    let repo = feature_repo(&noisy_gate("exit 0"));
    let mut session = Session::start(&repo);

    // initialize: the client's version is echoed; the initialized notification gets no reply
    // (the next response read below is for the next request).
    let init = session.initialize();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["capabilities"], json!({ "tools": {} }));
    assert_eq!(init["result"]["serverInfo"]["name"], "kalibr");

    let ping = session.request("ping", json!({}));
    assert_eq!(ping["result"], json!({}));

    // tools/list: every tool, with a description and an input schema.
    let list = session.request("tools/list", json!({}));
    let tools = list["result"]["tools"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names,
        [
            "list_ready_items",
            "board",
            "show_item",
            "check",
            "run_gate",
            "review_status",
            "review_record",
            "finish_item",
            "delivery_stats",
            "delivery_retro",
        ]
    );
    for tool in tools {
        assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
        assert_eq!(tool["inputSchema"]["type"], "object");
    }

    // list_ready_items / show_item: the same payloads as `ready --json` / `show --json`.
    let ready = session.call("list_ready_items", json!({}));
    assert_eq!(ready["isError"], false);
    assert_text_matches_structured(&ready);
    assert_eq!(payload(&ready)["items"][0]["meta"]["id"], ID);
    let shown = session.call("show_item", json!({ "id": ID }));
    assert_eq!(payload(&shown)["meta"]["id"], ID);
    assert!(
        payload(&shown)["body"]
            .as_str()
            .is_some_and(|b| b.contains("Body"))
    );
    let board = session.call("board", json!({}));
    assert_eq!(payload(&board)["items"][0]["meta"]["id"], ID);

    // run_gate: passes, and the gate's own output stays out of the protocol stream.
    let gate = session.call("run_gate", json!({}));
    assert_eq!(gate["isError"], false);
    assert_eq!(payload(&gate)["passed"], true);
    assert!(
        payload(&gate)["stdout_tail"]
            .as_str()
            .is_some_and(|t| t.contains(GATE_NOISE)),
        "{gate}"
    );

    // review_status: required until a cross-family receipt is recorded.
    let status = session.call("review_status", json!({ "id": ID }));
    assert_eq!(payload(&status)["status"], "required");
    assert_eq!(payload(&status)["matched_paths"], json!(["src/wip.rs"]));
    let round1 = session.call(
        "review_record",
        json!({
            "id": ID,
            "impl_model": "claude-opus",
            "impl_thinking": "high",
            "reviewer_model": "codex/gpt-6.2-sol",
            "reviewer_thinking": "medium",
            "verdict": "fix_before_merge",
            "issues": ["tests"],
            "summary": "needs tests",
        }),
    );
    assert_eq!(round1["isError"], false);
    assert_eq!(payload(&round1)["status"], "blocked");
    assert_eq!(payload(&round1)["receipt"]["impl_thinking"], "high");
    assert_eq!(payload(&round1)["receipt"]["reviewer_thinking"], "medium");
    assert_eq!(payload(&round1)["receipt"]["issues"], json!(["tests"]));
    let recorded = session.call(
        "review_record",
        json!({
            "id": ID,
            "impl_model": "claude-opus",
            "impl_thinking": "high",
            "reviewer_model": "codex/gpt-6.2-sol",
            "reviewer_thinking": "medium",
            "verdict": "accept",
            "rounds": 2,
            "summary": "looks right",
        }),
    );
    assert_eq!(recorded["isError"], false);
    assert_eq!(payload(&recorded)["receipt"]["rounds"], 2);
    assert_eq!(
        payload(&recorded)["receipt"]["history"][0]["impl_thinking"],
        "high"
    );
    assert_eq!(
        payload(&recorded)["receipt"]["history"][0]["issues"],
        json!(["tests"])
    );
    let status = session.call("review_status", json!({ "id": ID }));
    assert_eq!(payload(&status)["status"], "approved");

    // finish_item dry run: previews commit_paths and changes nothing.
    let head_before = repo.git(&["rev-parse", "HEAD"]);
    let dry = session.call(
        "finish_item",
        json!({ "id": ID, "message": MESSAGE, "dry_run": true }),
    );
    assert_eq!(dry["isError"], false, "{dry}");
    assert_eq!(payload(&dry)["success"], true);
    assert_eq!(payload(&dry)["dry_run"], true);
    assert_eq!(payload(&dry)["commit"], Value::Null);
    assert_eq!(
        payload(&dry)["commit_paths"],
        json!(["docs/work-items/FEAT-1.md", "src/wip.rs"])
    );
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head_before);

    // finish_item: one delivery commit on top of the branch.
    let done = session.call("finish_item", json!({ "id": ID, "message": MESSAGE }));
    assert_eq!(done["isError"], false, "{done}");
    assert_eq!(payload(&done)["success"], true);
    assert_eq!(payload(&done)["commit"], repo.git(&["rev-parse", "HEAD"]));
    assert_eq!(
        repo.git(&["rev-list", "--count", &format!("{head_before}..HEAD")]),
        "1"
    );
    // The commit's content is owned by `crates/core/tests/finish.rs` and `finish_cli.rs`.

    // The item is delivered: it is no longer ready, and `delivery_stats` sees it with its
    // review trailers and numstat line counts.
    let ready = session.call("list_ready_items", json!({}));
    assert_eq!(payload(&ready)["items"], json!([]));

    // show_item on the delivered item returns its historical fiche and the delivering commit.
    let shown = session.call("show_item", json!({ "id": ID }));
    assert_eq!(shown["isError"], false, "{shown}");
    assert_eq!(payload(&shown)["state"], "delivered");
    assert_eq!(
        payload(&shown)["delivered_commit"],
        repo.git(&["rev-parse", "HEAD"])
    );
    assert_eq!(payload(&shown)["meta"]["id"], ID);
    assert_eq!(payload(&shown)["unmet_dependencies"], json!([]));

    let stats = session.call("delivery_stats", json!({}));
    assert_eq!(stats["isError"], false, "{stats}");
    assert_text_matches_structured(&stats);
    assert_eq!(payload(&stats)["deliveries"], 1);
    assert_eq!(payload(&stats)["window"]["days"], 14);
    assert_eq!(payload(&stats)["by_model"][0]["model"], "claude-opus");
    assert_eq!(payload(&stats)["by_model_thinking"][0]["thinking"], "high");
    assert_eq!(payload(&stats)["by_model"][0]["first_round_accepts"], 0);
    assert_eq!(
        payload(&stats)["by_model"][0]["review_issues"],
        json!({ "tests": 1 })
    );
    assert_eq!(
        payload(&stats)["by_reviewer"][0]["model"],
        "codex/gpt-6.2-sol"
    );
    assert_eq!(
        payload(&stats)["by_reviewer_thinking"][0]["thinking"],
        "medium"
    );

    let retro = session.call("delivery_retro", json!({}));
    assert_eq!(retro["isError"], false, "{retro}");
    assert_text_matches_structured(&retro);
    assert_eq!(payload(&retro)["deliveries"], 1);
    assert_eq!(payload(&retro)["window"]["days"], 30);
    assert_eq!(payload(&retro)["insufficient_data"], true);
    assert_eq!(payload(&retro)["matrix"][0]["impl_model"], "claude-opus");
    assert_eq!(
        payload(&retro)["reviewer_rounds"][0]["reviewer_model"],
        "codex/gpt-6.2-sol"
    );

    session.finish();
}

/// `list_ready_items` shares `ready --json`'s filter: held and blocked items are not offered.
#[test]
#[ignore = "slow"]
fn list_ready_items_offers_p3_and_excludes_held_and_blocked_items() {
    let repo = TempRepo::new();
    repo.write_config("");
    repo.write_item("A", "rank = 1\n", "Body\n");
    repo.write_item("L", "priority = \"p3\"\n", "Body\n");
    repo.write_item("W", "on_hold = \"owner decision pending\"\n", "Body\n");
    repo.write_item("D", "depends_on = [\"W\"]\n", "Body\n");
    repo.commit_all("chore: seed");
    let mut session = Session::start(&repo);
    session.initialize();

    let ready = session.call("list_ready_items", json!({}));
    assert_eq!(ready["isError"], false);
    let ids: Vec<&str> = payload(&ready)["items"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|i| i["meta"]["id"].as_str())
        .collect();
    assert_eq!(ids, ["A", "L"]);
    let board = session.call("board", json!({}));
    assert_eq!(payload(&board)["items"].as_array().map(Vec::len), Some(4));
    session.finish();
}

/// One session with a failing gate: malformed input never ends it, and a failed gate is a tool
/// error with nothing but JSON-RPC lines on stdout.
#[test]
#[ignore = "slow"]
fn bad_input_and_a_failing_gate_are_answered_and_never_end_the_session() {
    let repo = feature_repo(&noisy_gate("exit 3"));
    let mut session = Session::start(&repo);
    session.initialize();

    // Malformed JSON: parse error, null id.
    let parse = session.raw_request("{this is not json");
    assert_eq!(parse["error"]["code"], -32700);
    assert_eq!(parse["id"], Value::Null);

    // Invalid request (a batch).
    let batch = session.raw_request(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#);
    assert_eq!(batch["error"]["code"], -32600);

    // Unknown method.
    let method = session.request("resources/list", json!({}));
    assert_eq!(method["error"]["code"], -32601);

    // Unknown tool: a protocol error.
    let unknown = session.request("tools/call", json!({ "name": "not_a_tool" }));
    assert_eq!(unknown["error"]["code"], -32602);

    // Invalid arguments: a tool error the model can correct, naming the problem.
    for (name, arguments, needle) in [
        ("show_item", json!({}), "missing field `id`"),
        ("run_gate", json!({ "bse": "main" }), "unknown field `bse`"),
        (
            "review_record",
            json!({ "id": ID, "impl_model": "a", "reviewer_model": "b", "verdict": "maybe" }),
            "unknown variant `maybe`",
        ),
        (
            "review_record",
            json!({ "id": ID, "impl_model": "claude-opus", "reviewer_model": "gpt-5", "verdict": "accept", "issues": ["bug"] }),
            "accept",
        ),
        (
            "review_record",
            json!({ "id": ID, "impl_model": "claude-opus", "impl_thinking": "High", "reviewer_model": "gpt-5", "verdict": "accept" }),
            "thinking",
        ),
        (
            "finish_item",
            json!({ "id": ID, "message": MESSAGE, "dry_run": "yes" }),
            "boolean",
        ),
        (
            "finish_item",
            json!({ "id": ID, "message": MESSAGE, "impl_model": null }),
            "null",
        ),
        (
            "finish_item",
            json!({ "id": ID, "message": MESSAGE, "impl_thinking": null }),
            "null",
        ),
        (
            "finish_item",
            json!({ "id": ID, "message": MESSAGE, "impl_model": 7 }),
            "string",
        ),
    ] {
        let result = session.call(name, arguments);
        assert_eq!(result["isError"], true, "{name}");
        assert_eq!(payload(&result)["ok"], false);
        let message = payload(&result)["error"].as_str().unwrap_or_default();
        assert!(message.contains(needle), "{name}: {message}");
    }

    // A core error (unknown work item) is a tool error carrying the CLI's message.
    let missing = session.call("show_item", json!({ "id": "NOPE-1" }));
    assert_eq!(missing["isError"], true);
    assert_eq!(payload(&missing)["schema_version"], 2);
    assert!(
        payload(&missing)["error"]
            .as_str()
            .is_some_and(|m| m.contains("NOPE-1"))
    );

    // A failing gate is a tool error; its output stays inside the JSON payload.
    let gate = session.call("run_gate", json!({}));
    assert_eq!(gate["isError"], true);
    assert_eq!(payload(&gate)["passed"], false);
    assert_eq!(payload(&gate)["exit_code"], 3);
    assert!(
        payload(&gate)["stdout_tail"]
            .as_str()
            .is_some_and(|t| t.contains(GATE_NOISE)),
        "{gate}"
    );

    // finish_item refuses an invalid attribution in pre_flight, before the (failing) gate.
    let head = repo.git(&["rev-parse", "HEAD"]);
    let refused = session.call(
        "finish_item",
        json!({ "id": ID, "message": MESSAGE, "impl_thinking": "high" }),
    );
    assert_eq!(refused["isError"], true, "{refused}");
    assert_eq!(payload(&refused)["reason"], "invalid_attribution");
    assert_eq!(payload(&refused)["failed_step"], "pre_flight");
    assert_eq!(payload(&refused)["gate"], Value::Null);
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);

    // `waive_review` reaches the core: a malformed reason is refused in pre_flight, a valid one
    // passes the required review (it has no receipt) and only the failing gate stops it.
    let malformed = session.call(
        "finish_item",
        json!({ "id": ID, "message": MESSAGE, "waive_review": "two\nlines" }),
    );
    assert_eq!(malformed["isError"], true, "{malformed}");
    assert_eq!(payload(&malformed)["reason"], "invalid_waiver");
    assert_eq!(payload(&malformed)["failed_step"], "pre_flight");
    assert_eq!(payload(&malformed)["gate"], Value::Null);
    let waived = session.call(
        "finish_item",
        json!({ "id": ID, "message": MESSAGE, "waive_review": "data only" }),
    );
    assert_eq!(payload(&waived)["reason"], "gate_failed");
    assert_eq!(payload(&waived)["failed_step"], "gate");
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);

    // finish_item reports the failed gate as a computed failure, the repository untouched.
    let finish = session.call("finish_item", json!({ "id": ID, "message": MESSAGE }));
    assert_eq!(finish["isError"], true);
    assert_eq!(payload(&finish)["success"], false);
    assert_eq!(payload(&finish)["failed_step"], "gate");
    assert!(payload(&finish)["recovery_hint"].is_string());
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);

    // Still alive, and `finish` (stdout empty after the last response) proves that the gate's
    // output never leaked outside the JSON-RPC lines.
    assert_eq!(session.request("ping", json!({}))["result"], json!({}));
    session.finish();
}
