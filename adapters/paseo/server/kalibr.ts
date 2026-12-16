import type { FinishReportView, FinishRequest, FinishView } from "../shared/contracts";
import { spawnProcess, terminateProcess } from "@getpaseo/plugin/server";

// The only place the plugin talks to the `kalibr` binary. Everything it learns comes from the
// `Envelope<T>` JSON contract (schema_version 2); the repository itself is never read here.

/** `KALIBR_BIN` lets a daemon whose PATH lacks the binary point at it. */
export function kalibrBin(env: NodeJS.ProcessEnv = process.env): string {
  const override = env.KALIBR_BIN?.trim();
  return override ? override : "kalibr";
}

export interface ExecOptions {
  cwd?: string;
  timeout?: number;
  maxBuffer?: number;
  signal?: AbortSignal;
  killSignal?: NodeJS.Signals;
  /** Grace period after `killSignal` before escalating to `SIGKILL` (when `killSignal !== "SIGKILL"`). */
  killGraceMs?: number;
}
export type Exec = (
  command: string,
  args: string[],
  options: ExecOptions,
) => Promise<{ stdout: string; stderr: string }>;

const DEFAULT_MAX_BUFFER = 16 * 1024 * 1024;
const STDIO_DRAIN_AFTER_KILL_MS = 100;

function abortError(): Error {
  const err = new Error("aborted");
  err.name = "AbortError";
  return err;
}

/**
 * Runs a command via `spawnProcess` and escalates `SIGTERM` timeouts/aborts to `SIGKILL` after a
 * grace period so a child ignoring `SIGTERM` cannot hang indefinitely.
 */
export const defaultExec: Exec = (command, args, options) => {
  if (options.signal?.aborted) {
    return Promise.reject(abortError());
  }
  return new Promise((resolve, reject) => {
    let child: ReturnType<typeof spawnProcess>;
    try {
      child = spawnProcess(command, args, {
        cwd: options.cwd,
        stdio: "pipe",
      });
    } catch (error) {
      reject(error);
      return;
    }

    const maxBuffer = options.maxBuffer ?? DEFAULT_MAX_BUFFER;
    const stdoutChunks: Buffer[] = [];
    const stderrChunks: Buffer[] = [];
    let totalBytes = 0;
    let settled = false;
    let terminating = false;
    let timedOut = false;
    let aborted = false;
    let overflowed = false;
    let killedSignal: NodeJS.Signals | null = null;
    let timeoutTimer: ReturnType<typeof setTimeout> | undefined;
    let graceTimer: ReturnType<typeof setTimeout> | undefined;
    let drainTimer: ReturnType<typeof setTimeout> | undefined;

    const clearTimers = () => {
      clearTimeout(timeoutTimer);
      clearTimeout(graceTimer);
      clearTimeout(drainTimer);
      options.signal?.removeEventListener("abort", onAbort);
    };

    const finish = (fn: () => void) => {
      if (settled) return;
      settled = true;
      clearTimers();
      fn();
    };

    const terminateWithEscalation = (initialSignal: NodeJS.Signals) => {
      if (settled || terminating) return;
      terminating = true;
      killedSignal = initialSignal;
      void terminateProcess(child, initialSignal).catch(() => {});
      if (initialSignal !== "SIGKILL") {
        const graceMs = options.killGraceMs ?? FINISH_KILL_GRACE_MS;
        graceTimer = setTimeout(() => {
          killedSignal = "SIGKILL";
          void terminateProcess(child, "SIGKILL").catch(() => {});
        }, graceMs);
        graceTimer.unref?.();
      }
    };

    const onAbort = () => {
      aborted = true;
      terminateWithEscalation(options.killSignal ?? "SIGTERM");
    };
    options.signal?.addEventListener("abort", onAbort, { once: true });

    if (options.timeout !== undefined && options.timeout > 0) {
      timeoutTimer = setTimeout(() => {
        timedOut = true;
        terminateWithEscalation(options.killSignal ?? "SIGTERM");
      }, options.timeout);
      timeoutTimer.unref?.();
    }

    const collect = (target: Buffer[], chunk: Buffer | string) => {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      totalBytes += buf.length;
      if (totalBytes > maxBuffer) {
        overflowed = true;
        killedSignal = "SIGKILL";
        void terminateProcess(child, "SIGKILL").catch(() => {});
        child.stdout?.destroy();
        child.stderr?.destroy();
        return;
      }
      target.push(buf);
    };

    child.stdout?.on("data", (chunk: Buffer | string) => collect(stdoutChunks, chunk));
    child.stderr?.on("data", (chunk: Buffer | string) => collect(stderrChunks, chunk));

    child.once("error", (error) => {
      finish(() => {
        const err = Object.assign(error, {
          stdout: Buffer.concat(stdoutChunks).toString("utf8"),
          stderr: Buffer.concat(stderrChunks).toString("utf8"),
        });
        reject(err);
      });
    });

    child.once("exit", () => {
      // A grandchild holding stdio open after SIGKILL would otherwise block `close` forever.
      if (timedOut || aborted || overflowed) {
        drainTimer = setTimeout(() => {
          child.stdout?.destroy();
          child.stderr?.destroy();
        }, STDIO_DRAIN_AFTER_KILL_MS);
        drainTimer.unref?.();
      }
    });

    child.once("close", (code, signal) => {
      const stdout = Buffer.concat(stdoutChunks).toString("utf8");
      const stderr = Buffer.concat(stderrChunks).toString("utf8");
      if (code === 0 && !timedOut && !aborted && !overflowed) {
        finish(() => resolve({ stdout, stderr }));
        return;
      }
      const effectiveSignal = signal ?? killedSignal;
      const reason = timedOut
        ? `${command} timed out after ${options.timeout} ms (${effectiveSignal ?? "killed"})`
        : aborted
          ? `${command} aborted (${effectiveSignal ?? "killed"})`
          : overflowed
            ? `${command} exceeded maxBuffer (${maxBuffer} bytes)`
            : `${command} exited with ${signal ? `signal ${signal}` : `code ${code}`}`;
      const err = Object.assign(new Error(reason), {
        code,
        signal: effectiveSignal,
        killed: timedOut || aborted || overflowed,
        timedOut,
        stdout,
        stderr,
      });
      finish(() => reject(err));
    });
  });
};

export type Envelope =
  | { ok: true; data: unknown }
  | { ok: false; error: string };

/** The binary could not be run, or its output is not a schema-v2 envelope. Never thrown. */
export interface Unavailable {
  unavailable: string;
}

export function parseEnvelope(stdout: string): Envelope | Unavailable {
  let value: unknown;
  try {
    value = JSON.parse(stdout);
  } catch {
    return { unavailable: "kalibr printed no JSON envelope" };
  }
  if (typeof value !== "object" || value === null) {
    return { unavailable: "kalibr printed no JSON envelope" };
  }
  const envelope = value as Record<string, unknown>;
  if (envelope.schema_version !== 2) {
    return { unavailable: "unsupported kalibr JSON schema_version (this plugin speaks 2)" };
  }
  if (envelope.ok === true) {
    // Every `ok: true` payload kalibr prints carries a `data` object; without one it is not kalibr's.
    return asRecord(envelope.data) === null
      ? { unavailable: "kalibr printed an envelope without data" }
      : { ok: true, data: envelope.data };
  }
  if (envelope.ok === false) {
    return {
      ok: false,
      error: typeof envelope.error === "string" ? envelope.error : "kalibr reported an error",
    };
  }
  return { unavailable: "kalibr printed a malformed JSON envelope" };
}

interface ExecFailure {
  code?: unknown;
  timedOut?: unknown;
  stdout?: unknown;
  stderr?: unknown;
  message?: unknown;
}

/**
 * Runs `kalibr --json <args>` in `cwd` (`--json` first so a trailing `--` cannot swallow it). A computed failure (`finish` exit 1) still prints an
 * envelope on stdout, so a non-zero exit is parsed like a zero exit before it is given up on.
 */
export async function runKalibr(
  exec: Exec,
  args: string[],
  options: ExecOptions & { cwd: string },
  bin: string = kalibrBin(),
): Promise<Envelope | Unavailable> {
  let stdout = "";
  let failure: ExecFailure | null = null;
  try {
    ({ stdout } = await exec(bin, ["--json", ...args], { maxBuffer: 16 * 1024 * 1024, ...options }));
  } catch (error) {
    failure = typeof error === "object" && error !== null ? (error as ExecFailure) : {};
    stdout = typeof failure.stdout === "string" ? failure.stdout : "";
  }
  const parsed = parseEnvelope(stdout);
  if (!("unavailable" in parsed) || failure === null) return parsed;
  if (failure.code === "ENOENT") {
    return { unavailable: `the \`${bin}\` binary was not found on the daemon PATH (set KALIBR_BIN)` };
  }
  const stderr = typeof failure.stderr === "string" ? failure.stderr.trim() : "";
  const message = typeof failure.message === "string" ? failure.message : "";
  if (failure.timedOut === true && message) {
    return { unavailable: stderr ? `${message}: ${stderr}` : message };
  }
  return { unavailable: stderr || message || parsed.unavailable };
}

export const PROBE_TIMEOUT_MS = 5_000;
export const FINISH_TIMEOUT_MS = 30 * 60 * 1_000;
export const FINISH_KILL_GRACE_MS = 5_000;

/**
 * `kalibr config --json` succeeding is how the plugin asks "is this a kalibr repository?". Its
 * `data.workflow` is the one workflow text the binary serves (`null` when a binary does not serve one).
 */
export async function isKalibrRepo(
  exec: Exec,
  cwd: string,
  signal?: AbortSignal,
  bin: string = kalibrBin(),
): Promise<{ ok: true; workflow: string | null } | { ok: false; problem: string }> {
  // SIGKILL: the default SIGTERM can be ignored, and a probe must not outlive its deadline.
  const result = await runKalibr(exec, ["config"], { cwd, timeout: PROBE_TIMEOUT_MS, killSignal: "SIGKILL", signal }, bin);
  if ("unavailable" in result) return { ok: false, problem: result.unavailable };
  if (!result.ok) return { ok: false, problem: result.error };
  const workflow = asRecord(result.data)?.workflow;
  return { ok: true, workflow: typeof workflow === "string" && workflow.trim() !== "" ? workflow : null };
}

// ---- RPC logic: what `kalibr.context` and a finish run answer. Never throws. ----

export interface Workspace {
  directory: string;
  metadata: Record<string, unknown>;
}

export interface Deps {
  exec: Exec;
  /** Resolves a workspace id to its directory and plugin metadata (host-side, never from the client). */
  workspace(workspaceId: string): Promise<Workspace | null>;
  /** Overrides `kalibrBin()` when set (used by tests). */
  bin?: string;
}

export interface ContextView {
  available: boolean;
  problem: string | null;
  workItem: string | null;
  directory: string | null;
  readyProblem: string | null;
  ready: { id: string; title: string }[];
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function text(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

/** `kalibr.workItem` (the plugin-prefixed key Paseo recommends) wins over a bare `workItem`. */
export function workItemFromMetadata(metadata: Record<string, unknown>): string | null {
  for (const key of ["kalibr.workItem", "workItem"]) {
    const value = metadata[key];
    if (typeof value === "string" && value.trim() !== "") return value.trim();
  }
  return null;
}

/** `kalibr ready --json` → `{ items: [{ meta: { id, title } }] }`. */
export function readyItems(data: unknown): { id: string; title: string }[] {
  const items = asRecord(data)?.items;
  if (!Array.isArray(items)) return [];
  const out: { id: string; title: string }[] = [];
  for (const item of items) {
    const meta = asRecord(asRecord(item)?.meta);
    const id = text(meta?.id);
    if (id !== null) out.push({ id, title: text(meta?.title) ?? "" });
  }
  return out;
}

/**
 * Copies the `FinishReport` keys the panel renders. `null` when `data` is not a report, or is the
 * report of another work item or of a different kind of run than the one requested.
 */
export function finishReportView(
  data: unknown,
  expected: { workItem: string; dryRun: boolean },
): FinishReportView | null {
  const report = asRecord(data);
  if (report === null || typeof report.success !== "boolean" || !Array.isArray(report.steps)) {
    return null;
  }
  if (report.work_item !== expected.workItem || report.dry_run !== expected.dryRun) return null;
  const steps = report.steps.flatMap((raw) => {
    const step = asRecord(raw);
    const name = text(step?.step);
    const status = text(step?.status);
    return name !== null && status !== null ? [{ step: name, status, detail: text(step?.detail) }] : [];
  });
  const paths = Array.isArray(report.commit_paths)
    ? report.commit_paths.filter((p): p is string => typeof p === "string")
    : [];
  return {
    work_item: text(report.work_item) ?? "",
    dry_run: report.dry_run === true,
    success: report.success,
    steps,
    failed_step: text(report.failed_step),
    reason: text(report.reason),
    review_status: text(report.review_status),
    message: text(report.message),
    recovery_hint: text(report.recovery_hint),
    commit: text(report.commit),
    commit_paths: paths,
  };
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : "unexpected plugin error";
}

export async function loadContext(deps: Deps, workspaceId: string): Promise<ContextView> {
  const inert = (problem: string): ContextView => ({
    available: false,
    problem,
    workItem: null,
    directory: null,
    readyProblem: null,
    ready: [],
  });
  try {
    const workspace = await deps.workspace(workspaceId);
    if (workspace === null) return inert("workspace not found or has no directory");
    const probe = await isKalibrRepo(deps.exec, workspace.directory, undefined, deps.bin);
    if (!probe.ok) return inert(probe.problem);
    const ready = await runKalibr(
      deps.exec,
      ["ready"],
      {
        cwd: workspace.directory,
        timeout: PROBE_TIMEOUT_MS,
        killSignal: "SIGKILL",
      },
      deps.bin,
    );
    return {
      available: true,
      problem: null,
      workItem: workItemFromMetadata(workspace.metadata),
      directory: workspace.directory,
      readyProblem: "unavailable" in ready ? ready.unavailable : ready.ok ? null : ready.error,
      ready: "unavailable" in ready || !ready.ok ? [] : readyItems(ready.data),
    };
  } catch (error) {
    return inert(describe(error));
  }
}

export interface FinishTiming {
  timeoutMs?: number;
  killGraceMs?: number;
}

export async function runFinish(
  deps: Deps,
  input: FinishRequest,
  timing: FinishTiming = {},
): Promise<FinishView> {
  const fail = (error: string): FinishView => ({ report: null, error });
  try {
    const workItem = input.workItem.trim();
    const message = input.message.trim();
    if (workItem === "") return fail("no work item selected");
    if (message === "") return fail("a Conventional Commit message is required");
    const workspace = await deps.workspace(input.workspaceId);
    if (workspace === null) return fail("workspace not found or has no directory");
    // `--` keeps an ID that starts with `-` from being read as an option.
    const args = ["finish", ...(input.dryRun ? ["--dry-run"] : []), "-m", message, "--", workItem];
    const result = await runKalibr(
      deps.exec,
      args,
      {
        cwd: workspace.directory,
        timeout: timing.timeoutMs ?? FINISH_TIMEOUT_MS,
        killSignal: "SIGTERM",
        killGraceMs: timing.killGraceMs ?? FINISH_KILL_GRACE_MS,
      },
      deps.bin,
    );
    if ("unavailable" in result) return fail(result.unavailable);
    if (!result.ok) return fail(result.error);
    const report = finishReportView(result.data, { workItem, dryRun: input.dryRun });
    return report === null ? fail("kalibr returned an unexpected finish report") : { report, error: null };
  } catch (error) {
    return fail(describe(error));
  }
}
