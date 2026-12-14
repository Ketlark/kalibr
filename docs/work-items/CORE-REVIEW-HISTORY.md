+++
id = "CORE-REVIEW-HISTORY"
title = "Keep review round history and write reviewer-assigned issues as a trailer"
priority = "p2"
rank = 72
lane = "core"
depends_on = ["CORE-METRICS-LEDGER"]
source = ["v0.2 eval-data design check (2026-12-14, Claude Opus x Gemini 4 Neon)"]
+++

Today `kalibr review record` overwrites the receipt in `<git-common-dir>/kalibr/reviews/<ID>.json`, so once a lot is accepted we lose why its earlier rounds asked for fixes. The reviewer's verdict is the one eval signal an implementer cannot game, so we keep it, in a closed form.

## Design
- **Closed issue categories.** `review record` takes an optional, repeatable `--issue <bug|tests|scope|complexity|spec_drift>`. `scope` means the work under-delivers the fiche; `spec_drift` means it does something the fiche did not ask for. Issues are rejected with verdict `accept` (a usage error) and optional with `fix_before_merge` or `block`. The MCP `review_record` tool takes the same values as `issues?: string[]`.
- **History.** When a receipt already exists for the item, recording a new one moves the previous receipt (verdict, issues, rounds, models, fingerprint, time) into a `history` array in the same file. Receipt files without `history` still load. Review status stays based on the latest receipt only.
- **Trailer.** When the current accepted receipt has a non-empty history, `finish` writes `Review-Issues: <sorted, deduplicated, comma-separated categories>` after `Review-Rounds`. Without history, or when the history has no issues, it writes no trailer. The pre-flight injection guard also refuses a `Review-Issues:` line.
- **Read side.** `DeliveryRecord` gains `review_issues: Vec<String>` from the trailer. `StatsReport` gains a per-implementer-model issue count (an added key).

## Non-goals
- No free-text issue taxonomy, no per-issue severity, no new state outside the existing receipt file, and no change to review eligibility.
- No backfill of earlier deliveries.

## Acceptance criteria
- In `crates/core/tests/review.rs`: recording `fix_before_merge --issue tests` and then `accept` keeps the first round in `history`, a receipt without `history` still loads, and `accept --issue bug` is refused.
- In the existing `crates/core/tests/finish.rs` fixtures: a delivery after a `fix_before_merge` round writes `Review-Issues: tests`, a first-round accept writes none, and a message with a `Review-Issues:` line is refused with `trailer_in_message`.
- `stats` counts issues per model, using a fixture commit that carries the trailer.
- `docs/architecture.md` (receipt history, `--issue`, trailer, the new stats key) and `crates/cli/tests/contracts.rs` are updated, and the MCP `review_record` input schema lists `issues`.
- The full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
