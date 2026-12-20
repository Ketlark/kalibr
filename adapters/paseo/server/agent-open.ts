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

export type OpenResult = Omit<PluginSessionOpenRequest, "metadata" | "background" | "capabilities"> &
  Partial<Pick<PluginSessionOpenRequest, "metadata" | "background" | "capabilities">>;

export interface OpenOptions {
  bin: string;
  injectMcp: boolean;
  /** Overridable for tests; production uses `OPEN_DEADLINE_MS`. */
  deadlineMs?: number;
}

/** What the probe learned in a kalibr repository: the workflow text `kalibr config --json` served. */
export interface KalibrProbe {
  workflow: string | null;
}

/**
 * Adds the kalibr MCP server and the workflow text the binary serves to an agent that is about to open.
 * Returns `undefined` (change nothing) for helpers, history reads, agents the host gives no tools,
 * providers that accept neither, repositories the probe rejects, and when the probe misses its
 * deadline. Never throws and never waits longer than the deadline: a failing or hanging probe means
 * "not kalibr".
 *
 * Both injections are host tooling: they tell an agent to run the gate, record reviews and deliver.
 * Whether an agent gets host tooling is the host's decision, which Paseo states as
 * `capabilities.tools` (false when the provider's `paseoTools.enabled` is false, as for workers that
 * only implement), so a tool-less agent gets neither.
 */
export async function withKalibr(
  request: PluginSessionOpenRequest,
  options: OpenOptions,
  probe: (cwd: string, signal: AbortSignal) => Promise<KalibrProbe | null>,
): Promise<OpenResult | undefined> {
  const abort = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    if (request.background || request.purpose === "history" || !request.capabilities.tools) return undefined;
    const canMcp = request.capabilities.mcpServers && options.injectMcp;
    const canPrompt = request.capabilities.appendSystemPrompt;
    if (!canMcp && !canPrompt) return undefined;

    const deadline = new Promise<null>((resolve) => {
      timer = setTimeout(() => {
        abort.abort();
        resolve(null);
      }, options.deadlineMs ?? OPEN_DEADLINE_MS);
    });
    const found = await Promise.race([probe(request.cwd, abort.signal), deadline]);
    if (!found) return undefined;

    const result: OpenResult = { ...request };
    if (canMcp && !(MCP_SERVER_NAME in request.mcpServers)) {
      result.mcpServers = {
        ...request.mcpServers,
        [MCP_SERVER_NAME]: { type: "stdio", command: options.bin, args: ["mcp", "--repo", request.cwd] },
      };
    }
    const prompts = request.appendSystemPrompt ?? [];
    if (canPrompt && found.workflow !== null && !prompts.includes(found.workflow)) {
      result.appendSystemPrompt = [...prompts, found.workflow];
    }
    return result;
  } catch {
    return undefined;
  } finally {
    clearTimeout(timer);
  }
}
