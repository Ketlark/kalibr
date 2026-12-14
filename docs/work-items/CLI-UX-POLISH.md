+++
id = "CLI-UX-POLISH"
title = "Smooth the first-delivery frictions found by the v0.1.0 end-to-end proof"
priority = "p2"
rank = 86
lane = "cli"
depends_on = []
source = ["REL-V1 end-to-end proof on v0.1.0-rc.3 (Claude Sonnet 5.5, GPT-6.3 Astra, Gemini 4 Hydrogen)"]
+++

Three agent families played a full delivery as new users with only `--help`, the generated `AGENTS.md` section and the error hints. All succeeded; these are the frictions they reported.

## Scope
- Stale review: the refusal uses the same hint as a missing review. Say that the tree changed since the receipt was recorded and point at `kalibr review status <ID>`.
- `kalibr show <ID>` on a delivered item answers "not found" while `board` lists it as delivered: say it was delivered and by which commit.
- After a successful `finish`, `kalibr check` warns about `work_items_dir_missing` (Git drops the empty directory) and `branch_delivered`: do not warn about an empty backlog directory, and have `finish` mention that the feature branch can be deleted and that the base branch moved while the feature branch stays checked out.
- `--json` semantics: a refusal exits 1 with `ok: true` and `data.success: false`. State it in `finish --help` and `check --help`.
- Generated `.delivery.toml`: one comment line explaining what a gate is and one `required_on` example with the glob syntax; `review record --help` lists the recognised model-family prefixes.

## Non-goals
- No change to existing JSON keys or exit codes.

## Acceptance criteria
- Each scope item is done with a test where it is a behaviour, or declined with a one-line rationale in the delivery commit.
- Full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
