+++
id = "ADAPTER-WORKFLOW-NORMATIVE"
title = "One normative workflow text served by the binary; README positions kalibr next to a tracker"
priority = "p1"
rank = 13
lane = "adapter"
depends_on = ["CORE-PRIORITY-ORDER", "CORE-REVIEW-FAMILIES-DECLARED"]
source = ["0.3.0 reframe (owner + orchestrator, Astra advisory review, 2026-12-16)", "ROADMAP Exploring: Workflow text from the binary"]
+++

The agent workflow exists in five copies that disagree: `README.md`, `docs/agents.md`, `adapters/skill/SKILL.md`, `adapters/paseo/server/agent-open.ts`, and the `AGENTS.md` section written by `kalibr init --agents`. Paseo always asks for a review (`agent-open.ts:32-36`), the skill conditions it on paths (`SKILL.md:16`), while since 0.2.3 a recorded receipt engages the review even outside `required_on`.

## Scope
- **One text, in the binary.** A single normative workflow text, short, rule-based rather than a tutorial, whose review step is "ask `kalibr review status`; only `not_required` and `approved` let `finish` proceed". Served through MCP `instructions`, `config --json`, and used by `init --agents`.
- **Adapters carry no copy.** The Paseo plugin injects the text it reads from the binary. The skill points to the binary (`kalibr config --json` or MCP) and keeps only what a skill needs to be found. `docs/agents.md` and the README link to or quote the generated text; they don't restate rules.
- **Positioning.** README "Why": kalibr answers "which items are eligible now, and what evidence comes with their delivery?" (replacing "what should be built next"). README and ROADMAP "Out of scope": kalibr is not a tracker: no status workflow, assignment, estimates, due dates, sprints, comments or planning views; priority only orders ready work; `board` stays as the dependency and cycle projection. Fix ROADMAP lines that still say `waiting`/`later`, and remove the Exploring item "Workflow text from the binary".
- **CHANGELOG** `[Unreleased]`: a `Changed` entry (not breaking unless a JSON shape changes; then it rides on `schema_version` 2).

## Non-goals
- No new adapter, no Paseo UI change beyond the injected text.

## Acceptance criteria
- A test proves the MCP `instructions`, `config --json` and `init --agents` output carry the same text.
- `rg` finds no restated review rule in `adapters/` or `docs/agents.md`.
- The Paseo plugin tests pass with the injected text read from the binary (`npm test` in `adapters/paseo`). Today `agent-open.test.ts:111` fails on `main`: it reads `crates/core/src/config.rs`, deleted by `bf6f647`; the copy it guards goes away with this item.
- The full verification gate passes.
