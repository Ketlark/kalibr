+++
id = "CORE-FINISH-ALLOWED-PATHS"
title = "Optional declared paths per work item, enforced by finish"
priority = "p2"
rank = 10
lane = "core"
depends_on = ["CORE-FINISH-MESSAGE-CHECK"]
source = ["evoemu docs/work-items/HARNESS-KALIBR-TRIAL.md (Relevé, lots 2-3)", "Advisor reviews of the kalibr direction, 2026-12-16 (GPT-6.3 Astra, Gemini 4 Neon)"]
+++

`finish` commits every non-ignored change of the worktree (`git add -A`). A file an agent forgot, or wrote outside its task, enters the delivery silently. The host repository's previous harness refused it (owned globs per lot); since the migration, the orchestrator reads `--dry-run`'s `commit_paths` by eye. A lot that must legitimately grow (lots 2 and 3 of the trial did) should do it explicitly, never silently.

## Scope
- Work item frontmatter gains an optional `paths = ["<glob>", ...]` key, same glob syntax as `required_on`.
- When present, `pre_flight` refuses with a new failure reason `path_outside_item` if a changed path (the item file excluded) matches none of the globs. The message lists every offending path; the hint says to extend `paths` in the item (committed, like any item edit) or to remove the change. `--dry-run` reports it.
- Absent key: no check, as today.
- `kalibr check` validates the globs; `show --json` exposes the key.

## Non-goals
- No repository-wide default, no deny list, no pre-execution enforcement (the check judges the outcome at delivery).

## Acceptance criteria
- Pure tests on the matcher (inside, outside, `**`, the item file always allowed).
- Real-boundary tests: a stray file outside `paths` refuses `finish` before the gate with every offending path named; the same tree with `paths` extended and committed delivers.
- `docs/architecture.md`, `docs/concepts.md` and `crates/cli/tests/contracts.rs` are updated.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
