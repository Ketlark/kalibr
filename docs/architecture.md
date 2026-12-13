# Architecture & Contracts

## 1. Design boundaries

`kalibr` is split into two strict layers:

- **`crates/core` (`kalibr-core`)**: pure synchronous Rust library owning configuration (`.delivery.toml`), work-item parsing, dependency resolution, Git trailer inspection, gate execution, atomic finish orchestration, review records, and outcome metrics. It has **no CLI formatting, no UI, no network calls, and no LLM/provider code**. Internally, `crates/core/src/` is organized into:
  - a minimal **shared kernel**: `git/{mod,process,repo,rules}.rs` (single `git` spawn core and env scrubbing, shared read-only repo queries, shared ref/quoting/scratch-dir helpers), `config.rs`, and `error.rs` (root `Error` holding shared infra/config variants and wrapping slice errors via `#[error(transparent)]`);
  - cohesive **feature slice directories**: `work_item/` (`WorkItemError`), `gate/` (`GateError`), `review/` (`ReviewError`), `check/`, `finish/`, and `metrics/`, each re-exporting its public API from `mod.rs` with private or `pub(crate)` internal submodules.
- **`crates/cli` (`kalibr`)**: thin executable exposing:
  - human and `--json` CLI subcommands (`init`, `config`, `ready`, `board`, `show`, `gate`, `finish`, `stats`);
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
- **JSON wire contract stability (`schema_version = 1`)** (`crates/cli/tests/contracts.rs` — `guard_3_*`): runs the real `kalibr --json` binary on an unborn-repository fixture (`config`, `ready`, `board`, `show <id>`, `check`, `gate`), a fresh directory (`init`), a committed branch fixture (`review record`, `review status`), and a merge-mode branch fixture (`finish`), asserting exact sorted key sets at every level, value types, `schema_version == 1`, and that `WorkItem.path` is `/`-separated on every OS (unconditional). Removed or retyped keys are diagnosed as breaking changes requiring a `schema_version` bump; undocumented added keys ask to be documented in `docs/architecture.md` and added to `contracts.rs`. The `ok: false` envelope is checked through one representative command, `show <missing-id>`, because every command shares the same error serializer; other commands' error paths and a failing gate (`ok: true`, `passed: false`) are not exercised. The `gate` and `finish` contract checks are Unix-only (`sh -c`); every other check runs on all platforms.
- **Self-board hygiene** (`crates/core/tests/invariants.rs` — `guard_4_*`): runs `Board::load` on the repository root (read-only) and asserts zero parse errors and zero dependency cycles among open work items. The check is skipped, with a diagnostic, only when the checkout has no `.git` file or directory at its root (for example a source tarball). Once `.git` exists — a clone, a linked worktree where it is a file, or a shallow CI checkout — any config, git discovery or `Board::load` failure fails the test.

## 2. Repository contract (`.delivery.toml`)

```toml
work_items_dir = "docs/work-items"
trailer = "Work-Item"
base_branch = "main"
finish_mode = "merge" # "merge" | "pr"
metrics_file = ".kalibr/deliveries.jsonl"

[gate]
command = "cargo test --workspace"

[review]
cross_family = true
required_on = ["crates/core/**"]
```

### Initialization (`kalibr init`)

`kalibr init [--force] [--json]` scaffolds `.delivery.toml` and `<work_items_dir>` (default `docs/work-items`). Fails if `.delivery.toml` already exists unless `--force` is passed. In `--json` mode, `data` is `{ "config_path": "<path>", "work_items_path": "<path>" }`.

### Gate execution & JSON payload

`kalibr gate [--base <ref>]` executes `[gate].command` from the repository root (`sh -c <command>` on Unix, `cmd /S /C "<command>"` via `raw_arg` on Windows; the Windows path runs in CI through the `cmd`-specific gate tests), with inherited `GIT_*` repository-selection and config-override variables scrubbed so hooks and worktrees cannot redirect nested Git calls. Every `{{base}}` placeholder in `[gate].command` is replaced by `--base` if given or `base_branch` otherwise; the resolved base ref must be non-empty, not start with `-` or `~` (a leading `~` would undergo shell tilde expansion), and contain only `[A-Za-z0-9._/@~-]`. Missing `[gate]` configuration fails with a configuration error (`ok: false` in `--json` mode).

- **Human mode**: inherits stdin, stdout, and stderr for live streaming and prints a one-line summary (`gate passed in N ms` or `gate FAILED (exit X) in N ms`) to stderr.
- **`--json` mode**: attaches null stdin, drains stdout and stderr concurrently into bounded 16 KiB UTF-8 tails (`stdout_tail`, `stderr_tail`) cut on char boundaries (waiting up to a 2 s drain grace period after the child exits in case background descendants keep pipes open), never writing child output directly to stdout, and emits a single `Envelope<GateReport>` with `ok: true` whenever the gate process runs (even if `passed` is `false`). `stdout_truncated` / `stderr_truncated` is `true` whenever the tail may not contain the full output (either because bytes were dropped by the 16 KiB bound or because capture stopped at the 2 s grace deadline before EOF). Known limitation: after the grace period expires, reader threads remain detached until the pipe's last writer (e.g., a background grandchild) exits; `kalibr` does not kill descendants.
- **Exit code**: `0` when the gate passes; otherwise the child's exit code if in `1..=255`, or `1`.

```json
{
  "schema_version": 1,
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

`kalibr review record <ID> --impl <model> --reviewer <model> --verdict accept|fix_before_merge|block [--rounds N] [--summary "..."] [--base <ref>]` stores a receipt; `kalibr review status <ID> [--base <ref>]` evaluates it. Both print the same `Envelope<ReviewReport>` in `--json` mode and exit `0` whenever the report is computed: the status is data, enforced later by `finish` (`ReviewStatus::is_satisfied()` is true for `not_required` and `approved`). `<ID>` must be an open work item. The base defaults to `base_branch` and obeys the gate's ref rules (non-empty, no leading `-` or `~`, `[A-Za-z0-9._/@~-]`); the diff anchor is `git merge-base <base> HEAD`.

- **Storage**: `<git-common-dir>/kalibr/reviews/<ID>.json` (`git rev-parse --git-common-dir`), written atomically (temp file + rename). Inside Git metadata it never appears in `git status`, and the main checkout and every linked worktree share it. The file carries `schema_version: 1`.
- **Effective working tree**: the snapshot is **read-only for the repository**. The real index file is *copied* into a private directory created exclusively under the OS temp dir (removed on drop, including on error), `git add -A -- .` runs against the copy, and `git write-tree` yields a tree. Seeding from the real index, not `HEAD`, keeps staged-only state (a force-added ignored file, a staged mode under `core.fileMode=false`, a staged gitlink advance) so the result is the same untracked, staged or committed. Every snapshot command (`ls-files -u`, `add`, `write-tree`, `diff-tree`, `hash-object`) runs with `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY` (a private `objects/` in that directory) and `GIT_ALTERNATE_OBJECT_DIRECTORIES` (the real object database, read-only) set after the environment scrub, so nothing is written to `.git/objects`, the real index or the working tree, and a read-only `.git/objects` is fine. Only `record` writes, and only `<git-common-dir>/kalibr/reviews/<ID>.json`. While the index has unresolved conflicts (`git ls-files -u`), the snapshot fails with a structured `UnmergedIndex` error instead of staging conflict markers. Cost is O(changed + untracked files): unchanged tracked files are matched by the copied index's stat data and are not re-read, while every untracked non-ignored file is read and hashed on each call. A large untracked tree that is not ignored (build output, `node_modules`) therefore slows every `status` and `record` and needs scratch space in the temp dir about the size of its content; ignore such directories.
- **Index normalization**: on the private copy only, `assume-unchanged` and fsmonitor-valid bits are cleared for every entry and `skip-worktree` for entries whose file exists in the working tree, so edits Git was told to ignore still change the fingerprint (a skip-worktree entry whose file is absent stays as is).
- **No side effects from configuration**: every Git process that reads the index runs with `core.hooksPath` pointing at an empty directory inside the private snapshot directory (no hook, e.g. `post-index-change`, ever runs), `core.fsmonitor=false` and `core.untrackedCache=false` (no fsmonitor hook or daemon is queried and no cache is written). That includes the split-index detection (`git rev-parse --shared-index-path` on the real index); the snapshot commands additionally set `core.splitIndex=false` (no `sharedindex.*` file is written). The `config --list` call that reads the repository's own `core.splitIndex` and `core.sparseCheckout` values is not overridden. Configured clean filters and `.gitattributes` normalization may still run while files are staged into the private index.
- **Unsupported repository states** fail with a structured `UnsupportedRepoState { reason }` error instead of being emulated: a split index (`core.splitIndex=true`, or `git rev-parse --shared-index-path` names a shared index), sparse checkout (`core.sparseCheckout=true`, or sparse-directory entries in the index), and an OS temp directory inside the working tree (the error tells you to set `TMPDIR`, or `TEMP`/`TMP` on Windows, outside the repository; this is checked first, before any Git process is spawned). Limitation: Git refreshes a shared index's modification time whenever any command reads a split index, so detecting one cannot leave that mtime untouched (its bytes and name never change).
- **Concurrency and cleanup limits**: the snapshot has no transactional isolation against concurrent staging or edits, so a caller that acts on the status (`finish`) must re-run the check immediately before committing. Cleanup of the private directory happens on drop and is not guaranteed after abrupt termination (kill, power loss), which can leave a `kalibr-review-snap-*` directory in the temp dir. On Windows the private directory inherits the ACLs of the temp directory; on Unix it is created with mode `0700`.
- **Changed paths**: the entries of `git diff-tree -r -z --raw --no-renames --no-abbrev <merge-base> <tree>` (a rename is a delete plus an add), sorted by Git in byte order and `/`-separated. `matched_paths` are those matching `[review].required_on`. A changed path that is not valid UTF-8 fails with an `invalid review input` error instead of being substituted.
- **Fingerprint**: `git hash-object --stdin` over `kalibr-review-fp-v2\0` followed by that raw NUL-delimited `diff-tree` output. Every entry carries old and new mode, old and new object id, status and the raw path bytes, so the fingerprint changes on any content, mode (`chmod +x`), symlink-target, file/symlink swap, gitlink (nested repository commit) or deletion change, and binds the merge-base content. It is identical whether a reviewed change is untracked, staged or committed. Ignored files never matter.
- **`required_on` globs**: `*` any run of characters except `/`, `?` one character except `/`, a segment that is exactly `**` zero or more whole segments.
- **Model families**: `model_family` lowercases the identifier and splits it on non-alphanumerics; tokens are matched by prefix so version-suffixed aliases work. Anthropic (`claude*`, `anthropic*`, `opus*`, `sonnet*`, `haiku*`, `fable*`), OpenAI (`gpt*`, `openai*`, `chatgpt*`, `codex*`, `o1`/`o3`/`o4` optionally followed by letters), Google (`gemini*`, `gemma*`, `google*`, `antigravity*`, `palm`, `bard`); otherwise `other:<first token>`. Equal values are the same family, so `codex/gpt-6.2-sol` + `gpt-5` collide. Serialized as `anthropic`, `openai`, `google` or `other:<token>`. An identifier whose tokens name *different* recognized families (`openai/claude-opus`) is rejected by `record` (`InvalidReviewInput`) and by receipt loading (`InvalidReviewReceipt`). Model identifiers are self-reported declarations, not proof of who reviewed.
- **Receipt validation**: `record` and loading apply the same rules: classifiable models, `rounds >= 1`, and on load a matching work-item ID and `schema_version: 1`; a receipt that fails them is an `InvalidReviewReceipt` error.
- **Base identity**: the base is normalized once, when the review context is built (before the merge-base, the receipt comparison and the report), so `base` in the report, the merge-base and the comparison all use the same ref. The normalization is idempotent: a name that already is an exact local branch ref (`refs/heads/main`) is used as is and is never prefixed again, even when a branch literally named `refs/heads/main` (the ref `refs/heads/refs/heads/main`) exists; a `refs/heads/...` spelling that only names such a branch is ambiguous and refused (`invalid review input`): a name that is exactly a local branch (`for-each-ref refs/heads/`, case-sensitive) becomes `refs/heads/<name>`, anything else (a tag, a remote branch, a revision expression) is used as given. The receipt stores and compares the canonical form (a receipt recorded by an older version with the short name `main` is compared by its canonical form too, so it is still valid), so `review record` with its defaults and `kalibr finish` (which always passes `refs/heads/<base>`) refer to the same review, and a tag with the branch's short name is a *different* base. `check_review_policy` also exposes the snapshot tree it judged (not serialized), which `finish` compares with `HEAD^{tree}`.
- **Status precedence** (`ReviewStatus`, snake_case): no changed path matches `required_on` (or it is empty) → `not_required`; no receipt → `required`; fingerprint or base differs from the receipt → `stale`; `cross_family = true` and same family → `same_family_violation`; `cross_family = true` and either family is `other:*` → `unknown_family` (independence cannot be established); verdict `fix_before_merge` or `block` → `blocked`; otherwise `approved`. Only `not_required` and `approved` are satisfied.

```json
{
  "schema_version": 1,
  "ok": true,
  "data": {
    "work_item": "CORE-REVIEW-POLICY",
    "base": "refs/heads/main",
    "merge_base": "<oid>",
    "fingerprint": "<oid>",
    "changed_paths": ["crates/core/src/review.rs"],
    "matched_paths": ["crates/core/src/review.rs"],
    "status": "approved",
    "receipt": {
      "work_item": "CORE-REVIEW-POLICY",
      "impl_model": "claude-opus",
      "reviewer_model": "codex/gpt-6.2-sol",
      "impl_family": "anthropic",
      "reviewer_family": "openai",
      "verdict": "accept",
      "rounds": 1,
      "summary": "",
      "base": "refs/heads/main",
      "fingerprint": "<oid>",
      "recorded_at_unix": 1760000000
    }
  }
}
```

### Atomic finish

`kalibr finish <ID> -m "<type>(<scope>): <subject>" [-m "<body paragraph>"]... [--dry-run] [--json]` closes a work item as a **plumbing transaction**, modelled in `kalibr-core` as `FinishStep` (`pre_flight → gate → review_check → commit → integrate`). It always ends in a `FinishReport`: once the state machine has started, a failure is a computed result, never a bare error.

Design rules, in order of importance:

1. Every step before the first ref move is side-effect free. The gate is the only exception (it runs arbitrary code) and it is **verified**: the whole repository is snapshotted before and after, even when the gate fails.
2. Every ref move is a compare-and-swap recorded in a ledger, so it can be reverted by the opposite CAS. All of them go through `git update-ref --no-deref -z --stdin` (`start`, `update <ref> <new> <old>`, `prepare`, `commit`): in merge mode the feature branch and the base move in **one** transaction, so a lock, a lost race or a refused ref leaves both untouched. `--no-deref` means a ref that was swapped for a symbolic ref is updated *as that ref*, never through it.
3. A rollback is reported as `restored and verified` only when finish re-read refs, every affected worktree's HEAD, index and status, and they match what it recorded. Anything else is `rollback_failed`.
4. finish never rewrites history, never runs `merge`, `rebase`, `commit` or `checkout`, never runs hooks, and **never forces**: a rollback only uses guarded updates that Git refuses when they would overwrite something finish did not write.

#### Threat model and supported repositories

This is the contract finish is judged against.

- **What finish guarantees.** Atomicity against *accidental* state (a dirty tree, a stale review, a branch that is behind), *common misconfiguration* (porcelain settings, hooks, tags that shadow branch names, `commit.gpgSign`, `trailer.*`, `branch.<b>.mergeOptions`, `push.followTags`, `i18n.commitEncoding`) and *unseen concurrent writers* (every ref move is a CAS; a lost race is reported, never overwritten).
- **What finish does not do.** It does not isolate: it is not a sandbox and it does not lock the repository. The **gate command** and **configured git filters** are trusted repository code. finish *detects* the common gate accidents (see `gate`) but does not defend against a deliberately malicious gate, which can, for example, tamper with the files finish uses to prove its checks, or act outside the repository.
- **Unsupported features are refused in `pre_flight`, never emulated**, with `reason = "unsupported_repository"` and a message naming the feature:
  - active replacement refs (`refs/replace/*`); in addition every git call finish makes runs with `GIT_NO_REPLACE_OBJECTS=1` (after the environment scrub);
  - a symbolic ref as the current branch or as the base. The current branch is read from the first level of `<git-dir>/HEAD` (never resolved recursively); when that file cannot be interpreted, `git symbolic-ref -q --no-recurse HEAD` is used and an unsupported-option failure is reported as `unsupported_repository` ("finish needs Git 2.39 or newer"), never confused with a detached HEAD and never replaced by a recursive lookup. Every ref finish updates or restores is checked to be a *direct* ref first;
  - an active graft file (`<common-dir>/info/grafts` with at least one effective line, or a file named by `GIT_GRAFT_FILE`, unreadable counting as active). Grafts rewrite history outside `git replace`, so they are refused; finish's own git calls point `GIT_GRAFT_FILE` at a path that does not exist;
  - the current branch also checked out in **another** worktree (finish moves a branch only when this worktree alone holds it);
  - where each refusal happens: the holder *counts* (base held by two worktrees, feature held by another) and everything above are decided in `pre_flight`, so a dry run reports them. What needs to look inside the worktree that holds the base (its HEAD spelled exactly `refs/heads/<base>`, no assume-unchanged/skip-worktree entries, no sparse checkout, clean, no operation, no collisions) is checked at the start of `integrate`, still **before any ref moves**, and reported as `unsupported_repository`, `integrate_target_dirty`, `integrate_target_busy` or `integrate_target_collision`; a dry run does not inspect that worktree;
  - any index entry with the assume-unchanged or skip-worktree flag (`ls-files -v`: lowercase tag or `S`), and sparse checkout (`core.sparseCheckout`);
  - gitlink (mode `160000`) changes in `<base>..HEAD` and, at integration, in `<base_old>..<new>`. Every such diff runs with `--ignore-submodules=none` and a fixed raw format, so `submodule.<name>.ignore`, `diff.ignoreSubmodules` or `.gitmodules` cannot hide one; the candidate tree (the item deletion) is checked a second time;
  - more than one worktree holding the base branch. Holders are computed for **both** branches by the **exact** branch name `git worktree list --porcelain` reports; there is no letter-case folding. Instead, **any non-prunable worktree whose HEAD names a branch that resolves to a commit but that no ref spells exactly** is refused (`unsupported_repository`): `git worktree add <path> ſtable` on a filesystem that folds the long s reaches `stable` this way, as do `Main` for `main` and Unicode-equivalent spellings. Detached HEADs and genuinely unborn branches (all-zero object id) are not aliases. Because every holder is then byte-exact, matching by name is sufficient;
  - **Git older than 2.39** (`git --version`, checked once per process; `unsupported_repository`, the message names the version required);
  - PR mode: `git remote get-url --push --all` must print exactly one URL; a remote whose fetch refspecs map into `refs/heads/*` (a mirror of local branches); a remote name `git remote` does not list (compared as a whole, so names with `/` work); the remote `.`.
- **Never destroy what finish cannot attribute to itself.** A rollback restores a tree with the guarded two-tree update `read-tree -m -u <new> <old>`, never `--reset`, and only after a pre-check: the worktree must still be at the finish commit (HEAD, ownership), and every path the restore would write must be free of anything finish did not put there (`symlink_metadata`, fallible: only `NotFound` proves absence). An untracked or ignored file that a concurrent writer created at such a path is **never overwritten**: finish stops with `rollback_failed` naming the paths. A ref that another writer moved since finish moved it, or that was replaced by a symbolic ref, is *preserved* and reported as theirs. Index repairs are planned from the state observed afterwards, restricted to paths finish owns (the diff old → new) whose index entry is the expected one; there is no whole-index fallback.
- **Ignored files are data.** A directory replaced by a file takes everything below it with it, ignored files included, so such a change is refused (`integrate_target_collision`) unless every entry below the directory is tracked. The same rule guards the inverse change (file → directory) and the rollback of both.
- **Commits are unsigned.** The finish commit is built with `commit-tree`, which does **not** consult `commit.gpgSign`: it is unsigned even in a repository that requires signing. Author and committer follow Git's normal identity rules, including `GIT_AUTHOR_*` and `GIT_COMMITTER_*`, on purpose.
- **Dry run** is read-only except that configured clean filters may run while the review snapshot stages files (accepted and documented, like the review snapshot); nothing else is written to the repository.

**Canonical refs.** Both refs are found by an exact, case-sensitive enumeration of `refs/heads/` (`for-each-ref`, not a revision lookup). The current branch is the first-level target of HEAD (see the threat model; a detached HEAD is `head_unavailable`); the base is `refs/heads/<base_branch>` and must be in that enumeration, else `base_not_local_branch` (a tag, a revision expression, a remote branch, a different letter case or an unknown name). The base and the branch object ids are **pinned** in `pre_flight` and re-checked immediately before each mutation. The one full base ref is used for the review check, the ancestry test, the gate's `{{base}}` and the integration. The review check additionally computes its merge base from the **pinned base object id**, not from a name resolved again. Every git call runs with `GIT_LITERAL_PATHSPECS=1`, so an ID such as `X*` is a file name, never a glob.

**Inert inspection.** Every git call runs with `core.fsmonitor=false`, `core.untrackedCache=false` and `core.hooksPath=<empty private dir>`, `status` additionally with `--no-optional-locks`, so inspecting the repository cannot run a program configured there or write to it. This is the helper the review snapshot uses. The repository is captured once in `pre_flight` and the capture is reused as the gate's "before" snapshot.

- **`pre_flight`** (read-only):
  - the header of `-m` is a Conventional Commit (lowercase type; a body must follow a blank line; repeated `-m` are joined by blank lines like `git commit`; `invalid_message`);
  - no line of the message starts with `<trailer>:` (case-insensitive, optional space before the colon, **leading whitespace included**): the trailer is added by kalibr and cannot be supplied (`trailer_in_message`);
  - `[gate]` is configured; `<ID>` is an open item and its file is in `HEAD`; `HEAD` is a branch; the base is a local branch; in `pr` mode the branch is not the base;
  - the unsupported features above (`unsupported_repository`);
  - **no operation in progress** (`rebase-merge`, `rebase-apply`, `MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`, `BISECT_LOG`, `sequencer`, located with `git rev-parse --git-path` so linked worktrees are right; `operation_in_progress`);
  - **strictly clean** (`status --porcelain=v2 --ignore-submodules=none`: no staged, unstaged, untracked or unmerged path, submodules included; ignored files do not count; `dirty_working_tree`), checked **before** the work item is loaded (a dirty tree is reported as such even when the item file is missing);
  - the base is an ancestor of `HEAD` (`behind_base`: finish never rebases for you) and no merge commit in `<base>..HEAD` (`merge_commits_in_branch`);
  - in `pr` mode the remote resolves (`branch.<name>.remote`, else `origin`) to exactly one push URL (see the threat model).
- **`gate`**: `run_gate` with `base = refs/heads/<base>`. Before and after, **even when the gate exits non-zero**, finish compares a full snapshot: every ref in every namespace (`for-each-ref`), HEAD (symref and object id), the index with its flags (`ls-files -s -v`), `status --porcelain=v2 --ignore-submodules=none`, operation markers, `worktree list --porcelain -z`, and a hash of the local and worktree configuration. Any difference is `gate_side_effects` and the message lists the categories (`refs changed`, `HEAD moved`, `the checked-out branch changed`, `the index changed`, `untracked files`, `configuration changed (local/worktree scope)`, `worktrees changed`, `operation markers changed`); a non-zero gate that also changed the repository is `gate_failed` with those side effects in the message. finish itself moved nothing, so there is nothing to roll back; the report keeps the gate output.
- **`review_check`**: `check_review_policy` against the same full base ref, run **after** the gate and immediately before the commit. There is no shortcut for an empty `required_on`: the review layer decides. Only `is_satisfied()` statuses pass; a review-layer error is `review_unavailable`. finish then re-checks that the base and branch still resolve to the pinned object ids (`ref_moved` otherwise) and that **the reviewed snapshot tree equals `HEAD^{tree}`** (the review judged the very candidate that will be committed; otherwise `review_unavailable`). Receipt identity uses the canonical base: `review record` and `review status` normalize `--base`/`base_branch` (an exact local branch name becomes `refs/heads/<name>`; anything else is used as given), so `review record` with its defaults is `approved` for finish.
- **`commit`**: built entirely with plumbing, no ref is moved. In a private temp index (`GIT_INDEX_FILE`, set after `scrub_git_env`): `read-tree HEAD`, `update-index --force-remove -- <item path>`, `write-tree`. finish asserts the item is in `HEAD`'s tree and that exactly one path differs (`D <item>`). The message is the validated header plus the optional body plus `\n\n<trailer>: <ID>\n`, written to a temp file; then `git -c i18n.commitEncoding=UTF-8 commit-tree <tree> -p <HEAD> -F <file>`. finish reads the raw commit back and verifies parent, tree, the **raw message bytes**, that `%(trailers:key=<trailer>,valueonly)` is exactly `[<ID>]` and that the header is unchanged. **Hooks are intentionally not run** (`pre-commit`, `commit-msg`, `post-commit`, `reference-transaction`, `post-checkout`, `post-merge`): the gate is the deterministic quality barrier, and a hook that can rewrite the message would break the trailer proof. The commit is unsigned (see the threat model).
- **`integrate`**:
  - Before any ref moves, finish re-reads and compares the worktree list and checks the base and branch object ids against the pins.
  - The refs move in one transaction (`update-ref --no-deref -z --stdin -m "kalibr finish <ID>"`), the feature branch alone or, in `merge` mode with another base, both branches together. Afterwards the refs are read back: each must be the direct ref finish wrote. Then `read-tree -m -u <old> <new>` (a two-way merge that removes the item from the index and the disk) runs in this worktree. **Delivery is then verified**: the item path must be absent from the working tree and the index tree must equal the new commit's tree in every affected worktree (`read-tree -u` only warns when it cannot unlink a file); otherwise `sync_failed` and a guarded rollback.
  - `merge`, base is the current branch: that move is the integration (`method: "current_branch"`).
  - `merge`, other branch: all refusals happen **before** any ref moves. If `refs/heads/<base>` is checked out in another worktree (matched on the full `branch refs/heads/<base>` of `worktree list --porcelain -z`), that worktree must be clean, have no operation in progress in its own git dir (including a **detached** worktree whose `rebase-merge/head-name` says it is rebasing the base), and the incoming tree must not collide with anything untracked or ignored there (`integrate_target_dirty`, `integrate_target_busy`, `integrate_target_collision`). The collision check uses `symlink_metadata` on every ancestor and path and refuses: replacing an untracked/ignored entry by a different type (file ↔ directory), a symlink anywhere in an incoming path's ancestry, and a case-alias (an existing entry that differs only by letter case, found by a case-insensitive `read_dir` comparison when the exact name is absent). Whether an existing entry is tracked comes from `ls-tree`. Holder checks fail closed: the holder's HEAD must be spelled exactly `refs/heads/<base>` (no letter-case alias, no symbolic HEAD), its index must carry no assume-unchanged or skip-worktree flag and sparse checkout must be off; a worktree path that cannot be resolved counts as *another* worktree. The collision check is fallible (a permission error is a refusal, not absence). The filesystem is **probed, never modelled**: every incoming path is walked component by component, the parent is listed and an entry with exactly those bytes is looked for; if there is none, `symlink_metadata` on the name decides. `NotFound` proves absence, any other error is a refusal, and a success means the filesystem resolved the name to a differently spelled entry (an alias: letter case, Unicode normalisation such as NFC/NFD `café`, final sigma `ς`/`σ`, Windows/NTFS case tables, anything else). Paths the filesystem treats as equivalent to an existing differently spelled entry are refused unless they are an ASCII-case rename of tracked content removed by the same change (the alias must be an ASCII-case spelling of a tracked entry that the change removes entirely, with nothing untracked or ignored below it); every other alias is `integrate_target_collision` naming the path. A case-only rename (`code` → `CODE`) passes; `folder/a` removed while `FOLDER/secret` is added passes only if `folder/secret` does not already exist untracked or ignored. The same check guards the inverse sync of a rollback, which stops with `rollback_failed` naming the path instead of writing over it. Then both refs move in the single transaction above and, if the base is checked out elsewhere, `git -C <worktree> read-tree -m -u <base_old> <new>` (`method: "worktree_sync"`; otherwise `"update_ref"`). A lost CAS is `ref_moved`, a lock or permission failure is `ref_update_failed`; they are told apart by re-reading the refs and the git stderr is kept. Because it is one transaction, neither of them can leave the feature branch moved alone. If the sync fails after the refs moved, both are rolled back.
  - `pr`: finish reads the remote (`ls-remote -- <url> <ref>`) before anything moves, then pushes to the **single resolved push URL** (not to the remote name) with the explicit refspec `<commit oid>:refs/heads/<b>` (the pinned object id, so whatever the local branch is made to point at meanwhile, only the finish commit can be published), `--no-follow-tags`, `-c push.followTags=false` and `--porcelain`. `-u` is not used (it would write tracking configuration; set it yourself), and because the push goes to a URL no remote-tracking ref is written. The moment the remote is known to have the commit, finish records it as **published** (before any fallible inspection). It then asserts that the feature branch is still the **direct** ref it moved (same object id), that no other local `refs/heads/*` changed, that HEAD of this worktree still names the feature branch and that its index is still the finish tree (`ref_moved` otherwise). The report keeps `data.commit`, and the hint says the commit is published and gives **no** command that would undo it locally. Local base is never touched and kalibr calls no forge API. If the push fails, finish asks the same URL again: unchanged or absent → the local commit is rolled back (`push_rejected`); it shows `<new>` → success; anything else → `push_outcome_unknown`, the local commit is kept and the hint says how to check. The `push_rejected` hint is *fetch, inspect the divergence, decide*. `git push --force-with-lease=<ref>:<oid> --no-follow-tags` is mentioned only as an explicit, user-made choice to replace the remote history; kalibr never forces and never claims a force is "safe". Credentials in a URL are redacted in every message.

**Dry run** executes `pre_flight` and `review_check` (plus the ancestry test inside `pre_flight`), reports `gate`, `commit` and `integrate` as `planned`, and creates no object, ref, reflog entry, index change or file. The review snapshot works in a private temp directory; it can refresh the modification time of an existing alternate object file, and configured clean filters may run (accepted, as in the review section).

**State after a failure.**

| Failure | State left behind |
| --- | --- |
| `pre_flight` | nothing was changed |
| `gate` (failed, error or `gate_side_effects`) | nothing of finish's; the gate's own effects are named |
| `review_check`, `commit` | nothing was changed; at most unreferenced objects exist |
| `integrate`, refused before any ref moves (`integrate_target_*`, `ref_moved` on a pin, a lock or a lost CAS in the transaction) | nothing was moved, so there is nothing to roll back and no rollback is claimed; `integrate` is `failed` and no commit is reported |
| `integrate`, `sync_failed` after the refs moved | the refs and the worktree are moved back and verified; `integrate` is `rolled_back` and no commit is reported |
| `integrate`, `push_rejected` | the local commit is rolled back and verified |
| `integrate`, `push_outcome_unknown` | the local commit is kept; `data.commit` names it |
| any rollback that cannot be verified, or a ref/worktree that someone else changed | `rollback_failed`; the message says what was restored and what was preserved; nothing is forced |

Hints are generated from the state finish observed *after* its rollback attempt, never from the plan: only differences that are still there produce a command, completed CAS steps are omitted, and every argument is shell-quoted. A repair command (CAS or path-scoped index reset) is generated only when the branch the worktree follows is verified to be the **direct** ref finish moved: if it became a symbolic ref or was moved by someone else, the worktree is never reset and the hint says to inspect it. When a commit is kept (`push_outcome_unknown`, or published), the undo commands are offered only when the feature ref and HEAD are verifiably still finish's, never for a published commit. The index repair is path-scoped (`git reset -q <old> -- <paths>`), so it never touches file contents.

**Exit code and envelope.** Exit `0` when `data.success` is `true`, `1` when a step failed. A step failure is still `ok: true` with `data.success = false`. `ok: false` (exit `1`, §4) is reserved for errors before the state machine can run: configuration, not a repository, not a worktree top-level, an OS temp directory inside the worktree. Usage errors keep exit `2`. In human mode the step table goes to stdout and `error:` / `hint:` lines to stderr.

```json
{
  "schema_version": 1,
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
    "recovery_hint": "fix what the gate reported (see the gate output), then re-run finish",
    "gate": { "command": "cargo test --workspace", "base": "refs/heads/main", "passed": false, "exit_code": 1, "duration_ms": 12, "stdout_tail": "", "stderr_tail": "...", "stdout_truncated": false, "stderr_truncated": false },
    "commit": null,
    "integration": null
  }
}
```

- `steps` always holds the five steps in pipeline order. `status` is `done`, `planned` (dry run), `failed`, `rolled_back` or `not_run`; `detail` is a string or `null`.
- `failed_step` is a `FinishStep` name or `null`.
- `reason` is `null` on success, else one of `invalid_message`, `trailer_in_message`, `gate_not_configured`, `work_item_unavailable`, `head_unavailable`, `base_not_local_branch`, `on_base_branch`, `unsupported_repository`, `operation_in_progress`, `dirty_working_tree`, `behind_base`, `merge_commits_in_branch`, `gate_failed`, `gate_error`, `gate_side_effects`, `review_not_satisfied`, `review_unavailable`, `commit_failed`, `remote_unavailable` (the remote could not be read before anything moved), `ref_moved`, `ref_update_failed`, `integrate_target_dirty`, `integrate_target_busy`, `integrate_target_collision`, `sync_failed`, `push_rejected`, `push_outcome_unknown`, `rollback_failed`, `git_error`. New reasons may be added; consumers must treat unknown values as a generic failure.
- `review_status` is the `ReviewStatus` seen by the review check (`null` if it did not run); `gate` is a `GateReport` once the gate ran; `commit` is the finish commit oid while a ref references it (success, `push_outcome_unknown`, and `rollback_failed` when a ref still points at it) and `null` otherwise: after a verified rollback, and after a `rollback_failed` in which no ref references the commit any more.
- `integration` is `null` unless `integrate` succeeded. Merge mode: `{ "base", "branch", "commit", "method": "current_branch" | "worktree_sync" | "update_ref", "previous_base": <oid> | null }`. PR mode: `{ "remote", "branch", "base", "commit" }`.

**What changed relative to `docs/work-items/CORE-ATOMIC-FINISH.md`, and why.** Cross-family reviews of the first implementations (which drove `rebase`, `commit` and `merge --ff-only` in live worktrees, then a first plumbing version) returned `block` with reproduced defects. These decisions supersede the work item where they differ:

- There is **no `Rebase` step**. A branch that is behind its base is refused (`behind_base`); rebase it yourself, re-run the gate and the review, then finish. Merge commits not on the base are refused. finish never rewrites history, so a receipt can never be invalidated by finish itself.
- The gate runs **before** the review check (the work item had it after), so the review verdict is read right before the commit. A missing review is therefore found only after a possibly long gate.
- "Clean" is strict: staged changes (including pending work-item edits) are refused; the work item allowed them to be included in the finish commit.
- The commit and the fast-forward are built with plumbing and moved by CAS; "fast-forward (or merge cleanly)" became "fast-forward by construction, never a merge".
- Dry run lists the ancestry test instead of a behind-count and shows the gate as `planned`.
- `-u` is no longer passed on push, and the rollback guarantee was reduced to what is verified (see the table above).

**Known limitations.** The gate is verified, not sandboxed (see the threat model). Hooks never run on the finish commit and it is never signed. Between the final snapshot and the CAS, a concurrent writer is detected (`ref_moved`) but concurrent edits to the working tree are not locked out. A rollback that fails (read-only directories, locks, a competing writer) is reported with commands derived from the observed state instead of being retried or forced. finish requires **Git 2.39 or newer** (`symbolic-ref --no-recurse`, `rev-parse --path-format`); older versions are refused as `unsupported_repository` and finish never falls back to a recursive HEAD resolution. Grafts, a feature branch held by two worktrees and an index with hidden changes are refused rather than emulated. The loss of a CAS race between the final pin re-check and `update-ref` has no deterministic test (the window is a few milliseconds); the rollback paths it triggers are covered through lock files and a competing writer injected by a remote `pre-receive` hook.

## 3. Work item format (`<work_items_dir>/<ID>.md`)

```markdown
+++
id = "CORE-WORK-ITEMS-PARSER"
title = "Parse work items, dependency graph and delivered Git trailers"
priority = "p0" # p0 | p1 | p2 | later | waiting
rank = 10
lane = "core"
depends_on = []
source = ["docs/architecture.md"]
+++

Free-form Markdown description, acceptance criteria, and objective metrics.
```

Rules:
- Filename stem must match `id` (`<ID>.md`).
- An item is `delivered` if any commit reachable from `HEAD` carries `<trailer>: <ID>` (file removed on delivery).
- An open item is `ready` when every ID in `depends_on` is delivered (not open and present in Git trailers, or absent from open items once delivered); otherwise `blocked`.

### JSON payloads: ready / board / show

All three use the `Envelope<T>` wire contract of §4 (`schema_version = 1`); `data` is:

- `kalibr ready --json` → `{ "items": [WorkItem, ...] }`: open items with `state = "ready"`, ordered by `(priority, rank, id)`.
- `kalibr board --json` → `{ "items": [WorkItem, ...], "delivered": [ID, ...], "cycles": [[ID, ...], ...] }`:
  - `items`: every open item (file present), ordered by `(priority, rank, id)`;
  - `delivered`: sorted IDs carried by `<trailer>: <ID>` trailers on commits reachable from `HEAD` (empty on an unborn `HEAD`);
  - `cycles`: dependency cycles among open items; each cycle and the list are sorted, a self-dependency is a cycle of one. Items in a cycle are `blocked`; cycles are reported, never a hard error.
- `kalibr show <ID> --json` → one `WorkItem`; it is an error envelope (`ok = false`) when the ID has no open file. An ID that has an open file is shown normally even if it also appears in `delivered` (a reopened item).

`WorkItem`:

```json
{
  "meta": { "id": "X", "title": "…", "priority": "p0", "rank": 10, "lane": "core", "depends_on": [], "source": [] },
  "body": "Markdown body without the frontmatter",
  "path": "docs/work-items/X.md",
  "state": "ready",
  "unmet_dependencies": []
}
```

- `path` is relative to the repository root and always uses `/` separators, on every platform; `state` is `"ready"` or `"blocked"` (`"delivered"` exists in the enum but is never produced for open files).
- A dependency is satisfied only if its ID is delivered via trailer **and** has no open file; a reopened item stays open and keeps its dependents blocked. Unknown dependency IDs are unmet. `unmet_dependencies` is sorted.
- Config constraints (enforced by `.delivery.toml` validation and again by `Board::load` for direct callers, as `InvalidConfig`): `trailer` must match `^[A-Za-z0-9][A-Za-z0-9-]*$` (it is interpolated into a `git log --format` trailer key); `work_items_dir` must be a non-empty relative path made only of normal components (no `..`, `.`, root or prefix, so it cannot escape the repository).
- Git handling: every `git` call runs as `git -C <repo>` via `git.rs` with repository-selection variables (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`, `GIT_CEILING_DIRECTORIES`, `GIT_NAMESPACE`, `GIT_PREFIX`, `GIT_SHALLOW_FILE`) and command-scoped config overrides (`GIT_CONFIG`, `GIT_CONFIG_COUNT`, `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_KEY_*`, `GIT_CONFIG_VALUE_*`) removed. `Board::load` first requires a Git repository (`Error::Git` otherwise). Only a genuinely unborn `HEAD` (symbolic ref to a missing branch) yields an empty delivered set; an unreadable `HEAD` commit (corrupt ref, missing object) is an error.
- Only `<work_items_dir>/*.md` is scanned (non-recursive). Filename stem ≠ `id`, duplicate IDs and malformed frontmatter are errors. A missing directory is an empty backlog (Git drops empty directories once the last item is delivered); a dangling symlink is a read error.

### Repository check (`kalibr check`)

`kalibr check [--json]` runs deterministic, read-only health and contract checks against a Git worktree top-level (`ensure_worktree_root`; a non-repository or subdirectory returns a top-level `Error::Git` / `ok: false` envelope). Every contract, backlog, and Git hygiene issue is reported as a structured finding so independent checks still execute.

- **`--json` mode**: emits `Envelope<CheckReport>` with `ok: true` even when `data.errors > 0` (`data.ok` is `data.errors == 0`).
- **Human mode**: prints one line per finding (`error|warn <code> <subject>: <message> (hint: <fix_hint>)`) followed by a summary line.
- **Exit code**: `0` when `errors == 0` (warnings allowed); `1` when `errors > 0` or on a top-level Git error.

```json
{
  "schema_version": 1,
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
- `work_items_dir_missing` (`warn`): `work_items_dir` does not exist (valid empty backlog; Git drops empty directories once every item is delivered).
- `backlog_invalid` (`error`): `Board::load_with_top_level` failed (`message` carries the error); backlog lints are skipped.
- `dependency_dangling` (`error`, or `warn` in a shallow clone): a `depends_on` ID is neither an open work item nor present in delivered Git trailers. In a shallow repository (`git rev-parse --is-shallow-repository` is `true`), delivery history is incomplete so unresolved dependencies are downgraded to `warn`.
- `history_shallow` (`warn`): emitted once alongside downgraded `dependency_dangling` warnings when the repository is a shallow clone (`fix_hint`: `git fetch --unshallow`).
- `dependency_cycle` (`error`): one finding per cycle in `Board.cycles`.
- `item_reopened` (`warn`): an open work item whose ID also appears in delivered Git trailers.
- `item_body_empty` (`warn`): an open work item whose Markdown body is empty (skips `item_missing_acceptance` for that item).
- `item_missing_acceptance` (`warn`): an open work item with a non-empty body and no Markdown heading line matching `acceptance criteria` (case-insensitive, ignoring fenced code blocks).
- `branch_delivered` (`warn`): a local branch other than `base_branch` and the current branch that is merged into `base_branch` and whose tip commit carries a `<trailer>: <ID>` trailer (`fix_hint`: `git branch -d <name>`, POSIX single-quoted when needed).
- `worktree_delivered` (`warn`): a non-prunable linked worktree (excluding the current worktree) checked out on such a branch (`fix_hint`: `git worktree remove <path>`, POSIX single-quoted when needed).

## 4. JSON wire contract (`--json`)

Every CLI command invoked with `--json` prints a single JSON object:

```json
{
  "schema_version": 1,
  "ok": true,
  "data": { }
}
```

On error, exit code is non-zero and stdout receives:

```json
{
  "schema_version": 1,
  "ok": false,
  "error": "human-readable message"
}
```

Exit codes under `--json`:

- Command-line usage errors (unknown flag, missing argument, ...) also emit this `ok: false` envelope on stdout, with the parser message (no ANSI styling, trimmed) as `error`, and exit `2`. `--json` is recognised among the raw arguments before a literal `--`. `--help` and `--version` are unchanged (normal output, exit `0`). Without `--json`, the parser diagnostic goes to stderr with exit `2`.
- If writing to stdout fails (closed pipe, full disk, ...), the envelope cannot be delivered: kalibr writes one diagnostic line to stderr and exits `1`, overriding any other exit code (including a gate's own). Stdout may then be empty or contain a truncated envelope.

Because a gate can itself exit `2`, consumers must not infer a usage error from the exit code alone: parse stdout as one complete envelope first and branch on `ok` (for `gate`, success is `data.passed`); only when stdout is empty or not a complete JSON object, read stderr.

## 5. Non-goals

- Not a coding agent or LLM proxy.
- Not a terminal multiplexer or desktop IDE.
- No pre-tool-call sandboxing / bash allowlists (isolation belongs to OS/worktrees; quality belongs to deterministic gates and cross-review).
- No parsing of provider-private transcript logs.
