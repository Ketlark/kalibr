+++
id = "CORE-RETRO-SIGNALS"
title = "Evidence-based delivery steering signals (kalibr retro)"
priority = "p2"
rank = 75
lane = "core"
depends_on = ["CORE-METRICS-LEDGER"]
source = ["AGENTS.md", "docs/architecture.md §1", "v0.1.1 design check (2026-12-14): signals 1-3 only"]
+++

Turn the `DeliveryRecord`s that `CORE-METRICS-LEDGER` reads from Git (trailers + numstat) into deterministic steering signals, exposed via `kalibr retro [--days N] [--json]` (default 30 days).

## Signals
1. **Model × lane matrix.** For each `(impl_model, lane)` pair, report the delivery count, the median `review_rounds`, the first-round accept rate (`review_rounds == 1` among reviewed deliveries) and the median per-delivery `test_lines_added / prod_lines_added` ratio (counting only deliveries with prod lines added).
2. **Review effectiveness.** For each `reviewer_model`, report the number of reviews and the share that needed more than one round versus first-round accepts.
3. **Tooling-share alert.** Raise an alert when the share of deliveries with `lane == "tooling"` in the window exceeds 20 %.

## Design
- Pure functions over `&[DeliveryRecord]` in `crates/core/src/metrics/` (for example `retro.rs`), with no Git subprocess and no filesystem I/O. Reuse the `CORE-METRICS-LEDGER` reading function, with no second Git query.
- Thresholds are typed constants: a tooling share of `0.20` and a minimum sample of 5. There is no config key and no alert DSL.
- A matrix row or a reviewer with fewer than 5 deliveries is marked `insufficient_data: true`. A window with fewer than 5 deliveries reports `insufficient_data` and raises no alert.
- Alerts are a typed enum, serialized snake_case (`tooling_share_high { share, threshold }`), so agents and Paseo can act on them.

## Non-goals
- Diff and test health flags, and gate latency. They go to `CORE-RETRO-HEALTH-SIGNALS`.
- No statistics beyond medians and ratios, and no trend regression.
- Read-only: it never writes to the repository, the backlog or the config.
- Thin CLI: a compact human report and `Envelope<RetroReport>`. Add a read-only `delivery_retro {days?}` MCP tool at the end of `tools/list`.

## Acceptance criteria
- Each signal, the `insufficient_data` rule (with 4 deliveries versus 5) and both sides of the 20 % threshold (with exactly 20 % versus just above it) are tested on hand-built `DeliveryRecord` fixtures in `crates/core/src/metrics/`.
- `kalibr retro --json` returns `Envelope<RetroReport>` (`schema_version = 1`), documented in `docs/architecture.md` and covered by `crates/cli/tests/contracts.rs`, and the MCP tool is listed.
- The README command table and the CHANGELOG `Unreleased` section are updated.
- The full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
