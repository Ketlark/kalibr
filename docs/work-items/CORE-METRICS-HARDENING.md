+++
id = "CORE-METRICS-HARDENING"
title = "Harden the stats read side and bring the test suite back under budget"
priority = "p2"
rank = 78
lane = "core"
depends_on = ["CORE-RETRO-REWORK"]
source = ["CORE-METRICS-LEDGER review (GPT-6.3 Astra, round 1, non-blocking)"]
+++

Non-blocking findings from the `CORE-METRICS-LEDGER` review (`804ccef`). Model-id validation moved to `CORE-REVIEW-THINKING`.

## Scope
- `git cat-file --batch` writes every request before it drains stdout, and blocks with about 5,000 requests (`git/repo.rs`, `git/process.rs`). Drain stdout while writing, or send bounded batches.
- `--since` can stop the traversal early when commit dates are not monotonic. Use `--since-as-filter`, or rely on the exact Rust timestamp bounds that already exist, and check the minimum Git version CI runs.
- `query_delivery_log` and `query_commit_log` (stats, retro) still frame records with `0x1e`/`0x1f`, so a path or trailer containing those bytes corrupts a record. Move them to the NUL-only framing that `query_delivery_commits` adopted in `d86fa1d`, sharing one parser.
- `check` hygiene runs `git status --porcelain`, which honours `status.showUntrackedFiles=no`; pass `--untracked-files=normal` so untracked files always count as local changes.
- `cargo test --workspace` takes about 18 s warm on an idle macOS machine, against a 10 s budget in `AGENTS.md`. Either bring it back under budget without dropping any behaviour owner, or update the budget in `AGENTS.md` and `docs/testing-strategy.md` with measured per-binary timings.

## Non-goals
- No new stats keys, and no change to trailer names or order.

## Acceptance criteria
- Each scope item is done with a test where it is a behaviour (a deadlock regression bounded by a timeout, a non-monotonic-date fixture), or declined with a one-line rationale in the delivery commit.
- The full verification gate passes, including the `x86_64-pc-windows-msvc` clippy run.
