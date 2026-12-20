# Paseo adapter (`adapters/paseo`)

Implemented by work item `ADAPTER-PASEO-PLUGIN`. The agent implements **without committing**; the host (this plugin) runs `kalibr finish`.

## Step 0: what the Paseo plugin SDK supports

Checked against **`@getpaseo/plugin` 0.21.2** (CLI/daemon 0.21.2, installed with `paseo plugin init`; types read in `node_modules/@getpaseo/plugin/dist/**.d.ts`, contract read in the Paseo plugin docs `reference` and `hooks` pages).

| Need | Supported? | Contribution used | Evidence |
| --- | --- | --- | --- |
| (a) Workspace header button | Yes, but per workspace: `addHeaderButton({ id, workspaceId, button })` needs a workspace ID, so a button on every workspace means enumerating workspaces and registering/removing buttons as they come and go. | **Not used** (see below) | `dist/client/buttons.d.ts`, `contracts.d.ts` (`addHeaderButton`) |
| (a) Command / slash command | Yes, global to the app | `addCommandCenterItem` (`context: "workspace"`), `addSlashCommand` (`/kalibr-finish`) | `dist/client/contracts.d.ts` |
| (a) Panel to host the flow | Yes | `addWorkspacePanel` (tab beside agents and files) | `dist/client/contracts.d.ts` |
| (b) MCP server for workspace agents | Yes, launch-only, per agent open | `agent.open.before` hook returning `mcpServers` (`stdio` entries allowed) | `dist/server/lifecycle.d.ts` (`PluginSessionOpenRequest.mcpServers`, `capabilities.mcpServers`), `McpStdioServerConfig` in `@getpaseo/protocol` |
| (b) Plugin-defined agent tools | Yes (`defineAgentTool`) | **Not used**: `kalibr mcp` already is the tool surface; wrapping it would duplicate it | `dist/server/agent-tools.d.ts` |
| (c) Agent system-prompt instructions | Yes, launch-only | `agent.open.before` hook returning `appendSystemPrompt` (when `capabilities.appendSystemPrompt`) | `dist/server/lifecycle.d.ts` |
| (d) Run a host-side command | Yes, daemon side only | `spawnProcess`, `terminateProcess` (and `execCommand`) from `@getpaseo/plugin/server`, called by RPC handlers (`defineRpc` + `server.handle`); the client calls it with `useRpc` | `dist/server/process.d.ts`, `dist/server/contracts.d.ts` |
| (d) Confirmation / preview UI | No dedicated dialog API. A workspace panel with its own preview and confirm buttons is the supported way | `addWorkspacePanel` + React Native primitives | `dist/client/contracts.d.ts` |

Not used on purpose:

- **Header button.** Supported, but per workspace; it would need workspace enumeration and a per-workspace "is this a kalibr repository?" probe, which is more machinery than this lot warrants. The Command Center item and the slash command open the same panel. A header button is a follow-up if wanted.
- **No conditional Command Center item or slash command.** Declined: in `@getpaseo/plugin` 0.21.2 (`dist/client/contracts.d.ts`), `PluginCommandCenterItemContribution` and `PluginClientSlashCommandContribution` have no `workspaceId`, `visible`, or predicate — they are global to the app. `addHeaderButton` is per workspace and would still need workspace enumeration and per-workspace probing, which remains more machinery than warranted. In a repository without `.delivery.toml`, the panel says kalibr is unavailable and nothing else happens; agents get nothing (hooks are inert).

## What the plugin does

- **Finish panel** (`client/finish-panel.tsx`, opened by Command Center "kalibr: Finish work item" or `/kalibr-finish`):
  1. `kalibr.context` RPC: runs `kalibr config --json` (availability) and `kalibr ready --json` (picker) in the workspace directory, and reads the work item from the workspace metadata (`kalibr.workItem`, else `workItem`).
  2. The user picks the work item (the metadata one is pre-selected) and types the Conventional Commit message.
  3. **Preview**: `kalibr finish --dry-run --json -m <message> -- <ID>`: shows the five steps, the review status and `commit_paths`; a refusal shows `reason`, `message` and `recovery_hint`.
  4. **Deliver**: `kalibr finish --json -m <message> -- <ID>`. It is enabled only for the exact (item, message) that was just previewed successfully: any edit, another item or a refused preview disables it. Inputs and buttons are locked while a run is in flight, and a synchronous ref guard (`startingRef`) blocks a same-frame double click before React re-renders. Once a real run settles, the panel reloads `kalibr.context` so a delivered item is removed from the list and deselected (even if workspace metadata still names it); a refused run keeps the item and message for retry.
- **Finish runs are daemon-side jobs.** The real run executes the repository gate, which can take minutes (the dry run skips the gate and shares the same path). Plugin RPCs have a deadline well under that (60 s in `@getpaseo/client` 0.21.2, 30 s observed on the daemon side during review), so nothing here depends on the exact value: `kalibr.finish.start` returns at once with a `runId` (or refuses when a run is already in flight for that workspace, so a double submit cannot start a second `kalibr finish`), and the panel polls `kalibr.finish.status` every second until the run settles. `defaultExec` (`server/kalibr.ts`) runs commands via `spawnProcess` and escalates `SIGTERM` timeouts (30 min for `finish`) to `SIGKILL` via `terminateProcess` after a 5 s grace (`FINISH_KILL_GRACE_MS`), so a child ignoring `SIGTERM` still settles the job. The job state (`server/jobs.ts`) is one in-memory entry per workspace, the last run kept until the next start, never persisted. A plugin reload forgets it while a `kalibr finish` already running keeps running; the panel then says it lost track and to check `git log`. A reopened panel restores the last daemon status whatever its kind (`restoreStatus` in `client/flow.ts`): an in-flight run, a completed preview (kept deliverable if ready), a delivery report, or a stored report-less failure. A response for any run other than the one the panel started is ignored (`client/flow.ts`).
- **Agents** (`server/agent-open.ts`, `agent.open.before`): for non-background, non-history opens that the host gives tools (`capabilities.tools`, false when the provider's `paseoTools.enabled` is false) and whose `cwd` passes `kalibr config --json`, adds the MCP server `kalibr-paseo-plugin` (`kalibr mcp --repo <cwd>`) and appends the workflow text the binary serves to the system prompt, each only if the provider's `capabilities` accept it.
  - **Probe deadline.** The probe's exec uses a 5 s timeout with `SIGKILL` (the default `SIGTERM` can be ignored) and an `AbortSignal`, and the whole hook work is raced against an independent 5.5 s timer that resolves to "change nothing", so neither a child ignoring signals nor a hung exec call can reach Paseo's 30 s hook limit.
  - **MCP name collision.** Paseo 0.21.2 gives a plugin an empty `mcpServers` map and fails the open if an injected name collides with a server the user saved. I checked whether the SDK exposes the saved or merged servers (`PluginHookContext` is only `{ paseo, signal }`; the agent snapshot and handle in `@getpaseo/client` carry no MCP configuration) and it does not, so the collision cannot be detected. Mitigation: the server is named `kalibr-paseo-plugin`, which a user is unlikely to have saved. **Residual risk:** a user who saved an MCP server under exactly that name has agent opens fail. **Opt-out:** set `KALIBR_PASEO_NO_MCP=1` in the daemon's environment to inject only the system-prompt section.
- **Workflow text.** The plugin keeps no copy: the text it appends to the system prompt is `data.workflow` of the `kalibr config --json` probe it already runs (the same text as MCP `instructions` and `kalibr init --agents`). A binary whose accepted schema-v2 envelope carries no `data.workflow` gets the MCP server only; a 0.2.x binary answers schema v1, is rejected before the workflow is read, and gets nothing (no fallback prompt). `server/agent-open.test.ts` and `server/kalibr.test.ts` cover the injection and the probe.
- **Safety.** Every hook and RPC handler wraps its body in `try/catch` and returns "nothing" (hooks) or an error payload (RPCs); a missing binary, a missing `.delivery.toml`, bad JSON or a timeout makes the plugin inert. All state is `Envelope<T>` JSON (`schema_version = 2`); no TOML, work item, Git or receipt is parsed in TypeScript. An envelope with `ok: true` but no `data` object is not accepted as kalibr's, and a finish report whose `work_item` or `dry_run` differs from the request is rejected as unexpected.
- **Binary location.** `kalibr` is resolved on the daemon's PATH; set `KALIBR_BIN` in the daemon's environment to override (GUI-launched daemons often lack `~/.cargo/bin`).

## Layout

```
paseo-plugin.json   manifest (requires Paseo >= 0.21.2)
index.server.ts     registers the hook and the two RPCs, wrapped in try/catch
index.client.tsx    registers the panel, the Command Center item and the slash command
shared/contracts.ts Zod contracts of the RPCs (copies of the finish/ready JSON keys)
server/jobs.ts      in-memory finish job per workspace (start / status)
server/kalibr.ts    the only code that runs `kalibr`; envelope parsing; RPC logic
server/agent-open.ts  MCP server + workflow text for agents
client/finish-panel.tsx  the flow UI (React Native primitives only)
client/flow.ts      pure panel decisions (preview/deliver gating, run matching)
server/*.test.ts, client/*.test.ts  unit tests (`node --test`, no extra tooling)
```

## Develop

```sh
cd adapters/paseo
npm install        # node_modules/ and package-lock.json are git-ignored
npm run typecheck  # tsc --noEmit
npm test           # node --test (Node >= 22.18 strips types natively)
```

## Smoke result (2026-12-14, Paseo 0.21.2, kalibr 0.1.0-rc.3, macOS)

Verified against a local daemon with the plugin installed from this directory:

- The plugin loads and stays `running` with no error in its logs.
- In a kalibr repository, a Claude agent opens with the workflow section in its system prompt and the 8 `kalibr-paseo-plugin` MCP tools, reads the item through them, implements it and does not commit.
- In a repository without `.delivery.toml`, an agent opens normally with neither.
- Finish panel: Preview without a review shows the `review_not_satisfied` refusal with its hint and keeps Deliver disabled; after `kalibr review record`, Preview then Deliver produces one commit with the trailer and the item removal.

Not exercised: a gate longer than the RPC deadline, a double click on Deliver, a compact (phone) layout, providers other than Claude, and the `KALIBR_BIN` / `KALIBR_PASEO_NO_MCP` overrides inside a real daemon.

The panel prints the repository it acts on (`Repository: <dir>`), preselects the workspace's item or the only ready one, and says why Preview is disabled.

## Manual smoke test (owner)

Use a scratch repository, not this one. Do it with a daemon you can afford to reload.

1. `kalibr init` in a scratch Git repo with a `[gate]` (for example `command = "true"`), commit, create a feature branch and `kalibr new DEMO-1 --title Demo`; commit the item.
2. Make sure the daemon sees `kalibr` (`which kalibr`, or set `KALIBR_BIN`).
3. `paseo plugin add /path/to/kalibr/adapters/paseo`, then `paseo plugin ls` (expect `kalibr` `running`) and `paseo plugin logs kalibr`.
4. Open a workspace on the scratch repo and start an agent. Expected: it knows the delivery workflow and has the `kalibr-paseo-plugin` MCP tools (`list_ready_items`, `finish_item`, ...). Ask it to implement `DEMO-1` without committing.
5. Command Center (Cmd+K) → "kalibr: Finish work item" (or `/kalibr-finish`). Expected: panel lists `DEMO-1`; enter `feat(demo): add demo`; **Preview**. While `kalibr review status` still asks for a review: refusal `review_not_satisfied` with its hint; otherwise a ready plan with `commit_paths`.
6. After `kalibr review record ...`, preview again, then **Deliver**: one commit with trailer `Work-Item: DEMO-1` (`git log -1`), work item file removed.
7. **To verify by hand (polish & unexercised paths):**
   - **Post-delivery context reload:** with `DEMO-1` and `DEMO-2` ready and the panel open, deliver `DEMO-1`. Expected: once settled, `DEMO-1` is no longer listed or selected, and `DEMO-2` is preselected.
   - **Reopened panel (preview & report-less failure):** run **Preview**, close and reopen the panel (expected: preview report, item and message remain visible and **Deliver** stays enabled); trigger a report-less failure (e.g. dirty worktree refusal `ok: false`), close and reopen the panel (expected: stored error and inputs remain visible).
   - **Gate longer than RPC deadline:** set `[gate] command = "sleep 75"` in `.delivery.toml`, preview, then **Deliver**. Expected: panel keeps polling past 60 s and settles with the commit.
   - **Double click on Deliver:** preview a ready item, then click **Deliver** twice quickly. Expected: only one `kalibr finish` run starts, and no `"already in progress"` error appears.
   - **Edit after preview:** edit the commit message after a ready preview. Expected: **Deliver** disables and notes that inputs changed.
   - **Compact layout:** open the panel in Paseo's compact/phone layout (or narrow drawer). Expected: `Repository:`, paths, SHA and hints wrap without horizontal clipping; buttons tap cleanly with the keyboard open.
   - **Codex and Gemini agents:** open one Codex agent and one Gemini agent in a kalibr scratch repo. Expected: each receives the `kalibr-paseo-plugin` MCP tools and/or workflow prompt section per its provider capabilities.
   - **`KALIBR_BIN` override:** restart the daemon with `kalibr` removed from `PATH` and `KALIBR_BIN=/path/to/kalibr` (expected: agents and Finish panel work); then restart with `KALIBR_BIN=/nonexistent` (expected: panel says unavailable; agents open normally with neither MCP nor prompt).
   - **`KALIBR_PASEO_NO_MCP=1`:** restart the daemon with `KALIBR_PASEO_NO_MCP=1` and open an agent in a kalibr repo. Expected: workflow instructions are appended, without the `kalibr-paseo-plugin` MCP server.
   - **Non-kalibr repo:** open an agent and the panel in a repo without `.delivery.toml`. Expected: agent opens normally; panel says unavailable.
