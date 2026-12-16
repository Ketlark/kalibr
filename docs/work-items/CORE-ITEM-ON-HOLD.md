+++
id = "CORE-ITEM-ON-HOLD"
title = "Separate hold from priority: `on_hold = \"<reason>\"` replaces `priority = \"waiting\"`"
priority = "p1"
rank = 10
lane = "core"
depends_on = []
source = ["evoemu migration to kalibr, 2026-12-16: 91 Togu items in `waiting`, 48 of them with their real priority overwritten at the cut"]
+++

`priority = "waiting"` mixes two fields. Priority says what comes first; "waiting" says the item cannot start until something outside the backlog happens (an owner decision, a production condition). Jira, Linear and Google Issue Tracker keep those apart: priority on one axis (`P0`–`P4`, Highest–Lowest, Urgent–Low), status (on hold, blocked) on another.

Measured in Togu on 2026-12-16: moving its 48 frozen or needs-input items to `waiting` overwrote their priority (1 `p0`, 10 `p1`, 33 `p2`, 4 `later` before). When the hold lifts, nothing says whether the item was urgent; the priority has to be dug out of Git history.

## Decisions
- **New optional key `on_hold`**: a string, the reason. Absent means not held. The value must be one non-empty line without control characters, or parsing refuses the item, with the same rule as the `--waive-review` reason.
- **`waiting` leaves `Priority`.** An item with `priority = "waiting"` is refused when parsed. The hint says to set the real priority and `on_hold = "<reason>"`. `kalibr check` reports each such item. `later` stays; the `p0`–`p4` scale is a separate question.
- **Ready.** A held item is never offered by `kalibr ready` or `list_ready_items`, whatever its priority. Like a deferred item today, it stays open for its dependents (they stay blocked), and `show` and `finish` can still target it by ID.
- **Board.** The human `kalibr board` lists held items in their own `ON HOLD` section, with the reason, apart from `DEFERRED` (`later`). A held item with unmet dependencies stays in `BLOCKED`, as a deferred one does.
- **JSON.** `meta.on_hold` is a string or `null` on every `WorkItem` (`show`, `ready`, `board`, `new`). The `priority` enum loses `waiting`. `state` keeps its values; a held item with its dependencies met reports `ready`, as deferred items do. This breaks the item contract: the CHANGELOG entry says so.
- **`kalibr new --on-hold "<reason>"`** writes the key. `--priority waiting` disappears.

## Non-goals
- No status workflow (todo, in progress, review): kalibr keeps computing state from files, dependencies and trailers. `on_hold` is the one human fact it cannot compute.
- No date or owner on the hold. The reason is free text.

## Acceptance criteria
- Each red-first. `ready` excludes a held `p0`. `board` puts a held item under `ON HOLD`, or under `BLOCKED` when its dependencies are unmet, and its dependents stay blocked. `priority = "waiting"` is refused with the hint, by parsing and by `check`. A blank, multi-line or control-character reason is refused. `new --on-hold` round-trips through `show --json`.
- `docs/concepts.md`, `docs/architecture.md` (contract, `new` usage), `docs/cli.md`, `contracts.rs` and the CHANGELOG (`Changed`, marked breaking) are updated.
- The full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
