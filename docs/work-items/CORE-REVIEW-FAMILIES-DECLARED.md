+++
id = "CORE-REVIEW-FAMILIES-DECLARED"
title = "Model families declared by the repo in .delivery.toml, not hard-coded"
priority = "p1"
rank = 12
lane = "core"
depends_on = []
source = ["0.3.0 reframe (owner + orchestrator, Astra advisory review, 2026-12-16)"]
+++

`crates/core/src/review/policy.rs:141-143` hard-codes model-name prefixes per vendor (`claude`, `opus`, `sonnet`, `haiku`, `fable`, `gpt`, `codex`, `gemini`, `antigravity`, ...). Every new model or harness name needs a kalibr release. The cross-family principle stays in the core; the name-to-family table belongs to the repository.

## Scope
- `.delivery.toml` gains `[review.families]`: family name -> list of token prefixes, e.g. `anthropic = ["claude", "opus", "sonnet", "haiku", "fable"]`. Matching keeps today's tokenization (split on non-alphanumerics, prefix match per token); document how the `o1`/`o3`/`o4` case is expressed.
- The core enforces separation only: an identifier whose tokens name two declared families is refused; with `cross_family = true` an identifier matching no declared family is refused; implementer and reviewer must map to different families.
- `cross_family = true` without a `[review.families]` table is a config error with a hint that prints a starter table. `kalibr init` writes that starter table (today's prefixes) into new `.delivery.toml` files.
- Receipts are evaluated against the active table at `review status` and `finish`, so a table change applies to existing receipts. The receipt file format is unchanged.
- `review record --help` lists the active table instead of the constants.
- Migrate kalibr's own `.delivery.toml`.
- JSON changes ride on `schema_version` 2 (bumped by `CORE-PRIORITY-ORDER`). Update `docs/architecture.md`, `docs/concepts.md`, `contracts.rs` if any JSON shape changes.
- **CHANGELOG** `[Unreleased]`: `**BREAKING**` entry: "Model families are declared in `.delivery.toml` (`[review.families]`); kalibr no longer ships model names. `kalibr init` writes a starter table."

## Non-goals
- No routing, recommendation or quota logic. No per-model allow lists.

## Acceptance criteria
- Tests: a new model name accepted after adding its prefix to the table, with no code change; ambiguous and unknown identifiers refused under `cross_family = true`; missing table refused with the hint; a receipt re-evaluated after a table change.
- No model or vendor name remains in `crates/core/src` outside tests and the `init` starter text.
- The full verification gate passes.
