import type { PluginHandlerContext, PluginServerContext } from "@getpaseo/plugin/server";
import { mcpInjectionEnabled, withKalibr } from "./server/agent-open";
import { createFinishJobs } from "./server/jobs";
import {
  type Deps,
  defaultExec,
  isKalibrRepo,
  kalibrBin,
  loadContext,
  runFinish,
} from "./server/kalibr";
import { contextRpc, finishStartRpc, finishStatusRpc } from "./shared/contracts";

export default function contribute(server: PluginServerContext) {
  try {
    // Agents: inert (returns undefined) unless `kalibr config --json` succeeds in the agent's cwd.
    server.addHook("agent.open.before", async ({ request }) => {
      try {
        return await withKalibr(
          request,
          { bin: kalibrBin(), injectMcp: mcpInjectionEnabled() },
          async (cwd, signal) => {
            const probe = await isKalibrRepo(defaultExec, cwd, signal);
            return probe.ok ? { workflow: probe.workflow } : null;
          },
        );
      } catch {
        return undefined;
      }
    });

    // Finish action: the panel asks the daemon, which runs kalibr in the workspace directory.
    const handlerDeps = (paseo: PluginHandlerContext["paseo"]): Deps => ({
      exec: defaultExec,
      async workspace(workspaceId) {
        const handle = paseo.workspaces.ref(workspaceId);
        await handle.refresh();
        return handle.directory === null ? null : { directory: handle.directory, metadata: handle.metadata ?? {} };
      },
    });
    server.handle(contextRpc, (input, { paseo }) => loadContext(handlerDeps(paseo), input.workspaceId));
    // A finish run (dry or real) executes the gate: it runs as a job the panel polls, not as one RPC.
    const jobs = createFinishJobs();
    server.handle(finishStartRpc, (input, { paseo }) =>
      jobs.start(input, (request) => runFinish(handlerDeps(paseo), request)),
    );
    server.handle(finishStatusRpc, (input) => jobs.status(input.workspaceId));
  } catch (error) {
    console.error("kalibr plugin failed to register; it stays inert", error);
  }
  return () => {};
}
