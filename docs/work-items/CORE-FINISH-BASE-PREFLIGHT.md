+++
id = "CORE-FINISH-BASE-PREFLIGHT"
title = "Refuse a dirty base worktree in pre_flight, before the gate runs"
priority = "p1"
rank = 10
lane = "core"
source = ["evoemu docs/work-items/HARNESS-KALIBR-TRIAL.md (Relevé, lots 1-3)", "Advisor reviews of the kalibr direction, 2026-12-16 (GPT-6.3 Astra, Gemini 4 Neon)"]
+++

In `merge` mode, when `base_branch` is checked out in another worktree, `finish` only learns that this worktree is dirty at the `integrate` step (`integrate_target_dirty`). By then the gate has run (213 s on the first host repository) and the delivery commit exists on the feature branch. `--dry-run` never sees the problem. The information is available in `pre_flight` for the cost of one `git status`.

## Scope
- `pre_flight` (merge mode, feature branch) finds the worktree that holds the base and refuses with the existing `integrate_target_dirty` reason when it is not clean, with the same status query as `integrate` and a hint that names the dirty paths and says nothing was changed. The refusal is reached before the gate and before any commit.
- `--dry-run` reports the same refusal.
- `integrate` keeps its own check unchanged: the base worktree can become dirty while the gate runs.
- No base worktree, or the current branch is the base: nothing changes.

## Non-goals
- No relaxation of the clean-worktree rule (owner decision: the base checkout stays exactly the tree the gate judged).
- No new failure reason and no new JSON key.

## Acceptance criteria
- A real-Git test: base checked out in a second worktree with one untracked file; `finish` fails in `pre_flight` with `integrate_target_dirty`, the gate command (a marker file writer) never ran, and no commit was made.
- The same setup under `--dry-run` reports the refusal.
- The existing test where the base worktree becomes dirty during the gate still reports `integrate_target_dirty` from `integrate`.
- `docs/architecture.md` (Atomic finish) describes both checks.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
