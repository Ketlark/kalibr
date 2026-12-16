+++
id = "CORE-FINISH-MESSAGE-CHECK"
title = "Run the repository's commit-message check before the gate"
priority = "p1"
rank = 30
lane = "core"
depends_on = ["CORE-FINISH-BASE-PREFLIGHT"]
source = ["evoemu docs/work-items/HARNESS-KALIBR-TRIAL.md (Relevé, lot 1)", "Advisor reviews of the kalibr direction, 2026-12-16 (GPT-6.3 Astra, Gemini 4 Neon)"]
+++

`finish` commits with every hook disabled, on purpose (a hook could put unreviewed content on the branch). That also turns off the repository's `commit-msg` check: on the first host repository, a body line over 100 characters passed and the delivery commit had to be rewritten before the push. Since then the orchestrator runs commitlint by hand before each `finish`. The check belongs to the delivery transaction, and kalibr created the gap by disabling hooks.

## Scope
- `.delivery.toml` gains an optional `[commit]` table with `message_check = "<shell command>"`, run like the gate (same shell, same working directory, same environment scrub).
- `finish` runs it in `pre_flight`, before the gate, also under `--dry-run`. The command receives on stdin the exact message the delivery commit will carry, trailers included. The trailers are known before the gate: the review status that decides them is computed on the candidate tree, which the gate is not allowed to change.
- A non-zero exit refuses with a new failure reason `message_rejected`; the report keeps the bounded output tails, like the gate's. Nothing was changed.
- Absent table: no check, as today. `kalibr check` validates the table.

## Non-goals
- No re-enabling of Git hooks, no rewriting of the message by the check or by kalibr.
- No built-in lint rules: the repository brings its own command.

## Acceptance criteria
- Real-boundary tests: a check that rejects a marker word refuses `finish` with `message_rejected` before the gate (the gate's marker file is absent); a check that copies stdin to a file proves it received the subject, the body and the trailers that the commit then carries; `--dry-run` runs the check.
- Config tests for the new table (valid, unknown key, empty command).
- `docs/architecture.md` (repository contract, Atomic finish, failure reasons), `docs/concepts.md` and `crates/cli/tests/contracts.rs` are updated.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
