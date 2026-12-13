+++
id = "CORE-ATOMIC-FINISH"
title = "Atomic finish workflow (merge and pr modes) with Git trailer"
priority = "p0"
rank = 30
lane = "core"
depends_on = ["CORE-WORK-ITEMS-PARSER", "CORE-GATE-RUNNER"]
source = ["docs/architecture.md §1-§3"]
+++

Implement atomic work-item closure in `kalibr-core` and wire `kalibr finish <ID> -m "<message>" [--dry-run] [--json]`.

## Acceptance criteria
- Validates Conventional Commit header and verifies `<ID>` exists and is open.
- Runs the closing sequence: clean status check (or explicit staging), rebase onto `base_branch` when behind, run repository gate, delete `<work_items_dir>/<ID>.md`, commit with trailer `<config.trailer>: <ID>`.
- Supports `finish_mode = "merge"` (fast-forward/merge onto `base_branch`) and `finish_mode = "pr"` (pushes branch without mutating local `base_branch`, emits branch/PR payload for CLI/adapter).
- Supports `--dry-run` returning planned steps without mutating Git state.
- Stops on the first failure with exact step name, log excerpt, and leaves the repository in a recoverable state.
- Integration tests on temporary Git repositories cover both `merge` and `pr` modes and failure recovery.
