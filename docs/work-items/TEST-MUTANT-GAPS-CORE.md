+++
id = "TEST-MUTANT-GAPS-CORE"
title = "Kill real surviving mutants and pin the central delivery invariant"
priority = "p0"
rank = 32
lane = "core"
depends_on = ["TEST-HARNESS-AND-SPEED"]
source = ["docs/testing-strategy.md §3.3, §5.3, §8, §10"]
+++

The workspace mutation run (`docs/testing-strategy.md` §3.3) left 22 real survivors. Among them: `TailBuffer` growing without bound (`gate.rs:294`), an out-of-bounds continuation-byte panic (`gate.rs:312`), `scrub_git_env` keeping `GIT_CONFIG_KEY_*` (`git.rs:41`), `cross_family` silently defaulting to `false` (`config.rs:76`), an opening line other than `+++` being accepted (`work_item.rs:144`), and the READY/BLOCKED groups swapped in `board` output. No test proves that a trailer on an unmerged branch is ignored either. Replacing `HEAD` with `--all` in `delivered_ids` would pass the whole suite.

## Scope
- Unit tests for:
  - `default_true` / `[review]` without `cross_family`, the `init_in` overwrite guard, and the keys in `default_config_template`;
  - `DEFAULT_TAIL_BYTES == 16 * 1024`, plus `read_tail_into` with a scripted `Read`: `Interrupted`, then data, then a permanent error;
  - an extracted `is_indexed_git_config_var` (`KEY_` vs `VALUE_`);
  - `Priority`/`WorkItemState` `as_str` and `Display` for every variant;
  - `parse_work_item` with a non-`+++` preamble followed by valid metadata.
- Deterministic oracle tests, with no new dependency:
  - `TailBuffer`: capacities `0..=8` × input lengths `0..=16` × every two-chunk split, against a reference suffix. Check the 4-continuation-byte case and `buf.len() <= cap` after every push.
  - `find_cycles`: all 512 directed graphs on 3 vertices, self-loops included, against a reachability oracle.
- Integration tests in `crates/core/tests/work_items.rs`:
  - `delivery_on_unmerged_branch_does_not_unblock_dependency`: a trailer exists only on a side branch, the dependent stays blocked from the original `HEAD`, and after the merge it becomes ready.
  - An `ENOTDIR` ancestor of `work_items_dir` is a read error, not an empty backlog.
- CLI fixtures: make the READY/BLOCKED counts asymmetric, and cover `source:` rendering, both empty and populated.
- Run `cargo mutants --test-workspace true` on `check.rs` and `review.rs` too, and kill real survivors in their pure functions.
- Use the shared harness from `TEST-HARNESS-AND-SPEED`.

## Acceptance criteria
- Each new test fails against the mutant or defect it targets. List the mutant → test mapping in the delivery notes.
- The full-workspace mutation score (`--test-workspace true`) on `config.rs`, `gate.rs`, `git.rs` and `work_item.rs` reaches **≥ 95 %** of non-equivalent mutants. Remaining survivors are classified (equivalent or platform-gated) in `docs/testing-strategy.md`.
- `delivery_on_unmerged_branch_does_not_unblock_dependency` fails when `delivered_ids` walks `--all` instead of `HEAD`.
- Cumulative test time grows by less than 0.5 s, and the full gate passes.
