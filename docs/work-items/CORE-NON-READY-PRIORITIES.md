+++
id = "CORE-NON-READY-PRIORITIES"
title = "Exclude waiting and later priorities from kalibr ready"
priority = "p1"
rank = 20
lane = "core"
source = ["ROADMAP.md (Exploring: Non-ready priorities)"]
+++

Items marked `priority = "waiting"` or `priority = "later"` are deferred by intent and must not be offered as actionable next work by `kalibr ready` or MCP `list_ready_items`.

## Scope
- **Core (`crates/core/src/work_item/`):**
  - Add an explicit predicate on `Priority` (e.g. `Priority::is_actionable(self) -> bool`, returning `true` for `P0 | P1 | P2` and `false` for `Later | Waiting`).
  - `Board::ready(&self)` returns only open items where `state == WorkItemState::Ready && meta.priority.is_actionable()`, preserving `(priority, rank, id)` ordering.
  - Keep `WorkItemState` (`"ready" | "blocked" | "delivered"`) and `board --json` `schema_version = 1` contract unchanged (`board.items` still contains every open item with its dependency-resolved `state`).
- **CLI human rendering (`crates/cli/src/work_items_cmd.rs`):**
  - `kalibr ready` (human and `--json`) and MCP `list_ready_items` exclude `waiting` and `later` items; if only `waiting`/`later` or blocked items remain, `kalibr ready` prints `no ready work items` (human) and `{"items": []}` (`--json`).
  - In `kalibr board` human output, separate actionable ready items (`READY`) from deferred/waiting items whose dependencies are met (e.g. a `DEFERRED` or `LATER / WAITING` section), while keeping `BLOCKED`, `DELIVERED`, and `CYCLES` clear.
- **Docs & contracts:** update `docs/concepts.md`, `docs/cli.md`, `docs/architecture.md`, and `crates/cli/tests/contracts.rs` to document that `ready` returns actionable priorities (`p0`, `p1`, `p2`) only.

## Non-goals
- Do not add a new `WorkItemState` variant or break existing `board --json` consumers.
- Do not change dependency resolution: an open `waiting`/`later` item still counts as open if another item depends on it, and cycles involving `waiting`/`later` items are still detected and reported.
- Do not prevent `kalibr finish` or `kalibr show` from operating on a `waiting`/`later` item when explicitly targeted by ID.

## Acceptance criteria
- Pure unit tests on `Board` / `resolve_board` verify:
  - `p0`, `p1`, `p2` items with met dependencies appear in `board.ready()`;
  - `later` and `waiting` items with met dependencies do NOT appear in `board.ready()`, while staying in `board.items` with `unmet_dependencies: []`;
  - `later` / `waiting` items with unmet dependencies still report `state == Blocked` and participate in cycle detection;
  - an actionable item depending on an open `waiting` / `later` item stays `Blocked`.
- CLI and MCP tests cover `kalibr ready` (human + `--json`), `kalibr board` (human + `--json`), and `list_ready_items` when `later`/`waiting` items are present.
- `docs/concepts.md`, `docs/cli.md`, `docs/architecture.md`, and `crates/cli/tests/contracts.rs` are updated.
- Full verification gate passes, including `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings`.
