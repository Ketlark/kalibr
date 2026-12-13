use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use kalibr_core::git::scrub_git_env;
use serde_json::{Value, json};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TempRepo {
    base: PathBuf,
    root: PathBuf,
}

impl TempRepo {
    /// Allocate `<tmp>/kalibr-contracts-<label>-<pid>-<seq>` exclusively (`create_dir` fails with
    /// `AlreadyExists` on collision) and construct the Drop guard before anything else is written.
    fn new(label: &str, delivery_toml: &str) -> Self {
        let repo = loop {
            let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let base = std::env::temp_dir().join(format!(
                "kalibr-contracts-{label}-{}-{seq}",
                std::process::id()
            ));
            match fs::create_dir(&base) {
                Ok(()) => {
                    let repo = Self {
                        root: base.join("repo"),
                        base,
                    };
                    assert!(fs::create_dir_all(repo.root.join("docs/work-items")).is_ok());
                    assert!(fs::write(repo.base.join("gitconfig"), "").is_ok());
                    break repo;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => panic!("cannot create {}: {err}", base.display()),
            }
        };

        assert!(fs::write(repo.root.join(".delivery.toml"), delivery_toml).is_ok());
        // The key-set checks only need an *unborn* repository (no identity, no commit), so lay
        // out the minimal `.git` by hand instead of paying for a `git init` subprocess.
        let git_dir = repo.root.join(".git");
        assert!(fs::create_dir_all(git_dir.join("objects")).is_ok());
        assert!(fs::create_dir_all(git_dir.join("refs")).is_ok());
        assert!(fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").is_ok());
        repo
    }

    fn isolate(&self, cmd: &mut Command) {
        scrub_git_env(cmd);
        cmd.env_remove("GIT_TEMPLATE_DIR");
        cmd.env_remove("GIT_DEFAULT_REF_FORMAT");
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.base.join("gitconfig"));
    }

    fn write_item(&self, id: &str, rank: u32, deps: &str) {
        let content = format!(
            "+++\nid = \"{id}\"\ntitle = \"Title {id}\"\npriority = \"p0\"\nrank = {rank}\ndepends_on = [{deps}]\n+++\n\nBody {id}\n"
        );
        let path = self.root.join("docs/work-items").join(format!("{id}.md"));
        assert!(fs::write(path, content).is_ok());
    }

    fn kalibr(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kalibr"));
        self.isolate(&mut cmd);
        match cmd.arg("--repo").arg(&self.root).args(args).output() {
            Ok(out) => out,
            Err(err) => panic!("failed to run kalibr {args:?}: {err}"),
        }
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn parse_json(out: &Output, args: &[&str]) -> Value {
    match serde_json::from_slice(&out.stdout) {
        Ok(val) => val,
        Err(err) => panic!(
            "kalibr {args:?} did not emit valid JSON ({err}): {}",
            String::from_utf8_lossy(&out.stdout)
        ),
    }
}

fn check_exact_keys<'a>(
    context: &str,
    value: &'a Value,
    expected_sorted: &[&str],
) -> Result<&'a serde_json::Map<String, Value>, String> {
    let Some(obj) = value.as_object() else {
        return Err(format!(
            "contract break: expected JSON object in `{context}` — bump schema_version or document in docs/architecture.md \
             (AGENTS.md invariant 4: \"Every --json response uses Envelope<T> (schema_version = 1).\")"
        ));
    };

    let actual: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = expected_sorted.iter().copied().collect();

    let added: Vec<&str> = actual.difference(&expected).copied().collect();
    let removed: Vec<&str> = expected.difference(&actual).copied().collect();

    if !added.is_empty() || !removed.is_empty() {
        return Err(format!(
            "contract break: added {added:?} / removed {removed:?} in `{context}` — \
             bump schema_version or document in docs/architecture.md \
             (AGENTS.md invariant 4: \"Never break existing JSON keys without bumping or documenting the contract in docs/architecture.md.\")"
        ));
    }

    Ok(obj)
}

fn require_str<'a>(
    context: &str,
    map: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<&'a str, String> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("contract break: `{context}.{key}` must be a string — bump schema_version or document in docs/architecture.md"))
}

fn require_bool(
    context: &str,
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<bool, String> {
    map.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("contract break: `{context}.{key}` must be a boolean — bump schema_version or document in docs/architecture.md"))
}

fn require_u64(
    context: &str,
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<u64, String> {
    map.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("contract break: `{context}.{key}` must be an unsigned integer — bump schema_version or document in docs/architecture.md"))
}

fn require_str_array<'a>(
    context: &str,
    map: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<&'a Vec<Value>, String> {
    let Some(arr) = map.get(key).and_then(Value::as_array) else {
        return Err(format!(
            "contract break: `{context}.{key}` must be an array — bump schema_version or document in docs/architecture.md"
        ));
    };
    if arr.iter().any(|item| !item.is_string()) {
        return Err(format!(
            "contract break: `{context}.{key}` elements must be strings — bump schema_version or document in docs/architecture.md"
        ));
    }
    Ok(arr)
}

fn check_ok_envelope<'a>(command: &str, value: &'a Value) -> Result<&'a Value, String> {
    let ctx = format!("{command}.envelope");
    let obj = check_exact_keys(&ctx, value, &["data", "ok", "schema_version"])?;
    let schema_version = require_u64(&ctx, obj, "schema_version")?;
    if schema_version != 1 {
        return Err(format!(
            "contract break: expected `{ctx}.schema_version == 1`, got {schema_version} — \
             document in docs/architecture.md (AGENTS.md invariant 4)"
        ));
    }
    let ok = require_bool(&ctx, obj, "ok")?;
    if !ok {
        return Err(format!(
            "contract break: expected `{ctx}.ok == true`, got false"
        ));
    }
    obj.get("data")
        .ok_or_else(|| format!("contract break: missing `{ctx}.data`"))
}

fn check_err_envelope(command: &str, value: &Value) -> Result<(), String> {
    let ctx = format!("{command}.error_envelope");
    let obj = check_exact_keys(&ctx, value, &["error", "ok", "schema_version"])?;
    let schema_version = require_u64(&ctx, obj, "schema_version")?;
    if schema_version != 1 {
        return Err(format!(
            "contract break: expected `{ctx}.schema_version == 1`, got {schema_version} — \
             document in docs/architecture.md (AGENTS.md invariant 4)"
        ));
    }
    let ok = require_bool(&ctx, obj, "ok")?;
    if ok {
        return Err(format!(
            "contract break: expected `{ctx}.ok == false`, got true"
        ));
    }
    let err_msg = require_str(&ctx, obj, "error")?;
    if err_msg.trim().is_empty() {
        return Err(format!("contract break: `{ctx}.error` must not be empty"));
    }
    Ok(())
}

fn check_work_item_contract(context: &str, value: &Value) -> Result<(), String> {
    let obj = check_exact_keys(
        context,
        value,
        &["body", "meta", "path", "state", "unmet_dependencies"],
    )?;
    require_str(context, obj, "body")?;
    let path = require_str(context, obj, "path")?;
    if path.contains('\\') || !path.contains('/') {
        return Err(format!(
            "contract break: `{context}.path` (`{path}`) must use `/` separators — bump schema_version or document in docs/architecture.md"
        ));
    }
    let state = require_str(context, obj, "state")?;
    if !matches!(state, "ready" | "blocked" | "delivered") {
        return Err(format!(
            "contract break: `{context}.state` has unexpected value `{state}`"
        ));
    }
    require_str_array(context, obj, "unmet_dependencies")?;

    let meta_ctx = format!("{context}.meta");
    let Some(meta_val) = obj.get("meta") else {
        return Err(format!("contract break: missing `{meta_ctx}`"));
    };
    let meta = check_exact_keys(
        &meta_ctx,
        meta_val,
        &[
            "depends_on",
            "id",
            "lane",
            "priority",
            "rank",
            "source",
            "title",
        ],
    )?;
    require_str(&meta_ctx, meta, "id")?;
    require_str(&meta_ctx, meta, "title")?;
    require_str(&meta_ctx, meta, "priority")?;
    require_u64(&meta_ctx, meta, "rank")?;
    require_str(&meta_ctx, meta, "lane")?;
    require_str_array(&meta_ctx, meta, "depends_on")?;
    require_str_array(&meta_ctx, meta, "source")?;

    Ok(())
}

fn check_config_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("config", envelope)?;
    let obj = check_exact_keys(
        "config.data",
        data,
        &[
            "base_branch",
            "finish_mode",
            "gate",
            "metrics_file",
            "review",
            "trailer",
            "work_items_dir",
        ],
    )?;
    require_str("config.data", obj, "work_items_dir")?;
    require_str("config.data", obj, "trailer")?;
    require_str("config.data", obj, "base_branch")?;
    require_str("config.data", obj, "finish_mode")?;
    require_str("config.data", obj, "metrics_file")?;

    let Some(gate_val) = obj.get("gate") else {
        return Err("contract break: missing `config.data.gate`".to_string());
    };
    let gate = check_exact_keys("config.data.gate", gate_val, &["command"])?;
    require_str("config.data.gate", gate, "command")?;

    let Some(review_val) = obj.get("review") else {
        return Err("contract break: missing `config.data.review`".to_string());
    };
    let review = check_exact_keys(
        "config.data.review",
        review_val,
        &["cross_family", "required_on"],
    )?;
    require_bool("config.data.review", review, "cross_family")?;
    require_str_array("config.data.review", review, "required_on")?;

    Ok(())
}

fn check_ready_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("ready", envelope)?;
    let obj = check_exact_keys("ready.data", data, &["items"])?;
    let Some(items) = obj.get("items").and_then(Value::as_array) else {
        return Err("contract break: `ready.data.items` must be an array".to_string());
    };
    for (idx, item) in items.iter().enumerate() {
        check_work_item_contract(&format!("ready.data.items[{idx}]"), item)?;
    }
    Ok(())
}

fn check_board_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("board", envelope)?;
    let obj = check_exact_keys("board.data", data, &["cycles", "delivered", "items"])?;
    let Some(items) = obj.get("items").and_then(Value::as_array) else {
        return Err("contract break: `board.data.items` must be an array".to_string());
    };
    for (idx, item) in items.iter().enumerate() {
        check_work_item_contract(&format!("board.data.items[{idx}]"), item)?;
    }
    require_str_array("board.data", obj, "delivered")?;
    let Some(cycles) = obj.get("cycles").and_then(Value::as_array) else {
        return Err("contract break: `board.data.cycles` must be an array".to_string());
    };
    for cycle in cycles {
        let Some(nodes) = cycle.as_array() else {
            return Err("contract break: `board.data.cycles[]` entries must be arrays".to_string());
        };
        if nodes.iter().any(|n| !n.is_string()) {
            return Err(
                "contract break: `board.data.cycles[][]` entries must be strings".to_string(),
            );
        }
    }
    Ok(())
}

fn check_show_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("show", envelope)?;
    check_work_item_contract("show.data", data)
}

fn check_gate_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("gate", envelope)?;
    let obj = check_exact_keys(
        "gate.data",
        data,
        &[
            "base",
            "command",
            "duration_ms",
            "exit_code",
            "passed",
            "stderr_tail",
            "stderr_truncated",
            "stdout_tail",
            "stdout_truncated",
        ],
    )?;
    require_str("gate.data", obj, "command")?;
    require_str("gate.data", obj, "base")?;
    require_bool("gate.data", obj, "passed")?;
    match obj.get("exit_code") {
        Some(v) if v.is_i64() || v.is_null() => {}
        _ => {
            return Err(
                "contract break: `gate.data.exit_code` must be an integer or null".to_string(),
            );
        }
    }
    require_u64("gate.data", obj, "duration_ms")?;
    require_str("gate.data", obj, "stdout_tail")?;
    require_str("gate.data", obj, "stderr_tail")?;
    require_bool("gate.data", obj, "stdout_truncated")?;
    require_bool("gate.data", obj, "stderr_truncated")?;
    Ok(())
}

#[test]
fn guard_3_wire_contract_schema_v1_matches_cli_outputs() {
    let repo = TempRepo::new(
        "schema-v1",
        r#"
work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
finish_mode = "merge"
metrics_file = ".kalibr/deliveries.jsonl"

[gate]
command = "exit 0"

[review]
cross_family = true
required_on = ["crates/core/**"]
"#,
    );
    repo.write_item("A", 1, "");
    repo.write_item("B", 2, "\"A\"");

    // One fixture, every command run concurrently (each is an independent read-only process).
    // The gate invocation is Unix-only (`exit 0` is run through `sh -c`); everything else is portable.
    let mut invocations: Vec<(&str, Vec<&str>)> = vec![
        ("config", vec!["--json", "config"]),
        ("ready", vec!["--json", "ready"]),
        ("board", vec!["--json", "board"]),
        ("show", vec!["--json", "show", "B"]),
        ("show-missing", vec!["--json", "show", "NOPE"]),
    ];
    if cfg!(unix) {
        invocations.push(("gate", vec!["--json", "gate"]));
    }
    let mut outputs: BTreeMap<&str, Output> = std::thread::scope(|scope| {
        let handles: Vec<_> = invocations
            .iter()
            .map(|(name, args)| (*name, scope.spawn(|| repo.kalibr(args))))
            .collect();
        handles
            .into_iter()
            .map(|(name, handle)| match handle.join() {
                Ok(out) => (name, out),
                Err(_) => panic!("{name} worker thread panicked"),
            })
            .collect()
    });
    let mut take = |name: &str| match outputs.remove(name) {
        Some(out) => out,
        None => panic!("no output recorded for {name}"),
    };
    let config_out = take("config");
    let ready_out = take("ready");
    let board_out = take("board");
    let show_out = take("show");
    let err_out = take("show-missing");

    assert!(config_out.status.success(), "config failed");
    let config_json = parse_json(&config_out, &["--json", "config"]);
    if let Err(msg) = check_config_contract(&config_json) {
        panic!("{msg}");
    }

    assert!(ready_out.status.success(), "ready failed");
    let ready_json = parse_json(&ready_out, &["--json", "ready"]);
    if let Err(msg) = check_ready_contract(&ready_json) {
        panic!("{msg}");
    }
    assert_eq!(
        ready_json["data"]["items"].as_array().map(Vec::len),
        Some(1)
    );

    assert!(board_out.status.success(), "board failed");
    let board_json = parse_json(&board_out, &["--json", "board"]);
    if let Err(msg) = check_board_contract(&board_json) {
        panic!("{msg}");
    }
    assert_eq!(
        board_json["data"]["items"].as_array().map(Vec::len),
        Some(2)
    );

    assert!(show_out.status.success(), "show B failed");
    let show_json = parse_json(&show_out, &["--json", "show", "B"]);
    if let Err(msg) = check_show_contract(&show_json) {
        panic!("{msg}");
    }
    // Forward slashes on every OS (`portable_path`, docs/architecture.md): never platform-native.
    assert_eq!(show_json["data"]["path"], "docs/work-items/B.md");
    assert_eq!(show_json["data"]["state"], "blocked");

    assert!(!err_out.status.success(), "show NOPE should fail");
    let err_json = parse_json(&err_out, &["--json", "show", "NOPE"]);
    if let Err(msg) = check_err_envelope("show", &err_json) {
        panic!("{msg}");
    }

    if cfg!(unix) {
        let gate_out = take("gate");
        assert!(gate_out.status.success(), "gate failed");
        let gate_json = parse_json(&gate_out, &["--json", "gate"]);
        if let Err(msg) = check_gate_contract(&gate_json) {
            panic!("{msg}");
        }
        assert_eq!(gate_json["data"]["passed"], true);
        assert_eq!(gate_json["data"]["exit_code"], 0);
    }
}

#[test]
fn guard_3_negative_fixtures_catch_contract_breaks() {
    let valid_item = json!({
        "meta": {
            "id": "A",
            "title": "Title A",
            "priority": "p0",
            "rank": 1,
            "lane": "core",
            "depends_on": [],
            "source": []
        },
        "body": "Body",
        "path": "docs/work-items/A.md",
        "state": "ready",
        "unmet_dependencies": []
    });

    // Added key in `board.data`
    let board_added = json!({
        "schema_version": 1,
        "ok": true,
        "data": {
            "items": [valid_item],
            "delivered": [],
            "cycles": [],
            "extra_field": 42
        }
    });
    let res = check_board_contract(&board_added);
    assert!(
        matches!(&res, Err(msg) if msg.contains("added") && msg.contains("extra_field") && msg.contains("board.data") && msg.contains("schema_version")),
        "expected added key in board.data to fail, got {res:?}"
    );

    // Removed key in `board.data`
    let board_removed = json!({
        "schema_version": 1,
        "ok": true,
        "data": {
            "items": [],
            "delivered": []
        }
    });
    let res = check_board_contract(&board_removed);
    assert!(
        matches!(&res, Err(msg) if msg.contains("removed") && msg.contains("cycles") && msg.contains("board.data")),
        "expected removed key in board.data to fail, got {res:?}"
    );

    // Wrong schema_version
    let bad_version = json!({
        "schema_version": 2,
        "ok": true,
        "data": { "items": [] }
    });
    let res = check_ready_contract(&bad_version);
    assert!(
        matches!(&res, Err(msg) if msg.contains("schema_version")),
        "expected schema_version != 1 to fail, got {res:?}"
    );

    // Backslash in WorkItem.path
    let backslash_show = json!({
        "schema_version": 1,
        "ok": true,
        "data": {
            "meta": {
                "id": "A",
                "title": "Title A",
                "priority": "p0",
                "rank": 1,
                "lane": "core",
                "depends_on": [],
                "source": []
            },
            "body": "Body",
            "path": "docs\\work-items\\A.md",
            "state": "ready",
            "unmet_dependencies": []
        }
    });
    let res = check_show_contract(&backslash_show);
    assert!(
        matches!(&res, Err(msg) if msg.contains("path") && msg.contains("`/`")),
        "expected backslash path to fail, got {res:?}"
    );

    // Extra key in ok:false error envelope
    let bad_err = json!({
        "schema_version": 1,
        "ok": false,
        "error": "boom",
        "data": null
    });
    let res = check_err_envelope("show", &bad_err);
    assert!(
        matches!(&res, Err(msg) if msg.contains("added") && msg.contains("data")),
        "expected data field in error envelope to fail, got {res:?}"
    );

    // Missing nested key in config.data.review
    let bad_config = json!({
        "schema_version": 1,
        "ok": true,
        "data": {
            "work_items_dir": "docs/work-items",
            "trailer": "Work-Item",
            "base_branch": "main",
            "finish_mode": "merge",
            "metrics_file": ".kalibr/deliveries.jsonl",
            "gate": { "command": "exit 0" },
            "review": { "cross_family": true }
        }
    });
    let res = check_config_contract(&bad_config);
    assert!(
        matches!(&res, Err(msg) if msg.contains("removed") && msg.contains("required_on") && msg.contains("config.data.review")),
        "expected missing review.required_on to fail, got {res:?}"
    );

    // Missing key in gate.data
    let bad_gate = json!({
        "schema_version": 1,
        "ok": true,
        "data": {
            "command": "exit 0",
            "base": "main",
            "passed": true,
            "exit_code": 0,
            "duration_ms": 1,
            "stdout_tail": "",
            "stderr_tail": "",
            "stdout_truncated": false
        }
    });
    let res = check_gate_contract(&bad_gate);
    assert!(
        matches!(&res, Err(msg) if msg.contains("removed") && msg.contains("stderr_truncated") && msg.contains("gate.data")),
        "expected missing stderr_truncated in gate.data to fail, got {res:?}"
    );
}
