+++
id = "CORE-RETRO-HEALTH-SIGNALS"
title = "Gate latency as a recorded fact: Gate-Seconds trailer, median and p90"
priority = "later"
rank = 90
lane = "core"
depends_on = ["CORE-RETRO-SIGNALS"]
source = ["CORE-RETRO-SIGNALS (v0.1.1 scope cut, signals 4-5)"]
+++

Signal left out of `CORE-RETRO-SIGNALS` to keep v0.1.1 small. Narrowed by the 0.3.0 reframe (2026-12-16): kalibr records facts, the repo judges them, so the diff-health flags and the 15 s budget alert (universal thresholds) are dropped.

## Scope
- **Gate latency.** Record how long the gate took during `finish` as a `Gate-Seconds: <n>` trailer, then report the median and p90 over the window in `stats`.

## Non-goals
- No threshold, no alert, and no backfill of gate durations onto earlier deliveries.

## Acceptance criteria
- Median and p90 are tested on pure `DeliveryRecord` fixtures. The `Gate-Seconds` trailer is tested in the existing finish fixtures.
- `StatsReport` gains its new keys without retyping existing ones, and `docs/architecture.md` and `contracts.rs` are updated.
- The full verification gate passes.
