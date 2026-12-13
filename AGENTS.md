# kalibr — Agent Guidelines

`kalibr` is a Git-native, model-agnostic delivery engine written in Rust: one static binary exposing a CLI (`--json`) and a synchronous `stdio` MCP server, plus thin UI adapters (`adapters/paseo/`, `adapters/skill/`).

## Core invariants (never break these)
1. **Single source of truth = Git + files.** Backlog lives in Markdown+TOML files (`work_items_dir`); "delivered" is proved only by Git trailers (`<trailer>: <ID>`) reachable from `HEAD`. Never introduce a parallel lock registry or state database for delivery status.
2. **Zero LLM / transcript coupling.** `kalibr-core` and `kalibr` never call LLM APIs, never store API keys, and never parse provider-private transcripts (`~/.claude`, `~/.codex`, `~/.omp`, etc.). Telemetry comes strictly from delivery outcomes and `git show --numstat`.
3. **Thin adapters, zero duplicated logic.** `adapters/paseo/` and any future UI adapter only invoke the `kalibr` binary with `--json` and render UI / call host lifecycle APIs. Never reimplement parsing, dependency graphs, gate execution or Git logic in TypeScript.
4. **Stable versioned JSON contract.** Every `--json` response uses `Envelope<T>` (`schema_version = 1`). Never break existing JSON keys without bumping or documenting the contract in `docs/architecture.md`.
5. **No pre-tool harness bloat.** This tool governs *outcomes* (work items, deterministic gates, cross-family review records, atomic finish, Git metrics) — never pre-execution bash allowlists or prompt babysitting.

## Rust style rules
- **Synchronous by default.** Do not add `tokio`, `async-std`, or async runtimes unless a work item explicitly proves a blocking need. Git CLI calls and line-by-line `stdio` MCP are synchronous.
- **Owned types over lifetime gymnastics.** Prefer `String`, `PathBuf`, `Vec<T>` over complex explicit lifetimes. Readability and refactorability beat micro-allocations.
- **Small dependency budget.** Avoid heavy transitive crates. Every new dependency in `Cargo.toml` must be justified.
- **Strict compiler gate.** Workspace lints deny `unsafe_code`, `clippy::all`, `clippy::unwrap_used`, `clippy::expect_used`, and `clippy::print_stdout`. Use `output.rs` in the CLI and explicit `Result` propagation everywhere.
- **No single-implementation traits** unless required to inject a test seam cleanly.
- **Explicit state machines in `kalibr-core`.** Model multi-step workflows (review eligibility, finish lifecycle, check findings) as typed enums/structs in `kalibr-core`, never ad-hoc CLI flags or scattered booleans.
- **Keep tests fast and non-duplicative.** Put exhaustive edge-case matrices in `crates/core` tests; keep `crates/cli/tests/` focused on wiring, exit codes, and JSON contract shape so `cargo test --workspace` stays under 10 seconds.

## Verification gate
Run from repo root before handing back:
```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Tests that touch Git must create isolated temporary repositories under `std::env::temp_dir()` and clean them up; never mutate the developer's repository during tests.

## Commits & work items
- Follow Conventional Commits (`<type>(<scope>): <subject>`).
- When delivering a work item from `docs/work-items/<ID>.md`, remove that file in the delivery commit and include the trailer `Work-Item: <ID>`.
- Never commit, push, or start a work item without explicit user approval.
