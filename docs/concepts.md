# Core concepts

## Work items

One Markdown file per item, at `<work_items_dir>/<ID>.md`, with a `+++` TOML frontmatter block:

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `id` | string | yes | Must equal the filename stem. Unique. |
| `title` | string | yes | Single-line short title. |
| `priority` | `p0` \| `p1` \| `p2` \| `p3` | yes | Ordering only: priority, then `rank`, then `id`. It never excludes an item from `ready`; `on_hold` does. `later` (removed in 0.3.0: use `p3`) and `waiting` (a hold is not a priority) are refused on open items. |
| `on_hold` | string | no (not held) | Why the item cannot start until something outside the backlog happens (an owner decision, a production condition). One non-empty line without control characters (same rule as the `--waive-review` reason); an empty value is refused, not read as "not held". A held item keeps its real `priority` but is never offered as ready work. Remove the key when the hold lifts. |
| `rank` | unsigned integer (`0`–`4294967295`) | no (`0`) | Lower comes first within a priority. |
| `lane` | string | no (`"feature"`) | Free-form stream (`core`, `cli`, `adapter`, …). |
| `depends_on` | list of IDs | no | Dependency graph. |
| `source` | list of strings | no | Pointers to specs, ADRs, issues. |
| `paths` | list of globs | no | What the item may change (same glob syntax as `[review].required_on`). When present, `kalibr finish` refuses with `path_outside_item`, before the gate and under `--dry-run`, any path of the whole lot (`merge_base..candidate`, the range the review judges: committed on the branch or not) outside the globs; the item file itself is always allowed. They are read from the item as committed in `HEAD`. Extend `paths` with a committed edit of the item. Absent: no check. |

The body is free-form Markdown: context, acceptance criteria, objective metrics.

## Delivered, ready, blocked

- **Delivered**: a commit reachable from `HEAD` carries the trailer `<trailer>: <ID>` (default `Work-Item`). The delivery commit also removes the item file. `kalibr show <ID>` (and MCP `show_item`) still returns a delivered item: its fiche is read from the parent of the delivering commit and reported with `state: delivered` and `delivered_commit`.
- **Ready**: an open item (file present) not on hold, whatever its priority (`p0` to `p3`), whose every dependency is delivered *and* no longer open. `kalibr ready` and the MCP `list_ready_items` return only these, ordered by priority, then `rank`, then `id`.
- **On hold**: an open item with `on_hold` set, whatever its priority, whose dependencies are met. Its `state` stays `ready` in JSON, but it is never offered, its dependents stay blocked, and it is reachable by ID with `show` and `finish`; but `kalibr board` lists it under `ON HOLD` with the reason, and JSON exposes it through `meta.on_hold`. A held item with unmet dependencies is `blocked`, like any other. An open item still written with `priority = "waiting"` or `"later"` is refused at parse time; `kalibr check` reports each one (`item_priority_waiting`, `item_priority_later`): set a `p0`-`p3` priority (`p3` for `later`) and `on_hold = "<reason>"` if it must not be offered. The historical fiche of a delivered item written that way is still shown by `kalibr show`, as `p3` held by `historical priority <value>`.
- **Blocked**: anything else, with `unmet_dependencies` listing the reasons. Unknown IDs count as unmet. A reopened item (file present again despite an old trailer) is open and keeps its dependents blocked.
- **Cycles** are reported on the board and never crash a command.

## The gate

`[gate].command` runs from the repository root through `sh -c` (`cmd /S /C` on Windows).

- `{{base}}` expands to `--base` or `base_branch`. Because it is interpolated into a shell command, it must be non-empty, must not start with `-` or `~`, and may only contain `[A-Za-z0-9._/@~-]` (so `origin/main` and `HEAD~1` work).
- Inherited `GIT_*` repository-selection and config-override variables are removed, so hooks and worktrees cannot redirect Git calls made by the gate.
- When `kalibr finish` runs the gate, the gate process gets `KALIBR_WORK_ITEM` (the item ID) and `KALIBR_WORK_ITEM_PATH` (the item file relative to the repository root, `/`-separated), so a gate can read the item file to know what the lot touches. `kalibr gate` run alone sets neither.
- **Human mode** inherits stdio and prints a one-line summary on stderr.
- **`--json` mode** captures bounded 16 KiB stdout/stderr tails, never leaks child output to stdout, and reports `exit_code` and `duration_ms`. `*_truncated: true` means the tail may be incomplete.
- A failing gate is a *result*, not a kalibr error: `ok: true`, `passed: false`. kalibr exits with the gate's own exit code; if the gate was killed by a signal (`exit_code: null`) or returned a code outside `1..=255`, it exits with `1`.

## Repository contract (`.delivery.toml`)

```toml
work_items_dir = "docs/work-items"      # relative, must stay inside the repository
trailer        = "Work-Item"            # Git trailer token: [A-Za-z0-9][A-Za-z0-9-]*
base_branch    = "main"
finish_mode    = "merge"                # "merge" (solo, local) | "pr" (team, remote)
# metrics_file is still accepted for v1 compatibility but unused (stats read Git trailers + numstat)

[gate]
command = "cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace -- --include-ignored"
run_by = "agent"                        # optional; "host": agents are told not to run the gate, `finish` runs it

[commit]                                # optional
message_check = "npx commitlint"        # reads the exact delivery message on stdin; non-zero refuses

[review]
cross_family = true                     # reviewer should come from another model family
required_on  = ["crates/core/**"]       # paths where cross-family review is mandatory

[review.families]                       # which model names belong to which family (kalibr ships none)
anthropic = ["claude", "anthropic", "opus", "sonnet", "haiku", "fable"]
openai    = ["gpt", "openai", "chatgpt", "codex", "o1", "o3", "o4"]
google    = ["gemini", "gemma", "google", "antigravity"]
```

A model identifier is split on non-alphanumerics and each token is matched by prefix against these lists, so a new model needs only its prefix added to the table. Implementer and reviewer must land in different families; an identifier matching no family is refused when `cross_family = true`, as is one matching two. `cross_family = true` without `[review.families]` is a configuration error, and `kalibr init` writes the starter table above.

`kalibr finish` commits with every Git hook disabled, so a repository's `commit-msg` hook never runs. `[commit].message_check` brings that lint back inside the delivery: a shell command run like the gate (same shell, working directory and `GIT_*` scrub), before the gate and also under `--dry-run`. It receives on stdin the exact message the delivery commit will carry, trailers included, and a non-zero exit refuses the finish with `reason = message_rejected` (the report keeps the command's output tails in `message_check`; nothing was changed). kalibr never rewrites the message.

`kalibr init [--agents]` scaffolds `.delivery.toml` by auto-detecting `base_branch` and `[gate]` for Cargo, npm/pnpm/yarn/bun, Go, and pytest repositories. If no known manifest is found, `[gate]` is left commented out: set `command` yourself before running `kalibr gate`.

---

See also: [CLI reference](cli.md) · [For AI agents](agents.md) · [Architecture & contracts](architecture.md)
