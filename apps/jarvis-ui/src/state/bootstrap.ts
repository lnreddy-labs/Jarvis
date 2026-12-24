import type { SurfaceId } from "../types/jarvis";
import { activityActions } from "./activityStore";
import { browserActions } from "./browserStore";
import { chatActions, chatStore } from "./chatStore";
import { connectionActions } from "./connectionStore";
import { missionsActions } from "./missionsStore";
import { navigationStore } from "./navigationStore";
import { settingsActions } from "./settingsStore";
import { workforceActions } from "./workforceStore";

/**
 * Staged startup hydration:
 * 1. Check daemon health.
 * 2. Hydrate critical shell slices (providers, harness, threads, agents,
 *    approvals, clarifications, runs, swarms, missions).
 * 3. Hydrate secondary data needed for the active surface & sidebar strip
 *    without firing unnecessary global storms on every event.
 */
export async function hydrateCriticalShell(): Promise<void> {
  const ok = await connectionActions.checkHealth();
  if (!ok) return;

  const [mainThread] = await Promise.all([
    chatActions.ensureMainStreamThread(true),
    settingsActions.loadSettings(),
    connectionActions.refreshProviders(false),
    connectionActions.refreshHarnessStatus(),
    workforceActions.refreshAgents(),
    missionsActions.refreshSwarms(),
    missionsActions.refreshMissions(),
    missionsActions.refreshAutomations(),
    activityActions.refreshApprovals(),
    activityActions.refreshClarifications(),
    activityActions.refreshRuns(),
    activityActions.refreshSubagents(),
    browserActions.refreshStatus(),
  ]);

  await chatActions.refreshThreads();

  if (mainThread && !chatStore.getState().selectedThreadId) {
    chatStore.setState({ selectedThreadId: mainThread.id });
  }

  const { selectedThreadId, secondaryThreadId } = chatStore.getState();
  const { splitMode, activeSurface } = navigationStore.getState();
  if (selectedThreadId) {
    void chatActions.refreshMessages(selectedThreadId, false);
  }
  if (splitMode && secondaryThreadId) {
    void chatActions.refreshMessages(secondaryThreadId, true);
  }

  // Secondary background hydration (sidebar quota strip, preferences, active surface)
  void Promise.all([
    connectionActions.refreshTodayUsage(),
    connectionActions.refreshAccountQuota(false),
    workforceActions.refreshMemories(),
    workforceActions.refreshIntegrations(),
    activityActions.refreshRules(),
    activityActions.refreshA2ATasks(),
  ]);

  void hydrateForSurface(activeSurface);
}

export async function hydrateForSurface(surface: SurfaceId): Promise<void> {
  switch (surface) {
    case "home":
      void missionsActions.refreshMissions();
      void missionsActions.refreshDeliverables();
      break;
    case "chat":
      if (!chatStore.getState().mainStreamThreadId) {
        void chatActions.ensureMainStreamThread(true);
      }
      void chatActions.refreshThreads();
      void activityActions.refreshA2ATasks();
      break;
    case "missions":
      void Promise.all([
        missionsActions.refreshMissions(),
        missionsActions.refreshDeliverables(),
        missionsActions.refreshSwarms(),
      ]);
      break;
    case "schedule":
      void Promise.all([
        missionsActions.refreshAutomations(),
        missionsActions.refreshMissions(),
        workforceActions.refreshIntegrations(),
      ]);
      break;
    case "workforce":
      void Promise.all([
        workforceActions.refreshAgents(),
        workforceActions.refreshTemplates(),
        workforceActions.refreshMemories(),
        workforceActions.refreshIntegrations(),
      ]);
      break;
    case "activity":
      void Promise.all([
        activityActions.refreshApprovals(),
        activityActions.refreshClarifications(),
        activityActions.refreshRules(),
        activityActions.refreshTraces(),
        activityActions.refreshSubagents(),
        activityActions.refreshRuns(),
        activityActions.refreshEvents(),
        activityActions.refreshMetrics(),
      ]);
      break;
    case "settings":
      void Promise.all([
        settingsActions.loadSettings(),
        workforceActions.refreshIntegrations(),
        activityActions.refreshRules(),
      ]);
      break;
  }
}
