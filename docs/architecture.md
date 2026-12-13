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
