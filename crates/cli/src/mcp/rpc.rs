//! Pure JSON-RPC 2.0 framing and MCP method dispatch: one input line in, at most one response
//! value out. No I/O, and tool execution is injected so the matrix is testable without a
//! repository.

use kalibr_core::config::{GateRunBy, ProjectConfig, workflow_text};
use serde_json::{Map, Value, json};

use super::exec::{CallConfig, ConfigSnapshot, ToolOutput};
use super::tools::{CallError, RUN_GATE, ToolCall, listed_tools, parse_call};

/// Revision of the MCP specification this server targets.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
/// Versions answered on `initialize`, newest first. The wire shapes used here are identical.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] =
    [LATEST_PROTOCOL_VERSION, "2025-06-18", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn error_response(id: Value, error: &RpcError) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": error.code, "message": error.message },
    })
}

/// Handle one line of input. `None` means "send nothing": notifications and stray responses.
pub fn handle_line<L, F>(line: &str, load: &mut L, exec: &mut F) -> Option<Value>
where
    L: FnMut() -> ConfigSnapshot,
    F: FnMut(ToolCall, &mut CallConfig<'_>) -> ToolOutput,
{
    match serde_json::from_str::<Value>(line) {
        Ok(message) => handle_message(message, load, exec),
        Err(err) => Some(parse_error(&err.to_string())),
    }
}

/// The response to a line that is not JSON (or not even UTF-8).
pub fn parse_error(detail: &str) -> Value {
    error_response(
        Value::Null,
        &RpcError::new(PARSE_ERROR, format!("parse error: {detail}")),
    )
}

fn handle_message<L, F>(message: Value, load: &mut L, exec: &mut F) -> Option<Value>
where
    L: FnMut() -> ConfigSnapshot,
    F: FnMut(ToolCall, &mut CallConfig<'_>) -> ToolOutput,
{
    let Value::Object(mut object) = message else {
        // Batches were removed from MCP: an array is as invalid as any other non-object.
        return Some(error_response(
            Value::Null,
            &RpcError::new(INVALID_REQUEST, "a request must be a single JSON object"),
        ));
    };
    let id = object.remove("id");
    let is_response = !object.contains_key("method")
        && (object.contains_key("result") || object.contains_key("error"));
    if is_response {
        return None;
    }
    let Some(Value::String(method)) = object.remove("method") else {
        return Some(error_response(
            echoable(id),
            &RpcError::new(INVALID_REQUEST, "a request needs a string `method`"),
        ));
    };
    // A notification never gets a reply, valid or not.
    let id = id?;
    if !is_valid_id(&id) {
        return Some(error_response(
            Value::Null,
            &RpcError::new(INVALID_REQUEST, "`id` must be a string or an integer"),
        ));
    }
    if object.get("jsonrpc") != Some(&json!("2.0")) {
        return Some(error_response(
            id,
            &RpcError::new(INVALID_REQUEST, "expected `\"jsonrpc\": \"2.0\"`"),
        ));
    }
    let params = object.remove("params").unwrap_or(Value::Null);
    Some(match dispatch(&method, params, load, exec) {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => error_response(id, &error),
    })
}

/// MCP request IDs are strings or integers (never null, never fractional).
fn is_valid_id(id: &Value) -> bool {
    match id {
        Value::String(_) => true,
        Value::Number(number) => number.is_i64() || number.is_u64(),
        _ => false,
    }
}

/// The id to put on an error response: the request's own when usable, else `null`.
fn echoable(id: Option<Value>) -> Value {
    id.filter(is_valid_id).unwrap_or(Value::Null)
}

/// The policy that shapes `initialize` and `tools/list`. A config that cannot be read gives the
/// default: those answers are advice, and every tool call reports the config error itself.
fn advertised_run_by(snapshot: &ConfigSnapshot) -> GateRunBy {
    snapshot
        .as_ref()
        .map(ProjectConfig::gate_run_by)
        .unwrap_or_default()
}

/// `.delivery.toml` is read by `initialize` and `tools/list` (once each) and, in a `tools/call`,
/// by the gate policy check and the tools that consume the config: one snapshot per call.
fn dispatch<L, F>(
    method: &str,
    params: Value,
    load: &mut L,
    exec: &mut F,
) -> Result<Value, RpcError>
where
    L: FnMut() -> ConfigSnapshot,
    F: FnMut(ToolCall, &mut CallConfig<'_>) -> ToolOutput,
{
    match method {
        "initialize" => initialize(&params, advertised_run_by(&load())),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": listed_tools(advertised_run_by(&load())) })),
        "tools/call" => call_tool(params, load, exec),
        other => Err(RpcError::new(
            METHOD_NOT_FOUND,
            format!("method not found: {other}"),
        )),
    }
}

/// Answer with the client's version when supported, else with the latest one.
fn initialize(params: &Value, run_by: GateRunBy) -> Result<Value, RpcError> {
    let Some(requested) = params.get("protocolVersion").and_then(Value::as_str) else {
        return Err(RpcError::new(
            INVALID_PARAMS,
            "`initialize` needs a string `protocolVersion`",
        ));
    };
    let version = SUPPORTED_PROTOCOL_VERSIONS
        .iter()
        .find(|supported| **supported == requested)
        .copied()
        .unwrap_or(LATEST_PROTOCOL_VERSION);
    Ok(json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "kalibr", "version": env!("CARGO_PKG_VERSION") },
        "instructions": workflow_text(run_by),
    }))
}

fn call_tool<L, F>(params: Value, load: &mut L, exec: &mut F) -> Result<Value, RpcError>
where
    L: FnMut() -> ConfigSnapshot,
    F: FnMut(ToolCall, &mut CallConfig<'_>) -> ToolOutput,
{
    let Value::Object(mut params) = params else {
        return Err(RpcError::new(
            INVALID_PARAMS,
            "`tools/call` needs an object `params`",
        ));
    };
    let Some(Value::String(name)) = params.remove("name") else {
        return Err(RpcError::new(
            INVALID_PARAMS,
            "`tools/call` needs a string `name`",
        ));
    };
    let arguments = match params.remove("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(arguments @ Value::Object(_)) => arguments,
        Some(_) => {
            return Err(RpcError::new(
                INVALID_PARAMS,
                "`arguments` must be an object",
            ));
        }
    };
    // The policy checked below and the config `run_gate` executes with are one snapshot; the
    // tools that ignore the config never read it.
    let mut config = CallConfig::new(load);
    if name == RUN_GATE {
        // `[gate] run_by = "host"` withdraws the tool: it is not listed and a call is refused. A
        // config that cannot be read is never permission to run the gate.
        match config.get() {
            Err(message) => return Ok(tool_result(ToolOutput::error(message))),
            Ok(config) if config.gate_run_by() == GateRunBy::Host => {
                return Ok(tool_result(ToolOutput::error(
                    "`run_gate` is disabled: `.delivery.toml` sets `[gate] run_by = \"host\"`, \
                     so the host runs the gate once, in `kalibr finish`; run the checks your \
                     repository's instructions name instead",
                )));
            }
            Ok(_) => {}
        }
    }
    let output = match parse_call(&name, arguments) {
        Ok(call) => exec(call, &mut config),
        Err(CallError::UnknownTool(name)) => {
            return Err(RpcError::new(
                INVALID_PARAMS,
                format!("unknown tool: {name}"),
            ));
        }
        // Spec: input validation problems are tool execution errors, so the model can retry.
        Err(CallError::InvalidArguments(message)) => {
            ToolOutput::error(format!("invalid arguments for `{name}`: {message}"))
        }
    };
    Ok(tool_result(output))
}

/// `CallToolResult`: the payload as one JSON text block (for hosts that only read `content`)
/// and as `structuredContent`.
fn tool_result(output: ToolOutput) -> Value {
    json!({
        "content": [{ "type": "text", "text": output.payload.to_string() }],
        "structuredContent": output.payload,
        "isError": output.is_error,
    })
}

#[cfg(test)]
mod tests {
    use kalibr_core::config::GateConfig;

    use super::super::tools::definitions;
    use super::*;

    /// What one line did: the response, each executed call with the snapshot it ran with, and
    /// how many times `.delivery.toml` was read.
    struct Outcome {
        response: Option<Value>,
        calls: Vec<ToolCall>,
        snapshots: Vec<ConfigSnapshot>,
        loads: usize,
    }

    fn config(run_by: GateRunBy) -> ConfigSnapshot {
        Ok(ProjectConfig {
            gate: Some(GateConfig {
                command: "true".to_string(),
                run_by,
            }),
            ..ProjectConfig::default()
        })
    }

    /// Run a line through the dispatcher; the n-th read of the config returns `snapshots[n]`
    /// (the last one repeats).
    fn run_with(line: &str, snapshots: &[ConfigSnapshot]) -> Outcome {
        let mut outcome = Outcome {
            response: None,
            calls: Vec::new(),
            snapshots: Vec::new(),
            loads: 0,
        };
        let mut calls = Vec::new();
        let mut seen = Vec::new();
        let mut loads = 0;
        let mut load = || {
            let snapshot = snapshots[loads.min(snapshots.len() - 1)].clone();
            loads += 1;
            snapshot
        };
        let mut exec = |call: ToolCall, config: &mut CallConfig<'_>| {
            // Like the real executor, only `run_gate` consumes the config among these calls.
            if matches!(call, ToolCall::RunGate(_)) {
                seen.push(config.get().clone());
            }
            calls.push(call);
            ToolOutput {
                payload: json!({ "stub": true }),
                is_error: false,
            }
        };
        outcome.response = handle_line(line, &mut load, &mut exec);
        outcome.calls = calls;
        outcome.snapshots = seen;
        outcome.loads = loads;
        outcome
    }

    /// Run a line under a repository with the default `run_by`, recording every executed call.
    fn run(line: &str) -> (Option<Value>, Vec<ToolCall>) {
        let outcome = run_with(line, &[config(GateRunBy::Agent)]);
        (outcome.response, outcome.calls)
    }

    fn reply(line: &str) -> Value {
        run(line)
            .0
            .unwrap_or_else(|| panic!("no response to {line}"))
    }

    fn assert_error(response: &Value, id: &Value, code: i64) {
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(&response["id"], id);
        assert_eq!(response["error"]["code"], code, "{response}");
        assert!(response["error"]["message"].is_string());
        assert!(response.get("result").is_none());
    }

    #[test]
    fn initialize_echoes_every_supported_version() {
        for version in SUPPORTED_PROTOCOL_VERSIONS {
            let line = format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"{version}","capabilities":{{}},"clientInfo":{{"name":"t","version":"1"}}}}}}"#
            );
            let response = reply(&line);
            assert_eq!(response["id"], 1);
            assert_eq!(response["result"]["protocolVersion"], version);
        }
    }

    #[test]
    fn initialize_answers_the_latest_version_to_an_unknown_one() {
        for requested in ["2099-01-01", "1999-01-01", "garbage"] {
            let line = format!(
                r#"{{"jsonrpc":"2.0","id":"a","method":"initialize","params":{{"protocolVersion":"{requested}"}}}}"#
            );
            let result = &reply(&line)["result"];
            assert_eq!(result["protocolVersion"], LATEST_PROTOCOL_VERSION);
        }
    }

    #[test]
    fn initialize_declares_only_the_tools_capability_and_server_info() {
        let response = reply(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        );
        let result = &response["result"];
        assert_eq!(result["capabilities"], json!({ "tools": {} }));
        assert_eq!(result["serverInfo"]["name"], "kalibr");
        assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(result["instructions"], workflow_text(GateRunBy::Agent));
    }

    #[test]
    fn initialize_without_a_string_protocol_version_is_invalid_params() {
        for params in [
            r#""params":{}"#,
            r#""params":{"protocolVersion":3}"#,
            r#""params":null"#,
        ] {
            let line = format!(r#"{{"jsonrpc":"2.0","id":9,"method":"initialize",{params}}}"#);
            assert_error(&reply(&line), &json!(9), INVALID_PARAMS);
        }
        assert_error(
            &reply(r#"{"jsonrpc":"2.0","id":9,"method":"initialize"}"#),
            &json!(9),
            INVALID_PARAMS,
        );
    }

    #[test]
    fn ping_returns_an_empty_result() {
        let response = reply(r#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#);
        assert_eq!(response["result"], json!({}));
        assert_eq!(response["id"], 5);
    }

    #[test]
    fn tools_list_returns_the_registry() {
        let response = reply(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
        assert_eq!(response["result"]["tools"], Value::Array(definitions()));
        // A cursor (or any params) is tolerated: the list is never paginated.
        let paged =
            reply(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{"cursor":"x"}}"#);
        assert_eq!(paged["result"]["tools"], response["result"]["tools"]);
    }

    const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
    const TOOLS_LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
    const RUN_GATE_CALL: &str =
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"run_gate"}}"#;

    #[test]
    fn run_by_shapes_the_instructions_and_the_list_and_an_unreadable_config_gives_the_default() {
        let broken: ConfigSnapshot = Err("invalid .delivery.toml".to_string());
        for (snapshot, run_by) in [
            (config(GateRunBy::Host), GateRunBy::Host),
            (config(GateRunBy::Agent), GateRunBy::Agent),
            (broken, GateRunBy::Agent),
        ] {
            let list = run_with(TOOLS_LIST, std::slice::from_ref(&snapshot));
            let mut expected = definitions();
            expected.retain(|tool| run_by == GateRunBy::Agent || tool["name"] != "run_gate");
            assert_eq!(
                list.response.unwrap_or_default()["result"]["tools"],
                Value::Array(expected)
            );
            let init = run_with(INITIALIZE, std::slice::from_ref(&snapshot));
            assert_eq!(
                init.response.unwrap_or_default()["result"]["instructions"],
                workflow_text(run_by)
            );
        }
    }

    #[test]
    fn the_config_is_read_by_initialize_tools_list_and_the_gate_call_and_by_no_delegated_tool() {
        let agent = [config(GateRunBy::Agent)];
        let call = |name: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"{name}"}}}}"#
            )
        };
        for name in ["board", "list_ready_items", "check"] {
            let outcome = run_with(&call(name), &agent);
            assert_eq!((outcome.calls.len(), outcome.loads), (1, 0), "{name}");
        }
        let shown = r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"show_item","arguments":{"id":"A"}}}"#;
        assert_eq!(run_with(shown, &agent).loads, 0);
        for (line, loads) in [
            (INITIALIZE, 1),
            (TOOLS_LIST, 1),
            // The policy check and the execution share the one read.
            (RUN_GATE_CALL, 1),
            (r#"{"jsonrpc":"2.0","id":4,"method":"ping"}"#, 0),
            (
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                0,
            ),
            (r#"{"jsonrpc":"2.0","id":5,"method":"nope"}"#, 0),
            (
                r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{}}"#,
                0,
            ),
        ] {
            assert_eq!(run_with(line, &agent).loads, loads, "{line}");
        }
    }

    #[test]
    fn run_by_host_refuses_a_run_gate_call_naming_the_key_without_executing_it() {
        for params in [
            r#"{"name":"run_gate"}"#,
            r#"{"name":"run_gate","arguments":{"bse":"main"}}"#,
        ] {
            let line =
                format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{params}}}"#);
            let outcome = run_with(&line, &[config(GateRunBy::Host)]);
            assert!(outcome.calls.is_empty(), "{params}");
            let response = outcome.response.unwrap_or_default();
            assert!(response.get("error").is_none(), "{response}");
            assert_eq!(response["result"]["isError"], true, "{response}");
            let message = response["result"]["structuredContent"]["error"]
                .as_str()
                .unwrap_or_default();
            assert!(message.contains("[gate] run_by"), "{message}");
        }
    }

    #[test]
    fn an_unreadable_config_never_lets_run_gate_run() {
        let broken: ConfigSnapshot = Err("invalid `.delivery.toml`: bad run_by".to_string());
        let outcome = run_with(RUN_GATE_CALL, &[broken]);
        assert!(outcome.calls.is_empty());
        let response = outcome.response.unwrap_or_default();
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(
            response["result"]["structuredContent"]["error"],
            "invalid `.delivery.toml`: bad run_by"
        );
    }

    /// The policy checked is the config the call executes with: a config that changes between
    /// two reads cannot make a call run under a policy it was not checked against.
    #[test]
    fn the_call_executes_with_the_snapshot_its_policy_was_checked_against() {
        let flipping = [config(GateRunBy::Agent), config(GateRunBy::Host)];
        let outcome = run_with(RUN_GATE_CALL, &flipping);
        assert_eq!(outcome.loads, 1);
        assert_eq!(outcome.snapshots, [config(GateRunBy::Agent)]);
    }

    #[test]
    fn notifications_and_client_responses_get_no_reply() {
        for line in [
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#,
            r#"{"jsonrpc":"2.0","method":"anything/unknown"}"#,
            // A request method sent without an id is a notification too.
            r#"{"jsonrpc":"2.0","method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":7,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":-1,"message":"x"}}"#,
        ] {
            let (response, calls) = run(line);
            assert_eq!(response, None, "{line}");
            assert!(calls.is_empty());
        }
    }

    #[test]
    fn malformed_json_is_a_parse_error_with_a_null_id() {
        for line in [
            "{",
            "not json",
            r#"{"jsonrpc":"2.0","id":1,"method":"#,
            "'single'",
        ] {
            assert_error(&reply(line), &Value::Null, PARSE_ERROR);
        }
    }

    #[test]
    fn structurally_invalid_requests_are_invalid_request() {
        // Non-objects and batches.
        for line in [
            "[]",
            "42",
            "\"x\"",
            "null",
            r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
        ] {
            assert_error(&reply(line), &Value::Null, INVALID_REQUEST);
        }
        // Unusable ids: the error cannot echo them.
        for line in [
            r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":{},"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":1.0,"method":"ping"}"#,
        ] {
            assert_error(&reply(line), &Value::Null, INVALID_REQUEST);
        }
        // An object without a `method` is no notification: it is invalid, with or without id.
        for line in [
            "{}",
            r#"{"jsonrpc":"2.0"}"#,
            r#"{"jsonrpc":"2.0","params":{}}"#,
            r#"{"jsonrpc":"2.0","method":7}"#,
        ] {
            assert_error(&reply(line), &Value::Null, INVALID_REQUEST);
        }
        // A usable id is echoed back.
        for line in [
            r#"{"id":4,"method":"ping"}"#,
            r#"{"jsonrpc":"1.0","id":4,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":4}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":7}"#,
        ] {
            assert_error(&reply(line), &json!(4), INVALID_REQUEST);
        }
    }

    #[test]
    fn integer_and_string_ids_are_echoed_unchanged() {
        for id in [
            json!(0),
            json!(-3),
            json!(u64::MAX),
            json!("abc"),
            json!(""),
        ] {
            let line = json!({ "jsonrpc": "2.0", "id": id, "method": "ping" }).to_string();
            assert_eq!(reply(&line)["id"], id);
        }
    }

    #[test]
    fn unsupported_legacy_revision_gets_the_latest_version() {
        // 2025-03-26 requires JSON-RPC batches, which this server rejects.
        let response = reply(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        );
        assert_eq!(
            response["result"]["protocolVersion"],
            LATEST_PROTOCOL_VERSION
        );
    }

    #[test]
    fn unknown_method_is_method_not_found_and_keeps_a_string_id() {
        let response = reply(r#"{"jsonrpc":"2.0","id":"req-1","method":"resources/list"}"#);
        assert_error(&response, &json!("req-1"), METHOD_NOT_FOUND);
        assert!(
            response["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("resources/list"))
        );
    }

    #[test]
    fn tools_call_with_a_malformed_envelope_is_invalid_params() {
        for params in [
            "null",
            "[]",
            "{}",
            r#"{"name":7}"#,
            r#"{"name":"board","arguments":[]}"#,
            r#"{"name":"board","arguments":"x"}"#,
        ] {
            let line =
                format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{params}}}"#);
            let (response, calls) = run(&line);
            assert_error(&response.unwrap_or_default(), &json!(1), INVALID_PARAMS);
            assert!(calls.is_empty(), "{params}");
        }
    }

    #[test]
    fn unknown_tool_is_invalid_params_and_never_executes() {
        let (response, calls) =
            run(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"not_a_tool"}}"#);
        let response = response.unwrap_or_default();
        assert_error(&response, &json!(3), INVALID_PARAMS);
        assert!(
            response["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("not_a_tool"))
        );
        assert!(calls.is_empty());
    }

    #[test]
    fn invalid_arguments_are_a_tool_error_result_and_never_execute() {
        let (response, calls) = run(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"show_item","arguments":{}}}"#,
        );
        let result = &response.unwrap_or_default()["result"];
        assert_eq!(result["isError"], true);
        let payload = &result["structuredContent"];
        assert_eq!(payload["schema_version"], 2);
        assert_eq!(payload["ok"], false);
        let message = payload["error"].as_str().unwrap_or_default();
        assert!(
            message.contains("show_item") && message.contains("missing field `id`"),
            "{message}"
        );
        assert!(calls.is_empty());
    }

    #[test]
    fn valid_call_executes_once_and_wraps_the_payload() {
        let (response, calls) = run(
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"show_item","arguments":{"id":"A"}}}"#,
        );
        assert_eq!(calls.len(), 1);
        assert!(matches!(&calls[0], ToolCall::ShowItem(args) if args.id == "A"));
        let response = response.unwrap_or_default();
        assert_eq!(response["id"], 8);
        let result = &response["result"];
        assert_eq!(result["isError"], false);
        assert_eq!(result["structuredContent"], json!({ "stub": true }));
        let content = result["content"].as_array().map_or(&[][..], Vec::as_slice);
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        // The text block carries the very same JSON.
        let text = content[0]["text"].as_str().unwrap_or_default();
        assert_eq!(
            serde_json::from_str::<Value>(text).ok(),
            Some(json!({ "stub": true }))
        );
    }

    #[test]
    fn missing_or_null_arguments_are_an_empty_object() {
        for params in [
            r#"{"name":"board"}"#,
            r#"{"name":"board","arguments":null}"#,
        ] {
            let line =
                format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{params}}}"#);
            let (_, calls) = run(&line);
            assert_eq!(calls, [ToolCall::Board], "{params}");
        }
    }

    #[test]
    fn a_failed_report_is_a_result_with_is_error_not_a_protocol_error() {
        let mut load = || config(GateRunBy::Agent);
        let mut exec = |_: ToolCall, _: &mut CallConfig<'_>| ToolOutput {
            payload: json!({ "passed": false }),
            is_error: true,
        };
        let line = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_gate"}}"#;
        let response = handle_line(line, &mut load, &mut exec).unwrap_or_default();
        assert!(response.get("error").is_none());
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(
            response["result"]["structuredContent"],
            json!({ "passed": false })
        );
    }

    #[test]
    fn tool_error_payload_is_the_cli_error_envelope() {
        let output = ToolOutput::error("boom");
        assert!(output.is_error);
        assert_eq!(
            output.payload,
            json!({ "schema_version": 2, "ok": false, "error": "boom" })
        );
    }
}
