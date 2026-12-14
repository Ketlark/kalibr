+++
id = "CORE-FINISH-SIMPLIFY"
title = "Replace the finish plumbing transaction with simple Git orchestration"
priority = "p0"
rank = 32
lane = "core"
depends_on = []
source = ["AGENTS.md", "docs/architecture.md §Atomic finish"]
+++

`CORE-ATOMIC-FINISH` (`d15e9bc`) implemented `finish` as a custom Git plumbing transaction (`write-tree` + `commit-tree` + `update-ref --stdin` + `read-tree -m -u` worktree sync + filesystem collision/alias probing + custom multi-worktree rollback) across 9 production files (~3,550 prod LOC) and ~4,170 test LOC (~2,000 git spawns, ~4.6 s wall time, pushing `cargo test --workspace` back to the 10 s limit).

Replace that plumbing engine with straightforward orchestration of standard Git commands while keeping the `FinishReport` / `FinishStep` JSON contract (`schema_version = 1`), `--dry-run`, `merge`/`pr` modes, and core safety guarantees intact.

Supersedes `CORE-FINISH-HARDENING`.

## Target design (~500–700 prod LOC across 3–4 cohesive files)
Keep the 5-step pipeline (`PreFlight → Gate → ReviewCheck → Commit → Integrate`) and the `FinishReport` top-level JSON shape so `crates/cli/src/finish_cmd.rs` and consumers stay stable:

1. **`PreFlight`**:
   - Validate Conventional Commit header (`<type>[(<scope>)][!]: <subject>`) and reject trailer injection in the message.
   - Verify `[gate]` is configured, `<ID>` exists and is open, `HEAD` is on a local branch (not detached; not `base_branch` in `pr` mode), working tree is clean (`git status --porcelain`), no Git operation is in progress (`MERGE_HEAD`, `rebase-merge`, `rebase-apply`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`), and `base_branch` is a local branch that is already an ancestor of `HEAD` (`git merge-base --is-ancestor`; otherwise fail fast with `BehindBase` and a `git rebase <base>` hint).
   - Refuse unsupported states in `PreFlight` with a clear error rather than emulating them.
2. **`Gate`** (skipped / `planned` in `--dry-run`):
   - Run `run_gate` with `base = config.base_branch`; stop with `GateFailed` on failure, and verify the working tree is still clean afterwards (`GateSideEffects`).
3. **`ReviewCheck`**:
   - Run `check_review_policy` against `base_branch`; stop with `ReviewNotSatisfied` unless `Approved` or `NotRequired`.
4. **`Commit`** (skipped / `planned` in `--dry-run`):
   - Stage removal of `<work_items_dir>/<ID>.md` (`git rm -q -- <path>`) and create the delivery commit (`git commit -q -m "<message>\n\n<trailer>: <ID>"`).
   - If `git commit` fails, restore the work-item file cleanly (`git reset -q HEAD -- <path>` + `git checkout -- <path>`) so no half-deleted file is left behind.
5. **`Integrate`** (skipped / `planned` in `--dry-run`):
   - `merge` mode:
     - If already on `base_branch`, integration is complete (`CurrentBranch`).
     - If `base_branch` is checked out in another worktree: run `git -C <base_wt> merge --ff-only <commit>` only when that worktree is clean (otherwise fail with `IntegrateTargetDirty` before touching it — no custom `read-tree -m -u` sync or filesystem collision probing).
     - If `base_branch` is not checked out anywhere: single atomic `git update-ref refs/heads/<base> <commit> <old_base_oid>` (`UpdateRef`); if `base_branch` moved concurrently, Git rejects the update cleanly (`RefMoved`).
   - `pr` mode:
     - Run `git push <remote> HEAD:refs/heads/<branch>` without modifying local `base_branch`; on failure return `PushRejected` with stderr and a clear recovery hint.

## Scope
- Replace `crates/core/src/finish/`'s custom plumbing modules (`collisions.rs`, `inspect.rs`, `rollback.rs`, oversized `hints.rs` / `integrate.rs`) with 3–4 small, readable files (e.g. `mod.rs`, `validate.rs`, `steps.rs`, `tests.rs`).
- Keep `FinishReport` and `FinishStep` JSON keys compatible with `schema_version = 1`. Prune obsolete plumbing-only `FailureReason` variants if unused, documenting the contract update in `docs/architecture.md` and `crates/cli/tests/contracts.rs` in the same commit.
- Update `docs/architecture.md` ("### Atomic finish") to describe the simplified Git-orchestration model instead of the plumbing transaction.
- Rewrite `crates/core/tests/finish.rs` to cover every real boundary cleanly (merge mode on feature/base/linked worktree, pr mode, `--dry-run`, dirty tree, behind base, failing gate, gate side effects, missing/stale/same-family review, commit failure cleanup, concurrent `base_branch` move, push rejection) without 2,000 redundant git spawns.

## Non-goals
- No custom `write-tree` / `commit-tree` / `read-tree -m -u` transaction engine, no NFC/NFD/case/sigma filesystem probing (`collisions.rs`), no custom multi-worktree rollback planner.
- No automatic `git rebase` inside `finish` (keep the explicit `BehindBase` refusal so `finish` never rewrites reviewed history).
- No weakening of `PreFlight` safety (dirty tree, in-progress Git op, review enforcement, gate enforcement, clean error on concurrent `base_branch` move).

## Acceptance criteria
- `crates/core/src/finish/` production code drops from ~3,550 LOC to **~500–800 LOC** (no file over ~400 LOC of prod code) with zero custom plumbing transaction or filesystem collision probing.
- `crates/core/tests/finish.rs` covers all core modes and failure paths listed above, runs in **≤ 1.5 s**, and `cargo test --workspace` runs in **≤ 6.0 s** cumulative on an idle machine.
- `crates/cli/tests/finish_cli.rs` and `crates/cli/tests/contracts.rs` pass, with `docs/architecture.md` updated to match.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings`, and `cargo test --workspace` all pass.
