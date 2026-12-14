---
name: kalibr-delivery
description: "Git-native, model-agnostic delivery workflow using kalibr (ready work items, isolated worktree, cross-family review, deterministic gate, atomic finish)."
---

# kalibr delivery workflow

Use this skill in any repository that contains `.delivery.toml`.

## Loop
1. **Pick a ready item:** run `kalibr ready --json` (or MCP `list_ready_items`) and inspect the target item with `kalibr show <ID>`.
2. **Isolate:** work in a dedicated Git worktree branched off `base_branch` (never implement directly on `main`).
3. **Implement & verify locally:** make the minimal root-cause change with contract tests; run `kalibr gate` before requesting review.
4. **Cross-family review (when `review.required_on` matches changed paths):** have an independent reviewer from another model family audit the diff with a closed risk table and return `accept`, `fix_before_merge`, or `block`.
5. **Close atomically:** commit your work, then run `kalibr finish <ID> -m "<type>(<scope>): <subject>" --json` (`--dry-run` first to see the plan). It re-runs the gate and the review check, removes the work item file, writes the `<trailer>: <ID>` Git trailer, then fast-forwards `base_branch` (`finish_mode = "merge"`) or pushes the branch (`"pr"`; opening the PR is up to you). It uses plain Git commands and never rolls back: if `integrate` fails, the delivery commit stays on your branch. On `data.success == false`, follow `data.recovery_hint` (it names the exact commands to finish or undo by hand); escalate if it does not apply.
