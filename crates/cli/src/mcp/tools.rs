//! Tool registry: names, descriptions, input schemas and strict argument parsing.
//!
//! Everything here is pure. Arguments are parsed into a typed [`ToolCall`] before anything
//! touches the repository, so an invalid call can never reach `kalibr-core`.

use kalibr_core::config::GateRunBy;
use kalibr_core::review::{ReviewIssue, ReviewVerdict};
use serde::Deserialize;
use serde_json::{Value, json};

/// Deserialize an optional argument that, when present, must not be `null`: serde would
/// otherwise read `"dry_run": null` as "absent", and absent `dry_run` means a real run.
fn non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// A tool call whose arguments have been validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCall {
    ListReadyItems,
    Board,
    ShowItem(ShowItemArgs),
    Check,
    RunGate(RunGateArgs),
    ReviewStatus(ReviewStatusArgs),
    ReviewRecord(ReviewRecordArgs),
    FinishItem(FinishItemArgs),
    DeliveryStats(DeliveryStatsArgs),
    DeliveryRetro(DeliveryRetroArgs),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoArgs {}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShowItemArgs {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunGateArgs {
    #[serde(default, deserialize_with = "non_null")]
    pub base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewStatusArgs {
    pub id: String,
    #[serde(default, deserialize_with = "non_null")]
    pub base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRecordArgs {
    pub id: String,
    pub impl_model: String,
    #[serde(default, deserialize_with = "non_null")]
    pub impl_thinking: Option<String>,
    pub reviewer_model: String,
    #[serde(default, deserialize_with = "non_null")]
    pub reviewer_thinking: Option<String>,
    pub verdict: ReviewVerdict,
    #[serde(default, deserialize_with = "non_null")]
    pub rounds: Option<u32>,
    #[serde(default, deserialize_with = "non_null")]
    pub summary: Option<String>,
    #[serde(default, deserialize_with = "non_null")]
    pub base: Option<String>,
    #[serde(default, deserialize_with = "non_null")]
    pub issues: Option<Vec<ReviewIssue>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishItemArgs {
    pub id: String,
    pub message: String,
    #[serde(default, deserialize_with = "non_null")]
    pub dry_run: Option<bool>,
    #[serde(default, deserialize_with = "non_null")]
    pub impl_model: Option<String>,
    #[serde(default, deserialize_with = "non_null")]
    pub impl_thinking: Option<String>,
    #[serde(default, deserialize_with = "non_null")]
    pub waive_review: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryStatsArgs {
    #[serde(default, deserialize_with = "non_null")]
    pub days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryRetroArgs {
    #[serde(default, deserialize_with = "non_null")]
    pub days: Option<u32>,
}

/// Why [`parse_call`] refused a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// No tool has this name: a protocol error.
    UnknownTool(String),
    /// The arguments do not match the tool's input schema: an error the model can correct.
    InvalidArguments(String),
}

/// Validate `arguments` (a JSON object) against the tool called `name`.
pub fn parse_call(name: &str, arguments: Value) -> Result<ToolCall, CallError> {
    match name {
        "list_ready_items" => args::<NoArgs>(arguments).map(|_| ToolCall::ListReadyItems),
        "board" => args::<NoArgs>(arguments).map(|_| ToolCall::Board),
        "show_item" => args(arguments).map(ToolCall::ShowItem),
        "check" => args::<NoArgs>(arguments).map(|_| ToolCall::Check),
        RUN_GATE => args(arguments).map(ToolCall::RunGate),
        "review_status" => args(arguments).map(ToolCall::ReviewStatus),
        "review_record" => args(arguments).map(ToolCall::ReviewRecord),
        "finish_item" => args(arguments).map(ToolCall::FinishItem),
        "delivery_stats" => args(arguments).map(ToolCall::DeliveryStats),
        "delivery_retro" => args(arguments).map(ToolCall::DeliveryRetro),
        other => Err(CallError::UnknownTool(other.to_string())),
    }
}

fn args<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, CallError> {
    serde_json::from_value(arguments).map_err(|err| CallError::InvalidArguments(err.to_string()))
}

/// Optional thinking-level property of `review_record` (`role` is `implementing` or `reviewing`).
fn thinking_level(role: &str) -> Value {
    json!({
        "type": "string",
        "pattern": "^[a-z0-9][a-z0-9._-]{0,31}$",
        "description": format!("Optional thinking level of the {role} model, e.g. `low`, `medium`, `high`, `max`."),
    })
}

fn schema(properties: &Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn tool(name: &str, description: &str, input_schema: Value, read_only: bool) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
        "annotations": { "readOnlyHint": read_only, "openWorldHint": false },
    })
}

/// The tool that runs the gate: withdrawn when `[gate] run_by = "host"`.
pub const RUN_GATE: &str = "run_gate";

/// The `tools/list` payload under `run_by`: every tool, minus [`RUN_GATE`] when the host runs
/// the gate.
pub fn listed_tools(run_by: GateRunBy) -> Vec<Value> {
    let mut tools = definitions();
    if run_by == GateRunBy::Host {
        tools.retain(|tool| tool["name"] != RUN_GATE);
    }
    tools
}

/// The full registry, in a fixed order.
pub fn definitions() -> Vec<Value> {
    let id = |what: &str| json!({ "type": "string", "description": what });
    let base = json!({
        "type": "string",
        "description": "Base ref for the diff (defaults to `base_branch` from `.delivery.toml`).",
    });
    vec![
        tool(
            "list_ready_items",
            "List the open work items that are ready to start (every dependency delivered, \
             items with `meta.on_hold` set are excluded), ordered by priority p0-p3, then rank, then ID. \
             Call this to pick the next piece of work. Returns `{items: [...]}`.",
            schema(&json!({}), &[]),
            true,
        ),
        tool(
            "board",
            "Show every open work item grouped by state (ready / blocked), with the delivered \
             IDs and dependency cycles. Call this for the whole backlog; use \
             `list_ready_items` to just pick work.",
            schema(&json!({}), &[]),
            true,
        ),
        tool(
            "show_item",
            "Show one work item: metadata, state and the full Markdown spec with its \
             acceptance criteria. A delivered item is returned from its delivering commit's \
             parent with `state = delivered` and `delivered_commit`. Call this before \
             implementing an item.",
            schema(
                &json!({ "id": id("Work item ID, e.g. `CLI-MCP-SERVER`.") }),
                &["id"],
            ),
            true,
        ),
        tool(
            "check",
            "Lint the repository delivery contract, the backlog and Git hygiene (read-only). \
             Returns findings with fix hints; `isError` is set when an error-level finding exists.",
            schema(&json!({}), &[]),
            true,
        ),
        tool(
            "run_gate",
            "Run the repository quality gate configured in `.delivery.toml` against the current \
             working tree and return the report (`passed`, `exit_code`, output tails). Call it \
             while implementing to check your work. `isError` is set when the gate fails.",
            schema(&json!({ "base": base.clone() }), &[]),
            false,
        ),
        tool(
            "review_status",
            "Evaluate the review policy for the current diff of a work item. `status` is \
             `not_required`, `required` (no receipt yet), `stale`, `ambiguous_family`, `same_family_violation`, \
             `unknown_family`, `blocked` or `approved`. Call it after the gate passes to know \
             whether a cross-family review is still needed; only `not_required` and `approved` \
             let `finish_item` proceed.",
            schema(
                &json!({ "id": id("Work item ID."), "base": base.clone() }),
                &["id"],
            ),
            true,
        ),
        tool(
            "review_record",
            "Record a review receipt for a work item, bound to the current diff. Call it only as \
             the reviewer, or as the orchestrator relaying the reviewer's verdict, after \
             reviewing the diff; any later change to the diff invalidates the receipt.",
            schema(
                &json!({
                    "id": id("Work item ID."),
                    "impl_model": id("Model that implemented the work, e.g. `claude-opus`."),
                    "impl_thinking": thinking_level("implementing"),
                    "reviewer_model": id("Model that reviewed the work, e.g. `gpt-5`."),
                    "reviewer_thinking": thinking_level("reviewing"),
                    "verdict": {
                        "type": "string",
                        "enum": ["accept", "fix_before_merge", "block"],
                        "description": "Review outcome.",
                    },
                    "rounds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": u32::MAX,
                        "description": "Number of review rounds it took (default 1).",
                    },
                    "summary": { "type": "string", "description": "Short review summary." },
                    "base": base,
                    "issues": {
                        "type": "array",
                        "items": {
                            "type": "string",
                            "enum": ["bug", "tests", "scope", "complexity", "spec_drift"],
                        },
                        "description": "Optional reviewer-assigned issue categories for `fix_before_merge` or `block` verdicts; rejected with `accept`.",
                    },
                }),
                &["id", "impl_model", "reviewer_model", "verdict"],
            ),
            false,
        ),
        tool(
            "finish_item",
            "Deliver a work item: run the gate and the review check on the uncommitted working \
             tree, create ONE commit (implementation + item removal + trailer), then integrate \
             it. Normally called by the host/orchestrator, not by the implementing agent. Use \
             `dry_run` first to preview the plan, including `commit_paths`. A failed step is a \
             result with `isError` and a `recovery_hint`.",
            schema(
                &json!({
                    "id": id("Work item ID."),
                    "message": id(
                        "Conventional Commit message `<type>(<scope>): <subject>`; add a blank \
                         line then body paragraphs if needed.",
                    ),
                    "dry_run": {
                        "type": "boolean",
                        "description": "Only run the read-only checks and report the plan \
                                        (default false).",
                    },
                    "impl_model": id(
                        "Model that implemented the work, e.g. `claude-opus`; recorded as \
                         `Impl-Model` only when no accepted review receipt exists (a receipt's \
                         trailers take precedence).",
                    ),
                    "impl_thinking": thinking_level("implementing"),
                    "waive_review": id(
                        "Waive a required review that has no receipt: the delivery commit \
                         carries `Review-Waived: <reason>`. One non-empty line without control \
                         characters. Refused (`waiver_not_applicable`) when a receipt exists or \
                         no review is required.",
                    ),
                }),
                &["id", "message"],
            ),
            false,
        ),
        tool(
            "delivery_stats",
            "Compute empirical delivery stats (deliveries, review rounds, prod/test lines by \
             model, lane and reviewer) from Git trailers and numstat over the last `days` days \
             (default 14). Read-only.",
            schema(
                &json!({
                    "days": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": u32::MAX,
                        "description": "Lookback window in days (default 14).",
                    },
                }),
                &[],
            ),
            true,
        ),
        tool(
            "delivery_retro",
            "Compute evidence-based delivery steering signals (model x lane matrix, review \
             rounds per reviewer model) from Git trailers and numstat over the last \
             `days` days (default 30). Read-only.",
            schema(
                &json!({
                    "days": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": u32::MAX,
                        "description": "Lookback window in days (default 30).",
                    },
                }),
                &[],
            ),
            true,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        definitions()
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_string))
            .collect()
    }

    #[test]
    fn registry_lists_the_ten_tools_in_a_fixed_order() {
        assert_eq!(
            names(),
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
    }

    #[test]
    fn every_tool_has_a_description_and_a_closed_object_schema() {
        for tool in definitions() {
            let name = &tool["name"];
            assert!(
                tool["description"].as_str().is_some_and(|d| d.len() > 40),
                "{name}"
            );
            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"], "object", "{name}");
            assert_eq!(schema["additionalProperties"], false, "{name}");
            let props = schema["properties"].as_object();
            assert!(props.is_some(), "{name}");
            for required in schema["required"].as_array().into_iter().flatten() {
                let key = required.as_str().unwrap_or_default();
                assert!(
                    props.is_some_and(|p| p.contains_key(key)),
                    "{name}: required `{key}` is not a property"
                );
            }
        }
    }

    /// One call per tool that sets every argument: the schema's property names and the keys
    /// the parser accepts must be the same set.
    fn full_arguments(name: &str) -> Value {
        match name {
            "show_item" => json!({ "id": "A" }),
            "run_gate" => json!({ "base": "main" }),
            "review_status" => json!({ "id": "A", "base": "main" }),
            "review_record" => json!({
                "id": "A", "impl_model": "m1", "impl_thinking": "high",
                "reviewer_model": "m2", "reviewer_thinking": "medium",
                "verdict": "fix_before_merge", "rounds": 2, "summary": "s", "base": "main",
                "issues": ["tests", "bug"],
            }),
            "finish_item" => json!({
                "id": "A", "message": "feat: x", "dry_run": true,
                "impl_model": "m1", "impl_thinking": "high", "waive_review": "data only",
            }),
            "delivery_stats" => json!({ "days": 7 }),
            "delivery_retro" => json!({ "days": 30 }),
            _ => json!({}),
        }
    }

    #[test]
    fn schema_properties_match_what_the_parser_accepts() {
        for tool in definitions() {
            let name = tool["name"].as_str().unwrap_or_default();
            let full = full_arguments(name);
            assert!(parse_call(name, full.clone()).is_ok(), "{name}");
            let mut schema_keys: Vec<&String> = tool["inputSchema"]["properties"]
                .as_object()
                .map(|p| p.keys().collect())
                .unwrap_or_default();
            let mut call_keys: Vec<&String> = full
                .as_object()
                .map(|p| p.keys().collect())
                .unwrap_or_default();
            schema_keys.sort();
            call_keys.sort();
            assert_eq!(schema_keys, call_keys, "{name}");
            // The schema's `required` keys alone are enough; nothing else is.
            let required: Vec<&str> = tool["inputSchema"]["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let minimal: serde_json::Map<String, Value> = full
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, _)| required.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            assert!(parse_call(name, Value::Object(minimal)).is_ok(), "{name}");
        }
    }

    fn invalid(name: &str, arguments: Value) -> String {
        match parse_call(name, arguments) {
            Err(CallError::InvalidArguments(msg)) => msg,
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[test]
    fn optional_arguments_default_to_none() {
        assert_eq!(
            parse_call("run_gate", json!({})),
            Ok(ToolCall::RunGate(RunGateArgs { base: None }))
        );
        assert_eq!(
            parse_call("delivery_stats", json!({})),
            Ok(ToolCall::DeliveryStats(DeliveryStatsArgs { days: None }))
        );
        assert_eq!(
            parse_call("delivery_retro", json!({})),
            Ok(ToolCall::DeliveryRetro(DeliveryRetroArgs { days: None }))
        );
        assert_eq!(
            parse_call("finish_item", json!({ "id": "A", "message": "m" })),
            Ok(ToolCall::FinishItem(FinishItemArgs {
                id: "A".into(),
                message: "m".into(),
                dry_run: None,
                impl_model: None,
                impl_thinking: None,
                waive_review: None,
            }))
        );
        let record = parse_call(
            "review_record",
            json!({
                "id": "A", "impl_model": "x", "reviewer_model": "y", "verdict": "fix_before_merge",
            }),
        );
        assert_eq!(
            record,
            Ok(ToolCall::ReviewRecord(ReviewRecordArgs {
                id: "A".into(),
                impl_model: "x".into(),
                impl_thinking: None,
                reviewer_model: "y".into(),
                reviewer_thinking: None,
                verdict: ReviewVerdict::FixBeforeMerge,
                rounds: None,
                summary: None,
                base: None,
                issues: None,
            }))
        );
    }

    #[test]
    fn unknown_tool_is_distinguished_from_invalid_arguments() {
        assert_eq!(
            parse_call("not_a_tool", json!({})),
            Err(CallError::UnknownTool("not_a_tool".into()))
        );
        // The name check comes first, whatever the arguments.
        assert_eq!(
            parse_call("nope", json!("not an object")),
            Err(CallError::UnknownTool("nope".into()))
        );
    }

    #[test]
    fn missing_required_argument_names_the_field() {
        assert!(invalid("show_item", json!({})).contains("missing field `id`"));
        assert!(invalid("finish_item", json!({ "id": "A" })).contains("missing field `message`"));
        let msg = invalid(
            "review_record",
            json!({ "id": "A", "impl_model": "x", "verdict": "accept" }),
        );
        assert!(msg.contains("missing field `reviewer_model`"), "{msg}");
    }

    #[test]
    fn unknown_argument_is_rejected_even_for_tools_without_arguments() {
        assert!(invalid("run_gate", json!({ "bse": "main" })).contains("unknown field `bse`"));
        assert!(invalid("board", json!({ "verbose": true })).contains("unknown field `verbose`"));
        assert!(
            invalid(
                "finish_item",
                json!({ "id": "A", "message": "m", "dryRun": true })
            )
            .contains("unknown field `dryRun`")
        );
    }

    #[test]
    fn wrongly_typed_or_out_of_range_arguments_are_rejected() {
        assert!(invalid("show_item", json!({ "id": 7 })).contains("expected a string"));
        assert!(
            invalid(
                "finish_item",
                json!({ "id": "A", "message": "m", "dry_run": "yes" })
            )
            .contains("expected a boolean")
        );
        let record = |extra: Value| {
            let mut base = json!({
                "id": "A", "impl_model": "x", "reviewer_model": "y", "verdict": "accept",
            });
            if let (Some(map), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
                map.extend(extra.clone());
            }
            base
        };
        assert!(
            invalid("review_record", record(json!({ "verdict": "maybe" })))
                .contains("unknown variant `maybe`")
        );
        assert!(invalid("review_record", record(json!({ "rounds": -1 }))).contains("expected u32"));
        assert!(
            invalid("review_record", record(json!({ "rounds": 1.5 }))).contains("expected u32")
        );
        assert!(
            invalid("review_record", record(json!({ "issues": ["style"] })))
                .contains("unknown variant `style`")
        );
        assert!(invalid("review_record", record(json!({ "issues": "bug" }))).contains("sequence"));
    }

    #[test]
    fn explicit_null_is_rejected_for_every_optional_argument() {
        // `dry_run: null` in particular must never turn into a real run.
        let record = json!({
            "id": "A", "impl_model": "x", "reviewer_model": "y", "verdict": "accept",
        });
        let cases = [
            ("run_gate", json!({}), "base"),
            ("review_status", json!({ "id": "A" }), "base"),
            (
                "finish_item",
                json!({ "id": "A", "message": "m" }),
                "dry_run",
            ),
            (
                "finish_item",
                json!({ "id": "A", "message": "m" }),
                "impl_model",
            ),
            (
                "finish_item",
                json!({ "id": "A", "message": "m" }),
                "impl_thinking",
            ),
            (
                "finish_item",
                json!({ "id": "A", "message": "m" }),
                "waive_review",
            ),
            ("review_record", record.clone(), "base"),
            ("review_record", record.clone(), "impl_thinking"),
            ("review_record", record.clone(), "reviewer_thinking"),
            ("review_record", record.clone(), "rounds"),
            ("review_record", record.clone(), "summary"),
            ("review_record", record, "issues"),
            ("delivery_stats", json!({}), "days"),
            ("delivery_retro", json!({}), "days"),
        ];
        for (name, mut arguments, key) in cases {
            if let Some(map) = arguments.as_object_mut() {
                map.insert(key.to_string(), Value::Null);
            }
            let msg = invalid(name, arguments);
            assert!(msg.contains("null"), "{name}.{key}: {msg}");
        }
    }

    #[test]
    fn finish_item_declares_the_optional_attribution_arguments() {
        let finish = definitions()
            .into_iter()
            .find(|t| t["name"] == "finish_item")
            .unwrap_or_default();
        let schema = &finish["inputSchema"];
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["id", "message"]));
        assert_eq!(schema["properties"]["impl_model"]["type"], "string");
        assert_eq!(schema["properties"]["waive_review"]["type"], "string");
        assert_eq!(
            schema["properties"]["impl_thinking"]["pattern"],
            "^[a-z0-9][a-z0-9._-]{0,31}$"
        );
    }

    #[test]
    fn rounds_range_is_declared_in_the_schema() {
        let record = definitions()
            .into_iter()
            .find(|t| t["name"] == "review_record")
            .unwrap_or_default();
        let rounds = &record["inputSchema"]["properties"]["rounds"];
        assert_eq!(rounds["minimum"], 1);
        assert_eq!(rounds["maximum"], u32::MAX);
        let issues = &record["inputSchema"]["properties"]["issues"];
        assert_eq!(issues["type"], "array");
        assert_eq!(
            issues["items"]["enum"],
            json!(["bug", "tests", "scope", "complexity", "spec_drift"])
        );
        // The parser's own bound is the declared maximum.
        let ok = |rounds: Value| {
            parse_call(
                "review_record",
                json!({
                    "id": "A", "impl_model": "x", "reviewer_model": "y",
                    "verdict": "accept", "rounds": rounds,
                }),
            )
        };
        assert!(ok(json!(u32::MAX)).is_ok());
        assert!(ok(json!(u64::from(u32::MAX) + 1)).is_err());
    }
}
