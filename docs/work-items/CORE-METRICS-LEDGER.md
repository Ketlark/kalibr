+++
id = "CORE-METRICS-LEDGER"
title = "Append-only outcome metrics ledger and delivery stats command"
priority = "p1"
rank = 40
lane = "core"
depends_on = ["CORE-ATOMIC-FINISH", "CORE-MODULE-SLICES"]
source = ["docs/architecture.md §1"]
+++

Implement append-only JSONL delivery recording in `kalibr-core` (written automatically by `finish`) and wire `kalibr stats [--days N] [--json]`.

## Module layout & non-goals
- Place production code under `crates/core/src/metrics/` with pure parsing/aggregation separated from Git and JSONL file I/O (e.g. `numstat.rs`, `ledger.rs`, `stats.rs`, `mod.rs`).
- **Non-goals (v0.1):**
  - No database, indexing, compaction, or multi-writer file-locking protocol — plain append-only JSONL is the contract; fail fast with a clear error on malformed records rather than inventing recovery/migration machinery.
  - No LLM transcript parsing, no external API calls, and no heuristic diff attribution beyond `git show --numstat` (handle binary `-` entries deterministically).
  - Keep CLI changes in `crates/cli` strictly to flag wiring, human summary formatting, and `Envelope<T>` JSON output.

## Acceptance criteria
- Computes `prod_lines_added/deleted` and `test_lines_added/deleted` directly from `git show --numstat <commit>` (no provider transcript parsing).
- Records optional `impl_model`, `reviewer_model`, `review_verdict`, `review_rounds`, and `elapsed_minutes` passed to `finish` or recorded via a lightweight `review` subcommand.
- `kalibr stats --days N` aggregates throughput, applied rate, median elapsed time per model, review verdict distribution, lane split (e.g. feature vs tooling), and prod/test line ratio.
- Tested with deterministic fixtures and temporary Git commits.
