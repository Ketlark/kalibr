+++
id = "CORE-RETRO-HEALTH-SIGNALS"
title = "Diff health and gate latency signals for kalibr retro"
priority = "later"
rank = 90
lane = "core"
depends_on = ["CORE-RETRO-SIGNALS"]
source = ["CORE-RETRO-SIGNALS (v0.1.1 scope cut, signals 4-5)"]
+++

Signals left out of `CORE-RETRO-SIGNALS` to keep v0.1.1 small.

## Scope
- **Diff and test health.** Flag deliveries with high prod churn and no test lines added, and deliveries with an unusually large test-to-prod ratio. Thresholds are typed constants.
- **Gate latency.** Record how long the gate took during `finish` as a `Gate-Seconds: <n>` trailer, then report the median and p90 over the window. Raise an alert when the median exceeds a 15 s budget.

## Non-goals
- No config keys for thresholds, and no backfill of gate durations onto earlier deliveries.

## Acceptance criteria
- Each flag and each threshold edge is tested on pure `DeliveryRecord` fixtures. The `Gate-Seconds` trailer is tested in the existing finish fixtures.
- `RetroReport` gains its new keys without retyping existing ones, and `docs/architecture.md` and `contracts.rs` are updated.
- The full verification gate passes.
