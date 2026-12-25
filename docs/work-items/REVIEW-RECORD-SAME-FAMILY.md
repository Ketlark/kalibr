+++
id = "REVIEW-RECORD-SAME-FAMILY"
title = "`review record` refuses a reviewer the policy will never accept"
priority = "p2"
rank = 40
lane = "core"
depends_on = []
source = ["Togu, 2026-12-24: a same-family verdict recorded by mistake blocked its lot until the owner had the receipt moved out of `.git/kalibr/reviews` by hand"]
+++

With `cross_family = true`, `review record` stores a receipt whose reviewer is of the implementer's family, then every `finish` answers `same_family_violation`. The receipt engages the lot, so it cannot be waived either: without a reviewer of another family, the only way out is to edit kalibr's private files.

## Scope
- `review record` refuses a receipt that would be `same_family_violation`, `ambiguous_family` or `unknown_family` under the active table, with the family it found for each model. Nothing is stored and an earlier receipt is untouched.
- `review status` and `finish` keep these states for receipts already stored and for a table edited since.

## Non-goals
- No command that withdraws or edits a receipt: a verdict that was accepted for recording stays binding.
- No change with `cross_family = false`.

## Acceptance criteria
- Each of the three cases is refused whatever the verdict, and the previous receipt is byte-identical.
- A receipt stored before the table changed is still reported and still blocks.
- CLI and MCP return the same error. `docs/architecture.md` is updated. The full verification gate passes.
