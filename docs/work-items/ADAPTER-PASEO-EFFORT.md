+++
id = "ADAPTER-PASEO-EFFORT"
title = "Join deliveries to Paseo agent effort and cost, locally"
priority = "p2"
on_hold = "waiting for the Paseo plugin SDK to expose per-agent usage"
rank = 92
lane = "adapter"
depends_on = ["CORE-METRICS-LEDGER"]
source = ["v0.2 eval-data design check (2026-12-14, Claude Opus x Gemini 4 Neon)"]
+++

Waiting on the Paseo plugin SDK. In `@getpaseo/plugin` 0.21.2, `PluginAgentSnapshot` exposes provider, model, status and timestamps, but no per-agent token usage, no cost, and no access to the timeline or transcript. The daemon has these (`lastUsage` in its MCP), the plugin does not.

Effort, cost and transcripts stay host-side; nothing goes into Git (invariant 2). The join key is the delivery commit that `kalibr finish --json` already returns.

## Scope (once the SDK exposes per-agent usage)
- When a finish succeeds from the panel, store locally in the plugin's data directory: `commit` and `work_item`, mapped to the workspace's agents (id, role, provider/model, active time, cost or usage). Also record failed and abandoned runs, which kalibr never sees.
- A panel view that joins `kalibr stats --json` (per commit or work item) with that local data, and opens the agent transcript in Paseo.

## Non-goals
- No trailer, no `finish` flag, and no kalibr-core change. No transcript copy outside Paseo.
- No raw token totals compared across providers. Show cost and active time.

## Acceptance criteria
- The join and the local store are pure logic tested in `adapters/paseo` (`npm test`), and the panel is verified by hand and recorded in the README.
- `npm run typecheck` and `npm test` pass.
