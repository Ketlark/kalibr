import assert from "node:assert/strict";
import { test } from "node:test";
import type { FinishReportView, FinishStatus } from "../shared/contracts.ts";
import { type ActiveRun, type Preview, canDeliver, canPreview, initialWorkItem, previewBlocker, settle } from "./flow.ts";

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
