# For AI agents

kalibr is designed to be driven by coding agents. If you are one, this page is your contract.

## Detection

A repository uses kalibr if it contains `.delivery.toml` at its root.

## Delivery loop

1. `kalibr config --json` → note `data.base_branch`, `data.trailer`, `data.work_items_dir` and `data.review`. Then `kalibr check --json` → if `data.ok` is `false`, report the `error` findings (with their `fix_hint`) before starting any work.
2. `kalibr ready --json` → if `data.items` is empty, stop: run `kalibr board --json` to tell an empty backlog (`items: []`) from a blocked one (`unmet_dependencies`, `cycles`) and report it. Otherwise take `data.items[0]`; items are already sorted by priority, rank and id.
3. `kalibr show <ID> --json` → read `data.body` for the acceptance criteria.
4. Work in an isolated Git worktree branched from `base_branch`. Never implement on the base branch directly.
5. `kalibr gate --json` → iterate until `data.passed == true`. Read `data.stderr_tail` / `data.stdout_tail` on failure.
6. `kalibr review status <ID> --json` → if `data.status` is `not_required`, continue. Otherwise get a review of the diff (from **another model family** when `review.cross_family` is `true`), record it with `kalibr review record <ID> --impl <your model> --reviewer <reviewer model> --verdict <verdict> --json` (pass `--issue <category>` for `fix_before_merge` / `block` verdicts as needed), and act on `data.status`:
   - `approved`: continue;
   - `blocked` after `fix_before_merge`: fix, re-run the gate, and request review again;
   - `blocked` after `block`: stop and escalate to a human;
   - `stale`: the diff changed after the review; review again;
   - `ambiguous_family`, `same_family_violation` or `unknown_family`: get the review from a model whose family is declared in `[review.families]` and differs from the implementer's (add the prefix of a new model there).
7. Implement, **do not commit**, then close with `kalibr finish <ID> -m "<type>(<scope>): <subject>" --json` (add `--impl-model <model> [--impl-thinking <level>]` when no review receipt will exist, so stats and retro attribute the delivery; `--dry-run` first: `data.commit_paths` lists exactly what the commit will change). It runs the gate and the review check on your uncommitted working tree, then makes **one** commit holding the implementation, the removal of the item and the trailer, and fast-forwards the base (`merge`) or pushes the branch (`pr`), using plain `git add -A`, `rm`, `commit`, `merge --ff-only`, `update-ref` and `push`. It refuses states `git add -A` cannot commit faithfully (unmerged paths, `assume-unchanged`/`skip-worktree` entries, a path staged differently from the working tree, an edited or untracked work-item file, uncommitted changes on the base branch): read `data.reason` and fix it. If `data.success` is `false`, read `data.reason`, `data.message` and `data.recovery_hint`: fix and re-run. If `integrate` failed, nothing is rolled back: the delivery commit stays on your branch and the hint gives the exact commands to finish it by hand or undo it (`git reset -q --mixed <old HEAD> && git --literal-pathspecs checkout -- <item>`, which keeps your changes in the working tree). Never close by hand otherwise.

## Parse rules

- Never decide from the exit code alone (a gate can itself exit `2`). First try to parse stdout as one complete JSON envelope.
- If it parses, branch on `ok`: on `false`, surface `error` verbatim (usage errors under `--json` are `ok: false` with exit `2`). For `gate`, `ok: true` only means the gate *ran*; success is `data.passed`.
- If stdout is empty or not a complete JSON object, treat it as a usage or output failure and read stderr. This includes a failed stdout write (closed pipe, full disk): exit `1` with a stderr diagnostic, and stdout may be empty or hold a truncated envelope.
- Ignore unknown fields: new keys may be added within `schema_version: 2`; breaking changes bump the version.
- Human-mode output is for people and is not stable. Always use `--json`.

## Drop-in resources

- [`adapters/skill/SKILL.md`](../adapters/skill/SKILL.md): optional portable skill describing the delivery loop for any agent harness (authoritative channels are `AGENTS.md` via `kalibr init --agents` and `kalibr mcp`).
- [`AGENTS.md`](../AGENTS.md): invariants and style rules for agents contributing to kalibr itself.
- `kalibr mcp`: the same operations as MCP tools, see [MCP server](#mcp-server) below.

## MCP server

`kalibr mcp` is a synchronous stdio [MCP](https://modelcontextprotocol.io) server (newline-delimited JSON-RPC 2.0, no network, no async runtime). It serves the repository given by `--repo` (default: the directory the host starts it in) and exposes the delivery loop, stats, and retro as 10 tools, so an agent never has to shell out:

| Tool | Same payload as | Use |
| --- | --- | --- |
| `list_ready_items` | `ready --json` | pick the next item |
| `board` | `board --json` | the whole backlog |
| `show_item {id}` | `show --json` | read the spec before implementing |
| `check` | `check --json` | lint the contract and backlog |
| `run_gate {base?}` | `gate --json` | verify your work (output captured) |
| `review_status {id, base?}` | `review status --json` | is a cross-family review still needed? |
| `review_record {id, impl_model, impl_thinking?, reviewer_model, reviewer_thinking?, verdict, rounds?, summary?, base?, issues?}` | `review record --json` | record the reviewer's verdict |
| `finish_item {id, message, dry_run?, impl_model?, impl_thinking?, waive_review?}` | `finish --json` | deliver; normally called by the host/orchestrator, not the implementing agent (`dry_run` previews `commit_paths`; `impl_model` / `impl_thinking` record `Impl-Model` / `Impl-Thinking` on a delivery without a review receipt, so `stats` / `retro` attribute it; an accepted receipt takes precedence; `waive_review` waives a required review that has no receipt, recording `Review-Waived: <reason>`, and is refused with `waiver_not_applicable` otherwise) |
| `delivery_stats {days?}` | `stats --json` | empirical delivery stats from Git trailers and numstat (read-only) |
| `delivery_retro {days?}` | `retro --json` | evidence-based steering signals from Git delivery history (read-only) |

Every result carries the command's `data` as `structuredContent` (and the same JSON as a text block). A failure is a result with `isError: true` and never ends the session: a failing gate or a failed `finish` step returns its report (with `recovery_hint`), any other error returns the CLI's `ok: false` envelope. Configure it in your host:

```sh
# Claude Code (--scope project writes .mcp.json, shared with the team)
claude mcp add --scope project kalibr -- kalibr mcp
```

```toml
# Codex: ~/.codex/config.toml
[mcp_servers.kalibr]
command = "kalibr"
args = ["mcp"]
```

```json
// Paseo and any host taking a command + args (e.g. .mcp.json)
{ "mcpServers": { "kalibr": { "command": "kalibr", "args": ["mcp"] } } }
```

If the host does not start the server inside the repository, pass it: `"args": ["--repo", "/path/to/repo", "mcp"]`. See [`architecture.md`](architecture.md#mcp-server-kalibr-mcp) for protocol details.

## Paseo plugin

The [Paseo adapter](../adapters/paseo/README.md) (`adapters/paseo/`) provides a Finish panel (preview with `finish --dry-run`, then one-commit delivery) and automatically injects `kalibr mcp` tools and delivery workflow instructions when an agent opens in a kalibr repository. Install from a checkout with `paseo plugin install <path>/adapters/paseo` (or its alias `paseo plugin add`; smoke-tested on Paseo 0.21.2).

---

See also: [CLI reference](cli.md) · [Core concepts](concepts.md) · [Architecture & contracts](architecture.md)
