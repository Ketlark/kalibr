+++
id = "TEST-MUTANT-INVENTORY"
title = "Close the gaps from the first full mutation inventory (124 missed mutants)"
priority = "p1"
rank = 80
lane = "core"
depends_on = []
source = ["quality-signals run 49497439834 (mutants-full, 8 shards, main @ 6becb77)", "mutant triage 2026-12-15 (Claude Sonnet test-engineer, read-only)"]
+++

The first complete `mutants-full` run covered 1,373 mutants: 1,103 caught, 124 missed, 10 timeouts, 136 unviable. The 10 timeouts are hangs the suite already catches (EOF loop in `mcp`, glob/tail/cat-file index loops, `ScratchDir` retry): no action.

Triage of the 124 missed (code reading, to be confirmed by re-running the listed mutants):

| Bucket | Count | Action |
| --- | ---: | --- |
| Pure unit gap (`crates/core/src`) | 16 | test |
| Real Git/FS boundary gap (`crates/core/tests`) | 17 | extend an existing fixture |
| CLI logic gap (`crates/cli`) | 29 | unit test in `crates/cli/src` where possible |
| Human output | 19 | pure renderer test (rounds, percentages, headers, step details) |
| Equivalent | 24 | delete the dead guard, else `exclude_re` |
| Environment-specific | 19 | TTY-gated update notice (13), macOS `git` shim choice (6): out of scope here, see non-goals |

None of the missed mutants is a defect in today's code. Several guard safety properties no test pins: `upsert_agents_md` must not overwrite an unreadable `AGENTS.md`; `write_last_check` must overwrite its own state file or the 24 h update throttle stalls; `read_receipt` must not turn a read error into "no receipt"; the MCP `check` tool's `isError` polarity.

## Scope

Re-run only the mutants of the file being worked on (`cargo mutants -f <file> -j 1`, under `nice` on a laptop), never the whole workspace locally.

1. **Pure core units.**
   - `check/audit/tests.rs`: `format_matched_paths` with 3 vs 4 paths (`audit.rs:144`).
   - `config/tests.rs`: `render_agents_md` trailing-newline matrix (`""`, `"x"`, `"x\n"`, `"x\n\n"`, `"x\r\n"`, `"x\r\n\r\n"`; `agents.rs:103,105`) and `probe_repo_files` with only `bun.lock` / only `bun.lockb` / neither (`config/mod.rs:375`).
   - `git/log/tests.rs`: skip entries with an empty status or an empty path (`log.rs:119`); an exact-fit final blob without trailing LF and a truncated blob that must not panic (`log.rs:434`).
   - `metrics/tests.rs`: reviewed count with rounds only / reviewer only / both / neither (`aggregate.rs:151`); blank `lane` maps to `unknown` (`metrics/mod.rs:274`).
   - `gate/shell.rs`: `StreamKind::name`, and use it instead of the literal `"stdout"`/`"stderr"` (`shell.rs:100`).
2. **I/O error kinds.** A non-`NotFound` error (a 300-character path component gives `ENAMETOOLONG` without root or permission tricks; a directory at a file path) must surface as an error: `git/rules.rs:114,135`, `review/receipt.rs:155,254` (the lock error must not read as `ReceiptLocked`), `config/agents.rs:133` (invalid UTF-8 `AGENTS.md` stays byte-identical), `work_item/store.rs:88` (unix, read-only items dir, skip as root).
3. **Real-Git boundaries, extending existing fixtures.**
   - `crates/core/tests/check.rs`: main worktree on a delivered branch, `check` run from a linked worktree, reports only `branch_delivered` (`git_hygiene.rs:143`); locked worktree whose directory was deleted reports nothing (`git_hygiene.rs:123`); `fix_hint` of `config_invalid` names `kalibr init` only for a missing config (`check/mod.rs:176`).
   - `crates/core/tests/finish.rs`: dry-run step details for merge and `pr` (`finish/mod.rs:359-376`); a configured `branch.<name>.remote` is used and an empty one falls back to `origin` (`preflight.rs:236`); post-commit verification hint on a feature branch vs on the base (`steps.rs:274`).
   - `crates/core/tests/metrics.rs`: `read_git_blobs` with a spec containing `\n` and an empty spec keeps every slot aligned (`log.rs:383`).
   - `crates/core/tests/work_items.rs`: real `query_base_branch_facts` and `init` picking `master` over the current feature branch (`repo.rs:39`).
   - `git/process.rs` tests: 8 MiB of stdin to `git --version` succeeds despite the broken pipe (`process.rs:181`).
4. **CLI update module** (`crates/cli/src/update/tests.rs`, no network, no TTY).
   - `write_last_check` overwrites an existing state file and refuses a directory; `read_last_check` refuses a directory and reports `ENAMETOOLONG` (`notice.rs:119,125,154`).
   - `Version` equality, one pair per differing field, build metadata ignored; `PreId` ordering through `<` (`version.rs:26,58-61`).
   - A directory named `kalibr-update` is not an installer; `paths_match` through `..`; `updater_filename` and `InstallMethod::as_str` pinned against their serde names (`notice.rs:28,181,195,203`).
   - Consent prompt returns `false` when the prompt cannot be written or flushed (`notice.rs:253`).
   - Extract `tag_source_url(env, default)` and `latest_line(latest, update_available)` and test them; test `subcommand_kind` (`mod.rs:37,38,45,211`).
   - `update_cli.rs` (slow tier, unix): a fake `kalibr-update` script receives `--tag v99.0.0` and its exit code 3 is propagated (`mod.rs:156,182`).
5. **CLI renderers and wiring.**
   - `stats_cmd.rs`: extract a pure renderer; test section gating, header/row column alignment and `format_rounds` (`1`, `2`, `0`, `1.5`, `2.5`).
   - `retro_cmd.rs`: `format_pct` (`-`, `0%`, `50%`, `67%`, `100%`).
   - `finish_cmd.rs`: extract the step line; detail shown only when non-empty.
   - `review_cli.rs`: `summary:` line present only with `--summary`.
   - `commands_cli.rs`: `init` next-steps numbering with and without a detected gate (`main.rs:264,269`).
   - `mcp_stdio.rs`: `check` tool `isError` true on an error finding, false on a clean repo (`mcp/exec.rs:66`); `tools.rs`: thinking-level schema properties are typed strings with a pattern (`mcp/tools.rs:136`).
6. **Equivalent mutants, last.** Delete the dead guards: the first two conditions at `git_hygiene.rs:90`, the empty/multi-line check at `check/mod.rs:149`, `!run.success() ||` at `preflight.rs:128`, `self.cap == 0 ||` and `start < decoded.len() &&` in `TailBuffer::snapshot`, the hex-oid guard at `log.rs:424`. Add `exclude_re` entries, each with a one-line reason, for the rest: `format_rounds` `<`→`<=`, `find_malformed_gate_placeholders`, `parse_core_component`, `render_agents_md` `>`→`>=`, `index_problems`, `aggregate_retro`, `normalize_index`, `config_flag`, `glob_segment_match` `+`→`*`, `wait_with_timeout`, the `NotFound` guards in `write_last_check` and `scan_work_items_dir`, and the `BrokenPipe`-guard-`false` and `Err(_)` arm in `spawn_git`. Check each regex with `cargo mutants --list` (no compilation) before committing.

## Non-goals
- The 19 environment-specific mutants: a seam for the TTY-gated update notice (`maybe_run_update_notice`, `current_state_file`, `configure_updater_stdio`, `main.rs:199`) and for the macOS `git_program` choice is production refactoring, tracked separately. Until then they stay missed, not excluded.
- No change to production behaviour beyond the listed extractions and dead-guard deletions; JSON keys, exit codes and error strings unchanged.
- No new test binary; no test that only re-checks wiring.

## Acceptance criteria
- Each mutant named in steps 1–5 is caught when its file is re-run with `cargo mutants -f <file>`.
- Each step-6 mutant is gone (dead code deleted) or listed in `exclude_re` with its reason; `cargo mutants --list` confirms every new regex matches exactly the intended mutants.
- The next `mutants-full` run reports no missed mutant outside the 19 environment-specific ones.
- Fast and slow tiers stay within their `docs/testing-strategy.md` §2.3 budgets.
- The full verification gate passes.
