+++
id = "ADAPTER-PASEO-PLUGIN"
title = "Thin Paseo UI plugin backed by `kalibr --json`"
priority = "p1"
rank = 60
lane = "adapter"
depends_on = ["CORE-WORK-ITEMS-PARSER", "CORE-ATOMIC-FINISH", "CORE-METRICS-LEDGER"]
source = ["adapters/paseo/README.md"]
+++

Build the thin Paseo plugin under `adapters/paseo/` so `kalibr` integrates natively into Paseo's UI without duplicating any core logic.

## Non-goals
- Never parse `.delivery.toml`, work-item Markdown/TOML, Git history, or `.kalibr/deliveries.jsonl` in TypeScript — all domain state and actions come exclusively from `kalibr ... --json`.
- No local cache database or background polling daemon beyond Paseo's native plugin lifecycle/RPCs.

## Acceptance criteria
- Backend (`index.server.ts`) exposes typed RPCs that shell out exclusively to `kalibr ... --json` via `execCommand`, and archives workspace agents on `finish` when requested.
- Client (`index.client.tsx`) registers:
  - Work Items board panel (`addWorkspacePanel` / `addScreen`);
  - Work Item selector on `New workspace` (`addNewWorkspaceItem`);
  - `@` work-item composer attachment (`addAttachmentSource`);
  - `Finish` workspace header button (`addHeaderButton`);
  - Delivery Stats screen (`addScreen`).
- Installable directly via `paseo plugin add /path/to/kalibr/adapters/paseo` (or `github:<owner>/<repo>:adapters/paseo`).
- Typechecks cleanly and passes smoke verification against a local Paseo daemon.
