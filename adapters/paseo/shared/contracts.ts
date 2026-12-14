import { defineRpc } from "@getpaseo/plugin";
import { z } from "zod";

// Wire contracts between the Finish panel (client) and the daemon. Every field is a copy of
// what `kalibr ... --json` printed (schema_version 1); nothing here is computed by the plugin.

const readyItem = z.object({ id: z.string(), title: z.string() });

/** What the panel needs to start: is kalibr usable here, and which work item to finish. */
export const contextRpc = defineRpc({
  name: "kalibr.context",
  input: z.object({ workspaceId: z.string() }),
  output: z.object({
    available: z.boolean(),
    /** Why the plugin is inert in this workspace (missing binary, no `.delivery.toml`, ...). */
    problem: z.string().nullable(),
    /** Work item ID from the workspace metadata, if one was set. */
    workItem: z.string().nullable(),
    /** Directory kalibr ran in (the workspace's), shown so a wrong workspace is obvious. */
    directory: z.string().nullable(),
    /** Why the ready list could not be read, when it could not. */
    readyProblem: z.string().nullable(),
    /** `kalibr ready --json`, for the picker. */
    ready: z.array(readyItem),
  }),
});

const step = z.object({
  step: z.string(),
  status: z.string(),
  detail: z.string().nullable(),
});

/** The `FinishReport` keys the panel renders (docs/architecture.md, "Atomic finish"). */
export const finishReport = z.object({
  work_item: z.string(),
  dry_run: z.boolean(),
  success: z.boolean(),
  steps: z.array(step),
  failed_step: z.string().nullable(),
  reason: z.string().nullable(),
  review_status: z.string().nullable(),
  message: z.string().nullable(),
  recovery_hint: z.string().nullable(),
  commit: z.string().nullable(),
  commit_paths: z.array(z.string()),
});

export type FinishReportView = z.infer<typeof finishReport>;

const finishRequest = z.object({
  workspaceId: z.string(),
  workItem: z.string(),
  message: z.string(),
  dryRun: z.boolean(),
});

export type FinishRequest = z.infer<typeof finishRequest>;

const finishView = z.object({
  /** Set when finish ran and computed a report (success or not). */
  report: finishReport.nullable(),
  /** Set when kalibr could not run or answered `ok: false` (no report exists). */
  error: z.string().nullable(),
});

export type FinishView = z.infer<typeof finishView>;

// A finish run executes the gate and can take minutes, so it is a daemon-side job: `start`
// returns at once and the panel polls `status` (see server/jobs.ts).

export const finishStartRpc = defineRpc({
  name: "kalibr.finish.start",
  input: finishRequest,
  output: z.object({
    /** Identifies the run for `status`; null when nothing started. */
    runId: z.number().nullable(),
    /** Why nothing started (a run is already in flight). */
    error: z.string().nullable(),
  }),
});

const finishStatus = z.object({
  state: z.enum(["idle", "running", "done"]),
  runId: z.number().nullable(),
  /** The inputs of that run, so a client can tell whose result it is. */
  request: finishRequest.nullable(),
  result: finishView.nullable(),
});

export type FinishStatus = z.infer<typeof finishStatus>;

export const finishStatusRpc = defineRpc({
  name: "kalibr.finish.status",
  input: z.object({ workspaceId: z.string() }),
  output: finishStatus,
});
