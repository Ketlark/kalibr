+++
id = "CORE-ARCH-INVARIANTS"
title = "Executable architecture invariants, dependency guard and JSON contract tests"
priority = "p0"
rank = 25
lane = "tooling"
depends_on = ["CORE-WORK-ITEMS-PARSER", "CORE-GATE-RUNNER"]
source = ["AGENTS.md", "docs/architecture.md §1, §4"]
+++

Turn the prose invariants of `AGENTS.md` and `docs/architecture.md` into deterministic Rust tests executed automatically by `cargo test --workspace` (i.e. inside `.delivery.toml`'s `[gate].command`).

## Guardrails to enforce deterministically
1. **Dependency budget & forbidden crates** (`crates/core/tests/invariants.rs`):
   - Inspect workspace `Cargo.toml` / `Cargo.lock` and fail if any disallowed heavy/runtime crate enters the dependency graph (`tokio`, `async-std`, `smol`, `reqwest`, `hyper`, `git2`, `rusqlite`, `sqlx`).
   - Prove `kalibr-core` never depends on `clap` or `kalibr` (pure core boundary).
2. **Git subprocess confinement**:
   - Scan `crates/core/src/**/*.rs` and fail if `Command::new("git")` appears outside `crates/core/src/git.rs`, guaranteeing `scrub_git_env` is never bypassed by future lots.
3. **Wire contract stability (`schema_version = 1`)** (`crates/cli/tests/contracts.rs`):
   - Verify the exact top-level and `data` JSON keys emitted by `config`, `ready`, `board`, `show`, and `gate` (both `ok: true` and `ok: false` envelopes) so refactors cannot silently break `adapters/paseo/` or `kalibr mcp`.
4. **Self-board hygiene**:
   - Run `Board::load` on `kalibr`'s own repository root (read-only) and assert zero parse errors and zero dependency cycles among open work items.

## Acceptance criteria
- All four checks run in < 500 ms inside `cargo test --workspace` with zero new external crates.
- Each failing invariant prints a clear diagnostic naming the violating file or crate and the invariant it breaks.
- Every guard has a unit check (or negative test fixture) proving it catches a real violation.
