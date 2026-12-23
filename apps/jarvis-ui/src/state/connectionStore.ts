import { jarvisClient } from "../api";
import type {
  AccountQuotaResponse,
  GlobalUsageResponse,
  HarnessStatusResponse,
  ProvidersStatusResponse,
} from "../types/jarvis";
import { createStore, useStore } from "./createStore";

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
}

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

export const connectionActions = {
  setConnected(connected: boolean) {
    connectionStore.setState({ connected });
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
      connectionStore.setState({ connected: false });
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

export function useConnectionStore<S = ConnectionState>(
  selector?: (state: ConnectionState) => S
): S {
  return useStore(connectionStore, selector);
}
