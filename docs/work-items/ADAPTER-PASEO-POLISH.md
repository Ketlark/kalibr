+++
id = "ADAPTER-PASEO-POLISH"
title = "Polish the Paseo plugin after its first live smoke test"
priority = "p2"
rank = 88
lane = "adapter"
depends_on = []
source = ["adapters/paseo/README.md §Smoke result", "ADAPTER-PASEO-PLUGIN review (GPT-6.3 Astra, 2 rounds)"]
+++

Findings left by the review and the first live run of the plugin.

## Scope
- After a delivery the panel still lists and selects the delivered item: reload the context once a real run settles.
- The Command Center item and slash command are listed in every workspace; the panel was first opened on the wrong repository. Hide them (or add a header button) only where `kalibr config --json` succeeds, if the SDK allows it cheaply.
- A `kalibr finish` child that ignores SIGTERM outlives its 30 minute timeout and keeps the workspace's job "running": kill it with SIGKILL and settle the job.
- A reopened panel drops a stored report-less failure and a completed preview: show the last result whatever its kind.
- Exercise what the smoke test did not: a gate longer than the RPC deadline, a double click on Deliver, the compact layout, a Codex and a Gemini agent, `KALIBR_BIN` and `KALIBR_PASEO_NO_MCP`.

## Non-goals
- No board panel or stats screen; no kalibr logic in TypeScript.

## Acceptance criteria
- Each scope item is done with a test where it is pure logic, or recorded as verified by hand in the README, or declined with a one-line rationale in the delivery commit.
- `npm run typecheck` and `npm test` pass in `adapters/paseo`.
