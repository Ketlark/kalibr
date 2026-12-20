Thin adapter for kalibr, a Git-native delivery engine. The plugin never reads the repository: every fact comes from `kalibr ... --json`.

## What it does

- Adds a Finish panel to workspaces (Command Center item "kalibr: Finish work item" and the `/kalibr-finish` slash command). It runs `kalibr finish --dry-run`, shows the steps, the review status and the paths of the delivery commit, asks for a Conventional Commit message, then runs `kalibr finish` on confirmation and shows the step report or the refusal reason and recovery hint.
- For agents the host gives tools (`capabilities.tools`; Paseo sets it false when the provider's `paseoTools.enabled` is false) opened in a repository that kalibr accepts (`kalibr config --json` succeeds), adds the `kalibr mcp` server (named `kalibr-paseo-plugin`; set `KALIBR_PASEO_NO_MCP=1` on the daemon to skip it) and the delivery-workflow text the binary serves (`kalibr config --json`, `data.workflow`) to the agent's launch instructions.
- Does nothing, and never throws, when the `kalibr` binary or `.delivery.toml` is missing.

## Setup

- The `kalibr` binary must be on the daemon's PATH, or its path set in the `KALIBR_BIN` environment variable of the daemon.
- Optional: store the work item of a workspace in its metadata under `kalibr.workItem`; otherwise the panel offers the output of `kalibr ready`.

## Data and limits

- Runs `kalibr` on the daemon machine, in the workspace directory. No network access, no accounts, no tokens.
- A real `finish` executes the repository's configured quality gate, which can take minutes (the dry run skips it). The daemon runs it as a background job that the panel polls; one run per workspace at a time, kept in memory only, with a 30 minute limit (`SIGTERM`, escalating to `SIGKILL` after 5 s).
