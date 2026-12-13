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

## Acceptance criteria
- Implements MCP `initialize`, `tools/list`, and `tools/call` over newline-delimited JSON on `stdin`/`stdout` (diagnostics only on `stderr`).
- Exposes compact, schema-documented tools backed directly by `kalibr-core`: `list_ready_items`, `show_item`, `run_gate`, `finish_item`, `delivery_stats`.
- Works out of the box with Claude Code, Codex, Antigravity, Zed, and Paseo MCP configuration.
- Covered by end-to-end stdio integration tests spawning the `kalibr mcp` binary.
