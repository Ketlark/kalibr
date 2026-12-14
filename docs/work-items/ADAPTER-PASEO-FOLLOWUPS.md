+++
id = "ADAPTER-PASEO-FOLLOWUPS"
title = "Paseo plugin follow-ups: drain after normal exit, selection consistency, manual checklist"
priority = "p2"
rank = 89
lane = "adapter"
depends_on = []
source = ["ADAPTER-PASEO-POLISH review (GPT-6.3 Astra, round 1, non-blocking), 4f852e6"]
+++

Non-blocking findings from the `ADAPTER-PASEO-POLISH` review.

## Scope
- `server/kalibr.ts` only arms the stdio drain when termination happens before `exit`. A child that exits normally while a descendant still holds its pipes delays settling until that descendant exits (reproduced with `sleep 0.85`: a 200 ms timeout settled after 893 ms). Arm the drain once termination or a timeout happens after `exit` too.
- `client/flow.ts`: after a refused run, a refused item missing from the refreshed context falls back to another item, while reopening the panel restores it. Make the two paths agree.
- `client/finish-panel.tsx`: if the context refresh throws after a successful delivery, the old selection survives. Clear the delivered item whether or not the refresh succeeds.
- Tests: cover inherited pipes, and bound every fixture's lifetime so a regression cannot hang the suite.
- README checklist: replace the unreliable dirty-worktree example for a report-less failure with a deterministic fixture, then run the checklist on a live daemon and record the results.

## Acceptance criteria
- Each item is either done (with a `node --test` test where it is logic, or recorded as verified by hand in the README) or declined with a one-line rationale in the delivery commit.
- `npm run typecheck` and `npm test` pass in `adapters/paseo`.
