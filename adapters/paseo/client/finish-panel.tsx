import { type PluginWorkspacePanelProps, useRpc } from "@getpaseo/plugin/client";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Pressable, ScrollView, Text, TextInput, View } from "react-native";
import { contextRpc, finishStartRpc, finishStatusRpc, type FinishReportView } from "../shared/contracts";
import {
  type ActiveRun,
  MAX_POLL_FAILURES,
  POLL_MS,
  type Preview,
  canDeliver,
  canPreview,
  previewBlocker,
  restoreStatus,
  settle,
  workItemAfterRealRun,
} from "./flow";

type Context = {
  available: boolean;
  problem: string | null;
  workItem: string | null;
  directory: string | null;
  readyProblem: string | null;
  ready: { id: string; title: string }[];
};

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function FinishPanel({ workspaceId, theme, layout }: PluginWorkspacePanelProps) {
  const loadContext = useRpc(contextRpc);
  const startFinish = useRpc(finishStartRpc);
  const finishStatus = useRpc(finishStatusRpc);
  const [loading, setLoading] = useState(true);
  const [context, setContext] = useState<Context | null>(null);
  const [workItem, setWorkItem] = useState<string | null>(null);
  const [message, setMessage] = useState("");
  const [starting, setStarting] = useState(false);
  const [active, setActive] = useState<ActiveRun | null>(null);
  const [preview, setPreview] = useState<Preview | null>(null);
  const [delivery, setDelivery] = useState<FinishReportView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const startingRef = useRef(false);
  const busy = loading || starting || active !== null;

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const loaded = await loadContext({ workspaceId });
      setContext(loaded);
      if (loaded.available) {
        // Restore whatever the daemon holds: an in-flight job, preview, delivery, or failure.
        const status = await finishStatus({ workspaceId });
        const restored = restoreStatus(loaded, status);
        setWorkItem(restored.workItem);
        setMessage(restored.message);
        setActive(restored.active);
        setPreview(restored.preview);
        setDelivery(restored.delivery);
        setError(restored.error);
      }
    } catch (failure) {
      setError(describe(failure));
    } finally {
      setLoading(false);
    }
  }, [finishStatus, loadContext, workspaceId]);

  useEffect(() => {
    void load();
  }, [load]);

  // Poll the daemon-side job. A response for any run other than `active` is ignored, and so is
  // anything that arrives after this effect was cleaned up (inputs changed, panel closed).
  useEffect(() => {
    if (active === null) return;
    let cancelled = false;
    let failures = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = async () => {
      try {
        const status = await finishStatus({ workspaceId });
        if (cancelled) return;
        failures = 0;
        const outcome = settle(active, status);
        if (outcome.kind === "wait") {
          timer = setTimeout(() => void tick(), POLL_MS);
          return;
        }
        // Reload context before clearing `active` so a real run never leaves the delivered item
        // listed/selected and clearing `active` does not trigger effect cleanup mid-reload.
        let nextContext: Context | null = null;
        if (outcome.kind === "settled" && !active.dryRun) {
          try {
            nextContext = await loadContext({ workspaceId });
          } catch {
            // Keep the settled delivery or error visible even if refreshing context fails.
          }
          if (cancelled) return;
        }
        setActive(null);
        if (nextContext !== null) {
          setContext(nextContext);
        }
        if (outcome.kind === "lost") {
          setError("Lost track of the run (plugin reloaded or replaced). Check `git log` before retrying.");
        } else if (outcome.result.report === null) {
          setError(outcome.result.error ?? "kalibr returned no report");
        } else if (active.dryRun) {
          setPreview({ workItem: active.workItem, message: active.message, report: outcome.result.report });
        } else {
          setPreview(null);
          setDelivery(outcome.result.report);
          const delivered = outcome.result.report.success;
          if (delivered) setMessage("");
          if (nextContext !== null) {
            setWorkItem(workItemAfterRealRun(nextContext, { workItem: active.workItem, delivered }));
          }
        }
      } catch (failure) {
        if (cancelled) return;
        failures += 1;
        if (failures >= MAX_POLL_FAILURES) {
          setActive(null);
          setError(`Lost contact with the daemon (${describe(failure)}). The run may still be going: reopen this panel.`);
        } else {
          timer = setTimeout(() => void tick(), POLL_MS);
        }
      }
    };
    timer = setTimeout(() => void tick(), POLL_MS / 2);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [active, finishStatus, loadContext, workspaceId]);

  const run = useCallback(
    async (dryRun: boolean) => {
      if (workItem === null || busy || startingRef.current) return;
      startingRef.current = true;
      setStarting(true);
      setError(null);
      setDelivery(null);
      if (dryRun) setPreview(null);
      try {
        const answer = await startFinish({ workspaceId, workItem, message, dryRun });
        if (answer.runId === null) setError(answer.error ?? "kalibr did not start");
        else setActive({ runId: answer.runId, dryRun, workItem, message });
      } catch (failure) {
        setError(describe(failure));
      } finally {
        startingRef.current = false;
        setStarting(false);
      }
    },
    [busy, message, startFinish, workItem, workspaceId],
  );

  const s = useMemo(() => {
    const c = theme.colors;
    const size = theme.fontSize?.base ?? 14;
    return {
      screen: { padding: layout.compact ? 12 : 20, gap: 12 },
      root: { flex: 1, backgroundColor: c.surface0 },
      title: { color: c.foreground, fontSize: theme.fontSize?.lg ?? 16, fontWeight: "600" as const },
      text: { color: c.foreground, fontSize: size },
      muted: { color: c.foregroundMuted, fontSize: size },
      mono: { color: c.foreground, fontSize: theme.fontSize?.code ?? 12, fontFamily: "monospace" },
      input: {
        color: c.foreground,
        fontSize: size,
        borderWidth: 1,
        borderColor: c.foregroundMuted,
        borderRadius: 6,
        padding: 8,
      },
      button: {
        borderWidth: 1,
        borderColor: c.foregroundMuted,
        borderRadius: 6,
        paddingHorizontal: 10,
        paddingVertical: layout.compact ? 12 : 10,
      },
    };
  }, [theme, layout.compact]);

  const button = (label: string, onPress: () => void, enabled: boolean) => (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={label}
      disabled={!enabled}
      onPress={onPress}
      style={[s.button, enabled ? null : { opacity: 0.4 }]}
    >
      <Text style={s.text}>{label}</Text>
    </Pressable>
  );

  const reportView = (report: FinishReportView) => (
    <View style={{ gap: 8 }}>
      <Text style={s.title}>
        {report.dry_run ? "Preview" : "Delivery"} of {report.work_item}:{" "}
        {report.success ? (report.dry_run ? "ready to deliver" : "delivered") : "refused"}
      </Text>
      {report.steps.map((step) => (
        <Text key={step.step} style={s.mono}>
          {step.step}: {step.status}
          {step.detail ? ` (${step.detail})` : ""}
        </Text>
      ))}
      {report.review_status ? <Text style={s.text}>Review: {report.review_status}</Text> : null}
      {report.commit ? <Text style={s.mono}>Commit: {report.commit}</Text> : null}
      {report.commit_paths.length > 0 ? (
        <View>
          <Text style={s.muted}>Paths in the delivery commit ({report.commit_paths.length}):</Text>
          {report.commit_paths.map((path) => (
            <Text key={path} style={s.mono}>
              {path}
            </Text>
          ))}
        </View>
      ) : null}
      {!report.success ? (
        <View style={{ gap: 4 }}>
          <Text style={s.text}>
            Reason: {report.reason ?? "unknown"}
            {report.failed_step ? ` (step ${report.failed_step})` : ""}
          </Text>
          {report.message ? <Text style={s.text}>{report.message}</Text> : null}
          {report.recovery_hint ? <Text style={s.text}>Hint: {report.recovery_hint}</Text> : null}
        </View>
      ) : null}
    </View>
  );

  const previewCurrent = preview !== null && preview.workItem === workItem && preview.message === message;
  const items = context
    ? [...new Set([...(workItem ? [workItem] : []), ...context.ready.map((item) => item.id)])]
    : [];

  return (
    <View style={s.root}>
      <ScrollView contentContainerStyle={s.screen} keyboardShouldPersistTaps="handled">
        <Text style={s.title}>Finish work item (kalibr)</Text>
        {loading && context === null ? <Text style={s.muted}>Asking kalibr…</Text> : null}
        {context !== null && !context.available ? (
          <View style={{ gap: 8 }}>
            <Text style={s.text}>kalibr is not available in this workspace.</Text>
            <Text style={s.muted}>{context.problem}</Text>
            {button("Check again", () => void load(), !loading)}
          </View>
        ) : null}
        {context?.available ? (
          <View style={{ gap: 10 }}>
            {context.directory ? <Text style={s.mono}>Repository: {context.directory}</Text> : null}
            <Text style={s.muted}>Work item</Text>
            {context.readyProblem ? <Text style={s.text}>kalibr ready failed: {context.readyProblem}</Text> : null}
            {items.length === 0 ? <Text style={s.text}>No ready work item (kalibr ready is empty).</Text> : null}
            {items.map((id) => {
              const title = context.ready.find((item) => item.id === id)?.title;
              return (
                <Pressable
                  key={id}
                  accessibilityRole="button"
                  accessibilityLabel={`Select ${id}`}
                  disabled={busy}
                  onPress={() => setWorkItem(id)}
                  style={[s.button, workItem === id ? { borderWidth: 2 } : null, busy ? { opacity: 0.6 } : null]}
                >
                  <Text style={s.text}>
                    {workItem === id ? "● " : "○ "}
                    {title ? `${id}: ${title}` : id}
                  </Text>
                </Pressable>
              );
            })}
            <Text style={s.muted}>Conventional Commit message</Text>
            <TextInput
              value={message}
              onChangeText={setMessage}
              editable={!busy}
              placeholder="feat(scope): subject"
              placeholderTextColor={theme.colors.foregroundMuted}
              autoCapitalize="none"
              autoCorrect={false}
              style={s.input}
            />
            {active !== null ? (
              <Text style={s.muted}>
                {active.dryRun
                  ? "Running the dry run…"
                  : `Delivering ${active.workItem}: the gate runs now, this can take a while…`}
              </Text>
            ) : null}
            {error ? <Text style={s.text}>{error}</Text> : null}
            {!busy && previewBlocker(workItem, message) !== null ? (
              <Text style={s.muted}>{previewBlocker(workItem, message)}</Text>
            ) : null}
            {button("Preview (dry run)", () => void run(true), canPreview(workItem, message, busy))}
            {preview !== null ? (
              <View style={{ gap: 8 }}>
                {reportView(preview.report)}
                {!previewCurrent ? (
                  <Text style={s.muted}>The inputs changed since this preview: preview again to deliver.</Text>
                ) : null}
              </View>
            ) : null}
            {button(
              preview ? `Deliver ${preview.workItem} (one commit)` : "Deliver (preview first)",
              () => void run(false),
              canDeliver(preview, workItem, message, busy),
            )}
            {delivery !== null ? reportView(delivery) : null}
          </View>
        ) : null}
        {context === null && error ? (
          <View style={{ gap: 8 }}>
            <Text style={s.text}>{error}</Text>
            {button("Retry", () => void load(), !loading)}
          </View>
        ) : null}
      </ScrollView>
    </View>
  );
}
