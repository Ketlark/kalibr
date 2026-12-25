+++
id = "BACKLOG-COMMIT-QUEUED"
title = "Commit work items without moving the base under a running finish"
priority = "p1"
rank = 20
lane = "core"
depends_on = []
source = ["Togu finishes, 2026-12-19 to 2026-12-25: 4 refusals `ref_moved` after a full gate, all 4 caused by a work item committed by hand; 11 refusals of an item not committed yet"]
+++

A work item must be committed before its lot can be finished, and kalibr offers no way to do it: `new` writes a file, the rest is `git commit` by hand on the base branch. When several lots run in parallel, that commit lands while another finish is in its gate, the base is no longer where `pre_flight` pinned it, and the whole gate is lost. The finish lock of `behind_base = "catch_up"` already serializes the finishes; the backlog is the one writer that does not take it.

## Scope
- One command commits the named work items, new, amended or removed, from the worktree that holds the base: exactly those files, whatever else is modified or staged there. Suggested form: `kalibr commit-items <ID>... -m "<message>"`.
- With `behind_base = "catch_up"` it waits for the finish lock, like a finish. With `"refuse"` there is no lock and no wait.
- Before it waits: every present file parses, its ID matches its name, the message passes `[commit].message_check`, and it carries no delivery trailer.
- Hooks run or not exactly as they do for a delivery commit.
- The refusal of an uncommitted item in `finish` names this command.

## Non-goals
- No push, no status, no edit of an item's content. Deleting an item this way withdraws it, it never marks it delivered.
- No MCP tool in this lot (roadmap, "Backlog writes over MCP").

## Acceptance criteria
- Real-Git fixture: the command started while a finish holds the lock commits only after it, and that finish delivers.
- Unrelated staged and modified files are left exactly as they were and are not in the commit.
- Invalid item, refused message, delivery trailer, base not checked out here: refused before any wait, nothing written.
- `docs/architecture.md`, `docs/cli.md` and `contracts.rs` cover the new report. The full verification gate passes.
