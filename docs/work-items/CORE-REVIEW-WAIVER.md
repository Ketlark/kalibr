+++
id = "CORE-REVIEW-WAIVER"
title = "Explicit, recorded waiver of a required review"
priority = "p2"
rank = 30
lane = "core"
depends_on = ["CORE-REVIEW-ENGAGED-BLOCKS"]
source = ["Advisor review of the kalibr direction, 2026-12-16 (Gemini 4 Neon)"]
+++

`required_on` is all or nothing per path. The first host repository requires a review on shared contracts *with new logic* and exempts lots that only change data, a flag or a lifted refusal (owner rule). It cannot express that, so it keeps `required_on = []` and loses the mechanical lock. A waiver that is explicit at finish and recorded in the commit keeps the lock and makes every exemption auditable.

## Scope
- `kalibr finish --waive-review "<reason>"` (MCP `finish_item` `waive_review`): when the review status is `required` (a `required_on` match and no receipt), the review check passes and the delivery commit carries `Review-Waived: <reason>` in its trailer paragraph.
- Refused with `waiver_not_applicable` when a receipt exists for the lot (an engaged review is resolved, never waived) or when no review is required. The reason is one non-empty line without control characters.
- `kalibr stats` and `kalibr retro` count waived deliveries separately from reviewed and unreviewed ones.

## Non-goals
- No waiver configuration, categories or approver identity.

## Acceptance criteria
- Real-boundary tests: required + no receipt + waiver delivers with the trailer; required + receipt + waiver refuses; not required + waiver refuses; a multi-line reason refuses.
- Metrics tests count a waived delivery in its own bucket.
- `docs/architecture.md`, `docs/cli.md` and `crates/cli/tests/contracts.rs` are updated.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
