+++
id = "GATE-FOR-ITEM"
title = "`kalibr gate <ID>` runs the gate as `finish` will for that item"
priority = "p2"
rank = 50
lane = "core"
depends_on = []
source = ["Togu, December 2026: three copies of a script call the gate command directly because `kalibr gate` sets neither `KALIBR_WORK_ITEM` nor `KALIBR_WORK_ITEM_PATH`, so the flow scenarios the item names were skipped"]
+++

A repository can make its gate depend on the item (`KALIBR_WORK_ITEM`, `KALIBR_WORK_ITEM_PATH`), but only `finish` sets them. A gate run beforehand, to know whether a lot is worth a review, checks less than the one that decides, and passes where `finish` fails.

## Scope
- `kalibr gate [<ID>]`: with an ID, the item is resolved like `show` and the gate gets the same two variables as in `finish`. Without one, nothing changes.
- The MCP gate tool takes the same optional ID, and stays withdrawn with `[gate] run_by = "host"`.

## Non-goals
- No receipt: `finish` still runs its own gate (roadmap, "Gate receipt").

## Acceptance criteria
- With an ID the command sees both variables, even when the calling shell holds other values; without an ID it sees neither.
- An unknown or delivered ID is refused before the command starts.
- CLI and MCP behave the same. `docs/cli.md` and `docs/architecture.md` are updated. The full verification gate passes.
