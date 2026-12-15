+++
id = "CORE-FINISH-IMPL-ATTRIBUTION"
title = "Allow finish --impl-model and --impl-thinking without a review receipt"
priority = "p1"
rank = 10
lane = "core"
source = ["ROADMAP.md (Exploring: Attribution without a review)"]
+++

Record `Impl-Model` (and optional `Impl-Thinking`) on deliveries outside `[review].required_on` so `kalibr stats` and `kalibr retro` attribute unreviewed deliveries too.

## Scope
- **`FinishRequest` (`crates/core/src/finish/`):** add optional `impl_model: Option<String>` and `impl_thinking: Option<String>`.
- **Validation (`pre_flight`):**
  - Validate `impl_model` with the same model rules as `review record` (non-empty, no control characters, no conflicting vendor families via `classify_model` — promote shared validation helpers cleanly if needed rather than duplicating or grabbing sibling `pub(crate)` helpers).
  - Validate `impl_thinking` with the same thinking-level rule as `review record` (`^[a-z0-9][a-z0-9._-]{0,31}$`).
  - Refuse `impl_thinking` without `impl_model` in `pre_flight` with a typed `FailureReason` (e.g. `InvalidAttribution` or equivalent documented in `docs/architecture.md`) and a clear hint.
  - Both dry runs and real runs validate attribution during `pre_flight` before running the gate.
- **Precedence (`commit`):**
  - When `review_check` finds a current accepted review receipt (required or optional), the receipt takes precedence: write the receipt's trailers as today (do not override with CLI/MCP `impl_model`/`impl_thinking`).
  - When there is no accepted receipt (`not_required` with no current accepted receipt) and `impl_model` is provided, append `Impl-Model: <impl_model>` directly after `<trailer>: <ID>` in the delivery commit's trailer paragraph, followed by `Impl-Thinking: <level>` when `impl_thinking` is also provided.
- **CLI & MCP:**
  - `kalibr finish` gains `--impl-model <model>` and `--impl-thinking <level>`.
  - MCP `finish_item` gains optional `impl_model?: string` and `impl_thinking?: string` (rejecting explicit `null` via `non_null`, schema updated with `additionalProperties: false`).
- **Metrics integration:** verify with a test that a delivery finished with `--impl-model` (and no review receipt) is attributed to that model in `kalibr stats` and `kalibr retro`.

## Non-goals
- Do not change existing `FinishReport` keys or break `schema_version = 1`.
- Do not infer or read model names from environment variables or provider transcripts.
- Do not emit `Reviewer-Model` or `Review-Rounds` when no accepted receipt exists.

## Acceptance criteria
- Unit and real-Git integration tests cover:
  - unreviewed finish with `--impl-model` only, and with `--impl-model` + `--impl-thinking`;
  - accepted receipt takes precedence over `--impl-model` / `--impl-thinking`;
  - invalid model (empty, control chars, conflicting families), invalid thinking level, and `--impl-thinking` without `--impl-model` are refused in `pre_flight` (both real and `--dry-run`) without running the gate or mutating Git;
  - `kalibr stats` / `kalibr retro` attribute the unreviewed delivery to `impl_model` (with `reviewed = 0`);
  - CLI flags and MCP `finish_item` argument validation (including `null` rejection) and JSON contract.
- `docs/architecture.md`, `docs/cli.md`, `docs/agents.md`, and `crates/cli/tests/contracts.rs` are updated in the same change.
- Full verification gate passes, including `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings`.
