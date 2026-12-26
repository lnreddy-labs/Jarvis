import { jarvisClient } from "../api";
import { reconnectDaemonWebSockets } from "../api/http";
import {
  getDaemonBaseUrl,
  getDaemonConnection,
  resetDaemonConnection,
  saveDaemonConnection,
  testDaemonConnection,
  type DaemonConnectionProfile,
  type DaemonConnectionTestResult,
  type DaemonMode,
} from "../lib/daemonConnection";
import type {
  AccountQuotaResponse,
  GlobalUsageResponse,
  HarnessStatusResponse,
  ProvidersStatusResponse,
} from "../types/jarvis";
import { activityStore } from "./activityStore";
import { chatStore } from "./chatStore";
import { createStore, useStore } from "./createStore";

function clearStreamingBuffersOnDisconnect(): void {
  chatStore.setState((prev) => {
    if (
      Object.keys(prev.streamingByThread).length === 0 &&
      Object.keys(prev.reasoningByThread).length === 0
    ) {
      return prev;
    }
    return {
      ...prev,
      streamingByThread: {},
      reasoningByThread: {},
    };
  });
  activityStore.setState((prev) => {
    if (
      Object.keys(prev.subagentStreamingById).length === 0 &&
      Object.keys(prev.subagentReasoningById).length === 0
    ) {
      return prev;
    }
    return {
      ...prev,
      subagentStreamingById: {},
      subagentReasoningById: {},
    };
  });
}

export interface ConnectionState {
  connected: boolean;
  providerName: string;
  providersStatus: ProvidersStatusResponse | null;
  switchingProvider: boolean;
  refreshingProviders: boolean;
  harnessStatus: HarnessStatusResponse | null;
  todayUsage: GlobalUsageResponse | null;
  accountQuota: AccountQuotaResponse | null;
  voiceRevision: number;
  daemonMode: DaemonMode;
  daemonUrl: string;
  isRemoteDaemon: boolean;
  daemonHasToken: boolean;
  reconnectingDaemon: boolean;
  connectionRevision: number;
}

const initialProfile = getDaemonConnection();
const initialDaemonUrl = getDaemonBaseUrl(initialProfile);

export const connectionStore = createStore<ConnectionState>({
  connected: false,
  providerName: "...",
  providersStatus: null,
  switchingProvider: false,
  refreshingProviders: false,
  harnessStatus: null,
  todayUsage: null,
  accountQuota: null,
  voiceRevision: 0,
  daemonMode: initialProfile.mode,
  daemonUrl: initialDaemonUrl,
  isRemoteDaemon: initialProfile.mode === "remote",
  daemonHasToken: Boolean(initialProfile.apiToken.trim()),
  reconnectingDaemon: false,
  connectionRevision: 0,
});

export function selectAvailableModels(providersStatus: ProvidersStatusResponse | null): string[] {
  if (!providersStatus) return [];
  const active =
    providersStatus.providers.find(
      (p) => p.active || p.id === providersStatus.active_provider
    ) ?? providersStatus.providers[0];
  const models: string[] = [];
  const seen = new Set<string>();
  const add = (m?: string | null) => {
    const trimmed = m?.trim();
    if (trimmed && !seen.has(trimmed)) {
      seen.add(trimmed);
      models.push(trimmed);
    }
  };
  for (const m of active?.available_models ?? []) add(m);
  add(providersStatus.active_model);
  add(active?.default_model);
  return models;
}

async function applyAndReconnect(
  saved: DaemonConnectionProfile
): Promise<{
  connected: boolean;
  profile: DaemonConnectionProfile;
  url: string;
  testResult: DaemonConnectionTestResult;
}> {
  const nextUrl = getDaemonBaseUrl(saved);
  const wasConnected = connectionStore.getState().connected;

  connectionStore.setState((prev) => ({
    ...prev,
    connected: false,
    reconnectingDaemon: true,
    daemonMode: saved.mode,
    daemonUrl: nextUrl,
    isRemoteDaemon: saved.mode === "remote",
    daemonHasToken: Boolean(saved.apiToken.trim()),
    providerName: "...",
    providersStatus: null,
    harnessStatus: null,
    todayUsage: null,
    accountQuota: null,
    connectionRevision: prev.connectionRevision + 1,
    voiceRevision: prev.voiceRevision + 1,
  }));
  if (wasConnected) {
    clearStreamingBuffersOnDisconnect();
  }

  // Tear down any open WebSockets bound to the previous daemon so auto-reconnect picks up the new URL/token.
  reconnectDaemonWebSockets();

  // Brief yield so close events from previous sockets settle before fresh hydration updates `connected`.
  if (typeof window !== "undefined") {
    await new Promise<void>((resolve) => window.setTimeout(resolve, 60));
  }

  let testResult: DaemonConnectionTestResult;
  try {
    testResult = await testDaemonConnection(nextUrl, saved.apiToken);
    if (testResult.ok) {
      const { hydrateCriticalShell } = await import("./bootstrap");
      await hydrateCriticalShell();
    } else {
      connectionActions.setConnected(false);
    }
  } catch (err) {
    connectionActions.setConnected(false);
    testResult = {
      ok: false,
      reachable: false,
      authOk: false,
      status: "error",
      latencyMs: null,
      resolvedUrl: nextUrl,
      message: err instanceof Error ? err.message : "Failed to connect to daemon",
    };
  } finally {
    connectionStore.setState({ reconnectingDaemon: false });
  }

  return {
    connected: testResult.ok && connectionStore.getState().connected,
    profile: saved,
    url: nextUrl,
    testResult,
  };
}

export const connectionActions = {
  setConnected(connected: boolean) {
    const wasConnected = connectionStore.getState().connected;
    connectionStore.setState({ connected });
    if (wasConnected && !connected) {
      clearStreamingBuffersOnDisconnect();
    }
  },

  syncDaemonConnection() {
    const profile = getDaemonConnection();
    const url = getDaemonBaseUrl(profile);
    connectionStore.setState({
      daemonMode: profile.mode,
      daemonUrl: url,
      isRemoteDaemon: profile.mode === "remote",
      daemonHasToken: Boolean(profile.apiToken.trim()),
    });
  },

  async applyDaemonConnection(profile: Partial<DaemonConnectionProfile>) {
    const saved = saveDaemonConnection(profile);
    return applyAndReconnect(saved);
  },

  async resetToLocalDaemon() {
    const clean = resetDaemonConnection();
    return applyAndReconnect(clean);
  },

  async checkHealth(): Promise<boolean> {
    try {
      const health = await jarvisClient.health();
      connectionStore.setState({
        connected: true,
        providerName: health.default_provider,
      });
      return true;
    } catch {
      connectionActions.setConnected(false);
      return false;
    }
  },

  async refreshProviders(force = false) {
    if (force) connectionStore.setState({ refreshingProviders: true });
    try {
      const data = await jarvisClient.listProviders(force);
      connectionStore.setState({
        providersStatus: data,
        providerName: data.active_label || data.active_provider,
      });
    } catch {
      // ignore transient error
    } finally {
      if (force) connectionStore.setState({ refreshingProviders: false });
    }
  },

  async selectProvider(provider: string, model?: string) {
    connectionStore.setState({ switchingProvider: true });
    try {
      const updated = await jarvisClient.selectProvider(provider, model);
      connectionStore.setState({
        providersStatus: updated,
        providerName: updated.active_label || updated.active_provider,
      });
    } finally {
      connectionStore.setState({ switchingProvider: false });
    }
  },

  async refreshHarnessStatus() {
    try {
      const status = await jarvisClient.getHarnessStatus();
      connectionStore.setState({ harnessStatus: status });
    } catch {
      // ignore
    }
  },

  async refreshTodayUsage() {
    try {
      const usage = await jarvisClient.getGlobalUsage("today");
      connectionStore.setState({ todayUsage: usage });
    } catch {
      // ignore
    }
  },

  async refreshAccountQuota(force = false) {
    try {
      const quota = await jarvisClient.getAccountQuota(force);
      connectionStore.setState({ accountQuota: quota });
    } catch {
      // ignore
    }
  },

  setAccountQuota(quota: AccountQuotaResponse) {
    connectionStore.setState({ accountQuota: quota });
  },

  bumpVoiceRevision() {
    connectionStore.setState((prev) => ({ ...prev, voiceRevision: prev.voiceRevision + 1 }));
  },
};

export const applyDaemonConnection = connectionActions.applyDaemonConnection;

export function useConnectionStore<S = ConnectionState>(
  selector?: (state: ConnectionState) => S
): S {
  return useStore(connectionStore, selector);
}
