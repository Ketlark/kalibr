+++
id = "CORE-RETRO-FACTS-ONLY"
title = "retro reports facts: no repo policy in the core, review rounds named for what they measure"
priority = "p1"
rank = 11
lane = "core"
depends_on = []
source = ["0.3.0 reframe (owner + orchestrator, Astra advisory review, 2026-12-16)"]
+++

Two drifts in `crates/core/src/metrics/retro.rs`:

1. **A repo's policy in the core.** `TOOLING_LANE = "tooling"` and `TOOLING_SHARE_THRESHOLD = 0.20` (`retro.rs:19-27`) are one repository's steering rule. kalibr records and exports facts; hosts decide (ROADMAP "Out of scope").
2. **A rate with the wrong denominator.** `ReviewerEffectiveness` measures how many review rounds deliveries took, not defects caught. Its rates divide by `rounds_recorded` but `insufficient_data` tests `reviews` (`retro.rs:170-180,219-226`): five reviews with one recorded round count as usable data.

## Scope
- Remove the tooling alert, `TOOLING_LANE`, `TOOLING_SHARE_THRESHOLD`, and the tooling-specific report fields (`tooling_deliveries`, `tooling_share`). If `RetroAlert` then has no variant, remove `alerts` from the report. Per-lane delivery counts stay available in `stats`; a repo computes its own shares.
- Rename the reviewer section to what it measures (review rounds per reviewer model), expose `rounds_recorded`, and compute `insufficient_data` on `rounds_recorded`. Rename the JSON key and the struct; no "effectiveness" wording left in code, docs or CLI output.
- The JSON changes ride on `schema_version` 2, bumped by `CORE-PRIORITY-ORDER`; do not bump it here. Update `contracts.rs`, `docs/architecture.md` (retro section) and the human `retro` renderer.
- **CHANGELOG** `[Unreleased]`: `**BREAKING**` entry: "`retro` reports facts only: the tooling-share alert is removed (compute shares from `stats`), and reviewer rows become review-round counts with their real denominator."

## Non-goals
- No new signal, no configurable threshold, no replacement alert.

## Acceptance criteria
- A fixture with five reviewer deliveries and one recorded round reports `insufficient_data = true`; one with enough recorded rounds reports the rates over `rounds_recorded`.
- `rg -i "tooling" crates/core/src/metrics` finds nothing.
- The full verification gate passes.
