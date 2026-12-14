# Changelog

All notable changes to `kalibr` are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed
- **First-delivery polish**: `finish` refuses a stale review with its own hint (the tree changed since the receipt; run `kalibr review status <ID>`); `show <ID>` on a delivered item errors with the delivering commit instead of "not found"; a successful merge `finish` says the feature branch can be deleted; `check` no longer warns about a missing `work_items_dir` (an empty backlog is normal); `finish --help`/`check --help` document the `--json` refusal semantics (exit 1, `ok: true`, `data.success`/`data.ok` false); `review record --help` lists the recognised model-family prefixes; the generated `.delivery.toml` explains the gate and shows a `required_on` glob example. The `work_items_dir_missing` finding code is removed.

### Added
- **Git-native delivery stats (`kalibr stats [--days N] [--json]`)**: computes per-model (`null` for unrecorded), per-lane, and per-reviewer delivery metrics (deliveries, review counts, first-round accepts, median review rounds, prod/test line churn, and `test_to_prod_ratio`) directly from non-merge delivery commits reachable from `HEAD`, `--numstat` path classification, and the deleted work-item fiche (`<commit>^:<work_items_dir>/<ID>.md`, falling back to `"unknown"`). No ledger file is written; `metrics_file` remains accepted and serialized in `config --json` for v1 compatibility but is unused.
- **Review trailers on delivery commits**: `kalibr finish` appends `Impl-Model`, `Reviewer-Model`, and `Review-Rounds` after `<trailer>: <ID>` whenever `review_check` sees a current receipt with verdict `accept` (whether the review was required or not), and refuses user messages containing those trailer keys in `pre_flight` (`trailer_in_message`).
- **MCP `delivery_stats` tool**: read-only `delivery_stats {days?}` tool added at the end of `tools/list` in `kalibr mcp`.
- **Evidence-based delivery steering (`kalibr retro [--days N] [--json]`)**: reuses `collect_deliveries` (no second Git query) to compute a `(impl_model, lane)` matrix (delivery count, median `review_rounds`, first-round accept rate, median per-delivery `test_lines_added / prod_lines_added` over deliveries with prod lines added), per-reviewer multi-round vs. first-round effectiveness, and a typed snake_case `tooling_share_high` alert when `lane == "tooling"` exceeds 20 % with at least 5 deliveries in the window (`insufficient_data` flagged below 5 deliveries per row, reviewer, or window).
- **Post-delivery rework in `kalibr retro`**: each `matrix` row gains `deliveries_reverted` (exact: a later commit reachable from `HEAD` contains `This reverts commit <full sha>`), `deliveries_reworked` (approximate: a Conventional Commit `fix` within 14 days that changes at least one prod path the delivery changed; test paths and fiches excluded) and `rework_is_approximate: true`. Costs one extra `git log` over the window plus 14 days. No alert threshold. Added keys only (`schema_version` stays `1`).
- **MCP `delivery_retro` tool**: read-only `delivery_retro {days?}` tool appended at the end of `tools/list` in `kalibr mcp` (default 30 days).
- **Review round history & issue categories**: `kalibr review record` accepts repeatable `--issue <bug|tests|scope|complexity|spec_drift>` (and MCP `review_record` accepts `issues?: string[]`), refused with verdict `accept`, and archives prior receipts in a `history` array inside `<git-common-dir>/kalibr/reviews/<ID>.json` (old receipts without `history`/`issues` continue to load). `kalibr finish` writes `Review-Issues: <sorted,dedup,comma-separated>` after `Review-Rounds` when an accepted receipt's history carries issues, refuses `Review-Issues:` in user commit messages (`trailer_in_message`), and `kalibr stats` / `DeliveryRecord` read it back into per-model `review_issues` counts.

## [0.1.0] - 2026-12-14

### Added
- **Work-item backlog & dependency graph**: Markdown + `+++` TOML frontmatter items under `<work_items_dir>` with `kalibr new`, `kalibr ready`, `kalibr board`, and `kalibr show`, resolving delivery status from `<trailer>: <ID>` Git trailers reachable from `HEAD` and detecting dependency cycles.
- **Repository onboarding**: `kalibr init [--force] [--agents]` with automatic detection of `base_branch` (`origin/HEAD`, `main`, `master`, or current branch) and `[gate].command` (Cargo, npm/pnpm/yarn/bun, Go, pytest), plus idempotent marker-delimited `AGENTS.md` updates and `kalibr config`.
- **Deterministic quality gate**: `kalibr gate [--base <ref>]` executing `[gate].command` across Unix and Windows shells with `{{base}}` validation/substitution, `GIT_*` environment scrubbing, live streaming in human mode, and bounded 16 KiB stdout/stderr capture under `--json`.
- **Cross-family review policy**: `kalibr review record|status` computing content-addressed working-tree fingerprints in a private Git index/object snapshot, classifying model vendor families (`anthropic`, `openai`, `google`, `other:*`), normalizing local branch bases, and storing receipts under `<git-common-dir>/kalibr/reviews/`.
- **Single-commit atomic finish**: `kalibr finish <ID> -m ... [--dry-run]` driving `pre_flight → gate → review_check → commit → integrate` over standard Git commands (`git add -A`, `git rm`, `git commit`, `merge --ff-only`, `update-ref`, `push`), committing the uncommitted implementation together with work-item removal and the `<trailer>: <ID>` trailer.
- **Repository linter & delivery audit**: `kalibr check [--since <ref>]` checking `.delivery.toml`, gate config/placeholders, backlog validity/cycles/dangling dependencies/acceptance headings, delivered branches/worktrees, and `--since <ref>` first-parent delivery history (`delivery_without_trailer`, `trailer_without_delivery`, `unreviewed_path_change`).
- **Synchronous stdio MCP server**: `kalibr mcp` serving newline-delimited JSON-RPC 2.0 over stdin/stdout with 8 tools (`list_ready_items`, `board`, `show_item`, `check`, `run_gate`, `review_status`, `review_record`, `finish_item`).
- **Paseo plugin** (`adapters/paseo/`): a Finish panel that previews with `finish --dry-run` and delivers in one commit, and an agent-open hook that gives agents of a kalibr repository the `kalibr mcp` tools and the workflow instructions. Installed from a checkout; smoke-tested on Paseo 0.21.2.
- **Self-update & distribution**: `kalibr update [--check]` with a consent-based 24-hour update notice, `cargo-dist` shell/PowerShell installers, standalone `kalibr-update` updaters, SHA-256 checksums, and multi-OS release verification workflows.
- **Stable JSON wire contract**: `schema_version = 1` envelopes across every `--json` command (`kalibr mcp` speaks JSON-RPC instead), including `--json` usage errors and stdout write-failure detection.
- **Executable architecture invariants**: CI-enforced guards for dependency budget/pure core boundary, process-spawn confinement & `GIT_*` scrubbing, `schema_version = 1` JSON wire contracts, and self-board hygiene, plus an optional portable agent skill (`adapters/skill/SKILL.md`).

### Not in this release
- `kalibr stats` and `kalibr retro` (delivery metrics and steering signals) are planned for `0.1.1`. `stats` is hidden from `--help` and answers a structured `not yet implemented` error.
