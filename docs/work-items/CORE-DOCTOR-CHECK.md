+++
id = "CORE-DOCTOR-CHECK"
title = "Deterministic repository and delivery contract linter (`kalibr check`)"
priority = "p1"
rank = 45
lane = "core"
depends_on = ["CORE-WORK-ITEMS-PARSER", "CORE-GATE-RUNNER"]
source = ["docs/architecture.md §2-§3"]
+++

Add a fast (< 200 ms), read-only repository health and delivery linter in `kalibr-core` and wire `kalibr check [--json]`.

## Checks to perform deterministically
1. **Contract & gate sanity**: `.delivery.toml` parses cleanly, `work_items_dir` exists inside the worktree root, `base_branch` resolves to an existing Git ref, and `[gate]` is configured with a valid base placeholder.
2. **Backlog graph lints**:
   - Dangling `depends_on`: a work item depends on an ID that is neither an open file nor present in delivered Git trailers (catches typos immediately).
   - Dependency cycles: surfaces every cycle from `Board.cycles` as an error finding.
   - Reopened / stale open item: an open file in `work_items_dir` whose ID already appears in delivered Git trailers (warn, with guidance to delete if forgotten or note intentional reopen).
   - Empty body / missing acceptance section in open work items (warn).
3. **Git hygiene**:
   - Orphan local branches whose tip commit carries a `<trailer>: <ID>` already reachable from `base_branch` (warn + exact `git branch -d <name>` hint).
   - Linked worktrees checked out on an already-delivered branch (warn).

## Acceptance criteria
- Returns a structured `CheckReport { ok, errors, warnings, findings: Vec<CheckFinding> }` where each finding has `code`, `severity` (`error` | `warn`), `subject`, `message`, and optional `fix_hint`.
- Exits `0` when `errors == 0` (even with warnings), non-zero when `errors > 0`, while emitting `Envelope::ok(&report)` in `--json` mode.
- Tested against temporary Git repos covering dangling dependencies, cycles, stale delivered files, orphan merged branches, and clean repos.
