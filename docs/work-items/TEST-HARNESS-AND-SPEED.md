+++
id = "TEST-HARNESS-AND-SPEED"
title = "Shared test harness, injectable drain grace and removal of subsumed tests"
priority = "p0"
rank = 20
lane = "tooling"
depends_on = []
source = ["docs/testing-strategy.md §3.2, §8, §10"]
+++

The wave-2 suite runs about 8.5 s of cumulative test time against the 10 s budget in `AGENTS.md`. It also carries roughly nine hand-copied `TempRepo`/`TempDir` harnesses, and several of them have drifted: some hand-copy `GIT_*` lists and omit `GIT_CONFIG`, some run `git init` without needing Git, some lack exclusive allocation or a `Drop` guard. This item consolidates the harness, removes the tests that other tests subsume, and reclaims the time budget before more lots land.

## Scope
- **Shared harness, one per test crate**:
  - Create `crates/core/tests/common/mod.rs` and `crates/cli/tests/common/mod.rs`, exposing `TempDir` and `TempRepo` with the API below.
  - Migrate every existing copy to them, including the ones in `work_items.rs`, `gate.rs`, `check.rs`, `review.rs`, `invariants.rs`, `work_items_cli.rs`, `gate_cli.rs`, `check_cli.rs`, `review_cli.rs`, `json_robustness.rs` and `contracts.rs`.
  - `config.rs` unit tests may keep a minimal in-crate helper, but it needs exclusive allocation and a `Drop` guard.
- **Harness API**, which other lots code against:
  - `TempDir::new(prefix: &str) -> TempDir`: exclusive `create_dir` under `std::env::temp_dir()`, retried on `AlreadyExists`, removed on `Drop`. Accessor: `path()`.
  - `TempRepo::new() -> TempRepo`: `git init -b main`, with a repo-local identity and a neutralised global/system config. Accessors: `root()`.
  - `TempRepo` helpers:
    - `git(&[&str]) -> String`: scrubbed env; panics with stderr on failure.
    - `try_git(&[&str]) -> std::process::Output`.
    - `write(rel, contents)`.
    - `write_config(toml)` for `.delivery.toml`.
    - `write_item(id, frontmatter_extra, body)`.
    - `commit_all(message) -> String`: returns the commit oid.
  - `common::git_command() -> std::process::Command`: `git` with `kalibr_core::git::scrub_git_env` applied. Never hand-copy env lists.
  - CLI crate only: `kalibr(repo, args) -> std::process::Output`, which runs `CARGO_BIN_EXE_kalibr` with a scrubbed env.
- **Gate tests**:
  - Drop `git init` from tests that never touch Git.
  - Add an internal `run_gate_with_grace(.., grace: Duration)`. `run_gate` stays a one-line delegate using `DRAIN_GRACE`.
  - Assert `DRAIN_GRACE == Duration::from_secs(2)`.
  - Merge the two 2 s background-pipe tests into one that uses a 150 ms grace.
  - Replace the non-POSIX `sleep 0.02`.
- **Pure board resolution**: extract a pure `resolve_board` kernel from `Board::from_files`. Move the sort, unmet-dependency and cycle matrices that currently need full Git repos into unit tests.
- **Subsumed tests**: remove or merge the tests listed in `docs/testing-strategy.md` §3.2, G1–G10. Every deletion must be justified by a test that still proves the behaviour; name it in the commit message.

## Acceptance criteria
- Exactly one `TempRepo` implementation per test crate. `grep -rn "struct TempRepo"` finds only the two `common/mod.rs` files, plus the in-crate `config.rs` helper if it is kept.
- No test hand-copies `GIT_*` variable lists. Every git subprocess in tests goes through `common::git_command()` or `TempRepo::git`.
- `run_gate` behaviour and `DRAIN_GRACE` are unchanged, and a test asserts the production constant.
- No behaviour loses its last test. Running `cargo mutants --test-workspace true` on `gate.rs`, `work_item.rs` and `git.rs` before and after gives no new missed mutants (attach both summaries in the delivery notes).
- Cumulative test execution time (sum of `finished in` across binaries) drops to **≤ 5.0 s** on an idle machine. Report before and after.
- The full gate passes, as does clippy for `--target x86_64-pc-windows-msvc`.
