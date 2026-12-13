+++
id = "TEST-WINDOWS-PARITY"
title = "Run gate capture, truncation and env-scrubbing tests on Windows"
priority = "p2"
rank = 75
lane = "core"
depends_on = ["TEST-HARNESS-AND-SPEED"]
source = ["docs/testing-strategy.md §3.4, §8"]
+++

About 18 tests are `#[cfg(unix)]`, including most of `gate.rs` and `gate_cli.rs`. As a result `GateOutput::Inherit`, concurrent draining of stdout and stderr, tail truncation and `scrub_git_env` inside `kalibr gate` never run on the Windows CI job.

## Scope
- Add small per-platform command helpers to the shared test harness that produce the same observable behaviour from `sh` and `cmd`:
  - printing to stdout and stderr;
  - a given exit code;
  - large output;
  - printing an environment variable.
- Port the passing, failing, inherit, truncation and env-scrubbing gate tests in `crates/core/tests/gate.rs` and `crates/cli/tests/gate_cli.rs` to those helpers. Keep the background-process and signal tests Unix-only.

## Acceptance criteria
- The Windows CI job runs at least 8 more gate tests, and they pass.
- No test relies on `sh` being present on Windows.
- Unix behaviour and runtime are unchanged, and the full gate passes on all three OS jobs.
