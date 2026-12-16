+++
id = "CORE-FINISH-GATE-ITEM-ENV"
title = "Tell the gate which work item finish is delivering"
priority = "p1"
rank = 20
lane = "core"
source = ["evoemu docs/work-items/HARNESS-KALIBR-TRIAL.md (Parcours, step 3)", "Advisor review of the kalibr direction, 2026-12-16 (Gemini 4 Neon)"]
+++

`finish` runs the gate without saying which item it delivers. A repository whose gate depends on the lot must be told by hand: the first host repository sets `TOGU_GATE_FLOWS=<brick>` in front of every `kalibr finish` so its gate runs the flow scenarios of the touched bricks. Forgetting it passes green without running them. If the gate knows the item, the repository reads what it needs from the item file itself (an extra frontmatter key kalibr already tolerates), and kalibr stays ignorant of what the gate does.

## Scope
- When `finish` runs the gate, the gate process gets two environment variables:
  - `KALIBR_WORK_ITEM`: the item ID;
  - `KALIBR_WORK_ITEM_PATH`: the item file path relative to the repository top-level, `/`-separated (the path `finish` already resolves for the commit).
- `kalibr gate` run alone (CLI and MCP `run_gate`) sets neither: no item is being delivered.
- The rest of the gate environment is unchanged (the existing Git environment scrub still applies).

## Non-goals
- No gate parameters, steps or templates in `.delivery.toml` (the gate stays the repository's).
- No other item metadata exported (lane, priority...): the gate reads the file.

## Acceptance criteria
- A real-boundary test: a gate command that writes both variables to a file outside the worktree; after `finish`, the file holds the ID and the relative path. A second test: `kalibr gate` alone leaves both unset.
- `docs/architecture.md` (Gate execution, Atomic finish) and `docs/concepts.md` document the two variables.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
