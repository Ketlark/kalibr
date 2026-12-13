# Architecture & Contracts

## 1. Design boundaries

`kalibr` is split into two strict layers:

- **`crates/core` (`kalibr-core`)**: pure synchronous Rust library owning configuration (`.delivery.toml`), work-item parsing, dependency resolution, Git trailer inspection, gate execution, atomic finish orchestration, review records, and outcome metrics. It has **no CLI formatting, no UI, no network calls, and no LLM/provider code**.
- **`crates/cli` (`kalibr`)**: thin executable exposing:
  - human and `--json` CLI subcommands (`init`, `config`, `ready`, `board`, `show`, `gate`, `finish`, `stats`);
  - `kalibr mcp`, a synchronous JSON-RPC 2.0 `stdio` MCP server backed directly by `kalibr-core`.
- **`adapters/`**: thin integration skins that never reimplement core logic:
  - `adapters/paseo/`: Paseo plugin calling `kalibr ... --json` via `execCommand` and rendering native Paseo UI surfaces.
  - `adapters/skill/`: portable `SKILL.md` teaching any coding agent the delivery loop.

## 2. Repository contract (`.delivery.toml`)

```toml
work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
finish_mode = "merge" # "merge" | "pr"
metrics_file = ".kalibr/deliveries.jsonl"

[gate]
command = "cargo test --workspace"

[review]
cross_family = true
required_on = ["crates/core/**"]
```

## 3. Work item format (`<work_items_dir>/<ID>.md`)

```markdown
+++
id = "CORE-WORK-ITEMS-PARSER"
title = "Parse work items, dependency graph and delivered Git trailers"
priority = "p0" # p0 | p1 | p2 | later | waiting
rank = 10
lane = "core"
depends_on = []
source = ["docs/architecture.md"]
+++

Free-form Markdown description, acceptance criteria, and objective metrics.
```

Rules:
- Filename stem must match `id` (`<ID>.md`).
- An item is `delivered` if any commit reachable from `HEAD` carries `<trailer>: <ID>` (file removed on delivery).
- An open item is `ready` when every ID in `depends_on` is delivered (not open and present in Git trailers, or absent from open items once delivered); otherwise `blocked`.

### JSON payloads: ready / board / show

All three use the `Envelope<T>` wire contract of §4 (`schema_version = 1`); `data` is:

- `kalibr ready --json` → `{ "items": [WorkItem, ...] }`: open items with `state = "ready"`, ordered by `(priority, rank, id)`.
- `kalibr board --json` → `{ "items": [WorkItem, ...], "delivered": [ID, ...], "cycles": [[ID, ...], ...] }`:
  - `items`: every open item (file present), ordered by `(priority, rank, id)`;
  - `delivered`: sorted IDs carried by `<trailer>: <ID>` trailers on commits reachable from `HEAD` (empty on an unborn `HEAD`);
  - `cycles`: dependency cycles among open items; each cycle and the list are sorted, a self-dependency is a cycle of one. Items in a cycle are `blocked`; cycles are reported, never a hard error.
- `kalibr show <ID> --json` → one `WorkItem`; it is an error envelope (`ok = false`) when the ID has no open file. An ID that has an open file is shown normally even if it also appears in `delivered` (a reopened item).

`WorkItem`:

```json
{
  "meta": { "id": "X", "title": "…", "priority": "p0", "rank": 10, "lane": "core", "depends_on": [], "source": [] },
  "body": "Markdown body without the frontmatter",
  "path": "docs/work-items/X.md",
  "state": "ready",
  "unmet_dependencies": []
}
```

- `path` is relative to the repository root; `state` is `"ready"` or `"blocked"` (`"delivered"` exists in the enum but is never produced for open files).
- A dependency is satisfied only if its ID is delivered via trailer **and** has no open file; a reopened item stays open and keeps its dependents blocked. Unknown dependency IDs are unmet. `unmet_dependencies` is sorted.
- Config constraints (enforced by `.delivery.toml` validation and again by `Board::load` for direct callers, as `InvalidConfig`): `trailer` must match `^[A-Za-z0-9][A-Za-z0-9-]*$` (it is interpolated into a `git log --format` trailer key); `work_items_dir` must be a non-empty relative path made only of normal components (no `..`, `.`, root or prefix, so it cannot escape the repository).
- Git handling: every `git` call runs as `git -C <repo>` with repository-selection variables (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`, `GIT_CEILING_DIRECTORIES`, `GIT_NAMESPACE`, `GIT_PREFIX`) removed. `Board::load` first requires a Git repository (`Error::Git` otherwise). Only a genuinely unborn `HEAD` (symbolic ref to a missing branch) yields an empty delivered set; an unreadable `HEAD` commit (corrupt ref, missing object) is an error.
- Only `<work_items_dir>/*.md` is scanned (non-recursive). Filename stem ≠ `id`, duplicate IDs and malformed frontmatter are errors; a missing directory is a read error.

## 4. JSON wire contract (`--json`)

Every CLI command invoked with `--json` prints a single JSON object:

```json
{
  "schema_version": 1,
  "ok": true,
  "data": { }
}
```

On error, exit code is non-zero and stdout receives:

```json
{
  "schema_version": 1,
  "ok": false,
  "error": "human-readable message"
}
```

## 5. Non-goals

- Not a coding agent or LLM proxy.
- Not a terminal multiplexer or desktop IDE.
- No pre-tool-call sandboxing / bash allowlists (isolation belongs to OS/worktrees; quality belongs to deterministic gates and cross-review).
- No parsing of provider-private transcript logs.
