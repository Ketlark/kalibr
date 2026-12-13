+++
id = "CORE-ATOMIC-FINISH"
title = "Atomic finish state machine (merge and pr modes) with Git trailer"
priority = "p0"
rank = 30
lane = "core"
depends_on = ["CORE-WORK-ITEMS-PARSER", "CORE-GATE-RUNNER", "CORE-REVIEW-POLICY"]
source = ["docs/architecture.md §1-§3"]
+++

Implement deterministic, atomic work-item closure in `kalibr-core` and wire `kalibr finish <ID> -m "<message>" [--dry-run] [--json]`.

## Explicit state machine
Every `finish` invocation runs a strict ordered pipeline and returns a structured `FinishReport` carrying the completed steps, the failing step (if any), and an explicit `recovery_hint`:

1. `PreFlight`: verify worktree root, clean working tree (reject unstaged/untracked changes unless explicitly staged or opted in), valid Conventional Commit header (`<type>(<scope>): <subject>`), `<ID>` exists and is open, and current branch is not detached (and not `base_branch` in `pr` mode).
2. `ReviewCheck`: evaluate `CORE-REVIEW-POLICY` against the diff relative to `base_branch`; refuse closure when a required cross-family review is missing, stale, same-family, or not `accept`.
3. `Rebase`: if `HEAD` is behind `base_branch`, rebase cleanly onto `base_branch`; on conflict, abort the rebase (`git rebase --abort`) before returning an error so the worktree is never left mid-rebase.
4. `Gate`: run `run_gate` with `base = config.base_branch` (inherited `GIT_*` env scrubbed); abort before touching Git history if the gate fails.
5. `Commit`: remove `<work_items_dir>/<ID>.md`, stage it alongside any pending tracked work-item changes, and commit with trailer `<config.trailer>: <ID>` (never rewriting existing unrelated commits).
6. `Integrate`:
   - `finish_mode = "merge"`: fast-forward (or merge cleanly) onto `base_branch`; refuse if `base_branch` moved concurrently in a conflicting way without leaving partial state.
   - `finish_mode = "pr"`: push the feature branch without mutating local `base_branch` and emit the branch / PR payload in JSON.

## Acceptance criteria
- `--dry-run` executes read-only checks (`PreFlight`, `ReviewCheck`, behind-count inspection) and returns the planned steps without mutating Git state or running side-effecting commands.
- Stops on the first failure with exact step enum (`FinishStep`), structured message, optional gate tail, and `recovery_hint`.
- Never leaves an in-progress rebase or half-deleted work-item file on failure.
- Integration tests on temporary Git repositories cover `merge` mode, `pr` mode, `--dry-run`, dirty worktree rejection, rebase conflict rollback, failing gate rollback, and missing/stale review rejection.
