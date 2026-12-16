import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { createFinishJobs } from "./jobs.ts";
import {
  type Deps,
  type Exec,
  FINISH_KILL_GRACE_MS,
  FINISH_TIMEOUT_MS,
  type Workspace,
  defaultExec,
  isKalibrRepo,
  kalibrBin,
  loadContext,
  parseEnvelope,
  runFinish,
  runKalibr,
  workItemFromMetadata,
} from "./kalibr.ts";

const envelope = (data: unknown) => JSON.stringify({ schema_version: 2, ok: true, data });
const refusal = (error: string) => JSON.stringify({ schema_version: 2, ok: false, error });

type Call = { args: string[]; cwd?: string; options: Parameters<Exec>[2] };
function fakeExec(answer: (args: string[]) => string | Error): { exec: Exec; calls: Call[] } {
  const calls: Call[] = [];
  const exec: Exec = async (_command, args, options) => {
    calls.push({ args, cwd: options.cwd, options });
    const out = answer(args);
    if (out instanceof Error) throw out;
    return { stdout: out, stderr: "" };
  };
  return { exec, calls };
}
const failure = (stdout: string, extra: Record<string, unknown> = {}) =>
  Object.assign(new Error("Command failed"), { stdout, stderr: "", code: 1, ...extra });
const missingBinary = () => Object.assign(new Error("spawn kalibr ENOENT"), { code: "ENOENT" });
const deps = (exec: Exec, workspace: Workspace | null): Deps => ({ exec, workspace: async () => workspace });
const repo: Workspace = { directory: "/w/repo", metadata: {} };

const report = (over: Record<string, unknown> = {}) => ({
  work_item: "ITEM-1",
  dry_run: true,
  success: true,
  steps: [
    { step: "pre_flight", status: "done", detail: "ok" },
    { step: "gate", status: "planned", detail: null },
  ],
  failed_step: null,
  reason: null,
  review_status: "approved",
  message: null,
  recovery_hint: null,
  gate: null,
  commit: null,
  integration: null,
  commit_paths: ["src/a.rs", "docs/work-items/ITEM-1.md"],
  ...over,
});

const finishInput = { workspaceId: "w1", workItem: "ITEM-1", message: "feat(x): y", dryRun: true };

test("parseEnvelope accepts only schema_version 2 envelopes", () => {
  assert.deepEqual(parseEnvelope(envelope({ x: 1 })), { ok: true, data: { x: 1 } });
  assert.deepEqual(parseEnvelope(refusal("nope")), { ok: false, error: "nope" });
  assert.ok("unavailable" in parseEnvelope("not json"));
  assert.ok("unavailable" in parseEnvelope(""));
  assert.ok("unavailable" in parseEnvelope(JSON.stringify({ schema_version: 1, ok: true, data: {} })));
  assert.ok("unavailable" in parseEnvelope(JSON.stringify({ schema_version: 2, data: {} })));
});

test("runKalibr puts --json first and parses the envelope of a non-zero exit", async () => {
  const { exec, calls } = fakeExec(() => failure(envelope(report({ success: false }))));
  const result = await runKalibr(exec, ["finish", "-m", "m", "--", "ID"], { cwd: "/w" }, "kalibr");
  assert.deepEqual(calls[0]?.args, ["--json", "finish", "-m", "m", "--", "ID"]);
  assert.ok("ok" in result && result.ok);
});

test("runKalibr reports a missing binary and hints at KALIBR_BIN", async () => {
  const { exec } = fakeExec(missingBinary);
  const result = await runKalibr(exec, ["config"], { cwd: "/w" }, "kalibr");
  assert.ok("unavailable" in result && result.unavailable.includes("KALIBR_BIN"));
});

test("kalibrBin honours KALIBR_BIN and ignores blanks", () => {
  assert.equal(kalibrBin({ KALIBR_BIN: " /opt/kalibr " }), "/opt/kalibr");
  assert.equal(kalibrBin({ KALIBR_BIN: "  " }), "kalibr");
  assert.equal(kalibrBin({}), "kalibr");
});

test("workItemFromMetadata prefers the prefixed key and ignores non-strings", () => {
  assert.equal(workItemFromMetadata({ "kalibr.workItem": "A", workItem: "B" }), "A");
  assert.equal(workItemFromMetadata({ workItem: " B " }), "B");
  assert.equal(workItemFromMetadata({ workItem: 3, "kalibr.workItem": "" }), null);
});

test("loadContext is inert without the binary and never throws", async () => {
  const missing = fakeExec(missingBinary);
  const view = await loadContext(deps(missing.exec, repo), "w1");
  assert.equal(view.available, false);
  assert.deepEqual(view.ready, []);
  const throwing: Deps = { exec: missing.exec, workspace: async () => Promise.reject(new Error("daemon gone")) };
  assert.equal((await loadContext(throwing, "w1")).problem, "daemon gone");
  assert.equal((await loadContext(deps(missing.exec, null), "w1")).available, false);
});

test("loadContext is inert when kalibr refuses (no .delivery.toml)", async () => {
  const { exec, calls } = fakeExec(() => failure(refusal("configuration file not found")));
  const view = await loadContext(deps(exec, repo), "w1");
  assert.deepEqual(view, {
    available: false,
    problem: "configuration file not found",
    workItem: null,
    directory: null,
    readyProblem: null,
    ready: [],
  });
  assert.equal(calls.length, 1, "nothing else runs once the probe failed");
});

test("loadContext returns the metadata work item and the ready list", async () => {
  const { exec, calls } = fakeExec((args) =>
    args.includes("ready")
      ? envelope({ items: [{ meta: { id: "A-1", title: "First" } }, { meta: { id: "B-2" } }, { nope: true }] })
      : envelope({}),
  );
  const view = await loadContext(deps(exec, { directory: "/w/repo", metadata: { workItem: "A-1" } }), "w1");
  assert.deepEqual(view, {
    available: true,
    problem: null,
    workItem: "A-1",
    directory: "/w/repo",
    readyProblem: null,
    ready: [
      { id: "A-1", title: "First" },
      { id: "B-2", title: "" },
    ],
  });
  assert.deepEqual(
    calls.map((c) => c.cwd),
    ["/w/repo", "/w/repo"],
  );
});

test("runFinish runs the dry run with the exact arguments and returns only the rendered keys", async () => {
  const { exec, calls } = fakeExec(() => envelope(report()));
  const view = await runFinish(deps(exec, repo), { ...finishInput, workItem: " ITEM-1 " });
  assert.deepEqual(calls[0]?.args, ["--json", "finish", "--dry-run", "-m", "feat(x): y", "--", "ITEM-1"]);
  assert.equal(calls[0]?.cwd, "/w/repo");
  assert.equal(view.error, null);
  assert.deepEqual(view.report?.commit_paths, ["src/a.rs", "docs/work-items/ITEM-1.md"]);
  assert.equal(view.report?.review_status, "approved");
  assert.equal("gate" in (view.report ?? {}), false);
});

test("runFinish real run omits --dry-run and keeps a computed refusal with its hint", async () => {
  const refused = report({
    dry_run: false,
    success: false,
    failed_step: "review_check",
    reason: "review_not_satisfied",
    review_status: "required",
    message: "review required",
    recovery_hint: "record a review with `kalibr review record`",
  });
  const { exec, calls } = fakeExec(() => failure(envelope(refused)));
  const view = await runFinish(deps(exec, repo), { ...finishInput, dryRun: false });
  assert.deepEqual(calls[0]?.args, ["--json", "finish", "-m", "feat(x): y", "--", "ITEM-1"]);
  assert.equal(view.report?.success, false);
  assert.equal(view.report?.reason, "review_not_satisfied");
  assert.equal(view.report?.recovery_hint, "record a review with `kalibr review record`");
});

test("runFinish surfaces ok:false, a missing binary and malformed data as errors", async () => {
  const bad = fakeExec(() => failure(refusal("not a worktree top-level")));
  assert.deepEqual(await runFinish(deps(bad.exec, repo), finishInput), { report: null, error: "not a worktree top-level" });
  const gone = fakeExec(missingBinary);
  assert.match((await runFinish(deps(gone.exec, repo), finishInput)).error ?? "", /KALIBR_BIN/);
  const odd = fakeExec(() => envelope({ unexpected: true }));
  assert.match((await runFinish(deps(odd.exec, repo), finishInput)).error ?? "", /unexpected finish report/);
});

test("runFinish refuses empty input without running and never throws", async () => {
  const idle = fakeExec(() => envelope(report()));
  assert.ok((await runFinish(deps(idle.exec, repo), { ...finishInput, message: "  " })).error);
  assert.ok((await runFinish(deps(idle.exec, repo), { ...finishInput, workItem: "" })).error);
  assert.equal(idle.calls.length, 0);
  const boom: Deps = { exec: idle.exec, workspace: async () => Promise.reject(new Error("daemon gone")) };
  assert.deepEqual(await runFinish(boom, finishInput), { report: null, error: "daemon gone" });
});

test("ok:true without a data object is not kalibr's answer and fails the repository probe", async () => {
  assert.ok("unavailable" in parseEnvelope(JSON.stringify({ schema_version: 2, ok: true })));
  assert.ok("unavailable" in parseEnvelope(JSON.stringify({ schema_version: 2, ok: true, data: null })));
  const bare = fakeExec(() => JSON.stringify({ schema_version: 2, ok: true }));
  const probe = await isKalibrRepo(bare.exec, "/w/repo");
  assert.equal(probe.ok, false);
  const view = await loadContext(deps(bare.exec, repo), "w1");
  assert.equal(view.available, false);
});

test("the probe asks exec for a SIGKILL timeout and forwards the abort signal", async () => {
  const { exec, calls } = fakeExec(() => envelope({}));
  const abort = new AbortController();
  assert.deepEqual(await isKalibrRepo(exec, "/w/repo", abort.signal), { ok: true, workflow: null });
  assert.equal(calls[0]?.options.killSignal, "SIGKILL");
  assert.equal(calls[0]?.options.signal, abort.signal);
  assert.equal(calls[0]?.options.timeout, 5_000);
});

test("the probe returns the workflow text `kalibr config --json` serves", async () => {
  const served = fakeExec(() => envelope({ workflow: "the text" }));
  assert.deepEqual(await isKalibrRepo(served.exec, "/w/repo"), { ok: true, workflow: "the text" });
  const blank = fakeExec(() => envelope({ workflow: "  " }));
  assert.deepEqual(await isKalibrRepo(blank.exec, "/w/repo"), { ok: true, workflow: null });
});

test("runFinish rejects a report for another work item or another kind of run", async () => {
  const other = fakeExec(() => envelope(report({ work_item: "OTHER-9" })));
  assert.match((await runFinish(deps(other.exec, repo), finishInput)).error ?? "", /unexpected finish report/);
  const wrongKind = fakeExec(() => envelope(report({ dry_run: false })));
  const asDry = await runFinish(deps(wrongKind.exec, repo), finishInput);
  assert.equal(asDry.report, null);
  assert.match(asDry.error ?? "", /unexpected finish report/);
  const dryAnswer = fakeExec(() => envelope(report({ dry_run: true })));
  assert.equal((await runFinish(deps(dryAnswer.exec, repo), { ...finishInput, dryRun: false })).report, null);
});

test("runFinish requests SIGTERM with a SIGKILL grace period and honours custom bin", async () => {
  const seenCommands: string[] = [];
  const calls: Call[] = [];
  const exec: Exec = async (command, args, options) => {
    seenCommands.push(command);
    calls.push({ args, cwd: options.cwd, options });
    return { stdout: envelope(report({ dry_run: false })), stderr: "" };
  };
  await runFinish(
    { exec, workspace: async () => repo, bin: "/custom/kalibr" },
    { ...finishInput, dryRun: false },
  );
  assert.deepEqual(seenCommands, ["/custom/kalibr"]);
  assert.equal(calls[0]?.options.timeout, FINISH_TIMEOUT_MS);
  assert.equal(calls[0]?.options.killSignal, "SIGTERM");
  assert.equal(calls[0]?.options.killGraceMs, FINISH_KILL_GRACE_MS);
});

test("defaultExec escalates a SIGTERM timeout to SIGKILL on a real child that ignores SIGTERM", async () => {
  const script = [
    "process.on('SIGTERM', () => { process.stderr.write('ignored-sigterm\\n'); });",
    "setInterval(() => {}, 1000);",
  ].join(" ");
  let caught: Record<string, unknown> | null = null;
  const started = Date.now();
  try {
    await defaultExec(process.execPath, ["-e", script], {
      timeout: 200,
      killSignal: "SIGTERM",
      killGraceMs: 40,
    });
  } catch (error) {
    caught = error as Record<string, unknown>;
  }
  assert.ok(caught, "timed-out child must reject");
  assert.equal(caught.timedOut, true);
  assert.equal(caught.signal, "SIGKILL");
  assert.match(String(caught.stderr ?? ""), /ignored-sigterm/);
  assert.ok(Date.now() - started < 1_000);
});

test("defaultExec settles immediately without waiting for SIGKILL grace when child exits on SIGTERM", async () => {
  const script = [
    "process.on('SIGTERM', () => { process.exit(0); });",
    "setInterval(() => {}, 1000);",
  ].join(" ");
  let caught: Record<string, unknown> | null = null;
  const started = Date.now();
  try {
    await defaultExec(process.execPath, ["-e", script], {
      timeout: 200,
      killSignal: "SIGTERM",
      killGraceMs: 3_000,
    });
  } catch (error) {
    caught = error as Record<string, unknown>;
  }
  assert.ok(caught);
  assert.equal(caught.timedOut, true);
  assert.equal(caught.signal, "SIGTERM");
  assert.ok(Date.now() - started < 1_000, "must not wait for the 3s SIGKILL grace");
});

test("a finish job settles with an error when a real child ignores SIGTERM past timeout", async () => {
  const dir = mkdtempSync(join(tmpdir(), "kalibr-paseo-sigkill-"));
  const fakeBin = join(dir, "fake-kalibr");
  writeFileSync(
    fakeBin,
    `#!/bin/sh\nexec "${process.execPath}" -e "process.on('SIGTERM', () => { process.stderr.write('ignored-sigterm\\\\n'); }); setInterval(() => {}, 1000);"\n`,
  );
  chmodSync(fakeBin, 0o755);

  try {
    const jobs = createFinishJobs(1);
    let resolveDone!: () => void;
    const finished = new Promise<void>((resolve) => {
      resolveDone = resolve;
    });
    const started = jobs.start({ ...finishInput, dryRun: false }, (req) =>
      runFinish(
        { exec: defaultExec, workspace: async () => ({ directory: dir, metadata: {} }), bin: fakeBin },
        req,
        { timeoutMs: 200, killGraceMs: 40 },
      ).finally(resolveDone),
    );
    assert.deepEqual(started, { runId: 1, error: null });
    assert.equal(jobs.status("w1").state, "running");

    await finished;
    await new Promise<void>((r) => setImmediate(r));

    const done = jobs.status("w1");
    assert.equal(done.state, "done");
    assert.equal(done.result?.report, null);
    assert.match(done.result?.error ?? "", /timed out.*SIGKILL/);
    assert.match(done.result?.error ?? "", /ignored-sigterm/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
