+++
id = "ADAPTER-PASEO-PLUGIN"
title = "Minimal Paseo plugin: host-owned Finish, kalibr tools and instructions for agents"
priority = "p1"
rank = 45
lane = "adapter"
depends_on = ["CORE-FINISH-SINGLE-COMMIT", "CLI-MCP-SERVER"]
source = ["adapters/paseo/README.md", "V1 plan (Neon + Astra advisory, 2026-12-14)"]
+++

Agents follow a delivery workflow unreliably when it lives in a skill they may not load. The reliable design is that **the host owns delivery**: the agent implements without committing, and a deterministic Paseo action runs `kalibr finish`. Build the thin plugin under `adapters/paseo/` that does exactly that.

## Step 0 (before any code)
Verify against the installed Paseo plugin SDK and its documentation which contributions actually exist for: a workspace header button or command, registering an MCP server (or tools) for workspace agents, and adding instructions to agents' system prompts. Record what is and is not supported at the top of `adapters/paseo/README.md`. Anything unsupported is dropped from this lot, not emulated.

## Scope (each item only if step 0 confirms the capability)
- **Finish action** (workspace header button or command): shows the `kalibr finish <ID> --dry-run --json` preview (steps, review status, `commit_paths`), asks for the commit message, then runs `kalibr finish --json` and renders the step report and recovery hint. The work-item ID comes from workspace metadata or a picker fed by `kalibr ready --json`.
- **Agent tools**: register `kalibr mcp` as an MCP server for agents of workspaces whose repository has a `.delivery.toml`.
- **Agent instructions**: add the short workflow section (same text as `kalibr init --agents`) to the system prompt of those agents.
- Every hook is inert when `.delivery.toml` or the `kalibr` binary is missing and **never throws**: a failing plugin must not block opening an agent.

## Non-goals
- Never parse `.delivery.toml`, work-item files, Git history or review receipts in TypeScript: all state and actions come from `kalibr … --json`.
- No board panel, work-item attachment source or stats screen in this lot (follow-up once the ledger exists).
- No local cache database or polling daemon.

## Acceptance criteria
- Installable with `paseo plugin add /path/to/kalibr/adapters/paseo`; typechecks cleanly.
- Smoke-verified against the local Paseo daemon: in a scratch repository, an agent implements a work item without committing, the Finish action delivers it as one commit, and a missing review is shown as a refusal with its hint.
- In a repository without `.delivery.toml`, agents open normally and the plugin contributes nothing.
