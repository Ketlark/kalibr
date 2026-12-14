import assert from "node:assert/strict";
import { test } from "node:test";
import type { FinishReportView, FinishStatus } from "../shared/contracts.ts";
import {
  type ActiveRun,
  type Preview,
  canDeliver,
  canPreview,
  initialWorkItem,
  previewBlocker,
  restoreStatus,
  settle,
  workItemAfterRealRun,
} from "./flow.ts";

const report = (over: Partial<FinishReportView> = {}): FinishReportView => ({
  work_item: "ITEM-1",
  dry_run: true,
  success: true,
  steps: [],
  failed_step: null,
  reason: null,
  review_status: "approved",
  message: null,
  recovery_hint: null,
  commit: null,
  commit_paths: [],
  ...over,
});
const preview = (over: Partial<Preview> = {}): Preview => ({
  workItem: "ITEM-1",
  message: "feat(x): y",
  report: report(),
  ...over,
});

test("canPreview needs an item, a non-blank message and an idle panel", () => {
  assert.equal(canPreview("ITEM-1", "feat(x): y", false), true);
  assert.equal(canPreview(null, "feat(x): y", false), false);
  assert.equal(canPreview("ITEM-1", "   ", false), false);
  assert.equal(canPreview("ITEM-1", "feat(x): y", true), false);
});

test("canDeliver only for the exact previewed item and message, accepted, and idle", () => {
  assert.equal(canDeliver(preview(), "ITEM-1", "feat(x): y", false), true);
  assert.equal(canDeliver(null, "ITEM-1", "feat(x): y", false), false);
  assert.equal(canDeliver(preview(), "ITEM-2", "feat(x): y", false), false, "another item");
  assert.equal(canDeliver(preview(), "ITEM-1", "feat(x): z", false), false, "edited message");
  assert.equal(canDeliver(preview(), "ITEM-1", "feat(x): y ", false), false, "even a trailing space");
  assert.equal(canDeliver(preview(), "ITEM-1", "feat(x): y", true), false, "run in flight");
  assert.equal(canDeliver(preview({ report: report({ success: false }) }), "ITEM-1", "feat(x): y", false), false);
  assert.equal(canDeliver(preview({ report: report({ dry_run: false }) }), "ITEM-1", "feat(x): y", false), false);
});

const active: ActiveRun = { runId: 7, dryRun: true, workItem: "ITEM-1", message: "feat(x): y" };
const status = (over: Partial<FinishStatus>): FinishStatus => ({
  state: "running",
  runId: 7,
  request: { workspaceId: "w1", workItem: "ITEM-1", message: "feat(x): y", dryRun: true },
  result: null,
  ...over,
});

test("settle waits for its own run and ignores answers about any other run", () => {
  assert.deepEqual(settle(active, status({})), { kind: "wait" });
  const result = { report: report(), error: null };
  assert.deepEqual(settle(active, status({ state: "done", result })), { kind: "settled", result });
  assert.deepEqual(settle(active, status({ state: "done", runId: 8, result })), { kind: "lost" }, "an older/newer run");
  assert.deepEqual(settle(active, status({ state: "idle", runId: null, request: null })), { kind: "lost" });
  assert.deepEqual(settle(active, status({ state: "done", result: null })), { kind: "lost" });
});

test("the panel preselects the workspace item, else the only ready one, and says why Preview is disabled", () => {
  assert.equal(initialWorkItem("A", [{ id: "B" }]), "A");
  assert.equal(initialWorkItem(null, [{ id: "B" }]), "B");
  assert.equal(initialWorkItem(null, [{ id: "B" }, { id: "C" }]), null);
  assert.equal(initialWorkItem(null, []), null);
  assert.equal(previewBlocker(null, "feat: x"), "Select a work item above.");
  assert.equal(previewBlocker("A", "  "), "Enter a Conventional Commit message.");
  assert.equal(previewBlocker("A", "feat: x"), null);
});

test("settle keeps waiting across many running polls (gate longer than RPC deadline) before settling", () => {
  for (let i = 0; i < 75; i += 1) {
    assert.deepEqual(settle(active, status({})), { kind: "wait" });
  }
  const result = { report: report({ dry_run: false }), error: null };
  assert.deepEqual(settle(active, status({ state: "done", result })), { kind: "settled", result });
});

test("workItemAfterRealRun drops a delivered item (even from stale metadata) and keeps a refused one", () => {
  assert.equal(workItemAfterRealRun({ workItem: null, ready: [] }, { workItem: "ITEM-1", delivered: true }), null);
  assert.equal(
    workItemAfterRealRun({ workItem: null, ready: [{ id: "ITEM-2" }] }, { workItem: "ITEM-1", delivered: true }),
    "ITEM-2",
  );
  assert.equal(
    workItemAfterRealRun(
      { workItem: null, ready: [{ id: "ITEM-2" }, { id: "ITEM-3" }] },
      { workItem: "ITEM-1", delivered: true },
    ),
    null,
  );
  assert.equal(
    workItemAfterRealRun({ workItem: "ITEM-1", ready: [{ id: "ITEM-2" }] }, { workItem: "ITEM-1", delivered: true }),
    "ITEM-2",
    "stale workspace metadata for the delivered item is ignored",
  );
  assert.equal(
    workItemAfterRealRun({ workItem: "ITEM-1", ready: [] }, { workItem: "ITEM-1", delivered: true }),
    null,
  );
  assert.equal(
    workItemAfterRealRun(
      { workItem: null, ready: [{ id: "ITEM-1" }, { id: "ITEM-2" }] },
      { workItem: "ITEM-1", delivered: false },
    ),
    "ITEM-1",
    "a refused run keeps the item selected when still ready",
  );
  assert.equal(
    workItemAfterRealRun({ workItem: null, ready: [{ id: "ITEM-2" }] }, { workItem: "ITEM-1", delivered: false }),
    "ITEM-2",
  );
});

test("restoreStatus keeps the last result on panel reopen whatever its kind", () => {
  const loaded = { workItem: null, ready: [{ id: "ITEM-1" }, { id: "ITEM-2" }] };

  const running = restoreStatus(loaded, {
    state: "running",
    runId: 9,
    request: { workspaceId: "w1", workItem: "ITEM-1", message: "feat(x): y", dryRun: false },
    result: null,
  });
  assert.deepEqual(running, {
    workItem: "ITEM-1",
    message: "feat(x): y",
    active: { runId: 9, dryRun: false, workItem: "ITEM-1", message: "feat(x): y" },
    preview: null,
    delivery: null,
    error: null,
  });

  const failedReportless = restoreStatus(loaded, {
    state: "done",
    runId: 10,
    request: { workspaceId: "w1", workItem: "ITEM-1", message: "feat(x): y", dryRun: false },
    result: { report: null, error: "kalibr timed out (SIGKILL)" },
  });
  assert.deepEqual(failedReportless, {
    workItem: "ITEM-1",
    message: "feat(x): y",
    active: null,
    preview: null,
    delivery: null,
    error: "kalibr timed out (SIGKILL)",
  });

  const previewReport = report({ dry_run: true, success: true });
  const completedPreview = restoreStatus(loaded, {
    state: "done",
    runId: 11,
    request: { workspaceId: "w1", workItem: "ITEM-1", message: "feat(x): y", dryRun: true },
    result: { report: previewReport, error: null },
  });
  assert.deepEqual(completedPreview, {
    workItem: "ITEM-1",
    message: "feat(x): y",
    active: null,
    preview: { workItem: "ITEM-1", message: "feat(x): y", report: previewReport },
    delivery: null,
    error: null,
  });
  assert.equal(
    canDeliver(completedPreview.preview, completedPreview.workItem, completedPreview.message, false),
    true,
    "a reopened ready preview stays immediately deliverable",
  );

  const deliveredReport = report({ dry_run: false, success: true, commit: "abc123" });
  const completedDelivery = restoreStatus(
    { workItem: "ITEM-1", ready: [{ id: "ITEM-2" }] },
    {
      state: "done",
      runId: 12,
      request: { workspaceId: "w1", workItem: "ITEM-1", message: "feat(x): y", dryRun: false },
      result: { report: deliveredReport, error: null },
    },
  );
  assert.deepEqual(completedDelivery, {
    workItem: "ITEM-2",
    message: "",
    active: null,
    preview: null,
    delivery: deliveredReport,
    error: null,
  });

  const refusedReport = report({ dry_run: false, success: false, reason: "review_not_satisfied" });
  const refusedDelivery = restoreStatus(loaded, {
    state: "done",
    runId: 13,
    request: { workspaceId: "w1", workItem: "ITEM-1", message: "feat(x): y", dryRun: false },
    result: { report: refusedReport, error: null },
  });
  assert.deepEqual(refusedDelivery, {
    workItem: "ITEM-1",
    message: "feat(x): y",
    active: null,
    preview: null,
    delivery: refusedReport,
    error: null,
  });
});
