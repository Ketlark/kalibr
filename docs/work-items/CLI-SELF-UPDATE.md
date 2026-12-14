+++
id = "CLI-SELF-UPDATE"
title = "`kalibr self-update` and a consent-based update notice"
priority = "p1"
rank = 40
lane = "cli"
depends_on = ["REL-DIST"]
source = ["docs/architecture.md §Distribution", "V1 plan (Neon + Astra advisory, 2026-12-14)"]
+++

Users installed through the release installers need a way to update, and to be told an update exists, without kalibr ever updating silently and without any HTTP crate in the workspace.

## Scope
- **`kalibr self-update [--check]`**:
  - latest version: `git ls-remote --tags --refs <repository URL>` through the `git/` kernel, with `GIT_TERMINAL_PROMPT=0` and a short timeout; parse `vX.Y.Z[-pre]` tags with a small hand-written semver comparison (pure, unit-tested). Stable builds ignore prerelease tags.
  - `--check` only reports (`--json` supported: current version, latest version, `update_available`, install method).
  - without `--check`: when the cargo-dist updater binary sits next to the running executable, run it and report the result; otherwise (for example a `cargo install` build) print the exact command to update and change nothing. Follow the limitations recorded by `REL-DIST` in `docs/architecture.md` (for example Windows).
- **Update notice**, after a successful command only: human mode, stdin and stderr both terminals, not `--json`, not `kalibr mcp`, not when `CI` is set, at most once per 24 h. It prints the available version on stderr and asks `[y/N]`; `y` runs the same code path as `self-update`. Consent is asked **every time**; only the last-check timestamp is stored (user config dir: `$XDG_CONFIG_HOME/kalibr` or `~/.config/kalibr`, `%APPDATA%\kalibr` on Windows; no new crate). `KALIBR_NO_UPDATE_CHECK=1` disables the check.
- A failed or slow check (offline, timeout, unreadable state file) is silent and never changes the exit code of the command that ran.

## Non-goals
- No HTTP/TLS crate, no in-process binary replacement, no background process, no automatic install.
- No telemetry.

## Acceptance criteria
- Pure unit matrices: tag parsing and version ordering (including prereleases), notice eligibility (TTY, CI, `--json`, opt-out, 24 h window with an injected clock).
- CLI tests: `self-update --check --json` envelope shape against a local bare repository used as the tag source (injected URL seam, no network in tests); no notice in `--json` or non-TTY runs.
- The `REL-DIST` verification workflow exercises `kalibr self-update` between two published versions on each OS where the updater is supported.
- `docs/architecture.md` documents the contract; `kalibr-core` gains no network-specific code beyond the generic git runner; the dependency guard is unchanged.
