+++
id = "CORE-SHOW-DELIVERED-HISTORY"
title = "Return historical fiche from delivery commit parent in kalibr show"
priority = "p1"
rank = 30
lane = "core"
source = ["ROADMAP.md (Exploring: Delivered-item history)"]
+++

When `kalibr show <ID>` (CLI and MCP `show_item`) is invoked on an already-delivered item (no open file, trailer reachable from `HEAD`), load and return its fiche from the parent of its delivering commit instead of failing with `Delivered`.

## Scope
- **Core (`crates/core/src/work_item/` + `crates/core/src/git/`):**
  - Keep `Board::get(&self, id)` strict for **open** items (so `review`, `finish`, and any caller requiring an open item continue to reject delivered items with `WorkItemError::Delivered`).
  - Add a dedicated read path (e.g. `show_work_item(repo_root, id)` or `Board::show(&self, repo_root, config, id)`) used by CLI `show` and MCP `show_item`:
    1. If `<ID>` has an open file (including a reopened item that also appears in `delivered`), return that open `WorkItem` exactly as today (`delivered_commit: None`).
    2. Otherwise, if `<ID>` is in `delivered_commits` (delivering commit `<oid>`):
       - Resolve the fiche blob from `<oid>^:<work_items_dir>/<ID>.md` using existing `crates/core/src/git/` helpers (promoting shared blob/commit-parent helpers to `git/` if needed; never duplicating git plumbing).
       - Parse it with `parse_work_item` and return a `WorkItem` with `state: WorkItemState::Delivered`, `unmet_dependencies: vec![]`, `path: <work_items_dir>/<ID>.md`, and `delivered_commit: Some(<oid>)`.
       - If `<oid>` has no parent (root commit), or `<work_items_dir>/<ID>.md` did not exist in `<oid>^`, or the historical blob fails to parse as a work item, return a clear error (`WorkItemError::Delivered { id, commit: Some(oid) }` or a descriptive variant) naming the delivering commit rather than panicking or fabricating empty metadata.
    3. Otherwise return `WorkItemError::NotFound { id }`.
  - **Additive `schema_version = 1` key:** add `delivered_commit: Option<String>` on `WorkItem` (`null` for open items in `new`/`ready`/`board`/`show`, `Some(<full commit oid>)` when `state == Delivered`). Update `docs/architecture.md` and `crates/cli/tests/contracts.rs` accordingly.
- **CLI & MCP:**
  - `kalibr show <ID>` (human) prints the item normally and displays `delivered_commit: <oid>` when present (and `state: delivered` in the header line).
  - `kalibr show <ID> --json` and MCP `show_item` return the `WorkItem` envelope with `ok: true`, `state: "delivered"`, `delivered_commit: "<oid>"`.

## Non-goals
- Do not add `kalibr log` in this work item (keep scope focused on `show <ID>`).
- Do not allow `finish` or `review record/status` to accept delivered items.
- Do not mutate Git state or walk all ancestors beyond the delivering commit's first parent (`<oid>^`).

## Acceptance criteria
- Real-Git integration tests in `crates/core/tests/work_items.rs` cover:
  - `show` on a delivered item returns its parsed `meta`, `body`, `path`, `state == Delivered`, `unmet_dependencies == []`, and `delivered_commit == Some(<oid>)`;
  - `show` on a reopened item (open file + prior delivery trailer) returns the open item (`state != Delivered`, `delivered_commit == None`);
  - `show` on a delivered item whose delivering commit is a root commit or lacked `<work_items_dir>/<ID>.md` in its parent returns a clear typed error naming the commit;
  - `show` on an unknown ID returns `WorkItemError::NotFound`;
  - `Board::get` still rejects delivered items with `WorkItemError::Delivered` (confirming `review` and `finish` behavior is preserved).
- CLI and MCP tests cover `kalibr show <ID>` (human + `--json`) and `show_item` on a delivered item.
- `docs/concepts.md`, `docs/cli.md`, `docs/architecture.md`, and `crates/cli/tests/contracts.rs` are updated in the same change.
- Full verification gate passes, including `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings`.
