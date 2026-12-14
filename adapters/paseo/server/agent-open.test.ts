import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import type { PluginSessionOpenRequest } from "@getpaseo/plugin/server";
import { MCP_SERVER_NAME, OPEN_DEADLINE_MS, WORKFLOW_SECTION, mcpInjectionEnabled, withKalibr } from "./agent-open.ts";
import { PROBE_TIMEOUT_MS, isKalibrRepo, kalibrBin } from "./kalibr.ts";

function request(over: Partial<PluginSessionOpenRequest> = {}): PluginSessionOpenRequest {
  return {
    agentId: "a1",
    workspaceId: "w1",
    provider: "claude",
    cwd: "/w/repo",
    reason: "create",
    purpose: "interactive",
    title: null,
    background: false,
    labels: {},
    metadata: {},
    capabilities: { tools: true, disabledTools: [], appendSystemPrompt: true, mcpServers: true },
    tools: [],
    env: {},
    mcpServers: {},
    ...over,
  };
}
const yes = async () => true;
const opts = { bin: "kalibr", injectMcp: true };

test("adds the kalibr MCP server and the workflow section in a kalibr repository", async () => {
  const seen: string[] = [];
  const result = await withKalibr(request(), opts, async (cwd) => (seen.push(cwd), true));
  assert.deepEqual(seen, ["/w/repo"]);
  assert.deepEqual(result?.mcpServers, {
    [MCP_SERVER_NAME]: { type: "stdio", command: "kalibr", args: ["mcp", "--repo", "/w/repo"] },
  });
  assert.deepEqual(result?.appendSystemPrompt, [WORKFLOW_SECTION]);
});

test("the injected server is named so a user is unlikely to have saved one by that name", () => {
  assert.equal(MCP_SERVER_NAME, "kalibr-paseo-plugin");
});

test("KALIBR_PASEO_NO_MCP=1 turns the MCP injection off and leaves the prompt section", async () => {
  assert.equal(mcpInjectionEnabled({ KALIBR_PASEO_NO_MCP: "1" }), false);
  assert.equal(mcpInjectionEnabled({ KALIBR_PASEO_NO_MCP: "0" }), true);
  assert.equal(mcpInjectionEnabled({}), true);
  const result = await withKalibr(request(), { bin: "kalibr", injectMcp: false }, yes);
  assert.deepEqual(result?.mcpServers, {});
  assert.deepEqual(result?.appendSystemPrompt, [WORKFLOW_SECTION]);
  const noPromptEither = request({
    capabilities: { tools: false, disabledTools: [], appendSystemPrompt: false, mcpServers: true },
  });
  assert.equal(await withKalibr(noPromptEither, { bin: "kalibr", injectMcp: false }, yes), undefined);
});

test("a probe that never settles is abandoned at the deadline and aborted", async () => {
  let aborted = false;
  const started = Date.now();
  const result = await withKalibr(request(), { ...opts, deadlineMs: 30 }, (_cwd, signal) => {
    signal.addEventListener("abort", () => {
      aborted = true;
    });
    return new Promise<boolean>(() => {});
  });
  assert.equal(result, undefined);
  assert.equal(aborted, true);
  assert.ok(Date.now() - started < 1_000);
});

test("an exec that never settles (a child ignoring the kill) cannot hold the open past the deadline", async () => {
  const hung = () => new Promise<{ stdout: string; stderr: string }>(() => {});
  const started = Date.now();
  const result = await withKalibr(request(), { ...opts, deadlineMs: 30 }, async (cwd, signal) => (await isKalibrRepo(hung, cwd, signal)).ok);
  assert.equal(result, undefined);
  assert.ok(Date.now() - started < 1_000);
});

test("the deadline outlasts the probe's own timeout yet stays well under Paseo's 30 s hook limit", () => {
  assert.ok(OPEN_DEADLINE_MS > PROBE_TIMEOUT_MS);
  assert.ok(OPEN_DEADLINE_MS <= 10_000);
});

test("is inert outside a kalibr repository and when the probe fails", async () => {
  assert.equal(await withKalibr(request(), opts, async () => false), undefined);
  assert.equal(await withKalibr(request(), opts, async () => Promise.reject(new Error("boom"))), undefined);
});

test("skips helpers, history reads and providers that accept neither, without probing", async () => {
  const never = async () => Promise.reject(new Error("must not probe"));
  assert.equal(await withKalibr(request({ background: true }), opts, never), undefined);
  assert.equal(await withKalibr(request({ purpose: "history" }), opts, never), undefined);
  const none = { tools: false, disabledTools: [], appendSystemPrompt: false, mcpServers: false };
  assert.equal(await withKalibr(request({ capabilities: none }), opts, never), undefined);
});

test("respects each capability and keeps what is already there", async () => {
  const onlyPrompt = request({ capabilities: { tools: false, disabledTools: [], appendSystemPrompt: true, mcpServers: false } });
  const a = await withKalibr(onlyPrompt, opts, yes);
  assert.equal(a?.mcpServers && Object.keys(a.mcpServers).length, 0);
  const existing = request({
    appendSystemPrompt: ["team rules", WORKFLOW_SECTION],
    mcpServers: { [MCP_SERVER_NAME]: { type: "stdio", command: "mine" }, other: { type: "stdio", command: "x" } },
  });
  const b = await withKalibr(existing, opts, yes);
  assert.deepEqual(b?.appendSystemPrompt, ["team rules", WORKFLOW_SECTION], "no duplicate section");
  assert.equal(b?.mcpServers && "command" in b.mcpServers[MCP_SERVER_NAME]!, true);
  assert.deepEqual(b?.mcpServers?.[MCP_SERVER_NAME], { type: "stdio", command: "mine" });
});

test("WORKFLOW_SECTION is the text of kalibr_agents_section() in crates/core/src/config.rs", () => {
  const source = readFileSync(new URL("../../../crates/core/src/config.rs", import.meta.url), "utf8");
  const body = /pub fn kalibr_agents_section\(\)[^{]*\{\s*concat!\(([\s\S]*?)\n\s*\)\s*\n\s*\}/.exec(source)?.[1];
  assert.ok(body, "kalibr_agents_section() not found");
  const literal = /^\s*"((?:[^"\\]|\\.)*)",?\s*$/gm;
  const text = [...body.matchAll(literal)]
    .map((m) => (m[1] ?? "").replace(/\\n/g, "\n").replace(/\\"/g, '"'))
    .join("");
  const unmarked = text.replace(/<!-- kalibr:(start|end) -->\n?/g, "").trim();
  assert.equal(WORKFLOW_SECTION, unmarked);
});

test("injects kalibr for codex and gemini providers according to their capabilities and KALIBR_BIN", async () => {
  const customBin = kalibrBin({ KALIBR_BIN: "/opt/bin/kalibr" });
  for (const provider of ["codex", "gemini"]) {
    const full = await withKalibr(request({ provider }), { bin: customBin, injectMcp: true }, yes);
    assert.deepEqual(full?.mcpServers, {
      [MCP_SERVER_NAME]: { type: "stdio", command: "/opt/bin/kalibr", args: ["mcp", "--repo", "/w/repo"] },
    });
    assert.deepEqual(full?.appendSystemPrompt, [WORKFLOW_SECTION]);

    const mcpOnly = await withKalibr(
      request({
        provider,
        capabilities: { tools: true, disabledTools: [], appendSystemPrompt: false, mcpServers: true },
      }),
      { bin: customBin, injectMcp: true },
      yes,
    );
    assert.deepEqual(mcpOnly?.mcpServers, {
      [MCP_SERVER_NAME]: { type: "stdio", command: "/opt/bin/kalibr", args: ["mcp", "--repo", "/w/repo"] },
    });
    assert.equal(mcpOnly?.appendSystemPrompt, undefined);
  }
});
