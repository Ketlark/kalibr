<div align="center">

# kalibr

**A Git-native, model-agnostic delivery engine for AI coding agents.**

Work items in Markdown. Delivery proved by Git trailers. Quality enforced by your own gate.<br>
One small synchronous Rust binary, with a versioned JSON contract that any agent, IDE or CI can drive.

[![CI](https://github.com/Ketlark/kalibr/actions/workflows/ci.yml/badge.svg)](https://github.com/Ketlark/kalibr/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](#license)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](Cargo.toml)
[![Release v0.2.3](https://img.shields.io/badge/release-v0.2.3-blue.svg)](CHANGELOG.md)
[![JSON schema v2](https://img.shields.io/badge/json-schema__version%202-green.svg)](docs/architecture.md#4-json-wire-contract---json)

[Status](#status) · [Why](#why-kalibr) · [Features](#features) · [Install](#install) · [Quickstart](#quickstart) · [Documentation](#documentation) · [Contributing](#contributing)

</div>

---

## Status

kalibr is **experimental** until 1.0. Any release may change the work-item format, `.delivery.toml` or the JSON output, patch releases included ([SemVer §4](https://semver.org/spec/v2.0.0.html#spec-item-4)). Every such change is listed in the [CHANGELOG](CHANGELOG.md) with an entry that starts with **BREAKING**. Read it before you upgrade.

## Why kalibr

Coding agents are getting better fast. Heavy, prescriptive harnesses (prompt scaffolding, bash allowlists, babysitting hooks) age badly and turn into cages. What keeps its value is the thin layer around **outcomes**: *which items are eligible now, and what evidence comes with their delivery? Did it pass the repo's own quality gate? Was it reviewed by a different model family? Was it actually delivered, and how did each model perform?* kalibr owns exactly that layer (and is built by dogfooding its own backlog in [`docs/work-items/`](docs/work-items/)):

| Principle | What it means in practice |
| --- | --- |
| **Git is the only source of truth** | The backlog is Markdown + TOML in your repo. "Delivered" means a commit reachable from `HEAD` carries `Work-Item: <ID>`. No database, no lock registry, no SaaS. |
| **Model-agnostic, zero LLM coupling** | kalibr never calls an LLM, never stores API keys, never parses provider-private transcripts (`~/.claude`, `~/.codex`, …). Claude Code, Codex, Gemini, Cursor, Zed or a human all drive it the same way. |
| **Your gate, not ours** | The quality gate is whatever shell command your repo declares in `.delivery.toml`. kalibr runs it deterministically and reports a structured result. |
| **One machine contract** | Every command supports `--json` and returns a single versioned envelope (`schema_version: 2`). Adapters stay thin and never reimplement logic. |
| **Outcomes over babysitting** | No pre-execution sandboxing or prompt policing. Isolation belongs to worktrees and the OS; quality belongs to gates and cross-family review. |

## Features

- **Plan**: `kalibr init [--agents]`, `config`, `new`, `ready`, `board`, `show` — Markdown + TOML work items, dependency graph, cycle detection, and idempotent `AGENTS.md` setup.
- **Gate**: `kalibr gate [--base <ref>]` — deterministic execution of your repo's shell gate with `{{base}}` substitution, `GIT_*` scrubbing, streaming human output, and bounded 16 KiB JSON tails.
- **Review**: `kalibr review record|status` — content-addressed working-tree fingerprints, cross-family policy checks, round history, issue categories, and thinking levels.
- **Deliver**: `kalibr finish <ID> -m <msg> [--dry-run]`, `check [--since <ref>]` — single-commit atomic close (uncommitted work + item removal + Git trailers), fast-forward (`merge`) or push (`pr`), plus read-only contract/backlog/history linting.
- **Measure**: `kalibr stats [--days N]`, `retro [--days N]` — per-model, per-lane, and per-reviewer delivery metrics plus facts (revert/rework counts, review rounds per reviewer) from Git trailers and `--numstat`.
- **Integrations & updates**: synchronous stdio MCP server (`kalibr mcp`, 10 tools), Paseo plugin ([`adapters/paseo/`](adapters/paseo/) — Finish panel + agent tools/instructions, smoke-tested on Paseo 0.21.2), prebuilt installers with SHA-256 checksums, standalone `kalibr-update`, and `kalibr update [--check]` (with optional 24 h consent notice).

## Out of scope

kalibr sits next to your tracker; it is not one. It has no status workflow, assignment, estimates, due dates, sprints, comments or planning views. A priority (`p0`-`p3`) only orders ready work, and `kalibr board` stays the dependency and cycle projection of the backlog. It does not route or recommend models, run reviewers or agents, call forge APIs or meter tokens. It records and exports facts; repositories and hosts decide.

## Install

Requires Git on `PATH`.

### Prebuilt binaries (recommended)

```sh
# macOS & Linux
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Ketlark/kalibr/releases/latest/download/kalibr-installer.sh | sh
```

```powershell
# Windows (PowerShell)
powershell -ExecutionPolicy Bypass -c "irm https://github.com/Ketlark/kalibr/releases/latest/download/kalibr-installer.ps1 | iex"
```

Installs `kalibr` and `kalibr-update` into `$CARGO_HOME/bin` (default `~/.cargo/bin` on Unix, `%USERPROFILE%\.cargo\bin` on Windows) with an install receipt; upgrade later with `kalibr-update` (pass `--prerelease` or `--tag <tag>` for release candidates). For a specific tag, replace `latest/download` with `download/<tag>` (e.g. `releases/download/v0.2.0/kalibr-installer.sh`).

### From source (`cargo install`)

Requires Rust **1.88+** and Git on `PATH`:

```sh
cargo install --git https://github.com/Ketlark/kalibr kalibr
# or from a local checkout:
git clone https://github.com/Ketlark/kalibr && cd kalibr && cargo install --path crates/cli
```

<details>
<summary>Uninstall</summary>

Prebuilt installer (removes binaries and install receipt):

```sh
# macOS / Linux
rm -f "${CARGO_HOME:-$HOME/.cargo}/bin/kalibr" "${CARGO_HOME:-$HOME/.cargo}/bin/kalibr-update"
rm -rf "${XDG_CONFIG_HOME:-$HOME/.config}/kalibr"
```

```powershell
# Windows (PowerShell)
$binDir = if ($env:CARGO_HOME) { "$env:CARGO_HOME\bin" } else { "$HOME\.cargo\bin" }
Remove-Item -Force -ErrorAction SilentlyContinue "$binDir\kalibr.exe", "$binDir\kalibr-update.exe"
$receiptDir = if ($env:XDG_CONFIG_HOME) { "$env:XDG_CONFIG_HOME\kalibr" } else { "$env:LOCALAPPDATA\kalibr" }
Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $receiptDir
```

`cargo install`: `cargo uninstall kalibr`.

</details>

## Quickstart

```sh
# 1. Initialize .delivery.toml (auto-detects base_branch & [gate]), docs/work-items/, and AGENTS.md
cd your-repo
kalibr init --agents             # if no Cargo/npm/pnpm/yarn/bun/Go/pytest manifest is found, set [gate].command manually

# 2. Create a work item, fill in acceptance criteria, and commit setup
kalibr new API-PAGINATION --title "Cursor-based pagination on /v1/orders" --lane api --rank 10
git add -A && git commit -m "chore: add delivery contract and API-PAGINATION"

# 3. Pick ready work, implement on a branch WITHOUT committing, and run the gate
kalibr ready && kalibr show API-PAGINATION
git switch -c api-pagination     # never implement on base_branch
# ... implement, do NOT commit: finish commits for you ...
kalibr gate

# 4. Review: `kalibr review status API-PAGINATION`, then the rule in `kalibr config --json` (`data.workflow`)
kalibr review record API-PAGINATION --impl claude-opus --reviewer gpt-5 --verdict accept

# 5. Preview, then deliver in one commit (implementation + item removal + trailer, fast-forwarded or pushed)
kalibr finish API-PAGINATION -m "feat(api): cursor pagination on orders" --dry-run
kalibr finish API-PAGINATION -m "feat(api): cursor pagination on orders"
kalibr board                     # API-PAGINATION now appears under DELIVERED
```

## Architecture

`kalibr` splits into **`crates/core`** (`kalibr-core`, synchronous pure Rust library with typed errors, no async runtime, no network, no `unwrap`/`expect`/`unsafe`), **`crates/cli`** (`kalibr`, thin binary serving human output, `--json`, and stdio `mcp`), and **`adapters/`** (thin integrations — `paseo`, `skill` — that only shell out to `kalibr … --json`). See [`docs/architecture.md`](docs/architecture.md) for design boundaries, executable invariants, wire contracts, and non-goals.

## Documentation

- [`docs/concepts.md`](docs/concepts.md) — work items, delivery states, the quality gate, and `.delivery.toml`.
- [`docs/cli.md`](docs/cli.md) — full command reference, `--json` envelope, and exit codes.
- [`docs/agents.md`](docs/agents.md) — AI agent loop, parse rules, MCP server setup (Claude Code, Codex, Paseo), and the Paseo plugin.
- [`docs/architecture.md`](docs/architecture.md) — design boundaries, field-level JSON/MCP contracts, and distribution mechanics.
- [`docs/testing-strategy.md`](docs/testing-strategy.md) — test tiers, budgets, and mutation strategy.
- [`ROADMAP.md`](ROADMAP.md) — shipped releases, open backlog, and future direction (`kalibr board` for live state).
- [`CHANGELOG.md`](CHANGELOG.md) — release history.

## Contributing

Contributions are welcome from humans and agents alike. Read [`AGENTS.md`](AGENTS.md) and [`docs/architecture.md`](docs/architecture.md), pick or propose a work item in [`docs/work-items/`](docs/work-items/), use [Conventional Commits](https://www.conventionalcommits.org/) (a delivery commit removes the item file and carries `Work-Item: <ID>`), and keep the gate green:

```sh
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace -- --include-ignored
```

Plain `cargo test --workspace` runs the fast tier only (skipping `#[ignore = "slow"]`). Tests that touch Git run in isolated temporary repositories and never mutate your checkout.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
