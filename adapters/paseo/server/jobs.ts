import type { FinishRequest, FinishStatus, FinishView } from "../shared/contracts";

// A real finish run executes the repository gate, which can outlive any RPC deadline (a dry run
// skips the gate but shares the path).
// So the daemon runs it as a job: `start` returns at once, the panel polls `status`. State is one
// in-memory entry per workspace (the last run, kept until the next start). Nothing is persisted:
// a plugin reload forgets it, while a `kalibr finish` already running keeps running.

type Entry = { runId: number; request: FinishRequest; result: FinishView | null };

export interface FinishJobs {
  /** Starts a run unless one is in flight for the workspace. Never throws, never waits for the run. */
  start(
    request: FinishRequest,
    run: (request: FinishRequest) => Promise<FinishView>,
  ): { runId: number | null; error: string | null };
  status(workspaceId: string): FinishStatus;
}

export function createFinishJobs(firstRunId: number = Date.now()): FinishJobs {
  const entries = new Map<string, Entry>();
  // Seeded from the clock by default so a plugin reload cannot hand out an id an open panel
  // still holds.
  let nextRunId = firstRunId;

  return {
    start(request, run) {
      const current = entries.get(request.workspaceId);
      if (current !== undefined && current.result === null) {
        return { runId: null, error: "a finish run is already in progress for this workspace" };
      }
      const entry: Entry = { runId: nextRunId++, request, result: null };
      entries.set(request.workspaceId, entry);
      // `run` never rejects by contract; the catch keeps a bug from leaving the entry "running".
      void Promise.resolve()
        .then(() => run(request))
        .catch((error: unknown): FinishView => ({
          report: null,
          error: error instanceof Error ? error.message : "unexpected plugin error",
        }))
        .then((result) => {
          entry.result = result;
        });
      return { runId: entry.runId, error: null };
    },

    status(workspaceId) {
      const entry = entries.get(workspaceId);
      if (entry === undefined) return { state: "idle", runId: null, request: null, result: null };
      return {
        state: entry.result === null ? "running" : "done",
        runId: entry.runId,
        request: entry.request,
        result: entry.result,
      };
    },
  };
}
