+++
id = "CORE-REVIEW-THINKING"
title = "Record implementer and reviewer thinking levels and validate receipt identity fields"
priority = "p2"
rank = 73
lane = "core"
depends_on = ["CORE-REVIEW-HISTORY"]
source = ["v0.2 eval-data design (2026-12-14): the model id alone does not identify the configuration that delivered"]
+++

The same model at `low` and at `high` thinking are two different configurations, with different cost and quality. Recording them under one model id mixes two populations. The level is a launch setting that the host or orchestrator chose. It is neither a measurement nor a self-report, so it belongs in Git next to the model.

## Design
- `review record` takes optional `--impl-thinking <level>` and `--reviewer-thinking <level>`, and so does the MCP `review_record` tool (`impl_thinking?`, `reviewer_thinking?`). A level is a lower-case token matching `^[a-z0-9][a-z0-9._-]{0,31}$`, for example `low`, `medium`, `high`, `xhigh`, `max` or `minimal`. kalibr does not map levels across providers. The levels are stored in the receipt, and the receipt history keeps them.
- With a current accepted receipt, `finish` writes `Impl-Thinking: <level>` and/or `Reviewer-Thinking: <level>` after the review trailers, only for the levels that were given. The pre-flight injection guard refuses both keys.
- **Identity validation.** Model ids and thinking levels with control characters (line breaks included) are refused, both when a receipt is recorded and when one is loaded, so a crafted value cannot forge or duplicate a trailer. This item moves here from `CORE-METRICS-HARDENING`.
- **Receipt follow-ups from the `CORE-REVIEW-HISTORY` review (`14cb393`).**
  - Two `review record` runs on the same item are last-writer-wins, so one new round can be lost. Refuse a competing writer with the smallest standard mechanism, for example an exclusive create of a sibling lock file that is removed on drop, with a hint on how to clear a stale one. Do not build a lock registry.
  - Add a test that recording over a corrupt receipt fails with `InvalidReceipt` and keeps the corrupt receipt's bytes.
  - `docs/architecture.md` says loading a receipt returns `InvalidInput`; it returns `InvalidReceipt`. Fix the doc.
- **Read side.** `DeliveryRecord` gains `impl_thinking` and `reviewer_thinking`, both optional. `stats` and `retro` group the implementer by `(impl_model, impl_thinking)`, and the reviewer by `(reviewer_model, reviewer_thinking)`. A missing level is `null`. Neither report has been released yet, so this regrouping happens before the 0.2.0 contract freezes.

## Non-goals
- No thinking vocabulary per provider and no normalization: the level is a label.
- No backfill.

## Acceptance criteria
- In `crates/core/tests/review.rs`: a receipt recorded with both levels keeps them across history, a malformed level is refused, a model id containing `\n` is refused on record, and a stored receipt carrying such an id is refused on load.
- In the existing `crates/core/tests/finish.rs` fixtures: both thinking trailers are written when given and absent when not, and a message line starting with `Impl-Thinking:` is refused with `trailer_in_message`.
- `stats`/`retro` pure fixtures: the same model at two levels gives two rows, and a missing level gives `null`.
- `docs/architecture.md`, `crates/cli/tests/contracts.rs` and the MCP input schema are updated.
- The full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
