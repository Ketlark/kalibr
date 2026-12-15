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
- **Keep tests fast and non-duplicative.** Put exhaustive edge-case matrices in `crates/core` tests; keep `crates/cli/tests/` focused on wiring, exit codes, and JSON contract shape so both test tiers stay within the warm budgets below.

### Module layout & scope discipline
- **Kernel vs. feature slices.** Keep `crates/core/src/` split between the minimal shared kernel (`git/`, `config/`, `markdown.rs`, `error.rs`) and cohesive feature slice directories (`work_item/`, `gate/`, `review/`, `check/`, `finish/`, `metrics/`).
- **One directory per slice, soft size cue.** Treat ~500–600 LOC of production code per file as a soft split cue (not a hard limit); move large inline unit-test suites into a sibling `tests.rs` submodule rather than dropping tests or micro-splitting cohesive code.
- **Scoped errors behind stable envelopes.** Define slice-specific error enums (`WorkItemError`, `GateError`, `ReviewError`) inside their slices and wrap them on `error::Error` with `#[error(transparent)]` + `#[from]` so `Display` strings and JSON envelopes stay stable.
- **No sibling utility grabs.** Never call another feature slice's `pub(crate)` helper; promote genuinely shared helpers to the `git/` kernel instead.
- **Fail fast on out-of-scope states.** Prefer an explicit `Err(UnsupportedRepoState)` or validation error over elaborate workarounds for exotic Git or input states not asked for by the work item.
- **Orchestrate Git, don't reimplement it.** Prefer standard Git commands (`rebase`, `commit`, `merge --ff-only`, `push`, single `update-ref`) over custom multi-step plumbing transactions (`write-tree`/`commit-tree`/`read-tree` + manual filesystem collision probing and custom rollback engines).
- **Short design check before big lots.** Before coding a new core subsystem or multi-step workflow, outline the approach in ~10 lines (state machine, Git/OS primitives used, explicit non-goals) so over-engineered designs are caught before code is written.
- **Reviewers check simplicity as well as correctness; cap review loops at 3 rounds.** Cross-family reviewers flag speculative abstractions or unrequested edge-case plumbing while keeping core invariants intact. If a lot still needs `fix_before_merge` after 3 rounds, stop piling patches: step back, simplify the design, or escalate to the user.

## Testing rules
Rationale and evidence: `docs/testing-strategy.md`.
- **Functional core, real-boundary shell.** Exhaustive matrices and deterministic oracle tests go on pure functions in `crates/core/src/`. `crates/core/tests/` is for real Git, filesystem and shell boundaries: never mock `git` or `Command`. `crates/cli/tests/` covers argument parsing, exit codes, stream routing and the `schema_version = 1` envelope shape, and nothing else.
- **One test owner per behaviour.** Prove each behaviour at the lowest layer that can. Extend an existing fixture before creating a parallel scenario. A negative fixture violates exactly one condition.
- **One integration binary per crate.** `crates/{core,cli}/tests/main.rs` declares every integration module (`autotests = false`), so libtest runs all scenarios in parallel in one process. A new integration file is a `mod` line in `main.rs`, never a new `[[test]]` target.
- **One harness.** Use the shared `TempDir` / `TempRepo` in `crates/{core,cli}/tests/common/mod.rs`. Never run `git init` in a test that does not use Git, and never hand-copy `GIT_*` lists: always call `kalibr_core::git::scrub_git_env`.
- **Spec-first, fail-first.** Derive at least one test per acceptance criterion of the work item before implementing it. A regression test must fail against the original defect. Assert discriminating outcomes: asymmetric counts, exact error variants, resource bounds. Never a bare `is_err()` when several error paths exist.
- **No silent weakening.** Never delete a `#[test]`, add `#[ignore]` or loosen an assertion unless the commit message names the test that now owns the behaviour, or explains why the contract changed.
- **Two tiers, both required before delivery.** A real-boundary scenario that takes **150 ms or more** run alone (`--test-threads=1`) carries `#[ignore = "slow"]`. Plain `cargo test --workspace` is the fast inner loop (warm budget **2 s**); the gate, CI and coverage add `-- --include-ignored` (warm budget **8 s**), and mutation runs get `--run-ignored all` from `.cargo/mutants.toml`. Never mark a test `slow` to hide a failure. Measurements: `docs/testing-strategy.md` §2.3.
- **No multi-second sleeps.** Inject short durations through an internal seam and assert the production constant.
- **Reviewers check tests too.** Every acceptance criterion maps to a test, no test was deleted or weakened without explanation, and for each new test ask: *"Which existing test would also fail for this defect, and what does this one add?"*
- **JSON contract discipline.** Removing or retyping a schema-v1 key is breaking. Adding a key is compatible for consumers, but update `docs/architecture.md` and `crates/cli/tests/contracts.rs` in the same commit.

## Verification gate
Run from repo root before handing back:
```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --include-ignored
```

CI also lints the `cfg(windows)` code. Check it locally without linking (the target comes with the toolchain pinned in `rust-toolchain.toml`):
```sh
cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings
```

Tests that touch Git must create isolated temporary repositories under `std::env::temp_dir()` and clean them up; never mutate the developer's repository during tests.

## Context & tool hygiene
- **Search & navigation funnel.** Use `rg` for exact text/symbols, `ast-grep` for structural Rust/TypeScript queries (skips comments and string literals), `lsp` (`rust-analyzer`) for definitions/references/callers, and `read` with explicit line ranges. Never dump whole large files or unbounded search outputs into context.
- **Read large docs by section, never in full.** `docs/architecture.md` (~82 KB: §1 boundaries, §2 `.delivery.toml`, §3 work items, §4 JSON contract, §5 non-goals, §6 distribution) and `docs/testing-strategy.md` (~103 KB: §2 per-binary budget, §4 target strategy, §6 rules, §7 CI) — locate the heading first and read only the needed section.
- **Targeted edits.** Prefer targeted `edit` (hashline/patch) over rewriting existing files with `write` or shell heredocs.
- **Compact shell output.** Keep build/test/git output bounded (`-q`, `head`/`tail`, or `rtk` when available for `cargo`/`git`); never re-run a check whose inputs have not changed since its last result.
- **Delegate broad exploration.** Use `scout` (read-only Haiku, 75K compaction cap) for open codebase/doc discovery instead of inflating an implementer or orchestrator context.

## Commits & work items
- Follow Conventional Commits (`<type>(<scope>): <subject>`).
- Lots are delivered with `kalibr finish <ID> -m "<type>(<scope>): <subject>"` from the lot's worktree (one commit: implementation + fiche removal from `docs/work-items/<ID>.md` + `Work-Item: <ID>` trailer); never commit or merge a lot by hand.
- Never commit, push, or start a work item without explicit user approval.
