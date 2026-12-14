import assert from "node:assert/strict";
import { test } from "node:test";
import type { FinishRequest, FinishView } from "../shared/contracts.ts";
import { createFinishJobs } from "./jobs.ts";

const request = (over: Partial<FinishRequest> = {}): FinishRequest => ({
  workspaceId: "w1",
  workItem: "ITEM-1",
  message: "feat(x): y",
  dryRun: true,
  ...over,
});
const view = (error: string | null = null): FinishView => ({ report: null, error });

function deferred() {
  let resolve!: (value: FinishView) => void;
  const promise = new Promise<FinishView>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}
const tick = () => new Promise<void>((r) => setImmediate(r));

test("start returns at once while the run is pending; status follows running → done", async () => {
  const jobs = createFinishJobs(1);
  const gate = deferred();
  assert.deepEqual(jobs.status("w1"), { state: "idle", runId: null, request: null, result: null });
  const started = jobs.start(request(), () => gate.promise);
  assert.deepEqual(started, { runId: 1, error: null });
  const running = jobs.status("w1");
  assert.equal(running.state, "running");
  assert.equal(running.runId, 1);
  assert.deepEqual(running.request, request());
  assert.equal(running.result, null);
  gate.resolve(view("boom"));
  await tick();
  const done = jobs.status("w1");
  assert.equal(done.state, "done");
  assert.deepEqual(done.result, view("boom"));
});

test("a second start for the same workspace is refused while one is in flight, and never runs", async () => {
  const jobs = createFinishJobs(1);
  const gate = deferred();
  let runs = 0;
  jobs.start(request(), () => ((runs += 1), gate.promise));
  const second = jobs.start(request({ dryRun: false }), () => ((runs += 1), gate.promise));
  assert.equal(second.runId, null);
  assert.match(second.error ?? "", /already in progress/);
  await tick();
  assert.equal(runs, 1);
  assert.equal(jobs.status("w1").request?.dryRun, true, "the original run is untouched");
  gate.resolve(view());
  await tick();
});

test("workspaces are independent, and a settled run is replaced by the next start", async () => {
  const jobs = createFinishJobs(1);
  const gate = deferred();
  jobs.start(request(), () => gate.promise);
  assert.equal(jobs.start(request({ workspaceId: "w2" }), async () => view("two")).runId, 2);
  gate.resolve(view("one"));
  await tick();
  assert.equal(jobs.status("w1").state, "done");
  assert.equal(jobs.status("w2").result?.error, "two");
  const next = jobs.start(request({ dryRun: false }), async () => view("again"));
  assert.equal(next.runId, 3);
  assert.equal(jobs.status("w1").request?.dryRun, false);
  await tick();
  assert.equal(jobs.status("w1").result?.error, "again");
});

test("a run that throws or rejects settles with an error instead of staying running", async () => {
  const jobs = createFinishJobs(1);
  jobs.start(request(), () => {
    throw new Error("sync bug");
  });
  await tick();
  assert.deepEqual(jobs.status("w1").result, view("sync bug"));
  jobs.start(request(), () => Promise.reject(new Error("async bug")));
  await tick();
  assert.deepEqual(jobs.status("w1").result, view("async bug"));
});

test("run ids are seeded from the clock, so a reloaded plugin does not reuse an id", () => {
  const before = Date.now();
  const started = createFinishJobs().start(
    { workspaceId: "w", workItem: "A", message: "feat: a", dryRun: true },
    () => new Promise(() => {}),
  );
  assert.ok(started.runId !== null && started.runId >= before);
});
