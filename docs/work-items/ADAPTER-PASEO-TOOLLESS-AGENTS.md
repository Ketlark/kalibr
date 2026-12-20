+++
id = "ADAPTER-PASEO-TOOLLESS-AGENTS"
title = "Inject nothing into an agent the host gives no tools"
priority = "p1"
rank = 10
lane = "adapter"
depends_on = []
source = ["Togu harness review (2026-12-20, Claude Opus x GPT-6.3 Astra x Gemini 4 Neon): implementers launched with Paseo tools off still received the kalibr MCP server and workflow text"]
+++

A Paseo provider can turn its Paseo tool catalog off (`agents.providers.<id>.paseoTools.enabled: false`); the host then opens its agents with `capabilities.tools = false`. Togu launches its implementers that way: they code a lot and never deliver. The adapter still adds the `kalibr-paseo-plugin` MCP server and the delivery-workflow text to them, so they call `kalibr gate` and `kalibr review record`, which the host owns (Togu sessions 2026-12-16..19: 29 kalibr calls by implementers, 14 of them gate runs, all failing).

kalibr's MCP server and workflow text are host tooling. Whether an agent gets host tooling is the host's decision, and `capabilities.tools` is how Paseo states it.

## Scope
- `withKalibr` returns `undefined` without probing when `request.capabilities.tools` is false, whatever `mcpServers` and `appendSystemPrompt` allow.
- README and OVERVIEW state the rule.

## Non-goals
- No new setting, environment variable or kalibr-core change. `KALIBR_PASEO_NO_MCP` keeps its meaning.

## Acceptance criteria
- A test opens an agent with `tools: false`, `mcpServers: true`, `appendSystemPrompt: true` and gets `undefined` without a probe call; it fails on the current code.
- `npm run typecheck` and `npm test` pass in `adapters/paseo`.
