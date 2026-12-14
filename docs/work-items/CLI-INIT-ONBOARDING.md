+++
id = "CLI-INIT-ONBOARDING"
title = "A repository is delivery-ready after `kalibr init`: detected base and gate, agent section, `kalibr new`"
priority = "p1"
rank = 30
lane = "cli"
depends_on = []
source = ["crates/core/src/config.rs", "V1 plan (Neon + Astra advisory, 2026-12-14)"]
+++

A first-hour user hits three walls: `init` hardcodes `base_branch = "main"`, leaves `[gate]` commented although `finish` refuses to run without it, and work items must be hand-written with TOML frontmatter. Agents get no instruction at all.

## Scope
- **Base branch detection** (pure function over Git facts gathered by the `git/` kernel): the branch `refs/remotes/origin/HEAD` points to, else a local `main`, else a local `master`, else the current branch, else `main`.
- **Gate detection** (pure function over file presence and contents, in `kalibr-core`): `Cargo.toml` → `cargo test`; `package.json` **with a `test` script** → `npm test` / `pnpm test` / `yarn test` / `bun test` by lockfile; `go.mod` → `go test ./...`; `pyproject.toml` with a `[tool.pytest` table → `pytest`. A detected gate is written **active**; otherwise the template keeps `[gate]` commented.
- **Next steps**: human `init` output ends with what is still missing to deliver (no gate detected → how to set one; then `kalibr new`, `kalibr ready`). `init --json` gains additive keys for the detected base branch and gate (document in `docs/architecture.md`, pin in `contracts.rs`).
- **`kalibr init --agents`**: write a short kalibr section (≤ 10 lines: pick with `kalibr ready`, implement on a branch without committing, record the cross-family review, the host runs `kalibr finish`) into `AGENTS.md` between `<!-- kalibr:start -->` / `<!-- kalibr:end -->` markers. Idempotent: a rerun replaces the section and nothing else; creates the file when missing.
- **`kalibr new <ID> --title <t> [--priority p0|p1|p2|later|waiting] [--rank N] [--lane <l>] [--depends-on <ID>...]`**: scaffold `<work_items_dir>/<ID>.md` with frontmatter serialized by the TOML writer (never string concatenation), refusing an existing file, an invalid ID and a title containing a line break (see `CORE-FRONTMATTER-DELIMITER`). The result must round-trip through `parse_work_item`. `--json` returns the same `WorkItem` shape as `show`.
- Drop `metrics_file` from the generated template (the key stays accepted) until `CORE-METRICS-LEDGER` exists.

## Non-goals
- No interactive wizard, no network access, no framework-specific gate tuning beyond the list above.
- No skill installation; `adapters/skill/SKILL.md` stays optional documentation.

## Acceptance criteria
- Exhaustive unit matrices for base and gate detection in `crates/core/src/`; one CLI test per new command path (wiring, exit code, envelope shape).
- In a fresh Cargo repository: `kalibr init && kalibr new FEAT-A --title "…"` then an implementation and `kalibr finish` deliver without editing `.delivery.toml` by hand.
- `init --agents` run twice produces a byte-identical `AGENTS.md`.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
