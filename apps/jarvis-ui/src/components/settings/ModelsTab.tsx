import React, { useCallback, useEffect, useMemo, useState } from "react";
import { jarvisClient } from "../../lib/client";
import type { ProvidersStatusResponse, SettingsResponse } from "../../types/jarvis";
import type { ByokPreset } from "./types";

const BYOK_PRESETS: ByokPreset[] = [
  {
    id: "gemini",
    label: "Gemini",
    type: "openai",
    wire_api: "completions",
    base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
    api_key_env: "GEMINI_API_KEY",
  },
  {
    id: "openai",
    label: "OpenAI",
    type: "openai",
    wire_api: "completions",
    base_url: "https://api.openai.com/v1",
    api_key_env: "OPENAI_API_KEY",
  },
  {
    id: "azure",
    label: "Azure OpenAI",
    type: "azure",
    wire_api: "completions",
    base_url: "https://YOUR-RESOURCE.openai.azure.com",
    api_key_env: "AZURE_OPENAI_API_KEY",
    azure_api_version: "2024-10-21",
  },
  {
    id: "anthropic",
    label: "Anthropic",
    type: "anthropic",
    wire_api: "completions",
    base_url: "https://api.anthropic.com",
    api_key_env: "ANTHROPIC_API_KEY",
  },
  {
    id: "ollama",
    label: "Ollama (Local)",
    type: "openai",
    wire_api: "completions",
    base_url: "http://127.0.0.1:11434/v1",
    api_key_env: "",
  },
];

function resolveInitialByokType(
  raw?: string | null
): "openai" | "azure" | "anthropic" {
  const lower = raw?.toLowerCase();
  return lower === "azure" || lower === "anthropic" ? lower : "openai";
}

export interface ModelsTabProps {
  connected: boolean;
  settings: SettingsResponse | null;
  providersStatus: ProvidersStatusResponse | null;
  onSelectProvider: (provider: string, model?: string) => Promise<void>;
  onRefreshProviders: () => Promise<void>;
  onUpdateSettingsState: React.Dispatch<React.SetStateAction<SettingsResponse | null>>;
  onSettingsMutated?: () => void;
  onOpenSecretInVault: (secretName?: string) => void;
  onFlashSaved: (msg?: string) => void;
  onError: (msg: string | null) => void;
}

export const ModelsTab: React.FC<ModelsTabProps> = ({
  connected,
  settings,
  providersStatus,
  onSelectProvider,
  onRefreshProviders,
  onUpdateSettingsState,
  onSettingsMutated,
  onOpenSecretInVault,
  onFlashSaved,
  onError,
}) => {
  const [refreshingModels, setRefreshingModels] = useState(false);
  const [switchingModel, setSwitchingModel] = useState(false);

  // Copilot Native <-> BYOK switcher state
  const [copilotUiMode, setCopilotUiMode] = useState<"github" | "byok">(() =>
    settings?.copilot?.mode === "byok" ? "byok" : "github"
  );
  const [byokType, setByokType] = useState<"openai" | "azure" | "anthropic">(() =>
    settings?.copilot?.byok
      ? resolveInitialByokType(settings.copilot.byok.type)
      : "openai"
  );
  const [byokWireApi, setByokWireApi] = useState<"completions" | "responses">(() =>
    settings?.copilot?.byok?.wire_api === "responses" ? "responses" : "completions"
  );
  const [byokBaseUrl, setByokBaseUrl] = useState(
    () =>
      settings?.copilot?.byok
        ? (settings.copilot.byok.base_url ?? "")
        : "https://generativelanguage.googleapis.com/v1beta/openai"
  );
  const [byokApiKeyEnv, setByokApiKeyEnv] = useState(
    () =>
      settings?.copilot?.byok
        ? (settings.copilot.byok.api_key_env ?? "")
        : "GEMINI_API_KEY"
  );
  const [byokAzureVersion, setByokAzureVersion] = useState(
    () => settings?.copilot?.byok?.azure_api_version ?? ""
  );
  const [savingCopilot, setSavingCopilot] = useState(false);
  const [checkingCopilotAuth, setCheckingCopilotAuth] = useState(false);

  const syncCopilotDraft = useCallback((data: SettingsResponse) => {
    const cp = data.copilot;
    if (!cp) return;
    setCopilotUiMode(cp.mode === "byok" ? "byok" : "github");
    if (cp.byok) {
      setByokType(resolveInitialByokType(cp.byok.type));
      setByokWireApi(cp.byok.wire_api === "responses" ? "responses" : "completions");
      setByokBaseUrl(cp.byok.base_url ?? "");
      setByokApiKeyEnv(cp.byok.api_key_env ?? "");
      setByokAzureVersion(cp.byok.azure_api_version ?? "");
    }
  }, []);

  useEffect(() => {
    if (settings) {
      syncCopilotDraft(settings);
    }
  }, [settings?.copilot?.mode, settings?.copilot?.byok, syncCopilotDraft]);

  const activeProviderObj = useMemo(() => {
    if (!providersStatus) return null;
    return (
      providersStatus.providers.find((p) => p.id === providersStatus.active_provider) ??
      providersStatus.providers[0] ??
      null
    );
  }, [providersStatus]);

  const activeProviderModels = useMemo(() => {
    if (!activeProviderObj) return [];
    const list = [...activeProviderObj.available_models];
    if (
      providersStatus?.active_model &&
      !list.includes(providersStatus.active_model)
    ) {
      list.unshift(providersStatus.active_model);
    }
    return list;
  }, [activeProviderObj, providersStatus]);

  const handleChangeProvider = async (nextProviderId: string) => {
    if (!providersStatus) return;
    const target = providersStatus.providers.find((p) => p.id === nextProviderId);
    const nextModel = target?.default_model || target?.available_models[0];
    setSwitchingModel(true);
    onError(null);
    try {
      await onSelectProvider(nextProviderId, nextModel);
      onFlashSaved("Default model saved");
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to switch provider");
    } finally {
      setSwitchingModel(false);
    }
  };

  const handleChangeModel = async (nextModel: string) => {
    if (!providersStatus) return;
    setSwitchingModel(true);
    onError(null);
    try {
      await onSelectProvider(providersStatus.active_provider, nextModel);
      onFlashSaved("Default model saved");
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to switch model");
    } finally {
      setSwitchingModel(false);
    }
  };

  const handleRefreshModels = async () => {
    setRefreshingModels(true);
    onError(null);
    try {
      await onRefreshProviders();
      const fresh = await jarvisClient.getSettings();
      onUpdateSettingsState(fresh);
      syncCopilotDraft(fresh);
      onFlashSaved("Models refreshed");
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to refresh models");
    } finally {
      setRefreshingModels(false);
    }
  };

  const handleSelectCopilotMode = async (nextMode: "github" | "byok") => {
    setCopilotUiMode(nextMode);
    const savedMode = settings?.copilot.mode === "byok" ? "byok" : "github";
    if (nextMode === savedMode) return;

    // Switching to BYOK when no Base URL is configured yet: show form so user can pick a preset/URL first
    if (nextMode === "byok" && !settings?.copilot.byok?.base_url?.trim()) {
      return;
    }

    setSavingCopilot(true);
    onError(null);
    try {
      const updated = await jarvisClient.updateSettings({
        copilot: { mode: nextMode },
      });
      onUpdateSettingsState(updated);
      syncCopilotDraft(updated);
      await onRefreshProviders();
      // Reload settings so cached native auth populated during model discovery is shown immediately
      const refreshed = await jarvisClient.getSettings();
      onUpdateSettingsState(refreshed);
      syncCopilotDraft(refreshed);
      onSettingsMutated?.();
      onFlashSaved(
        nextMode === "github"
          ? "Switched to GitHub Copilot"
          : "Switched to Copilot BYOK"
      );
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to switch Copilot mode");
    } finally {
      setSavingCopilot(false);
    }
  };

  const handleSaveCopilotByok = async () => {
    const trimmedUrl = byokBaseUrl.trim();
    if (!trimmedUrl) {
      onError("Enter a BYOK Base URL (or choose a preset above).");
      return;
    }
    setSavingCopilot(true);
    onError(null);
    try {
      const updated = await jarvisClient.updateSettings({
        copilot: {
          mode: "byok",
          byok: {
            type: byokType,
            wire_api: byokWireApi,
            base_url: trimmedUrl,
            api_key_env: byokApiKeyEnv.trim(),
            azure_api_version: byokType === "azure" ? byokAzureVersion.trim() : "",
          },
        },
      });
      onUpdateSettingsState(updated);
      syncCopilotDraft(updated);
      await onRefreshProviders();
      onSettingsMutated?.();
      onFlashSaved("Copilot BYOK saved");
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to save Copilot BYOK settings");
    } finally {
      setSavingCopilot(false);
    }
  };

  const handleApplyByokPreset = (preset: ByokPreset) => {
    setByokType(preset.type);
    setByokWireApi(preset.wire_api);
    setByokBaseUrl(preset.base_url);
    setByokApiKeyEnv(preset.api_key_env);
    setByokAzureVersion(preset.azure_api_version ?? "");
  };

  const handleCheckCopilotAuth = async () => {
    setCheckingCopilotAuth(true);
    onError(null);
    try {
      const auth = await jarvisClient.checkCopilotAuthStatus();
      onUpdateSettingsState((prev) =>
        prev
          ? {
              ...prev,
              copilot: {
                ...prev.copilot,
                native_auth: auth,
              },
            }
          : prev
      );
      if (auth.is_authenticated) {
        await onRefreshProviders();
        const refreshed = await jarvisClient.getSettings();
        onUpdateSettingsState(refreshed);
        syncCopilotDraft(refreshed);
        onFlashSaved(auth.login ? `Signed in as @${auth.login}` : "Copilot authenticated");
      }
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to check Copilot auth status");
    } finally {
      setCheckingCopilotAuth(false);
    }
  };

  return (
    <>
      <div className="settings-group">
        <div className="settings-group-label-row">
          <span className="settings-group-label">Provider &amp; default model</span>
          <button
            type="button"
            className="settings-text-btn"
            disabled={refreshingModels || !connected}
            onClick={() => void handleRefreshModels()}
          >
            {refreshingModels ? "Refreshing…" : "Refresh models"}
          </button>
        </div>

        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">Provider</div>
            <div className="settings-row-desc">
              Unified AgentHarness for threads, tools, MCPs, and subagents
            </div>
          </div>
          <div className="settings-row-control">
            <select
              className="settings-select"
              value="copilot"
              disabled={switchingModel || !providersStatus}
              onChange={(e) => void handleChangeProvider(e.target.value)}
            >
              <option value="copilot">Copilot SDK</option>
            </select>
          </div>
        </div>

        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">Model</div>
            <div className="settings-row-desc">
              {copilotUiMode === "github"
                ? "Models from your GitHub Copilot subscription"
                : "Models from your configured BYOK endpoint"}
            </div>
          </div>
          <div className="settings-row-control">
            <select
              className="settings-select"
              value={providersStatus?.active_model ?? ""}
              disabled={switchingModel || activeProviderModels.length === 0}
              onChange={(e) => void handleChangeModel(e.target.value)}
            >
              {activeProviderModels.map((m) => (
                <option key={m} value={m}>
                  {m}
                </option>
              ))}
            </select>
          </div>
        </div>
      </div>

      {settings?.copilot && (
        <div className="settings-group">
          <div className="settings-group-label-row">
            <span className="settings-group-label">Copilot SDK authentication</span>
            {copilotUiMode === "github" && (
              <button
                type="button"
                className="settings-text-btn"
                disabled={checkingCopilotAuth || savingCopilot || !connected}
                onClick={() => void handleCheckCopilotAuth()}
              >
                {checkingCopilotAuth ? "Checking…" : "Check auth"}
              </button>
            )}
          </div>

          <div className="settings-row">
            <div className="settings-row-info">
              <div className="settings-row-title">Authentication mode</div>
              <div className="settings-row-desc">
                Models in the thread composer update automatically based on this selection
              </div>
            </div>
            <div className="settings-row-control">
              <div className="settings-segmented">
                <button
                  type="button"
                  disabled={savingCopilot || !connected}
                  className={`settings-seg-btn ${copilotUiMode === "github" ? "is-active" : ""}`}
                  onClick={() => void handleSelectCopilotMode("github")}
                >
                  GitHub Copilot
                </button>
                <button
                  type="button"
                  disabled={savingCopilot || !connected}
                  className={`settings-seg-btn ${copilotUiMode === "byok" ? "is-active" : ""}`}
                  onClick={() => void handleSelectCopilotMode("byok")}
                >
                  BYOK
                </button>
              </div>
            </div>
          </div>

          {copilotUiMode === "github" ? (
            <div className="settings-copilot-card">
              <div className="settings-copilot-auth-row">
                <div className="settings-row-info">
                  <div className="settings-row-title">
                    <span
                      className={`settings-status-dot ${
                        settings.copilot.mock_mode ||
                        settings.copilot.native_auth?.is_authenticated ||
                        settings.copilot.github_token_configured
                          ? "is-ok"
                          : settings.copilot.native_auth?.is_authenticated === false
                            ? "is-warn"
                            : "is-muted"
                      }`}
                    />
                    <span>
                      {settings.copilot.mock_mode
                        ? "Mock mode enabled"
                        : settings.copilot.native_auth?.is_authenticated
                          ? settings.copilot.native_auth.login
                            ? `Signed in as @${settings.copilot.native_auth.login}`
                            : "GitHub Copilot authenticated"
                          : settings.copilot.native_auth?.is_authenticated === false
                            ? "Not signed in to GitHub Copilot"
                            : settings.copilot.github_token_configured
                              ? "Using GITHUB_TOKEN from Secrets / .env"
                              : "Using local GitHub Copilot CLI login"}
                    </span>
                    {settings.copilot.native_auth?.auth_type && (
                      <span className="settings-badge-subtle">
                        {settings.copilot.native_auth.auth_type}
                      </span>
                    )}
                  </div>
                  <div className="settings-row-desc">
                    {settings.copilot.native_auth?.is_authenticated === false
                      ? settings.copilot.native_auth.status_message ||
                        "Run `copilot /login` or `gh auth login`, or configure GITHUB_TOKEN in Secrets, then click Check auth."
                      : "Uses your personal or Enterprise Copilot subscription. Click Refresh models to discover all org-enabled models."}
                  </div>
                </div>
                <button
                  type="button"
                  className="settings-secret-link"
                  onClick={() => onOpenSecretInVault("GITHUB_TOKEN")}
                >
                  Manage in Secrets →
                </button>
              </div>
              {settings.copilot.byok?.base_url && (
                <div className="settings-copilot-footnote">
                  Your saved BYOK config (<code>{settings.copilot.byok.base_url}</code>) is preserved if you switch back.
                </div>
              )}
            </div>
          ) : (
            <div className="settings-copilot-card">
              <div className="settings-preset-row">
                <span className="settings-preset-label">Presets:</span>
                {BYOK_PRESETS.map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    className={`settings-preset-chip ${
                      byokBaseUrl.trim() === preset.base_url ? "is-active" : ""
                    }`}
                    onClick={() => handleApplyByokPreset(preset)}
                  >
                    {preset.label}
                  </button>
                ))}
              </div>

              <div className="settings-byok-grid">
                <label className="settings-byok-field">
                  <span>Provider type</span>
                  <select
                    className="settings-select"
                    value={byokType}
                    onChange={(e) =>
                      setByokType(e.target.value as "openai" | "azure" | "anthropic")
                    }
                  >
                    <option value="openai">OpenAI-compatible</option>
                    <option value="azure">Azure OpenAI</option>
                    <option value="anthropic">Anthropic</option>
                  </select>
                </label>

                {byokType !== "anthropic" && (
                  <label className="settings-byok-field">
                    <span>Wire API</span>
                    <select
                      className="settings-select"
                      value={byokWireApi}
                      onChange={(e) =>
                        setByokWireApi(e.target.value as "completions" | "responses")
                      }
                    >
                      <option value="completions">Chat Completions</option>
                      <option value="responses">Responses API</option>
                    </select>
                  </label>
                )}

                <label className="settings-byok-field settings-byok-field-full">
                  <span>Base URL</span>
                  <input
                    type="text"
                    className="settings-input"
                    value={byokBaseUrl}
                    placeholder="https://generativelanguage.googleapis.com/v1beta/openai"
                    onChange={(e) => setByokBaseUrl(e.target.value)}
                  />
                </label>

                <div className="settings-byok-field">
                  <div className="settings-byok-label-row">
                    <label htmlFor="settings-byok-api-key-env" className="settings-byok-label-main">
                      <span>API key secret / env var</span>
                      {settings.copilot.byok &&
                        settings.copilot.byok.api_key_env === byokApiKeyEnv.trim() &&
                        byokApiKeyEnv.trim() && (
                          <span className="settings-badge-subtle">
                            {settings.copilot.byok.api_key_configured ? "Set" : "Missing"}
                          </span>
                        )}
                    </label>
                    <button
                      type="button"
                      className="settings-secret-link"
                      onClick={() =>
                        onOpenSecretInVault(byokApiKeyEnv.trim() || undefined)
                      }
                    >
                      Manage in Secrets →
                    </button>
                  </div>
                  <input
                    id="settings-byok-api-key-env"
                    type="text"
                    className="settings-input"
                    value={byokApiKeyEnv}
                    placeholder="GEMINI_API_KEY (leave blank for Ollama)"
                    onChange={(e) => setByokApiKeyEnv(e.target.value)}
                  />
                </div>

                {byokType === "azure" && (
                  <label className="settings-byok-field">
                    <span>Azure API version</span>
                    <input
                      type="text"
                      className="settings-input"
                      value={byokAzureVersion}
                      placeholder="2024-10-21"
                      onChange={(e) => setByokAzureVersion(e.target.value)}
                    />
                  </label>
                )}
              </div>

              <div className="settings-byok-actions">
                <div className="settings-copilot-footnote">
                  Saved to <code>jarvis.toml</code>. Store API keys in encrypted{" "}
                  <button
                    type="button"
                    className="settings-inline-link"
                    onClick={() =>
                      onOpenSecretInVault(byokApiKeyEnv.trim() || undefined)
                    }
                  >
                    Secrets
                  </button>{" "}
                  or <code>.env</code>.
                </div>
                <button
                  type="button"
                  className="settings-btn-primary"
                  disabled={savingCopilot || !connected || !byokBaseUrl.trim()}
                  onClick={() => void handleSaveCopilotByok()}
                >
                  {savingCopilot
                    ? "Saving…"
                    : settings.copilot.mode === "byok"
                      ? "Save BYOK"
                      : "Save & Enable BYOK"}
                </button>
              </div>
            </div>
          )}
        </div>
      )}
    </>
  );
};
