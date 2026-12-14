import type { PluginSessionOpenRequest } from "@getpaseo/plugin/server";

/**
 * Name of the MCP server this plugin injects. Paseo 0.21.2 hands a plugin an empty `mcpServers`
 * map and fails the whole open when an injected name collides with a server the user saved, and
 * no SDK surface (hook context, `paseo.*`) shows the saved servers, so a collision cannot be
 * detected. The name is therefore one nobody plausibly saved; `KALIBR_PASEO_NO_MCP=1` on the
 * daemon turns the injection off.
 */
export const MCP_SERVER_NAME = "kalibr-paseo-plugin";

/** `KALIBR_PASEO_NO_MCP=1` (daemon environment): inject only the system-prompt section. */
export function mcpInjectionEnabled(env: NodeJS.ProcessEnv = process.env): boolean {
  return env.KALIBR_PASEO_NO_MCP?.trim() !== "1";
}

/**
 * Hard ceiling for the whole `agent.open.before` work. Paseo fails an open at 30 s; the probe's own
 * exec timeout (5 s, SIGKILL) plus margin stays far below it, and this timer holds even when the
 * child or the exec call never settles.
 */
export const OPEN_DEADLINE_MS = 5_500;

/**
 * The workflow section `kalibr init --agents` writes into AGENTS.md, without its HTML markers.
 * No kalibr command prints it, so this is the plugin's one copy: `agent-open.test.ts` fails when
 * it drifts from `kalibr_agents_section()` in crates/core/src/config.rs.
 */
export const WORKFLOW_SECTION = [
  "## Delivery workflow (kalibr)",
  "",
  "- Pick work with `kalibr ready` and read its spec with `kalibr show <ID>`.",
  "- Implement on a branch and do NOT commit.",
  "- Run `kalibr gate` until it passes.",
  "- Get a review from another model family and record it with `kalibr review record`.",
  '- Delivery is done by the host with `kalibr finish <ID> -m "<conventional commit>"` (one commit; never commit or merge by hand).',
].join("\n");

export type OpenResult = Omit<PluginSessionOpenRequest, "metadata" | "background" | "capabilities"> &
  Partial<Pick<PluginSessionOpenRequest, "metadata" | "background" | "capabilities">>;

export interface OpenOptions {
  bin: string;
  injectMcp: boolean;
  /** Overridable for tests; production uses `OPEN_DEADLINE_MS`. */
  deadlineMs?: number;
}

/**
 * Adds the kalibr MCP server and the workflow instructions to an agent that is about to open.
 * Returns `undefined` (change nothing) for helpers, history reads, providers that accept neither,
 * repositories the probe rejects, and when the probe misses its deadline. Never throws and never
 * waits longer than the deadline: a failing or hanging probe means "not kalibr".
 */
export async function withKalibr(
  request: PluginSessionOpenRequest,
  options: OpenOptions,
  isKalibrRepo: (cwd: string, signal: AbortSignal) => Promise<boolean>,
): Promise<OpenResult | undefined> {
  const abort = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    if (request.background || request.purpose === "history") return undefined;
    const canMcp = request.capabilities.mcpServers && options.injectMcp;
    const canPrompt = request.capabilities.appendSystemPrompt;
    if (!canMcp && !canPrompt) return undefined;

    const deadline = new Promise<false>((resolve) => {
      timer = setTimeout(() => {
        abort.abort();
        resolve(false);
      }, options.deadlineMs ?? OPEN_DEADLINE_MS);
    });
    if (!(await Promise.race([isKalibrRepo(request.cwd, abort.signal), deadline]))) return undefined;

    const result: OpenResult = { ...request };
    if (canMcp && !(MCP_SERVER_NAME in request.mcpServers)) {
      result.mcpServers = {
        ...request.mcpServers,
        [MCP_SERVER_NAME]: { type: "stdio", command: options.bin, args: ["mcp", "--repo", request.cwd] },
      };
    }
    const prompts = request.appendSystemPrompt ?? [];
    if (canPrompt && !prompts.includes(WORKFLOW_SECTION)) {
      result.appendSystemPrompt = [...prompts, WORKFLOW_SECTION];
    }
    return result;
  } catch {
    return undefined;
  } finally {
    clearTimeout(timer);
  }
}
