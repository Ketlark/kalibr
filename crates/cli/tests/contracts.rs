use std::collections::{BTreeMap, BTreeSet};
use std::process::Output;

use crate::common::{TempDir, TempRepo, kalibr};
use serde_json::{Value, json};

fn parse_json(out: &Output, args: &[&str]) -> Value {
    match serde_json::from_slice(&out.stdout) {
        Ok(val) => val,
        Err(err) => panic!(
            "kalibr {args:?} did not emit valid JSON ({err}): {}",
            String::from_utf8_lossy(&out.stdout)
        ),
    }
}

fn breaking_change(detail: impl std::fmt::Display) -> String {
    format!("breaking change: {detail} — bump schema_version")
}

fn check_exact_keys<'a>(
    context: &str,
    value: &'a Value,
    expected_sorted: &[&str],
) -> Result<&'a serde_json::Map<String, Value>, String> {
    let Some(obj) = value.as_object() else {
        return Err(breaking_change(format!(
            "expected JSON object in `{context}`"
        )));
    };

    let actual: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = expected_sorted.iter().copied().collect();

    let added: Vec<&str> = actual.difference(&expected).copied().collect();
    let removed: Vec<&str> = expected.difference(&actual).copied().collect();

    if !removed.is_empty() && !added.is_empty() {
        return Err(format!(
            "{}; undocumented added {added:?} — document in docs/architecture.md and update contracts.rs",
            breaking_change(format!("removed {removed:?} in `{context}`"))
        ));
    }
    if !removed.is_empty() {
        return Err(breaking_change(format!(
            "removed {removed:?} in `{context}`"
        )));
    }
    if !added.is_empty() {
        return Err(format!(
            "undocumented added {added:?} in `{context}` — document in docs/architecture.md and update contracts.rs"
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
        .ok_or_else(|| breaking_change(format!("`{context}.{key}` must be a string")))
}

fn require_bool(
    context: &str,
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<bool, String> {
    map.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| breaking_change(format!("`{context}.{key}` must be a boolean")))
}

fn require_u64(
    context: &str,
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<u64, String> {
    map.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| breaking_change(format!("`{context}.{key}` must be an unsigned integer")))
}

fn require_array<'a>(
    context: &str,
    map: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<&'a Vec<Value>, String> {
    map.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| breaking_change(format!("`{context}.{key}` must be an array")))
}

fn require_str_array<'a>(
    context: &str,
    map: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<&'a Vec<Value>, String> {
    let arr = require_array(context, map, key)?;
    if arr.iter().any(|item| !item.is_string()) {
        return Err(breaking_change(format!(
            "`{context}.{key}` elements must be strings"
        )));
    }
    Ok(arr)
}

fn require_nullable_str(
    context: &str,
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<(), String> {
    match map.get(key) {
        Some(v) if v.is_string() || v.is_null() => Ok(()),
        _ => Err(breaking_change(format!(
            "`{context}.{key}` must be a string or null"
        ))),
    }
}

fn require_nullable_number(
    context: &str,
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<(), String> {
    match map.get(key) {
        Some(v) if v.is_number() || v.is_null() => Ok(()),
        _ => Err(breaking_change(format!(
            "`{context}.{key}` must be a number or null"
        ))),
    }
}

fn require_u64_map(
    context: &str,
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<(), String> {
    let Some(obj) = map.get(key).and_then(Value::as_object) else {
        return Err(breaking_change(format!(
            "`{context}.{key}` must be an object"
        )));
    };
    for (entry_key, val) in obj {
        if !val.is_u64() {
            return Err(breaking_change(format!(
                "`{context}.{key}.{entry_key}` must be an unsigned integer"
            )));
        }
    }
    Ok(())
}

/// `key` is an object whose every value is an array of strings (`[review.families]`).
fn require_str_array_map(
    context: &str,
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<(), String> {
    let Some(obj) = map.get(key).and_then(Value::as_object) else {
        return Err(breaking_change(format!(
            "`{context}.{key}` must be an object"
        )));
    };
    for (entry_key, val) in obj {
        let ok = val
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string));
        if !ok {
            return Err(breaking_change(format!(
                "`{context}.{key}.{entry_key}` must be an array of strings"
            )));
        }
    }
    Ok(())
}

fn require_review_issues(
    context: &str,
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<(), String> {
    let arr = require_str_array(context, map, key)?;
    for item in arr {
        let issue = item.as_str().unwrap_or_default();
        if !matches!(
            issue,
            "bug" | "tests" | "scope" | "complexity" | "spec_drift"
        ) {
            return Err(breaking_change(format!(
                "`{context}.{key}` has unexpected value `{issue}`"
            )));
        }
    }
    Ok(())
}

fn check_ok_envelope<'a>(command: &str, value: &'a Value) -> Result<&'a Value, String> {
    let ctx = format!("{command}.envelope");
    let obj = check_exact_keys(&ctx, value, &["data", "ok", "schema_version"])?;
    let schema_version = require_u64(&ctx, obj, "schema_version")?;
    if schema_version != 2 {
        return Err(breaking_change(format!(
            "expected `{ctx}.schema_version == 2`, got {schema_version}"
        )));
    }
    let ok = require_bool(&ctx, obj, "ok")?;
    if !ok {
        return Err(breaking_change(format!(
            "expected `{ctx}.ok == true`, got false"
        )));
    }
    obj.get("data")
        .ok_or_else(|| breaking_change(format!("missing `{ctx}.data`")))
}

fn check_err_envelope(command: &str, value: &Value) -> Result<(), String> {
    let ctx = format!("{command}.error_envelope");
    let obj = check_exact_keys(&ctx, value, &["error", "ok", "schema_version"])?;
    let schema_version = require_u64(&ctx, obj, "schema_version")?;
    if schema_version != 2 {
        return Err(breaking_change(format!(
            "expected `{ctx}.schema_version == 2`, got {schema_version}"
        )));
    }
    let ok = require_bool(&ctx, obj, "ok")?;
    if ok {
        return Err(breaking_change(format!(
            "expected `{ctx}.ok == false`, got true"
        )));
    }
    let err_msg = require_str(&ctx, obj, "error")?;
    if err_msg.trim().is_empty() {
        return Err(breaking_change(format!("`{ctx}.error` must not be empty")));
    }
    Ok(())
}

fn check_work_item_contract(context: &str, value: &Value) -> Result<(), String> {
    let obj = check_exact_keys(
        context,
        value,
        &[
            "body",
            "delivered_commit",
            "meta",
            "path",
            "state",
            "unmet_dependencies",
        ],
    )?;
    require_str(context, obj, "body")?;
    let path = require_str(context, obj, "path")?;
    if path.contains('\\') || !path.contains('/') {
        return Err(breaking_change(format!(
            "`{context}.path` (`{path}`) must use `/` separators"
        )));
    }
    let state = require_str(context, obj, "state")?;
    if !matches!(state, "ready" | "blocked" | "delivered") {
        return Err(breaking_change(format!(
            "`{context}.state` has unexpected value `{state}`"
        )));
    }
    require_str_array(context, obj, "unmet_dependencies")?;
    match (state, obj.get("delivered_commit")) {
        ("delivered", Some(Value::String(oid)))
            if matches!(oid.len(), 40 | 64)
                && oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) => {}
        ("ready" | "blocked", Some(Value::Null)) => {}
        (_, found) => {
            return Err(breaking_change(format!(
                "`{context}.delivered_commit` must be a full (40 or 64 lowercase hex) commit oid exactly when `state` is \"delivered\" and null otherwise, got {found:?} with state `{state}`"
            )));
        }
    }

    let meta_ctx = format!("{context}.meta");
    let Some(meta_val) = obj.get("meta") else {
        return Err(breaking_change(format!("missing `{meta_ctx}`")));
    };
    let meta = check_exact_keys(
        &meta_ctx,
        meta_val,
        &[
            "depends_on",
            "id",
            "lane",
            "on_hold",
            "paths",
            "priority",
            "rank",
            "source",
            "title",
        ],
    )?;
    require_str(&meta_ctx, meta, "id")?;
    require_str(&meta_ctx, meta, "title")?;
    let priority = require_str(&meta_ctx, meta, "priority")?;
    if !matches!(priority, "p0" | "p1" | "p2" | "p3") {
        return Err(breaking_change(format!(
            "`{meta_ctx}.priority` must be one of p0, p1, p2, p3, got `{priority}`"
        )));
    }
    require_nullable_str(&meta_ctx, meta, "on_hold")?;
    require_u64(&meta_ctx, meta, "rank")?;
    require_str(&meta_ctx, meta, "lane")?;
    require_str_array(&meta_ctx, meta, "depends_on")?;
    require_str_array(&meta_ctx, meta, "source")?;
    if meta.get("paths").is_some_and(|paths| !paths.is_null()) {
        require_str_array(&meta_ctx, meta, "paths")?;
    }

    Ok(())
}

fn check_config_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("config", envelope)?;
    let obj = check_exact_keys(
        "config.data",
        data,
        &[
            "base_branch",
            "commit",
            "finish",
            "finish_mode",
            "gate",
            "metrics_file",
            "review",
            "trailer",
            "work_items_dir",
            "workflow",
        ],
    )?;
    require_str("config.data", obj, "workflow")?;
    require_str("config.data", obj, "work_items_dir")?;
    require_str("config.data", obj, "trailer")?;
    require_str("config.data", obj, "base_branch")?;
    require_str("config.data", obj, "finish_mode")?;
    require_str("config.data", obj, "metrics_file")?;

    let Some(gate_val) = obj.get("gate") else {
        return Err(breaking_change("missing `config.data.gate`"));
    };
    let gate = check_exact_keys("config.data.gate", gate_val, &["command", "run_by"])?;
    require_str("config.data.gate", gate, "command")?;
    require_str("config.data.gate", gate, "run_by")?;

    let Some(commit_val) = obj.get("commit") else {
        return Err(breaking_change("missing `config.data.commit`"));
    };
    let commit = check_exact_keys("config.data.commit", commit_val, &["message_check"])?;
    require_nullable_str("config.data.commit", commit, "message_check")?;

    // Additive key: how finish treats a base that moved ahead of the branch.
    let Some(finish_val) = obj.get("finish") else {
        return Err(breaking_change("missing `config.data.finish`"));
    };
    let finish = check_exact_keys("config.data.finish", finish_val, &["behind_base"])?;
    let behind_base = require_str("config.data.finish", finish, "behind_base")?;
    if !matches!(behind_base, "refuse" | "catch_up") {
        return Err(breaking_change(format!(
            "`config.data.finish.behind_base` must be `refuse` or `catch_up`, got `{behind_base}`"
        )));
    }

    let Some(review_val) = obj.get("review") else {
        return Err(breaking_change("missing `config.data.review`"));
    };
    let review = check_exact_keys(
        "config.data.review",
        review_val,
        &["cross_family", "required_on", "families"],
    )?;
    require_bool("config.data.review", review, "cross_family")?;
    require_str_array("config.data.review", review, "required_on")?;
    require_str_array_map("config.data.review", review, "families")?;

    Ok(())
}

fn check_ready_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("ready", envelope)?;
    let obj = check_exact_keys("ready.data", data, &["items"])?;
    let items = require_array("ready.data", obj, "items")?;
    for (idx, item) in items.iter().enumerate() {
        check_work_item_contract(&format!("ready.data.items[{idx}]"), item)?;
    }
    Ok(())
}

fn check_board_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("board", envelope)?;
    let obj = check_exact_keys("board.data", data, &["cycles", "delivered", "items"])?;
    let items = require_array("board.data", obj, "items")?;
    for (idx, item) in items.iter().enumerate() {
        check_work_item_contract(&format!("board.data.items[{idx}]"), item)?;
    }
    require_str_array("board.data", obj, "delivered")?;
    let cycles = require_array("board.data", obj, "cycles")?;
    for cycle in cycles {
        let Some(nodes) = cycle.as_array() else {
            return Err(breaking_change(
                "`board.data.cycles[]` entries must be arrays",
            ));
        };
        if nodes.iter().any(|n| !n.is_string()) {
            return Err(breaking_change(
                "`board.data.cycles[][]` entries must be strings",
            ));
        }
    }
    Ok(())
}

fn check_show_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("show", envelope)?;
    check_work_item_contract("show.data", data)
}

fn check_init_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("init", envelope)?;
    let obj = check_exact_keys(
        "init.data",
        data,
        &["base_branch", "config_path", "gate", "work_items_path"],
    )?;
    require_str("init.data", obj, "config_path")?;
    require_str("init.data", obj, "work_items_path")?;
    require_str("init.data", obj, "base_branch")?;
    require_nullable_str("init.data", obj, "gate")?;
    Ok(())
}

fn check_new_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("new", envelope)?;
    check_work_item_contract("new.data", data)
}

fn check_update_check_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("update --check", envelope)?;
    let obj = check_exact_keys(
        "update.data",
        data,
        &["current", "install_method", "latest", "update_available"],
    )?;
    require_str("update.data", obj, "current")?;
    require_nullable_str("update.data", obj, "latest")?;
    require_bool("update.data", obj, "update_available")?;
    let method = require_str("update.data", obj, "install_method")?;
    if !matches!(method, "installer" | "cargo" | "unknown") {
        return Err(breaking_change(format!(
            "`update.data.install_method` has unexpected value `{method}`"
        )));
    }
    Ok(())
}

fn check_stats_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("stats", envelope)?;
    let obj = check_exact_keys(
        "stats.data",
        data,
        &[
            "by_lane",
            "by_model",
            "by_model_thinking",
            "by_reviewer",
            "by_reviewer_thinking",
            "deliveries",
            "window",
        ],
    )?;
    require_u64("stats.data", obj, "deliveries")?;

    let Some(window_val) = obj.get("window") else {
        return Err(breaking_change("missing `stats.data.window`"));
    };
    let window = check_exact_keys(
        "stats.data.window",
        window_val,
        &["days", "since_unix", "until_unix"],
    )?;
    require_u64("stats.data.window", window, "days")?;
    require_u64("stats.data.window", window, "since_unix")?;
    require_u64("stats.data.window", window, "until_unix")?;

    let by_model = require_array("stats.data", obj, "by_model")?;
    for (idx, row) in by_model.iter().enumerate() {
        check_model_stats_row(&format!("stats.data.by_model[{idx}]"), row, false)?;
    }
    let by_model_thinking = require_array("stats.data", obj, "by_model_thinking")?;
    for (idx, row) in by_model_thinking.iter().enumerate() {
        check_model_stats_row(&format!("stats.data.by_model_thinking[{idx}]"), row, true)?;
    }

    let by_lane = require_array("stats.data", obj, "by_lane")?;
    for (idx, row) in by_lane.iter().enumerate() {
        let ctx = format!("stats.data.by_lane[{idx}]");
        let l = check_exact_keys(
            &ctx,
            row,
            &[
                "deliveries",
                "lane",
                "prod_lines_added",
                "prod_lines_deleted",
                "test_lines_added",
                "test_lines_deleted",
                "test_to_prod_ratio",
            ],
        )?;
        require_str(&ctx, l, "lane")?;
        require_u64(&ctx, l, "deliveries")?;
        require_u64(&ctx, l, "prod_lines_added")?;
        require_u64(&ctx, l, "prod_lines_deleted")?;
        require_u64(&ctx, l, "test_lines_added")?;
        require_u64(&ctx, l, "test_lines_deleted")?;
        require_nullable_number(&ctx, l, "test_to_prod_ratio")?;
    }

    let by_reviewer = require_array("stats.data", obj, "by_reviewer")?;
    for (idx, row) in by_reviewer.iter().enumerate() {
        check_reviewer_stats_row(&format!("stats.data.by_reviewer[{idx}]"), row, false)?;
    }
    let by_reviewer_thinking = require_array("stats.data", obj, "by_reviewer_thinking")?;
    for (idx, row) in by_reviewer_thinking.iter().enumerate() {
        check_reviewer_stats_row(
            &format!("stats.data.by_reviewer_thinking[{idx}]"),
            row,
            true,
        )?;
    }
    Ok(())
}

/// A `by_model` row; the `by_model_thinking` detail rows carry one extra nullable `thinking`.
fn check_model_stats_row(ctx: &str, row: &Value, with_thinking: bool) -> Result<(), String> {
    let mut keys = vec![
        "deliveries",
        "first_round_accepts",
        "median_review_rounds",
        "model",
        "prod_lines_added",
        "prod_lines_deleted",
        "review_issues",
        "reviewed",
        "test_lines_added",
        "test_lines_deleted",
        "test_to_prod_ratio",
        "waived",
    ];
    if with_thinking {
        keys.push("thinking");
    }
    let m = check_exact_keys(ctx, row, &keys)?;
    require_nullable_str(ctx, m, "model")?;
    if with_thinking {
        require_nullable_str(ctx, m, "thinking")?;
    }
    require_u64(ctx, m, "deliveries")?;
    require_u64(ctx, m, "reviewed")?;
    require_u64(ctx, m, "waived")?;
    require_u64(ctx, m, "first_round_accepts")?;
    require_nullable_number(ctx, m, "median_review_rounds")?;
    require_u64(ctx, m, "prod_lines_added")?;
    require_u64(ctx, m, "prod_lines_deleted")?;
    require_u64(ctx, m, "test_lines_added")?;
    require_u64(ctx, m, "test_lines_deleted")?;
    require_nullable_number(ctx, m, "test_to_prod_ratio")?;
    require_u64_map(ctx, m, "review_issues")
}

/// A `by_reviewer` row; the `by_reviewer_thinking` detail rows carry one extra nullable `thinking`.
fn check_reviewer_stats_row(ctx: &str, row: &Value, with_thinking: bool) -> Result<(), String> {
    let mut keys = vec!["first_round_accepts", "model", "reviews"];
    if with_thinking {
        keys.push("thinking");
    }
    let r = check_exact_keys(ctx, row, &keys)?;
    require_str(ctx, r, "model")?;
    if with_thinking {
        require_nullable_str(ctx, r, "thinking")?;
    }
    require_u64(ctx, r, "reviews")?;
    require_u64(ctx, r, "first_round_accepts")?;
    Ok(())
}

fn check_retro_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("retro", envelope)?;
    let obj = check_exact_keys(
        "retro.data",
        data,
        &[
            "deliveries",
            "insufficient_data",
            "matrix",
            "reviewer_rounds",
            "window",
        ],
    )?;
    require_u64("retro.data", obj, "deliveries")?;
    require_bool("retro.data", obj, "insufficient_data")?;

    let Some(window_val) = obj.get("window") else {
        return Err(breaking_change("missing `retro.data.window`"));
    };
    let window = check_exact_keys(
        "retro.data.window",
        window_val,
        &["days", "since_unix", "until_unix"],
    )?;
    require_u64("retro.data.window", window, "days")?;
    require_u64("retro.data.window", window, "since_unix")?;
    require_u64("retro.data.window", window, "until_unix")?;

    let matrix = require_array("retro.data", obj, "matrix")?;
    for (idx, row) in matrix.iter().enumerate() {
        let ctx = format!("retro.data.matrix[{idx}]");
        let m = check_exact_keys(
            &ctx,
            row,
            &[
                "deliveries",
                "deliveries_reverted",
                "deliveries_reworked",
                "first_round_accept_rate",
                "first_round_accepts",
                "impl_model",
                "insufficient_data",
                "lane",
                "median_review_rounds",
                "median_test_to_prod_ratio",
                "reviewed",
                "rework_is_approximate",
                "waived",
            ],
        )?;
        require_nullable_str(&ctx, m, "impl_model")?;
        require_str(&ctx, m, "lane")?;
        require_u64(&ctx, m, "deliveries")?;
        require_u64(&ctx, m, "reviewed")?;
        require_u64(&ctx, m, "waived")?;
        require_u64(&ctx, m, "first_round_accepts")?;
        require_nullable_number(&ctx, m, "median_review_rounds")?;
        require_nullable_number(&ctx, m, "first_round_accept_rate")?;
        require_nullable_number(&ctx, m, "median_test_to_prod_ratio")?;
        require_u64(&ctx, m, "deliveries_reverted")?;
        require_u64(&ctx, m, "deliveries_reworked")?;
        require_bool(&ctx, m, "rework_is_approximate")?;
        require_bool(&ctx, m, "insufficient_data")?;
    }

    let reviewer_rounds = require_array("retro.data", obj, "reviewer_rounds")?;
    for (idx, row) in reviewer_rounds.iter().enumerate() {
        let ctx = format!("retro.data.reviewer_rounds[{idx}]");
        let r = check_exact_keys(
            &ctx,
            row,
            &[
                "first_round_accept_rate",
                "first_round_accepts",
                "insufficient_data",
                "multi_round_rate",
                "multi_round_reviews",
                "reviewer_model",
                "reviews",
                "rounds_recorded",
            ],
        )?;
        require_str(&ctx, r, "reviewer_model")?;
        require_u64(&ctx, r, "reviews")?;
        require_u64(&ctx, r, "rounds_recorded")?;
        require_u64(&ctx, r, "first_round_accepts")?;
        require_u64(&ctx, r, "multi_round_reviews")?;
        require_nullable_number(&ctx, r, "first_round_accept_rate")?;
        require_nullable_number(&ctx, r, "multi_round_rate")?;
        require_bool(&ctx, r, "insufficient_data")?;
    }
    Ok(())
}

fn check_check_contract(envelope: &Value) -> Result<(), String> {
    let data = check_ok_envelope("check", envelope)?;
    let obj = check_exact_keys(
        "check.data",
        data,
        &["errors", "findings", "ok", "warnings"],
    )?;
    require_bool("check.data", obj, "ok")?;
    require_u64("check.data", obj, "errors")?;
    require_u64("check.data", obj, "warnings")?;
    let findings = require_array("check.data", obj, "findings")?;
    for (idx, finding) in findings.iter().enumerate() {
        let ctx = format!("check.data.findings[{idx}]");
        let f = check_exact_keys(
            &ctx,
            finding,
            &["code", "fix_hint", "message", "severity", "subject"],
        )?;
        require_str(&ctx, f, "code")?;
        let severity = require_str(&ctx, f, "severity")?;
        if !matches!(severity, "error" | "warn") {
            return Err(breaking_change(format!(
                "`{ctx}.severity` has unexpected value `{severity}`"
            )));
        }
        require_str(&ctx, f, "subject")?;
        require_str(&ctx, f, "message")?;
        require_nullable_str(&ctx, f, "fix_hint")?;
    }
    Ok(())
}

fn check_review_contract(
    command: &str,
    envelope: &Value,
    expect_receipt: bool,
) -> Result<(), String> {
    let data = check_ok_envelope(command, envelope)?;
    let data_ctx = format!("{command}.data");
    let obj = check_exact_keys(
        &data_ctx,
        data,
        &[
            "base",
            "changed_paths",
            "fingerprint",
            "matched_paths",
            "merge_base",
            "receipt",
            "required_by",
            "status",
            "work_item",
        ],
    )?;
    require_str(&data_ctx, obj, "work_item")?;
    require_str(&data_ctx, obj, "base")?;
    require_str(&data_ctx, obj, "merge_base")?;
    require_str(&data_ctx, obj, "fingerprint")?;
    require_str_array(&data_ctx, obj, "changed_paths")?;
    require_str_array(&data_ctx, obj, "matched_paths")?;
    match obj.get("required_by") {
        Some(Value::Null) => {}
        Some(Value::String(why)) if matches!(why.as_str(), "required_on" | "receipt") => {}
        other => {
            return Err(breaking_change(format!(
                "`{data_ctx}.required_by` must be null, `required_on` or `receipt`, got {other:?}"
            )));
        }
    }
    let status = require_str(&data_ctx, obj, "status")?;
    if !matches!(
        status,
        "not_required"
            | "required"
            | "stale"
            | "ambiguous_family"
            | "same_family_violation"
            | "unknown_family"
            | "blocked"
            | "approved"
    ) {
        return Err(breaking_change(format!(
            "`{data_ctx}.status` has unexpected value `{status}`"
        )));
    }
    match obj.get("receipt") {
        Some(Value::Null) if !expect_receipt => {}
        Some(receipt_val) if !receipt_val.is_null() => {
            let receipt_ctx = format!("{data_ctx}.receipt");
            let receipt = check_exact_keys(
                &receipt_ctx,
                receipt_val,
                &[
                    "base",
                    "fingerprint",
                    "history",
                    "impl_family",
                    "impl_model",
                    "impl_thinking",
                    "issues",
                    "recorded_at_unix",
                    "reviewer_family",
                    "reviewer_model",
                    "reviewer_thinking",
                    "rounds",
                    "summary",
                    "verdict",
                    "work_item",
                ],
            )?;
            require_str(&receipt_ctx, receipt, "work_item")?;
            require_str(&receipt_ctx, receipt, "impl_model")?;
            require_nullable_str(&receipt_ctx, receipt, "impl_thinking")?;
            require_str(&receipt_ctx, receipt, "reviewer_model")?;
            require_nullable_str(&receipt_ctx, receipt, "reviewer_thinking")?;
            require_str(&receipt_ctx, receipt, "impl_family")?;
            require_str(&receipt_ctx, receipt, "reviewer_family")?;
            let verdict = require_str(&receipt_ctx, receipt, "verdict")?;
            if !matches!(verdict, "accept" | "fix_before_merge" | "block") {
                return Err(breaking_change(format!(
                    "`{receipt_ctx}.verdict` has unexpected value `{verdict}`"
                )));
            }
            require_u64(&receipt_ctx, receipt, "rounds")?;
            require_str(&receipt_ctx, receipt, "summary")?;
            require_str(&receipt_ctx, receipt, "base")?;
            require_str(&receipt_ctx, receipt, "fingerprint")?;
            require_u64(&receipt_ctx, receipt, "recorded_at_unix")?;
            require_review_issues(&receipt_ctx, receipt, "issues")?;
            let history = require_array(&receipt_ctx, receipt, "history")?;
            for (idx, round_val) in history.iter().enumerate() {
                let round_ctx = format!("{receipt_ctx}.history[{idx}]");
                let round = check_exact_keys(
                    &round_ctx,
                    round_val,
                    &[
                        "fingerprint",
                        "impl_model",
                        "impl_thinking",
                        "issues",
                        "recorded_at_unix",
                        "reviewer_model",
                        "reviewer_thinking",
                        "rounds",
                        "summary",
                        "verdict",
                    ],
                )?;
                require_str(&round_ctx, round, "impl_model")?;
                require_nullable_str(&round_ctx, round, "impl_thinking")?;
                require_str(&round_ctx, round, "reviewer_model")?;
                require_nullable_str(&round_ctx, round, "reviewer_thinking")?;
                let round_verdict = require_str(&round_ctx, round, "verdict")?;
                if !matches!(round_verdict, "accept" | "fix_before_merge" | "block") {
                    return Err(breaking_change(format!(
                        "`{round_ctx}.verdict` has unexpected value `{round_verdict}`"
                    )));
                }
                require_review_issues(&round_ctx, round, "issues")?;
                require_u64(&round_ctx, round, "rounds")?;
                require_str(&round_ctx, round, "summary")?;
                require_str(&round_ctx, round, "fingerprint")?;
                require_u64(&round_ctx, round, "recorded_at_unix")?;
            }
        }
        _ => {
            return Err(breaking_change(format!(
                "`{data_ctx}.receipt` must be {}",
                if expect_receipt {
                    "an object"
                } else {
                    "an object or null"
                }
            )));
        }
    }
    Ok(())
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
            return Err(breaking_change(
                "`gate.data.exit_code` must be an integer or null",
            ));
        }
    }
    require_u64("gate.data", obj, "duration_ms")?;
    require_str("gate.data", obj, "stdout_tail")?;
    require_str("gate.data", obj, "stderr_tail")?;
    require_bool("gate.data", obj, "stdout_truncated")?;
    require_bool("gate.data", obj, "stderr_truncated")?;
    Ok(())
}

const FINISH_DATA_KEYS: [&str; 19] = [
    "catch_up",
    "commit",
    "commit_paths",
    "dry_run",
    "failed_step",
    "gate",
    "integration",
    "message",
    "message_check",
    "mode",
    "queue_busy",
    "queue_wait_ms",
    "reason",
    "recovery_hint",
    "review_status",
    "review_waived",
    "steps",
    "success",
    "work_item",
];

pub(crate) fn check_finish_contract(
    envelope: &Value,
    success: bool,
    committed: bool,
) -> Result<(), String> {
    let data = check_ok_envelope("finish", envelope)?;
    let obj = check_exact_keys("finish.data", data, &FINISH_DATA_KEYS)?;
    require_str("finish.data", obj, "work_item")?;
    require_str("finish.data", obj, "mode")?;
    require_str("finish.data", obj, "message")?;
    require_bool("finish.data", obj, "dry_run")?;
    if require_bool("finish.data", obj, "success")? != success {
        return Err(breaking_change(format!(
            "expected `finish.data.success == {success}`"
        )));
    }
    let steps = require_array("finish.data", obj, "steps")?;
    let names: Vec<&str> = steps
        .iter()
        .filter_map(|step| step.get("step").and_then(Value::as_str))
        .collect();
    if names != ["pre_flight", "gate", "review_check", "commit", "integrate"] {
        return Err(breaking_change(format!(
            "`finish.data.steps` must hold the five steps in order, got {names:?}"
        )));
    }
    for (idx, step) in steps.iter().enumerate() {
        let ctx = format!("finish.data.steps[{idx}]");
        let step = check_exact_keys(&ctx, step, &["detail", "status", "step"])?;
        require_str(&ctx, step, "status")?;
        require_nullable_str(&ctx, step, "detail")?;
    }
    // The failure object: `failed_step`, `reason` and `recovery_hint` are all null on success
    // and all strings on a failure.
    for key in ["failed_step", "reason", "recovery_hint"] {
        let value = obj.get(key).unwrap_or(&Value::Null);
        if success != value.is_null() || (!success && !value.is_string()) {
            return Err(breaking_change(format!(
                "`finish.data.{key}` must be {} when success is {success}",
                if success { "null" } else { "a string" }
            )));
        }
    }
    require_nullable_str("finish.data", obj, "review_status")?;
    // Additive key: the reason a required review was waived for, `null` otherwise.
    require_nullable_str("finish.data", obj, "review_waived")?;
    require_nullable_str("finish.data", obj, "commit")?;
    // `commit` names the delivery commit once it exists: also when `integrate` failed.
    if obj.get("commit").is_some_and(Value::is_string) != committed {
        return Err(breaking_change(format!(
            "`finish.data.commit` must be {} here",
            if committed { "a string" } else { "null" }
        )));
    }
    // Additive key: the paths the delivery commit changes, the work item file included.
    let paths = require_array("finish.data", obj, "commit_paths")?;
    // Empty only when `pre_flight` failed before computing them: every later step (and a
    // success) has at least the item file.
    let before_paths = obj.get("failed_step").and_then(Value::as_str) == Some("pre_flight");
    if (paths.is_empty() && !before_paths)
        || !paths
            .iter()
            .all(|p| p.as_str().is_some_and(|p| !p.contains('\\')))
    {
        return Err(breaking_change(
            "`finish.data.commit_paths` must be an array of `/`-separated strings (non-empty unless `pre_flight` failed)",
        ));
    }
    // Additive keys of `behind_base = "catch_up"`, `null` otherwise: the wait for the finish
    // lock, whether a dry run found it held, and the catch-up (planned or applied).
    require_nullable_number("finish.data", obj, "queue_wait_ms")?;
    if !matches!(obj.get("queue_busy"), Some(Value::Null | Value::Bool(_))) {
        return Err(breaking_change(
            "`finish.data.queue_busy` must be a boolean or null",
        ));
    }
    if let Some(catch_up) = obj.get("catch_up").filter(|c| !c.is_null()) {
        let ctx = "finish.data.catch_up";
        let keys = ["applied", "from", "to"];
        let catch_up = check_exact_keys(ctx, catch_up, &keys)?;
        require_bool(ctx, catch_up, "applied")?;
        require_str(ctx, catch_up, "from")?;
        require_str(ctx, catch_up, "to")?;
    }
    if let Some(gate) = obj.get("gate").filter(|g| !g.is_null()) {
        check_gate_report("finish.data.gate", gate)?;
    }
    // Additive key: the `[commit].message_check` run, `null` when none is configured.
    if let Some(check) = obj.get("message_check").filter(|c| !c.is_null()) {
        check_command_report("finish.data.message_check", check)?;
    }
    match obj.get("integration") {
        Some(Value::Null) if !success => {}
        Some(integration) if success => {
            let keys: &[&str] = if obj.get("mode").and_then(Value::as_str) == Some("pr") {
                &["base", "branch", "commit", "remote"]
            } else {
                &["base", "branch", "commit", "method", "previous_base"]
            };
            check_exact_keys("finish.data.integration", integration, keys)?;
        }
        _ => {
            return Err(breaking_change(
                "`finish.data.integration` is an object only on success",
            ));
        }
    }
    Ok(())
}

/// A refusal at `step` for `reason`: the failure shape of [`check_finish_contract`] with the two
/// stable string values the caller must be able to branch on.
pub(crate) fn check_finish_refusal(
    envelope: &Value,
    step: &str,
    reason: &str,
) -> Result<(), String> {
    check_finish_contract(envelope, false, false)?;
    let data = check_ok_envelope("finish", envelope)?;
    for (key, expected) in [("failed_step", step), ("reason", reason)] {
        if data.get(key).and_then(Value::as_str) != Some(expected) {
            return Err(breaking_change(format!(
                "expected `finish.data.{key} == {expected}`"
            )));
        }
    }
    Ok(())
}

/// The outcome of a repository command that is not the gate: the gate's keys without `base`.
fn check_command_report(context: &str, report: &Value) -> Result<(), String> {
    let obj = check_exact_keys(
        context,
        report,
        &[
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
    require_str(context, obj, "command")?;
    require_bool(context, obj, "passed")?;
    require_u64(context, obj, "duration_ms")?;
    Ok(())
}

fn check_gate_report(context: &str, gate: &Value) -> Result<(), String> {
    let obj = check_exact_keys(
        context,
        gate,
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
    require_str(context, obj, "command")?;
    require_bool(context, obj, "passed")?;
    require_u64(context, obj, "duration_ms")?;
    Ok(())
}

/// The positive side runs on real `kalibr finish` outputs in `finish_cli.rs` (a merge delivery,
/// a failed gate, a `pr` delivery), which call [`check_finish_contract`]: one real finish per
/// shape instead of a second set of repositories here.
#[test]
fn guard_3_finish_wire_contract_schema_v2_negative_fixtures() {
    // Negative fixtures: an added key, a removed key and a wrongly typed failure object.
    let data = json!({
        "commit": null, "commit_paths": ["docs/work-items/A.md"], "dry_run": false, "failed_step": null, "gate": null,
        "integration": null, "message": "m", "message_check": null, "mode": "merge", "reason": null,
        "catch_up": null, "queue_busy": null, "queue_wait_ms": null, "recovery_hint": null, "review_status": null, "review_waived": null, "success": true, "work_item": "A",
        "steps": []
    });
    let envelope = |data: Value| json!({ "schema_version": 2, "ok": true, "data": data });
    let mut added = data.clone();
    added["extra"] = json!(1);
    let res = check_finish_contract(&envelope(added), true, false);
    assert!(
        matches!(&res, Err(msg) if msg.contains("added") && msg.contains("extra") && msg.contains("finish.data")),
        "{res:?}"
    );
    let mut removed = data.clone();
    if let Some(map) = removed.as_object_mut() {
        map.remove("recovery_hint");
    }
    let res = check_finish_contract(&envelope(removed), true, false);
    assert!(
        matches!(&res, Err(msg) if msg.contains("removed") && msg.contains("recovery_hint")),
        "{res:?}"
    );
    let res = check_finish_contract(&envelope(data.clone()), false, false);
    assert!(
        matches!(&res, Err(msg) if msg.contains("success == false")),
        "{res:?}"
    );
    // The message check report is the gate's without `base`: a `base` key is an added key.
    let with_base = json!({
        "base": "main", "command": "c", "duration_ms": 1, "exit_code": 0, "passed": true,
        "stderr_tail": "", "stderr_truncated": false, "stdout_tail": "", "stdout_truncated": false
    });
    let res = check_command_report("finish.data.message_check", &with_base);
    assert!(
        matches!(&res, Err(msg) if msg.contains("added") && msg.contains("base") && msg.contains("finish.data.message_check")),
        "{res:?}"
    );
    // A refusal names its step and reason as plain strings.
    let mut refused = data;
    refused["success"] = json!(false);
    refused["failed_step"] = json!("pre_flight");
    refused["reason"] = json!("invalid_attribution");
    refused["recovery_hint"] = json!("h");
    refused["commit_paths"] = json!([]);
    refused["steps"] = json!([
        { "step": "pre_flight", "status": "failed", "detail": "d" },
        { "step": "gate", "status": "not_run", "detail": null },
        { "step": "review_check", "status": "not_run", "detail": null },
        { "step": "commit", "status": "not_run", "detail": null },
        { "step": "integrate", "status": "not_run", "detail": null },
    ]);
    let ok = check_finish_refusal(
        &envelope(refused.clone()),
        "pre_flight",
        "invalid_attribution",
    );
    assert_eq!(ok, Ok(()));
    // The waiver reason is a string or `null`.
    for (value, expected_ok) in [(json!("data only"), true), (json!(true), false)] {
        let mut waived = refused.clone();
        waived["review_waived"] = value;
        let res = check_finish_refusal(&envelope(waived), "pre_flight", "invalid_attribution");
        match (res, expected_ok) {
            (Ok(()), true) => {}
            (Err(msg), false) => assert!(msg.contains("review_waived"), "{msg}"),
            (other, _) => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(refused["commit_paths"], json!([]));
    let res = check_finish_refusal(&envelope(refused.clone()), "gate", "invalid_attribution");
    assert!(
        matches!(&res, Err(msg) if msg.contains("failed_step == gate")),
        "{res:?}"
    );
    // Empty `commit_paths` is not allowed once `pre_flight` passed.
    let mut gate_failed = refused;
    gate_failed["failed_step"] = json!("gate");
    gate_failed["reason"] = json!("gate_failed");
    let res = check_finish_refusal(&envelope(gate_failed), "gate", "gate_failed");
    assert!(
        matches!(&res, Err(msg) if msg.contains("commit_paths")),
        "{res:?}"
    );
}

#[test]
fn guard_3_wire_contract_schema_v2_matches_cli_outputs() {
    let repo = TempRepo::new();
    repo.write_config(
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
    repo.write_item("A", "rank = 1\n", "Body A\n");
    repo.write_item(
        "B",
        "rank = 2\ndepends_on = [\"A\"]\npaths = [\"docs/**\"]\n",
        "Body B\n",
    );
    // Held: on the board with `state = "ready"`, never offered by `ready`.
    repo.write_item("L", "on_hold = \"owner decision\"\nrank = 3\n", "Body L\n");

    // One fixture, every command run concurrently (each is an independent read-only process).
    // The gate invocation is Unix-only (`exit 0` is run through `sh -c`); everything else is portable.
    let mut invocations: Vec<(&str, Vec<&str>)> = vec![
        ("config", vec!["--json", "config"]),
        ("check", vec!["--json", "check"]),
        ("ready", vec!["--json", "ready"]),
        ("board", vec!["--json", "board"]),
        ("show", vec!["--json", "show", "B"]),
        ("show-missing", vec!["--json", "show", "NOPE"]),
        ("stats", vec!["--json", "stats"]),
        ("retro", vec!["--json", "retro"]),
    ];
    if cfg!(unix) {
        invocations.push(("gate", vec!["--json", "gate"]));
    }
    let mut outputs: BTreeMap<&str, Output> = std::thread::scope(|scope| {
        let handles: Vec<_> = invocations
            .iter()
            .map(|(name, args)| (*name, scope.spawn(|| kalibr(&repo, args))))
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
    let check_out = take("check");
    let ready_out = take("ready");
    let board_out = take("board");
    let show_out = take("show");
    let err_out = take("show-missing");
    let stats_out = take("stats");
    let retro_out = take("retro");

    assert!(config_out.status.success(), "config failed");
    let config_json = parse_json(&config_out, &["--json", "config"]);
    if let Err(msg) = check_config_contract(&config_json) {
        panic!("{msg}");
    }

    assert_eq!(check_out.status.code(), Some(1), "check on unborn repo");
    let check_json = parse_json(&check_out, &["--json", "check"]);
    if let Err(msg) = check_check_contract(&check_json) {
        panic!("{msg}");
    }
    assert!(
        check_json["data"]["findings"]
            .as_array()
            .is_some_and(|f| !f.is_empty()),
        "expected check findings on unborn repo: {check_json}"
    );

    assert!(ready_out.status.success(), "ready failed");
    let ready_json = parse_json(&ready_out, &["--json", "ready"]);
    if let Err(msg) = check_ready_contract(&ready_json) {
        panic!("{msg}");
    }
    // `ready` skips held items: `L` (`on_hold`, dependencies met) is excluded.
    assert_eq!(
        ready_json["data"]["items"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(ready_json["data"]["items"][0]["meta"]["id"], "A");

    assert!(board_out.status.success(), "board failed");
    let board_json = parse_json(&board_out, &["--json", "board"]);
    if let Err(msg) = check_board_contract(&board_json) {
        panic!("{msg}");
    }
    // `board.items` still holds every open item, held ones included, with the same states.
    assert_eq!(
        board_json["data"]["items"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(board_json["data"]["items"][2]["meta"]["id"], "L");
    assert_eq!(board_json["data"]["items"][2]["state"], "ready");

    assert!(show_out.status.success(), "show B failed");
    let show_json = parse_json(&show_out, &["--json", "show", "B"]);
    if let Err(msg) = check_show_contract(&show_json) {
        panic!("{msg}");
    }
    // Forward slashes on every OS (`portable_path`, docs/architecture.md): never platform-native.
    assert_eq!(show_json["data"]["path"], "docs/work-items/B.md");
    assert_eq!(show_json["data"]["state"], "blocked");
    assert_eq!(
        show_json["data"]["meta"]["paths"],
        serde_json::json!(["docs/**"])
    );
    assert_eq!(board_json["data"]["items"][2]["meta"]["paths"], Value::Null);

    assert!(!err_out.status.success(), "show NOPE should fail");
    let err_json = parse_json(&err_out, &["--json", "show", "NOPE"]);
    if let Err(msg) = check_err_envelope("show", &err_json) {
        panic!("{msg}");
    }

    assert!(stats_out.status.success(), "stats on unborn repo failed");
    let stats_json = parse_json(&stats_out, &["--json", "stats"]);
    if let Err(msg) = check_stats_contract(&stats_json) {
        panic!("{msg}");
    }
    assert_eq!(stats_json["data"]["deliveries"], 0);

    assert!(retro_out.status.success(), "retro on unborn repo failed");
    let retro_json = parse_json(&retro_out, &["--json", "retro"]);
    if let Err(msg) = check_retro_contract(&retro_json) {
        panic!("{msg}");
    }
    assert_eq!(retro_json["data"]["deliveries"], 0);
    assert_eq!(retro_json["data"]["insufficient_data"], true);
    assert_eq!(retro_json["data"]["reviewer_rounds"], json!([]));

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
#[ignore = "slow"]
fn guard_3_init_and_review_wire_contracts_schema_v2() {
    let init_dir = TempDir::new("contract-init");
    let init_args = ["--json", "init"];

    let repo = TempRepo::new();
    repo.write_config("[review]\ncross_family = true\nrequired_on = [\"crates/core/**\"]\n");
    repo.write_item("A", "rank = 1\n", "Body A\n");
    repo.commit_empty("chore: seed");
    repo.write("crates/core/a.rs", "fn b() {}\n");

    let fix_args = [
        "--json",
        "review",
        "record",
        "A",
        "--impl",
        "claude-opus",
        "--impl-thinking",
        "high",
        "--reviewer",
        "gpt-5",
        "--reviewer-thinking",
        "medium",
        "--verdict",
        "fix_before_merge",
        "--issue",
        "tests",
    ];
    let (init_out, fix_out) = std::thread::scope(|scope| {
        let init = scope.spawn(|| kalibr(&init_dir, &init_args));
        let fix = scope.spawn(|| kalibr(&repo, &fix_args));
        let Ok(init) = init.join() else {
            panic!("init worker panicked");
        };
        let Ok(fix) = fix.join() else {
            panic!("review record fix worker panicked");
        };
        (init, fix)
    });

    assert!(init_out.status.success(), "init failed");
    let init_json = parse_json(&init_out, &init_args);
    if let Err(msg) = check_init_contract(&init_json) {
        panic!("{msg}");
    }

    assert!(fix_out.status.success(), "review record fix failed");
    let fix_json = parse_json(&fix_out, &fix_args);
    if let Err(msg) = check_review_contract("review record", &fix_json, true) {
        panic!("{msg}");
    }

    let rec_args = [
        "--json",
        "review",
        "record",
        "A",
        "--impl",
        "claude-opus",
        "--reviewer",
        "gpt-5",
        "--verdict",
        "accept",
        "--rounds",
        "2",
    ];
    let rec_out = kalibr(&repo, &rec_args);
    assert!(rec_out.status.success(), "review record failed");
    let rec_json = parse_json(&rec_out, &rec_args);
    if let Err(msg) = check_review_contract("review record", &rec_json, true) {
        panic!("{msg}");
    }
    assert_eq!(
        rec_json["data"]["receipt"]["history"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );

    let st_args = ["--json", "review", "status", "A"];
    let st_out = kalibr(&repo, &st_args);
    assert!(st_out.status.success(), "review status failed");
    let st_json = parse_json(&st_out, &st_args);
    if let Err(msg) = check_review_contract("review status", &st_json, true) {
        panic!("{msg}");
    }

    let new_args = ["--json", "new", "NEW-1", "--title", "Contract new item"];
    let new_out = kalibr(&repo, &new_args);
    assert!(new_out.status.success(), "new failed");
    let new_json = parse_json(&new_out, &new_args);
    if let Err(msg) = check_new_contract(&new_json) {
        panic!("{msg}");
    }

    let held_args = [
        "--json",
        "new",
        "NEW-2",
        "--title",
        "Held contract item",
        "--on-hold",
        "owner decision pending",
    ];
    let held_out = kalibr(&repo, &held_args);
    assert!(held_out.status.success(), "new --on-hold failed");
    let held_json = parse_json(&held_out, &held_args);
    if let Err(msg) = check_new_contract(&held_json) {
        panic!("{msg}");
    }
    assert_eq!(
        held_json["data"]["meta"]["on_hold"],
        "owner decision pending"
    );

    // Populated `stats --json` contract check (non-empty by_model, by_lane, by_reviewer).
    repo.commit_all("chore: seed");
    assert!(std::fs::remove_file(repo.root().join("docs/work-items/A.md")).is_ok());
    repo.write("crates/core/a.rs", "fn a() {}\nfn b() {}\n");
    repo.write("crates/core/tests/a.rs", "fn t() {}\n");
    repo.commit_all(
        "feat(core): deliver A\n\nWork-Item: A\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: 2\nReview-Issues: tests\nImpl-Thinking: high\nReviewer-Thinking: medium",
    );
    let stats_args = ["--json", "stats"];
    let stats_out = kalibr(&repo, &stats_args);
    assert!(stats_out.status.success(), "populated stats failed");
    let stats_json = parse_json(&stats_out, &stats_args);
    if let Err(msg) = check_stats_contract(&stats_json) {
        panic!("{msg}");
    }
    assert_eq!(stats_json["data"]["deliveries"], 1);
    assert_eq!(
        stats_json["data"]["by_model"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        stats_json["data"]["by_lane"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        stats_json["data"]["by_reviewer"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        stats_json["data"]["by_model_thinking"][0]["thinking"],
        "high"
    );
    assert_eq!(
        stats_json["data"]["by_reviewer_thinking"][0]["thinking"],
        "medium"
    );

    // Populated `retro --json` contract check (non-empty matrix and reviewer rounds).
    for (id, lane) in [
        ("T-1", "tooling"),
        ("T-2", "tooling"),
        ("C-2", "core"),
        ("C-3", "core"),
    ] {
        repo.write_item(id, &format!("lane = \"{lane}\"\n"), "Body\n");
    }
    repo.commit_all("chore: seed retro items");
    for (idx, id) in ["T-1", "T-2", "C-2", "C-3"].into_iter().enumerate() {
        assert!(std::fs::remove_file(repo.root().join(format!("docs/work-items/{id}.md"))).is_ok());
        repo.write(&format!("crates/core/f{idx}.rs"), "fn f() {}\n");
        repo.write(&format!("crates/core/tests/f{idx}.rs"), "fn t() {}\n");
        let rounds = if idx == 0 { 2 } else { 1 };
        repo.commit_all(&format!(
            "feat(core): deliver {id}\n\nWork-Item: {id}\nImpl-Model: claude-opus\nReviewer-Model: gpt-5\nReview-Rounds: {rounds}"
        ));
    }
    let retro_args = ["--json", "retro"];
    let retro_out = kalibr(&repo, &retro_args);
    assert!(retro_out.status.success(), "populated retro failed");
    let retro_json = parse_json(&retro_out, &retro_args);
    if let Err(msg) = check_retro_contract(&retro_json) {
        panic!("{msg}");
    }
    assert_eq!(retro_json["data"]["deliveries"], 5);
    assert_eq!(retro_json["data"]["insufficient_data"], false);
    assert_eq!(
        retro_json["data"]["matrix"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(
        retro_json["data"]["reviewer_rounds"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        retro_json["data"]["reviewer_rounds"][0]["rounds_recorded"],
        5
    );
}

#[test]
fn guard_3_update_wire_contract_schema_v2() {
    let dir = TempDir::new("contract-update");
    let bare = dir.path().join("remote.git");
    let bare_str = bare.to_str().unwrap_or_default();
    let init_out = crate::common::git_command()
        .args(["init", "-q", "--bare", bare_str])
        .output()
        .unwrap_or_else(|e| panic!("git init --bare failed: {e}"));
    assert!(init_out.status.success());

    let seed = TempRepo::new();
    seed.commit_empty("seed");
    seed.git(&["tag", "v99.0.0"]);
    seed.git(&["push", "-q", bare_str, "HEAD:refs/heads/main", "--tags"]);

    let args = ["--json", "update", "--check"];
    let out = crate::common::kalibr_command(&dir)
        .env("KALIBR_UPDATE_REPO", &bare)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("kalibr update --check failed: {e}"));
    assert!(out.status.success(), "update --check failed");
    let json = parse_json(&out, &args);
    if let Err(msg) = check_update_check_contract(&json) {
        panic!("{msg}");
    }
}

#[test]
fn guard_3_delivered_show_carries_the_delivering_commit() {
    let repo = TempRepo::new();
    repo.write_config("");
    repo.write_item("A", "rank = 1\n", "Body A\n");
    repo.commit_all("chore: add A");
    repo.git(&["rm", "-q", "docs/work-items/A.md"]);
    let delivered = repo.commit_all("feat: deliver A\n\nWork-Item: A");

    let args = ["--json", "show", "A"];
    let show_json = parse_json(&kalibr(&repo, &args), &args);
    if let Err(msg) = check_show_contract(&show_json) {
        panic!("{msg}");
    }
    assert_eq!(show_json["data"]["state"], "delivered");
    assert_eq!(show_json["data"]["delivered_commit"], delivered);
    assert_eq!(show_json["data"]["path"], "docs/work-items/A.md");
}

#[test]
fn guard_3_negative_fixtures_catch_contract_breaks() {
    let valid_item = json!({
        "meta": {
            "id": "A",
            "title": "Title A",
            "priority": "p0",
            "on_hold": null,
            "rank": 1,
            "lane": "core",
            "depends_on": [],
            "source": [],
            "paths": null
        },
        "body": "Body",
        "path": "docs/work-items/A.md",
        "state": "ready",
        "unmet_dependencies": [],
        "delivered_commit": null
    });

    assert_eq!(check_work_item_contract("show.data", &valid_item), Ok(()));

    // `meta.paths` is null or an array of strings, and always present.
    for (paths, fragment) in [
        (Some(json!("docs/**")), "array"),
        (Some(json!(["docs/**", 3])), "strings"),
        (None, "removed"),
    ] {
        let mut item = valid_item.clone();
        match &paths {
            Some(value) => item["meta"]["paths"] = value.clone(),
            None => {
                item["meta"]
                    .as_object_mut()
                    .map(|meta| meta.remove("paths"));
            }
        }
        let res = check_work_item_contract("show.data", &item);
        assert!(
            matches!(&res, Err(msg) if msg.contains("paths") && msg.contains(fragment)),
            "{paths:?}: {res:?}"
        );
    }

    // `meta.on_hold` is a string or null, always present; `waiting` left the `priority` enum.
    assert_eq!(
        check_work_item_contract("show.data", &{
            let mut item = valid_item.clone();
            item["meta"]["on_hold"] = json!("owner decision pending");
            item
        }),
        Ok(())
    );
    for (key, value, fragment) in [
        ("on_hold", Some(json!(3)), "string or null"),
        ("on_hold", None, "removed"),
        ("priority", Some(json!("waiting")), "p0, p1, p2, p3"),
        ("priority", Some(json!("later")), "p0, p1, p2, p3"),
    ] {
        let mut item = valid_item.clone();
        match &value {
            Some(value) => item["meta"][key] = value.clone(),
            None => {
                item["meta"].as_object_mut().map(|meta| meta.remove(key));
            }
        }
        let res = check_work_item_contract("show.data", &item);
        assert!(
            matches!(&res, Err(msg) if msg.contains(key) && msg.contains(fragment)),
            "{key}={value:?}: {res:?}"
        );
    }

    // `delivered_commit` must be a full oid exactly when the item is delivered.
    for (state, commit) in [
        ("delivered", Value::Null),
        ("ready", json!("0123456789abcdef0123456789abcdef01234567")),
        ("delivered", json!("abc123")),
    ] {
        let mut item = valid_item.clone();
        item["state"] = json!(state);
        item["delivered_commit"] = commit;
        let res = check_work_item_contract("show.data", &item);
        assert!(
            matches!(&res, Err(msg) if msg.contains("delivered_commit")),
            "{state}: {res:?}"
        );
    }

    // Added key in `board.data`
    let board_added = json!({
        "schema_version": 2,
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
        matches!(
            &res,
            Err(msg)
                if msg.contains("added")
                    && msg.contains("extra_field")
                    && msg.contains("board.data")
                    && msg.contains("document in docs/architecture.md")
                    && msg.contains("update contracts.rs")
                    && !msg.contains("bump schema_version")
        ),
        "expected added key in board.data to fail, got {res:?}"
    );

    // Removed key in `board.data`
    let board_removed = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "items": [],
            "delivered": []
        }
    });
    let res = check_board_contract(&board_removed);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("breaking change")
                    && msg.contains("removed")
                    && msg.contains("cycles")
                    && msg.contains("board.data")
                    && msg.contains("bump schema_version")
                    && !msg.contains("document in docs/architecture.md")
        ),
        "expected removed key in board.data to fail, got {res:?}"
    );

    // Wrong schema_version
    let bad_version = json!({
        "schema_version": 1,
        "ok": true,
        "data": { "items": [] }
    });
    let res = check_ready_contract(&bad_version);
    assert!(
        matches!(&res, Err(msg) if msg.contains("schema_version")),
        "expected schema_version != 2 to fail, got {res:?}"
    );

    // Backslash in WorkItem.path
    let backslash_show = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "meta": {
                "id": "A",
                "title": "Title A",
                "priority": "p0",
                "on_hold": null,
                "rank": 1,
                "lane": "core",
                "depends_on": [],
                "source": [],
                "paths": null
            },
            "body": "Body",
            "path": "docs\\work-items\\A.md",
            "state": "ready",
            "unmet_dependencies": [],
            "delivered_commit": null
        }
    });
    let res = check_show_contract(&backslash_show);
    assert!(
        matches!(&res, Err(msg) if msg.contains("path") && msg.contains("`/`")),
        "expected backslash path to fail, got {res:?}"
    );

    // Extra key in ok:false error envelope
    let bad_err = json!({
        "schema_version": 2,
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
        "schema_version": 2,
        "ok": true,
        "data": {
            "work_items_dir": "docs/work-items",
            "trailer": "Work-Item",
            "base_branch": "main",
            "finish_mode": "merge",
            "metrics_file": ".kalibr/deliveries.jsonl",
            "workflow": "text",
            "gate": { "command": "exit 0", "run_by": "agent" },
            "commit": { "message_check": null },
            "finish": { "behind_base": "refuse" },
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
        "schema_version": 2,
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

    // Added key in `init.data` (must name docs/architecture.md + contracts.rs, not schema_version)
    let init_added = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "config_path": ".delivery.toml",
            "work_items_path": "docs/work-items",
            "base_branch": "main",
            "gate": null,
            "extra": true
        }
    });
    let res = check_init_contract(&init_added);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("added")
                    && msg.contains("extra")
                    && msg.contains("init.data")
                    && msg.contains("document in docs/architecture.md")
                    && msg.contains("update contracts.rs")
                    && !msg.contains("bump schema_version")
        ),
        "expected added key in init.data to fail, got {res:?}"
    );

    // Removed key in `init.data` (must name breaking change + bump schema_version)
    let init_removed = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "config_path": ".delivery.toml"
        }
    });
    let res = check_init_contract(&init_removed);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("breaking change")
                    && msg.contains("removed")
                    && msg.contains("work_items_path")
                    && msg.contains("bump schema_version")
                    && !msg.contains("document in docs/architecture.md")
        ),
        "expected removed key in init.data to fail, got {res:?}"
    );

    // Retyped key in `check.data` (must name breaking change + bump schema_version)
    let check_retyped = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "ok": true,
            "errors": "0",
            "warnings": 0,
            "findings": []
        }
    });
    let res = check_check_contract(&check_retyped);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("breaking change")
                    && msg.contains("check.data.errors")
                    && msg.contains("bump schema_version")
                    && !msg.contains("document in docs/architecture.md")
        ),
        "expected retyped check.data.errors to fail, got {res:?}"
    );

    // Missing key in `check.data.findings[0]`
    let check_finding_removed = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "ok": false,
            "errors": 1,
            "warnings": 0,
            "findings": [{
                "code": "gate_missing",
                "severity": "error",
                "subject": "[gate]",
                "message": "missing"
            }]
        }
    });
    let res = check_check_contract(&check_finding_removed);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("breaking change")
                    && msg.contains("removed")
                    && msg.contains("fix_hint")
                    && msg.contains("bump schema_version")
        ),
        "expected missing fix_hint in check finding to fail, got {res:?}"
    );

    // Added key in `review record.data.receipt`
    let review_receipt_added = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "work_item": "A",
            "base": "refs/heads/main",
            "merge_base": "0000",
            "fingerprint": "1111",
            "changed_paths": [],
            "matched_paths": [],
            "required_by": "receipt",
            "status": "approved",
            "receipt": {
                "work_item": "A",
                "impl_model": "claude-opus",
                "impl_thinking": null,
                "reviewer_model": "gpt-5",
                "reviewer_thinking": null,
                "impl_family": "anthropic",
                "reviewer_family": "openai",
                "verdict": "accept",
                "rounds": 1,
                "summary": "",
                "base": "refs/heads/main",
                "fingerprint": "1111",
                "recorded_at_unix": 1760000000,
                "issues": [],
                "history": [],
                "extra": "nope"
            }
        }
    });
    let res = check_review_contract("review record", &review_receipt_added, true);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("added")
                    && msg.contains("extra")
                    && msg.contains("review record.data.receipt")
                    && msg.contains("document in docs/architecture.md")
                    && msg.contains("update contracts.rs")
                    && !msg.contains("bump schema_version")
        ),
        "expected added key in review receipt to fail, got {res:?}"
    );

    // Removed key in `review status.data.receipt`
    let review_receipt_removed = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "work_item": "A",
            "base": "refs/heads/main",
            "merge_base": "0000",
            "fingerprint": "1111",
            "changed_paths": [],
            "matched_paths": [],
            "required_by": "receipt",
            "status": "approved",
            "receipt": {
                "work_item": "A",
                "impl_model": "claude-opus",
                "impl_thinking": null,
                "reviewer_model": "gpt-5",
                "reviewer_thinking": null,
                "impl_family": "anthropic",
                "reviewer_family": "openai",
                "rounds": 1,
                "summary": "",
                "base": "refs/heads/main",
                "fingerprint": "1111",
                "recorded_at_unix": 1760000000,
                "issues": [],
                "history": []
            }
        }
    });
    let res = check_review_contract("review status", &review_receipt_removed, true);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("breaking change")
                    && msg.contains("removed")
                    && msg.contains("verdict")
                    && msg.contains("bump schema_version")
                    && !msg.contains("document in docs/architecture.md")
        ),
        "expected removed verdict in review receipt to fail, got {res:?}"
    );

    // Custom type check: `ready.data.items` as an object instead of an array
    let ready_items_object = json!({
        "schema_version": 2,
        "ok": true,
        "data": { "items": {} }
    });
    let res = check_ready_contract(&ready_items_object);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("breaking change")
                    && msg.contains("ready.data.items")
                    && msg.contains("array")
                    && msg.contains("bump schema_version")
                    && !msg.contains("document in docs/architecture.md")
        ),
        "expected retyped ready.data.items to fail, got {res:?}"
    );

    // Update added, removed, and invalid install_method fixtures.
    let update_added = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "current": "0.1.0",
            "latest": "0.2.0",
            "update_available": true,
            "install_method": "installer",
            "extra": 1
        }
    });
    let res = check_update_check_contract(&update_added);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("added")
                    && msg.contains("extra")
                    && msg.contains("update.data")
                    && msg.contains("document in docs/architecture.md")
                    && msg.contains("update contracts.rs")
                    && !msg.contains("bump schema_version")
        ),
        "expected added key in update.data to fail, got {res:?}"
    );

    let update_bad_method = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "current": "0.1.0",
            "latest": null,
            "update_available": false,
            "install_method": "brew"
        }
    });
    let res = check_update_check_contract(&update_bad_method);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("breaking change")
                    && msg.contains("install_method")
                    && msg.contains("bump schema_version")
        ),
        "expected unknown install_method to fail, got {res:?}"
    );

    // Stats added key and removed nested key fixtures.
    let stats_added = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "window": { "days": 14, "since_unix": 1, "until_unix": 2 },
            "deliveries": 0,
            "by_model": [],
            "by_model_thinking": [],
            "by_lane": [],
            "by_reviewer": [],
            "by_reviewer_thinking": [],
            "extra": 1
        }
    });
    let res = check_stats_contract(&stats_added);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("added")
                    && msg.contains("extra")
                    && msg.contains("stats.data")
                    && msg.contains("document in docs/architecture.md")
                    && msg.contains("update contracts.rs")
                    && !msg.contains("bump schema_version")
        ),
        "expected added key in stats.data to fail, got {res:?}"
    );

    let stats_removed = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "window": { "days": 14, "since_unix": 1, "until_unix": 2 },
            "deliveries": 1,
            "by_model": [{
                "model": "claude-opus",
                "deliveries": 1,
                "reviewed": 1,
                "waived": 0,
                "first_round_accepts": 1,
                "median_review_rounds": 1.0,
                "prod_lines_added": 10,
                "prod_lines_deleted": 0,
                "test_lines_added": 5,
                "test_lines_deleted": 0,
                "review_issues": {}
            }],
            "by_model_thinking": [],
            "by_lane": [],
            "by_reviewer": [],
            "by_reviewer_thinking": []
        }
    });
    let res = check_stats_contract(&stats_removed);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("breaking change")
                    && msg.contains("removed")
                    && msg.contains("test_to_prod_ratio")
                    && msg.contains("bump schema_version")
        ),
        "expected removed test_to_prod_ratio in stats.data.by_model[0] to fail, got {res:?}"
    );

    // Retro added key and removed nested reviewer-rounds key fixtures.
    let retro_added = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "window": { "days": 30, "since_unix": 1, "until_unix": 2 },
            "deliveries": 0,
            "insufficient_data": true,
            "matrix": [],
            "reviewer_rounds": [],
            "extra": 1
        }
    });
    let res = check_retro_contract(&retro_added);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("added")
                    && msg.contains("extra")
                    && msg.contains("retro.data")
                    && msg.contains("document in docs/architecture.md")
                    && msg.contains("update contracts.rs")
                    && !msg.contains("bump schema_version")
        ),
        "expected added key in retro.data to fail, got {res:?}"
    );

    let retro_rounds_removed = json!({
        "schema_version": 2,
        "ok": true,
        "data": {
            "window": { "days": 30, "since_unix": 1, "until_unix": 2 },
            "deliveries": 5,
            "insufficient_data": false,
            "matrix": [],
            "reviewer_rounds": [{
                "reviewer_model": "gpt-5",
                "reviews": 5,
                "first_round_accepts": 4,
                "multi_round_reviews": 1,
                "first_round_accept_rate": 0.8,
                "multi_round_rate": 0.2,
                "insufficient_data": false
            }]
        }
    });
    let res = check_retro_contract(&retro_rounds_removed);
    assert!(
        matches!(
            &res,
            Err(msg)
                if msg.contains("breaking change")
                    && msg.contains("removed")
                    && msg.contains("rounds_recorded")
                    && msg.contains("bump schema_version")
        ),
        "expected removed rounds_recorded in retro reviewer_rounds to fail, got {res:?}"
    );
}
