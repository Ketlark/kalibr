+++
id = "CLI-MCP-SERVER"
title = "Synchronous JSON-RPC stdio MCP server (`kalibr mcp`)"
priority = "p1"
rank = 35
lane = "cli"
depends_on = ["CORE-FINISH-SINGLE-COMMIT"]
source = ["docs/architecture.md §1", "V1 plan (Neon + Astra advisory, 2026-12-14)"]
+++

Implement a synchronous, zero-tokio JSON-RPC 2.0 `stdio` MCP server in `crates/cli` under `kalibr mcp`, so any MCP-capable agent can read the backlog, run the gate, complete the review loop and deliver without shelling out.

## Module layout & non-goals
- Split `crates/cli/src/mcp/` between pure JSON-RPC 2.0 framing/dispatch, tool schema/mapping, and the synchronous stdio loop. All business logic stays in `kalibr-core`.
- **Non-goals (v0.1):**
  - No async runtime, HTTP/SSE transport or WebSockets: newline-delimited JSON-RPC over `stdin`/`stdout` only.
  - No MCP resources, prompt templates, sampling or progress notifications: only `initialize`, `notifications/initialized`, `tools/list`, `tools/call` (plus `ping`).
  - No `delivery_stats` tool until `CORE-METRICS-LEDGER` exists.
  - No workflow "next step" hints duplicated in every response: the tool descriptions state when to use each tool, and failures carry the existing recovery hints.
  - Never duplicate Git, gate or work-item validation in the MCP layer; map `kalibr_core::Error` to MCP error / tool responses.
  - The update notice of `CLI-SELF-UPDATE` never runs under `kalibr mcp`.

## Tools (each returns the same payload as the matching `--json` command's `data`)
`list_ready_items`, `board`, `show_item`, `check`, `run_gate`, `review_status`, `review_record`, `finish_item` (with `dry_run`).

## Acceptance criteria
- Implements `initialize`, `tools/list` and `tools/call` over newline-delimited JSON on `stdin`/`stdout`; diagnostics only on `stderr`; gate output never leaks onto `stdout`.
- Every tool has a JSON Schema for its input and a description saying when an agent should call it.
- Malformed JSON, unknown methods, unknown tools and invalid arguments return the proper JSON-RPC / MCP errors without ending the session.
- End-to-end stdio tests spawn `kalibr mcp` and drive a full loop: ready → gate → review record → finish (dry run and real) in a temporary repository.
- README and `docs/architecture.md` document the configuration snippet for Claude Code, Codex and Paseo; `mcp` is no longer a stub.
