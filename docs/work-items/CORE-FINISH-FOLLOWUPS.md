+++
id = "CORE-FINISH-FOLLOWUPS"
title = "Close the non-blocking gaps left by the simplified finish"
priority = "p2"
rank = 66
lane = "core"
depends_on = []
source = ["docs/architecture.md §Atomic finish", "CORE-FINISH-SIMPLIFY review (GPT-6.3 Astra, 3 rounds)"]
+++

`CORE-FINISH-SIMPLIFY` (`0b987fb`) replaced the plumbing transaction with plain Git orchestration. The cross-family review accepted it and listed the following non-blocking follow-ups. Fix them without reintroducing plumbing, rollback machinery or filesystem probing.

## Scope
- **Hidden index state**: `assume-unchanged` and `skip-worktree` entries can hide content from `git status`, so the gate and the review may not see what gets committed, and a local edit of the work-item file can be lost. Refuse them in `pre_flight` with a clear reason (for example from `git ls-files -v`). Do not emulate them.
- **Residual race**: document in `docs/architecture.md` the window between the holder worktree's `HEAD` check and `git merge --ff-only` in the linked-worktree path.
- **Dry-run immutability**: add one regression test proving that `--dry-run` leaves the index bytes unchanged after a tracked file's mtime changes without a content change.
- **Contract**: record the retired `FailureReason` / `StepStatus` values in `crates/cli/tests/contracts.rs` (or document why `finish/tests.rs` is their single owner), and cover a failed integration that keeps its `commit` non-null.
- **Size and time**: trim `crates/core/src/finish/` toward the 500–800 code-line target, for example repetitive recovery-hint construction and Git result handling, without new abstractions. Measure `crates/core/tests/finish.rs` (target ≤ 1.5 s) and `cargo test --workspace` (target ≤ 6 s) on an idle machine and record the numbers.

## Non-goals
- No support for exotic index states beyond a fail-fast refusal.
- No change to the `FinishReport` keys or the step order.

## Acceptance criteria
- Each scope item above is either done, with a test where it is a behaviour, or explicitly declined with a one-line rationale in the delivery commit.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
