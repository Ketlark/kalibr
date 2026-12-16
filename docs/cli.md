# CLI reference

## Commands

```text
kalibr [--repo <PATH>] [--json] <COMMAND>

  init [--force] [--agents]
                          Scaffold .delivery.toml and the work-items directory (and AGENTS.md with --agents)
  config                  Print the parsed delivery contract
  new <ID> --title <T> [--priority <P>] [--on-hold <REASON>] [--rank <N>] [--lane <L>] [--depends-on <ID>...]
                          Scaffold a new work item under <work_items_dir>
  ready                   Actionable (p0, p1, p2) open items whose dependencies are all delivered; later and held (`on_hold`) items are excluded
  board                   All open items (READY, DEFERRED for later, ON HOLD with the reason, BLOCKED), delivered IDs and dependency cycles
  show <ID>               One work item; a delivered item is read from its delivering commit's parent (`state: delivered`, `delivered_commit`)
  gate [--base <REF>]     Run the repository quality gate
  check [--since <REF>]   Lint the repository contract, backlog, Git hygiene, and optional `--since` delivery history (read-only)
  review record <ID> --impl <MODEL> [--impl-thinking <LEVEL>] --reviewer <MODEL> [--reviewer-thinking <LEVEL>] --verdict <V> [--rounds <N>] [--summary <S>] [--issue <CATEGORY>]... [--base <REF>]
                          Record a review receipt bound to the current diff
  review status <ID> [--base <REF>]
                          Evaluate the review policy for the current diff
  finish <ID> -m <MSG> [-m <BODY>]... [--impl-model <MODEL> [--impl-thinking <LEVEL>]] [--waive-review <REASON>] [--dry-run]
                          Atomic close: gate, review check, one commit (uncommitted work + item removal + trailer), merge or push
  stats [--days <N>]      Delivery metrics (by model, lane, reviewer) from Git trailers and numstat (default 14 days)
  retro [--days <N>]      Delivery steering signals (model x lane matrix, reviewer effectiveness, tooling alert) (default 30 days)
  update [--check]        Check Git release tags or run the installed `kalibr-update` updater
  mcp                     Serve the delivery loop, stats, and retro as MCP tools over stdio (see `docs/agents.md`)
```

- `finish --impl-model <MODEL> [--impl-thinking <LEVEL>]` records `Impl-Model` (and `Impl-Thinking`) on a delivery that has no current accepted review receipt, so `stats` / `retro` attribute it (with `reviewed = 0`); a receipt's trailers take precedence. Same model/level rules as `review record`; `--impl-thinking` without `--impl-model` is refused in `pre_flight` (`reason = invalid_attribution`, also with `--dry-run`, before the gate runs).
- `finish --waive-review <REASON>` waives a **required** review that has **no receipt** (a `[review].required_on` match and no receipt for the base): the review check passes and the delivery commit carries `Review-Waived: <REASON>` in its trailer paragraph; `stats` / `retro` count it as `waived`, not reviewed. `<REASON>` is one non-empty line without control characters (`reason = invalid_waiver`). It is refused with `reason = waiver_not_applicable` when a receipt exists for the base (an engaged review is resolved, never waived) or when no review is required. Both refusals happen in `pre_flight`, also with `--dry-run`, before the gate runs. If a receipt appears while the gate runs, the finish is refused with `review_changed`.
- `--repo <PATH>` defaults to the current working directory (`.`). For repository commands (`new`, `ready`, `board`, `show`, `check`, `review`, `finish`, `stats`, `retro`), `--repo` must point at the top level of a Git worktree (linked worktrees are supported).
- `review record`: `--verdict` takes `accept`, `fix_before_merge`, or `block`. `--issue` is repeatable (`bug`, `tests`, `scope`, `complexity`, `spec_drift`) and is refused with `--verdict accept`. Recognised model-family prefixes: `anthropic` (`claude`, `anthropic`, `opus`, `sonnet`, `haiku`, `fable`), `openai` (`gpt`, `openai`, `chatgpt`, `codex`, `o1`/`o3`/`o4`), `google` (`gemini`, `gemma`, `google`, `antigravity`).
- `update`: in interactive human mode, kalibr also offers an optional consent-based update notice at most once every 24 hours (disable with `KALIBR_NO_UPDATE_CHECK=1`). `kalibr update --json` requires `--check`.

## JSON envelope

Every `--json` invocation prints exactly one JSON object on stdout, including command-line usage errors (`--help` and `--version` keep their plain-text output; `kalibr mcp` speaks JSON-RPC on stdout instead):

```jsonc
// success
{ "schema_version": 1, "ok": true,  "data": { /* command payload */ } }
// failure
{ "schema_version": 1, "ok": false, "error": "human-readable message" }
```

Example, `kalibr --json gate`:

```json
{
  "schema_version": 1,
  "ok": true,
  "data": {
    "command": "cargo test --workspace",
    "base": "main",
    "passed": true,
    "exit_code": 0,
    "duration_ms": 4365,
    "stdout_tail": "…",
    "stderr_tail": "…",
    "stdout_truncated": false,
    "stderr_truncated": false
  }
}
```

| Command | `data` payload |
| --- | --- |
| `init` | `{ config_path, work_items_path, base_branch, gate }` |
| `config` | the parsed `.delivery.toml` |
| `new` | `WorkItem` (same shape as `show`) |
| `ready` | `{ "items": [WorkItem] }` (unheld `p0`/`p1`/`p2` items with `state = "ready"` only) |
| `board` | `{ "items": [WorkItem], "delivered": [ID], "cycles": [[ID]] }` (every open item, `later` and held items included; `meta.on_hold` is the reason or `null`) |
| `show` | `WorkItem` = `{ meta, body, path, state, unmet_dependencies, delivered_commit }` (`delivered_commit` is `null` unless `state` is `delivered`) |
| `gate` | `GateReport` (above) |
| `check` | `{ ok, errors, warnings, findings: [{ code, severity, subject, message, fix_hint }] }` |
| `review record`, `review status` | `{ work_item, base, merge_base, fingerprint, changed_paths, matched_paths, status, receipt }` |
| `finish` | `{ work_item, mode, dry_run, success, steps: [{ step, status, detail }], failed_step, reason, review_status, message, recovery_hint, gate, message_check, commit, integration, commit_paths }` |
| `stats` | `{ window: { days, since_unix, until_unix }, deliveries, by_model, by_model_thinking, by_lane, by_reviewer, by_reviewer_thinking }` |
| `retro` | `{ window: { days, since_unix, until_unix }, deliveries, insufficient_data, tooling_deliveries, tooling_share, matrix, reviewers, alerts }` |
| `update --check` | `{ current, latest, update_available, install_method }` |

Full field-level contract: [`architecture.md`](architecture.md#4-json-wire-contract---json).

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success (gate passed) |
| `1` | kalibr error: config, Git, validation, I/O (`ok: false` envelope); also a failed stdout write (stderr diagnostic, stdout empty or truncated). For `check`, `1` also means error findings were reported (`ok: true`, `data.ok: false`); for `finish`, that a step failed (`ok: true`, `data.success: false`, see `data.reason`) |
| `1–255` | `gate` only: the gate command's own exit code (`ok: true`, `passed: false`); `1` when it has none |
| `2` | Command-line usage error from the argument parser: with `--json`, an `ok: false` envelope on stdout; without it, a diagnostic on stderr. For `gate`, `2` can also be the gate command's own exit code (`ok: true`, `passed: false`), so the exit code alone is ambiguous |

---

See also: [Core concepts](concepts.md) · [For AI agents](agents.md) · [Architecture & contracts](architecture.md)
