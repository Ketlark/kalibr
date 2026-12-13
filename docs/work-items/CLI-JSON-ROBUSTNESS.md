+++
id = "CLI-JSON-ROBUSTNESS"
title = "Guarantee the JSON contract on usage errors and stdout write failures"
priority = "p1"
rank = 35
lane = "cli"
depends_on = []
source = ["docs/architecture.md §4", "README.md (Exit codes)"]
+++

Close the two known gaps in the `--json` wire contract so adapters and agents can always rely on exit status plus a single envelope.

## Problems
1. **Usage errors bypass the envelope.** `kalibr --json show` (missing argument) or `kalibr --json gate --base --json` exits `2` with a clap diagnostic on stderr and nothing on stdout.
2. **Stdout write failures are silent.** Every handler discards `write_json` / `write_line` results (`let _ = ...`). With a closed stdout pipe, a command can exit `0` without delivering its envelope.

## Design (keep the blast radius in `crates/cli/src/output.rs` and `main()`)
- Parse with `Cli::try_parse()`. On error:
  - `DisplayHelp` / `DisplayVersion` (and `DisplayHelpOnMissingArgumentOrSubcommand`) keep clap's normal behaviour and exit code;
  - any other error, when `--json` appears among the raw arguments (`std::env::args_os()` before a literal `--`), writes `Envelope::err(<clap message rendered without ANSI styling, trimmed>)` to stdout and exits `2`;
  - otherwise, clap's default rendering on stderr and exit `2` (unchanged).
- `output.rs` records the first write failure in a process-wide `AtomicBool` (no `unsafe`, no global mutable state beyond that flag) while keeping the existing `io::Result` signatures, so existing and in-flight handlers are covered without changing their code. After `run` returns, `main` checks the flag: on failure it writes one diagnostic line to stderr (ignoring errors) and exits `1`, overriding a success or gate exit code.
- Treat `ErrorKind::BrokenPipe` like any other write failure (exit `1`), never panic.

## Acceptance criteria
- `kalibr --json show` and `kalibr --json gate --base` emit exactly one `ok: false` envelope with `schema_version = 1` and exit `2`; `kalibr --help` / `--version` are unchanged.
- A successful `--json` command whose stdout is closed (spawn the binary with stdout piped and drop the read end before it writes) exits non-zero with a stderr diagnostic.
- `docs/architecture.md` §4 and the README "Exit codes" table document exit `2` with an envelope under `--json`.
- CLI integration tests cover both problems; `cargo test --workspace` stays under 10 seconds.
