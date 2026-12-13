+++
id = "CORE-REVIEW-POLICY"
title = "Deterministic cross-family review state machine and CLI (`kalibr review`)"
priority = "p0"
rank = 28
lane = "core"
depends_on = ["CORE-WORK-ITEMS-PARSER"]
source = ["docs/architecture.md §2", "crates/core/src/review.rs"]
+++

Replace informal prose review discipline with a deterministic review state machine in `kalibr-core` and wire `kalibr review record|status`.

## Explicit state machine
For a given work item `<ID>` and diff against `base_branch`:
- `NotRequired`: `[review]` is absent, or no changed file matches any glob in `[review].required_on`.
- `Required`: at least one changed file matches `required_on`, and no review receipt exists for `<ID>`.
- `Stale`: a receipt exists, but the current diff fingerprint (`git diff <base>..HEAD` + working tree hash, or `HEAD` tree hash) no longer matches the reviewed fingerprint.
- `SameFamilyViolation`: `[review].cross_family = true` and `model_family(impl_model) == model_family(reviewer_model)` (or either family cannot be distinguished when identical).
- `Blocked`: receipt verdict is `fix_before_merge` or `block`.
- `Approved`: receipt matches the current diff fingerprint, verdict is `accept`, and cross-family policy (when enabled) is satisfied.

## Storage & CLI
- Store receipts under `<git-dir>/kalibr/reviews/<ID>.json` (inside Git metadata, never dirtying the working tree or appearing in `git status`), resolved via `git rev-parse --git-dir`.
- Wire:
  - `kalibr review record <ID> --impl <model> --reviewer <model> --verdict accept|fix_before_merge|block [--rounds N] [--summary "..."] [--base <ref>] [--json]`
  - `kalibr review status <ID> [--base <ref>] [--json]`
- Provide a pure deterministic `model_family(model: &str) -> ModelFamily` classifier (`Anthropic`, `OpenAi`, `Google`, `Other(String)`) and a small pure-std glob matcher for `required_on` (supporting `*`, `**`, `?`, no heavy crate).

## Acceptance criteria
- `check_review_policy(repo_root, config, work_item_id, base)` returns a typed `ReviewStatus` enum consumed later by `CORE-ATOMIC-FINISH`.
- Changing a single file after `kalibr review record` deterministically flips status from `Approved` to `Stale`.
- Same-family pairs (e.g. `claude-sonnet` + `claude-opus`, `gpt-5` + `codex`, `gemini-pro` + `gemini-flash`) are rejected when `cross_family = true`, while cross-family pairs pass.
- Covered by unit tests (classifier, glob matcher) and temporary Git repo integration tests (including linked worktrees).
