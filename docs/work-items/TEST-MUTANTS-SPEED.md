+++
id = "TEST-MUTANTS-SPEED"
title = "Make the weekly mutation run finish: fail-fast tests, lighter rebuilds, sharded CI"
priority = "p1"
rank = 85
lane = "tooling"
depends_on = ["CORE-SIMPLIFY-AUDIT"]
source = ["docs/testing-strategy.md", ".github/workflows/quality-signals.yml"]
+++

The only scheduled `mutants-full` run hit its 30-minute timeout: 1,373 mutants at ≈ 15 s each (≈ 6 s rebuild, ≈ 9 s for the whole suite, slow tier included). Since `CORE-SIMPLIFY-AUDIT` merged the integration tests into one binary per crate, a caught mutant waits for that whole binary: libtest has no per-test fail-fast.

## Scope
- `.cargo/mutants.toml`: run the tests with `cargo-nextest` (stops at the first failure), keep the `#[ignore = "slow"]` tier (`--run-ignored all`) in the config itself, and build with a `mutants` profile.
- `Cargo.toml`: `[profile.mutants]` inheriting `test` without debug info.
- `.config/nextest.toml`: unit tests (`kind(lib) | kind(bin)`) first.
- `quality-signals.yml`: install `cargo-nextest`; re-enable incremental compilation for the mutants steps (rust-cache disables it); `mutants-full` becomes an 8-shard matrix; `mutants-diff` takes its settings from the config.
- `docs/testing-strategy.md` §7: the new configuration and the measurements behind it.

## Non-goals
- No reduction of the mutant set (`exclude_re`, sampling) and no test tier dropped.
- No change to the test harness or to `cargo test` for everyday use.

## Acceptance criteria
- `cargo mutants` with the repository config runs the slow tier and stops at the first failing test.
- On the same mutant sample, the new configuration is faster than the old one and reports the same caught/missed outcomes.
- `mutants-full` splits the mutants over 8 shards, each with its own summary and artifact.
