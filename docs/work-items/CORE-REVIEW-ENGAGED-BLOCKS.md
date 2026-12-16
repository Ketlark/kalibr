+++
id = "CORE-REVIEW-ENGAGED-BLOCKS"
title = "A recorded review must be resolved even when no path requires one"
priority = "p2"
rank = 20
lane = "core"
depends_on = ["CORE-FINISH-MESSAGE-CHECK"]
source = ["Advisor review of the kalibr direction, 2026-12-16 (GPT-6.3 Astra)", "docs/architecture.md (Review policy, status precedence)"]
+++

Status precedence starts with `not_required` when no changed path matches `required_on`. A repository that reviews by judgement (the first host repository keeps `required_on = []` and reviews shared contracts with new logic) therefore gets no protection from its own reviews: a recorded `fix_before_merge` does not stop `finish`. On the host's third trial lot, recording the first verdict (`fix_before_merge`) would have let the lot through.

## Scope
- A lot with a receipt for its work item and base is *under review*: `required_on` no longer decides, the status is computed as if the review were required (`stale`, `blocked`, family checks, `approved`).
- No receipt: unchanged (`not_required` when no path matches).
- `review status` explains why a review is required (`required_on` match or existing receipt).

## Non-goals
- No way to withdraw a receipt in this lot (a waiver is `CORE-REVIEW-WAIVER`).

## Acceptance criteria
- Pure tests on the status precedence: no match + no receipt → `not_required`; no match + current `fix_before_merge` → `blocked`; no match + accepted receipt then an edit → `stale`; no match + current `accept` → `approved`.
- A real-boundary `finish` test: `required_on = []`, a recorded `fix_before_merge`, `finish` refuses with `review_not_satisfied`.
- `docs/architecture.md` (Review policy) is updated; the JSON contract gains at most one documented key.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
