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
5. **Close atomically:** run `kalibr finish <ID> -m "<type>(<scope>): <subject>"` (merges locally or opens/updates a PR depending on `finish_mode`, removes the work item file, writes the `<trailer>: <ID>` Git trailer, and logs outcome metrics).
