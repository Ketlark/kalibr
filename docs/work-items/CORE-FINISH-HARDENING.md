+++
id = "CORE-FINISH-HARDENING"
title = "Bring the finish test suite back under the test-time budget and close the CAS-loss test gap"
priority = "p1"
rank = 36
lane = "core"
depends_on = ["CORE-ATOMIC-FINISH", "CORE-MODULE-SLICES"]
source = ["AGENTS.md", "docs/testing-strategy.md", "docs/architecture.md §Atomic finish"]
+++

`CORE-ATOMIC-FINISH` shipped after seven cross-family review rounds. Its final review accepted it with two follow-ups:
- **Test time.** The `crates/core/tests/finish.rs` binary takes about 4.6–5 s under moderate load. `cargo test --workspace` went from 4.84 s cumulative on an idle machine to about 10 s, the limit of the `AGENTS.md` budget.
- **CAS-loss race.** The race between the last pin check and the merge-mode `update-ref --stdin` transaction has no deterministic test.

The time is spawn-bound: about 2,000 `git` processes at about 12 ms of CPU each. Roughly half come from the test fixtures and the sequential scenarios, not from finish itself. A single finish run costs about 45 spawns.

This item comes after `CORE-MODULE-SLICES` so that it works on the `finish/` slice directory rather than on the old monolith.

## Scope
- **Measure first.** Record the per-test wall time and `GIT_TRACE2_EVENT` spawn count for every finish test, on an idle machine. Report the top 10.
- **Move decisions to pure tests.** Wherever an integration scenario only asserts a decision, move it to a pure unit test in the `finish/` slice. This covers validation, classification, collision and alias decisions, holder matching, repair plans and hints. Keep exactly one real-boundary case per mechanism.
- **Cheaper fixtures.** Build fixtures with filesystem operations plus one `git add -A` / `commit`, instead of one `git` call per step. Never re-run a full finish flow just to reach a state that the fixture can build directly.
- **Production hot path.** Remove redundant spawns without weakening any re-check at a mutation boundary. Candidates:
  - batch ref reads with `for-each-ref`;
  - reuse the `pre_flight` capture;
  - one `worktree list` per run.
- **CAS-loss race.** Add a deterministic test for losing the compare-and-swap in merge mode, between the final pin re-check and the transaction. Use an internal test seam, for example a hook called between the two steps, that is compiled only for tests or is `#[doc(hidden)]` like `run_gate_with_grace`. Assert `ref_moved`, both refs untouched, and no rollback side effect.

## Non-goals
- No change to finish behaviour, its refusals, its threat model or the `schema_version = 1` contract.
- No `#[ignore]`, no feature-gated "slow" tests, and no loosened assertion. Every moved test names its successor in the delivery commit, as `AGENTS.md` requires.

## Acceptance criteria
- On an idle machine, the finish integration binary runs in **≤ 2.5 s** wall time and `cargo test --workspace` in **≤ 8 s** cumulative. Before and after numbers are reported, with the load average.
- The finish tests use at most **1,000** git spawns, measured with `GIT_TRACE2_EVENT`, against about 2,000 at the start.
- A deterministic merge-mode CAS-loss test exists and fails when the post-pin CAS check is removed.
- `cargo mutants --in-diff` reports no new missed mutants in `finish/`.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings` and `cargo test --workspace` pass.
