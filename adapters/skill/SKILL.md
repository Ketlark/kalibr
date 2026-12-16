---
name: kalibr-delivery
description: "Use in any repository that has a .delivery.toml: it is delivered with kalibr (ready work items, deterministic gate, review state, single-commit finish). The binary serves the workflow text."
---

# kalibr delivery workflow

A repository with a `.delivery.toml` at its root is delivered with `kalibr`. The workflow is not written here: the binary serves the one normative text, so it cannot drift from the version you run.

- Read it: `kalibr config --json` and take `data.workflow`. Over MCP (`kalibr mcp`) the same text is the `instructions` of the `initialize` result. `kalibr init --agents` writes it into `AGENTS.md`.
- Follow it as written, and use `--json` (or the MCP tools) for every command.
- How to read each JSON payload: [`docs/agents.md`](../../docs/agents.md).
