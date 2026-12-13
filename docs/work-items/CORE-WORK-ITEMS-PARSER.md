+++
id = "CORE-WORK-ITEMS-PARSER"
title = "Parse work items, dependency graph and delivered Git trailers"
priority = "p0"
rank = 10
lane = "core"
depends_on = []
source = ["docs/architecture.md §3"]
+++

Implement work-item discovery, TOML+Markdown frontmatter parsing, dependency resolution, and Git trailer scanning in `kalibr-core`, then wire `kalibr ready`, `kalibr board`, and `kalibr show <ID>` (both human and `--json`).

## Acceptance criteria
- Parses every `<ID>.md` under `config.work_items_dir` with `+++ ... +++` TOML frontmatter; rejects filename stem != `meta.id` and duplicate IDs.
- Reads delivered IDs from `git log` trailers matching `<config.trailer>: <ID>` reachable from `HEAD`.
- Marks an open item `Ready` iff every `depends_on` ID is delivered (and not still open); otherwise `Blocked` with `unmet_dependencies` populated.
- Detects dependency cycles and reports them cleanly.
- `kalibr ready`, `kalibr board`, and `kalibr show <ID>` return `Envelope<T>` (`schema_version = 1`) under `--json`.
- Unit and integration tests on isolated temporary Git repositories prove all cases (including running against this repo's own `docs/work-items/`).
