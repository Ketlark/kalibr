+++
id = "CORE-RETRO-REWORK"
title = "Post-delivery rework signal in kalibr retro"
priority = "p2"
rank = 76
lane = "core"
depends_on = ["CORE-RETRO-SIGNALS"]
source = ["v0.2 eval-data design check (2026-12-14, Claude Opus x Gemini 4 Neon)"]
+++

A lot that passes review on round one and is then fixed or reverted within days did not really stick. Git already records this. Surface it per implementer model in `kalibr retro`.

## Design
- **Exact signal: reverted.** A later commit reachable from `HEAD` whose message contains `This reverts commit <full sha>` naming a delivery commit.
- **Approximate signal: reworked.** A later commit with a Conventional Commit `fix` type (`fix:` or `fix(<scope>):`), committed within 14 days of the delivery, that changes at least one prod path the delivery changed (using the same test-path rule as `stats`; work-item fiches are excluded). A later delivery commit can count as rework.
- One extra `git log` over the window plus 14 days, in the metrics read layer. Matching is a pure function over plain commit facts (oid, time, subject, message, changed paths), with no Git access inside it.
- `RetroReport` gains, per implementer model: `deliveries_reverted`, `deliveries_reworked`, and `rework_is_approximate: true`. These are added keys. The 5-delivery minimum (`insufficient_data`) applies as for the other signals.

## Non-goals
- No blame or line-level attribution, no semantic diff, and no reading of fiche or issue text.
- No alert threshold on rework in this lot: report the rates only.

## Acceptance criteria
- Pure fixtures prove: a revert of a delivery counts as reverted; a `fix` touching one of the delivery's prod paths on day 13 counts as reworked and on day 15 does not; a `fix` touching only test paths or only another lot's files does not count; a `feat` touching the same file does not count.
- An end-to-end fixture in `crates/core/tests/metrics.rs` (extend the existing scenario) covers one revert and one fix.
- `docs/architecture.md` and `crates/cli/tests/contracts.rs` are updated for the added keys.
- The full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
