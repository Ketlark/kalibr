+++
id = "CORE-FINISH-POLISH"
title = "Polish the single-commit finish: hints, test time, residual limits"
priority = "p2"
rank = 82
lane = "core"
depends_on = []
source = ["docs/architecture.md §Atomic finish", "CORE-FINISH-SINGLE-COMMIT review (GPT-6.3 Astra, 3 rounds)"]
+++

Non-blocking findings left by the `CORE-FINISH-SINGLE-COMMIT` review (`ac71c31`).

## Scope
- `behind_base` hint: warn that `git rebase <base>` can overwrite an ignored file that the base newly tracks.
- `pr` mode recovery hint: after the user reconciles the branch, the hint still names the original commit; tell them to push the reconciled branch tip.
- `crates/core/tests/finish.rs` runs in about 3.5 s under load for a 2.5 s target: share fixtures or merge scenarios without dropping any behaviour owner, and record idle-machine timings.
- Decide, with a test either way, whether the window between the post-gate snapshot and `git add -A` can be closed with standard Git (for example by committing from the snapshot's index) without reintroducing plumbing; if not, keep the documented limit.

- From the `CLI-UX-POLISH` review (`bbb5424`):
  - A merge finish run directly on the base branch advises `git branch -d <base>`. Only advise deleting a feature branch distinct from the base, and say that Git refuses to delete it while it is checked out in a worktree.
  - Extend the existing on-base success test so it rejects that advice.
  - The `review record --help` test in `crates/cli/tests/commands_cli.rs` initialises a Git repository it does not need. Use the shared `TempDir`.

## Non-goals
- No change to the `FinishReport` keys, the step order or the refusal set.

## Acceptance criteria
- Each scope item is done with a test where it is a behaviour, or declined with a one-line rationale in the delivery commit.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
