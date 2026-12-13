+++
id = "CORE-MODULE-SLICES"
title = "Restructure kalibr-core into a shared kernel and feature slice directories"
priority = "p1"
rank = 35
lane = "core"
depends_on = ["CORE-ATOMIC-FINISH", "TEST-HARNESS-AND-SPEED"]
source = ["AGENTS.md", "docs/architecture.md §1"]
+++

Reorganise `crates/core/src/` into two parts:
- a minimal shared kernel: `git/`, `config.rs` and `error.rs`;
- cohesive feature slice directories: `work_item/`, `gate/`, `review/`, `check/`, `finish/` and `metrics/`.

This has three goals:
- parallel agent lots stop colliding on `git.rs` and `error.rs`;
- files stay small enough for a precise cross-family review;
- process confinement narrows to the two real spawn primitives.

Once `CORE-ATOMIC-FINISH` lands, `crates/core/src` grows from about 3,900 to 6,600 LOC. The largest files are `finish.rs` (2,571), `review.rs` (1,147), `check.rs` (821) and `git.rs` (705). Every recent core lot appended to `git.rs`, and the following leaks and duplicates have appeared:
- `finish` imports `check::shell_quote`;
- the `worktree list --porcelain -z` parser is duplicated in `check.rs` and `finish.rs`;
- `gate::validate_base` is called from four modules;
- `git.rs` holds three separate `Command::new("git")` wrappers.

## Scope
- **Shared kernel (`crates/core/src/git/`):**
  - `git/process.rs` is the only owner of `Command::new("git")`. It holds `scrub_git_env`, the `GIT_*` env constants, `GitRun`, `inert_git_config`, and one private spawn core behind `run_git`, `git_output` and `git_run`.
  - `git/repo.rs` holds the read-only queries used by several slices: `ensure_worktree_root`, `head_exists`, `git_paths`, and a single `parse_worktrees`.
  - `git/rules.rs` holds the shared syntax and safety helpers: `validate_base_ref`, `is_valid_trailer_token`, `shell_quote`, `ScratchDir` and `ensure_temp_dir_outside_worktree`.
- **Feature slices.** Each slice owns its types, pure logic, feature-specific Git/fs plumbing, error enum and unit tests. Submodule splits below are indicative — keep each file cohesive rather than forcing an unnatural split:
  - `work_item/{mod,parse,board,store}.rs`. `delivered_ids` moves into `store.rs`.
  - `gate/{mod,shell,tail}.rs`. `shell.rs` is the only owner of `shell_command`.
  - `review/{mod,policy,receipt,snapshot}.rs`. `WorkTreeSnapshot` moves out of `git.rs` into `snapshot.rs`.
  - `check/{mod,backlog,git_hygiene,gate_lint}.rs`. Use the kernel's `parse_worktrees` and `shell_quote` instead of local copies.
  - `finish/` (e.g. `{mod,validate,hints,plan,engine}.rs`, splitting `git_ops` or `rollback` if `engine.rs` stays large).
  - `metrics/mod.rs`, so the directory is ready for `CORE-METRICS-LEDGER`.
- **Errors:**
  - Introduce `WorkItemError`, `GateError` and `ReviewError` inside their slices.
  - Wrap each one in `error::Error` with `#[error(transparent)]` + `#[from]`, so every `Display` string (and therefore `Envelope.error`) stays byte-for-byte identical.
  - Shared infra/config variants stay on the root `Error`: `ConfigNotFound`, `ReadFile`, `WriteFile`, `InvalidToml`, `InvalidConfig`, `Git`, `UnsupportedRepoState`, `NotImplemented`.
  - `UnsupportedRepoState`'s message no longer names only `review`, since `finish` returns it too. Any change to that string is documented as a contract note.
- **Guard 2 (`crates/core/tests/invariants.rs`):** narrow `SPAWN_ALLOWLIST` to `crates/core/src/git/process.rs` and `crates/core/src/gate/shell.rs`.
- **Docs:**
  - Update `docs/architecture.md §1`.
  - Add a "Module layout & scope discipline" block under `## Rust style rules` in `AGENTS.md` with lightweight, non-blocking guidance:
    - the kernel (`git/`, `config.rs`, `error.rs`) versus the feature slices;
    - one directory per slice, treating ~500–600 LOC of production code per file as a soft split cue (move large inline unit-test suites into a sibling `tests.rs` submodule rather than dropping tests or micro-splitting);
    - scoped errors behind stable envelopes;
    - no sibling utility grabs: promote shared helpers to `git/` instead of calling another slice's `pub(crate)` helper;
    - fail fast on out-of-scope states: prefer an explicit `Err(UnsupportedRepoState)` or validation error over elaborate workarounds for exotic Git/input states not asked for by the work item;
    - reviewers check simplicity as well as correctness: cross-family reviewers also flag speculative abstractions or unrequested edge-case plumbing while keeping core invariants and acceptance criteria intact.
- **Non-goals:**
  - no behavioural change;
  - no `schema_version = 1` change;
  - no new crate or dependency;
  - no `crates/cli/src/` change beyond imports.

## Migration sequence
Work in small green steps. Every step must pass `fmt`, `clippy` on the host and on the Windows target, and `cargo test --workspace`.
1. Split `git.rs` into `git/{mod,process,repo,rules}.rs`:
   - put `git_output`, `run_git` and `git_run` behind one spawn core;
   - deduplicate `parse_worktrees`, `validate_base_ref` and `shell_quote`;
   - point `SPAWN_ALLOWLIST` at `git/process.rs`.
2. Split `gate.rs` into `gate/{mod,shell,tail}.rs`, add `GateError`, and point the allowlist at `gate/shell.rs`.
3. Split `review.rs` into `review/{mod,policy,receipt,snapshot}.rs`, add `ReviewError`, and move `WorkTreeSnapshot` out of `git/`.
4. Split `work_item.rs` into `work_item/{mod,parse,board,store}.rs` and add `WorkItemError`.
5. Split `check.rs` and `finish.rs` into their slice directories, and promote `metrics.rs` to `metrics/mod.rs`.
6. Update `docs/architecture.md` and `AGENTS.md`.

## Acceptance criteria
- `git/process.rs` contains the only `Command::new("git")` in `crates/core/src/`, and `gate/shell.rs` contains the only `Command::new("sh" | "cmd")`. Guard 2 enforces the narrowed allowlist, and its negative fixtures still fail on a spawn outside it.
- Production code files under `crates/core/src/` stay cohesive and around **≤ 600 LOC** (soft guideline; inline unit tests may be moved to a sibling `tests.rs` submodule when needed, without reducing coverage).
- `parse_worktrees` has exactly one implementation. No slice imports a helper from a sibling slice (`check::shell_quote`, `gate::validate_base`).
- `WorkItemError`, `GateError` and `ReviewError` are wrapped with `#[error(transparent)]`. `crates/cli/tests/contracts.rs` and all CLI tests pass without any change to their expected JSON keys or error strings.
- The public paths used by `crates/cli` still resolve (`kalibr_core::{config,work_item,gate,review,check,finish,metrics,git,error}`). Internal submodules are private or `pub(crate)`.
- No test is deleted or weakened. Unit tests move with the code they cover. Integration tests remain one file per slice in `crates/core/tests/`, using the shared `tests/common/mod.rs` harness.
- `cargo mutants --in-diff` on the restructuring diff reports no new missed mutants compared with `main`.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings` and `cargo test --workspace` all pass, with cumulative test time no higher than before the restructuring (the budget itself is restored by `CORE-FINISH-HARDENING`).
