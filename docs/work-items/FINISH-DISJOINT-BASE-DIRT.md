+++
id = "FINISH-DISJOINT-BASE-DIRT"
title = "Unrelated changes in the base worktree no longer refuse a finish"
priority = "p1"
rank = 10
lane = "core"
depends_on = []
source = ["Togu finishes, 2026-12-19 to 2026-12-25: 12 refusals `integrate_target_dirty`, 7 of them after a full gate"]
+++

In `merge` mode, `finish` requires the worktree that holds the base to be entirely clean. Whatever is written there by someone else (a new work item, a stray screenshot, a tool being edited) refuses every lot of the repository. The check in `pre_flight` cannot help when the file appears while the gate runs: the delivery commit is made, `integrate` refuses, and the gate has to run again.

Git already draws the right line. `git merge --ff-only --no-overwrite-ignore` keeps modified, staged and untracked files the commit does not touch, and refuses without a change when it would overwrite one (checked on 2026-12-25 with a modified, a staged and an untracked path, on both sides of the line).

## Scope
- `pre_flight` and `integrate` refuse `integrate_target_dirty` only when a dirty path of the base worktree meets a path the delivery changes (the deleted item file included, a directory in the way of a file included). The message names only those paths.
- `integrate` leaves the final word to `git merge --ff-only`, with the user settings that change what a merge does switched off, as `catch_up` already does.
- An operation in progress or an unmerged index in the base worktree is still refused before the gate.
- The changes left in place are still there, byte for byte, after a successful finish.

## Non-goals
- No stash, no commit and no cleanup of somebody else's files.
- No new configuration key: this narrows a refusal, it does not add a mode.

## Acceptance criteria
- Real-Git fixtures: disjoint modified, staged and untracked paths are kept and the lot is delivered; the same three kinds on a path of the lot are refused in `pre_flight`, before the gate.
- A disjoint file that appears while the gate runs does not refuse `integrate`; one on a path of the lot does, and nothing of it is lost.
- `docs/architecture.md` states the new rule. The full verification gate passes.
