---
name: kalibr-delivery
description: "Optional portable guide for the Git-native, model-agnostic delivery workflow using kalibr (ready work items, isolated worktree, cross-family review, deterministic gate, single-commit atomic finish)."
---

# kalibr delivery workflow

> **Note:** This skill is optional portable documentation. The authoritative channels for agent instructions and operations are `AGENTS.md` (created/updated via `kalibr init --agents`) and the MCP tools exposed by `kalibr mcp`.

Use this workflow in any repository that contains `.delivery.toml`.

## Loop
1. **Pick a ready item:** run `kalibr ready --json` (or MCP `list_ready_items`) and inspect the target item with `kalibr show <ID> --json` (or `show_item`).
2. **Isolate:** work in a dedicated Git worktree branched off `base_branch` (never implement directly on `base_branch`).
3. **Implement & verify locally (do not commit):** make the minimal root-cause change with contract tests; run `kalibr gate --json` (or `run_gate`) until it passes.
4. **Cross-family review (when `review.required_on` matches changed paths):** check `kalibr review status <ID> --json` (or `review_status`). Have an independent reviewer from another model family audit the diff and record the verdict (`accept`, `fix_before_merge`, or `block`) with `kalibr review record` (or `review_record`).
5. **Close atomically in one commit:** normally invoked by the host/orchestrator via `kalibr finish <ID> -m "<type>(<scope>): <subject>" --json` (or `finish_item`; preview with `--dry-run` first so `data.commit_paths` lists the exact paths). `finish` runs the gate and the review check on the uncommitted working tree, makes **one** commit holding your implementation, the removal of `<work_items_dir>/<ID>.md`, and the `<trailer>: <ID>` Git trailer, then fast-forwards `base_branch` (`finish_mode = "merge"`) or pushes the branch (`"pr"`; opening the PR is up to you). Never commit or merge a lot by hand. On `data.success == false`, follow `data.recovery_hint` (the undo command keeps your uncommitted implementation in the working tree); escalate if it does not apply.
