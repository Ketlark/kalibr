+++
id = "CORE-SIMPLIFY-AUDIT"
title = "Targeted simplification pass on heavy slices without weakening invariants"
priority = "p2"
rank = 65
lane = "core"
depends_on = ["CORE-MODULE-SLICES"]
source = ["AGENTS.md", "docs/work-items/CORE-MODULE-SLICES.md"]
+++

After `CORE-MODULE-SLICES` separates `kalibr-core` into readable submodules, run a focused simplification pass over the heaviest areas (`finish/`, `review/`, `check/`, and `crates/core/tests/invariants.rs`) to trim accidental complexity accumulated during cross-family review rounds.

The goal is clarity and maintainability, not hitting an arbitrary line-count target. Keep every core invariant, rollback guarantee, and documented CLI/JSON contract intact.

## Scope
- Audit the largest submodules in `finish/`, `review/`, `check/`, and `crates/core/tests/invariants.rs` for:
  - duplicated validation, parsing, or Git-query boilerplate that can share a single helper;
  - speculative abstractions, dead branches, or redundant intermediate structs/wrappers;
  - disproportionate plumbing for exotic Git states that are not required by any work item and can be replaced cleanly by a fail-fast `Err(UnsupportedRepoState)` (only when no documented contract requires full support).
- For each proposed simplification, record a short rationale (*kept as core invariant* vs *simplified/collapsed* vs *deferred*) in the delivery summary so reviewers can audit trade-offs objectively.

## Non-goals
- No arbitrary LOC cap or blanket deletion of defensive checks that protect real invariants (atomicity, rollback on conflict/gate failure, read-only `check`/`review`, symlink/path-escape guards, env scrubbing).
- No breaking changes to `schema_version = 1` JSON keys or documented CLI exit codes.
- No weakening or deletion of tests unless the behaviour itself was explicitly simplified and agreed upon (still following `AGENTS.md` testing rules).

## Acceptance criteria
- Each modified slice is measurably simpler (fewer duplicated paths, clearer control flow, or smaller surface area) with a concise before/after summary per module.
- Zero regressions on `schema_version = 1` contracts (`crates/cli/tests/contracts.rs`), architecture guards (`invariants.rs`), and rollback/safety tests.
- `cargo mutants --in-diff` on the changed files introduces no new actionable missed mutants.
- Full verification gate passes (`cargo fmt`, host + `x86_64-pc-windows-msvc` `clippy -D warnings`, and `cargo test --workspace` < 10 s).
