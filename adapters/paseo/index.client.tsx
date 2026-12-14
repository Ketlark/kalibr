import type { PluginClientContext } from "@getpaseo/plugin/client";
import { FinishPanel } from "./client/finish-panel";

const PANEL_ID = "finish";

export default function contribute(client: PluginClientContext) {
  const cleanups: (() => void)[] = [];
  try {
    cleanups.push(
      client.addWorkspacePanel({ id: PANEL_ID, title: "Finish (kalibr)", icon: "ListChecks", Component: FinishPanel }),
    );
    // Both entry points only open the panel; the panel itself says when kalibr is unavailable.
    cleanups.push(
      client.addCommandCenterItem({
        id: "finish",
        title: "kalibr: Finish work item",
        icon: "ListChecks",
        keywords: ["deliver", "work item", "commit"],
        context: "workspace",
        onSelect({ workspaceLayout }) {
          workspaceLayout.open({ panelId: PANEL_ID });
        },
      }),
    );
    cleanups.push(
      client.addSlashCommand({
        name: "kalibr-finish",
        description: "Preview and deliver a kalibr work item as one commit",
        argumentHint: "",
        context: "workspace",
        onSubmit({ workspaceLayout }) {
          workspaceLayout.open({ panelId: PANEL_ID });
        },
      }),
    );
  } catch (error) {
    console.error("kalibr plugin failed to register its client contributions", error);
  }
  return () => {
    for (const cleanup of cleanups.splice(0)) {
      try {
        cleanup();
      } catch {
        // A cleanup must never throw into the host.
      }
    }
  };
}
