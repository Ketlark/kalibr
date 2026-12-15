<div align="center">

# kalibr

**A Git-native, model-agnostic delivery engine for AI coding agents.**

Work items in Markdown. Delivery proved by Git trailers. Quality enforced by your own gate.<br>
One small synchronous Rust binary, with a stable JSON contract that any agent, IDE or CI can drive.

[![CI](https://github.com/Ketlark/kalibr/actions/workflows/ci.yml/badge.svg)](https://github.com/Ketlark/kalibr/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](#license)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](Cargo.toml)
[![Status: beta](https://img.shields.io/badge/status-beta-blue.svg)](#status)
[![JSON schema v1](https://img.shields.io/badge/json-schema__version%201-green.svg)](docs/architecture.md#4-json-wire-contract---json)

[Why](#why-kalibr) · [Status](#status) · [Install](#install) · [Quickstart](#quickstart) · [Concepts](#core-concepts) · [CLI](#cli-reference) · [For AI agents](#for-ai-agents) · [Architecture](#architecture) · [Contributing](#contributing)

</div>

---

## Why kalibr

Coding agents are getting better fast. Heavy, prescriptive harnesses (prompt scaffolding, bash allowlists, babysitting hooks) age badly and turn into cages. What keeps its value is the thin layer around **outcomes**:

- *What should be built next, and is it unblocked?*
- *Did it pass the repository's own quality gate?*
- *Was it reviewed by a different model family?*
- *Was it actually delivered, and how did each model perform?*

kalibr owns exactly that layer, and nothing else:

| Principle | What it means in practice |
| --- | --- |
| **Git is the only source of truth** | The backlog is Markdown + TOML in your repo. "Delivered" means a commit reachable from `HEAD` carries `Work-Item: <ID>`. No database, no lock registry, no SaaS. |
| **Model-agnostic, zero LLM coupling** | kalibr never calls an LLM, never stores API keys, never parses provider-private transcripts (`~/.claude`, `~/.codex`, …). Claude Code, Codex, Gemini, Cursor, Zed or a human all drive it the same way. |
| **Your gate, not ours** | The quality gate is whatever shell command your repo declares in `.delivery.toml`. kalibr runs it deterministically and reports a structured result. |
| **Stable machine contract** | Every command supports `--json` and returns a single versioned envelope (`schema_version: 1`). Adapters stay thin and never reimplement logic. |
| **Outcomes over babysitting** | No pre-execution sandboxing or prompt policing. Isolation belongs to worktrees and the OS; quality belongs to gates and cross-family review. |

## Status

> [!NOTE]
> kalibr is **beta** (`0.1.0`) and is built by dogfooding: its own backlog lives in [`docs/work-items/`](docs/work-items/), and every shipped feature below was delivered through it.

| Command / surface | Purpose | State |
| --- | --- | --- |
| Prebuilt installers (`REL-DIST`) | Shell (`kalibr-installer.sh`), PowerShell (`kalibr-installer.ps1`), SHA-256 checksums, and standalone `kalibr-update` | ✅ available |
| `kalibr init [--agents]` | Scaffold `.delivery.toml` (auto-detecting `base_branch` and `[gate]`), `<work_items_dir>`, and optionally the workflow block in `AGENTS.md` | ✅ available |
| `kalibr config` | Print the parsed delivery contract | ✅ available |
| `kalibr new <ID> --title <t>` | Scaffold a new work item under `<work_items_dir>` | ✅ available |
| `kalibr ready` | List unblocked open work items | ✅ available |
| `kalibr board` | Full board: ready, blocked, delivered, dependency cycles | ✅ available |
| `kalibr show <ID>` | One work item with metadata and body | ✅ available |
| `kalibr gate [--base <ref>]` | Run the repository quality gate | ✅ available |
| `kalibr review record\|status` | Deterministic cross-family review state machine | ✅ available |
| `kalibr finish <ID> -m <msg>` | Atomic close of an uncommitted implementation: gate, review check, then **one commit** (implementation + item removal + trailer), then fast-forward the base (`merge`) or push the branch (`pr`) | ✅ available |
| `kalibr check [--since <ref>]` | Read-only repository, backlog, Git hygiene, and `--since` delivery audit linter | ✅ available |
| `kalibr update [--check]` | Check Git release tags and run the installed `kalibr-update` updater (with optional 24h consent prompt) | ✅ available |
| `kalibr mcp` | Synchronous JSON-RPC stdio MCP server: the delivery loop, stats, and retro as 10 tools | ✅ available |
| `kalibr stats [--days N]` | Per-model, per-lane, and per-reviewer delivery metrics from Git trailers and `--numstat` | ✅ available |
| `kalibr retro [--days N]` | Evidence-based steering signals (model × lane matrix with revert/rework counts, reviewer effectiveness, tooling-share alert) from Git delivery history | ✅ available |
| Paseo plugin | Finish panel (preview, then one-commit delivery) plus kalibr tools and workflow instructions for agents, in [`adapters/paseo/`](adapters/paseo/) (install from a checkout: `paseo plugin install <path>/adapters/paseo`) | ✅ available (smoke-tested on Paseo 0.21.2, see its README) |

## Install

Requires Git on `PATH`.

### Prebuilt binaries (recommended)

**macOS & Linux (shell):**

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Ketlark/kalibr/releases/latest/download/kalibr-installer.sh | sh
```

**Windows (PowerShell):**

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/Ketlark/kalibr/releases/latest/download/kalibr-installer.ps1 | iex"
```

The installer places `kalibr` and the standalone updater `kalibr-update` into `$CARGO_HOME/bin` (default `~/.cargo/bin` on Unix, `%USERPROFILE%\.cargo\bin` on Windows) and records an install receipt so you can upgrade later with `kalibr-update` (pass `--prerelease` or `--tag <tag>` for release candidates). To install a specific release or release candidate, replace `latest/download` with `download/<tag>` (for example `releases/download/v0.1.0-rc.1/kalibr-installer.sh`).

### From source (`cargo install`)

Requires Rust **1.88+** and Git on `PATH`:

```sh
# From GitHub
cargo install --git https://github.com/Ketlark/kalibr kalibr

# From a local checkout
git clone https://github.com/Ketlark/kalibr && cd kalibr
cargo install --path crates/cli
```

### Uninstall

If installed via the prebuilt installer, remove the binaries and the install receipt:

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

If installed via `cargo install`:

```sh
cargo uninstall kalibr
```

## Quickstart

1. **Install** using the [prebuilt installer](#prebuilt-binaries-recommended) (or `cargo install`).
2. **Initialize** the repository contract, work-items directory, and `AGENTS.md`:

```sh
cd your-repo
kalibr init --agents             # detects base_branch & [gate], creates .delivery.toml and docs/work-items/, updates AGENTS.md
```

If no known manifest is found (Cargo, npm/pnpm/yarn/bun, Go, pytest), `[gate]` is left commented out in `.delivery.toml`: set `command` yourself before running `kalibr gate`.

3. **Create a work item** and commit the initial delivery contract and backlog:

```sh
kalibr new API-PAGINATION --title "Cursor-based pagination on /v1/orders" --lane api --rank 10
# Edit docs/work-items/API-PAGINATION.md to fill in acceptance criteria, then commit setup:
git add -A && git commit -m "chore: add delivery contract and API-PAGINATION"
```

4. **Implement without committing** on a dedicated branch, and verify the gate:

```sh
kalibr ready                     # pick unblocked work
kalibr show API-PAGINATION       # read the spec
git switch -c api-pagination     # implement on a branch, never on the base
# ... implement, but do NOT commit: finish commits for you ...
kalibr gate                      # run the repo gate (human mode streams output)
```

5. **Record cross-family review** (when `[review].required_on` matches changed paths):

```sh
kalibr review record API-PAGINATION \
  --impl claude-opus --reviewer gpt-5 --verdict accept
```

6. **Deliver in one commit**:

```sh
# Preview, then deliver: gate, review check, then ONE commit holding the implementation,
# the removal of the item and the trailer, fast-forwarded onto main (or pushed in pr mode)
kalibr finish API-PAGINATION -m "feat(api): cursor pagination on orders" --dry-run
kalibr finish API-PAGINATION -m "feat(api): cursor pagination on orders"
kalibr board                     # API-PAGINATION now appears under DELIVERED
```

## Core concepts

### Work items

One Markdown file per item, at `<work_items_dir>/<ID>.md`, with a `+++` TOML frontmatter block:

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `id` | string | yes | Must equal the filename stem. Unique. |
| `title` | string | yes | |
| `priority` | `p0` \| `p1` \| `p2` \| `later` \| `waiting` | yes | Board order: priority, then `rank`, then `id`. |
| `rank` | unsigned integer (`0`–`4294967295`) | no (`0`) | Lower comes first within a priority. |
| `lane` | string | no (`"feature"`) | Free-form stream (`core`, `cli`, `adapter`, …). |
| `depends_on` | list of IDs | no | Dependency graph. |
| `source` | list of strings | no | Pointers to specs, ADRs, issues. |

The body is free-form Markdown: context, acceptance criteria, objective metrics.

### Delivered, ready, blocked

- **Delivered**: a commit reachable from `HEAD` carries the trailer `<trailer>: <ID>` (default `Work-Item`). The delivery commit also removes the item file.
- **Ready**: an open item (file present) whose every dependency is delivered *and* no longer open.
- **Blocked**: anything else, with `unmet_dependencies` listing the reasons. Unknown IDs count as unmet. A reopened item (file present again despite an old trailer) is open and keeps its dependents blocked.
- **Cycles** are reported on the board and never crash a command.

### The gate

`[gate].command` runs from the repository root through `sh -c` (`cmd /S /C` on Windows).

- `{{base}}` expands to `--base` or `base_branch`. Because it is interpolated into a shell command, it must be non-empty, must not start with `-` or `~`, and may only contain `[A-Za-z0-9._/@~-]` (so `origin/main` and `HEAD~1` work).
- Inherited `GIT_*` repository-selection and config-override variables are removed, so hooks and worktrees cannot redirect Git calls made by the gate.
- **Human mode** inherits stdio and prints a one-line summary on stderr.
- **`--json` mode** captures bounded 16 KiB stdout/stderr tails, never leaks child output to stdout, and reports `exit_code` and `duration_ms`. `*_truncated: true` means the tail may be incomplete.
- A failing gate is a *result*, not a kalibr error: `ok: true`, `passed: false`. kalibr exits with the gate's own exit code; if the gate was killed by a signal (`exit_code: null`) or returned a code outside `1..=255`, it exits with `1`.

### `.delivery.toml`

```toml
work_items_dir = "docs/work-items"      # relative, must stay inside the repository
trailer        = "Work-Item"            # Git trailer token: [A-Za-z0-9][A-Za-z0-9-]*
base_branch    = "main"
finish_mode    = "merge"                # "merge" (solo, local) | "pr" (team, remote)
# metrics_file is still accepted for v1 compatibility but unused (stats read Git trailers + numstat)

[gate]
command = "cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace -- --include-ignored"

[review]
cross_family = true                     # reviewer should come from another model family
required_on  = ["crates/core/**"]       # paths where cross-family review is mandatory
```

## CLI reference

```text
kalibr [--repo <PATH>] [--json] <COMMAND>

  init [--force] [--agents]
                          Scaffold .delivery.toml and the work-items directory (and AGENTS.md with --agents)
  config                  Print the parsed delivery contract
  new <ID> --title <T> [--priority <P>] [--rank <N>] [--lane <L>] [--depends-on <ID>...]
                          Scaffold a new work item under <work_items_dir>
  ready                   Open items whose dependencies are all delivered
  board                   All open items, delivered IDs and dependency cycles
  show <ID>               One open work item
  gate [--base <REF>]     Run the repository quality gate
  check [--since <REF>]   Lint the repository contract, backlog, Git hygiene, and optional `--since` delivery history (read-only)
  review record <ID> --impl <MODEL> [--impl-thinking <LEVEL>] --reviewer <MODEL> [--reviewer-thinking <LEVEL>] --verdict <V> [--rounds <N>] [--summary <S>] [--base <REF>]
                          Record a review receipt bound to the current diff
  review status <ID> [--base <REF>]
                          Evaluate the review policy for the current diff
  finish <ID> -m <MSG> [-m <BODY>]... [--dry-run]
                          Atomic close: gate, review check, one commit (uncommitted work + item removal + trailer), merge or push
  stats [--days <N>]      Delivery metrics (by model, lane, reviewer) from Git trailers and numstat (default 14 days)
  retro [--days <N>]      Delivery steering signals (model x lane matrix, reviewer effectiveness, tooling alert) (default 30 days)
  update [--check]        Check for updates or run the installed updater
  mcp                     Serve the delivery loop as MCP tools over stdio (see `For AI agents`)
```

For `ready`, `board` and `show`, `--repo` must point at the top level of a Git worktree (linked worktrees are supported).

### JSON envelope

Every `--json` invocation prints exactly one JSON object on stdout, including command-line usage errors (`--help` and `--version` keep their plain-text output; `kalibr mcp` speaks JSON-RPC on stdout instead):

```jsonc
// success
{ "schema_version": 1, "ok": true,  "data": { /* command payload */ } }
// failure
{ "schema_version": 1, "ok": false, "error": "human-readable message" }
```

Example, `kalibr --json gate`:

```json
{
  "schema_version": 1,
  "ok": true,
  "data": {
    "command": "cargo test --workspace",
    "base": "main",
    "passed": true,
    "exit_code": 0,
    "duration_ms": 4365,
    "stdout_tail": "…",
    "stderr_tail": "…",
    "stdout_truncated": false,
    "stderr_truncated": false
  }
}
```

| Command | `data` payload |
| --- | --- |
| `ready` | `{ "items": [WorkItem] }` |
| `board` | `{ "items": [WorkItem], "delivered": [ID], "cycles": [[ID]] }` |
| `show` | `WorkItem` = `{ meta, body, path, state, unmet_dependencies }` |
| `gate` | `GateReport` (above) |
| `config` | the parsed `.delivery.toml` |
| `check` | `{ ok, errors, warnings, findings: [{ code, severity, subject, message, fix_hint }] }` |
| `review record`, `review status` | `{ work_item, base, merge_base, fingerprint, changed_paths, matched_paths, status, receipt }` |
| `finish` | `{ work_item, mode, dry_run, success, steps: [{ step, status, detail }], failed_step, reason, review_status, message, recovery_hint, gate, commit, integration, commit_paths }` |
| `stats` | `{ window: { days, since_unix, until_unix }, deliveries, by_model, by_model_thinking, by_lane, by_reviewer, by_reviewer_thinking }` |
| `retro` | `{ window: { days, since_unix, until_unix }, deliveries, insufficient_data, tooling_deliveries, tooling_share, matrix, reviewers, alerts }` |

Full field-level contract: [`docs/architecture.md`](docs/architecture.md).

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success (gate passed) |
| `1` | kalibr error: config, Git, validation, I/O (`ok: false` envelope); also a failed stdout write (stderr diagnostic, stdout empty or truncated). For `check`, `1` also means error findings were reported (`ok: true`, `data.ok: false`); for `finish`, that a step failed (`ok: true`, `data.success: false`, see `data.reason`) |
| `1–255` | `gate` only: the gate command's own exit code (`ok: true`, `passed: false`); `1` when it has none |
| `2` | Command-line usage error from the argument parser: with `--json`, an `ok: false` envelope on stdout; without it, a diagnostic on stderr. For `gate`, `2` can also be the gate command's own exit code (`ok: true`, `passed: false`), so the exit code alone is ambiguous |

## For AI agents

kalibr is designed to be driven by coding agents. If you are one, this section is your contract.

**Detect.** A repository uses kalibr if it contains `.delivery.toml` at its root.

**Loop.**

1. `kalibr config --json` → note `data.base_branch`, `data.trailer`, `data.work_items_dir` and `data.review`. Then `kalibr check --json` → if `data.ok` is `false`, report the `error` findings (with their `fix_hint`) before starting any work.
2. `kalibr ready --json` → if `data.items` is empty, stop: run `kalibr board --json` to tell an empty backlog (`items: []`) from a blocked one (`unmet_dependencies`, `cycles`) and report it. Otherwise take `data.items[0]`; items are already sorted by priority, rank and id.
3. `kalibr show <ID> --json` → read `data.body` for the acceptance criteria.
4. Work in an isolated Git worktree branched from `base_branch`. Never implement on the base branch directly.
5. `kalibr gate --json` → iterate until `data.passed == true`. Read `data.stderr_tail` / `data.stdout_tail` on failure.
6. `kalibr review status <ID> --json` → if `data.status` is `not_required`, continue. Otherwise get a review of the diff (from **another model family** when `review.cross_family` is `true`), record it with `kalibr review record <ID> --impl <your model> --reviewer <reviewer model> --verdict <verdict> --json`, and act on `data.status`:
   - `approved`: continue;
   - `blocked` after `fix_before_merge`: fix, re-run the gate, and request review again;
   - `blocked` after `block`: stop and escalate to a human;
   - `stale`: the diff changed after the review; review again;
   - `same_family_violation` or `unknown_family`: get the review from a recognised, different model family.
7. Implement, **do not commit**, then close with `kalibr finish <ID> -m "<type>(<scope>): <subject>" --json` (`--dry-run` first: `data.commit_paths` lists exactly what the commit will change). It runs the gate and the review check on your uncommitted working tree, then makes **one** commit holding the implementation, the removal of the item and the trailer, and fast-forwards the base (`merge`) or pushes the branch (`pr`), using plain `git add -A`, `rm`, `commit`, `merge --ff-only`, `update-ref` and `push`. It refuses states `git add -A` cannot commit faithfully (unmerged paths, `assume-unchanged`/`skip-worktree` entries, a path staged differently from the working tree, an edited or untracked work-item file, uncommitted changes on the base branch): read `data.reason` and fix it. If `data.success` is `false`, read `data.reason`, `data.message` and `data.recovery_hint`: fix and re-run. If `integrate` failed, nothing is rolled back: the delivery commit stays on your branch and the hint gives the exact commands to finish it by hand or undo it (`git reset -q --mixed <old HEAD> && git checkout -- <item>`, which keeps your changes in the working tree). Never close by hand otherwise.

**Parse rules.**

- Never decide from the exit code alone (a gate can itself exit `2`). First try to parse stdout as one complete JSON envelope.
- If it parses, branch on `ok`: on `false`, surface `error` verbatim (usage errors under `--json` are `ok: false` with exit `2`). For `gate`, `ok: true` only means the gate *ran*; success is `data.passed`.
- If stdout is empty or not a complete JSON object, treat it as a usage or output failure and read stderr. This includes a failed stdout write (closed pipe, full disk): exit `1` with a stderr diagnostic, and stdout may be empty or hold a truncated envelope.
- Ignore unknown fields: new keys may be added within `schema_version: 1`; breaking changes bump the version.
- Human-mode output is for people and is not stable. Always use `--json`.

**Drop-in resources.**

- [`adapters/skill/SKILL.md`](adapters/skill/SKILL.md): optional portable skill describing the delivery loop for any agent harness (authoritative channels are `AGENTS.md` via `kalibr init --agents` and `kalibr mcp`).
- [`AGENTS.md`](AGENTS.md): invariants and style rules for agents contributing to kalibr itself.
- `kalibr mcp`: the same operations as MCP tools, see below.

### MCP server

`kalibr mcp` is a synchronous stdio [MCP](https://modelcontextprotocol.io) server (newline-delimited JSON-RPC 2.0, no network, no async runtime). It serves the repository given by `--repo` (default: the directory the host starts it in) and exposes the delivery loop as tools, so an agent never has to shell out:

| Tool | Same payload as | Use |
| --- | --- | --- |
| `list_ready_items` | `ready --json` | pick the next item |
| `board` | `board --json` | the whole backlog |
| `show_item {id}` | `show --json` | read the spec before implementing |
| `check` | `check --json` | lint the contract and backlog |
| `run_gate {base?}` | `gate --json` | verify your work (output captured) |
| `review_status {id, base?}` | `review status --json` | is a cross-family review still needed? |
| `review_record {id, impl_model, impl_thinking?, reviewer_model, reviewer_thinking?, verdict, rounds?, summary?, base?}` | `review record --json` | record the reviewer's verdict |
| `finish_item {id, message, dry_run?}` | `finish --json` | deliver; normally called by the host/orchestrator, not the implementing agent (`dry_run` previews `commit_paths`) |
| `delivery_stats {days?}` | `stats --json` | empirical delivery stats from Git trailers and numstat (read-only) |
| `delivery_retro {days?}` | `retro --json` | evidence-based steering signals from Git delivery history (read-only) |

Every result carries the command's `data` as `structuredContent` (and the same JSON as a text block). A failure is a result with `isError: true` and never ends the session: a failing gate or a failed `finish` step returns its report (with `recovery_hint`), any other error returns the CLI's `ok: false` envelope. Configure it in your host:

```sh
# Claude Code (--scope project writes .mcp.json, shared with the team)
claude mcp add --scope project kalibr -- kalibr mcp
```

```toml
# Codex: ~/.codex/config.toml
[mcp_servers.kalibr]
command = "kalibr"
args = ["mcp"]
```

```json
// Paseo and any host taking a command + args (e.g. .mcp.json)
{ "mcpServers": { "kalibr": { "command": "kalibr", "args": ["mcp"] } } }
```

If the host does not start the server inside the repository, pass it: `"args": ["--repo", "/path/to/repo", "mcp"]`. See [`docs/architecture.md`](docs/architecture.md#mcp-server-kalibr-mcp) for the protocol details.

## Architecture

```text
            Git repository
  ┌──────────────────────────────────────┐
  │ .delivery.toml   docs/work-items/*.md │
  │ commits with `Work-Item: <ID>`        │
  └───────────────────┬──────────────────┘
                      │ files + git CLI (synchronous)
          ┌───────────▼───────────┐
          │      kalibr-core      │  config · work items · dependency graph
          │   (pure Rust library) │  trailers · gate runner · review · metrics
          └───┬───────┬───────┬───┘  0 LLM calls · 0 API keys · 0 UI
              ▼       ▼       ▼
           CLI      MCP     adapters/
        (--json)  (stdio)   paseo · skill
```

- **`crates/core`** (`kalibr-core`): synchronous library with no async runtime, no network and no formatting. Typed errors, no `unwrap`/`expect`, no `unsafe`.
- **`crates/cli`** (`kalibr`): thin binary, either human output or the JSON envelope.
- **`adapters/`**: UI integrations that only shell out to `kalibr … --json`.

Design boundaries, wire contract and non-goals: [`docs/architecture.md`](docs/architecture.md).

## Roadmap

The roadmap *is* the backlog: run `kalibr board` in this repository for the live, dependency-resolved view. The broad path is:

1. **Evidence** (`0.2.0`): Git-native delivery metrics and steering signals from trailers and `--numstat` (`kalibr stats` and `kalibr retro`, shipped).
2. **Reach**: polish the Paseo plugin after its first live run (`ADAPTER-PASEO-POLISH`); the plugin and the stdio MCP server already ship.

## Contributing

Contributions are welcome, from humans and agents alike.

1. Read [`AGENTS.md`](AGENTS.md) (invariants and Rust style) and [`docs/architecture.md`](docs/architecture.md) (contracts).
2. Pick or propose a work item in [`docs/work-items/`](docs/work-items/).
3. Keep the gate green:

   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace -- --include-ignored
   ```

   Plain `cargo test --workspace` runs the fast tier only (scenarios marked `#[ignore = "slow"]` are skipped).

4. Use [Conventional Commits](https://www.conventionalcommits.org/). A delivery commit removes the work-item file and carries `Work-Item: <ID>` (this repository's configured trailer).

Tests that touch Git run in isolated temporary repositories and never mutate your checkout.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
