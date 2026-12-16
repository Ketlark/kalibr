+++
id = "CORE-PRIORITY-ORDER"
title = "Priority only orders ready work: p0-p3, `later` removed, JSON schema 2"
priority = "p1"
rank = 10
lane = "core"
depends_on = []
source = ["0.3.0 reframe (owner + orchestrator, Astra advisory review, 2026-12-16): kalibr is a delivery layer next to a tracker, not a tracker"]
+++

`later` mixes two meanings: low importance and "never offered by `ready`". Since 0.2.3, `on_hold` is the eligibility mechanism; priority should only order work.

## Scope
- **Scale.** `priority` is `p0`, `p1`, `p2` or `p3`, ordering only. `ready` / `list_ready_items` offer every open item whose dependencies are delivered and that has no `on_hold`, ordered by priority, then `rank`, then ID. `board` drops its deferred section; held items stay under their own section.
- **Removed value.** `priority = "later"` is refused like `waiting` is today: a backlog error with a hint ("`later` was removed in 0.3.0: use `p3`, and `on_hold = \"<reason>\"` if the item must not be offered"). `kalibr new --priority` accepts `p0`-`p3` only.
- **History stays readable.** `show <ID>` of a delivered item reads the fiche from `<commit>^`. A historical fiche with `priority = "later"` or `"waiting"` is still shown: priority `p3`, and when it has no `on_hold`, `on_hold = "historical priority <value>"`. Only open items are refused.
- **JSON contract.** The priority enum changes incompatibly: bump `schema_version` to 2 for every `--json` envelope and MCP payload, once, in this item. Other 0.3.0 items reuse version 2. Update `crates/cli/tests/contracts.rs`, `docs/architecture.md` (wire contract) and `docs/concepts.md`.
- **Own backlog.** Migrate kalibr's own `CORE-RETRO-HEALTH-SIGNALS` from `later` to `p3`.
- **CHANGELOG** `[Unreleased]`: one entry starting with `**BREAKING**`, worded as the design: "Priority only orders ready work (`p0`-`p3`); `later` is removed; keep an item out of `ready` with `on_hold`. JSON `schema_version` 2."

## Non-goals
- No `p4`, no configurable scale, no alias for `later`.
- No change to `on_hold` semantics.

## Acceptance criteria
- A test shows a `p3` item without hold and with delivered dependencies offered by `ready`, after every `p2`.
- A test shows an open `later` item refused with the hint, and a delivered item whose historical fiche says `later` (and one with `waiting`) still returned by `show`.
- Contract tests assert `schema_version == 2` everywhere.
- The full verification gate passes.
