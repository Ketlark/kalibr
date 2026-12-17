+++
id = "GATE-RUN-BY-HOST"
title = "A repository declares that the host runs the gate: agents are told not to, and their MCP has no run_gate"
priority = "p1"
rank = 0
lane = "core"
source = ["evoemu ~/.togu/gate-runs.jsonl and agent transcripts, 2026-12-15..17 (owner decision 2026-12-17)"]
+++

## Problem (measured in evoemu)
evoemu's rule since 2026-11-09 is that implementer agents never run the full gate: the host runs it once, in `kalibr finish`. Since kalibr 0.3.0 (2026-12-16) the Paseo adapter appends `WORKFLOW_TEXT` to every agent's system prompt ("Run `kalibr gate` until it passes", `crates/core/src/config/agents.rs:21`) and injects the MCP `run_gate` tool. The system prompt wins over the repository's own instructions:
- Gate runs per implementer lot: median 2 before 2026-12-16, 6 to 11 after (27 to 53 min of gate per lot; evoemu `gate-runs.jsonl`, trees `bank-item-move-38` 7, `havenbag-rooms-themes` 9, `mon-subcast-a` 11).
- Over MCP the gate cannot pass: Paseo's MCP client cancels every request at 60 s (`DEFAULT_REQUEST_TIMEOUT_MSEC = 60000`, `@modelcontextprotocol/sdk` in Paseo.app). In two lots, every `run_gate` call that got past formatting ended in `MCP error -32001: Request timed out`; agents fell back to `bash` with 1700 s timeouts.

## Scope
- `.delivery.toml` `[gate] run_by = "agent" | "host"`, default `"agent"` (today's behaviour, unchanged).
- With `"host"`:
  - the workflow text the binary serves (`config --json` `data.workflow`, MCP `initialize` `instructions`, `init --agents`) replaces the `kalibr gate` line with one telling the agent not to run the gate, to run the checks its repository's instructions name, and that the host runs the gate in `kalibr finish`;
  - MCP `tools/list` omits `run_gate`; a `tools/call run_gate` is refused with an error naming `[gate] run_by`;
  - `kalibr gate` (CLI) and `finish` are unchanged: the host still runs both.
- `config --json` exposes the value (compatible key addition: `docs/architecture.md` and `crates/cli/tests/contracts.rs` in the same commit).

## Non-goals
- No async or progress-based `run_gate`: with `run_by = "host"` agents no longer call it.
- No adapter logic: the Paseo adapter keeps forwarding the text and the MCP server the binary serves (invariant 3).

## Acceptance criteria
- Core tests: the workflow text for each `run_by` value (exact line present / absent), parsing of the key (default, both values, an unknown value refused with the key named).
- CLI tests: `tools/list` with and without `run_gate`; `tools/call run_gate` refused under `"host"`; `config --json` carries the value.
- The repository gate passes (`cargo fmt`, `clippy -D warnings`, `cargo test --workspace -- --include-ignored`).
