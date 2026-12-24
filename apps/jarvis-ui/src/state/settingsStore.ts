import { jarvisClient } from "../api";
import type { SettingsResponse, UpdateSettingsRequest } from "../types/jarvis";
import { connectionActions } from "./connectionStore";
import { createStore, useStore } from "./createStore";

export interface SettingsState {
  settings: SettingsResponse | null;
  loading: boolean;
  saving: boolean;
  error: string | null;
}

export const settingsStore = createStore<SettingsState>({
  settings: null,
  loading: false,
  saving: false,
  error: null,
});

export const settingsActions = {
  async loadSettings() {
    settingsStore.setState({ loading: true, error: null });
    try {
      const data = await jarvisClient.getSettings();
      settingsStore.setState({ settings: data, loading: false, error: null });
      return data;
    } catch (err) {
      const msg = err instanceof Error ? err.message : "Failed to load settings.";
      settingsStore.setState({ loading: false, error: msg });
      return null;
    }
  },

  async patchSettings(patch: UpdateSettingsRequest): Promise<SettingsResponse> {
    settingsStore.setState({ saving: true, error: null });
    try {
      const updated = await jarvisClient.updateSettings(patch);
      settingsStore.setState({ settings: updated, saving: false, error: null });
      connectionActions.bumpVoiceRevision();
      void connectionActions.refreshProviders(false);
      void connectionActions.refreshHarnessStatus();
      return updated;
    } catch (err) {
      const msg = err instanceof Error ? err.message : "Failed to save settings.";
      settingsStore.setState({ saving: false, error: msg });
      throw err;
    }
  },
};

export function selectBudgetsEnabled(state: SettingsState): boolean {
  return state.settings?.guardrails?.budgets_enabled ?? true;
}

export function useSettingsStore<S = SettingsState>(
  selector?: (state: SettingsState) => S
): S {
  return useStore(settingsStore, selector);
}
