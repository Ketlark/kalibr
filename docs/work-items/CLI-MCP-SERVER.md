+++
id = "CLI-MCP-SERVER"
title = "Synchronous JSON-RPC stdio MCP server (`kalibr mcp`)"
priority = "p1"
rank = 50
lane = "cli"
depends_on = ["CORE-WORK-ITEMS-PARSER", "CORE-GATE-RUNNER", "CORE-METRICS-LEDGER"]
source = ["docs/architecture.md §1"]
+++

Implement a synchronous, zero-tokio JSON-RPC 2.0 `stdio` MCP server in `crates/cli` under `kalibr mcp`.

## Module layout & non-goals
- Split `crates/cli/src/mcp/` cleanly between pure JSON-RPC 2.0 framing/dispatch, tool schema/mapping, and the synchronous stdio loop, delegating all business logic directly to `kalibr-core`.
- **Non-goals (v0.1):**
  - No async runtime (`tokio`), HTTP/SSE transport, or WebSockets — strictly synchronous newline-delimited JSON-RPC over `stdin`/`stdout`.
  - No MCP resources, prompt templates, sampling, or streaming progress notifications — implement only `initialize`, `notifications/initialized`, `tools/list`, and `tools/call` (plus `ping` if trivial) for the 5 documented tools.
  - Never duplicate Git, gate, or work-item validation in the MCP layer; map `kalibr_core::Error` directly to MCP error/tool responses.

## Acceptance criteria
- Implements MCP `initialize`, `tools/list`, and `tools/call` over newline-delimited JSON on `stdin`/`stdout` (diagnostics only on `stderr`).
- Exposes compact, schema-documented tools backed directly by `kalibr-core`: `list_ready_items`, `show_item`, `run_gate`, `finish_item`, `delivery_stats`.
- Works out of the box with Claude Code, Codex, Antigravity, Zed, and Paseo MCP configuration.
- Covered by end-to-end stdio integration tests spawning the `kalibr mcp` binary.
