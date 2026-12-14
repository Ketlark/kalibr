+++
id = "CORE-CHECK-AUDIT-POLISH"
title = "Polish the delivery audit of check --since"
priority = "p2"
rank = 84
lane = "core"
depends_on = []
source = ["docs/architecture.md §Repository check", "REL-V1 review (GPT-6.3 Astra, round 1)"]
+++

Non-blocking findings left by the `REL-V1` review of `kalibr check --since`.

## Scope
- `git log` framing: a path containing byte `0x1e`, or a trailer value containing `0x1f`, splits a record. Use a framing Git cannot emit inside a path or a value, or reject such commits with an explicit finding.
- A trailer whose value is not a valid work-item ID (`Work-Item: A/B`) counts as a delivery trailer: it hides `unreviewed_path_change` and reports a misleading missing deletion. Report it as its own finding.
- `ReviewConfig::matches_path` duplicates the glob matcher of `review/policy.rs`: keep one implementation in the kernel, covered by the existing matrix.
- `branch_delivered` / `worktree_delivered` flag a fresh branch or worktree whose tip is still the base tip (not ahead), and hint at removing a worktree that is in use. Flag only branches that are not checked out with local changes, or reword the hint.
- Make the CI audit step blocking once it has run clean on a few pull requests.

## Non-goals
- No allowlist for intentional backlog removals; no new top-level JSON keys.

## Acceptance criteria
- Each scope item is done with a test where it is a behaviour, or declined with a one-line rationale in the delivery commit.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
