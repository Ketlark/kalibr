+++
id = "CORE-METRICS-LEDGER"
title = "Delivery stats from Git trailers and numstat (kalibr stats)"
priority = "p2"
rank = 70
lane = "core"
depends_on = ["CORE-FINISH-SIMPLIFY"]
source = ["docs/architecture.md §1", "v0.1.1 design check (2026-12-14): drop the JSONL ledger"]
+++

Wire `kalibr stats [--days N] [--json]` (default 14 days) with Git as the only source of truth: `finish` writes the review facts as trailers on the delivery commit, and `stats` reads them back with line counts from Git. No ledger file.

## Why no JSONL ledger
The single-commit finish makes `.kalibr/deliveries.jsonl` a bad fit. Written after the commit, it is an untracked file in a lot worktree that is then thrown away, and every clone has a different history. Written inside the delivery commit, two parallel lots append to the same file and conflict on rebase. Trailers sit on the commit that proves the delivery (invariant 1), so they survive clones, rebases and squashes.

## Design
- **Write side (`finish`).** When the review check finds a current receipt with verdict `accept` (whether the review was required or not), the commit step appends `Impl-Model: <impl_model>`, `Reviewer-Model: <reviewer_model>` and `Review-Rounds: <rounds>` after the `<trailer>: <ID>` trailer. With no current accepted receipt, it writes no review trailer. There is no `Review-Verdict` trailer: `finish` only delivers `accept`, so `Review-Rounds > 1` is the signal that a review asked for fixes. The pre-flight trailer-injection guard also rejects user messages that contain lines starting with these three keys.
- **Read side (`metrics/`).** One `git log` over the non-merge commits reachable from `HEAD` that carry `<trailer>` and fall within the window (committer date). For each delivery, build a `DeliveryRecord` with: the commit, the delivery time, the work-item ID, `impl_model`, `reviewer_model` and `review_rounds` (all optional, because deliveries before 0.1.1 have none), the lane, and the prod/test line counts.
  - The lane comes from the work-item fiche that the delivery commit deletes (`<commit>^:<work_items_dir>/<ID>.md`), parsed with the public work-item parser. If it is missing or unparseable, the lane is `"unknown"`.
  - Line counts come from `--numstat`. Paths under `work_items_dir` are excluded. A path is a test path if a directory component is `tests`, `test`, `__tests__` or `spec`, or if its file name is `tests.rs` or matches `*_test.*`, `*.test.*`, `*_spec.*`, `*.spec.*` or `test_*.py`. Every other path counts as prod. A binary entry (`-`) counts as 0 lines. Document this rule in `docs/architecture.md`.
- **Aggregation.** Pure functions over `&[DeliveryRecord]`, taking `now` as a parameter so fixtures are deterministic. They produce a `StatsReport`:
  - the window and the delivery count;
  - per `impl_model` (`null` = unrecorded): deliveries, reviewed count, first-round accepts (`review_rounds == 1`), median review rounds, prod/test lines added and deleted, and the `test_lines_added / prod_lines_added` ratio (`null` when prod is 0);
  - per lane: deliveries and the same line totals;
  - per `reviewer_model`: reviews and first-round accepts.
  `DeliveryRecord` and the aggregation are the public core API that `CORE-RETRO-SIGNALS` reuses.
- **Surface.**
  - Un-hide `stats`, with a compact human table and `Envelope<StatsReport>`.
  - Add a read-only `delivery_stats {days?}` MCP tool at the end of `tools/list`.
  - Update `docs/architecture.md` (JSON shape, trailers, MCP tool), `crates/cli/tests/contracts.rs`, the README command table and the CHANGELOG `Unreleased` section.
  - Keep accepting `metrics_file` in `.delivery.toml` and keep it in `config --json` (the key is part of the v1 contract), and document it as unused.
- **Shared Git queries.** If the log query shares framing or parsing with `check --since` (`git::query_delivery_commits`), extend the `git/` kernel instead of copying it into `metrics/`.

## Non-goals
- No ledger file, database, cache or migration. No `elapsed_minutes`, because no source records when work starts. No applied rate, because Git does not record failed finish attempts.
- No LLM transcript parsing, no network and no heuristic diff attribution beyond numstat.
- No new trailer when there is no receipt, and no backfill of trailers onto earlier deliveries.

## Acceptance criteria
- A `finish` with a current accepted receipt writes the three review trailers after `<trailer>: <ID>`. A `finish` without a receipt writes none. A message containing an `Impl-Model:` line is refused with the existing `trailer_in_message` reason. These are tested in `crates/core/tests/finish.rs` by extending the existing fixtures.
- `stats` over a temporary repository with fixed commit dates counts only trailer commits inside the window. It reads models and rounds from the trailers, the lane from the deleted fiche, and splits prod/test lines by the documented rule (a binary file and a work-item fiche count 0). Deliveries without review trailers fall in the `null` model bucket.
- The test-path matrix and the aggregation (medians, ratios, empty input) are unit-tested on pure functions in `crates/core/src/metrics/`.
- `kalibr stats --json` returns `Envelope<StatsReport>` (`schema_version = 1`), and `delivery_stats` is listed in MCP `tools/list`. Both are covered in `crates/cli/tests/`.
- The full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run, and `cargo test --workspace` stays under 10 s.
