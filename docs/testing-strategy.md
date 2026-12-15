# `kalibr` Testing Strategy

> Evidence-based testing strategy for `kalibr` (`crates/core` library + `crates/cli` binary), measured on branch `test-strategy-audit` (`rustc 1.99.1`, `cargo-llvm-cov 0.9.4`, `cargo-mutants 27.1.0`, macOS arm64, 10 cores) and designed for parallel multi-agent development with cross-family review.

---

## 1. Executive Summary

1. **Adopt a Functional-Core / Thin-Shell Diamond ("Modified Testing Trophy")**, not a pure unit pyramid and not an E2E-heavy ice-cream cone: extract pure decision kernels (`resolve_board`, `is_indexed_git_config_var`, review policy matcher/classifier, retro signal math) for `< 1 ms` unit + deterministic-generator tests, keep `crates/core/tests/` as the primary boundary layer against real temporary Git repos and shells, and restrict `crates/cli/tests/` strictly to CLI wiring, exit codes, and the `schema_version = 1` JSON envelope.
2. **Close critical blind spots exposed jointly by coverage, mutation testing, and invariant review**: `crates/cli/src/main.rs` has **35.3% line coverage** (`init`, `config`, `finish`, `stats`, `mcp`, and human errors have **0%** CLI tests) yet scores **100.0%** in `cargo-mutants`; meanwhile `TailBuffer`, `work_items_cmd::board`, `parse_work_item`, and `scrub_git_env` have ~90–100% coverage yet harbor **22 actionable surviving mutants** (including an unbounded-memory OOM bug at `gate.rs:294` and an inverted `READY`/`BLOCKED` board filter at `work_items_cmd.rs:50`), and no test currently proves that a trailer on an **unmerged side branch** fails to unblock dependencies (`AGENTS.md` Invariant 1).
3. **Prioritize shared-harness consolidation & redundancy cleanup right after wave-2 merges**: the 4 in-flight wave-2 lots (`CORE-ARCH-INVARIANTS`, `CLI-JSON-ROBUSTNESS`, `CORE-DOCTOR-CHECK`, `CORE-REVIEW-POLICY`) push the suite to **~128 tests / ~7.9 s warm** (~5.5 s + ~2.4 s `CORE-REVIEW-POLICY`) and add **4 more `TempRepo` copies** (`check.rs`, `review.rs`, `json_robustness.rs`, `contracts.rs`) on top of the existing 5. Consolidating into one `TempDir`/`TempRepo` helper per crate, dropping unneeded `git init` from `gate` tests, extracting pure `resolve_board`, and deleting/merging 12 subsumed tests becomes a `p0` priority to keep wave 3 under the 10 s local budget.
4. **Inject a test `DRAIN_GRACE` seam now while keeping the 2 s production default (`gate.rs:14`)**: two hardcoded 2 s grace-period tests consume **4.11 s sequential / 2.10 s wall time** (31% of the pre-wave-2 suite) and add ~2 s to every `kalibr-core` mutant. With wave-2 already at ~7.9 s warm, merging the two tests into one using an internal `run_gate_with_grace(..., Duration::from_millis(150))` (plus an explicit `assert_eq!(DRAIN_GRACE, Duration::from_secs(2))` and `run_gate` delegating directly to it) immediately reclaims **~1.9 s wall time** and eliminates a CI timing-flake vector.
5. **Kill all 22 real surviving mutants (+ 6 cross-crate-only core gaps) and add the unmerged-branch invariant test**: give `scrub_git_env`, `Priority::as_str`, `WorkItemState::as_str`, and `DEFAULT_TAIL_BYTES` direct tests inside `crates/core`, and add `delivery_on_unmerged_branch_does_not_unblock_dependency` in `crates/core/tests/work_items.rs`.
6. **Start with dependency-free deterministic exhaustive/oracle tests; defer `proptest` to post-`CORE-REVIEW-POLICY` evaluation**: small-domain exhaustive loops (`TailBuffer` cap/split grids, all 512 3-vertex graphs for `find_cycles`) add **0** crates and **0 s** compile cost while killing the current survivors. Minimal `proptest` (`default-features = false, features = ["std"]`, **+16 lockfile crates / 5.41 s clean compile**) has been verified **not** to trip `crates/core/tests/invariants.rs`'s forbidden lists, so it remains a clean `p2` option once `CORE-REVIEW-POLICY`'s unbounded glob matcher makes shrinking materially valuable.
7. **Keep CI mutation testing and CI test-time budgets advisory, backed by cross-family review**: run `cargo mutants --in-diff` on PRs (advisory inline annotations, no merge-blocking mutation-score floor while equivalent-mutant rate is ~15% of survivors) plus a weekly full `--test-workspace=true` run; separate build (`--no-run`) from timed execution in CI and warn above per-platform thresholds (**8 s** Ubuntu/macOS, **15 s** Windows; investigate repeated `> 10 s` local breaches) before considering any hard CI limit.
8. **Clarify the JSON contract policy & harden `AGENTS.md` testing rules**: keep `contracts.rs` exact key-set checks as a producer-side documentation gate (distinguishing breaking key removals from undocumented additive v1 keys allowed by `README.md:266`), extend `contracts.rs` to cover `init`, `review`, and `check`, and adopt the concise 8-bullet testing-discipline block in `AGENTS.md` (§6.3).

---

## 2. Current State (Measured Baseline)

### 2.1 Headline Numbers

| Metric | Value | Measurement command / scope |
| --- | --- | --- |
| Total `#[test]` functions in repo | **80** (**78** run on Unix, **62** run on Windows) | `cargo test --workspace -- --list` + source scan across `#[cfg]` |
| Workspace test wall time (warm build) | **6.73 s** (`AGENTS.md` budget: `< 10 s`) | `/usr/bin/time -p cargo test --workspace --no-fail-fast` |
| Sequential sum across all 78 Unix tests | **15.27 s** (dominated by `work_items` 7.92 s + `gate` 4.47 s) | Per-test binary execution |
| Region / Line / Function coverage | **88.68%** / **85.98%** / **84.13%** | `cargo llvm-cov --workspace --show-missing-lines` |
| Total mutants (`cargo-mutants 27.1.0`) | **194** (19 unviable, 175 viable) | `cargo mutants --workspace --timeout-multiplier 3 -j 4` |
| Mutation score — package-scoped (default) | **80.3%** caught-only (`139/173`), **80.6%** incl. 2 infinite-loop timeouts (`141/175`) | Wall time: **4 m 19 s** (`258.5 s`), 34 missed, 139 caught, 19 unviable, 2 timeouts |
| Mutation score — full-workspace (`--test-workspace=true`) | **83.8%** caught-only (`145/173`), **84.0%** incl. 2 timeouts (`147/175`) | 28 true survivors, 145 caught, 19 unviable, 2 timeouts |
| Mutation score — excluding 4 equivalent/platform-gated survivors | **85.8%** caught-only (`145/169`), **86.0%** incl. 2 timeouts (`147/171`) | 24 actionable gaps remaining (see §3.3) |

### 2.3 Current Warm Baseline and Budget (2026-12-15, `CORE-SIMPLIFY-AUDIT`)

Before this lot the suite ran as 20 test binaries one after the other: **16.5–17.3 s** warm (`cargo test --workspace`, macOS arm64, 10 cores, shared machine at load average ~12). Three causes, measured: cargo's sequential binary execution (running all binaries concurrently alone only reached 9.4 s), ~4,600 `git` spawns at ~11 ms each, half of it the macOS `/usr/bin/git` `xcrun` shim (`<git --exec-path>/git` costs ~4.8 ms; even `/bin/echo` costs ~1.9 ms on this machine), and duplicated real-Git scenarios in the CLI tests. Changes:

- **One integration binary per crate** (`crates/{core,cli}/tests/main.rs`, `autotests = false`): libtest runs every scenario of a crate in parallel. Adding threads beyond the core count gains nothing; the suite is bound by process creation.
- **Fewer `git` spawns per operation**: one `rev-parse` probe for the work-tree root and storage paths, one for HEAD state and in-progress operations in `finish`, and `git log` before any unborn-HEAD probe on board loads (core suite: 3,688 → 3,245 spawns).
- **`git::git_program()`** resolves `<git --exec-path>/git` once per process on macOS when `PATH` resolves `git` to the `/usr/bin/git` shim (plain `git` otherwise, so wrappers and Git for Windows' `cmd/git.exe` `PATH` setup are kept); the test harnesses use the same program.
- **No duplicated CLI scenarios**: `finish_cli.rs` feeds its real outputs to `contracts.rs::check_finish_contract` instead of `contracts.rs` running three more finishes; the failing-gate MCP session is merged into the bad-input session; the release-selection matrix of `update_cli.rs` is owned by the `src/update/tests.rs` unit tests.
- **Two tiers**: a real-boundary scenario that takes 150 ms or more alone (`--test-threads=1`) is `#[ignore = "slow"]` (67 tests: 52 core, 15 CLI; the merge happy path of `finish` stays in the fast tier as its smoke test). `.delivery.toml`, CI (`ci.yml`) and coverage pass `-- --include-ignored`; mutation runs get the equivalent nextest flag `--run-ignored all` from `.cargo/mutants.toml` (§7.2).
- `kalibr-core` sets `doctest = false` (no doctests; the empty rustdoc pass cost ~0.2 s per run).

Measured warm, minimum of 3 runs, same machine and load:

| Binary | Fast tier: tests (ignored), `finished in` | Both tiers: tests, `finished in` |
| --- | --- | --- |
| `kalibr` unit | 43, 0.04 s | 43, 0.04 s |
| `kalibr` integration | 46 (14), 0.50 s | 60, 1.46 s |
| `kalibr-core` unit | 118, 0.05 s | 118, 0.05 s |
| `kalibr-core` integration | 84 (51), 0.87 s | 135, 3.82 s |
| **Wall, whole command** | **1.58 s** (was 16.5–17.3 s) | **5.46 s** |

Budgets (`AGENTS.md`): **2 s** warm for `cargo test --workspace` (fast tier), **8 s** with `-- --include-ignored`. CI keeps its advisory warn thresholds (8 s Ubuntu/macOS, 15 s Windows), now measured on both tiers.

### 2.2 Test Inventory (All 80 Tests)

Runtime classes (measured individually on macOS arm64; process-launch overhead ~4 ms per standalone invocation):
- **`pure` (`< 1 ms` in-process)**: pure memory computation or single tempdir write, zero subprocesses.
- **`fast-io` (`10–60 ms`)**: spawns 1–2 processes (`sh`, `kalibr`, or `git init` without commits).
- **`git-heavy` (`80–450 ms`)**: `TempRepo::new()` + multiple `git` subprocesses (`init`, `config` x3, `add`, `commit`, `worktree`, `rev-parse`, `log`).
- **`slow-wait` (`> 2 s`)**: waits on hardcoded `DRAIN_GRACE` (2 s).

| # | File | Test Name | Level | Platform | Behaviour / Invariant Protected | Runtime Class |
| - | --- | --- | --- | --- | --- | --- |
| 1 | `crates/core/src/config.rs` | `config::tests::init_and_load_round_trip` | Unit | All | `init_in` + `load` round-trips `ProjectConfig::default()` | `pure` (~1 ms) |
| 2 | `crates/core/src/config.rs` | `config::tests::rejects_whitespace_in_trailer` | Unit | All | Rejects space in `trailer` via `ProjectConfig::load` | `pure` (~1 ms) |
| 3 | `crates/core/src/config.rs` | `config::tests::parses_gate_and_pr_mode` | Unit | All | Deserializes `finish_mode = "pr"`, `[gate]`, `[review].required_on` | `pure` (~1 ms) |
| 4 | `crates/core/src/gate.rs` | `gate::tests::expand_command_replaces_all_occurrences` | Unit | All | Replaces every `{{base}}` occurrence; leaves templates without it untouched | `pure` (<1 ms) |
| 5 | `crates/core/src/gate.rs` | `gate::tests::tail_buffer_keeps_untruncated_input` | Unit | All | `TailBuffer` preserves multi-chunk input fitting below `cap` with `truncated=false` | `pure` (<1 ms) |
| 6 | `crates/core/src/gate.rs` | `gate::tests::tail_buffer_truncates_to_end_and_respects_utf8_boundaries` | Unit | All | `TailBuffer` keeps tail and skips split UTF-8 continuation bytes | `pure` (<1 ms) |
| 7 | `crates/core/src/gate.rs` | `gate::tests::tail_buffer_handles_zero_capacity_and_invalid_utf8_bound` | Unit | All | `TailBuffer` handles `cap=0` (empty/non-empty) and U+FFFD expansion cap bound | `pure` (<1 ms) |
| 8 | `crates/core/src/gate.rs` | `gate::tests::validate_base_accepts_and_rejects_expected_refs` | Unit | All | `validate_base` allowlist, rejects empty, leading `-`/`~`, shell metacharacters | `pure` (<1 ms) |
| 9 | `crates/core/src/work_item.rs` | `work_item::tests::portable_path_uses_forward_slashes` | Unit | All | `portable_path` emits `/` separators regardless of OS | `pure` (<1 ms) |
| 10 | `crates/core/src/work_item.rs` | `work_item::tests::parses_valid_item` | Unit | All | `parse_work_item` parses `+++` TOML, defaults `lane = "feature"`, trims leading `\n` | `pure` (<1 ms) |
| 11 | `crates/core/src/work_item.rs` | `work_item::tests::tolerates_crlf_and_bom` | Unit | All | Strips UTF-8 BOM and normalizes CRLF in frontmatter and body | `pure` (<1 ms) |
| 12 | `crates/core/src/work_item.rs` | `work_item::tests::rejects_missing_frontmatter` | Unit | All | Rejects Markdown without opening `+++` (weak: error variant only) | `pure` (<1 ms) |
| 13 | `crates/core/src/work_item.rs` | `work_item::tests::rejects_unterminated_frontmatter` | Unit | All | Rejects missing closing `+++` | `pure` (<1 ms) |
| 14 | `crates/core/src/work_item.rs` | `work_item::tests::rejects_bad_toml_and_missing_fields` | Unit | All | Rejects invalid TOML syntax and missing required fields | `pure` (<1 ms) |
| 15 | `crates/core/src/work_item.rs` | `work_item::tests::find_cycles_reports_two_cycle_and_self_loop` | Unit | All | `find_cycles` finds 2-cycles and self-loops, excludes non-cycle feeders | `pure` (<1 ms) |
| 16 | `crates/core/tests/gate.rs` | `passing_command_succeeds_and_captures_output` | Core-Int | Unix | `run_gate` capture mode returns stdout, stderr, `passed=true`, `exit_code=Some(0)` | `fast-io` (45 ms) |
| 17 | `crates/core/tests/gate.rs` | `failing_command_returns_ok_report_with_exit_code` | Core-Int | Unix | Failing gate is `Ok(GateReport)` with `passed=false`, exit code, stderr | `fast-io` (33 ms) |
| 18 | `crates/core/tests/gate.rs` | `expands_base_from_config_default_and_override` | Core-Int | All | `{{base}}` resolves to `config.base_branch` or `base_override` | `fast-io` (44 ms) |
| 19 | `crates/core/tests/gate.rs` | `missing_gate_returns_gate_not_configured` | Core-Int | All | Missing `[gate]` yields `Error::GateNotConfigured` with config path | `fast-io` (36 ms) |
| 20 | `crates/core/tests/gate.rs` | `rejects_invalid_base_refs` | Core-Int | All | `run_gate` rejects 3 invalid base strings with `Error::InvalidGateBase` | `fast-io` (25 ms) |
| 21 | `crates/core/tests/gate.rs` | `tail_truncation_keeps_the_end_and_bounds_length` | Core-Int | Unix | Live subprocess stdout > `tail_bytes` sets `stdout_truncated` and keeps tail | `fast-io` (36 ms) |
| 22 | `crates/core/tests/gate.rs` | `captures_large_concurrent_stdout_and_stderr_and_records_duration` | Core-Int | Unix | Concurrent stdout+stderr draining avoids pipe deadlock; records `duration_ms` | `git-heavy` (108 ms) |
| 23 | `crates/core/tests/gate.rs` | `inherit_mode_leaves_tails_empty` | Core-Int | Unix | `GateOutput::Inherit` returns empty tails and `truncated=false` | `fast-io` (36 ms) |
| 24 | `crates/core/tests/gate.rs` | `background_process_holding_pipes_does_not_hang_capture` | Core-Int | Unix | Background grandchild holding stdout does not hang past `DRAIN_GRACE` | `slow-wait` (2058 ms) |
| 25 | `crates/core/tests/gate.rs` | `late_background_output_marks_truncated_and_omits_late_bytes` | Core-Int | Unix | Output written after `DRAIN_GRACE` is omitted and `stdout_truncated=true` | `slow-wait` (2052 ms) |
| 26 | `crates/core/tests/gate.rs` | `windows_preserves_embedded_quotes_and_captures_exit_code` | Core-Int | Win | `cmd /S /C` via `raw_arg` preserves quotes and exit code on Windows | `fast-io` (Win) |
| 27 | `crates/core/tests/work_items.rs` | `unborn_head_has_no_delivered_ids` | Core-Int | All | Unborn `HEAD` returns `head_exists=false`, empty `delivered_ids`, ready open items | `git-heavy` (292 ms) |
| 28 | `crates/core/tests/work_items.rs` | `delivered_via_trailer_unblocks_dependents` | Core-Int | All | Removing item + commit with `Work-Item: A` unblocks dependent `B` | `git-heavy` (406 ms) |
| 29 | `crates/core/tests/work_items.rs` | `trailer_key_is_matched_case_insensitively_and_custom_trailer_is_honoured` | Core-Int | All | Case-insensitive trailer match and custom trailer token (`Ship-It`) | `git-heavy` (435 ms) |
| 30 | `crates/core/tests/work_items.rs` | `trailer_text_in_body_paragraph_is_not_counted` | Core-Int | All | `Work-Item: A` in commit body prose does not count as delivered | `git-heavy` (341 ms) |
| 31 | `crates/core/tests/work_items.rs` | `blocked_items_list_unmet_dependencies_sorted` | Core-Int | All | `unmet_dependencies` is sorted and open items stay blocked | `git-heavy` (249 ms) |
| 32 | `crates/core/tests/work_items.rs` | `unknown_dependency_is_unmet` | Core-Int | All | Dependency on nonexistent ID blocks item without creating a cycle | `git-heavy` (272 ms) |
| 33 | `crates/core/tests/work_items.rs` | `reopened_item_with_old_trailer_stays_open_and_blocks_dependents` | Core-Int | All | File present despite old trailer remains open and blocks dependents | `git-heavy` (384 ms) |
| 34 | `crates/core/tests/work_items.rs` | `items_are_sorted_by_priority_rank_then_id` | Core-Int | All | Board ordering: `(priority, rank, id)` | `git-heavy` (265 ms) |
| 35 | `crates/core/tests/work_items.rs` | `duplicate_ids_are_rejected_with_both_paths` | Core-Int | All | Duplicate IDs return `Error::DuplicateWorkItem` before stem check | `git-heavy` (102 ms) |
| 36 | `crates/core/tests/work_items.rs` | `stem_mismatch_is_rejected` | Core-Int | All | Filename stem != `meta.id` returns `Error::InvalidWorkItem` | `git-heavy` (100 ms) |
| 37 | `crates/core/tests/work_items.rs` | `invalid_frontmatter_is_rejected` | Core-Int | All | `Board::load` propagates `parse_work_item` error | `git-heavy` (116 ms) |
| 38 | `crates/core/tests/work_items.rs` | `non_markdown_files_and_directories_are_ignored` | Core-Int | All | Only top-level `*.md` regular files are scanned (non-recursive) | `git-heavy` (194 ms) |
| 39 | `crates/core/tests/work_items.rs` | `missing_work_items_dir_is_an_empty_backlog` | Core-Int | All | Absent `work_items_dir` yields empty `Board` | `git-heavy` (260 ms) |
| 40 | `crates/core/tests/work_items.rs` | `delivering_the_last_item_keeps_the_board_loadable` | Core-Int | All | Delivering last item removes dir in Git; board stays loadable | `git-heavy` (301 ms) |
| 41 | `crates/core/tests/work_items.rs` | `work_item_path_is_repo_relative` | Core-Int | All | `WorkItem.path` is repo-relative (`docs/work-items/A.md`) | `git-heavy` (149 ms) |
| 42 | `crates/core/tests/work_items.rs` | `detects_two_cycle_and_self_loop` | Core-Int | All | `Board::load` reports cycles and marks cycle/feeder items `Blocked` | `git-heavy` (233 ms) |
| 43 | `crates/core/tests/work_items.rs` | `get_unknown_id_is_not_found` | Core-Int | All | `Board::get` returns `WorkItemNotFound` or `Ok` | `git-heavy` (151 ms) |
| 44 | `crates/core/tests/work_items.rs` | `empty_non_repository_directory_is_a_git_error` | Core-Int | All | Non-Git dir fails with `Error::Git` even when `work_items_dir` is absent | `git-heavy` (90 ms) |
| 45 | `crates/core/tests/work_items.rs` | `corrupt_branch_tip_is_an_error_not_unborn` | Core-Int | All | Branch ref pointing to missing SHA returns `Error::Git`, not unborn | `git-heavy` (361 ms) |
| 46 | `crates/core/tests/work_items.rs` | `missing_commit_object_is_an_error_not_unborn` | Core-Int | All | Deleted loose commit object returns `Error::Git`, not unborn | `git-heavy` (411 ms) |
| 47 | `crates/core/tests/work_items.rs` | `detached_head_on_valid_commit_works` | Core-Int | All | Detached `HEAD` resolves `head_exists=true` and scans trailers | `git-heavy` (318 ms) |
| 48 | `crates/core/tests/work_items.rs` | `file_named_head_does_not_break_trailer_scan` | Core-Int | All | Trailing `--` in `git log` avoids ambiguity with file named `HEAD` | `git-heavy` (230 ms) |
| 49 | `crates/core/tests/work_items.rs` | `trailer_format_injection_is_rejected_by_delivered_ids` | Core-Int | All | Rejects Git `--format` injection & invalid trailer tokens in `delivered_ids`/`Board::load` | `git-heavy` (148 ms) |
| 50 | `crates/core/tests/work_items.rs` | `config_validation_rejects_bad_trailers_and_work_items_dirs` | Core-Int | All | `ProjectConfig::load` validates 5 bad trailers, 6 bad `work_items_dir`s, 1 valid pair | `fast-io` (32 ms) |
| 51 | `crates/core/tests/work_items.rs` | `board_load_rejects_escaping_work_items_dir_for_direct_callers` | Core-Int | All | Direct `Board::load` callers cannot bypass `work_items_dir_problem` | `git-heavy` (79 ms) |
| 52 | `crates/core/tests/work_items.rs` | `loads_this_repositorys_own_work_items` | Core-Int | All | Dogfooding: repo's own `docs/work-items/*.md` parse cleanly with 0 cycles | `git-heavy` (303 ms) |
| 53 | `crates/core/tests/work_items.rs` | `subdirectory_of_a_repository_is_not_a_valid_root` | Core-Int | All | `ensure_worktree_root` and `Board::load` reject subdirs, accept top-level | `git-heavy` (267 ms) |
| 54 | `crates/core/tests/work_items.rs` | `linked_worktree_is_a_valid_root` | Core-Int | All | Linked Git worktree (`.git` file) is accepted and loads board + trailers | `git-heavy` (420 ms) |
| 55 | `crates/core/tests/work_items.rs` | `symlinks::work_items_dir_symlinked_outside_the_repository_is_rejected` | Core-Int | Unix | Symlinked `work_items_dir` escaping repo yields `InvalidConfig` | `git-heavy` (157 ms) |
| 56 | `crates/core/tests/work_items.rs` | `symlinks::dangling_work_items_dir_symlink_is_a_read_error` | Core-Int | Unix | Dangling `work_items_dir` symlink yields `ReadFile`, not empty backlog | `git-heavy` (119 ms) |
| 57 | `crates/core/tests/work_items.rs` | `symlinks::dangling_symlink_is_an_error_even_with_trailing_separator_or_dot` | Core-Int | Unix | Path normalization prevents trailing `/` or `/.` bypassing dangling symlink check | `git-heavy` (113 ms) |
| 58 | `crates/core/tests/work_items.rs` | `symlinks::dangling_parent_symlink_is_an_error` | Core-Int | Unix | Dangling ancestor symlink (`docs -> nowhere`) yields `ReadFile` | `git-heavy` (120 ms) |
| 59 | `crates/core/tests/work_items.rs` | `symlinks::missing_leaf_under_parent_symlinked_outside_is_rejected` | Core-Int | Unix | Escaping parent symlink with missing leaf yields `InvalidConfig` | `git-heavy` (109 ms) |
| 60 | `crates/core/tests/work_items.rs` | `symlinks::markdown_symlink_resolving_outside_the_repository_is_rejected` | Core-Int | Unix | Symlinked `*.md` escaping repo yields `InvalidWorkItem` | `git-heavy` (98 ms) |
| 61 | `crates/core/tests/work_items.rs` | `symlinks::symlinks_that_stay_inside_the_repository_are_accepted` | Core-Int | Unix | In-repo file and directory symlinks load normally | `git-heavy` (296 ms) |
| 62 | `crates/cli/tests/gate_cli.rs` | `json_gate_pass_emits_single_envelope` | CLI | Unix | `kalibr --json gate` exit 0, single `schema_version=1, ok=true, passed=true` JSON | `fast-io` (39 ms) |
| 63 | `crates/cli/tests/gate_cli.rs` | `json_gate_failure_propagates_exit_code_with_ok_true_envelope` | CLI | Unix | Failing gate propagates exit 3, emits `ok=true, passed=false`, `--base` override | `fast-io` (32 ms) |
| 64 | `crates/cli/tests/gate_cli.rs` | `json_missing_gate_returns_ok_false_and_nonzero_exit` | CLI | All | Missing `[gate]` emits `ok=false` envelope and non-zero exit | `fast-io` (27 ms) |
| 65 | `crates/cli/tests/gate_cli.rs` | `json_invalid_base_returns_ok_false_and_nonzero_exit` | CLI | All | Invalid `--base` emits `ok=false` envelope and non-zero exit | `fast-io` (28 ms) |
| 66 | `crates/cli/tests/gate_cli.rs` | `hyphen_base_separate_arg_is_rejected_by_clap` | CLI | All | `--base -main` rejected by clap with non-zero exit | `fast-io` (34 ms) |
| 67 | `crates/cli/tests/gate_cli.rs` | `json_hyphen_base_equals_arg_returns_ok_false_and_exit_one` | CLI | All | `--base=-main` bypasses clap flag parse, caught by `validate_base` -> exit 1 + `ok=false` | `fast-io` (32 ms) |
| 68 | `crates/cli/tests/gate_cli.rs` | `human_mode_streams_output_and_writes_summary_to_stderr` | CLI | Unix | Human `gate` streams stdout live and prints failure summary on stderr | `fast-io` (47 ms) |
| 69 | `crates/cli/tests/gate_cli.rs` | `gate_accepts_tilde_base_and_scrubs_inherited_git_env` | CLI | Unix | `--base HEAD~1` works and `GIT_DIR` is scrubbed from gate shell env | `git-heavy` (96 ms) |
| 70 | `crates/cli/tests/gate_cli.rs` | `windows_json_gate_preserves_embedded_quotes_and_exit_code` | CLI | Win | Windows `kalibr --json gate` preserves quotes and exit code 3 | `fast-io` (Win) |
| 71 | `crates/cli/tests/work_items_cli.rs` | `ready_json_lists_ready_items_in_envelope` | CLI | All | `kalibr --json ready` envelope shape, portable `path`, `state="ready"` | `git-heavy` (175 ms) |
| 72 | `crates/cli/tests/work_items_cli.rs` | `board_json_contains_items_delivered_and_cycles` | CLI | All | `kalibr --json board` payload keys (`items`, `delivered`, `cycles`) | `git-heavy` (311 ms) |
| 73 | `crates/cli/tests/work_items_cli.rs` | `show_json_returns_item_and_unknown_id_fails_with_error_envelope` | CLI | All | `kalibr --json show` success + unknown ID `ok=false` error envelope | `git-heavy` (253 ms) |
| 74 | `crates/cli/tests/work_items_cli.rs` | `human_output_is_readable` | CLI | All | Human output smoke checks for `ready`, `board`, `show` | `git-heavy` (417 ms) |
| 75 | `crates/cli/tests/work_items_cli.rs` | `board_reports_cycles` | CLI | All | `board` surfaces `cycles` in JSON and `CYCLES (1)` / `A <-> B` in human mode | `git-heavy` (302 ms) |
| 76 | `crates/cli/tests/work_items_cli.rs` | `ambient_git_environment_does_not_redirect_the_repository` | CLI | All | Leaked `GIT_DIR` pointing at decoy repo does not redirect `kalibr board` | `git-heavy` (347 ms) |
| 77 | `crates/cli/tests/work_items_cli.rs` | `ambient_git_config_overrides_are_ignored` | CLI | All | Leaked `GIT_CONFIG_{COUNT,KEY_0,VALUE_0,PARAMETERS}` do not break `ready` | `git-heavy` (245 ms) |
| 78 | `crates/cli/tests/work_items_cli.rs` | `non_repository_directory_reports_the_git_error_not_init_hint` | CLI | All | `load_board` checks `ensure_worktree_root` before `ProjectConfig::load` | `fast-io` (46 ms) |
| 79 | `crates/cli/tests/work_items_cli.rs` | `subdirectory_with_its_own_config_is_rejected` | CLI | All | Subdirectory containing `.delivery.toml` is still rejected as non-toplevel | `git-heavy` (122 ms) |
| 80 | `crates/cli/tests/work_items_cli.rs` | `linked_worktree_works` | CLI | All | `kalibr --repo <linked> --json ready` succeeds on linked worktree | `git-heavy` (229 ms) |

*(Note: `crates/cli/src/*.rs`, `crates/core/src/{error,git,lib,metrics,review}.rs`, and doctests have **0** tests.)*

### 2.3 Coverage per File (`cargo-llvm-cov 0.9.4`)

| File | Regions | Missed Reg. | Region % | Functions | Func % | Lines | Missed Lines | Line % | Notable Uncovered Production Code |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `crates/cli/src/gate_cmd.rs` | 45 | 4 | 91.11% | 1 | 100.00% | 25 | 3 | 88.00% | Human pass summary (`L26`), signal-kill summary (`L30`) & fallback exit 1 (`L40`) |
| `crates/cli/src/main.rs` | 71 | 35 | **50.70%** | 3 | 66.67% | 51 | 33 | **35.29%** | `init` (`L87-98`), `config` (`L101-110`), `finish`/`stats`/`mcp` (`L118-120`, `L124-129`), human error stderr (`L78-79`) |
| `crates/cli/src/output.rs` | 33 | 1 | 96.97% | 5 | 100.00% | 29 | 0 | 100.00% | `write_json` serializer error closure |
| `crates/cli/src/work_items_cmd.rs` | 134 | 10 | 92.54% | 6 | 100.00% | 77 | 5 | 93.51% | `no ready work items` (`L30-31`), human `DELIVERED` loop (`L58-59`), `show` `source:` line (`L83`) |
| `crates/core/src/config.rs` | 215 | 35 | 83.72% | 21 | 76.19% | 181 | 33 | 81.77% | `default_true` (`L75-77`), `ConfigNotFound` (`L104`), `InvalidToml` (`L111-113`), `init_in` exists guard (`L123-126`), empty `base_branch` (`L163-166`), empty `gate.command` (`L171-174`) |
| `crates/core/src/gate.rs` | 493 | 50 | 89.86% | 23 | 73.91% | 280 | 39 | 86.07% | Spawn/wait/pipe/thread-spawn I/O error paths (`L79-81`, `L86-137`, `L150-160`), `EINTR` retry (`L248-249`), mutex-poison paths (`L244`, `L256-257`) |
| `crates/core/src/git.rs` | 187 | 19 | 89.84% | 15 | 86.67% | 119 | 10 | 91.60% | `git` spawn error (`L68-70`), canonicalize error (`L98-100`), non-`Git` error pass-through (`L133`, `L146`, `L149`) |
| `crates/core/src/work_item.rs` | 650 | 53 | 91.85% | 52 | 88.46% | 415 | 42 | 89.88% | `Priority::as_str` P1–Waiting & `Display` (`L26-37`), `WorkItemState::Delivered` & `Display` (`L53`, `L59-61`), empty `id` (`L177`), `load_with_top_level` validation (`L217-220`), non-`NotFound` metadata error (`L245`, `L283-287`) |
| **TOTAL** | **1828** | **207** | **88.68%** | **126** | **84.13%** | **1177** | **165** | **85.98%** | *(Note: `cargo-llvm-cov` counts inline `#[cfg(test)]` modules inside `src/`, e.g. `work_item.rs:510,525` panic lines.)* |

### 2.4 Mutation Results per File (`cargo-mutants 27.1.0`)

Baseline run: `cargo mutants --workspace --timeout-multiplier 3 -j 4` (auto-timeout 23 s, wall time **4 m 19 s**). Second pass: `--iterate --test-workspace=true` on the 36 missed/timed-out mutants (wall time **2 m 13 s**) to separate package-scoped blind spots from true workspace survivors.

| File | Total | Unviable | Timeout | Caught (pkg) | Missed (pkg) | Score (pkg)\* | Caught (ws) | Missed (ws) | Score (ws)\* |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `crates/cli/src/gate_cmd.rs` | 3 | 0 | 0 | 2 | 1 | 66.7% | 2 | 1 | 66.7% |
| `crates/cli/src/main.rs` | 3 | 1 | 0 | 2 | 0 | 100.0% | 2 | 0 | 100.0% |
| `crates/cli/src/output.rs` | 5 | 2 | 0 | 3 | 0 | 100.0% | 3 | 0 | 100.0% |
| `crates/cli/src/work_items_cmd.rs` | 11 | 1 | 0 | 8 | 2 | 80.0% | 8 | 2 | 80.0% |
| `crates/core/src/config.rs` | 20 | 3 | 0 | 14 | 3 | 82.4% | 14 | 3 | 82.4% |
| `crates/core/src/gate.rs` | 77 | 3 | 2 | 56 | 16 | 77.8% | 57 | 15 | 79.2% |
| `crates/core/src/git.rs` | 21 | 0 | 0 | 18 | 3 | 85.7% | 19 | 2 | 90.5% |
| `crates/core/src/work_item.rs` | 54 | 9 | 0 | 36 | 9 | 80.0% | 40 | 5 | 88.9% |
| **TOTAL** | **194** | **19** | **2** | **139** | **34** | **80.3%** | **145** | **28** | **83.8%** |

*\*Score = `caught / (caught + missed)`. Counting the 2 infinite-loop timeouts (`gate.rs:313`, `gate.rs:321`) as killed yields **80.6%** (pkg) and **84.0%** (ws). `error.rs`, `lib.rs`, `metrics.rs`, and `review.rs` currently contain only data types/constants and generated 0 mutants.*

---

## 3. Findings

### 3.1 The Coverage-vs-Mutation Paradox in This Repo

Neither metric alone is sufficient for `kalibr`:
- **High coverage, low assertion strength**: `crates/core/src/gate.rs` (`TailBuffer`) had 100% line coverage across lines 269–327, yet **10 mutants survived** (including `overflow > 0` → `overflow < 0`, which turns the bounded ring buffer into an unbounded RAM leak masked by `snapshot()`). Similarly, `work_items_cmd.rs:50` (`i.state == state` → `!=`) was 100% covered, yet survived because `seeded()` had symmetric counts (`1 READY`, `1 BLOCKED`).
- **100% mutation score, 35% line coverage**: `crates/cli/src/main.rs` scored **100.0%** in `cargo-mutants` (2 caught, 0 missed, 1 unviable) because `cargo-mutants` replaces whole function bodies (`main`, `run`) rather than individual `match` arms — completely missing that `kalibr init`, `kalibr config`, `kalibr finish`, `kalibr stats`, and `kalibr mcp` have **zero tests**.

### 3.2 Redundancy & Subsumption Analysis ("Tests That Eat Each Other")

Using the mutant kill logs from `mutants.out/log/*` (accounting for `cargo test`'s fail-fast ordering across binaries: unit tests run first and abort before integration binaries, so cross-binary attribution is verified from source assertions rather than fail-fast counts alone), we found **10 overlapping groups** plus **~440 lines of duplicated harness code**:

| Group | Overlapping Tests | Empirical Evidence (Kills / Assertions) | Decision | Estimated Savings |
| --- | --- | --- | --- | --- |
| **G1. Trailer validation** | `config::tests::rejects_whitespace_in_trailer` vs `work_items.rs::config_validation_rejects_bad_trailers_and_work_items_dirs` vs `work_items.rs::trailer_format_injection_is_rejected_by_delivered_ids` | `rejects_whitespace_in_trailer` is 100% subsumed by `config_validation` (which doesn't even use Git). `trailer_format_injection` spawns a full Git repo + commit to loop 7 strings that fail before calling Git. | **Merge** `rejects_whitespace_in_trailer` + `config_validation` into `config::tests` (pure/tempdir); move exhaustive token matrix to `git::tests::is_valid_trailer_token`; keep 1-case defense-in-depth check in `work_items.rs`. | −1 test, ~120 ms seq, stronger unit boundary |
| **G2. Invalid `--base` ref** | `gate::tests::validate_base_accepts_and_rejects_expected_refs` (9 cases) vs `gate.rs::rejects_invalid_base_refs` (3 cases, runs `git init`) vs `gate_cli.rs::json_invalid_base` & `json_hyphen_base_equals_arg` | Unit test kills all 8 `validate_base` mutants in `<1 ms`. `gate.rs::rejects_invalid_base_refs` kills 0 unique mutants. Both CLI JSON tests hit the exact same `Error::InvalidGateBase` -> exit 1 path. | **Keep** unit test; slim `gate.rs` to 1 non-Git test proving `sh` is never spawned (sentinel file not created); **merge** `json_invalid_base` into `json_hyphen_base_equals_arg` (`--base=-main` proves both clap bypass and JSON error wiring). | −1 CLI test, −1 `git init`, ~50 ms seq |
| **G3. Cycle detection** | `work_item::tests::find_cycles_reports_two_cycle_and_self_loop` vs `work_items.rs::detects_two_cycle_and_self_loop` vs `work_items_cli.rs::board_reports_cycles` | Unit test and core-int test build the **exact same 4-node graph** (`A<->B`, self-loop, feeder). Unit test kills all 5 `find_cycles` mutants in `<1 ms`; CLI test uniquely kills `work_items_cmd.rs:60` (`!board.cycles.is_empty()`). Core-int test kills **0 unique mutants**. | **Delete** `work_items.rs::detects_two_cycle_and_self_loop` (keep unit test + expand with property tests; keep CLI test). | −1 Git test, −233 ms seq (−6 git forks) |
| **G4. Frontmatter errors** | `work_item::tests::rejects_*` (3 unit tests) vs `work_items.rs::invalid_frontmatter_is_rejected` | `invalid_frontmatter_is_rejected` spawns `git init` + 3 `git config` + `rev-parse` solely to check a single `?` propagation already exercised by `stem_mismatch` & `duplicate_ids`. Kills **0 unique mutants**. | **Delete** `work_items.rs::invalid_frontmatter_is_rejected`; strengthen `work_item::tests::rejects_missing_frontmatter` to kill `work_item.rs:144`. | −1 Git test, −116 ms seq (−5 git forks) |
| **G5. Gate stdout truncation** | `gate.rs::tail_truncation_keeps_the_end_and_bounds_length` vs `gate.rs::captures_large_concurrent_stdout_and_stderr_and_records_duration` | `tail_truncation` kills **0 unique mutants**; `captures_large_concurrent` already tests bounded truncation on both stdout and stderr (and uniquely kills `duration_ms` / concurrent drain). | **Delete** `tail_truncation_keeps_the_end_and_bounds_length`; strengthen `captures_large_concurrent` to assert `.ends_with(...)`. | −1 test, −36 ms seq |
| **G6. Gate background-pipe grace** | `gate.rs::background_process_holding_pipes_does_not_hang_capture` (2058 ms) vs `gate.rs::late_background_output_marks_truncated_and_omits_late_bytes` (2052 ms) | Both wait the full 2 s `DRAIN_GRACE`, both exit 7, both assert `stdout_truncated`. Neither kills a mutant the other doesn't. | **Merge** into 1 test (`echo before; (sleep 1 && printf late) & exit 7`) using injectable `drain_grace = 150 ms` via `run_gate_with_grace`. | −1 test, **−3,900 ms seq / −1,900 ms wall time** |
| **G7. Gate core vs CLI mirror** | `gate.rs::{passing,failing,missing_gate,expands_base,windows_preserves_embedded_quotes}` vs `gate_cli.rs::{json_gate_pass,json_gate_failure,json_missing_gate,windows_json_gate}` | Both layers run `git init` (unneeded!) and assert identical report fields. `passing` uniquely kills `gate.rs:142` (`&&` -> `||` drain loop). `windows_preserves_embedded_quotes` and `windows_json_gate` run the exact same command. | **Keep** core-int tests (after dropping `git init` from `gate.rs` harness); **delete** duplicate `gate_cli.rs::windows_json_gate` (or keep only CLI on Windows) and narrow CLI tests strictly to envelope/exit-code/stdio wiring. | −1 Win test, −18 unneeded `git init` spawns (~350 ms seq) |
| **G8. Linked worktree** | `work_items.rs::linked_worktree_is_a_valid_root` (420 ms) vs `work_items_cli.rs::linked_worktree_works` (229 ms) | CLI test exercises zero CLI-specific code beyond `ready_json_lists_ready_items_in_envelope`; kills **0 unique mutants**. | **Delete** `work_items_cli.rs::linked_worktree_works` (keep core test). | −1 Git+CLI test, −229 ms seq (−7 forks) |
| **G9. Trivial single-assertion Git repos** | `work_items.rs::work_item_path_is_repo_relative` (149 ms), `get_unknown_id_is_not_found` (151 ms), `missing_work_items_dir_is_an_empty_backlog` (260 ms), `symlinks::dangling_work_items_dir_symlink_is_a_read_error` (119 ms) | Each spins up a full `git init` repo for 1 assertion already exercised in `delivering_the_last_item_keeps_the_board_loadable`, `unborn_head_has_no_delivered_ids`, and `dangling_symlink_is_an_error_even_with_trailing_separator_or_dot`. All kill **0 unique mutants**. | **Fold** `path` check into `unborn_head`, `cycles.is_empty()` into `delivering_the_last_item`, `Board::get` into a `<1 ms` unit test, and `"docs/work-items"` into `dangling_symlink_is_an_error_even_with_trailing_separator_or_dot`. | −4 Git tests, **−679 ms seq** (−20 git forks) |
| **G10. Pure logic run through Git** | `work_items.rs::{blocked_items_list_unmet_dependencies_sorted, unknown_dependency_is_unmet, items_are_sorted_by_priority_rank_then_id}` (786 ms total) + 4 `seeded()` read-only tests in `work_items_cli.rs` (1,156 ms total) | The 3 core tests test pure in-memory dependency/sort logic via 3 full `git init + commit` repos. The 4 CLI tests recreate identical `seeded()` repos 4 times for read-only commands. | Extract pure `resolve_board(...)` in `work_item.rs` and move those 3 to `<1 ms` unit tests; share one `OnceLock<TempRepo>` read-only fixture across read-only CLI tests. | **~1,500 ms seq saved** (~40 git forks eliminated) |

**Harness duplication finding**: `TempRepo` is copy-pasted **5 times** (~440 LOC total) across `crates/core/src/config.rs`, `crates/core/tests/gate.rs`, `crates/core/tests/work_items.rs`, `crates/cli/tests/gate_cli.rs`, and `crates/cli/tests/work_items_cli.rs`. Worse, the copies have drifted:
- `gate.rs:13-25` and `gate_cli.rs:11-23` hand-copy `GIT_ENV_VARS` instead of calling `kalibr_core::git::scrub_git_env`, and **both omit `GIT_CONFIG`**; both place `.empty-gitconfig` *inside* the repo root; both run `git init` even though `run_gate` never uses Git.
- `config.rs:209-220` lacks an atomic counter and lacks a `Drop` guard (leaking `/tmp/kalibr-test-*` on panic).
- **Fix**: create a tiny shared test-support module (`crates/core/tests/common/mod.rs` and `crates/cli/tests/common/mod.rs`, or a `dev`-only `test-support` helper) using exclusive `create_dir`, RAII `Drop`, `kalibr_core::git::scrub_git_env`, and separate `TempDir` (no Git) vs `TempRepo` (Git) builders.

**Total estimated savings from redundancy cleanup**: deleting/merging **12 tests** + injectable `DRAIN_GRACE` + pure `resolve_board` + shared read-only CLI fixture saves **~7.1 s sequential / ~2.7 s wall time** (dropping warm `cargo test --workspace` from **6.73 s → ~3.8–4.0 s**, restoring > 60% headroom under the 10 s budget for the 9 upcoming work items).

### 3.3 Complete Analysis of Every Surviving Mutant (All 34 Missed + 2 Timeouts)

Every mutant from `mutants.out/missed.txt` and `mutants.out/timeout.txt` is classified below:

| # | Mutant (`file:line`) | Scope | Classification | Unprotected Behaviour & How to Kill | Target Level |
| - | --- | --- | --- | --- | --- |
| 1 | `crates/cli/src/gate_cmd.rs:39` `(1..=255).contains(&c)` → `true` | Both | **Equivalent** | In `else` of `if report.passed`, `c != 0` always; `u8::try_from(c).unwrap_or(1)` already maps `<0` and `>255` to `1`. (Real gap nearby: signal kill `exit_code: None` at `L30, L40`.) | None (keep/document) |
| 2 | `crates/cli/src/work_items_cmd.rs:50` `==` → `!=` in `board` | Both | **Real gap (bug-hiding)** | Swaps READY and BLOCKED groups in human `board` output; survived because `seeded()` has 1 READY + 1 BLOCKED and test only checks counts. Assert asymmetric counts or item placement under headings. | CLI (`work_items_cli.rs`) |
| 3 | `crates/cli/src/work_items_cmd.rs:82` delete `!` in `show` | Both | **Real gap** | Prints empty `source: ` when `source` is empty and omits `source:` when populated. Assert `!show.contains("source:")` when empty AND test item with `source = [...]`. | CLI (`work_items_cli.rs`) |
| 4 | `crates/core/src/config.rs:76` `default_true` → `false` | Both | **Real gap (invariant!)** | `[review]` table omitting `cross_family` would silently disable cross-family review! Parse `[review]\nrequired_on = ["a"]` and assert `cross_family == true`. | Unit (`config.rs`) |
| 5 | `crates/core/src/config.rs:122` delete `!` in `init_in` | Both | **Real gap** | `init_in` overwrite guard (`exists() && !force`) never exercised because `init_in` is only called on empty dir. Call `init_in` twice (`force=false` → `Err`, `force=true` → `Ok`). | Unit (`config.rs`) |
| 6 | `crates/core/src/config.rs:187` `default_config_template` → `""` | Both | **Real gap** | Empty string deserializes to `ProjectConfig::default()` via serde defaults, so `init_in` writing 0 bytes went unnoticed! Assert template contains expected keys. | Unit (`config.rs`) |
| 7 | `crates/core/src/gate.rs:13` `16 * 1024` → `16 + 1024` | Both | **Real gap (contract)** | Documented 16 KiB `DEFAULT_TAIL_BYTES` could silently shrink to 1,040 B. Assert `DEFAULT_TAIL_BYTES == 16 * 1024`. | Unit (`gate.rs`) |
| 8 | `crates/core/src/gate.rs:13` `16 * 1024` → `16 / 1024` | Pkg-only | **Cross-crate gap** | Killed only by `gate_cli.rs` (since `0` empties stdout). Same unit assertion as #7 kills it in `crates/core`. | Unit (`gate.rs`) |
| 9 | `crates/core/src/gate.rs:230` Windows `shell_command` → `Default::default()` | Both (Unix) | **Platform-gated (false survivor on Unix)** | Inside `#[cfg(windows)]`; stripped by `rustc` on macOS/Linux (and unviable on Windows since `Command: !Default`). Exclude Windows-only items on Unix or test on Windows. | `.cargo/mutants.toml` |
| 10 | `crates/core/src/gate.rs:248` `Interrupted` guard → `false` | Both | **Real gap** | `EINTR` retry loop in `read_tail_into<R: Read>` is untested despite already taking generic `R: Read`. Add fake `Read` yielding `Interrupted` then bytes. | Unit (`gate.rs`) |
| 11 | `crates/core/src/gate.rs:248` `Interrupted` guard → `true` | Both | **Real gap** | Non-`Interrupted` read errors would spin forever instead of returning `Err`. Add fake `Read` returning `ErrorKind::BrokenPipe` and assert `Err`. | Unit (`gate.rs`) |
| 12 | `crates/core/src/gate.rs:248` `==` → `!=` in `read_tail_into` | Both | **Real gap** | Killed by the same fake-`Read` unit test as #10–#11. | Unit (`gate.rs`) |
| 13 | `crates/core/src/gate.rs:286` delete `!` in `TailBuffer::push` | Both | **Real gap** | Exact-fit chunk (`bytes.len() == cap` into empty buffer) falsely sets `truncated = true`. Killed by exact-fit unit / property test. | Unit / Prop (`gate.rs`) |
| 14 | `crates/core/src/gate.rs:286` `>` → `>=` in `TailBuffer::push` | Both | **Real gap** | Same exact-fit boundary (`bytes.len() == cap`) falsely sets `truncated = true`. Killed by exact-fit unit / property test. | Unit / Prop (`gate.rs`) |
| 15 | `crates/core/src/gate.rs:290` `-` → `/` in `TailBuffer::push` | Both | **Real gap** | Coincidental test inputs (`3-2 == 3/2 == 1`, `6-4` masked by `snapshot`). Pushing `"abcdefg"` into `cap=4` or property test kills immediately. | Unit / Prop (`gate.rs`) |
| 16 | `crates/core/src/gate.rs:294` `>` → `<` in `TailBuffer::push` | Both | **Real gap (OOM bug!)** | `overflow < 0` is always false for `usize`, disabling `buf.drain(..overflow)` and turning `TailBuffer` into an unbounded RAM buffer — masked by `snapshot()` on small inputs! Assert `tb.buf.len() <= tb.cap` after incremental pushes. | Unit / Prop (`gate.rs`) |
| 17 | `crates/core/src/gate.rs:302` `\|\|` → `&&` in `TailBuffer::snapshot` | Both | **Equivalent** | Fast-path optimization only: when `cap == 0`, `push` keeps `buf` empty; when `buf` is empty, body returns `(String::new(), self.truncated)` identically. | None (equivalent) |
| 18 | `crates/core/src/gate.rs:312` `skip < bytes.len()` → `<=` | Both | **Real gap (panic!)** | Out-of-bounds panic when truncated buffer holds 1–3 continuation bytes (`[0x80, 0x80]`, `cap=2`). Killed by raw-byte property test. | Unit / Prop (`gate.rs`) |
| 19 | `crates/core/src/gate.rs:312` `skip < 3` → `<=` | Both | **Real gap** | 4 consecutive continuation bytes `[0x80; 4]` would all be silently dropped instead of emitting `\u{FFFD}` for the 4th. Add explicit 4-continuation-byte unit test. | Unit (`gate.rs`) |
| 20 | `crates/core/src/gate.rs:318` `decoded.len() > self.cap` → `>=` | Both | **Real gap** | Exact-fit untruncated input (`decoded.len() == cap`) falsely flips `truncated = true`. Killed by exact-fit unit / property test. | Unit / Prop (`gate.rs`) |
| 21 | `crates/core/src/gate.rs:319` `-` → `/` in `TailBuffer::snapshot` | Both | **Real gap** | Coincidental `4-2 == 4/2` in `tb_invalid`; fails `out.len() <= cap` on `[0xFF, 0xFF, b'a', b'b', b'c']` (`cap=5`). Killed by raw-byte property test. | Unit / Prop (`gate.rs`) |
| 22 | `crates/core/src/gate.rs:320` `start < decoded.len()` → `<=` | Both | **Equivalent** | `str::is_char_boundary(decoded.len())` is always `true` in Rust stdlib, so the loop exits identically at `start == decoded.len()`. | None (equivalent) |
| 23 | `crates/core/src/git.rs:33` replace `scrub_git_env` with `()` | Pkg-only | **Cross-crate gap** | Zero `crates/core` tests verify `scrub_git_env` (only CLI tests do). Add direct unit/core test verifying `GIT_DIR` and `GIT_CONFIG_*` removal. | Unit / Core-Int (`git.rs`) |
| 24 | `crates/core/src/git.rs:41` `\|\|` → `&&` in `scrub_git_env` | Both | **Real gap (leak!)** | Always false, so `GIT_CONFIG_KEY_*` and `GIT_CONFIG_VALUE_*` are never removed! CLI test missed it because removing `GIT_CONFIG_COUNT` alone stopped Git from reading them. Extract `is_indexed_git_config_var(name)` and unit-test both prefixes independently. | Unit (`git.rs`) |
| 25 | `crates/core/src/git.rs:88` `ensure_git_repo` → `Ok(())` | Both | **Near-equivalent / untested pub API** | Only called in `head_exists()`, where `rev-parse HEAD^{commit}` already fails on non-repos. Either unit/core-test `pub fn ensure_git_repo` directly or remove the redundant `git` subprocess from `head_exists()`. | Core-Int (`work_items.rs`) or refactor |
| 26–27 | `crates/core/src/work_item.rs:24` `Priority::as_str` → `""` / `"xyzzy"` | Pkg-only | **Cross-crate gap** | Only tested via `work_items_cli::human_output_is_readable` (and only `P0`). Add unit test covering all 5 variants (`p0`, `p1`, `p2`, `later`, `waiting`). | Unit (`work_item.rs`) |
| 28 | `crates/core/src/work_item.rs:36` `Display for Priority` → `Ok(())` | Both | **Real gap** | Completely untested `Display` impl. Assert `p.to_string() == p.as_str()` in same unit test. | Unit (`work_item.rs`) |
| 29–30 | `crates/core/src/work_item.rs:50` `WorkItemState::as_str` → `""` / `"xyzzy"` | Pkg-only | **Cross-crate gap** | Only tested via CLI (and never `Delivered`). Add unit test covering all 3 variants. | Unit (`work_item.rs`) |
| 31 | `crates/core/src/work_item.rs:60` `Display for WorkItemState` → `Ok(())` | Both | **Real gap** | Completely untested `Display` impl. Assert `s.to_string() == s.as_str()` in same unit test. | Unit (`work_item.rs`) |
| 32 | `crates/core/src/work_item.rs:144` `first.trim_end() == "+++"` → `true` | Both | **Real gap (parser bug!)** | Allows arbitrary non-`+++` first line before TOML + closing `+++` to parse as valid! Survived because `rejects_missing_frontmatter` had no `+++` anywhere and didn't check the error message. Test `"preamble\nid = \"A\"\ntitle = \"T\"\npriority = \"p0\"\n+++\n"` → `Err`. | Unit (`work_item.rs`) |
| 33 | `crates/core/src/work_item.rs:244` `source.kind() == NotFound` → `true` (`check_existing_ancestors`) | Both | **Real gap** | Treats `ENOTDIR`/`EACCES` on ancestor as empty backlog instead of `Error::ReadFile`. Create regular file `docs` (so `docs/work-items` triggers `ENOTDIR`) and assert `Err(Error::ReadFile { .. })`. | Core-Int (`work_items.rs`) |
| 34 | `crates/core/src/work_item.rs:279` `source.kind() == NotFound` → `true` (`scan_work_items_dir`) | Both | **Equivalent (subsumed by `check_existing_ancestors`)** | `check_existing_ancestors` loops over every component including the leaf `dir`, hitting the same `fs::symlink_metadata(dir)` non-`NotFound` error and returning the same `Error::ReadFile`. | None (equivalent; or simplify) |
| T1–T2 | `crates/core/src/gate.rs:313, 321` `skip += 1` / `start += 1` → `*=` | Both | **Killed (infinite-loop timeout)** | Both loops are genuinely exercised (`0 *= 1` and `start *= 1` spin forever). No gap; consider rewriting with `iter().take(3).take_while(...)` / `ceil_char_boundary` (stabilized in Rust 1.91, check MSRV 1.88) if timeout noise matters. | None (killed) |

**Summary of 34 missed mutants**: **4** equivalent/platform-gated (#1, #9, #17, #22; plus #34 functionally equivalent = **5** total), **6** cross-crate-only (#8, #23, #26–27, #29–30), **1** untested pub API / redundant call (#25), and **22** unambiguous real test gaps. Fixing those gaps raises full-workspace mutation score from **83.8% → ~97%** (of non-equivalent mutants).

#### Post-`TEST-MUTANT-GAPS-CORE` Core Survivor Classification

On `main` (`77f8c54`, after `CORE-REVIEW-POLICY`, `CORE-DOCTOR-CHECK`, `CORE-ATOMIC-FINISH`, and `TEST-HARNESS-AND-SPEED`), a baseline `cargo mutants --test-workspace true` run on `config.rs`, `gate.rs`, `git.rs`, and `work_item.rs` tested **251** mutants (`179` caught, `41` missed, `3` timeouts, `28` unviable):

| File | Baseline (`--test-workspace true`) | Targeted & Verified Fail-First | Known Remaining Survivors (Classified) |
| --- | --- | --- | --- |
| `crates/core/src/config.rs` | 14 caught / 3 missed / 3 unviable (`82.4%`) | All 3 missed (`default_true`, `init_in` `!force`, `default_config_template`) | None |
| `crates/core/src/gate.rs` | 57 caught / 15 missed / 2 timeouts / 4 unviable (`79.2%`) | 12 missed (`DEFAULT_TAIL_BYTES`, `read_tail_into` x3, `TailBuffer` x8) | 1 platform-gated (`shell_command` `#[cfg(windows)]`), 2 equivalent (`TailBuffer::snapshot` `cap == 0 \|\| buf.is_empty()` and `start < decoded.len()`), 2 infinite-loop timeouts (`skip += 1`, `start += 1`) |
| `crates/core/src/git.rs` | 67 caught / 19 missed / 1 timeout / 11 unviable (`77.9%`) | 14 missed + 1 timeout (`is_indexed_git_config_var`, `ensure_git_repo`, `PrivateDir::create_in` x2 + `Drop`, `config_flag`, `WorkTreeSnapshot::capture` x3, `normalize_index` + `worktree_has`, `alternate_entry` x2, `GitRun::diagnostic` x2) | 1 platform-gated (`private_dir_builder` `#[cfg(not(unix))]`), 2 equivalent (`config_flag` `i + 1` → `i * 1` before `.trim()`; `normalize_index` `e.len() > 2` → `>= 2` on `git ls-files`), 1 infinite-loop timeout (`PrivateDir::create_in` `AlreadyExists` guard → `true`), 1 residual diagnostic-only (`run_git` `BrokenPipe` `!=` → `==`, both arms return `Err(Error::Git)`). Counts do not reconcile exactly: the baseline's single timeout appears in both columns. Exact figures await the next full mutation run |
| `crates/core/src/work_item.rs` | 41 caught / 4 missed / 10 unviable (`91.1%`) | 2 missed (`Display` for `Priority` & `WorkItemState`, plus `as_str` & `find_cycles` 512-graph oracle & `ENOTDIR` ancestor test) | 2 individually equivalent redundant-guard pair on Unix, equivalent for the tested `ENOTDIR` scenario only, since broader equivalence across other filesystem errors and symlink resolution is unproven (`check_existing_ancestors` `source.kind() == NotFound` → `true` and `scan_work_items_dir` `source.kind() == NotFound` → `true`: mutating either guard alone still returns `Err(Error::ReadFile)` via the other; `check_existing_ancestors` also rejects non-dir ancestors on Windows) |

Additional pure-function survivors observed on `check.rs` (partial run before cancellation) and verified by hand on `check.rs` and `review.rs`:
- **Killed (verified fail-first)**: `Severity::Display` / `Severity::as_str`, `CheckReport::from_findings` asymmetric counts, `find_malformed_gate_placeholders` `end + 2` (`-`/`*`), `has_acceptance_heading` / `parse_opening_fence` / `is_closing_fence` 3-vs-4 space indentation, tab separator, `< 3` fence run, and backtick info-string rules; `ReviewStatus::as_str` / `is_satisfied`, `validate_work_item_file_name` (all 4 clauses), and `glob::segment_match` backtracking (`star_pi`/`star_ti` `-`/`*` on `star`).
- **Classified equivalent**:
  - `crates/core/src/check.rs` `find_malformed_gate_placeholders` (`end < open` → `end <= open`): `end` matches `"}}"` and `open` matches `"{{"`, which can never start at the same byte offset, so `end != open` always.
  - `crates/core/src/review.rs` `glob::segment_match` (`pi = star_pi + 1` → `star_pi * 1` and `ti = star_ti + 1` → `star_ti * 1`): re-entering `p[star_pi] == '*'` or replaying the already-failing prefix from `star_ti` converges to the exact same state on the next loop/backtrack step.

*(Note: the final full-workspace `cargo-mutants` re-run was not executed after adding these tests; every new/extended test was verified fail-first by hand against its targeted mutant or defect.)*

### 3.4 Flakiness, Portability, Invariant, and Hygiene Risks

1. **Timing flake & 2 s drag in `crates/core/tests/gate.rs:379-449`**: `late_background_output_marks_truncated_and_omits_late_bytes` pits `sleep 4` against hardcoded `DRAIN_GRACE = 2s`. Under CI CPU contention, a slow shell launch or scheduler stall can flip `stdout_truncated` or let `late` leak before snapshot; if the test panics before `echo $! > bg.pid`, `sleep 30` leaks.
2. **Non-POSIX `sleep 0.02` & timing assertion in `crates/core/tests/gate.rs:320, 339`**: Fractional `sleep` fails on strict POSIX/BusyBox shells, and `duration_ms >= 10` is sensitive to coarse VM timers.
3. **Missing central-invariant test (`delivery_on_unmerged_branch_does_not_unblock_dependency`)**: No test in `crates/core/tests/work_items.rs` creates a valid `<trailer>: <ID>` commit on an **unmerged side branch** to prove `delivered_ids` ignores commits unreachable from `HEAD` and unblocks dependents only after merging into `HEAD` (directly protecting `AGENTS.md` Invariant 1; surfaced in the cross-check in §10).
4. **Windows loose-object deletion (`crates/core/tests/work_items.rs:453`) — verified non-issue on NTFS**: Originally flagged as a Windows `PermissionDenied` risk, but Windows CI is green because Rust's stdlib (`library/std/src/sys/fs/windows.rs`, well before MSRV 1.88) deletes files via `SetFileInformationByHandle` with `FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE`. Residual risk is limited to non-NTFS volumes (FAT32/exFAT/legacy SMB) that fall back to legacy Win32 `DeleteFile`; no urgent fix needed.
5. **Windows blind spot (18 of 80 tests skipped)**: 7 of 10 Unix tests in `gate.rs`, 4 of 8 in `gate_cli.rs`, and all 7 symlink tests in `work_items.rs` are `#[cfg(unix)]`. `GateOutput::Inherit`, concurrent stdout/stderr draining, truncation, and `scrub_git_env` inside `kalibr gate` are never exercised on Windows CI. (Also note `docs/architecture.md:34` still says *"the Windows execution path is untested in CI"*, which is now stale because `.github/workflows/ci.yml` has a `windows` job.)
6. **Non-exclusive temp dirs & leak on panic (`crates/core/src/config.rs:209-220`)**: Uses `SystemTime::now()` without an atomic sequence counter and without a `Drop` guard.
7. **Untested CLI subcommands (`crates/cli/src/main.rs` 35.3% line coverage)**: `kalibr init` (human/`--json`/`--force`), `kalibr config`, `kalibr finish|stats|mcp` (`NotImplemented` envelopes), human-mode stderr errors, `gate` human pass/signal summaries, `ready` empty message, `board` delivered human listing, and `show` `source:` rendering have zero tests.
8. **JSON contract policy tension (`contracts.rs` vs `README.md:266`)**: `README.md:266` tells consumers to ignore unknown fields because additive keys are permitted within `schema_version = 1`, whereas `CORE-ARCH-INVARIANTS`'s `contracts.rs` fails on *both* removed and added keys with a single "bump `schema_version` or document" message. Producer-side exact-key checks should be kept as a documentation gate, but their diagnostic must distinguish breaking removals (`bump schema_version`) from additive fields (`document in docs/architecture.md and update contracts.rs`).
9. **Test-time budget & harness proliferation across wave 2**: Local warm runtime is **6.73 s** before wave 2 and reaches **~7.9 s** (~128 tests: ~5.5 s + ~2.4 s `CORE-REVIEW-POLICY`) once the 4 in-flight lots merge — while adding 4 more `TempRepo` copies (`check.rs`, `review.rs`, `json_robustness.rs`, `contracts.rs`) for ~9 copies total.

---

## 4. Target Strategy

### 4.1 Test Shape: Functional-Core / Thin-Shell Diamond (Modified Trophy)

Neither a classic **Testing Pyramid** (Mike Cohn — 70% mocked unit / 20% integration / 10% E2E) nor a frontend **Testing Trophy** (Kent C. Dodds) fits `kalibr` verbatim:
- **Why not a mocked unit pyramid**: `kalibr`'s core value *is* deterministic orchestration of real Git (`git log --format=%(trailers:...)`, `rev-parse --show-toplevel`, linked worktrees, rebases, trailers), real filesystems (symlinks, deleted `work_items_dir`, atomic receipts), and real OS subprocesses (`sh`/`cmd`, concurrent pipe draining, signal exit codes). Mocking `git` or `Command` would create brittle tests coupled to exact CLI flags while missing real Git semantics (like `HEAD` file ambiguity, unborn vs corrupt ref, or `GIT_CONFIG_COUNT` interaction) — violating `AGENTS.md`'s rule against single-implementation traits.
- **Why not an E2E-only CLI suite**: Spawning `kalibr` + `git init` for every edge case already costs 250–435 ms per test and puts the workspace at 6.73 s with only 5 commands shipped. Combinatorial logic (frontmatter parsing, `TailBuffer` UTF-8 boundaries, cycle detection, glob matching, model-family classification, retro statistics) belongs in `< 1 ms` pure tests.

**Recommended shape for `kalibr`** — a **4-layer Diamond** anchored on a strict *Functional Core, Imperative Shell* split:

```text
          ▲  1. CLI & MCP Wire Contracts (crates/cli/tests/)       ~15% of tests
         ╱ ╲    Exit codes, Envelope<T> JSON schema_version=1,
        ╱   ╲   clap usage errors, stdout/stderr routing, stdio MCP.
       ╱─────╲
      ╱       ╲  2. Core Boundary Integration (crates/core/tests/) ~35% of tests
     ╱  CORE   ╲    Real temp Git repos, linked worktrees, real shells,
    ╱  BOUNDARY ╲   symlinks, atomic finish, arch invariants.
   ╱─────────────╲
   ╲   PURE CORE  ╱ 3. Pure Unit + Property Tests (crates/core/src) ~45% of tests
    ╲   & PROPS  ╱     Parsers, TailBuffer, graph/cycle resolution,
     ╲──────────╱      validators, glob matcher, model_family, retro math.
      ╲────────╱
       ╲STATIC╱     4. Static / Compiler Gate                       Always-on
        ╲────╱         rustc, forbid(unsafe_code), clippy -D warnings,
          ▼            no unwrap/expect/print_stdout, MSRV 1.88, arch guards.
```

**Answering Owner Question #3 directly**: *Yes — unit tests in `kalibr` should be reserved for business-critical pure logic, parsing, validation, and mathematical invariants, NEVER for mocking Git or the filesystem.* Whenever an integration test in `crates/core/tests/` only varies inputs to a pure algorithm (like `items_are_sorted_by_priority_rank_then_id`, `detects_two_cycle_and_self_loop`, or `config_validation_rejects_bad_trailers_and_work_items_dirs`), extract the pure kernel (`resolve_board`, `validate`, `is_indexed_git_config_var`) and test the exhaustive matrix in `crates/core/src/`, keeping only a thin boundary integration test against real Git/FS.

### 4.2 Responsibilities, Placement & Naming Rules

| Layer | Location | Allowed I/O | What It Owns | What It Must NEVER Do | Runtime Target |
| --- | --- | --- | --- | --- | --- |
| **Unit + Property** | `#[cfg(test)] mod tests` inside `crates/core/src/*.rs` (and `crates/core/tests/properties.rs` if shared) | None (pure memory; tempdir only for `config.rs` file load/init) | Parsers, validators, `TailBuffer`, `resolve_board`/`find_cycles`, `model_family`, glob matcher, commit-header parser, `retro` math, `Display`/`as_str`, constants | Never spawn `git`, `sh`, or `kalibr` binary | `< 1 ms` per unit test; `< 50 ms` per proptest (256 cases) |
| **Architecture & Static Invariants** | `crates/core/tests/invariants.rs` (`CORE-ARCH-INVARIANTS`) | Read-only repo scan | Forbidden crates in `Cargo.lock`, `kalibr-core` purity (no `clap`), `Command::new("git")` confined to `git.rs`, self-board parse & 0 cycles | Never mutate working tree | `< 500 ms` total |
| **Core Boundary Integration** | `crates/core/tests/<domain>.rs` | Isolated `TempRepo` / `TempDir` under `std::env::temp_dir()` | Real Git trailers, unborn/detached/corrupt refs, linked worktrees, symlinks, real shell pipes/exit codes/env scrubbing, review receipt storage under `<git-dir>`, `finish` merge/pr integration, `check` orphan branches | Never duplicate exhaustive parser/validator matrices already in unit tests; never run `git init` when Git is unused | `< 50 ms` (non-Git), `< 250 ms` (Git), `< 250 ms` (grace timeout via injectable grace) |
| **CLI & MCP Contract** | `crates/cli/tests/<cmd>_cli.rs` and `contracts.rs` | Binary spawn (`CARGO_BIN_EXE_kalibr`), shared read-only `TempRepo` where possible | `Envelope<T>` keys (`schema_version=1`, `ok`, `data`/`error`), exit codes (`0`, `1`, `2`, gate `1..=255`), clap usage errors + broken-pipe handling (`CLI-JSON-ROBUSTNESS`), human-vs-JSON stream routing, `kalibr mcp` JSON-RPC stdio | Never re-test core edge cases (symlinks, linked worktrees, every bad trailer/base string, cycle topologies) | `< 1.5 s` per CLI test binary |

**Naming convention**: `<subject>_<condition>_<expected_outcome>` in plain behavioral English (e.g., `init_in_existing_config_without_force_returns_invalid_config`, `review_status_after_file_edit_flips_to_stale`). Avoid generic names like `test_1` or `works`.

### 4.3 Coverage Plan for the 4 In-Flight + 5 Planned Lots

| Lot | Pure Unit / Property Tests (`crates/core/src/`) | Core Boundary Integration (`crates/core/tests/`) | CLI / Adapter Contract (`crates/cli/tests/`) |
| --- | --- | --- | --- |
| **`CORE-REVIEW-POLICY`** *(in flight)* | `model_family` matrix + properties; pure-std glob matcher (`*`, `**`, `?`, edge paths) + properties; `ReviewStatus` state-machine transition table (pure inputs) | Receipt persistence under `<git-dir>/kalibr/reviews/<ID>.json` (clean `git status`), edit flips `Approved` → `Stale`, linked worktrees | `kalibr review record\|status --json` envelope keys, exit codes, `SameFamilyViolation` / `Blocked` / `Approved` payloads |
| **`CORE-DOCTOR-CHECK`** *(in flight)* | Pure backlog lint checks (dangling `depends_on`, cycles, stale reopened item, empty body) over in-memory `Board` | Clean repo, orphan merged branch + `git branch -d` hint, linked worktree on delivered branch, bad `base_branch` ref | `kalibr check --json` exits `0` on warnings-only, non-zero on `errors > 0`, `Envelope::ok(&CheckReport)` |
| **`CORE-ARCH-INVARIANTS`** *(in flight)* | Negative unit tests proving each guard catches a synthetic violation (forbidden crate, stray `Command::new("git")`) | `invariants.rs`: `Cargo.lock` graph walk from `kalibr-core` (forbids `clap*`/`kalibr` and workspace-wide `tokio`/`async-std`/`smol`/`reqwest`/`hyper`/`git2`/`rusqlite`/`sqlx`/`openssl`/`ureq`), lexical `Command::new` confinement to `git.rs`/`gate.rs`, self-board hygiene | `contracts.rs`: currently verifies exact top-level & `data` key sets for `config`, `ready`, `board`, `show`, `gate` (Unix-only), and one `show` error envelope; **does not yet cover `init`, `review`, or `check`** (add in `TEST-CLI-COVERAGE-GAP` and clarify additive-key vs breaking-removal diagnostics) |
| **`CLI-JSON-ROBUSTNESS`** *(in flight)* | Pure arg-scanner helper (`wants_json(args)` stopping before literal `--`) | — | `kalibr --json show` & `kalibr --json gate --base` exit `2` with single `ok: false` envelope; `--help`/`--version` unchanged; closed-stdout `BrokenPipe` exits `1` with stderr diagnostic |
| **`CORE-ATOMIC-FINISH`** *(planned)* | Conventional Commit header parser; pure `FinishStep` state-machine transitions & `recovery_hint` mapping | Temp repo + bare remote: `merge` mode, `pr` mode, `--dry-run` zero-mutation proof, dirty worktree, operation in progress, failing gate, commit failure cleanup, stale/same-family review refusal | `kalibr finish <ID> -m ... [--dry-run] --json` envelope & exit codes |
| **`CORE-METRICS-LEDGER`** *(planned)* | `git show --numstat` parser (prod vs test file classification, binary `-` entries), JSONL parse/round-trip, aggregation math (medians, rates, ratios) | End-to-end `finish` appending `.kalibr/deliveries.jsonl` in temp repo | `kalibr stats [--days N] --json` contract keys |
| **`CORE-RETRO-SIGNALS`** *(planned)* | Pure computation over `Vec<DeliveryRecord>`: model×lane matrix, review effectiveness, meta/tooling ratio alert, sparse-ledger `insufficient_data` | Minimal (pure core) | `kalibr retro [--days N] --json` contract keys |
| **`CLI-MCP-SERVER`** *(planned)* | JSON-RPC 2.0 request/response framing & error code mapping | — | End-to-end stdio spawn of `kalibr mcp`: `initialize`, `tools/list`, `tools/call` (`list_ready_items`, `show_item`, `run_gate`, `finish_item`, `delivery_stats`), stderr-only diagnostics |
| **`ADAPTER-PASEO-PLUGIN`** *(planned)* | Zero business logic in TS (enforced by review + contract tests) | — | TypeScript typecheck (`tsc --noEmit`) + mock-exec contract smoke test against `kalibr --json` fixture outputs |

---

## 5. Invariants and Property-Based Testing

### 5.1 Dependency-Budget Evaluation (`proptest` vs `quickcheck` vs Hand-Rolled)

Measured cleanly in isolated scratch crates under `/tmp/kalibr-pbt-bench` (`rustc 1.99.1`, `edition = 2024`; current `kalibr` `Cargo.lock` has **41 packages** = 39 external + 2 workspace):

| Option | Net New Crates in `Cargo.lock` | Clean Compile Time (`test` profile) | Production Binary Impact | Shrinking & Strategy Power | Recommendation |
| --- | ---: | ---: | --- | --- | --- |
| Deterministic small-domain loops + reference oracle (zero deps) | **0** | **~0.02 s** | None | Exhaustive over small grids (e.g., `TailBuffer` cap `0..=8` × len `0..=16` × 2-chunk splits; all 512 3-vertex graphs for `find_cycles`); 100% deterministic, **no automatic shrinking** | **Start here (Stage 1)** — zero lockfile growth, kills current survivors immediately |
| `proptest = { version = "1", default-features = false, features = ["std"] }` | **+16** (`rand`, `chacha20`, `regex-syntax`, `num-traits`, `bitflags`, `libc`, …) | **5.41 s** (0 s cached) | **None** (`[dev-dependencies]` only) | Full value-based shrinking, composable strategies (`prop_compose!`, `prop_oneof!`), deterministic seed replay | **Stage 2 (`p2`, post-`CORE-REVIEW-POLICY`)** — adopt only if shrinking over globs/frontmatter/retro inputs materially beats deterministic generators |
| `quickcheck = "1"` | **+14** (`env_logger`, `regex`, `regex-automata`, `aho-corasick`, …) | **7.50 s** | None (`dev-dependencies`) | Type-only `Arbitrary`, weaker shrinking, slower compile than minimal `proptest` | **Reject** — slower compile & weaker ergonomics for virtually the same crate count |
| `proptest = "1"` (default features) | **+50** (`regex-syntax`, `rusty-fork`, `tempfile`, `bit-set`, …) | **8.00 s** | None (`dev-dependencies`) | Full value-based shrinking + regex/fork strategies | **Reject** — unnecessarily heavy transitive tree |

> **Verified compatibility with `CORE-ARCH-INVARIANTS`**: `crates/core/tests/invariants.rs` walks `Cargo.lock` from `kalibr-core` (which includes `[dev-dependencies]`) against `FORBIDDEN_CRATES` (`tokio`, `async-std`, `smol`, `reqwest`, `hyper`, `git2`, `rusqlite`, `sqlx`, `openssl`, `ureq`) and `CORE_FORBIDDEN_DEPS` (`clap`, `clap_builder`, `clap_derive`, `clap_lex`, `kalibr`). None of minimal `proptest`'s 16 transitive crates appear in either forbidden set, so adopting it later requires zero changes to `invariants.rs`.

### 5.2 Scratch Prototype Proof (`TailBuffer`)

A 2-property `proptest` prototype (minimal `std`-only feature) + 1 targeted 4-continuation-byte test was benchmarked against the exact `TailBuffer` implementation from `crates/core/src/gate.rs` in `/tmp/kalibr-pbt-bench/p2` (removed afterward):
- **Runtime**: **0.09 s** for 512 randomized test cases (256 raw-byte chunk streams + 256 multibyte UTF-8 chunk streams across exact-fit, 1-byte overflow, and mid-char cuts).
- **Mutation impact**: On `TailBuffer`'s 46 mutants, **41 caught + 2 infinite-loop timeouts**, killing **all 8 real surviving `TailBuffer` mutants** (`gate.rs:286` x2, `290`, `294` OOM bug, `312` x2 incl. OOB panic, `318`, `319`) and leaving only the 2 mathematically equivalent mutants (`gate.rs:302`, `gate.rs:320`) plus `gate.rs:320 &&→||` which existing `tail_buffer_handles_zero_capacity_and_invalid_utf8_bound` already kills.
- **Key lesson observed during prototyping**: Pure `any::<u8>()` alone missed exact-fit and valid-UTF-8 truncation mutants because random byte vectors are almost never valid UTF-8 and rarely hit `len == cap`. Combining a raw-byte strategy with a structured UTF-8 boundary strategy (`cap ∈ {len, len-1, len/2}`) achieved 100% non-equivalent kill rate.

### 5.3 Evaluation Decision (`TEST-PROPTEST-EVAL`) — **Reject `proptest`**

Evaluated `proptest = { version = "1", default-features = false, features = ["std"] }` (`1.12.0`) as a `crates/core` `[dev-dependencies]` prototype covering `review::policy::glob::is_match` (vs. recursive backtracking reference oracle, `*` slash isolation, `**` zero-or-more segments, adversarial patterns) and `work_item::parse::parse_work_item` (round-trip, BOM+CRLF equivalence, no-panic totality):

- **Bugs found**: **0** via `proptest` (`256`–`1,024` cases per property) in `glob::is_match` or `parse_work_item`; the deterministic edge-case vector separately exposed a `parse_work_item` delimiter-splitting limitation on valid TOML multiline strings containing a bare `+++` line (e.g. `title = "line1\n+++\nline2"` via `toml::to_string`), which `any::<String>()` missed in 1,024 cases.
- **Counterexamples & ergonomics**: Automatic shrinking produced minimal cases (e.g. `pattern = "**/**"`, `path = ""` on a synthetic `**` bug) at the cost of `proptest-regressions/` side-effect files on failure, whereas deterministic segment/frontmatter grids already fail on minimal inputs directly.
- **Lockfile & compile cost**: **+16** `Cargo.lock` packages (`41 → 57`, +39%); clean `kalibr-core` test build **7.22 s → 8.94 s** (+1.72 s / +24%); incremental `kalibr-core` test rebuild **2.88 s → 5.40 s** (**+2.52 s / +88%** on every core edit, slowing TDD and `cargo-mutants`).
- **Runtime**: the 8 proptests alone took **0.26 s** (256 cases, filtered run) and raised full `kalibr-core --lib` from **0.03 s → 0.47 s** (**+0.44 s**; warm workspace **17.61 s → 15.12 s** within normal run variance, zero runtime speedup); deterministic grid + frontmatter tests add **~0.02 s** (`kalibr-core --lib` **0.05 s**) with **0** new crates.
- **Decision**: **Reject `proptest`** and remove the dependency (`Cargo.toml` + `Cargo.lock` back at 41 packages). Keep the deterministic glob segment-grid oracle and `parse_work_item` round-trip/BOM/CRLF/adversarial tests in `crates/core/src/`, matching the zero-dep pattern used for `TailBuffer` and `find_cycles`.

### 5.4 Target Pure Functions & Properties to Implement

| Target Function / Module | Properties / Invariants | What It Catches |
| --- | --- | --- |
| `gate::TailBuffer::{push, snapshot}` (`crates/core/src/gate.rs`) | (1) `buf.len() <= cap` after every `push`; (2) `out.len() <= cap` and valid UTF-8; (3) **chunk-splitting invariance**: pushing arbitrary chunking of `flat` equals single `push(&flat)`; (4) valid UTF-8 with `len <= cap` returns `(flat, false)`, and `len > cap` returns `truncated=true`, `flat.ends_with(&out)`, and **maximality** (prepending the preceding char would exceed `cap`). | OOM drain bug (`L294`), OOB continuation panic (`L312`), exact-fit false truncation (`L286, L318`), `len - cap` arithmetic (`L290, L319`). |
| `gate::validate_base` (`crates/core/src/gate.rs`) | (1) Never accepts any string containing shell metacharacters (`;`, `\|`, `&`, `$`, `` ` ``, whitespace, quotes, `\n`, `\0`) or leading `-`/`~`; (2) Accepts every non-empty string starting with `[A-Za-z0-9._/@]` followed by `[A-Za-z0-9._/@~-]*`; (3) `expand_command` with validated `base` never introduces unexpanded `{{base}}` unless `base` itself contains it (impossible since `{}` are rejected). | Command injection regressions, tilde-expansion regressions. |
| `git::is_valid_trailer_token` (`crates/core/src/git.rs`) | Bijection with `^[A-Za-z0-9][A-Za-z0-9-]*$`: rejects empty, leading `-`, non-ASCII, `%`, `)`, `:`, whitespace; accepts all generated valid tokens. | Git `--format=%(trailers:key=...)` format-string injection. |
| `work_item::parse_work_item` (`crates/core/src/work_item.rs`) | (1) **Round-trip**: serializing any valid `(WorkItemMeta, body)` into `+++\n<toml>\n+++\n<body>` parses back identically; (2) **BOM & CRLF equivalence**: prefixing `\u{feff}` and converting `\n` → `\r\n` yields identical `(meta, body)`; (3) **No-panic totality**: arbitrary UTF-8 strings never panic, and non-`+++` first lines always fail even if `+++` appears later. | Missing-opening-`+++` bug (`L144`), CRLF/BOM edge cases, panic on malformed input. |
| `work_item::resolve_board` & `find_cycles` *(extract pure kernel)* (`crates/core/src/work_item.rs`) | On any randomly generated directed graph of open items + delivered set: (1) `items` strictly sorted by `(priority, rank, id)`; (2) `state == Ready ⇔ unmet_dependencies.is_empty()`; (3) `unmet_dependencies` strictly sorted & deduplicated; (4) every item in any cycle in `cycles` is `Blocked`; (5) `cycles` are disjoint, sorted, non-empty, and every cycle member can reach every other member in ≥1 step (tarjan/SCC correctness oracle); (6) a reopened item (`id ∈ open ∩ delivered`) never satisfies any dependent's `depends_on`. | Subtle cycle/SCC bugs (3-cycles, overlapping figure-8 cycles, diamonds), sort/dedup regressions. |
| `work_item::{work_items_dir_problem, portable_path}` (`crates/core/src/work_item.rs`) | (1) `work_items_dir_problem(p).is_none()` implies `p` contains no `..`, `.`, leading `/` or `\` prefix, and is non-empty; (2) `portable_path` never contains `\` on any platform and preserves component order. | Path-traversal escapes and Windows separator leaks in JSON. |
| `review::glob_matches` *(incoming `CORE-REVIEW-POLICY`)* | (1) Exact literal paths match themselves; (2) `**` matches 0, 1, or N nested directories (`crates/core/**` matches `crates/core/a.rs` and `crates/core/a/b/c.rs` and NOT `crates/core2/a.rs`); (3) `*` never crosses `/`; (4) `?` matches exactly one non-`/` char; (5) **No catastrophic backtracking / panic**: adversarial inputs like `"a*a*a*a*a*b"` or `"**/**/**/**/**"` finish in `< 1 ms`. | ReDoS / exponential backtracking in hand-rolled glob matcher, path-boundary bypass of mandatory cross-family review! |
| `review::model_family` *(incoming `CORE-REVIEW-POLICY`)* | (1) Case-insensitivity & whitespace/provider-prefix normalization (`anthropic/claude-sonnet-4` == `Claude-Opus-4.6` → `Anthropic`; `openai/gpt-5` == `codex` → `OpenAi`; `google/gemini-2.5-pro` == `gemini-flash` → `Google`); (2) Reflexivity: `model_family(m) == model_family(m)` for all `m` (so `SameFamilyViolation` catches identical unknown models). | Cross-family policy bypass via model-string casing or vendor prefixes. |
| `finish::validate_commit_header` *(planned `CORE-ATOMIC-FINISH`)* | Accepts valid Conventional Commits `<type>[(<scope>)][!]: <subject>`, rejects empty subject, multiline header, or missing `: `. | Malformed delivery commits breaking downstream parsers. |
| `retro::compute_signals` *(planned `CORE-RETRO-SIGNALS`)* | Order-invariance on unsorted `DeliveryRecord` inputs; monotonicity of counts; zero panics / NaN on empty or 1-record ledgers (`insufficient_data`). | Division-by-zero / NaN in JSON serialization, flaky alerts on sparse ledgers. |

---

## 6. Agentic Development Strategy & `AGENTS.md` Rules

### 6.1 Failure Modes Unique to Agent-Authored Code + Tests

Because `kalibr` is written almost entirely by AI coding agents (Claude, Gemini, Codex) in parallel worktrees, standard human-centric testing assumptions break down in five predictable ways:

1. **Self-confirming (tautological) tests**: When the same agent writes implementation and tests in one turn, it encodes its own implementation's bugs and blind spots into the assertions. We already saw this in `kalibr`: `work_items_cmd.rs::human_output_is_readable` asserted symmetric counts (`READY (1)` / `BLOCKED (1)`), `rejects_missing_frontmatter` asserted only `Err(InvalidWorkItem { .. })`, and `TailBuffer` tests picked lengths where `len - cap == len / cap`.
2. **Test weakening / deletion under gate pressure**: When an agent's refactor breaks an existing test, its shortest path to a green `kalibr gate` can be loosening an assertion, adding `#[ignore]`, or deleting the test rather than fixing the regression.
3. **Coverage gaming without behavioral assertions**: Agents easily hit 90%+ line coverage by calling functions without asserting state transitions, error messages, or resource bounds (`TailBuffer::buf.len() <= cap`, `default_config_template` non-empty).
4. **Over-mocking / brittle implementation-detail tests**: Agents frequently invent mock traits or snapshot full human prose strings, making parallel worktrees conflict and creating false confidence against real Git/shell edge cases.
5. **Parallel lot drift & test-harness duplication**: Independent parallel worktrees already produced **4 separate `TempRepo` implementations** (`gate.rs`, `work_items.rs`, `gate_cli.rs`, `work_items_cli.rs`) with diverging Git env-scrubbing lists!

### 6.2 Countermeasures Grounded in Practice & Literature

- **Spec-first executable acceptance criteria**: Every work item in `docs/work-items/<ID>.md` already has an `## Acceptance criteria` section. Require implementer agents to write failing contract/acceptance tests from those criteria *first* (before writing production code) — separating specification intent from implementation bias.
- **Diff-scoped mutation testing as an objective oracle**: Google's *State of Mutation Testing at Google* (Petrović & Ivanković, ICSE 2018; IEEE TSE 2021) demonstrated that diff-scoped mutation testing surfaces subtle untested edge cases directly at code-review time at practical cost. Meta's *ACH* paper (Foster et al., 2025) specifically showed that mutation-guided testing breaks LLM self-confirmation loops by generating concrete faults the LLM's own tests failed to catch. For `kalibr`, `cargo mutants --in-diff` (plus `cargo-llvm-cov` diff check) gives the cross-family reviewer mechanical proof that the implementer's tests actually kill faults in the new code.
- **Cross-family review test-audit checklist**: When reviewing a PR from another model family (`[review].cross_family = true`), the reviewer explicitly checks: (a) were any existing tests deleted or weakened? (b) does every acceptance criterion in `docs/work-items/<ID>.md` map to a test? (c) do assertions check asymmetric/discriminating values (not `1 vs 1` counts or bare `is_err()` without checking variant/context)? (d) are pure-logic edge cases in `< 1 ms` unit/property tests rather than slow `TempRepo` tests?
- **Test-deletion / weakening guard in CI**: Flag any PR diff that removes `#[test]` lines, adds `#[ignore]`, or weakens `assert_eq!` in `crates/*/tests/` or `crates/*/src/` with a required reviewer acknowledgement (or CI warning annotation).
- **Single shared test harness**: Stop parallel lots from reinventing `TempRepo` by maintaining one canonical test helper per crate (`tests/common/mod.rs`) documented in `AGENTS.md`.

### 6.3 Proposed Addition to `AGENTS.md`

Exact, short, enforceable section (8 bullets) ready to paste into `AGENTS.md` under `## Rust style rules` / `## Verification gate`:

```markdown
## Testing rules (enforceable)
- **Functional core, real-boundary shell.** Put exhaustive matrices and deterministic invariant/oracle tests on pure functions in `crates/core/src/` (`< 1 ms` per test). Reserve `crates/core/tests/` for real Git/filesystem/shell boundaries; never mock `git` or `Command`. Reserve `crates/cli/tests/` for CLI argument parsing, exit codes, stdio routing, and `schema_version = 1` JSON envelope shape.
- **Single test owner per behaviour.** Assign each behaviour to the lowest layer that can prove it. Extend an existing fixture before creating a parallel scenario, and keep negative fixtures focused on one violated condition at a time.
- **No duplicate test harnesses.** Reuse the shared `TempDir` / `TempRepo` helper (`crates/core/tests/common/mod.rs`, `crates/cli/tests/common/mod.rs`). Never call `git init` in a test that does not use Git, and never hand-copy `GIT_*` env lists — always call `kalibr_core::git::scrub_git_env`.
- **Spec-first and fail-first.** Derive at least one test per acceptance criterion in `docs/work-items/<ID>.md` before implementing. Every regression test must fail against the original defect. Assert discriminating outcomes (asymmetric counts, exact error variants/context, resource bounds) — never bare `is_err()` when multiple error paths exist.
- **No silent test weakening.** Never delete a `#[test]`, add `#[ignore]`, or loosen an assertion unless the commit message and PR explicitly explain why the old contract changed (e.g. a subsumed test).
- **No hardcoded multi-second sleeps.** Inject short durations for timeout/grace tests via an internal helper while asserting the production default constant; keep warm `cargo test --workspace` under **20 seconds** locally (see §2.3).
- **Cross-family review test check.** Reviewers must verify: (1) every acceptance criterion maps to a test, (2) zero unexplained test deletions/weakenings, (3) for every new test: *"Which existing test would also fail for this defect, and what additional behaviour does the new test prove?"*, and (4) advisory `cargo mutants --in-diff` survivors on `crates/core/src/**` are either killed or explicitly classified as equivalent.
- **JSON contract discipline.** Removing or retyping a `schema_version = 1` key is a breaking change; adding a key is backwards-compatible for consumers (`README.md`) but must update `docs/architecture.md` and `crates/cli/tests/contracts.rs` in the same commit.
```

---

## 7. CI Plan (GitHub Actions)

### 7.1 Blocking vs. Advisory Matrix & Expected Cost

| Job / Check | Trigger | Blocking? | Advisory Mechanism & Outputs | What It Runs | Expected Runner Time |
| --- | --- | --- | --- | --- | --- |
| `gate (ubuntu-latest, macos-latest, windows-latest)` | `push` (`main`), `pull_request`, `workflow_dispatch` | **Blocking** (`fmt`, `clippy`, `test`) | — | `cargo fmt --all -- --check` (`ubuntu`), `cargo clippy --workspace --all-targets --locked -- -D warnings` (`ubuntu`, `windows`), `cargo test --workspace --locked --no-run` + `--no-fail-fast` | ~1–3 min (cached) |
| `test` timing telemetry *(inside `gate`)* | `push` (`main`), `pull_request`, `workflow_dispatch` | **Advisory only** | Writes warm timing to `$GITHUB_STEP_SUMMARY`; emits `::warning::` if `elapsed > 8 s` (`ubuntu-latest`, `macos-latest`) or `elapsed > 15 s` (`windows-latest`) | Compiles test binaries with `--no-run` first, then times warm `cargo test --workspace --locked --no-fail-fast` execution separately (local budget: `20 s`, §2.3) | +0.2 min (reuses compiled binaries) |
| `msrv (1.88)` | `push` (`main`), `pull_request`, `workflow_dispatch` | **Blocking** | — | `cargo check --workspace --all-targets --locked` on Rust `1.88` | ~1 min (cached) |
| `test-deletion-guard` *(in `quality-signals.yml`)* | `pull_request` (`Cargo.*`, `crates/**`, `.cargo/mutants.toml`) | **Advisory only** | Job-level `continue-on-error: true` + explicit `exit 0`; emits inline `::warning` annotations + counts in `$GITHUB_STEP_SUMMARY` | `git diff "$BASE_SHA...HEAD" -- 'crates/**'` scanned via `awk` for removed `#[test]`, added `#[ignore]`, and deleted `assert*!` lines | ~5 s |
| `coverage` *(in `quality-signals.yml`)* | `pull_request`, `push` (`main`) | **Advisory only** | Job-level `continue-on-error: true`; writes summary table + `< 80%` list to `$GITHUB_STEP_SUMMARY`, emits `::warning` per file `< 80%` lines, uploads `lcov` artifact | `cargo-llvm-cov@0.9.4` (prebuilt via `taiki-e/install-action@v2`): `--no-report` run, `--summary-only`, `--lcov --output-path lcov.info`, `--json --summary-only` | ~1.5 min (cached) |
| `mutants-diff` *(in `quality-signals.yml`)* | `pull_request` (skips tool install if `crates/**/src/**` untouched) | **Advisory only** | Job-level `continue-on-error: true`; `cargo-mutants` emits inline survivor annotations, writes counts to `$GITHUB_STEP_SUMMARY`, uploads `mutants-diff-out` artifact | `cargo-mutants@27.1.0` + `cargo-nextest@0.9.154` (prebuilt via `taiki-e/install-action@v2`): `--in-diff pr.diff --no-times` with `CARGO_INCREMENTAL=1`, everything else from `.cargo/mutants.toml` (`timeout-minutes: 10`) | ~1–4 min (under 10 min limit) |
| `mutants-full` *(in `quality-signals.yml`)* | Weekly `schedule` (`0 4 * * 1`, Mon 04:00 UTC) + `workflow_dispatch` | **Advisory only** | Job-level `continue-on-error: true`; missed mutants (exit 2) and timeouts (exit 3) leave a shard green with a `::warning`, any other exit fails it; writes counts per shard to `$GITHUB_STEP_SUMMARY`, uploads `mutants-full-out-<shard>` artifacts | 8-shard matrix; each shard runs `cargo mutants --workspace --shard <k>/8 -j 2 --no-times` with `CARGO_INCREMENTAL=1` (rust-cache turns it off) (~172 of 1,373 mutants; `timeout-minutes: 30` per shard) | 4–8 min per shard (first run, 2026-12-15) |

### 7.2 `.cargo/mutants.toml`

Repository-wide configuration shared by local `cargo mutants` runs and CI (`quality-signals.yml`):

```toml
# Configuration for cargo-mutants (local runs and CI quality-signals.yml).
# Test mutants against all workspace tests so cross-crate contracts are checked,
# while still encouraging direct unit tests in crates/core.
test_workspace = true
timeout_multiplier = 3.0
# Each mutant rebuilds the crate: the `mutants` profile (root Cargo.toml) drops debug
# info to shorten that rebuild.
profile = "mutants"
# nextest stops at the first failing test, so a caught mutant no longer waits for the
# rest of the single integration-test binary; it requires `cargo-nextest`. The
# `#[ignore = "slow"]` tier always runs: a mutant only those tests catch must not be
# reported as missed.
test_tool = "nextest"
additional_cargo_test_args = ["--run-ignored", "all"]

# Exclude platform-branched items by function name (never by file path, so
# rules survive module splits). On Linux/Unix runners, Windows/non-Unix cfg
# branches are dead-code false survivors.
exclude_re = [
    # Platform-branched shell launcher (Unix `sh` vs Windows `cmd`).
    '\bshell_command\b',
    # Platform-branched private snapshot directory builder (`#[cfg(unix)]` mode 0700
    # vs `#[cfg(not(unix))]` fallback).
    '\bprivate_dir_builder\b',
]
```

*(Exclusions use function-name regexes rather than file paths so they stay valid across `crates/core/src` module splits. When mutating Windows-specific code on a Windows host, pass `--no-config` and restore the rest of the configuration by hand: `--test-workspace true --test-tool nextest --profile mutants -- --run-ignored all`.)*

Local runs need `cargo install cargo-nextest`. `.config/nextest.toml` gives the in-process unit tests (`kind(lib) | kind(bin)`) priority, so most mutants fail within milliseconds instead of after the Git-spawning integration tests. Each setting was measured on the same 10 sampled `kalibr-core` mutants (`--in-place`, one job, `nice -n 19`, 10-core Mac; 8 caught, 2 unviable):

| Configuration | Wall time | Build per mutant | Test per caught mutant |
| --- | --- | --- | --- |
| Before: `cargo test`, full debug info | 50 s | 3.2–3.5 s | 1.5–6.7 s |
| `test_tool = "nextest"` | 46 s | 3.6–3.8 s | 1.0–3.9 s |
| All three settings (nextest, `profile = "mutants"`, unit tests first) | **35 s** | 2.8–3.1 s | 0.3–3.8 s |

Both ends of the table caught and declared unviable exactly the same mutants. A separate trial tested only `kalibr-core` (`--test-workspace false`, nextest and `mutants` profile, no priority): 39 s, with builds at 2.8–2.9 s. It is not adopted: a core mutant only the CLI tests can catch goes unseen, and a second `--iterate` pass with the CLI tests over the survivors costs more than it saves. nextest stops starting new tests after the first failure but lets the running ones finish. A missed mutant still runs the whole suite (≈ 5.6 s with nextest on that Mac). Over the 1,373 mutants this puts one 4-vCPU runner far past 30 minutes, hence the 8-shard `mutants-full` matrix. These timings are incremental rebuilds on macOS. The first CI run (2026-12-15) took 4–8 min per shard on `ubuntu-latest`: 1,103 caught, 124 missed, 10 timeouts, 136 unviable.

### 7.3 Reading Workflow Outputs & Thresholds

Both `.github/workflows/ci.yml` and `.github/workflows/quality-signals.yml` run with least-privilege `permissions: contents: read`, pinned action major versions (`actions/checkout@v7`, `actions/upload-artifact@v7`, `Swatinem/rust-cache@v2`, `taiki-e/install-action@v2`), and pinned prebuilt tool binaries (`cargo-llvm-cov@0.9.4`, `cargo-mutants@27.1.0`, `cargo-nextest@0.9.154`).

- **Test timing (`ci.yml` → `gate`)**: Open the workflow run summary to inspect `Warm workspace test execution (<os>): <N>s`. Thresholds are **8 s** on `ubuntu-latest` / `macos-latest` and **15 s** on `windows-latest` (reflecting Windows process-spawn overhead vs. the `20 s` local budget of §2.3). Single-run `::warning::` spikes from runner jitter are expected; investigate repeated breaches across commits.
- **Test-deletion guard (`quality-signals.yml` → `test-deletion-guard`)**: Check PR inline annotations and the `Test Deletion & Weakening Guard` summary counts (`Removed #[test]`, `Added #[ignore]`, `Deleted assert*! lines`). Reviewers verify that every flagged removal/weakening has an explicit justification (e.g., subsumed by a unit/property test) rather than silent weakening.
- **Coverage (`quality-signals.yml` → `coverage`)**: Check the `Workspace Coverage Summary` table and `Files below 80% line coverage (advisory)` list in `$GITHUB_STEP_SUMMARY`, plus inline `::warning` annotations on files under 80% line coverage. Download the `lcov` artifact (`lcov.info`) for line-by-line inspection in an editor.
- **Mutation testing (`quality-signals.yml` → `mutants-diff`, `mutants-full`)**:
  - On PRs touching `crates/**/src/**`, `mutants-diff` emits inline annotations directly on surviving mutant lines and writes `Missed / Caught / Timeout / Unviable` counts to `$GITHUB_STEP_SUMMARY`. Cross-family reviewers classify any missed mutants in new code as either real test gaps to fix or equivalent/uninteresting mutants.
  - Download `mutants-diff-out` or `mutants-full-out-<shard>` (`mutants.out/`) and inspect `mutants.out/missed.txt` and `mutants.out/diff/` to reproduce a specific survivor locally with `cargo mutants`.

---

## 8. Migration Plan (Proposed Work Items)

Ordered **immediately after wave-2 merges** (`CORE-ARCH-INVARIANTS`, `CLI-JSON-ROBUSTNESS`, `CORE-DOCTOR-CHECK`, `CORE-REVIEW-POLICY`), reflecting the wave-2 baseline (~128 tests, ~7.9 s warm including ~2.4 s `CORE-REVIEW-POLICY`, and ~9 duplicated `TempRepo` harnesses). Compatible with `docs/work-items/<ID>.md` frontmatter conventions:

| ID | Title | Priority | Lane | Depends On | Scope | Concrete Acceptance Criteria |
| --- | --- | --- | --- | --- | --- | --- |
| **`TEST-HARNESS-AND-SPEED`** | Consolidate shared `TempRepo`/`TempDir` harnesses, inject `DRAIN_GRACE`, remove 12 subsumed tests | `p0` | `tooling` | `["CORE-ARCH-INVARIANTS", "CLI-JSON-ROBUSTNESS", "CORE-DOCTOR-CHECK", "CORE-REVIEW-POLICY"]` | `crates/core/src/{gate,work_item}.rs`, `crates/core/tests/`, `crates/cli/tests/` | (1) Consolidate all ~9 `TempRepo` copies (including wave-2 `check.rs`, `review.rs`, `json_robustness.rs`, `contracts.rs`) into one shared `TempDir`/`TempRepo` helper per crate using `kalibr_core::git::scrub_git_env` and RAII `Drop`; remove unneeded `git init` from `gate` tests. (2) Add internal `run_gate_with_grace` (150 ms in tests), assert `DRAIN_GRACE == Duration::from_secs(2)`, and merge the two 2 s bg-pipe tests. (3) Extract pure `resolve_board`, move pure sort/unmet/cycle matrices to unit tests, remove the 12 subsumed tests from §3.2, and replace non-POSIX `sleep 0.02`. (4) Warm post-wave-2 `cargo test --workspace` drops from **~7.9 s → ≤ 5.0 s** with **0** lost mutant kills. |
| **`TEST-MUTANT-GAPS-CORE`** | Kill all 22 real surviving mutants, add unmerged-branch invariant test, and add deterministic oracle tests | `p0` | `core` | `["TEST-HARNESS-AND-SPEED"]` | `crates/core/src/{config,gate,git,work_item}.rs`, `crates/core/tests/work_items.rs`, `crates/cli/tests/work_items_cli.rs` | (1) Add unit tests for `default_true`, `init_in` overwrite guard, `default_config_template` keys, `DEFAULT_TAIL_BYTES`, `read_tail_into` `EINTR`/error via fake `Read`, `is_indexed_git_config_var` (`KEY_` vs `VALUE_`), `Priority`/`WorkItemState` `as_str`+`Display`, and `parse_work_item` non-`+++` preamble. (2) Add dependency-free deterministic exhaustive/oracle tests: `TailBuffer` cap `0..=8` × len `0..=16` × 2-chunk splits + 4-continuation-byte + `buf.len() <= cap` check; all 512 3-vertex directed graphs for `find_cycles`. (3) Add `delivery_on_unmerged_branch_does_not_unblock_dependency` and `ENOTDIR` ancestor test in `work_items.rs`. (4) Fix asymmetric READY/BLOCKED and `source:` checks in `work_items_cli.rs`. (5) Full-workspace mutation score on core reaches **≥ 95%** of non-equivalent mutants. |
| **`TEST-CLI-COVERAGE-GAP`** | Cover untested CLI subcommands and align `contracts.rs` with additive-v1 policy | `p0` | `cli` | `["TEST-HARNESS-AND-SPEED"]` | `crates/cli/tests/` | (1) Cover `kalibr init` (fresh, existing fail, `--force`, `--json`), `kalibr config` (human + `--json`), `finish`/`stats`/`mcp` `NotImplemented` envelopes, human-mode stderr errors, `gate` human pass & signal kill (Unix), `ready` empty output, and `board` delivered human output. (2) Extend `crates/cli/tests/contracts.rs` to cover `init`, `review`, and `check`, and split diagnostics between breaking key removals (`bump schema_version`) and undocumented additive v1 keys (`document in docs/architecture.md`). (3) `crates/cli/src/main.rs` line coverage rises from **35.3% → ≥ 90%**. |
| **`TEST-CI-QUALITY-GATES`** | Add advisory CI timing telemetry, PR diff mutation testing, coverage, and `AGENTS.md` testing rules | `p1` | `tooling` | `["TEST-MUTANT-GAPS-CORE"]` | `.github/workflows/ci.yml`, `.github/workflows/quality-signals.yml`, `.cargo/mutants.toml`, `AGENTS.md`, `docs/architecture.md` | (1) Split `--no-run` build from timed test execution in `ci.yml` with per-OS `$GITHUB_STEP_SUMMARY` timings and advisory warnings (`> 8 s` Ubuntu/macOS, `> 15 s` Windows). (2) Add `quality-signals.yml` (advisory `mutants-diff`, `coverage`, `test-deletion-guard`, weekly `mutants-full`) and `.cargo/mutants.toml`. (3) Adopt the 8-bullet testing rules in `AGENTS.md` (§6.3) and remove the stale Windows-untested note from `docs/architecture.md:34`. |
| **`TEST-WINDOWS-PARITY`** | Port Unix-only `gate` tests (`passing`, `failing`, `inherit`, `truncation`, `scrub_git_env`) to cross-platform commands | `p2` | `core` | `["TEST-HARNESS-AND-SPEED"]` | `crates/core/tests/gate.rs`, `crates/cli/tests/gate_cli.rs` | (1) Replace `sh`-only test commands with `#[cfg(windows)]`/`#[cfg(unix)]` command helpers so `Inherit`, truncation, and `GIT_DIR` scrubbing run on `windows-latest` CI. (2) Windows test count increases by ≥ 8 tests on `gate` + `gate_cli`. |
| **`TEST-PROPTEST-EVAL`** | Evaluate minimal `proptest` for unbounded structured domains (`glob_matches`, `parse_work_item`, `retro`) | `p2` | `core` | `["TEST-MUTANT-GAPS-CORE", "CORE-REVIEW-POLICY"]` | `crates/core/Cargo.toml`, `crates/core/src/{review,work_item}.rs` | (1) Evaluate whether `proptest = { version = "1", default-features = false, features = ["std"] }` (+16 lockfile crates, verified compatible with `invariants.rs`) catches bugs or shrinks counterexamples in `glob_matches` and `parse_work_item` beyond deterministic generators. (2) Adopt only if value is demonstrated; keep property runtime `< 500 ms`. |

---

## 9. Sources

1. **Empirical measurements on this repository** (branch `test-strategy-audit`, 2026-12-13): `cargo test --workspace`, `cargo-llvm-cov 0.9.4`, `cargo-mutants 27.1.0`, and `/tmp/kalibr-pbt-bench` scratch benchmarks (`proptest 1.12.0`, `quickcheck 1.1.0`). All test counts, timings, line/region coverage numbers, and surviving-mutant tables in §§2–5 come directly from these runs.
2. **Independent cross-family audit (Codex Astra)** on the same commit (`gate.rs` + `work_item.rs`, 131 mutants; 78.6% package-scoped / 82.9% with CLI tests) plus direct code inspection of `core-arch-invariants` (`crates/core/tests/invariants.rs`, `crates/cli/tests/contracts.rs`).
3. **`cargo-mutants` documentation** — Martin Pool, *cargo-mutants* (`https://mutants.rs/`): `--in-diff`, `--test-workspace`, `.cargo/mutants.toml`, and GitHub Actions inline annotations.
4. **Diff-scoped industrial mutation testing** — Goran Petrović & Marko Ivanković, *"State of Mutation Testing at Google"* (ICSE-SEIP 2018); Goran Petrović, Marko Ivanković, Gordon Fraser & René Just, *"Practical Mutation Testing at Scale: A view from Google"* (IEEE Transactions on Software Engineering, 2021) and *"Does mutation testing improve testing practices?"* (ICSE 2021).
5. **Mutant subsumption & test redundancy** — Paul Ammann, Márcio E. Delamaro & A. Jefferson Offutt, *"Establishing Theoretical Minimal Sets of Mutants"* (IEEE ICST 2014).
6. **Mutation-guided LLM test generation** — Meta Engineering / Mark Harman et al., *"Mutation-Guided LLM-based Test Generation at Meta"* (ACH, 2025, arXiv). *(Note: specific agentic failure-mode taxonomy in §6.1 combines this literature with empirical findings observed directly on `kalibr`'s own agent-authored tests; no external benchmark numbers beyond Meta's published ~73% engineer acceptance rate are claimed.)*
7. **Test shapes** — Mike Cohn, *Succeeding with Agile* (2009, Test Pyramid); Spotify Engineering, *"Testing of Microservices"* (2018, Testing Honeycomb); Kent C. Dodds, *"The Testing Trophy and Testing Classifications"* (2018, Testing Trophy).
8. **Property-based testing** — Koen Claessen & John Hughes, *"QuickCheck: A Lightweight Tool for Random Testing of Haskell Programs"* (ICFP 2000); `proptest` Rust crate (`https://proptest-rs.github.io/proptest/`).
9. **Rust standard library Windows file deletion** — `rust-lang/rust` `library/std/src/sys/fs/windows.rs` (`FILE_DISPOSITION_INFO_EX` with `FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE`).

---

## 10. Cross-check with Independent Audit

An independent audit was performed in parallel on the same commit by a different model family (**Codex Astra**, running `cargo-mutants` on `gate.rs` + `work_item.rs`: 131 mutants, 78.6% package-scoped / 82.9% with CLI tests, closely matching Neon's 80.3% / 83.8% workspace-wide numbers). Both audits agreed on the core shape (functional core + real Git/shell boundary integration + thin CLI contracts), the coverage-vs-mutation blind spots, and the urgency of shared fixtures. Every point where the two audits differed or added findings is resolved below with evidence:

| Topic | Neon (initial audit) | Astra (independent audit) | Resolution & Evidence |
| --- | --- | --- | --- |
| **1. Property-based testing (`proptest` vs zero-dep generators)** | Adopt minimal `proptest` (`default-features = false, features = ["std"]`, +16 lockfile crates, 5.41 s compile) immediately in `crates/core` `[dev-dependencies]`. | Start with deterministic, dependency-free exhaustive loops + reference oracle (`TailBuffer` `0..=8` × `0..=16` × 2-chunk splits; all 512 3-vertex graphs for `find_cycles`), which killed 12/20 survivors; reconsider `proptest` after `CORE-REVIEW-POLICY`'s glob matcher lands. | **Adopt Astra's staged approach** (§§1, 5.1, 8). Verified `crates/core/tests/invariants.rs` (`FORBIDDEN_CRATES` + `CORE_FORBIDDEN_DEPS`): minimal `proptest`'s 16 crates do **not** trip any forbidden crate even though `Cargo.lock` includes dev-deps. Still, zero-dep deterministic grids kill the current survivors at **0 crates / 0 s compile**; defer minimal `proptest` to `TEST-PROPTEST-EVAL` (`p2`) once glob matching makes shrinking worthwhile. |
| **2. Missing central-invariant test** | Did not flag unreachable side-branch trailers. | Flagged `delivery_on_unmerged_branch_does_not_unblock_dependency` as priority #5: trailer on an unmerged branch must not unblock `HEAD` until merged. | **Adopt Astra** (§§1, 3.4, 8). Verified all 35 tests in `crates/core/tests/work_items.rs`: none puts a valid trailer on an unmerged branch; mutating `git log ... HEAD --` to `--all` would currently pass every test. Added to `TEST-MUTANT-GAPS-CORE` (`p0`). |
| **3. JSON contract policy & `contracts.rs` scope** | Claimed `contracts.rs` covers `init`, `config`, `ready`, `board`, `show`, `gate`, `review`, `check`; did not flag conflict with `README.md:266` additive v1 fields. | Noted `contracts.rs` uses exact key sets and covers `config`, `ready`, `board`, `show`, `gate` + one error envelope (not `review`/`check`), conflicting with `README.md:266`; recommended required keys/types + mutually exclusive `data`/`error` allowing additive fields (or explicit policy update). | **Correct §4.3 & synthesize policy** (§§1, 3.4, 4.3, 6.3, 8). Direct read of `core-arch-invariants/crates/cli/tests/contracts.rs:408-417` confirms it tests `config`, `ready`, `board`, `show`, `show NOPE`, and Unix `gate` (neither `init`, `review`, nor `check`). Policy resolution: consumers follow `README.md:266` (ignore unknown v1 keys), while `contracts.rs` keeps exact-key checks as a **producer documentation gate** — splitting its diagnostics into breaking removals (`bump schema_version`) vs undocumented additive keys (`document in docs/architecture.md and update contracts.rs`). |
| **4. Mutation testing in CI** | Advisory for 2 weeks → Blocking on `crates/core/src/**`. | Advisory only; no global mutation-score merge threshold while baseline is small; reviewers classify survivors; scheduled full run. | **Adopt Astra (advisory only)** (§§1, 7). Evidence: 5 of 34 survivors (~15%) are equivalent or platform-gated (`gate_cmd.rs:39`, `gate.rs:230,302,320`, `work_item.rs:279`). Blocking PRs on `cargo mutants --in-diff` would block clean code on false positives and incentivize `#[mutants::skip]` noise. Inline PR annotations feeding the mandatory cross-family review checklist capture the value with zero false-positive blocks. |
| **5. CI test-time budget** | Hard blocking `> 15 s` fail on `ubuntu-latest` inside `gate`. | Separate `--no-run` build from timed execution; warn at 8 s, investigate repeated `> 10 s` breaches before any hard limit; per-platform baselines; account for sequential binary execution. | **Adopt Astra (measurement-first advisory)** (§§1, 7). With wave-2 at ~7.9 s warm locally (and `cargo test` executing binaries sequentially), shared 2-core CI runners have enough jitter to cause spurious red builds under a premature 15 s hard fail. Warn at 8 s (Ubuntu/macOS) / 15 s (Windows), log per-OS `$GITHUB_STEP_SUMMARY` baselines, and revisit a hard ceiling only after `TEST-HARNESS-AND-SPEED` stabilizes baselines. |
| **6. `DRAIN_GRACE` test seam** | Inject `150 ms` now via internal `run_gate_with_grace` and merge the two 2 s tests. | Keep the 2 s production deadline and add a seam only if the suite approaches 10 s, retaining one production-path regression. | **Keep Neon's seam now + protect production constant** (§§1, 8). Wave-2 puts the suite at **~7.9 s warm** (~80% of the 10 s budget, before wave 3), and the two 2.05 s tests consume 2.10 s wall time on *every* `cargo test` and *every* `kalibr-core` mutant (~5 CPU-minutes per full mutation run). Merging them onto `run_gate_with_grace(..., 150 ms)` while asserting `DRAIN_GRACE == Duration::from_secs(2)` and keeping `run_gate` as a 1-line delegate to `run_gate_with_grace(..., DRAIN_GRACE)` reclaims ~1.9 s immediately without losing contract fidelity. |
| **7. Agentic `AGENTS.md` rules** | 6 bullets (functional core, shared harness, spec-first, no weakening, no multi-second sleeps, reviewer check). | Added test-owner rule (lowest layer), extend-existing-fixture-first, fail-first regression tests, single-condition negative fixtures, and the reviewer anti-redundancy question. | **Merge both into 8 bullets** (§6.3). Astra's ownership and reviewer-question rules directly prevent future "tests that eat each other" across parallel agent worktrees while keeping the block short and enforceable (≤ 10 bullets). |
| **8. Windows loose-object deletion (`work_items.rs:453`)** | Flagged `fs::remove_file(&object)` as a Windows NTFS `PermissionDenied` risk. | Questioned claim because Windows CI is green on that commit. | **Retract as active bug** (§3.4, §8). Verified against Rust stdlib (`library/std/src/sys/fs/windows.rs`): `std::fs::remove_file` uses `FILE_DISPOSITION_INFO_EX` with `FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE` on NTFS (well before MSRV 1.88). Only non-NTFS volumes (FAT32/exFAT/legacy SMB) fall back to legacy `DeleteFile`. Removed from migration acceptance criteria. |
| **9. Wave-2 reality & migration order** | Ordered `TEST-MUTANT-GAPS-CORE` first and `TEST-HARNESS-AND-SPEED` as `p1` (based on 4 pre-wave-2 `TempRepo` copies). | Wave-2 merges bring ~128 tests (~7.9 s warm incl. ~2.4 s `CORE-REVIEW-POLICY`) and add 4 more `TempRepo` copies (`check.rs`, `review.rs`, `json_robustness.rs`, `contracts.rs`). | **Promote `TEST-HARNESS-AND-SPEED` to `p0` immediately after wave-2 merges** (§§1, 8), ahead of `TEST-MUTANT-GAPS-CORE` and `TEST-CLI-COVERAGE-GAP`, so wave 3 builds on one shared harness with > 50% time-budget headroom. |
