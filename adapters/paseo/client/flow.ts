import type { FinishReportView, FinishStatus, FinishView } from "../shared/contracts";

// The decisions of the Finish panel that must not depend on React state timing. Pure on purpose.

/** A successful or refused dry run, tied to the exact inputs it was run for. */
export interface Preview {
  workItem: string;
  message: string;
  report: FinishReportView;
}

/** The run the panel is waiting for. */
export interface ActiveRun {
  runId: number;
  dryRun: boolean;
  workItem: string;
  message: string;
}

/** The item to preselect: the workspace's own, else the only ready one; a real choice is left to the user. */
export function initialWorkItem(fromMetadata: string | null, ready: { id: string }[]): string | null {
  if (fromMetadata !== null) return fromMetadata;
  return ready.length === 1 ? (ready[0]?.id ?? null) : null;
}

/** Why Preview is disabled, for the panel to say so instead of showing a dead button. */
export function previewBlocker(workItem: string | null, message: string): string | null {
  if (workItem === null) return "Select a work item above.";
  if (message.trim() === "") return "Enter a Conventional Commit message.";
  return null;
}

export function canPreview(workItem: string | null, message: string, busy: boolean): boolean {
  return !busy && workItem !== null && message.trim() !== "";
}

/**
 * Deliver is offered only for the exact (item, message) that was previewed and accepted: any edit
 * after the preview, or a refused preview, disables it. The workspace is fixed by the panel.
 */
export function canDeliver(preview: Preview | null, workItem: string | null, message: string, busy: boolean): boolean {
  return (
    !busy &&
    preview !== null &&
    preview.report.success &&
    preview.report.dry_run &&
    preview.workItem === workItem &&
    preview.message === message
  );
}

export type Settled =
  | { kind: "wait" }
  /** The run is gone: the plugin reloaded, or another run replaced it. */
  | { kind: "lost" }
  | { kind: "settled"; result: FinishView };

/** Reads a `kalibr.finish.status` answer for the run the panel started; any other run is ignored. */
export function settle(active: ActiveRun, status: FinishStatus): Settled {
  if (status.runId !== active.runId) return { kind: "lost" };
  if (status.state === "done" && status.result !== null) return { kind: "settled", result: status.result };
  return status.state === "running" ? { kind: "wait" } : { kind: "lost" };
}

export const POLL_MS = 1_000;
/** Consecutive failed polls before the panel gives up waiting (the run itself may still be going). */
export const MAX_POLL_FAILURES = 3;

export interface ContextSnapshot {
  workItem: string | null;
  ready: { id: string }[];
}

/**
 * Picks the selected work item after a real `finish` run settles and context has been reloaded.
 * When the run delivered its item, that item is never kept selected (even if stale workspace
 * metadata still names it), falling back to the remaining ready list.
 */
export function workItemAfterRealRun(
  loaded: ContextSnapshot,
  settled: { workItem: string; delivered: boolean },
): string | null {
  if (settled.delivered) {
    const metadataItem = loaded.workItem === settled.workItem ? null : loaded.workItem;
    return initialWorkItem(metadataItem, loaded.ready);
  }
  if (loaded.workItem === settled.workItem || loaded.ready.some((item) => item.id === settled.workItem)) {
    return settled.workItem;
  }
  return initialWorkItem(loaded.workItem, loaded.ready);
}

export interface RestoredPanelState {
  workItem: string | null;
  message: string;
  active: ActiveRun | null;
  preview: Preview | null;
  delivery: FinishReportView | null;
  error: string | null;
}

/**
 * Restores panel state from the daemon's stored job status when the panel opens or reloads.
 * Keeps the last result whatever its kind: running job, completed preview, delivery report, or
 * report-less failure.
 */
export function restoreStatus(loaded: ContextSnapshot, status: FinishStatus): RestoredPanelState {
  if (status.request !== null) {
    if (status.state === "running" && status.runId !== null) {
      return {
        workItem: status.request.workItem,
        message: status.request.message,
        active: {
          runId: status.runId,
          dryRun: status.request.dryRun,
          workItem: status.request.workItem,
          message: status.request.message,
        },
        preview: null,
        delivery: null,
        error: null,
      };
    }
    if (status.state === "done" && status.result !== null) {
      if (status.result.report === null) {
        return {
          workItem: status.request.workItem,
          message: status.request.message,
          active: null,
          preview: null,
          delivery: null,
          error: status.result.error ?? "kalibr returned no report",
        };
      }
      if (status.request.dryRun) {
        return {
          workItem: status.request.workItem,
          message: status.request.message,
          active: null,
          preview: {
            workItem: status.request.workItem,
            message: status.request.message,
            report: status.result.report,
          },
          delivery: null,
          error: null,
        };
      }
      const delivered = status.result.report.success;
      return {
        workItem: delivered
          ? workItemAfterRealRun(loaded, { workItem: status.request.workItem, delivered: true })
          : status.request.workItem,
        message: delivered ? "" : status.request.message,
        active: null,
        preview: null,
        delivery: status.result.report,
        error: null,
      };
    }
  }
  return {
    workItem: initialWorkItem(loaded.workItem, loaded.ready),
    message: "",
    active: null,
    preview: null,
    delivery: null,
    error: null,
  };
}
