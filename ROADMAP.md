# Roadmap

The roadmap *is* the backlog: run `kalibr board` in this repository for the live, dependency-resolved view.

## Shipped

See [`CHANGELOG.md`](CHANGELOG.md) for full release notes.

### 0.3.0 (2026-12-16)

kalibr is the delivery layer next to a tracker: it records facts, the repository judges them.

- **Priority only orders (breaking)**: `p0`-`p3`, `later` removed, `on_hold` is the only way to keep an item out of `ready`; JSON `schema_version` 2.
- **Facts only in `retro` (breaking)**: no tooling-share alert in the core; reviewer rows count review rounds with their real denominator.
- **Declared model families (breaking)**: `[review.families]` in `.delivery.toml`; the core ships no model names.
- **One workflow text**: served by the binary through `config --json`, MCP `instructions` and `init --agents`; adapters keep no copy.

### 0.2.3 (2026-12-16)

- **Allowed paths**: an item may declare `paths`; `finish` refuses any change outside them in `pre_flight` (`path_outside_item`).
- **Review integrity**: a recorded review engages the lot even outside `required_on`, so a negative or stale verdict blocks `finish`.
- **Explicit waiver**: `finish --waive-review "<reason>"` delivers a required review without a receipt and records `Review-Waived` on the commit.
- **Hold apart from priority (breaking)**: `on_hold = "<reason>"` replaces `priority = "waiting"`; a held item keeps its real priority and is never offered as ready work.

### 0.2.2 (2026-12-16)

- **Message check**: `[commit].message_check` checks the exact delivery message in `pre_flight`, before the gate (`message_rejected`, `review_changed`); delivery commits are verbatim.
- **Earlier refusals**: a dirty base worktree is refused in `pre_flight` and `--dry-run`, before the gate.
- **Item-aware gate**: `KALIBR_WORK_ITEM` and `KALIBR_WORK_ITEM_PATH` reach the gate run by `finish`.

### 0.2.1 (2026-12-15)

- **Attribution without a review**: `kalibr finish --impl-model / --impl-thinking` and MCP `finish_item` attach `Impl-Model` / `Impl-Thinking` to unreviewed deliveries (while an accepted review receipt takes precedence), so `stats` and `retro` cover deliveries outside `[review].required_on`.
- **Non-ready priorities**: `later` and `waiting` items stay out of `kalibr ready` / `list_ready_items` and appear under `DEFERRED` in human `kalibr board`, with `schema_version = 1` unchanged.
- **Delivered-item history**: `kalibr show <ID>` and MCP `show_item` return the historical fiche from `<commit>^` with `state: "delivered"` and additive `delivered_commit`, backed by NUL-framed trailer lookup (`git::query_trailer_commits`).

### 0.2.0 (2026-12-15)

- **Delivery metrics**: `kalibr stats [--days N]` and MCP `delivery_stats` computing per-model, per-lane, and per-reviewer metrics from Git trailers and `--numstat`, with NUL-framed history hardening.
- **Steering signals**: `kalibr retro [--days N]` and MCP `delivery_retro` adding a `(model × lane)` matrix, exact revert and approximate rework counts, reviewer effectiveness, and a tooling-share alert.
- **Richer review receipts & trailers**: repeatable `--issue` categories, round history, optional thinking levels (`--impl-thinking`, `--reviewer-thinking`), writer locking, and `Impl-Model` / `Reviewer-Model` / `Review-Rounds` / `Review-Issues` / `*-Thinking` trailers on delivery commits.
- **Audit & finish polish**: `trailer_id_invalid` finding in `check --since`, stale-review and post-snapshot edit refusals, clearer branch/worktree/rebase hints, and `show <ID>` reporting delivering commits.
- **Austerity & test speed**: ~20 % fewer `git` spawns per `finish` (including macOS `xcrun` shim bypass), 10× faster warm test loop (fast/slow tiers), faster `cargo-mutants` runs, and Paseo plugin fixes.

### 0.1.0 (2026-12-14)

- **Backlog & onboarding**: Markdown + TOML work items (`new`, `ready`, `board`, `show`), dependency cycles, Git-trailer delivery resolution, and `kalibr init [--agents]` / `config`.
- **Gate & cross-family review**: `kalibr gate` (`{{base}}`, `GIT_*` scrubbing, 16 KiB JSON tails) and `kalibr review record|status` (content-addressed working-tree fingerprints, model-family enforcement).
- **Atomic finish & linter**: single-commit `kalibr finish` (`merge` and `pr` modes) and read-only `kalibr check [--since <ref>]`.
- **Agent & editor surfaces**: synchronous stdio MCP server (`kalibr mcp`), Paseo plugin ([`adapters/paseo/`](adapters/paseo/)), and portable skill ([`adapters/skill/SKILL.md`](adapters/skill/SKILL.md)).
- **Distribution & contracts**: `schema_version = 1` JSON wire contract, executable architecture invariants, `cargo-dist` shell/PowerShell installers, and `kalibr update [--check]`.

## Next

Open work items in [`docs/work-items/`](docs/work-items/):

- **`FINISH-DISJOINT-BASE-DIRT`** (`p1`, `core` — [`FINISH-DISJOINT-BASE-DIRT.md`](docs/work-items/FINISH-DISJOINT-BASE-DIRT.md)): only a change on a path of the lot, in the worktree that holds the base, refuses a finish; unrelated files are left in place.
- **`BACKLOG-COMMIT-QUEUED`** (`p1`, `core` — [`BACKLOG-COMMIT-QUEUED.md`](docs/work-items/BACKLOG-COMMIT-QUEUED.md)): one command commits work items under the finish lock, so filing one never costs a running lot its gate.
- **`FINISH-REFUSE-BEFORE-QUEUE`** (`p2`, `core` — [`FINISH-REFUSE-BEFORE-QUEUE.md`](docs/work-items/FINISH-REFUSE-BEFORE-QUEUE.md)): a finish that cannot pass is refused before it waits behind another one.
- **`REVIEW-RECORD-SAME-FAMILY`** (`p2`, `core` — [`REVIEW-RECORD-SAME-FAMILY.md`](docs/work-items/REVIEW-RECORD-SAME-FAMILY.md)): `review record` refuses a reviewer the family policy will never accept, instead of storing a receipt that blocks the lot.
- **`GATE-FOR-ITEM`** (`p2`, `core` — [`GATE-FOR-ITEM.md`](docs/work-items/GATE-FOR-ITEM.md)): `kalibr gate <ID>` gives the gate the item variables `finish` gives it.
- **`TEST-MUTANT-INVENTORY`** (`p1`, `core` — [`TEST-MUTANT-INVENTORY.md`](docs/work-items/TEST-MUTANT-INVENTORY.md)): close the gaps found by the first full mutation run (124 missed of 1,373): unit and boundary tests, CLI renderer tests, dead-guard deletion and documented exclusions for equivalent mutants.
- **`ADAPTER-PASEO-FOLLOWUPS`** (`p2`, `adapter` — [`ADAPTER-PASEO-FOLLOWUPS.md`](docs/work-items/ADAPTER-PASEO-FOLLOWUPS.md)): Paseo plugin follow-ups from the `ADAPTER-PASEO-POLISH` review — arm stdio drain after normal child exit when descendants hold pipes, unify refused-item selection across refresh and reopen, clear selection after delivery even if refresh throws, bound test fixtures, and complete the live-daemon manual checklist.
- **`ADAPTER-PASEO-EFFORT`** (`p2`, on hold, `adapter` — [`ADAPTER-PASEO-EFFORT.md`](docs/work-items/ADAPTER-PASEO-EFFORT.md)): join `kalibr stats --json` deliveries to host-side Paseo agent effort, active time, cost, and transcripts locally in the plugin (nothing written to Git); waiting on `@getpaseo/plugin` to expose per-agent usage.
- **`CORE-RETRO-HEALTH-SIGNALS`** (`p3`, `core` — [`CORE-RETRO-HEALTH-SIGNALS.md`](docs/work-items/CORE-RETRO-HEALTH-SIGNALS.md)): gate latency as a recorded fact (`Gate-Seconds` trailer, median and p90 in `kalibr stats`).

## Exploring

Candidates, not commitments: an idea becomes planned work only once it has a work item. Sizes are rough (S/M/L).

**Direction.** kalibr becomes the delivery ledger for agent work: the place a repository states what "done" means and proves it happened. Every delivery is one commit carrying re-checkable evidence (who built it, who reviewed it, what the gate cost, what it later broke). Parallel lots are first-class, derived from refs and worktrees rather than a registry. Attested facts are labelled as attested, heuristics as approximate.

### Evidence quality

- **Minimum kalibr version** (S): `min_kalibr_version` in `.delivery.toml`, checked by `check` and surfaced by adapters, so an outdated binary cannot deliver without the evidence trailers a newer contract expects.
- **Exact rework links** (M): a `reworks = ["ID"]` frontmatter key becomes a `Reworks: <ID>` trailer and an exact rework count in `retro`, next to the 14-day path heuristic.
- **Reviewer escape rate** (S, after rework links): per reviewer, the share of accepted deliveries later reworked or reverted.
- **Raw delivery records** (S): `stats --records` emits one record per delivery, so new questions are answered with `jq` instead of new aggregate keys.
- **Gate attempts and latency** (S/M): failed gate runs per item and `Gate-Seconds` at finish (extends `CORE-RETRO-HEALTH-SIGNALS`).

### Parallel lots

- **In-progress items** (M): `board` marks an item in progress when a worktree or branch is named after it; no lock file.
- **Overlap hints** (M): report paths changed by two in-flight lots before either reaches `finish`.
- **Review carry-over across a disjoint rebase** (M, opt-in): a receipt stays valid when the base moved only on paths the lot did not touch; the gate always re-runs.
- **Gate receipt** (S/M, opt-in): `finish` reuses a passing gate run on an identical tree, command and base.

### Authoring and integrations

- **Backlog writes over MCP** (S/M): `new --body-file` and an MCP `create_item` tool, so reviewers file follow-ups without leaving the host.
- **Release-note delivery log** (S): `kalibr log --since <tag>` lists deliveries as release-note material.
- **CI check** (S): a GitHub Action that runs `check --since` on pull requests and annotates findings.
- **Verifiable reviews in `pr` mode** (M): a `Review-Fingerprint` trailer that `check --since` recomputes from the delivered tree.

### Out of scope

kalibr is not a tracker: no status workflow, assignment, estimates, due dates, sprints, comments or planning views. Priority only orders ready work, and `board` stays the dependency and cycle projection. It does not route or recommend models, run reviewers or agents, call forge APIs, meter tokens or cost, sign identities, grow a policy DSL, rewrite history, or render dashboards. It records and exports facts; repositories and hosts decide and act.
