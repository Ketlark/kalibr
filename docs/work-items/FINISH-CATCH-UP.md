+++
id = "FINISH-CATCH-UP"
title = "finish can take its turn and fast-forward an uncommitted lot to its base, opt-in, so parallel lots stop racing the base"
priority = "p1"
rank = 1
lane = "core"
source = ["evoemu ~/.togu/gate-runs.jsonl and delivery logs, 2026-12-15..17 (owner decision 2026-12-17: finish becomes a merge queue, in kalibr, without a host-side wrapper)", "premise review 2026-12-17 (Codex): rewording of the Git proof, review, step list and dry run"]
+++

## Problem (measured in evoemu)
Two hosts (orchestrator sessions) deliver lots from parallel worktrees into one repository on one machine. Each lot is an uncommitted implementation on a branch with no commit of its own (`CORE-FINISH-SINGLE-COMMIT`).
- The base moves while a lot's gate runs (another delivery, or a host committing a work-item file). `finish` then refuses `ref_moved` after the commit, leaving the delivery commit on the branch, or `behind_base` on the next try. The host undoes the commit, runs `git rebase --autostash <base>` by hand, and pays a full gate again. Lot `MON-SUBCAST-A` (2026-12-16/17) needed three `finish` runs: two gates of ~6 min lost to unrelated base moves, one of them a one-line commit.
- Concurrent gates slow each other down for nothing: median 107 s alone, 451 s with three others overlapping (evoemu, 82 runs).
- The only fix today is outside kalibr: a host-side lock and rebase script per repository. That duplicates delivery logic in every host and is bypassed by any other caller (CLI, the Paseo panel), so it does not belong there.

A merge queue (bors, GitHub merge queue, GitLab merge trains) is the standard answer: one delivery at a time, each gated on top of the current base, and the queue, not the author, brings the candidate up to date.

## Decision
An opt-in key, `[finish] behind_base = "refuse" | "catch_up"`, default `"refuse"`: the existing behaviour and contract, apart from documented additive fields. The key is an enum so later strategies extend it without a new key. `GATE-RUN-BY-HOST` is complementary, not a prerequisite.

With `"catch_up"`:
1. **One finish at a time per repository.** Cooperating real `finish` runs are serialized per Git common directory, from before reading mutable delivery state through integration, by an exclusive OS advisory lock on `<git-common-dir>/kalibr/finish.lock` (`std::fs::File::lock`, no new dependency). The empty file is never a source of status and is not unlinked between runs (two processes must lock the same inode); process termination releases the lock. Delivery truth stays the trailers (README "no lock registry"); in-progress items and overlap hints stay derived from refs, worktrees and diffs, never from the lock. Other Git writers and standalone `kalibr gate` runs are not serialized. The run reports its wait (`queue_wait_ms`, additive).
2. **Catch-up, only as a fast-forward.** When the base is not an ancestor of `HEAD` and `HEAD` is a strict ancestor of the base (no commit of its own), `finish` brings the lot onto the base. A branch with commits of its own that is behind its base is still refused `behind_base`: no history is rewritten.
   - **Prove the tree, not the checkout.** Before any mutation, validate the original candidate, including the existing index and work-item protections (these move ahead of the `behind_base` decision). Compute the three-way merge of the pinned base and the candidate tree with the old `HEAD` as explicit merge base, in the private snapshot object directory (e.g. `git merge-tree --write-tree --merge-base=<old HEAD>`). A merge conflict is `catch_up_conflict` (new reason), naming the conflicting paths, with no repository mutation.
   - **Fast-forward with standard porcelain.** Apply with a pinned-oid fast-forward that refuses to overwrite ignored files, hooks disabled as for the commit (e.g. `git merge --ff-only --no-overwrite-ignore --autostash <pinned-base-oid>`). A clean tree merge does not guarantee a successful checkout or autostash restoration, so refuse the states this cannot preserve rather than risk losing content: an untracked file of the lot that the base starts tracking, an ignored file the base starts tracking, partial staging or index-only state. Then verify `HEAD`, the absence of conflicts and that the effective candidate tree equals the tree `merge-tree` predicted. On application failure, report the actual state and actionable recovery commands, including any retained stash entry. Never discard local content; no custom rollback engine.
   - **Reload after catch-up.** Reload or revalidate the effective delivery configuration (gate command, review policy, path restrictions) and the open item from the caught-up tree, then pin the resulting candidate and expected delivery tree anew.
3. **Review before the gate.** Re-evaluate the existing review policy on the caught-up candidate against the same canonical base before spending the gate. Receipt validity follows the existing fingerprint and status precedence, not path-touch history: an unchanged effective diff keeps the fingerprint, a changed one invalidates it, and a changed family policy can still change the status. A status that `finish` would refuse is refused before the gate. The existing post-gate review check, waiver and message consistency checks stay unchanged.
4. **Gate on what lands.** The gate runs on the caught-up tree. Before the commit, `finish` rechecks the base is still at the pinned oid; a base moved by a writer outside `finish` is refused before the commit, the direct writer's commit is preserved and no delivery commit is created. The `integrate` guard (`ref_moved`) stays for the residual race, which is documented.

## Contract
- The five-step pipeline is kept: catch-up is an optional sub-phase of `pre_flight`, not a new `FinishStep`. Catch-up and queue information are additive report fields (`queue_wait_ms`, the caught-up `from`/`to` oids). New reasons are added to the documented reason list, with the repository state after each refusal, including a successful fast-forward followed by a failed review, gate or base recheck (the branch stays fast-forwarded with the lot uncommitted; the next run starts from there).
- `docs/architecture.md` §finish design rules 2 and 5 are amended, not dropped. Rule 2: before `Commit`, only the catch-up (when enabled and proved) and the checked gate may change the working tree. Rule 5: finish never rewrites commits. The sentence "finish ... does not lock the repository" is replaced by the lock's exact scope. README and ROADMAP wording on locks and history is kept true. The roadmap's gate receipt and review carry-over items stay open (no wording that a gate must always rerun).
- `--dry-run` with `"catch_up"`: a non-blocking lock probe that reports contention without waiting; when a catch-up is needed, it reports whether the tree merge is clean and evaluates the projected candidate, review and delivery paths relative to the prospective parent, without repository mutation. It distinguishes a clean tree merge from guaranteed checkout applicability.
- `config --json` exposes the value (compatible key addition). MCP keeps its synchronous model: a host that cannot wait (Paseo's MCP client cancels at 60 s) calls the CLI.

## Non-goals
- No catch-up of branches with their own commits, no merge commits, no force.
- No queue state, ordering file or registry: waiting order is whatever the OS lock grants.
- No automatic retry loop inside one run; a refused run is re-run by the host.
- No second review carry-over mechanism: the existing fingerprint decides.

## Design check before code
Per `AGENTS.md`, the implementer posts a ~10-line design: where the catch-up sits in `pre_flight` and which existing candidate checks move ahead of it, the exact Git commands for the proof and the application with the Git version they need, how the reload after catch-up reuses the existing loaders, the lock primitive. The host accepts it before code is written.

## Acceptance criteria
Real-Git core tests (`crates/core/tests/`, shared `TempRepo`):
- Default config: the existing finish tests pass unchanged, and a behind branch is still `behind_base`.
- Two `finish` runs started together on two worktrees with disjoint lots: the second waits (its `queue_wait_ms` > 0), catches up and delivers; both trailers are reachable from the base, and each delivery commit's parent is the previous base tip.
- Catch-up conflict: refused `catch_up_conflict` naming the path; the working-tree bytes, the index bytes, `HEAD`, the refs and `git stash list` are identical before and after.
- Refused before mutation, same identity checks: an untracked file of the lot that the base starts tracking; an ignored file the base starts tracking; partial staging.
- Application failure after a clean proof (forced, e.g. autostash restoration failing): the report names the state and the retained stash; no content is lost.
- A branch with its own commit behind the base: `behind_base`, nothing changed.
- Base changes the open item (deleted or edited) or `.delivery.toml`: the reloaded values decide (a deleted item is refused).
- Review: a receipt survives a catch-up whose effective diff and family policy are unchanged (`approved`); a base that changes the blob or mode of a reviewed path with a clean merge yields `stale`, refused before the gate (the gate command's marker file is absent).
- Base moved by a direct commit during the gate (the gate command makes it): refused before the commit; no delivery commit exists; the direct commit is on the base.
- A process killed while holding the lock does not block the next `finish`.
- Dry run: reports the lock contention without waiting, the needed catch-up and its tree-merge cleanliness; index bytes pinned as in the existing dry-run test; refs and working tree unchanged.
- CLI contract tests: the new key in `config --json`, the new reasons, the additive report fields; the step list unchanged.
- The repository gate passes (`cargo fmt`, `clippy -D warnings`, `cargo test --workspace -- --include-ignored`).
