+++
id = "TEST-CLI-COVERAGE-GAP"
title = "Cover untested CLI paths and extend the JSON contract tests"
priority = "p0"
rank = 34
lane = "cli"
depends_on = ["TEST-HARNESS-AND-SPEED"]
source = ["docs/testing-strategy.md §2.3, §3.4, §8, §10"]
+++

`crates/cli/src/main.rs` has 35 % line coverage. `cargo-mutants` gives it 100 %, but only because it replaces whole function bodies rather than individual match arms. `kalibr init`, `kalibr config`, the not-yet-implemented envelopes and human-mode errors have no CLI test, and `crates/cli/tests/contracts.rs` does not cover `init`, `review` or `check`.

## Scope
- Use the shared harness from `TEST-HARNESS-AND-SPEED`.
- `kalibr init`: on a fresh repo, on an existing config (error), with `--force`, and with `--json`.
- `kalibr config`: human output and `--json`.
- Not-yet-implemented envelopes for the commands still stubbed when this item starts (`stats`, `mcp`).
- Human-mode errors on stderr.
- `gate`: human output on pass and on a signal kill (Unix, `exit_code: null`, CLI exit `1`).
- `ready`: empty output.
- `board`: human listing of delivered items.
- Extend `contracts.rs` to `init`, `check`, `review record` and `review status`. Split its diagnostics:
  - a removed or retyped key is a breaking change ("bump `schema_version`");
  - an undocumented added key needs documenting ("document in `docs/architecture.md` and update `contracts.rs`").
- Keep CLI tests to wiring, exit codes, stream routing and the envelope shape. Never re-test core edge cases.

## Acceptance criteria
- Line coverage of `crates/cli/src/main.rs` (`cargo llvm-cov`) reaches **≥ 90 %**. Report before and after.
- `contracts.rs` asserts the success-envelope key sets of `init`, `config`, `ready`, `board`, `show`, `gate`, `check`, `review record` and `review status`, plus one error envelope.
- The contract diagnostics name the right remediation for removals and for additions. Negative fixtures prove both messages.
- The CLI test binaries together add less than 0.5 s of cumulative test time, and the full gate passes.
