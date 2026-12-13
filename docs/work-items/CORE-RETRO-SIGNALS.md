+++
id = "CORE-RETRO-SIGNALS"
title = "Empirical delivery steering and self-improvement diagnostics (`kalibr retro`)"
priority = "p2"
rank = 70
lane = "core"
depends_on = ["CORE-METRICS-LEDGER"]
source = ["AGENTS.md", "docs/architecture.md §1"]
+++

Turn the append-only delivery ledger (`.kalibr/deliveries.jsonl`) into deterministic, evidence-based steering signals without parsing any LLM provider transcripts, exposed via `kalibr retro [--days N] [--json]`.

## Deterministic signals to compute
1. **Model x Lane matrix**: per `(impl_model, lane)`, report delivery count, median `elapsed_minutes`, median `review_rounds`, first-round accept rate, and median `test / prod` line ratio.
2. **Review effectiveness**: share of reviewed deliveries that triggered `fix_before_merge` or `block` vs single-round rubber-stamp accepts, grouped by `reviewer_model`.
3. **Meta/tooling ratio alert**: flag when `lane == "tooling"` (or non-product meta work) exceeds a configurable share (default 20 %) of deliveries in the window.
4. **Diff & test health**: flag deliveries with high prod churn and zero test lines added, or unusually large test-to-prod bloat ratios.
5. **Gate latency trend** (when gate duration is recorded in `DeliveryRecord`): median and p90 duration over the window, alerting when median exceeds a configurable budget (default 15 s).

## Module layout & non-goals
- Implement signal computation as pure functions over `&[DeliveryRecord]` (under `crates/core/src/metrics/` or `crates/core/src/retro/`) with zero Git subprocesses or filesystem I/O inside the computation kernel.
- **Non-goals (v0.1):**
  - No statistical modeling, trend regression, or custom alert-rule DSL — stick to deterministic medians, p90, ratios, and typed default thresholds.
  - Read-only diagnostics only: never mutate `.delivery.toml`, work items, or the ledger.
  - Keep CLI wiring thin (human summary + `Envelope<RetroReport>`).

## Acceptance criteria
- Pure deterministic computation in `kalibr-core` over parsed `DeliveryRecord` entries; zero LLM calls, zero network, zero transcript inspection.
- Supports both compact human-readable report and stable `--json` `Envelope<RetroReport>` so coding agents or Paseo can surface actionable alerts automatically.
- Handles sparse/empty ledgers gracefully (`insufficient_data` flags instead of noisy false alerts).
- Covered by deterministic fixture tests proving each alert threshold and edge case.
