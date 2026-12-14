+++
id = "REL-V1"
title = "Release v0.1.0: delivery audit, honest help, docs and end-to-end proof"
priority = "p1"
rank = 60
lane = "tooling"
depends_on = ["CORE-FINISH-SINGLE-COMMIT", "REL-DIST", "CLI-INIT-ONBOARDING", "CLI-MCP-SERVER", "CLI-SELF-UPDATE", "ADAPTER-PASEO-PLUGIN"]
source = ["README.md §Status", "V1 plan (Neon + Astra advisory, 2026-12-14)"]
+++

Close the gaps between "the lots are merged" and "a stranger can adopt kalibr today".

## Scope
- **Delivery audit in `kalibr check`** over an explicit commit range (`--since <ref>`, default: the whole history reachable from `HEAD` is *not* scanned): error when a commit deletes a work-item file without carrying its trailer, or carries a trailer for an item file it does not delete; advisory warning (never an error) when a commit on the base branch touches `[review].required_on` paths without any delivery trailer. It catches accidental bypasses; it does not claim to prove a delivery went through `finish` (document that limit). Run it in `ci.yml` on pull requests and pushes.
- **Honest CLI**: hide `stats` (and any other unimplemented command) from `--help` until it works; `README.md` status table, badge and quickstart match reality (single-commit finish, installers, `self-update`, MCP, Paseo plugin).
- **Docs**: `CHANGELOG.md` for 0.1.0; `adapters/skill/SKILL.md` aligned and presented as optional; `AGENTS.md` "Commits & work items" says lots are delivered with `kalibr finish`.
- **End-to-end proof**, recorded in the delivery commit message: from a fresh install with the published installer, in a scratch repository, one complete delivery (init → new → implement → review record → finish) including a stale-review refusal, a failing gate and the recovery, driven once by each available agent family (Claude, Codex, Gemini) through Paseo.
- Tag `v0.1.0` once everything above is green.

## Non-goals
- No authenticated provenance (signed receipts, trusted integration job): out of scope for V1.
- No metrics, retro or board UI (V1.1).

## Acceptance criteria
- Unit matrix for the audit rules in `crates/core/src/check/`; one CLI test for `check --since`.
- `kalibr --help` lists only working commands.
- This item itself is delivered with `kalibr finish`.
- The `v0.1.0` release is published with installers, and the post-release verification workflow is green.
