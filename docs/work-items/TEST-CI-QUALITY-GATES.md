+++
id = "TEST-CI-QUALITY-GATES"
title = "Advisory CI quality signals: test timing, diff mutation testing, coverage, test-deletion guard"
priority = "p1"
rank = 45
lane = "tooling"
depends_on = ["TEST-MUTANT-GAPS-CORE"]
source = ["docs/testing-strategy.md §7, §8, §10"]
+++

Give reviewers and agents objective, non-blocking signals on test strength without slowing the blocking gate. The two audits in `docs/testing-strategy.md` §10 agree that mutation testing and timing should stay advisory: about 15 % of survivors are equivalent or platform-gated, and runner jitter would make hard limits flaky.

## Scope
- In `.github/workflows/ci.yml`:
  - build tests with `cargo test --workspace --locked --no-run`, then time test execution separately;
  - write per-OS timings to `$GITHUB_STEP_SUMMARY`;
  - emit warning annotations above 8 s on Ubuntu/macOS and above 15 s on Windows. Advisory only.
- New `.github/workflows/quality-signals.yml`, all advisory:
  - `mutants-diff` on pull requests that touch `crates/**/src`: `cargo mutants --in-diff` against the PR base with `--test-workspace true`. Upload `mutants.out`.
  - `coverage` with `cargo llvm-cov`: a summary in the step summary, plus a warning when a file drops below 80 % line coverage.
  - `test-deletion-guard`: annotate PRs that remove `#[test]` functions, add `#[ignore]`, or delete assertions.
  - weekly `mutants-full` with `--test-workspace true`.
- `.cargo/mutants.toml`: test the whole workspace, and exclude Windows-only items on Unix runners.
- Pin tool versions and install them from prebuilt binaries (e.g. `taiki-e/install-action`), not from source.

## Acceptance criteria
- The blocking `CI` workflow keeps its current jobs and behaviour. The only addition is the timing summary and its warnings.
- `quality-signals.yml` never fails a PR for a mutation score, a coverage drop or a deleted test. It annotates and uploads artifacts.
- `mutants-diff` finishes in under 10 minutes on a typical PR, and the weekly run in under 30 minutes.
- Tool installs use pinned versions and caches. Document the workflow in `docs/testing-strategy.md` §7.
