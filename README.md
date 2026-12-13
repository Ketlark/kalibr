# kalibr

> Lightweight, model-agnostic mini-harness and empirical delivery ledger for AI coding agents.

One small static Rust binary (`kalibr`) that gives any AI coding agent (Claude Code, Codex, Antigravity, Cursor, Zed, Paseo) the same lightweight delivery loop — and accumulates real empirical delivery data across models so you can calibrate your workflow on facts, not hype.

## Why kalibr?

Heavy prescriptive agent harnesses become cages as frontier models improve. `kalibr` keeps only the minimal, durable layer that compounds in value over time:

1. **Lightweight uniform mini-harness** across any model or IDE: structured work items (`docs/work-items/*.md` with TOML frontmatter + `depends_on` graph, extensible later to GitHub/Linear/Jira; "delivered" proved by Git trailers `Work-Item: <ID>`).
2. **Repo-owned quality gates** invoked cleanly from `.delivery.toml` (never language-coupled inside `kalibr`).
3. **Cross-family review records** (structured risk verdicts across model families).
4. **Atomic `finish`** (`rebase -> repo gate -> close item -> commit/merge or PR with trailer -> record outcome`).
5. **Empirical multi-model telemetry** (outcomes + `git show --numstat` — zero parsing of provider-private logs) to measure real throughput, review catch rate, and prod/test ratio per model.

## Architecture

```text
Git Repo (work-items/*.md + trailers + .delivery.toml)
                     │
        ┌────────────▼────────────┐
        │   kalibr-core (Rust)   │  0 LLM calls, 0 API keys, 0 UI
        └──┬─────┬──────┬──────┬──┘
           ▼     ▼      ▼      ▼
         CLI    MCP    CI   adapters/
       (--json) stdio Hooks (paseo, skill)
```

See [docs/architecture.md](docs/architecture.md) for the wire contract and design boundaries.

## Quickstart

```sh
cargo build --workspace
cargo test --workspace

# Inspect this repository's own delivery contract
cargo run -p kalibr -- config --json
```

## Roadmap (dogfooded in `docs/work-items/`)

1. `CORE-WORK-ITEMS-PARSER` — Markdown+TOML parser, dependency graph, Git trailer resolution (`ready`, `board`, `show`, `lint`).
2. `CORE-GATE-RUNNER` — Repo gate runner (`gate`) with `{{base}}` expansion and structured JSON report.
3. `CORE-ATOMIC-FINISH` — Atomic `finish` supporting `merge` (solo) and `pr` (team) modes.
4. `CORE-METRICS-LEDGER` — Append-only JSONL delivery ledger + `git show --numstat` prod/test split + `stats`.
5. `CLI-MCP-SERVER` — Synchronous JSON-RPC `stdio` MCP server (`kalibr mcp`).
6. `ADAPTER-PASEO-PLUGIN` — Thin Paseo plugin (Work Items board, New Workspace field, `@` composer attachment, `Finish` button, Stats view).

## License

Apache-2.0
