import React from "react";
import { IntegrationsPanel } from "../../components/IntegrationsPanel";
import { SettingsModal } from "../../components/SettingsModal";
import { activityActions, useActivityStore } from "../../state/activityStore";
import { chatActions, useChatStore } from "../../state/chatStore";
import { connectionActions, useConnectionStore } from "../../state/connectionStore";
import {
  navigationActions,
  SURFACE_LABELS,
  useNavigationStore,
} from "../../state/navigationStore";
import { settingsActions } from "../../state/settingsStore";
import { useWorkforceStore, workforceActions } from "../../state/workforceStore";
import type { SettingsSection } from "../../types/jarvis";
import { AutonomyRulesSettings } from "./AutonomyRulesSettings";
import { GuardrailsBudgetSettings } from "./GuardrailsBudgetSettings";
import "./CalmSettings.css";

export const SettingsSurface: React.FC = () => {
  const { settingsSection, previousSurface, themePreference } = useNavigationStore();
  const { connected, providersStatus } = useConnectionStore();
  const { preferredName, integrations } = useWorkforceStore();
  const newThreadDefaults = useChatStore((s) => s.newThreadDefaults);
  const { metrics, runs, replayingRunId } = useActivityStore();

  const renderCustomSection = (sec: SettingsSection) => {
    if (sec === "mcp") {
      return (
        <IntegrationsPanel
          integrations={integrations}
          metrics={metrics}
          runs={runs}
          replayingRunId={replayingRunId}
          onRefresh={workforceActions.refreshIntegrations}
          onReplayRun={async (runId) => {
            const replayed = await activityActions.replayRun(runId);
            chatActions.selectThread(replayed.thread_id, true);
          }}
        />
      );
    }
    if (sec === "guardrails" || sec === "autonomy") {
      return (
        <div className="calm-stacked-wrap">
          <GuardrailsBudgetSettings />
          <div className="calm-section-divider" />
          <AutonomyRulesSettings />
        </div>
      );
    }
    return null;
  };

  return (
    <div className="sf-settings-surface">
      <SettingsModal
        open
        embedded
        activeSection={settingsSection}
        onSectionChange={(sec) => navigationActions.openSurface("settings", { subTab: sec })}
        renderCustomSection={renderCustomSection}
        backLabel={SURFACE_LABELS[previousSurface] ?? "Home"}
        onClose={navigationActions.closeSettings}
        connected={connected}
        preferredName={preferredName}
        onSavePreferredName={workforceActions.savePreferredName}
        themePreference={themePreference}
        onSetTheme={navigationActions.setTheme}
        newThreadDefaults={newThreadDefaults}
        onUpdateNewThreadDefaults={chatActions.updateNewThreadDefaults}
        providersStatus={providersStatus}
        onSelectProvider={connectionActions.selectProvider}
        onRefreshProviders={() => connectionActions.refreshProviders(true)}
        onSettingsMutated={() => {
          connectionActions.bumpVoiceRevision();
          void settingsActions.loadSettings();
          void connectionActions.refreshProviders(false);
        }}
      />
    </div>
  );
};
