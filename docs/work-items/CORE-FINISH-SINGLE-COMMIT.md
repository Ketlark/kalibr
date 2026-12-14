+++
id = "CORE-FINISH-SINGLE-COMMIT"
title = "One delivery commit: finish commits the uncommitted implementation itself"
priority = "p0"
rank = 10
lane = "core"
depends_on = []
source = ["docs/architecture.md §Atomic finish", "CORE-FINISH-SIMPLIFY review follow-ups", "V1 plan (Neon + Astra advisory, 2026-12-14)"]
+++

Today `finish` requires a clean tree, so a delivery takes two commits (implementation, then item removal + trailer) and the implementer has to know when to commit. Make `finish` accept an **uncommitted working tree** and produce **one** commit holding the implementation, the work-item removal and the trailer. The implementer's only rule becomes "implement, do not commit"; a host (human, orchestrator, Paseo button) runs `finish`. Supersedes `CORE-FINISH-FOLLOWUPS`.

## Design (state machine unchanged: `pre_flight → gate → review_check → commit → integrate`)
The **candidate tree** is the review snapshot of the working tree (real index copied to a private index, `git add -A`, `write-tree`; already implemented in `review/snapshot.rs`). The delivery commit must be exactly *candidate tree minus the work-item file*.

1. **`pre_flight`** (all refusals before the gate runs):
   - unchanged: message, trailer injection, gate configured, HEAD on a local branch, base is a local branch, no operation in progress, item open, base is an ancestor of HEAD, pr-mode remote;
   - **new refusals**: unmerged index entries; hidden index state (`assume-unchanged` / `skip-worktree` entries, which also covers sparse checkout); a work-item file that is untracked or differs from `HEAD`; any path whose staged content differs from its working-tree content (`git add -A` would silently drop the staged version); an uncommitted tree **on the base branch** (hint: `git switch -c <branch>`, which carries the changes). A clean tree stays accepted everywhere, including on the base branch.
   - record the candidate tree OID.
2. **`gate`**: runs on the working tree. Afterwards HEAD (ref and oid) must be unchanged, no operation marker may have appeared, and the candidate tree OID must be identical (`gate_side_effects` otherwise; `gate_failed` keeps precedence with the changes appended).
3. **`review_check`**: unchanged policy. The review must have judged the same candidate tree OID (re-expose the snapshot tree on the review report, not serialized); otherwise `review_unavailable`.
4. **`commit`** (hooks disabled as today): `git add -A`, `git rm -q -- <item>`, `git commit`. Verify on the new commit: its parent is the old HEAD, the trailer is exactly `<ID>`, and `<commit>^{tree}` equals the expected tree OID computed **inside the snapshot** (candidate minus the item; the snapshot's objects live in a private object directory, so only OIDs are compared). If `git commit` fails: `git reset -q` + restore the item file; every content change stays in the working tree (the index is reset to HEAD; document it).
5. **`integrate`**: unchanged.

- **Recovery hints** must never suggest `git reset --keep` (it would drop the implementation from the working tree): use `git reset -q --mixed <old HEAD> && git checkout -- <item>`.
- **`--dry-run`** runs `pre_flight` and `review_check` and reports the exact paths the delivery commit will change. Add a `commit_paths` array (sorted, `/`-separated, includes the item file) to `FinishReport`, filled in dry runs and real runs. Additive key: update `docs/architecture.md` and `crates/cli/tests/contracts.rs` in the same commit.

## Also in scope (from the CORE-FINISH-SIMPLIFY review)
- A regression test proving `--dry-run` leaves the index bytes unchanged.
- Document the residual race between the holder worktree's HEAD check and `merge --ff-only`, and that a clean tree on the base branch gets limited review assurance (empty diff).
- `contracts.rs`: cover a failed integration that keeps `commit` non-null.
- Update `README.md`, `adapters/skill/SKILL.md` (step 5 still teaches commit-then-finish) and the `finish` CLI help.

## Non-goals
- No plumbing commit (`commit-tree`), no rollback engine, no support for partial staging or hidden index state beyond a fail-fast refusal.
- No `--expect-tree` confirmation protocol; hosts preview with `--dry-run`.

## Acceptance criteria
- An uncommitted implementation on a feature branch is delivered as exactly one commit (implementation + item removal + trailer) in `merge` and `pr` modes; a clean tree still delivers (item removal only).
- One test per new refusal with its exact reason; gate side effects on a dirty tree (worktree edit, staged-only change, HEAD move) are caught; a stale or missing review is refused on a dirty tree; a failed `git commit` leaves every change in the working tree and the item file restored.
- `crates/core/src/finish/` stays under ~1,000 code lines with no file over ~450; `crates/core/tests/finish.rs` stays under ~2.5 s on a loaded machine.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
