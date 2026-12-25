+++
id = "FINISH-REFUSE-BEFORE-QUEUE"
title = "A finish that cannot pass is refused before it waits for its turn"
priority = "p2"
rank = 30
lane = "core"
depends_on = ["FINISH-DISJOINT-BASE-DIRT"]
source = ["Togu finishes, 2026-12-19 to 2026-12-25: 71 refusals in `pre_flight`, 37 of them on the delivery message", "crates/core/src/finish/mod.rs: `queue::acquire` runs before `pre_flight`"]
+++

With `behind_base = "catch_up"`, `finish` takes the lock and only then runs `pre_flight`. Behind another lot's gate, a message commitlint rejects or an item that is not committed is reported after minutes of waiting, although it was visible at once. `--dry-run` shows it, but nobody should have to run the command twice.

## Scope
- When the lock is held by another finish, run the checks that do not depend on the base's position before waiting: message, attribution, waiver, item, review receipt, state of the lot's own worktree. A refusal returns immediately.
- Once the lock is acquired, `pre_flight` runs in full, as today: only that run counts.
- The checks that another finish can change (position and state of the base) are left to that second run.

## Non-goals
- No change when the lock is free, nor with `behind_base = "refuse"`.

## Acceptance criteria
- Fixture with the lock held: a rejected message and an uncommitted item are refused without waiting; a valid lot waits, then delivers.
- A lot invalidated while it waits is refused by the full `pre_flight`, before the gate.
- The full verification gate passes.
