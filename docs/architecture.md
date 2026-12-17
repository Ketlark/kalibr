# Architecture & Contracts

## 1. Design boundaries

`kalibr` is split into two strict layers:

- **`crates/core` (`kalibr-core`)**: pure synchronous Rust library owning configuration (`.delivery.toml`), work-item parsing, dependency resolution, Git trailer inspection, gate execution, atomic finish orchestration, review records, and outcome metrics. It has **no CLI formatting, no UI, no network calls, and no LLM/provider code**. Internally, `crates/core/src/` is organized into:
  - a minimal **shared kernel**: `git/{mod,process,repo,log,rules}.rs` (single `git` spawn core and env scrubbing, shared read-only repo queries, history and object queries, shared ref/quoting/scratch-dir helpers), `config/` (`.delivery.toml`, `init` probing, `AGENTS.md` section), `markdown.rs` (CommonMark fence recognition shared by `config/` and `check/`), and `error.rs` (root `Error` holding shared infra/config variants and wrapping slice errors via `#[error(transparent)]`);
  - cohesive **feature slice directories**: `work_item/` (`WorkItemError`), `gate/` (`GateError`), `review/` (`ReviewError`), `check/` (`CheckError`), `finish/`, and `metrics/`, each re-exporting its public API from `mod.rs` with private or `pub(crate)` internal submodules.
- **`crates/cli` (`kalibr`)**: thin executable exposing:
  - human and `--json` CLI subcommands (`init`, `config`, `new`, `ready`, `board`, `show`, `gate`, `review`, `finish`, `check`, `stats`, `retro`, `update`);
  - `kalibr mcp`, a synchronous JSON-RPC 2.0 `stdio` MCP server backed directly by `kalibr-core`.
- **`adapters/`**: thin integration skins that never reimplement core logic:
  - `adapters/paseo/`: Paseo plugin calling `kalibr ... --json` via `execCommand` and rendering native Paseo UI surfaces.
  - `adapters/skill/`: portable `SKILL.md` teaching any coding agent the delivery loop.

### Executable invariants

The architectural boundaries above are enforced deterministically on every `cargo test --workspace` run (budget: under 500 ms for the two test files combined).

- **Dependency budget & pure core boundary** (`crates/core/tests/invariants.rs` — `guard_1_*`): parses `Cargo.lock` and `crates/core/Cargo.toml`. Fails if a forbidden async/HTTP/DB/Git-binding crate (`tokio`, `async-std`, `smol`, `reqwest`, `hyper`, `git2`, `rusqlite`, `sqlx`, `openssl`, `ureq`) appears anywhere in the workspace graph, or if `kalibr`, `clap` or its sub-crates are *reachable* from `kalibr-core`. Reachability is a transitive walk of the lock graph; version-qualified entries (`"name 1.2.3"`) resolve to that exact version, entries with a `(source)` qualifier must also match the package's `source` (two same-name, same-version packages from different sources are distinct), an unqualified entry conservatively covers every match, and the failure prints the chain (`kalibr-core 0.1.0 -> helper 1.0.0 -> clap 4.x`).
- **Process-spawn confinement and git-env scrubbing** (`guard_2_*`): a deliberately simple, strict *lexical convention* over `crates/core/src/**/*.rs`, applied after blanking comments, string literals (cooked, raw `r#"…"#`, byte) and char literals such as `'{'`. It is a scan, not a proof.
  1. **Per-module allowlist.** `Command::new(` is allowed only in `crates/core/src/git/process.rs` (any function, subject to rule 2) and in `crates/core/src/gate/shell.rs`, where only the named private shell builders (`shell_command`, under both cfgs) may contain it, and only with the literal program `"sh"` / `"cmd"` — never `"git"`. `Command` may not be imported under an alias (`Command as X`) anywhere, and any function returning `Command` that is not an allowlisted builder fails, in every module. Builders may not be `pub` and may not execute the command. A stale allowlist (module missing) fails too.
  2. **Scrub right after construction.** Every other construction — a `Command::new(` in `crates/core/src/git/process.rs`, or *any mention* of an allowlisted builder (call, bare function reference such as `unwrap_or_else(shell_command)`, turbofish) — must be the initializer of `let mut <x> = …;`, and the very next statement, in the same block, must be `[path::]scrub_git_env(&mut <x>);` (trailing commas and whitespace are accepted). A conditional (`if …`), closure-deferred, combinator-wrapped, later, or wrong-variable scrub is a violation, as is a command that is not bound with `let mut`.

  Known limits: macros that build the executable name or the whole command dynamically; type aliases (`type C = Command;`); returning a command through a wrapper type or alias; a scrubbed command that is mutated afterwards (for example `.env("GIT_DIR", …)` — the per-call overrides applied after the scrub in the `review` lot's `run_git` are intentional and are not distinguished from a hostile one); exotic brace or const-generic function headers. `"git".to_string()` outside the allowlist is caught only by rule 1.
- **JSON wire contract stability (`schema_version = 2`)** (`crates/cli/tests/contracts.rs` — `guard_3_*`): runs the real `kalibr --json` binary on an unborn-repository fixture (`config`, `ready`, `board`, `show <id>`, `check`, `stats`, `retro`, `gate`), a fresh directory (`init`), a committed branch fixture (`review record`, `review status`, `new`, populated `stats`, populated `retro`), the real `finish` outputs of `finish_cli.rs` through the shared `check_finish_contract` (a delivery with an uncommitted implementation, a failed gate, a `pr` delivery, and a failed `pr` integration that keeps `commit` non-null), and a local bare remote (`update --check`), asserting exact sorted key sets at every level, value types, `schema_version == 2`, and that `WorkItem.path` is `/`-separated on every OS (unconditional). Removed or retyped keys are diagnosed as breaking changes requiring a `schema_version` bump; undocumented added keys ask to be documented in `docs/architecture.md` and added to `contracts.rs`. The `ok: false` envelope is checked through one representative command, `show <missing-id>`, because every command shares the same error serializer; other commands' error paths and a failing gate (`ok: true`, `passed: false`) are not exercised. Every check runs on all platforms (the `finish` fixtures gate with `exit 0` / `exit 1`, valid under `sh` and `cmd`).
- **Self-board hygiene** (`crates/core/tests/invariants.rs` — `guard_4_*`): runs `Board::load` on the repository root (read-only) and asserts zero parse errors and zero dependency cycles among open work items. The check is skipped, with a diagnostic, only when the checkout has no `.git` file or directory at its root (for example a source tarball). Once `.git` exists — a clone, a linked worktree where it is a file, or a shallow CI checkout — any config, git discovery or `Board::load` failure fails the test.

## 2. Repository contract (`.delivery.toml`)

```toml
work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
finish_mode = "merge" # "merge" | "pr"
# metrics_file is still accepted and kept in `config --json` for schema v1 compatibility, but is unused (stats are read from Git trailers and numstat).

[gate]
command = "cargo test --workspace"
run_by = "agent"                 # optional: "agent" (default) | "host"

[commit]                         # optional
message_check = "npx commitlint"   # reads the delivery message on stdin

[review]
cross_family = true
required_on = ["crates/core/**"]

[review.families]                # required while cross_family is true (the default)
anthropic = ["claude", "anthropic", "opus", "sonnet", "haiku", "fable"]
openai = ["gpt", "openai", "chatgpt", "codex", "o1", "o3", "o4"]
google = ["gemini", "gemma", "google", "antigravity"]
```

`[review.families]` maps a family name (`^[a-z0-9][a-z0-9._-]*$`) to a non-empty list of lowercase alphanumeric token prefixes; kalibr ships no model names. `cross_family = true` (the default, also when `[review]` is absent) without a `[review.families]` table makes `.delivery.toml` invalid (`InvalidConfig`, `config_invalid` in `kalibr check`) with a message that prints a starter table; `kalibr init` writes that starter table. `kalibr config --json` exposes the table as `review.families: { "<name>": ["<prefix>", ...] }` (additive key).

`[gate].run_by` says who runs the gate: `"agent"` (the default, also when the key or `[gate]` is absent) or `"host"`; any other value makes `.delivery.toml` unparsable (`InvalidToml`, the message names `run_by`). It changes what agents are told and nothing the CLI does: `kalibr gate` and `kalibr finish` behave exactly as without it (the host still runs the gate). With `"host"` the workflow text (see *Workflow text*) replaces its gate rule, and the one runtime effect is on the MCP server: `tools/list` omits `run_gate` and a `tools/call run_gate` is refused with a tool error (`isError`, an `ok: false` envelope) naming `[gate] run_by`, also when the call arrives anyway; an unreadable `.delivery.toml` never lets `run_gate` run (the call returns the config error). `kalibr config --json` exposes it as `gate.run_by` (`"agent"` | `"host"`, an additive key of the schema-v2 `config` payload; `gate` is `null` without a `[gate]` table, which means `"agent"`). The MCP server reads `.delivery.toml` for `initialize` and `tools/list` (an unreadable one gives the default text and the full list); in a `tools/call`, the `run_gate` policy check and the gate execution use one snapshot of it, so an edit between the two cannot run the gate under `"host"`. Tools that never consume the config (`board`, `list_ready_items`, `show_item`, `check`) do not read it through the server.

`[finish].behind_base` (optional table) says what `finish` does when the base moved ahead of the branch: `"refuse"` (the default, also when the key or `[finish]` is absent) refuses with `behind_base`; `"catch_up"` fast-forwards a branch that has **no commit of its own** to the base, over paths the lot does not touch (otherwise `catch_up_conflict`), carrying the uncommitted lot along, then finishes it (see "Catch-up" under the `finish` report below). Any other value makes `.delivery.toml` invalid with the key named. `kalibr config --json` gains `finish.behind_base`.

`[commit].message_check` is an optional shell command that `finish` runs on the exact delivery message (see *Atomic finish*). It is the repository's own commit-message lint: `finish` commits with every Git hook disabled, which also turns off a `commit-msg` hook, so the check is configured here instead. The table accepts only `message_check`; an unknown key or an empty (or blank) command makes `.delivery.toml` invalid (`config_invalid` in `kalibr check`). No `[commit]` table: no check. `kalibr config --json` exposes the table as `commit: { "message_check": <string> | null }` (additive key).

### Workflow text

One normative agent workflow text lives in the binary (`kalibr_core::config::workflow_text(run_by)`): the gate rule depends on `[gate].run_by`: "Run `kalibr gate` until it passes." (`agent`) or "Do NOT run `kalibr gate`: the host runs the gate once, in `kalibr finish`. Run only the checks your repository's instructions name for your change." (`host`); every other rule is identical. `config --json` and MCP `initialize` serve the text for the repository's value. `init --agents` uses the `.delivery.toml` `init` has just written, whose omitted `run_by` means `agent`, so it writes the `agent` text. A direct `upsert_agents_md` on an existing repository follows its configured `run_by` (the `agent` text when there is no `.delivery.toml`) and refuses an invalid config. The review rule is "ask `kalibr review status`; only `not_required` and `approved` let `finish` proceed". The text is served identically through `config --json` (`data.workflow`, an added key of the schema-v2 `config` payload), the MCP `initialize` result (`instructions`) and the `init --agents` section (the same text between the `kalibr:start` / `kalibr:end` markers). Adapters, skills and docs read or link it and keep no copy. `init --agents` replaces an existing marked section (including the pre-0.3.0 text) and leaves every byte outside the markers alone; in a file with CRLF line endings the section is written with CRLF, so it equals the served text after newline normalisation, not byte for byte. Re-running it in an initialised repository needs `--force`, which also overwrites `.delivery.toml`.

### Initialization (`kalibr init`)

`kalibr init [--force] [--agents] [--json]` scaffolds `.delivery.toml` (detecting `base_branch` from `refs/remotes/origin/HEAD`, local `main`/`master`, or the current branch, and writing an active `[gate]` when `Cargo.toml`, `package.json` with a `test` script, `go.mod`, or `pyproject.toml` with a `[tool.pytest` table is found; the unused `metrics_file` key is omitted from the generated template though still accepted and serialized by `config --json`) and `<work_items_dir>` (default `docs/work-items`). The template ends with the starter `[review.families]` table (today's vendor prefixes), without which the generated `cross_family = true` would not load. Fails if `.delivery.toml` already exists unless `--force` is passed. With `--agents`, creates or idempotently updates a marker-delimited kalibr section (`<!-- kalibr:start -->` / `<!-- kalibr:end -->`) in `AGENTS.md` without modifying text outside the markers. In `--json` mode, `data` is `{ "config_path": "<path>", "work_items_path": "<path>", "base_branch": "<branch>", "gate": "<command>" | null }`.

### Gate execution & JSON payload

`kalibr gate [--base <ref>]` executes `[gate].command` from the repository root (`sh -c <command>` on Unix, `cmd /S /C "<command>"` via `raw_arg` on Windows; the Windows path runs in CI through the `cmd`-specific gate tests), with inherited `GIT_*` repository-selection and config-override variables scrubbed so hooks and worktrees cannot redirect nested Git calls. Every `{{base}}` placeholder in `[gate].command` is replaced by `--base` if given or `base_branch` otherwise; the resolved base ref must be non-empty, not start with `-` or `~` (a leading `~` would undergo shell tilde expansion), and contain only `[A-Za-z0-9._/@~-]`. Missing `[gate]` configuration fails with a configuration error (`ok: false` in `--json` mode).

**Work-item variables.** When `finish` runs the gate, the gate process gets `KALIBR_WORK_ITEM` (the item ID) and `KALIBR_WORK_ITEM_PATH` (the item file relative to the repository top level, `/`-separated, the path finish commits the removal of), so a repository whose gate depends on the lot reads what it needs from the item file itself (an extra frontmatter key is tolerated). `kalibr gate` run alone (CLI and MCP `run_gate`) delivers no item: it removes both variables from the gate environment, even if kalibr itself runs inside the gate of a `finish`. Nothing else in the gate environment changes, and kalibr exports no other item metadata.

- **Human mode**: inherits stdin, stdout, and stderr for live streaming and prints a one-line summary (`gate passed in N ms` or `gate FAILED (exit X) in N ms`) to stderr.
- **`--json` mode**: attaches null stdin, drains stdout and stderr concurrently into bounded 16 KiB UTF-8 tails (`stdout_tail`, `stderr_tail`) cut on char boundaries (waiting up to a 2 s drain grace period after the child exits in case background descendants keep pipes open), never writing child output directly to stdout, and emits a single `Envelope<GateReport>` with `ok: true` whenever the gate process runs (even if `passed` is `false`). `stdout_truncated` / `stderr_truncated` is `true` whenever the tail may not contain the full output (either because bytes were dropped by the 16 KiB bound or because capture stopped at the 2 s grace deadline before EOF). Known limitation: after the grace period expires, reader threads remain detached until the pipe's last writer (e.g., a background grandchild) exits; `kalibr` does not kill descendants.
- **Exit code**: `0` when the gate passes; otherwise the child's exit code if in `1..=255`, or `1`.

```json
{
  "schema_version": 2,
  "ok": true,
  "data": {
    "command": "cargo test --workspace",
    "base": "main",
    "passed": true,
    "exit_code": 0,
    "duration_ms": 1420,
    "stdout_tail": "...",
    "stderr_tail": "...",
    "stdout_truncated": false,
    "stderr_truncated": false
  }
}
```

### Review policy

`kalibr review record <ID> --impl <model> [--impl-thinking <level>] --reviewer <model> [--reviewer-thinking <level>] --verdict accept|fix_before_merge|block [--rounds N] [--summary "..."] [--issue <bug|tests|scope|complexity|spec_drift>]... [--base <ref>]` stores a receipt; `kalibr review status <ID> [--base <ref>]` evaluates it. Both print the same `Envelope<ReviewReport>` in `--json` mode and exit `0` whenever the report is computed: the status is data, enforced later by `finish` (`ReviewStatus::is_satisfied()` is true for `not_required` and `approved`). `<ID>` must be an open work item. The base defaults to `base_branch` and obeys the gate's ref rules (non-empty, no leading `-` or `~`, `[A-Za-z0-9._/@~-]`); the diff anchor is `git merge-base <base> HEAD`.

- **Storage, locking & round history**: `<git-common-dir>/kalibr/reviews/<ID>.json` (`git rev-parse --git-common-dir`), written atomically (temp file + rename). Inside Git metadata it never appears in `git status`, and the main checkout and every linked worktree share it. To prevent last-writer-wins history loss between competing `review record` runs on the same item, `record_review` exclusively creates a sibling lock file `<ID>.json.lock` (`create_new(true)`, removed on drop) across the read-snapshot-write cycle and refuses a competing writer with `ReviewError::ReceiptLocked` (including the path to remove if a previous run crashed). `review status` stays lock-free and read-only. The file carries `schema_version: 1`. When a receipt already exists for `<ID>`, recording a new one moves the previous receipt (`impl_model`, `impl_thinking`, `reviewer_model`, `reviewer_thinking`, `verdict`, `issues`, `rounds`, `summary`, `fingerprint`, `recorded_at_unix`) onto the end of the `history` array in the same file (chronological, oldest first). Recording over a corrupt receipt fails with `ReviewError::InvalidReceipt` without modifying the corrupt bytes. Receipt files written before `issues`, `history`, or thinking levels existed still load (`#[serde(default)]` to empty arrays / `null`). Review status and eligibility stay based strictly on the latest receipt.
- **Closed issue categories**: `--issue` (repeatable; MCP `issues?: string[]`) takes values from `bug`, `tests`, `scope` (under-delivers the fiche), `complexity`, and `spec_drift` (does something the fiche did not ask for), normalized to sorted unique values. Issues are optional with `fix_before_merge` or `block` and refused with `accept` (`ReviewError::InvalidInput` on record, `ReviewError::InvalidReceipt` on load).
- **Effective working tree**: the snapshot is **read-only for the repository**. The real index file is *copied* into a private directory created exclusively under the OS temp dir (removed on drop, including on error), `git add -A -- .` runs against the copy, and `git write-tree` yields a tree. Seeding from the real index, not `HEAD`, keeps staged-only state (a force-added ignored file, a staged mode under `core.fileMode=false`, a staged gitlink advance) so the result is the same untracked, staged or committed. Every snapshot command (`ls-files -u`, `add`, `write-tree`, `diff-tree`, `hash-object`) runs with `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY` (a private `objects/` in that directory) and `GIT_ALTERNATE_OBJECT_DIRECTORIES` (the real object database, read-only) set after the environment scrub, so nothing is written to `.git/objects`, the real index or the working tree, and a read-only `.git/objects` is fine. Only `record` writes, and only `<git-common-dir>/kalibr/reviews/<ID>.json`. While the index has unresolved conflicts (`git ls-files -u`), the snapshot fails with a structured `UnmergedIndex` error instead of staging conflict markers. Cost is O(changed + untracked files): unchanged tracked files are matched by the copied index's stat data and are not re-read, while every untracked non-ignored file is read and hashed on each call. A large untracked tree that is not ignored (build output, `node_modules`) therefore slows every `status` and `record` and needs scratch space in the temp dir about the size of its content; ignore such directories.
- **Index normalization**: on the private copy only, `assume-unchanged` and fsmonitor-valid bits are cleared for every entry and `skip-worktree` for entries whose file exists in the working tree, so edits Git was told to ignore still change the fingerprint (a skip-worktree entry whose file is absent stays as is).
- **No side effects from configuration**: every Git process that reads the index runs with `core.hooksPath` pointing at an empty directory inside the private snapshot directory (no hook, e.g. `post-index-change`, ever runs), `core.fsmonitor=false` and `core.untrackedCache=false` (no fsmonitor hook or daemon is queried and no cache is written). That includes the split-index detection (`git rev-parse --shared-index-path` on the real index); the snapshot commands additionally set `core.splitIndex=false` (no `sharedindex.*` file is written). The `config --list` call that reads the repository's own `core.splitIndex` and `core.sparseCheckout` values is not overridden. Configured clean filters and `.gitattributes` normalization may still run while files are staged into the private index.
- **Unsupported repository states** fail with a structured `UnsupportedRepoState { reason }` error instead of being emulated: a split index (`core.splitIndex=true`, or `git rev-parse --shared-index-path` names a shared index), sparse checkout (`core.sparseCheckout=true`, or sparse-directory entries in the index), and an OS temp directory inside the working tree (the error tells you to set `TMPDIR`, or `TEMP`/`TMP` on Windows, outside the repository; this is checked first, before any Git process is spawned). Limitation: Git refreshes a shared index's modification time whenever any command reads a split index, so detecting one cannot leave that mtime untouched (its bytes and name never change).
- **Concurrency and cleanup limits**: the snapshot has no transactional isolation against concurrent staging or edits, so a caller that acts on the status (`finish`) must re-run the check immediately before committing. Cleanup of the private directory happens on drop and is not guaranteed after abrupt termination (kill, power loss), which can leave a `kalibr-review-snap-*` directory in the temp dir. On Windows the private directory inherits the ACLs of the temp directory; on Unix it is created with mode `0700`.
- **Changed paths**: the entries of `git diff-tree -r -z --raw --no-renames --no-abbrev --ignore-submodules=none <merge-base> <tree>` (a rename is a delete plus an add; `--ignore-submodules=none` keeps a gitlink advance visible even under a submodule's `ignore = all`), sorted by Git in byte order and `/`-separated. `matched_paths` are those matching `[review].required_on`. A changed path that is not valid UTF-8 fails with an `invalid review input` error instead of being substituted.
- **Fingerprint**: `git hash-object --stdin` over `kalibr-review-fp-v2\0` followed by that raw NUL-delimited `diff-tree` output. Every entry carries old and new mode, old and new object id, status and the raw path bytes, so the fingerprint changes on any content, mode (`chmod +x`), symlink-target, file/symlink swap, gitlink (nested repository commit) or deletion change, and binds the merge-base content. It is identical whether a reviewed change is untracked, staged or committed. Ignored files never matter.
- **`required_on` globs**: `*` any run of characters except `/`, `?` one character except `/`, a segment that is exactly `**` zero or more whole segments.
- **Model families**: declared by the repository in `[review.families]` (family name -> token prefixes), never by the binary. `model_family` lowercases the identifier and splits it on non-alphanumerics; a token names a family when it starts with one of its prefixes, so version-suffixed aliases work (`claude3`, `gpt5`). The OpenAI o-series is expressed as the prefixes `o1`, `o3`, `o4`, which also match `o10`: list longer tokens (`o1mini`) when that matters. An identifier naming no declared family is `other:<first token>`. Equal values are the same family. Serialized as the declared family name or `other:<token>`. The core enforces separation only: implementer and reviewer must fall in different families (`same_family_violation`), and with `cross_family = true` an `other:*` identifier is `unknown_family`. Receipts are judged against the table active at `review status` and `finish`. Loading a receipt checks its structure only, so a table edit never makes a stored receipt (or one of its history rounds) unreadable; an identifier that now names two families makes the current receipt `ambiguous_family` until a corrected review is recorded, which keeps the old rounds in `history`. The stored `impl_family` / `reviewer_family` are recomputed on every load, so editing the table applies to receipts recorded earlier (the receipt file format is unchanged). An identifier whose tokens name *different* recognized families (`openai/claude-opus`) or that contains control characters (line breaks included) is rejected by `record` (`ReviewError::InvalidInput`); receipt loading rejects only control characters and empty identifiers (`ReviewError::InvalidReceipt`). Model identifiers are self-reported declarations, not proof of who reviewed.
- **Receipt validation**: `record` (`ReviewError::InvalidInput`) and loading (`ReviewError::InvalidReceipt`) apply the same rules, except that loading does not apply the family table (see above): non-empty models without control characters (and, on `record`, naming at most one declared family), optional thinking levels matching `^[a-z0-9][a-z0-9._-]{0,31}$` (no control characters, no provider-specific normalization), `rounds >= 1`, no `issues` with verdict `accept`, and on load a matching work-item ID, `schema_version: 1`, and valid `history` entries.
- **Base identity**: the base is normalized once, when the review context is built (before the merge-base, the receipt comparison and the report), so `base` in the report, the merge-base and the comparison all use the same ref. The normalization is idempotent: a name that already is an exact local branch ref (`refs/heads/main`) is used as is and is never prefixed again, even when a branch literally named `refs/heads/main` (the ref `refs/heads/refs/heads/main`) exists; a `refs/heads/...` spelling that only names such a branch is ambiguous and refused (`invalid review input`): a name that is exactly a local branch (`for-each-ref refs/heads/`, case-sensitive) becomes `refs/heads/<name>`, anything else (a tag, a remote branch, a revision expression) is used as given. The receipt stores and compares the canonical form (a receipt recorded by an older version with the short name `main` is compared by its canonical form too, so it is still valid), so `review record` with its defaults and `kalibr finish` (which always passes `refs/heads/<base>`) refer to the same review, and a tag with the branch's short name is a *different* base.
- **Status precedence** (`ReviewStatus`, snake_case): a review is *required* when a changed path matches `required_on`, or when a receipt exists for this work item and base (`required_by`, below); not required → `not_required`; required and no receipt → `required`; fingerprint or base differs from the receipt → `stale`; `cross_family = true` and a model of the receipt names two declared families under the active table → `ambiguous_family`; `cross_family = true` and same family → `same_family_violation`; `cross_family = true` and either family is `other:*` → `unknown_family` (independence cannot be established); verdict `fix_before_merge` or `block` → `blocked`; otherwise `approved`. Only `not_required` and `approved` are satisfied.
- **`required_by`** (added to the schema-v1 report; `null`, `"required_on"` or `"receipt"`): why a review is required, `null` iff `status` is `not_required`. A receipt for this work item and the canonical base engages the review whatever its verdict or freshness, so `required_on` no longer decides once a review is recorded: a `fix_before_merge` or `block` verdict stays `blocked`, an edit after an accepted review makes it `stale`, and the family checks apply. A receipt recorded for another base engages nothing. `required_on` wins as the reason when a path matches too. Consequence: with `required_on = []`, a current same-family `accept` is `same_family_violation` and `finish` refuses it (`review_not_satisfied`) where it used to pass as `not_required`; a current cross-family `accept` is `approved` and writes the review trailers as before. A receipt cannot be withdrawn yet (a waiver is `CORE-REVIEW-WAIVER`). `review status` (human) prints `required by: a `required_on` match` or `required by: an existing receipt`.

```json
{
  "schema_version": 2,
  "ok": true,
  "data": {
    "work_item": "CORE-REVIEW-POLICY",
    "base": "refs/heads/main",
    "merge_base": "<oid>",
    "fingerprint": "<oid>",
    "changed_paths": ["crates/core/src/review.rs"],
    "matched_paths": ["crates/core/src/review.rs"],
    "required_by": "required_on",
    "status": "approved",
    "receipt": {
      "work_item": "CORE-REVIEW-POLICY",
      "impl_model": "claude-opus",
      "impl_thinking": "high",
      "reviewer_model": "codex/gpt-6.2-sol",
      "reviewer_thinking": "medium",
      "impl_family": "anthropic",
      "reviewer_family": "openai",
      "verdict": "accept",
      "rounds": 1,
      "summary": "",
      "base": "refs/heads/main",
      "fingerprint": "<oid>",
      "recorded_at_unix": 1760000000,
      "issues": [],
      "history": [
        {
          "impl_model": "claude-opus",
          "impl_thinking": "high",
          "reviewer_model": "codex/gpt-6.2-sol",
          "reviewer_thinking": "medium",
          "verdict": "fix_before_merge",
          "issues": ["tests"],
          "rounds": 1,
          "summary": "missing regression test",
          "fingerprint": "<prior-oid>",
          "recorded_at_unix": 1759999900
        }
      ]
    }
  }
}
```

### Atomic finish

`kalibr finish <ID> -m "<type>(<scope>): <subject>" [-m "<body paragraph>"]... [--impl-model <model> [--impl-thinking <level>]] [--waive-review "<reason>"] [--dry-run] [--json]` closes a work item by **orchestrating standard Git commands**, modelled in `kalibr-core` as `FinishStep` (`pre_flight → gate → review_check → commit → integrate`). It always ends in a `FinishReport`: once the state machine has started, a failure is a computed result, never a bare error.

**One delivery commit.** finish accepts an **uncommitted working tree** and produces **one** commit holding the implementation, the work-item removal and the trailer. The implementer's only rule is "implement, do not commit"; a host (human, orchestrator, UI button) runs `finish`. The **candidate tree** is the review snapshot of the working tree (the real index copied to a private index, `git add -A`, `git write-tree`; see *Review policy*): the gate, the review and the commit must all agree on it, and the delivery commit must be exactly *candidate tree minus the work-item file*. A clean tree is still accepted everywhere (item removal only).

Design rules, in order of importance:

1. **Refuse early, never emulate.** Everything finish cannot reason about is refused in `pre_flight` (or fails fast at the Git command that hits it) with a typed reason and a hint. There is no custom plumbing transaction and no rollback engine, and Git itself is the source of truth and the only writer (the opt-in catch-up adds a read-only comparison of the few paths a moved base changed, never a repair).
2. **Every step before `commit` leaves refs, index and working tree alone.** The only exceptions are the catch-up (opt-in, `[finish] behind_base = "catch_up"`: after a proof that the base and the lot touch disjoint paths, one `git merge --ff-only --no-overwrite-ignore` with the user's merge settings switched off, whose outcome is verified: it moves the branch and writes only what the base changed) and the gate. The gate runs arbitrary code and is **checked**: afterwards `HEAD` must be on the same branch and commit, no Git operation marker may have appeared, and the candidate tree oid must be identical (the snapshot is seeded from the real index, so a change that is only staged shows up in it). The base ref is compared with its pinned oid when it is moved (and, with `behind_base = "catch_up"`, also checked just before the commit, where a base that moved or was deleted during the gate is `ref_moved` at `commit`); changes to it elsewhere in the run are not otherwise detected.
3. **One reviewed commit, proved by a trailer.** The commit is made with porcelain `git add -A` + `git rm` + `git commit` **with all hooks disabled** (an empty `core.hooksPath`): a hook could rewrite what the gate and the review saw, and on the base branch the commit is the integration. Identity and signing settings still apply. finish then verifies the new commit anyway before reporting success: its only parent is the old `HEAD`, its tree oid equals the expected tree (candidate minus the item, computed inside the snapshot, whose objects live in a private object directory so only oids can be compared), and it carries exactly `<trailer>: <ID>`.
4. **Integration is one standard command and is never rolled back.** If `integrate` fails the delivery commit simply stays on the feature branch; finish rewrites nothing and the `recovery_hint` gives the exact commands to finish by hand or to undo the commit (`git reset -q --mixed <old HEAD> && git --literal-pathspecs checkout -- <item>`: the branch moves back and the implementation stays in the working tree; `git reset --keep` is never suggested because it would drop it).
5. finish never rewrites commits: it never rebases, never merges a diverged history (only `merge --ff-only`: the integration, and the opt-in catch-up of a branch with no commit of its own), never creates a stash and never forces.

The gate and any configured hook or filter are trusted repository code; finish is not a sandbox. It does not lock the repository, except that with `[finish] behind_base = "catch_up"` the real `finish` runs of one repository are serialized by an advisory lock on `<git common dir>/kalibr/finish.lock`: other Git writers and standalone `kalibr gate` runs are not.

- **`pre_flight`** (read-only), in this order:
  - the header of `-m` is a Conventional Commit (lowercase type; a body must follow a blank line; repeated `-m` are joined by blank lines like `git commit`; `invalid_message`);
  - no line of the message starts with `<trailer>:`, `Impl-Model:`, `Reviewer-Model:`, `Review-Rounds:`, `Review-Issues:`, `Impl-Thinking:`, `Reviewer-Thinking:`, or `Review-Waived:` (case-insensitive, optional space before the colon, leading whitespace included): these trailers are added by kalibr and cannot be supplied (`trailer_in_message`);
  - `--impl-model <model>` / `--impl-thinking <level>` (MCP `finish_item` `impl_model` / `impl_thinking`), when given, follow the `review record` rules for the implementer, through the shared `kalibr_core::review::check_impl_attribution`: a non-empty model identifier without control characters whose tokens do not name conflicting declared families, and a thinking level matching `^[a-z0-9][a-z0-9._-]{0,31}$`. A level without a model is refused too (`invalid_attribution`, hint: pass `--impl-model` / fix the level). This runs in `pre_flight`, so a real run and a `--dry-run` refuse before the gate runs and without touching Git. Model names are never inferred from the environment or from transcripts;
  - `--waive-review "<reason>"` (MCP `finish_item` `waive_review`), when given, must be **one non-empty line without control characters** (checked on the text as given; the trailer records it trimmed), else `invalid_waiver`. It is the explicit, recorded exemption of a required review: it applies **only** when the review of the candidate tree is `required` (a `[review].required_on` match and **no receipt** for this work item and base). A receipt for the base, whatever its verdict or freshness, means the review is engaged and resolved, never waived; when no review is required there is nothing to waive. Both are `waiver_not_applicable`. `pre_flight` evaluates the review of the candidate tree for this, so a real run and a `--dry-run` refuse before the gate runs and without touching Git. The reason is part of the exact message built here (`<trailer>: <ID>`, then the requested `Impl-Model` / `Impl-Thinking`, then `Review-Waived: <reason>`), so `[commit].message_check` sees it;
  - `[gate]` is configured (`gate_not_configured`); `HEAD` is on a local branch with a commit (`head_unavailable`); `base_branch` is an existing **local branch**, checked with `git show-ref --verify refs/heads/<base>` so a tag, a remote ref or a revision expression cannot stand in for it (`base_not_local_branch`); in `pr` mode the branch is not the base (`on_base_branch`). The base and branch object ids are pinned here;
  - **no operation in progress**: none of `MERGE_HEAD`, `rebase-merge`, `rebase-apply`, `CHERRY_PICK_HEAD`, `REVERT_HEAD` exists (located with `git rev-parse --git-path`, so linked worktrees are right; `operation_in_progress`);
  - **no unmerged index entries** (`unmerged_index`) and **no hidden index state**: no `assume-unchanged` or `skip-worktree` entry, which also covers sparse checkout (`git ls-files -v`; `hidden_index_state`). fsmonitor-valid bits are not refused: the snapshot clears them;
  - **no submodule out of sync**: `git diff-files --raw -z --ignore-submodules=none` must report no gitlink (a submodule checked out at another commit than the index records, or with local changes). The gate would run on those files while `git add -A` commits the recorded revision, and finish does not support it (`hidden_index_state`, "commit or sync it first"). The same check runs after the gate (`gate_side_effects`);
  - `<ID>` is an open work item (`work_item_unavailable`);
  - the base is an ancestor of `HEAD` (`git merge-base --is-ancestor`; with `[finish] behind_base = "catch_up"` and a `HEAD` that is itself a strict ancestor of the base, the catch-up below runs instead; otherwise `behind_base`: finish never rebases for you; rebase, re-run the gate and the review, then finish again; the hint also warns that the rebase overwrites an ignored local file, such as `.env`, that the base now tracks, so move it aside first);
  - in `pr` mode the remote (`branch.<name>.remote`, else `origin`) has a push URL (`git remote get-url --push`; `remote_unavailable`);
  - in `merge` mode on a feature branch, when the base is checked out in **another worktree**, that worktree is clean: the same `git status --porcelain --ignore-submodules=none` query as `integrate` (run with `--no-optional-locks`), refused as `integrate_target_dirty` with a hint that names the dirty paths and says nothing was changed. The refusal comes before the gate and before any commit, and a `--dry-run` reports it too. No base worktree, or the current branch being the base: no check;
  - then the **candidate tree** is captured and pinned (with the expected delivery tree and `commit_paths`), and refused when:
    - **a path is staged with content that differs from the working tree** (`partially_staged`; it is the intersection of the paths changed between `HEAD` and the index and between the index and the candidate, so a staged deletion whose file is still there counts). `git add -A` would silently replace the staged version, so finish refuses it instead of choosing for you;
    - **the work-item file is not in `HEAD` (untracked, also when ignored), differs from `HEAD`** (staged or not), **or has a `filter` attribute** (`git check-attr filter`; `work_item_modified`): finish deletes it as committed, and a clean filter could make an edited draft look identical to `HEAD`. Filtered items are not supported. **The item must be a regular committed file** (`git ls-tree HEAD -- <item>` mode `100644` or `100755`; a symlink or any other entry is `work_item_unavailable`, hint: make it a regular committed file): finish reads it as committed (`paths`) and deletes it, and a symlink's blob is only the link path, with no content to read. This holds with or without `paths`. Refusal hints never suggest a command that discards uncommitted content: they say to commit (or move aside) first;
    - **there are uncommitted changes on the base branch** (`dirty_working_tree`, hint `git switch -c <branch>`, which carries the changes along): on the base branch the delivery commit is the integration, so an implementation would reach the base unreviewed by a branch. A **clean** tree on the base branch is accepted, with limited review assurance (the diff against the base is empty, so a review policy matches nothing).
  - then, when the item declares `paths` (§3), **every path of the lot is inside them** (`path_outside_item`). The `paths` are read from the item **as committed** (`HEAD:<item>`, parsed like any item; never the working tree, so an uncommitted edit cannot widen them). The lot is the range the review judges, `merge_base..candidate` (the pinned base to the candidate tree, `WorkTreeSnapshot::changed_paths(base)`): a path committed earlier on the branch counts as much as an uncommitted one. A path of it that matches none of the globs (same matcher as `[review].required_on`) is refused; the item file is always allowed, a deleted path counts, and a rename counts by both names. The message lists **every** offending path and the hint says to extend `paths` in the item (a committed edit) or to remove or revert the change; a `--dry-run` reports it too, and nothing was changed. An item without `paths` is not checked;
  - then, when `--waive-review` is given, **the waiver applies** (`waiver_not_applicable`): the review of the candidate tree must be `required` with no receipt (see above). The reason's own syntax (`invalid_waiver`) is checked earlier, right after the attribution, before any Git access. Both run before the message check and the gate, also under `--dry-run`;
  - then, when `[commit].message_check` is configured, **the message check** runs (also under `--dry-run`, which is read-only apart from what the command itself does), after the candidate tree is pinned and before the gate. The command runs like the gate (same shell, same repository-root working directory, same `GIT_*` environment scrub, bounded output tails in `--json`, inherited stdio in human mode) and receives on **stdin the exact message the delivery commit will carry**: the subject and body, then `<trailer>: <ID>`, then the review trailers. The trailers are known before the gate because the review status that decides them is computed on the candidate tree, which the gate is not allowed to change: `pre_flight` runs the same review evaluation as `review_check` on the pinned snapshot. An unsatisfied review at this point only means the message has no review trailers (`--impl-model` attribution trailers still apply); `review_check` refuses it as before. A non-zero exit (or a command that cannot run) is `message_rejected`; the report keeps the check's exit code and output tails in `message_check`. Nothing was changed by finish. kalibr never rewrites the message and never re-enables Git hooks. The check is trusted repository code like the gate: one that changes the working tree is caught by the gate step's tree check;
- **`gate`**: `run_gate_for_item` with `base = base_branch`, on the working tree, with `KALIBR_WORK_ITEM` and `KALIBR_WORK_ITEM_PATH` set to the item ID and its path relative to the top level (see *Gate execution*). Afterwards, **even when the gate exits non-zero**, finish checks `HEAD` (ref and oid), the operation markers and a **second snapshot**: a moved or switched `HEAD`, a new operation marker, a candidate tree oid that is not identical to the pinned one, or staged content that now differs from the working tree (a gate that stages other content and restores the file), or a submodule that is now out of sync is `gate_side_effects` (the message names the changed paths); a non-zero gate that also changed the repository is `gate_failed` with those changes in the message. finish itself changed nothing, so there is nothing to undo; the report keeps the gate output.
- **`review_check`** (with `--waive-review`, it still re-evaluates the review after the gate: a waiver passes only while the review is still `required` with no receipt, and then the step reports the waiver and `FinishReport::review_waived` is the reason; any other state, such as a receipt that appeared while the gate ran, is `review_changed`, so no delivery ever carries both a waiver and review trailers): `check_review_policy_in` against the base branch (`refs/heads/<base>`; its merge base is the pinned base commit, which `pre_flight` proved an ancestor of the pinned `HEAD` and the gate check proved unmoved), run **after** the gate, on the snapshot taken after the gate (so a real run captures two snapshots, a dry run one). The review must have judged the pinned candidate tree oid (`ReviewReport::tree`, not serialized): otherwise `review_unavailable`. When a message check accepted a message in `pre_flight`, the message rebuilt from this review (trailers included) must be that same message: if the review state changes while the gate runs (a receipt recorded, replaced or removed) and the rebuilt message differs from the checked one, finish refuses it as `review_changed` (no commit exists; finish again); a change that leaves the trailers identical is not refused. Only `approved` and `not_required` pass (`review_not_satisfied`, with the status in `review_status`; a review-layer error is `review_unavailable`). The receipt fingerprint covers the uncommitted tree, so a review recorded for a tree that was edited since is `stale`. Receipt identity uses the canonical base, so `kalibr review record` with its defaults is `approved` for finish.
- **`commit`**: `git add -A`, `git rm -q -- <work_items_dir>/<ID>.md`, a check that the staged tree (`git write-tree`, hooks disabled) is exactly the expected tree (`commit_failed` *before* any commit exists otherwise: the index is reset like below), then `git commit -q --cleanup=verbatim -m "<message>\n\n<trailer>: <ID>"` (a waived finish appends `Review-Waived: <reason>` to that trailer paragraph, after any `Impl-Model` / `Impl-Thinking` attribution, and the post-commit check requires exactly that one `Review-Waived` value and none otherwise) (verbatim: whatever `commit.cleanup` or the comment character say, the commit carries exactly the message the check saw, `#` lines, trailing spaces and blank lines included). When `review_check` found the review `approved` (a current receipt with verdict `accept` that satisfies the policy; a receipt for the base always engages the review, `required_on` match or not), `Impl-Model: <impl_model>`, `Reviewer-Model: <reviewer_model>` and `Review-Rounds: <rounds>` are appended directly after `<trailer>: <ID>` in the same trailer paragraph; when that receipt's `history` contains at least one issue category, `Review-Issues: <sorted, deduplicated, comma-separated categories>` is appended right after `Review-Rounds` (omitted when there is no history or no issues); `Impl-Thinking: <level>` and/or `Reviewer-Thinking: <level>` are appended after the review trailers only for the thinking levels present on the receipt. Otherwise no review trailer is written (there is no `Review-Verdict` trailer because `finish` only ever delivers accepted reviews). **No hook runs during the Commit step**: all of them run with `core.hooksPath` pointing at an empty private directory, so `pre-commit`, `commit-msg`, `post-index-change` and `post-commit` are all off. The gate is the authority and the commit only adds the reviewed tree minus the item, while a hook that rewrites files, the index, the message or the commit (`git commit --amend`) would put content nobody reviewed on the branch, and on the base branch directly on the base. Identity and signing settings still apply. If any of these commands fails (identity, signing, a staged tree that is not the reviewed one, ...), finish runs `git reset -q` and `git checkout -- <item>` (`commit_failed`): **the index is reset to `HEAD`** (a path that was staged is now untracked or modified, as before the staging) and the item file is restored, while **every content change stays in the working tree**. On success finish verifies the new commit in one place, `git log -1 --format=%H%n%P%n%T%n%(trailers:key=<trailer>,valueonly,unfold)%x00%(trailers:key=Review-Waived,valueonly,unfold)`: the parent must be exactly the old `HEAD`, the tree oid exactly the expected tree, the trailer exactly `<ID>` and `Review-Waived` exactly the requested waiver reason (none without `--waive-review`); otherwise `commit_failed` and the commit stays on the branch (`data.commit` names it): on a feature branch nothing is integrated, on the base branch the commit already is the base tip; either way the hint gives `git reset -q --mixed <old HEAD> && git --literal-pathspecs checkout -- <item>`. This verification is defense in depth: with the hooks skipped it can only fail through unusual configuration (a template or `commit.cleanup`, a trailer config, a clean filter whose output depends on the environment). **Attribution without a receipt:** when no current accepted receipt exists and `--impl-model` was given, `Impl-Model: <model>` (then `Impl-Thinking: <level>` when `--impl-thinking` was given) is appended directly after `<trailer>: <ID>` in the same paragraph; no `Reviewer-Model` or `Review-Rounds` is ever written without a receipt. A current accepted receipt always takes precedence: its trailers are written as above and `--impl-model` / `--impl-thinking` are ignored. `kalibr stats` and `kalibr retro` then attribute the delivery to that model with `reviewed = 0` and no review rounds.
- **`integrate`**:
  - `merge`, current branch is the base: the delivery commit is already on the base (`method: "current_branch"`).
  - `merge`, the base is checked out in **another worktree** (matched on `branch refs/heads/<base>` of `git worktree list --porcelain -z`): that worktree must be clean (`git status --porcelain --ignore-submodules=none` empty; otherwise `integrate_target_dirty` **before it is touched**; `pre_flight` already checked the same thing, this second check catches a base worktree that became dirty while the gate ran) and its `HEAD` must still be the pinned base oid (`ref_moved` otherwise, so even a compatible fast-forward during the gate is caught). These two checks and the `merge --ff-only` that follows are separate Git invocations: a change to that worktree's `HEAD` or files between them is a **residual race** that finish does not lock out (`--ff-only` and `--no-overwrite-ignore` still make Git refuse an incompatible update). Then `git -C <worktree> merge -q --ff-only --no-overwrite-ignore <commit>`: Git refuses to overwrite an **ignored** file there (a local `.env` the feature branch also tracks), which is reported as `git_error` with Git's message and the base worktree untouched (`method: "worktree_sync"`).
  - `merge`, the base is checked out nowhere: `git update-ref refs/heads/<base> <commit> <pinned base oid>` (`method: "update_ref"`). The base is compared with its pinned object id before it is moved (the `update-ref` old value, the worktree's `HEAD`), so a base that moved after `pre_flight` is reported as `ref_moved` (it is somebody else's now and is never overwritten); any other refusal is `git_error` with Git's stderr. When the current branch *is* the base there is no separate integration step, hence no such guard.
  - `pr`: `git push <remote> <commit>:refs/heads/<branch>`. The local base is never touched and kalibr calls no forge API; `-u` is not used. A failed push is `push_rejected` with Git's stderr; the hint says to fetch the remote, reconcile, and push the reconciled branch tip (`git push <remote> refs/heads/<branch>`, not the original delivery commit, which a rebase replaces), and never suggests a force.

**Dry run** executes `pre_flight` and `review_check` (plus the ancestry test inside `pre_flight`), reports `gate`, `commit` and `integrate` as `planned` (and `review_check` too when a catch-up is planned: the old snapshot against the advanced base is not the lot a real run reviews), and writes no ref, reflog entry or working-tree file. It reports the exact paths the delivery commit will change in `commit_paths`. The real index file is not even stat-refreshed (finish runs no `git status` against it; the snapshot works on a private copy in a temp directory, and `git status` for the base worktree uses `--no-optional-locks`); a regression test pins the index bytes. Configured clean filters may run while files are staged into the copy (accepted, as in the review section). Only the base worktree's cleanliness is inspected in a dry run (the `pre_flight` check above, a read-only `git status`); its `HEAD` is not.

**State after a failure.**

| Failure | State left behind |
| --- | --- |
| `pre_flight` (also `message_rejected`) | nothing was changed |
| `gate` (failed, error or `gate_side_effects`) | nothing of finish's; the gate's own effects are named |
| `review_check` (also `review_changed`) | nothing was changed |
| `commit`, `git add -A`, `git rm` or `git commit` failed | `HEAD` and every ref unchanged; the index is reset to `HEAD`, the item file is restored and **every content change stays in the working tree** (a failure to restore is named in the message) |
| `commit`, wrong parent, tree or trailer in the new commit | the commit is on the feature branch (`data.commit`); nothing integrated; the hint undoes it without touching the working tree |
| `integrate`, any failure | the delivery commit is on the feature branch (`data.commit`); the base ref and the base worktree are untouched, `integration` is `null` |

Hints name the delivery commit and give copy-pasteable commands (arguments shell-quoted): the manual integration (`git -C <worktree> merge -q --ff-only --no-overwrite-ignore <commit>`, `git update-ref refs/heads/<base> <commit> <oid>`, `git push <remote> <commit>:refs/heads/<branch>`, or `git push <remote> refs/heads/<branch>` once the branch is reconciled) and the undo, `git reset -q --mixed <old HEAD> && git --literal-pathspecs checkout -- <item>` (item path shell-quoted), which moves the branch back, resets the index and restores the item file while **the implementation stays in the working tree** (use it only if nothing was committed on the branch since). `git reset --keep` is never suggested: it would drop the uncommitted implementation that the delivery commit now holds.

**Exit code and envelope.** Exit `0` when `data.success` is `true`, `1` when a step failed. A step failure is still `ok: true` with `data.success = false`. `ok: false` (exit `1`, §4) is reserved for errors before the state machine can run: configuration, not a repository, not a worktree top-level. Usage errors keep exit `2`. In human mode the step table goes to stdout and `error:` / `hint:` lines to stderr.

```json
{
  "schema_version": 2,
  "ok": true,
  "data": {
    "work_item": "CORE-EXAMPLE",
    "mode": "merge",
    "dry_run": false,
    "success": false,
    "steps": [
      { "step": "pre_flight", "status": "done", "detail": "branch `feature` at <oid> contains `main`, tree clean" },
      { "step": "gate", "status": "failed", "detail": "gate failed (exit 1) after 12 ms" },
      { "step": "review_check", "status": "not_run", "detail": null },
      { "step": "commit", "status": "not_run", "detail": null },
      { "step": "integrate", "status": "not_run", "detail": null }
    ],
    "failed_step": "gate",
    "reason": "gate_failed",
    "review_status": null,
    "message": "gate failed (exit 1) after 12 ms",
    "recovery_hint": "fix what the gate reported, then finish again; nothing was committed",
    "gate": { "command": "cargo test --workspace", "base": "refs/heads/main", "passed": false, "exit_code": 1, "duration_ms": 12, "stdout_tail": "", "stderr_tail": "...", "stdout_truncated": false, "stderr_truncated": false },
    "message_check": null,
    "commit": null,
    "integration": null,
    "commit_paths": ["crates/core/src/x.rs", "docs/work-items/CORE-EXAMPLE.md"]
  }
}
```

- `steps` always holds the five steps in pipeline order. `status` is `done`, `planned` (dry run), `failed` or `not_run`; `detail` is a string or `null`.
- `failed_step` is a `FinishStep` name or `null`.
- `reason` is `null` on success, else one of `invalid_message`, `trailer_in_message`, `invalid_attribution`, `invalid_waiver`, `waiver_not_applicable`, `gate_not_configured`, `work_item_unavailable`, `head_unavailable`, `base_not_local_branch`, `on_base_branch`, `operation_in_progress`, `unmerged_index`, `hidden_index_state`, `work_item_modified`, `partially_staged`, `dirty_working_tree` (now: uncommitted changes on the base branch), `path_outside_item`, `behind_base`, `remote_unavailable`, `message_rejected`, `gate_failed`, `gate_error`, `gate_side_effects`, `review_not_satisfied`, `review_unavailable`, `review_changed`, `commit_failed`, `ref_moved`, `integrate_target_dirty`, `push_rejected`, `git_error`, plus, only under `catch_up`, `catch_up_conflict`, `catch_up_refused`, `catch_up_failed`. New reasons may be added; consumers must treat unknown values as a generic failure.
- `review_status` is the `ReviewStatus` seen by the review check (`null` if it did not run); `gate` is a `GateReport` once the gate ran; `commit` is the delivery commit oid once it exists (on success, and also after a `commit` whose trailer check failed or a failed `integrate`: the commit then stays on the feature branch) and `null` before the commit and in a dry run.
- `review_waived` (additive, always present) is the reason a required review was waived for (`--waive-review`), `null` when no waiver was requested or the review check did not pass; with it, `review_status` stays `required` and the delivery commit carries `Review-Waived: <reason>`. The reasons `invalid_waiver` (reason empty, on several lines or with control characters) and `waiver_not_applicable` (a receipt exists for the base, or no review is required) are `pre_flight` refusals.
- `message_check` (additive, always present) is the report of the `[commit].message_check` run, `null` when none is configured or `pre_flight` failed before it: `{ "command", "passed", "exit_code", "duration_ms", "stdout_tail", "stderr_tail", "stdout_truncated", "stderr_truncated" }`, the keys of `gate` without `base` (pinned in `crates/cli/tests/contracts.rs`). The reasons `message_rejected` (the check refused, or could not run; `pre_flight`) and `review_changed` (the review changed during the gate, so the checked message is stale; `review_check`) accompany it.
- `commit_paths` (additive, always present) is the sorted, `/`-separated list of paths the delivery commit changes relative to the old `HEAD`, the work-item file included; it is filled by `pre_flight` (dry runs and real runs alike) and is `[]` when `pre_flight` failed before computing it. `integration` is `null` unless `integrate` succeeded. Merge mode: `{ "base", "branch", "commit", "method": "current_branch" | "worktree_sync" | "update_ref", "previous_base": <oid> | null }`. PR mode: `{ "remote", "branch", "base", "commit" }`.

**Contract change (`CORE-REVIEW-WAIVER`).** Additive: `FinishReport` gains `review_waived` (string or `null`), `stats` `by_model` / `by_model_thinking` rows and `retro` `matrix` rows gain `waived` (count), and the reasons `invalid_waiver` and `waiver_not_applicable` are added (pinned in `crates/core/src/finish/tests.rs` and `crates/cli/tests/contracts.rs`). The CLI gains `--waive-review` and MCP `finish_item` gains the optional `waive_review` (explicit `null` is rejected like every optional argument). A delivery commit with `Review-Waived` counts as **waived** in `stats` / `retro`: never as reviewed, never as unreviewed (`deliveries - reviewed - waived`).

**Contract change (`CORE-FINISH-IMPL-ATTRIBUTION`).** `FinishReport` keys are unchanged; the reason `invalid_attribution` is added (a `pre_flight` refusal, pinned in `crates/core/src/finish/tests.rs` and `crates/cli/tests/contracts.rs`). The CLI gains `--impl-model` / `--impl-thinking` and MCP `finish_item` gains the optional `impl_model` / `impl_thinking` (explicit `null` is rejected like every optional argument).

**Contract change (`CORE-FINISH-SIMPLIFY`).** The `FinishReport` keys, the step order and the `integration` shapes are unchanged (`crates/cli/tests/contracts.rs` pins them). The plumbing transaction this replaces could report states that no longer exist, so these values are **no longer emitted**: the step status `rolled_back`, and the reasons `unsupported_repository`, `merge_commits_in_branch`, `ref_update_failed`, `integrate_target_busy`, `integrate_target_collision`, `sync_failed`, `push_outcome_unknown` and `rollback_failed`. `commit` can now be non-`null` on a failure (see above). The value sets themselves are pinned by the unit tests in `crates/core/src/finish/tests.rs`. Consumers that handled the removed values never see them; they should keep treating unknown values as a generic failure.

**Contract change (`CORE-FINISH-SINGLE-COMMIT`).** `FinishReport` gains the additive key `commit_paths` (pinned in `crates/cli/tests/contracts.rs`) and the reasons `unmerged_index`, `hidden_index_state`, `work_item_modified` and `partially_staged`. `dirty_working_tree` is now emitted only for uncommitted changes on the base branch: a dirty tree elsewhere is delivered. The delivery commit holds the implementation too, so its diff is no longer "exactly the item's deletion" but the candidate tree minus the item (`commit_paths`). Recovery hints use `git reset -q --mixed <old HEAD> && git --literal-pathspecs checkout -- <item>` instead of `git reset --keep <old HEAD>`.

**What changed relative to `docs/work-items/CORE-ATOMIC-FINISH.md`, and why.** These decisions supersede the work item where they differ:

- Additive fields (always present, `null` unless `behind_base = "catch_up"`): `queue_wait_ms` (milliseconds a real run waited for the finish lock), `queue_busy` (dry run: another finish held the lock; a dry run never waits) and `catch_up` (`{from, to, applied}`: the old `HEAD`, the pinned base it moves to, and whether the fast-forward was really done: `false` in a dry run and in a refusal before it, `true` in a refusal after it, such as a delta drift, a review, the gate or the message check).
- **Catch-up (`behind_base = "catch_up"`).** Serialized by an OS advisory lock (`std::fs::File::lock`) on `<git common dir>/kalibr/finish.lock`, taken before `pre_flight` and held until the run ends (the file is never removed, and the OS drops the lock when its holder dies, so a killed finish blocks nobody). It applies only when `HEAD` is a strict ancestor of the base (a branch with commits of its own is `behind_base`) and **only over disjoint paths**; there is no three-way merge and no stash. Inside `pre_flight`, after the checks that precede the ancestry check (the existing index and work-item protections, so `partially_staged` still wins over `behind_base`): (1) a base that changed `.delivery.toml` or the open item's file is `catch_up_refused` (the lot is updated by hand); (2) for every path of `git diff-tree -r -z --no-renames --ignore-submodules=none <old HEAD> <pinned base>` (a path that is not valid UTF-8 is `catch_up_refused`; a changed gitlink is a conflict whatever `.gitmodules` says), the index entry equals `HEAD`'s (`git diff-index --cached`) and the working tree holds exactly `HEAD`'s object (same type and mode; raw bytes hashed with `git hash-object --no-filters`) or nothing where `HEAD` has none; the paths that fail (an edit, a staged change, a deletion or type change, an untracked or ignored file where the base adds one, a clean filter that hides a difference) are `catch_up_conflict`; (3) the lot's effective delta (for each changed path, the new mode and object id against `HEAD`, read from the snapshot) is recorded, then `git -c core.hooksPath=<empty> -c branch.<lot>.mergeoptions= merge -q --ff-only --no-overwrite-ignore --no-autostash --no-squash <pinned base oid>` runs, so neither `merge.autoStash` nor a configured squash changes what it does (`--no-autostash` needs Git 2.27 or newer). Its outcome is judged from observed state: `HEAD` at the pinned base after a success is applied; Git failing with `HEAD` and the raw index bytes unchanged is `catch_up_conflict` in Git's words only if the working-tree proof of (2) still holds when run again (a checkout writes files before a required filter fails); otherwise, and for anything else (an exit 0 without the base, a ref lock that lets Git write the index and the files but not move `HEAD`), it is `catch_up_failed` naming `HEAD`, the index state or the changed paths, with Git's diagnostic. There is no rollback. (4) The candidate is pinned again (nothing to reload: the config and the item are unchanged by construction) and its delta must equal the recorded one: a base that adds an ignore rule or an attribute for the lot's files would otherwise change what is delivered, so any drift is `catch_up_failed` naming the paths, before the review and the gate. The identity check is fail-closed: the executable bit is Git's owner bit, a symlink target is hashed in raw bytes (a target that cannot be represented is a difference), an added path is accepted only when absence is proven (every ancestor a real directory or absent, the path reported missing; a file or symlink in the way is a conflict, any I/O error other than not-found is `catch_up_refused`). The existing review policy is evaluated on the pinned lot before the gate: a status that would be refused after the gate (`review_not_satisfied`) is refused now. State after each refusal: before the fast-forward, nothing changed; after it, the branch stays fast-forwarded to the base with the lot uncommitted in the working tree, and the `recovery_hint` says exactly that (built from the state, only while no delivery commit exists; after the commit the integration hints apply). A base that moves during the gate, or is deleted, is `ref_moved` at `commit` (nothing committed, the other writer's commit preserved). A dry run reports `queue_busy` and runs the same read-only path checks, so it predicts the refusals before the fast-forward (conflict, refused paths), not a checkout failure or a delta drift after it (the same obstruction cases give the same reason), reports `review_check` as `planned` for the caught-up lot, and ends `pre_flight` with a one-line detail (no projection: the item-path, review and message checks run in a real run).
- There is **no `Rebase` step**. A branch that is behind its base is refused (`behind_base`), unless `[finish] behind_base = "catch_up"` and it has no commit of its own; rebase it yourself, re-run the gate and the review, then finish. finish never rewrites history, so a receipt can never be invalidated by finish itself.
- The gate runs **before** the review check (the work item had it after), so the review verdict is read right before the commit. A missing review is therefore found only after a possibly long gate.
- The tree need not be clean: an uncommitted implementation is delivered in the same commit as the item removal (`CORE-FINISH-SINGLE-COMMIT`). Only states `git add -A` cannot reproduce faithfully are refused (see `pre_flight`).
- The base is moved by `merge --ff-only` or a guarded `update-ref`, never by a merge commit.
- `-u` is not passed on push.

**Window before the commit.** The post-gate snapshot, the review check and `git add -A` are separate Git invocations, and finish does not lock the working tree. An edit made in that window (after the gate was verified) is staged by `git add -A`, but it is **never committed**: before `git commit`, finish compares the staged tree (`git write-tree`) with the expected tree (candidate minus the item). A mismatch is `commit_failed` with no commit: the index is reset to `HEAD`, the item restored, every content change (the late edit included) stays in the working tree. `git commit` takes the index as it is, so nothing can slip in between that check and the commit except a concurrent writer to the index itself (not locked out). The post-commit verification (parent, tree, trailer) stays as defence in depth for settings that only act on the commit (a `core.commentChar` that strips the trailer line): that commit is kept and the hint undoes it (on the base branch it is already the base tip, which the undo moves back).

**Why the snapshot's own index is not committed.** `git commit` from the snapshot's index (`GIT_INDEX_FILE`) would close the window completely, but the snapshot's objects live in a private object directory (so that a dry run and `review status` write nothing to `.git/objects`): Git refuses the commit (`invalid object ... Error building trees`) against the real object database, and moving the objects over would be exactly the custom plumbing finish avoids. The staged-tree check above gets the same guarantee with one standard command.

**Known limitations.** The gate is verified, not sandboxed. Between `pre_flight` and the integration a concurrent writer is detected only for the base ref (`ref_moved`, at `integrate`; with `catch_up` also at `commit`, for a base that moved or was deleted during the gate); concurrent edits to the working tree are not locked out; the `catch_up` finish lock serializes finishes only, not other writers. With `catch_up`, a base that only converts a tracked file `other` into a directory `other/k` is refused (`catch_up_conflict`: an ancestor of the added path is not a directory in the lot); the lot is brought up to date by hand. Git's own commands do the work, so exotic repository states (replacement refs, grafts, sparse checkout, assume-unchanged entries, submodule changes, aliased worktree paths on case- or normalization-folding filesystems) get Git's behaviour and error messages rather than a finish-specific refusal; a failure leaves the commit on the feature branch for you to finish or undo by hand. `assume-unchanged` / `skip-worktree` entries (sparse checkout included) and unmerged paths are refused up front rather than emulated. The window between the base worktree's `HEAD` check and `merge --ff-only` is a residual race (see `integrate`). A clean tree on the base branch gets limited review assurance, since the diff against the base is empty. `pre-commit` and `commit-msg` hooks are not run for the delivery commit.

## 3. Work item format (`<work_items_dir>/<ID>.md`)

```markdown
+++
id = "CORE-WORK-ITEMS-PARSER"
title = "Parse work items, dependency graph and delivered Git trailers"
priority = "p0" # p0 | p1 | p2 | p3 (ordering only)
on_hold = "owner decision pending" # optional: why the item cannot start; one non-empty line
rank = 10
lane = "core"
depends_on = []
source = ["docs/architecture.md"]
paths = ["crates/core/**", "docs/architecture.md"] # optional
+++

Free-form Markdown description, acceptance criteria, and objective metrics.
```

Rules:
- Frontmatter starts with a `+++` line (after an optional UTF-8 BOM; CRLF line endings are normalized to LF) and closes at the first subsequent `+++` line (checked across up to 64 candidate `+++` lines) whose preceding text parses as valid TOML (falling back to the first `+++` line when no candidate is valid TOML), so bare `+++` lines inside TOML multiline strings (`"""` / `'''`) are skipped while `+++` lines in the Markdown body remain in the body.
- Filename stem must match `id` (`<ID>.md`).
- `paths` (optional list of globs, same syntax as `[review].required_on`: `*` and `?` stay inside a segment, a `**` segment spans directories) declares what the item may change. When present, `kalibr finish` refuses with `path_outside_item` (in `pre_flight`, so before the gate and under `--dry-run`) any path of the lot, the whole `merge_base..candidate` range the review judges (committed on the branch or not), that matches none of them; the item file itself is always allowed. `finish` reads `paths` from the item as committed in `HEAD`. Absent key: no check (`paths = []` allows only the item file). Extending `paths` is a committed edit of the item, like any other. There is no repository-wide default and nothing is enforced before delivery. `kalibr check` reports a malformed glob as `item_paths_invalid`.
- An item is `delivered` if any commit reachable from `HEAD` carries `<trailer>: <ID>` (file removed on delivery).
- An open item is `ready` when every ID in `depends_on` is delivered (not open and present in Git trailers, or absent from open items once delivered); otherwise `blocked`. `state` depends on dependencies only, never on `priority`.
- `on_hold` (optional string) is the reason an item cannot start until something outside the backlog happens. It must be one non-empty line without control characters, the rule of the `--waive-review` reason (`line_reason_problem`); a blank, multi-line or control-character value, including `on_hold = ""`, is refused when the item is parsed. `Priority` is `p0`, `p1`, `p2`, `p3` and only orders work. The removed values `priority = "waiting"` and `priority = "later"` are refused on an open item with `WorkItemError::RemovedPriority` (the hint for `later`: "`later` was removed in 0.3.0: use `p3`, and `on_hold = \"<reason>\"` if the item must not be offered"), and `kalibr check` reports each such item as an `item_priority_waiting` / `item_priority_later` error (the board cannot load while one exists) whose fix hint says what to write instead. The historical fiche of a *delivered* item (`kalibr show <ID>`, read from `<commit>^`) is still accepted with either value: it is shown as `p3` and, when it has no `on_hold` of its own, `on_hold = "historical priority <value>"`.
- `kalibr ready` and MCP `list_ready_items` offer every unheld open item whose dependencies are delivered (`WorkItemMeta::is_offerable`: no `on_hold`), ordered by priority, then `rank`, then ID: priority never excludes an item. Held items are excluded even when `state = "ready"` (`Board::ready`). They stay open (dependents remain blocked, cycles through them are reported) and remain reachable by ID through `show` / `finish`. A held item with unmet dependencies is `blocked`.

### JSON payloads: new / ready / board / show

All four use the `Envelope<T>` wire contract of §4 (`schema_version = 2`); `data` is:

- `kalibr new <ID> --title <t> [--priority p0|p1|p2|p3] [--on-hold <reason>] [--rank N] [--lane <l>] [--depends-on <ID>...] --json` → one `WorkItem` (same shape as `show`); scaffolds `<work_items_dir>/<ID>.md` using TOML-serialized frontmatter and refuses an existing file, an invalid ID, a title containing a line break, or a blank, multi-line or control-character `--on-hold` reason.

- `kalibr ready --json` → `{ "items": [WorkItem, ...] }`: open items with `state = "ready"` (never held items), ordered by `(priority, rank, id)`; `{ "items": [] }` when none (human: `no ready work items`).
- `kalibr board --json` → `{ "items": [WorkItem, ...], "delivered": [ID, ...], "cycles": [[ID, ...], ...] }`:
  - `items`: every open item (file present, held items included, each with its dependency-resolved `state`; `meta.on_hold` is the hold reason or `null` on every `WorkItem`, and no state value marks a hold), ordered by `(priority, rank, id)`. The human `kalibr board` prints `READY`, `ON HOLD` (held items with met dependencies, each with its reason), `BLOCKED`, `DELIVERED` and `CYCLES`;
  - `delivered`: sorted IDs carried by `<trailer>: <ID>` trailers on commits reachable from `HEAD` (empty on an unborn `HEAD`);
  - `cycles`: dependency cycles among open items; each cycle and the list are sorted, a self-dependency is a cycle of one. Items in a cycle are `blocked`; cycles are reported, never a hard error.
- `kalibr show <ID> --json` (and MCP `show_item`) → one `WorkItem` (`Board::show`):
  - an ID with an open file is shown normally, even if it also appears in `delivered` (a reopened item): `delivered_commit = null`;
  - otherwise, an ID delivered via trailer returns its historical fiche read from `<oid>^:<work_items_dir>/<ID>.md`, where `<oid>` is the most recent commit carrying the trailer: `state = "delivered"`, `unmet_dependencies = []`, `path = <work_items_dir>/<ID>.md`, `delivered_commit = <oid>`. When the fiche cannot be recovered (root delivering commit, no fiche in `<oid>^`) the envelope is an error (`ok = false`) naming `<oid>` (`WorkItemError::Delivered`); a non-UTF-8 or unparsable historical fiche, or one carrying another `id`, is `WorkItemError::Invalid` with `<oid>^:<path>` as its path. Only the first parent of the delivering commit is read; Git is never mutated;
  - any other ID is an error envelope (`ok = false`, not found).
  `Board::get` stays strict (open items only, `WorkItemError::Delivered` otherwise), so `review` and `finish` still reject delivered items.

`WorkItem`:

```json
{
  "meta": { "id": "X", "title": "…", "priority": "p0", "rank": 10, "lane": "core", "depends_on": [], "source": [], "paths": null },
  "body": "Markdown body without the frontmatter",
  "path": "docs/work-items/X.md",
  "state": "ready",
  "unmet_dependencies": [],
  "delivered_commit": null
}
```

- `path` is relative to the repository root and always uses `/` separators, on every platform; `state` is `"ready"` or `"blocked"` for open files; `"delivered"` is produced only by `show` for a delivered item. `delivered_commit` (additive, nullable) is `null` for every open item (`new` / `ready` / `board` / `show`) and the full delivering commit oid (40 hex digits, or 64 in a SHA-256 repository) when `state = "delivered"`.
- `meta.paths` (additive, nullable) is `null` when the item declares no `paths`, else the array of globs as written.
- A dependency is satisfied only if its ID is delivered via trailer **and** has no open file; a reopened item stays open and keeps its dependents blocked. Unknown dependency IDs are unmet. `unmet_dependencies` is sorted.
- Config constraints (enforced by `.delivery.toml` validation and again by `Board::load` for direct callers, as `InvalidConfig`): `trailer` must match `^[A-Za-z0-9][A-Za-z0-9-]*$` (it is interpolated into a `git log --format` trailer key); `work_items_dir` must be a non-empty relative path made only of normal components (no `..`, `.`, root or prefix, so it cannot escape the repository).
- Git handling: every `git` call runs as `git -C <repo>` via `git/process.rs` (on macOS, when `PATH` resolves `git` to the `/usr/bin/git` `xcrun` shim, the program is `<git --exec-path>/git`, resolved once per process by a bounded probe; plain `git` from `PATH` in every other case) with repository-selection variables (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`, `GIT_CEILING_DIRECTORIES`, `GIT_NAMESPACE`, `GIT_PREFIX`, `GIT_SHALLOW_FILE`) and command-scoped config overrides (`GIT_CONFIG`, `GIT_CONFIG_COUNT`, `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_KEY_*`, `GIT_CONFIG_VALUE_*`) removed. `Board::load` first requires a Git repository (`Error::Git` otherwise). Only a genuinely unborn `HEAD` (symbolic ref to a missing branch) yields an empty delivered set; an unreadable `HEAD` commit (corrupt ref, missing object) is an error.
- Only `<work_items_dir>/*.md` is scanned (non-recursive). Filename stem ≠ `id`, duplicate IDs and malformed frontmatter are errors. A missing directory is an empty backlog (Git drops empty directories once the last item is delivered); a dangling symlink is a read error.

### Repository check (`kalibr check`)

`kalibr check [--since <ref>] [--json]` runs deterministic, read-only health and contract checks against a Git worktree top-level (`ensure_worktree_root`; a non-repository or subdirectory returns a top-level `Error::Git` / `ok: false` envelope). Every contract, backlog, and Git hygiene issue is reported as a structured finding so independent checks still execute.

When `--since <ref>` is given, `check` also audits the first-parent commit history in `<ref>..HEAD` on the current branch (without `--since`, commit history is not scanned for delivery audit findings). `--since` is validated with the ref rules of the gate/review base (`non-empty`, no leading `-` or `~`, characters in `[A-Za-z0-9._/@~-]`) and additionally rejects `..` (a range is not a ref) and must resolve to an existing commit (`CheckError::InvalidSince` / `CheckError::UnknownSince`, emitted as a top-level error / `ok: false` envelope).

**Scope and limits of `--since`:** the audit catches accidental bypasses (deleted work-item files without a matching trailer, trailers without an item removal, and unreviewed changes to `[review].required_on` paths without any delivery trailer) on the current branch's first-parent history; it cannot prove that a delivery actually went through `kalibr finish` (commits and trailers can be crafted by hand).

- **`--json` mode**: emits `Envelope<CheckReport>` with `ok: true` even when `data.errors > 0` (`data.ok` is `data.errors == 0`).
- **Human mode**: prints one line per finding (`error|warn <code> <subject>: <message> (hint: <fix_hint>)`) followed by a summary line.
- **Exit code**: `0` when `errors == 0` (warnings allowed); `1` when `errors > 0` or on a top-level Git error.

```json
{
  "schema_version": 2,
  "ok": true,
  "data": {
    "ok": true,
    "errors": 0,
    "warnings": 1,
    "findings": [
      {
        "code": "branch_delivered",
        "severity": "warn",
        "subject": "feat/example",
        "message": "merged branch `feat/example` carries delivered `Work-Item` trailer (EX-1) on its tip commit",
        "fix_hint": "git branch -d feat/example"
      }
    ]
  }
}
```

Findings are sorted deterministically by `(severity [error before warn], code, subject)`. Stable finding codes:

- `config_invalid` (`error`): `.delivery.toml` is missing, unparseable, or invalid (including a `base_branch` failing the gate's base ref syntax rule); when config fails to load, config-dependent checks are skipped.
- `gate_missing` (`error`): `[gate]` is not configured in `.delivery.toml`.
- `gate_placeholder_malformed` (`warn`): a `{{...}}` token in `[gate].command` other than `{{base}}`, or an unterminated `{{...` placeholder.
- `base_branch_missing` (`error`): `base_branch` is syntactically valid but `git rev-parse --verify --quiet <base_branch>^{commit}` fails; branch/worktree hygiene checks are skipped.
- `backlog_invalid` (`error`): `Board::load_with_top_level` failed (`message` carries the error); backlog lints are skipped. Not reported for a load that stopped on an `item_priority_waiting` item alone.
- `item_priority_waiting` (`error`): an open item still has the removed `priority = "waiting"` (`subject` is the file stem). One finding per such item, reported even though the board cannot load; the fix hint says to set the real priority and `on_hold = "<reason>"`. Another backlog error that the load meets first is reported as `backlog_invalid` in the same run.
- `dependency_dangling` (`error`, or `warn` in a shallow clone): a `depends_on` ID is neither an open work item nor present in delivered Git trailers. In a shallow repository (`git rev-parse --is-shallow-repository` is `true`), delivery history is incomplete so unresolved dependencies are downgraded to `warn`.
- `history_shallow` (`warn`): emitted once alongside downgraded `dependency_dangling` warnings when the repository is a shallow clone (`fix_hint`: `git fetch --unshallow`).
- `dependency_cycle` (`error`): one finding per cycle in `Board.cycles`.
- `item_paths_invalid` (`error`): a glob of an open item's `paths` can never match a path of the tree: empty, absolute, containing `\` (not a separator; paths use `/`), or with an empty, `.` or `..` segment. One finding per glob, `subject` is the item ID.
- `item_reopened` (`warn`): an open work item whose ID also appears in delivered Git trailers.
- `item_body_empty` (`warn`): an open work item whose Markdown body is empty (skips `item_missing_acceptance` for that item).
- `item_missing_acceptance` (`warn`): an open work item with a non-empty body and no Markdown heading line matching `acceptance criteria` (case-insensitive, ignoring fenced code blocks).
- `branch_delivered` (`warn`): a local branch other than `base_branch` and the current branch that is merged into `base_branch` and whose tip commit carries a `<trailer>: <ID>` trailer (`fix_hint`: `git branch -d <name>`, POSIX single-quoted when needed). A branch whose tip equals the base tip (a fresh lot branch cut from a delivery commit) and a branch checked out in another worktree with local changes (`git status --porcelain --untracked-files=normal` non-empty, or unreadable) are not reported.
- `worktree_delivered` (`warn`): a non-prunable linked worktree (excluding the current worktree) checked out on such a branch and without local changes (`fix_hint`: `git worktree remove <path>`, POSIX single-quoted when needed).
- `delivery_without_trailer` (`error`, `--since` only): a commit deleted `<work_items_dir>/<ID>.md` without carrying `<trailer>: <ID>`.
- `trailer_without_delivery` (`error`, `--since` only): a commit carries `<trailer>: <ID>` without deleting `<work_items_dir>/<ID>.md`.
- `trailer_id_invalid` (`error`, `--since` only; additive): a commit carries `<trailer>: <value>` where `<value>` is not a valid work-item ID (path separator, `:`, control character, trailing dot, reserved device name, ...). Subject: `<short oid> (<value>)`. Only valid IDs count as delivery trailers, so an invalid value neither triggers `trailer_without_delivery` nor hides `unreviewed_path_change`.
- `unreviewed_path_change` (`warn`, `--since` only): a commit touches at least one path matching `[review].required_on` and carries no valid delivery trailer.

The `--since` audit reads `git log --first-parent -m --name-status -z` with a purely NUL-framed format (`%x00%H%x00<trailer values joined by %x0a>`): Git cannot emit NUL inside a path or a commit message, and `unfold` keeps each trailer value on one line, so control bytes in paths or trailer values never split a commit record.

### Delivery stats (`kalibr stats`)

`kalibr stats [--days N] [--json]` (default `14` days; `days >= 1`) computes empirical delivery metrics strictly from Git history (no ledger file, no database, no LLM transcripts).

- **Source commits**: one `git log --no-merges --no-renames --root --ignore-submodules=none --numstat -z` over commits reachable from `HEAD` whose committer date falls in `[now_unix - days * 86400, now_unix]` and that carry `<trailer>: <ID>` (empty on an unborn `HEAD`). The output is purely NUL-delimited (a `%x00` record leader, fixed-count `%x00`-separated fields, `%x0a` between unfolded trailer values), shared with the `check --since` and `retro` parsers, so a `0x1e`/`0x1f` byte in a path or trailer cannot split a record. Selection is two plain Git passes: a cheap `git log --no-merges -z --format=%H%x00%ct HEAD` lists every commit's committer date, the window is applied to those exact dates, and only the selected oids are fed through stdin to one `git log --no-walk=unsorted --stdin --numstat -z`. There is no `--since`: it stops the whole traversal at the first commit older than it and would drop newer commits behind an older-dated one (rebases, clock skew), and `--since-as-filter` needs Git 2.37. `retro` uses the same two passes for its rework log. Review metadata is read from `Impl-Model`, `Reviewer-Model`, `Review-Rounds`, `Review-Issues` (comma-separated, sorted/deduplicated into `DeliveryRecord.review_issues`), `Impl-Thinking`, and `Reviewer-Thinking` trailers (all optional for deliveries without review trailers).
- **Lane lookup**: read from the work-item fiche deleted by the delivery commit (`<commit>^:<work_items_dir>/<ID>.md`) via a single `git cat-file --batch` call and parsed with `parse_work_item`. Missing or unparseable fiches fall back to `"unknown"`.
- **Prod vs. test line counts**: computed from `--numstat`. Paths under `work_items_dir` are excluded. Binary entries (`-`) count as `0` lines. A repo-relative `/`-separated path is classified as a **test** path if:
  - any directory component is `tests`, `test`, `__tests__`, or `spec`, or
  - its file name is `tests.rs` or matches `*_test.*`, `*.test.*`, `*_spec.*`, `*.spec.*`, or `test_*.py`.
  Every other path counts as **prod**.
- **Waived deliveries**: a delivery commit carrying `Review-Waived` (written by `finish --waive-review`) is counted in the `waived` field of its `by_model` / `by_model_thinking` row, never in `reviewed`, even if the commit also carries review trailers; unreviewed deliveries are `deliveries - reviewed - waived`.
- **Aggregation**: `by_model` groups by `impl_model` (`null` for unrecorded deliveries), ordered by `(deliveries desc, named before null, model asc)`, and counts `Review-Issues` occurrences per implementer model in `review_issues` (`{}` when none); `by_lane` groups by `lane`, ordered by `(deliveries desc, lane asc)`; `by_reviewer` groups by `reviewer_model` (deliveries with a reviewer), ordered by `(reviews desc, model asc)`. `median_review_rounds` is `null` when no delivery in the bucket carries `Review-Rounds`; `test_to_prod_ratio` is `test_lines_added / prod_lines_added` (`null` when `prod_lines_added == 0`).
- **Thinking-level detail views**: `by_model_thinking` and `by_reviewer_thinking` split the same deliveries by `(impl_model, impl_thinking)` and `(reviewer_model, reviewer_thinking)` through the same grouping and the same accumulators as `by_model` / `by_reviewer`, so each row carries exactly the metrics of its model-only counterpart plus one `thinking` key (`null` when the delivery has no `Impl-Thinking` / `Reviewer-Thinking` trailer). Ordering: `(deliveries desc, named before null model, model asc, named before null thinking, thinking asc)` and `(reviews desc, model asc, named before null thinking, thinking asc)`. Summing the detail rows of one model gives its model-only row. `kalibr retro` does not use the thinking levels: its matrix stays `model x lane`.

```json
{
  "schema_version": 2,
  "ok": true,
  "data": {
    "window": {
      "days": 14,
      "since_unix": 1748790400,
      "until_unix": 1750000000
    },
    "deliveries": 2,
    "by_model": [
      {
        "model": "claude-opus",
        "deliveries": 1,
        "reviewed": 1,
        "first_round_accepts": 1,
        "median_review_rounds": 1.0,
        "prod_lines_added": 40,
        "prod_lines_deleted": 10,
        "test_lines_added": 20,
        "test_lines_deleted": 0,
        "test_to_prod_ratio": 0.5,
        "review_issues": {}
      },
      {
        "model": null,
        "deliveries": 1,
        "reviewed": 0,
        "first_round_accepts": 0,
        "median_review_rounds": null,
        "prod_lines_added": 12,
        "prod_lines_deleted": 3,
        "test_lines_added": 0,
        "test_lines_deleted": 0,
        "test_to_prod_ratio": 0.0,
        "review_issues": {}
      }
    ],
    "by_model_thinking": [
      {
        "thinking": "high",
        "model": "claude-opus",
        "deliveries": 1,
        "reviewed": 1,
        "first_round_accepts": 1,
        "median_review_rounds": 1.0,
        "prod_lines_added": 40,
        "prod_lines_deleted": 10,
        "test_lines_added": 20,
        "test_lines_deleted": 0,
        "test_to_prod_ratio": 0.5,
        "review_issues": {}
      },
      {
        "thinking": null,
        "model": null,
        "deliveries": 1,
        "reviewed": 0,
        "first_round_accepts": 0,
        "median_review_rounds": null,
        "prod_lines_added": 12,
        "prod_lines_deleted": 3,
        "test_lines_added": 0,
        "test_lines_deleted": 0,
        "test_to_prod_ratio": 0.0,
        "review_issues": {}
      }
    ],
    "by_lane": [
      {
        "lane": "core",
        "deliveries": 2,
        "prod_lines_added": 52,
        "prod_lines_deleted": 13,
        "test_lines_added": 20,
        "test_lines_deleted": 0,
        "test_to_prod_ratio": 0.38461538461538464
      }
    ],
    "by_reviewer": [
      {
        "model": "gpt-5",
        "reviews": 1,
        "first_round_accepts": 1
      }
    ],
    "by_reviewer_thinking": [
      {
        "thinking": "medium",
        "model": "gpt-5",
        "reviews": 1,
        "first_round_accepts": 1
      }
    ]
  }
}
```

### Delivery retro (`kalibr retro`)

`kalibr retro [--days N] [--json]` (default `30` days; `days >= 1`) reuses the same `collect_deliveries` Git query as `kalibr stats` plus one extra `git log` for the rework columns (below; skipped when the window holds no delivery), and computes two deterministic fact signals (no thresholds, no alerts: hosts decide; per-lane delivery counts live in `kalibr stats`) over `&[DeliveryRecord]`:

- **Constant**: `MIN_SAMPLES = 5`.
- **Signal 1 (`matrix`)**: groups by `(impl_model, lane)`, ordered by `(deliveries desc, named before null, impl_model asc, lane asc)`. Reports `deliveries`, `reviewed`, `waived` (deliveries carrying `Review-Waived`, never also counted as `reviewed`), `first_round_accepts`, `median_review_rounds`, `first_round_accept_rate` (`first_round_accepts` over deliveries carrying `Review-Rounds`, `null` when none), `median_test_to_prod_ratio` (median of per-delivery `test_lines_added / prod_lines_added` over deliveries with `prod_lines_added > 0`, `null` when none), the rework counts `deliveries_reverted` / `deliveries_reworked` with the constant `rework_is_approximate: true` (see **Rework**), and `insufficient_data` (`deliveries < 5`).
- **Signal 2 (`reviewer_rounds`)**: review rounds per reviewer model (how many rounds deliveries took, not defects caught). Groups by `reviewer_model`, ordered by `(reviews desc, reviewer_model asc)`. Reports `reviews` (deliveries naming the reviewer), `rounds_recorded` (those carrying `Review-Rounds`), `first_round_accepts` (`review_rounds == 1`), `multi_round_reviews` (`review_rounds > 1`), `first_round_accept_rate` and `multi_round_rate` (both over `rounds_recorded`, `null` when it is `0`), and `insufficient_data` (`rounds_recorded < 5`). A window with fewer than `5` deliveries sets the report-level `insufficient_data = true`.

```json
{
  "schema_version": 2,
  "ok": true,
  "data": {
    "window": {
      "days": 30,
      "since_unix": 1747408000,
      "until_unix": 1750000000
    },
    "deliveries": 5,
    "insufficient_data": false,
    "matrix": [
      {
        "impl_model": "claude-opus",
        "lane": "core",
        "deliveries": 3,
        "reviewed": 3,
        "first_round_accepts": 2,
        "median_review_rounds": 1.0,
        "first_round_accept_rate": 0.6666666666666666,
        "median_test_to_prod_ratio": 0.5,
        "deliveries_reverted": 0,
        "deliveries_reworked": 1,
        "rework_is_approximate": true,
        "insufficient_data": true
      }
    ],
    "reviewer_rounds": [
      {
        "reviewer_model": "gpt-5",
        "reviews": 5,
        "rounds_recorded": 5,
        "first_round_accepts": 4,
        "multi_round_reviews": 1,
        "first_round_accept_rate": 0.8,
        "multi_round_rate": 0.2,
        "insufficient_data": false
      }
    ]
  }
}
```

**Rework (`matrix[].deliveries_reverted`, `deliveries_reworked`, `rework_is_approximate`).** A delivery that is reverted or fixed shortly after merging did not really stick; Git already records both. One extra `git log --no-merges --numstat` (`query_commit_log`, shared framing with the delivery log) reads every commit from the window start to the window end plus `REWORK_DAYS = 14` days; `metrics::find_rework` then matches deliveries against it as a pure function over plain commit facts (oid, committer time, message, changed paths), with no Git access.

- **`deliveries_reverted` (exact)**: the delivery's full commit id appears in a `This reverts commit <oid>` line of another commit reachable from `HEAD`.
- **`deliveries_reworked` (approximate)**: another commit, committed strictly after the delivery and at most 14 days later (inclusive), whose subject is a Conventional Commit `fix` (`fix:`, `fix(<scope>):`, optionally with a `!`), and which changes at least one **prod** path the delivery changed. Prod = not a test path (same rule as `stats`) and not under `work_items_dir`. A later delivery commit with a `fix` subject can count. There is no blame, line-level attribution, or fiche/issue text reading, so a `fix` that merely touches the same file counts: hence `rework_is_approximate` (always `true`).
- A delivery can be both. Counts follow the row's deliveries; `insufficient_data` applies as for the other row signals. No alert is raised on rework, or anywhere in `retro`.

```json
{ "deliveries_reverted": 0, "deliveries_reworked": 1, "rework_is_approximate": true }
```

## 4. JSON wire contract (`--json`)

Every CLI command invoked with `--json` prints a single JSON object:

```json
{
  "schema_version": 2,
  "ok": true,
  "data": { }
}
```

On error, exit code is non-zero and stdout receives:

```json
{
  "schema_version": 2,
  "ok": false,
  "error": "human-readable message"
}
```

`schema_version` history: `1` until 0.2.3; `2` from 0.3.0, when the `priority` enum of `WorkItem.meta` changed incompatibly (`p0`, `p1`, `p2`, `p3`: `later` removed). Other 0.3.0 changes reuse `2`. A consumer that only accepts `1` must update.

Exit codes under `--json`:

- Command-line usage errors (unknown flag, missing argument, ...) also emit this `ok: false` envelope on stdout, with the parser message (no ANSI styling, trimmed) as `error`, and exit `2`. `--json` is recognised among the raw arguments before a literal `--`. `--help` and `--version` are unchanged (normal output, exit `0`). Without `--json`, the parser diagnostic goes to stderr with exit `2`.
- If writing to stdout fails (closed pipe, full disk, ...), the envelope cannot be delivered: kalibr writes one diagnostic line to stderr and exits `1`, overriding any other exit code (including a gate's own). Stdout may then be empty or contain a truncated envelope.

Because a gate can itself exit `2`, consumers must not infer a usage error from the exit code alone: parse stdout as one complete envelope first and branch on `ok` (for `gate`, success is `data.passed`); only when stdout is empty or not a complete JSON object, read stderr.

### MCP server (`kalibr mcp`)

A synchronous, newline-delimited JSON-RPC 2.0 server over `stdin`/`stdout` (`crates/cli/src/mcp/`: `rpc.rs` pure framing and dispatch, `tools.rs` registry and argument parsing, `exec.rs` the mapping to `kalibr-core`, `mod.rs` the blocking loop). It serves `--repo` (default: the working directory) and adds no business logic: each tool calls the same `kalibr-core` function as the matching `--json` command and returns that command's `data` unchanged, so the payloads of the commands above are the tool payloads. `--json` is ignored. EOF on `stdin` ends the session with exit `0`.

**Protocol.** Targets MCP revision **2025-11-25** (the `initialize` handshake era; `2025-06-18` and `2024-11-05` are answered with the client's own version, any other version, `2025-03-26` included because it requires batches, with `2025-11-25`). The `2026-07-28` revision (stateless, no `initialize`) is not implemented: its `server/discover` probe gets `-32601`, which that revision defines as the signal to fall back to `initialize`. Methods: `initialize` (`capabilities: {tools: {}}`, `serverInfo: {name: "kalibr", version}`, `instructions`: the workflow text, identical to `config --json` `data.workflow`), `notifications/initialized` and every other notification (no reply), `ping`, `tools/list`, `tools/call`. No resources, prompts, sampling, progress or logging. The server is stateless after `initialize` and does not enforce call ordering. Batches are rejected. Request IDs are strings or integers (a fractional number or `null` is `-32600`), and an object without a string `method` is `-32600`, not a notification.

**Streams.** `stdout` carries only JSON-RPC lines, one response per request, flushed after each. The gate and `finish` run with captured output and a null `stdin` (`GateOutput::Capture`), never inheriting the protocol streams. Diagnostics go to `stderr`; a failed `stdout` write ends the session with exit `1`.

**Tools.** `list_ready_items`, `board`, `show_item {id}`, `check`, `run_gate {base?}`, `review_status {id, base?}`, `review_record {id, impl_model, impl_thinking?, reviewer_model, reviewer_thinking?, verdict, rounds?, summary?, base?, issues?}`, `finish_item {id, message, dry_run?, impl_model?, impl_thinking?, waive_review?}`, `delivery_stats {days?}` (read-only), `delivery_retro {days?}` (read-only). Each has an `inputSchema` (`additionalProperties: false`), a description saying when to call it, and `readOnlyHint` / `openWorldHint` annotations. `tools/list` order is fixed; with `[gate] run_by = "host"` it omits `run_gate`, and a `run_gate` call is refused with a tool error naming `[gate] run_by` (see *Repository contract*). Apart from that refusal, responses carry no workflow hints.

**Results and error mapping.** A tool result is `{content: [{type: "text", text: <json>}], structuredContent: <json>, isError}`, where the JSON is the `data` of the matching command.

| Situation | Response |
| --- | --- |
| Not JSON (or not UTF-8) | JSON-RPC `-32700`, `id: null` |
| Not a single request object (arrays/batches, wrong `jsonrpc`, bad `id`, no `method`) | `-32600` |
| Unknown method | `-32601` |
| Bad `initialize` / `tools/call` envelope (missing `protocolVersion`, `name`, non-object `arguments`) or unknown tool | `-32602` |
| Arguments that violate the tool's schema (missing/unknown/mistyped field) | tool result, `isError: true`, payload `{schema_version: 2, ok: false, error}` naming the field (the spec files input validation under tool execution errors so the model can retry) |
| `kalibr_core::Error` (not initialized, unknown item, not a worktree, ...) | tool result, `isError: true`, the CLI's `ok: false` envelope |
| Computed failure: gate `passed: false`, `finish` `success: false`, `check` `ok: false` | tool result, `isError: true`, the report as `--json` prints it (`recovery_hint` included) |
| `review_status` / `review_record` | `isError: false` whatever the status: it is data, enforced by `finish` |

No error ends the session; only EOF or a broken `stdout` does. Optional arguments reject an explicit `null` (so `dry_run: null` is an invalid-arguments result, never a real run); `rounds` is declared as an integer in `1..=4294967295`.

**Client configuration.** The server needs the repository: hosts normally start it in the project directory; otherwise pass `--repo <path>` before `mcp`.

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
// Paseo, and any host taking a command + args (e.g. .mcp.json)
{ "mcpServers": { "kalibr": { "command": "kalibr", "args": ["mcp"] } } }
```

## 5. Non-goals

- Not a coding agent or LLM proxy.
- Not a terminal multiplexer or desktop IDE.
- No pre-tool-call sandboxing / bash allowlists (isolation belongs to OS/worktrees; quality belongs to deterministic gates and cross-review).
- No parsing of provider-private transcript logs.

## 6. Distribution

Release packaging and installation are managed by `cargo-dist` (`dist` `0.34.0`, configured in `dist-workspace.toml`), distributing only the `kalibr` CLI package while keeping the Rust workspace free of HTTP, TLS, or async dependencies (`guard_1_*`).

### Pipeline & artifacts

- **Configuration**: `dist-workspace.toml` pins `cargo-dist-version = "0.34.0"`, `packages = ["kalibr"]`, `installers = ["shell", "powershell"]`, `checksum = "sha256"`, `install-path = "CARGO_HOME"`, `hosting = "github"`, and `install-updater = true`. `Cargo.toml` defines `[workspace.package].repository` and `[profile.dist]`.
- **Targets**: `aarch64-apple-darwin`, `x86_64-apple-darwin`, `aarch64-unknown-linux-musl`, `x86_64-unknown-linux-musl`, and `x86_64-pc-windows-msvc`.
- **Published assets**: per-target archives (`.tar.xz` on Unix, `.zip` on Windows) with individual `.sha256` files, a unified `sha256.sum`, `source.tar.gz` (+ `.sha256`), `kalibr-installer.sh`, `kalibr-installer.ps1`, and per-target standalone updater binaries (`kalibr-<target>-update`, built from `axoupdater` outside the workspace).
- **Release workflow (`.github/workflows/release.yml`)**: autogenerated by `dist generate` (never hand-edited; verified with `dist generate --check`). Runs `dist plan` on pull requests and builds/uploads a GitHub Release on `**[0-9]+.[0-9]+.[0-9]+*` tags. Prerelease tags (e.g. `v0.1.0-rc.N`) are marked `--prerelease`. Because `dist` matches the tag version against the crate version, `[workspace.package].version` in `Cargo.toml` (and `Cargo.lock`) must match the tag being released (e.g. `0.1.0-rc.1` for `v0.1.0-rc.1`).
- **Verification workflow (`.github/workflows/release-verify.yml`)**: runs on `ubuntu-latest`, `macos-latest`, and `windows-latest` via `workflow_dispatch` (`version`, optional `previous_version`) or `workflow_run` after `Release` succeeds on a tag push. Validates tag inputs against `^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$` and (when `previous_version` is given) checks strict SemVer ordering (`previous_version < version`) before verifying clean install, `kalibr --version`, `kalibr init` + `kalibr check` in a scratch Git repo, and upgrade via `kalibr-update --tag <version>`.
- **Checksums & updater mechanics (upstream `cargo-dist` `0.34.0` / `axoupdater`)**:
  - `kalibr-installer.sh` embeds each target archive's SHA-256 digest and verifies the downloaded `.tar.xz` archive with `sha256sum -b` (`verify_checksum`). There are **no fallbacks** to `shasum` or `openssl` for `sha256`: if `sha256sum` is unavailable on `PATH`, `verify_checksum` prints `skipping sha256 checksum verification (it requires the 'sha256sum' command)`, returns `0`, and installs without verifying. The separately downloaded `kalibr-<target>-update` binary is **not** checksum-verified.
  - `kalibr-installer.ps1` in `cargo-dist` `0.34.0` verifies **nothing**: it downloads the `.zip` archive and `kalibr-x86_64-pc-windows-msvc-update` over HTTPS and unpacks with `Expand-Archive` without checking `.sha256` or `sha256.sum`.
  - `kalibr-update` (`axoupdater`) looks up releases via GitHub's API (ignoring prereleases unless `--prerelease` or `--tag` is passed), downloads the release's `.sh` / `.ps1` installer script over HTTPS **without verifying a checksum of the fetched installer script**, and executes it with the recorded install prefix. On Windows, `kalibr-update.exe` renames its own running executable to `.previous.exe` before invoking PowerShell and schedules deletion via `self_replace::self_delete_at`.
- **Trust model**: `.github/workflows/release.yml` is autogenerated by `dist` (kept unmodified so `dist generate --check` passes) and interpolates `${{ github.ref_name }}` / `${{ needs.plan.outputs.tag-flag }}` inside `run:` bodies (`cargo-dist` `0.34.0` exposes no config knob that avoids this for tag releases). Because release tags matching `**[0-9]+.[0-9]+.[0-9]+*` can only be pushed by repository collaborators with write access—who can already run arbitrary workflows with the same `GITHUB_TOKEN` by pushing a branch, while PRs run only `plan` with an empty `tag-flag`—this interpolation grants no additional privilege; configure a GitHub tag ruleset restricting `v*` tag creation and deletion to maintainers.

### Observed behaviour

Measured on GitHub-hosted runners with `v0.1.0-rc.1` and `v0.1.0-rc.2` (`release-verify.yml`, runs `49325569715` and `49326750696`, 2026-12-14):

- **Release**: each tag produced a prerelease with 20 assets (five archives with `.sha256`, `sha256.sum`, the source archive, both installers and five updater binaries). `workflow_run.head_branch` carries the tag name, so the verification starts by itself after a release.
- **Install location**: `~/.cargo/bin/kalibr` and `~/.cargo/bin/kalibr-update` on Linux and macOS, `%USERPROFILE%\.cargo\bin\kalibr.exe` and `kalibr-update.exe` on Windows (`install-path = "CARGO_HOME"`).
- **Fresh install**: both installers worked on ubuntu, macOS and Windows; `kalibr init` and `kalibr check` passed in a scratch repository.
- **Upgrade**: `kalibr-update --tag v0.1.0-rc.2` on an `rc.1` install ended with `kalibr 0.1.0-rc.2` on the three OS families. On Windows the updater replaced `kalibr.exe` while no `kalibr` process was running; replacement while `kalibr.exe` itself is running was **not** exercised.
- **Not tested**: rejection of a corrupted archive. From the installer sources (see above) only the shell installer verifies the archive, and only when `sha256sum` is present.
- **For `CLI-SELF-UPDATE`**: the updater ignores prereleases unless given `--tag` or `--prerelease`, so `kalibr update` passes the version it resolved with `--tag`; it must start the updater and exit rather than keep `kalibr.exe` open on Windows.

### Update (`kalibr update`)

`kalibr update [--check]` discovers release tags (`vX.Y.Z[-pre]`) by running `git ls-remote --tags --refs -- <repository>` through the `git/` kernel with `GIT_TERMINAL_PROMPT=0` and a short wall-clock timeout. `KALIBR_UPDATE_REPO` is a test/mirror override for the tag-lookup remote only and never changes where binaries are installed from (`kalibr-update` uses its compiled-in release metadata and `cargo install --git` instructions always point at the compiled-in `CARGO_PKG_REPOSITORY`). Stable builds ignore prerelease tags; prerelease builds consider both stable and prerelease tags.

- **`--check [--json]`**: exits `0` whenever the tag check completes (whether or not an update is available). `--json` emits `Envelope<UpdateCheckReport>` (`schema_version = 2`):

```json
{
  "schema_version": 2,
  "ok": true,
  "data": {
    "current": "0.1.0-rc.2",
    "latest": "0.2.0",
    "update_available": true,
    "install_method": "installer"
  }
}
```

  `latest` is a SemVer string without the leading `v`, or `null` when no eligible release tag exists on the remote; `install_method` is `"installer"` (a regular, non-symlink `kalibr-update` / `kalibr-update.exe` in the canonical directory of `current_exe()`), `"cargo"` (under `$CARGO_HOME/bin` or `~/.cargo/bin`), or `"unknown"`.
- **Without `--check`**: when a non-symlink `kalibr-update[.exe]` sits next to canonicalized `kalibr`, runs `kalibr-update --tag v<latest>` with inherited stdio and returns its status (on Windows, spawns the updater and exits immediately so `kalibr.exe` can be replaced); without the updater, prints `cargo install --git <CARGO_PKG_REPOSITORY> kalibr --force` and exits `0` without modifying anything. `--json` without `--check` returns an `ok: false` error envelope.
- **Consent-based update notice**: after a successful human-mode command (`ExitCode::SUCCESS`, not `--json`, not `mcp` or `update`), when both `stdin` and `stderr` are terminals, `CI` is absent from the environment, `KALIBR_NO_UPDATE_CHECK` is not enabled, and at least 24 hours have passed since the timestamp stored in `$XDG_CONFIG_HOME/kalibr/last-update-check` (`~/.config/kalibr/last-update-check`, `%APPDATA%\kalibr\last-update-check` on Windows), prints one line on `stderr` with the new version and waits up to 30 s for `Update now? [y/N]`. State files refuse symlinks and use exclusive temp-file creation; if the timestamp cannot be read or written (so throttling cannot be established), the check and notice are skipped. Only `y`/`Y` invokes the `update` execution path (routing updater stdout to `stderr` so command stdout stays clean); any check, prompt-timeout, or updater failure never changes stdout or the original command's `ExitCode::SUCCESS`. Note: a background job that still has the terminal as stdin can be stopped by the terminal (`SIGTTIN`) when the consent prompt reads, because checking the foreground process group would require `unsafe`/libc, which the workspace forbids (`KALIBR_NO_UPDATE_CHECK=1` avoids it).
