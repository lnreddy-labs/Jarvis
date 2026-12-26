import React, { useCallback, useEffect, useState } from "react";
import { jarvisClient } from "../../lib/client";
import {
  fetchVoiceStatus,
  formatSttProviderLabel,
  type VoiceStatusResponse,
} from "../../lib/voice";
import type { SettingsResponse } from "../../types/jarvis";
import { Switch } from "./SettingsPrimitives";
import type {
  VoiceDraft,
  VoiceFeedback,
  VoiceKeyDrafts,
  VoiceKeyProvider,
  VoiceKeyVisibility,
  VoiceProviderTab,
} from "./types";
import { VoiceProviderCards } from "./VoiceProviderCards";

const VOICE_PROVIDER_OPTIONS: Array<{ id: VoiceProviderTab; label: string }> = [
  { id: "azure_openai", label: "Azure OpenAI" },
  { id: "openai", label: "OpenAI" },
  { id: "gemini", label: "Gemini" },
  { id: "custom_openai", label: "Other API" },
  { id: "local_whisper", label: "Local Whisper" },
  { id: "browser", label: "Browser" },
];

const EMPTY_KEY_DRAFTS: VoiceKeyDrafts = {
  azure: "",
  openai: "",
  gemini: "",
  custom: "",
};

const HIDDEN_KEYS: VoiceKeyVisibility = {
  azure: false,
  openai: false,
  gemini: false,
  custom: false,
};

function resolveVoiceProviderTab(
  sttProvider?: string | null,
  activeProvider?: string | null
): VoiceProviderTab {
  const valid: VoiceProviderTab[] = [
    "azure_openai",
    "openai",
    "gemini",
    "custom_openai",
    "local_whisper",
    "browser",
  ];
  const raw = (sttProvider || "").toLowerCase() as VoiceProviderTab;
  if (valid.includes(raw)) {
    return raw;
  }
  const active = (activeProvider || "").toLowerCase() as VoiceProviderTab;
  if (valid.includes(active) && active !== "browser") {
    return active;
  }
  return "azure_openai";
}

function formatMissingList(items: string[]): string {
  if (items.length <= 1) return items[0] ?? "";
  if (items.length === 2) return `${items[0]} and ${items[1]}`;
  return `${items.slice(0, -1).join(", ")}, and ${items[items.length - 1]}`;
}

function buildVoiceDraft(
  settings: SettingsResponse | null,
  liveStatus?: VoiceStatusResponse | null
): VoiceDraft {
  const v = settings?.voice;
  return {
    sttProvider: resolveVoiceProviderTab(
      v?.stt_provider,
      liveStatus?.active_provider ?? v?.active_provider
    ),
    azureEndpoint: v?.azure_endpoint ?? "",
    azureDeployment: v?.azure_deployment ?? "whisper",
    azureApiVersion: v?.azure_api_version || "2025-03-01-preview",
    azureApiKeyEnv: v?.azure_api_key_env || "VOICE_AZURE_OPENAI_API_KEY",
    openaiBaseUrl: v?.openai_base_url || "https://api.openai.com/v1",
    openaiSttModel: v?.openai_stt_model || "whisper-1",
    openaiApiKeyEnv: v?.openai_api_key_env || "VOICE_OPENAI_API_KEY",
    geminiBaseUrl:
      v?.gemini_base_url || "https://generativelanguage.googleapis.com/v1beta",
    geminiSttModel: v?.gemini_stt_model || "gemini-2.5-flash",
    geminiApiKeyEnv: v?.gemini_api_key_env || "VOICE_GEMINI_API_KEY",
    customLabel: v?.custom_label ?? "",
    customBaseUrl: v?.custom_base_url ?? "",
    customSttModel: v?.custom_stt_model ?? "",
    customApiKeyEnv: v?.custom_api_key_env || "VOICE_CUSTOM_API_KEY",
    whisperCliPath: v?.whisper_cli_path ?? "",
    whisperModelPath: v?.whisper_model_path ?? "",
    autoSend: Boolean(v?.auto_send_after_dictation),
    autoSpeak: Boolean(v?.auto_speak_responses),
    silenceTimeoutMs:
      typeof v?.silence_timeout_ms === "number" && v.silence_timeout_ms >= 300
        ? v.silence_timeout_ms
        : 1400,
  };
}

export interface VoiceTabProps {
  connected: boolean;
  settings: SettingsResponse | null;
  voiceStatus: VoiceStatusResponse | null;
  connectionRevision: number;
  onSettingsUpdated: (next: SettingsResponse) => void;
  onVoiceStatusUpdated: (next: VoiceStatusResponse) => void;
  onSettingsMutated?: () => void;
  onOpenSecretInVault: (secretName?: string) => void;
  onFlashSaved: (msg?: string) => void;
  onError: (msg: string | null) => void;
}

export const VoiceTab: React.FC<VoiceTabProps> = ({
  connected,
  settings,
  voiceStatus,
  connectionRevision,
  onSettingsUpdated,
  onVoiceStatusUpdated,
  onSettingsMutated,
  onOpenSecretInVault,
  onFlashSaved,
  onError,
}) => {
  const [refreshingVoice, setRefreshingVoice] = useState(false);
  const [savingVoice, setSavingVoice] = useState(false);
  const [voiceFeedback, setVoiceFeedback] = useState<VoiceFeedback | null>(null);
  const [draft, setDraft] = useState<VoiceDraft>(() =>
    buildVoiceDraft(settings, voiceStatus)
  );

  // Write-only inline API key drafts for Voice providers (never populated from GET /api/settings)
  const [keyDrafts, setKeyDrafts] = useState<VoiceKeyDrafts>(EMPTY_KEY_DRAFTS);
  const [showKeys, setShowKeys] = useState<VoiceKeyVisibility>(HIDDEN_KEYS);

  const updateDraft = useCallback((patch: Partial<VoiceDraft>) => {
    setDraft((prev) => ({ ...prev, ...patch }));
  }, []);

  const handleChangeKeyDraft = useCallback(
    (provider: VoiceKeyProvider, value: string) => {
      setKeyDrafts((prev) => ({ ...prev, [provider]: value }));
    },
    []
  );

  const handleToggleShowKey = useCallback((provider: VoiceKeyProvider) => {
    setShowKeys((prev) => ({ ...prev, [provider]: !prev[provider] }));
  }, []);

  useEffect(() => {
    if (settings?.voice) {
      setDraft(buildVoiceDraft(settings, voiceStatus));
    }
  }, [settings?.voice, voiceStatus]);

  useEffect(() => {
    setVoiceFeedback(null);
  }, [connectionRevision]);

  const handleRefreshVoiceStatus = async () => {
    setRefreshingVoice(true);
    onError(null);
    try {
      const [freshSettings, freshStatus] = await Promise.all([
        jarvisClient.getSettings(),
        fetchVoiceStatus().catch(() => null),
      ]);
      onSettingsUpdated(freshSettings);
      if (freshSettings.voice) {
        setDraft(buildVoiceDraft(freshSettings, freshStatus));
      }
      if (freshStatus) {
        onVoiceStatusUpdated(freshStatus);
      }
      onFlashSaved("Voice status refreshed");
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to refresh voice status");
    } finally {
      setRefreshingVoice(false);
    }
  };

  const handleSaveVoiceSettings = async () => {
    setSavingVoice(true);
    onError(null);
    setVoiceFeedback(null);
    try {
      const savedKeys: string[] = [];
      const pendingKeys: Array<{
        key: VoiceKeyProvider;
        env: string;
        value: string;
        description: string;
      }> = [
        {
          key: "azure",
          env: (draft.azureApiKeyEnv.trim() || "VOICE_AZURE_OPENAI_API_KEY").toUpperCase(),
          value: keyDrafts.azure.trim(),
          description: "Azure OpenAI Voice STT key",
        },
        {
          key: "gemini",
          env: (draft.geminiApiKeyEnv.trim() || "VOICE_GEMINI_API_KEY").toUpperCase(),
          value: keyDrafts.gemini.trim(),
          description: "Gemini Voice STT key",
        },
        {
          key: "openai",
          env: (draft.openaiApiKeyEnv.trim() || "VOICE_OPENAI_API_KEY").toUpperCase(),
          value: keyDrafts.openai.trim(),
          description: "OpenAI Voice STT key",
        },
        {
          key: "custom",
          env: (draft.customApiKeyEnv.trim() || "VOICE_CUSTOM_API_KEY").toUpperCase(),
          value: keyDrafts.custom.trim(),
          description: "Custom OpenAI-compatible Voice API key",
        },
      ];

      for (const item of pendingKeys) {
        if (!item.value) continue;
        await jarvisClient.upsertSecret(item.env, {
          value: item.value,
          scope: "voice",
          description: item.description,
        });
        setKeyDrafts((prev) => ({ ...prev, [item.key]: "" }));
        setShowKeys((prev) => ({ ...prev, [item.key]: false }));
        savedKeys.push(item.env);
      }

      const clampedTimeout = Math.min(
        10000,
        Math.max(300, Math.round(Number(draft.silenceTimeoutMs) || 1400))
      );

      const updated = await jarvisClient.updateSettings({
        voice: {
          stt_provider: draft.sttProvider,
          azure_endpoint: draft.azureEndpoint.trim(),
          azure_deployment: draft.azureDeployment.trim(),
          azure_api_version: draft.azureApiVersion.trim() || "2025-03-01-preview",
          azure_api_key_env:
            (draft.azureApiKeyEnv.trim() || "VOICE_AZURE_OPENAI_API_KEY").toUpperCase(),
          openai_base_url: draft.openaiBaseUrl.trim() || "https://api.openai.com/v1",
          openai_stt_model: draft.openaiSttModel.trim() || "whisper-1",
          openai_api_key_env:
            (draft.openaiApiKeyEnv.trim() || "VOICE_OPENAI_API_KEY").toUpperCase(),
          gemini_base_url:
            draft.geminiBaseUrl.trim() || "https://generativelanguage.googleapis.com/v1beta",
          gemini_stt_model: draft.geminiSttModel.trim() || "gemini-2.5-flash",
          gemini_api_key_env:
            (draft.geminiApiKeyEnv.trim() || "VOICE_GEMINI_API_KEY").toUpperCase(),
          custom_label: draft.customLabel.trim(),
          custom_base_url: draft.customBaseUrl.trim(),
          custom_stt_model: draft.customSttModel.trim(),
          custom_api_key_env:
            (draft.customApiKeyEnv.trim() || "VOICE_CUSTOM_API_KEY").toUpperCase(),
          whisper_cli_path: draft.whisperCliPath.trim(),
          whisper_model_path: draft.whisperModelPath.trim(),
          auto_send_after_dictation: draft.autoSend,
          auto_speak_responses: draft.autoSpeak,
          silence_timeout_ms: clampedTimeout,
        },
      });

      const freshStatus = await fetchVoiceStatus().catch(() => null);
      onSettingsUpdated(updated);
      if (updated.voice) {
        setDraft(buildVoiceDraft(updated, freshStatus));
      }
      if (freshStatus) {
        onVoiceStatusUpdated(freshStatus);
      }
      onSettingsMutated?.();

      const activeProviderName = formatSttProviderLabel(
        freshStatus?.active_provider ?? updated.voice?.active_provider ?? "browser"
      );
      const isReady = Boolean(freshStatus?.stt_available ?? updated.voice?.stt_available);
      const keyNote = savedKeys.length > 0 ? " API key saved to Vault." : "";
      setVoiceFeedback({
        kind: isReady ? "ok" : "warn",
        text: isReady
          ? `Saved. Active provider: ${activeProviderName}.${keyNote}`
          : draft.sttProvider === "browser"
            ? `Saved. Using Browser only.${keyNote}`
            : `Saved, but ${formatSttProviderLabel(draft.sttProvider)} still needs required fields before it is ready.${keyNote}`,
      });
      onFlashSaved("Voice settings saved");
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to save voice settings");
    } finally {
      setSavingVoice(false);
    }
  };

  const effectiveVoiceSttAvailable = Boolean(
    voiceStatus?.stt_available ?? settings?.voice?.stt_available
  );
  const effectiveVoiceActiveProvider =
    voiceStatus?.active_provider ?? settings?.voice?.active_provider ?? "browser";
  const effectiveVoiceProviderLabel = formatSttProviderLabel(effectiveVoiceActiveProvider);

  const isVoiceProviderConfigured = (providerId: VoiceProviderTab): boolean => {
    switch (providerId) {
      case "azure_openai":
        return voiceStatus
          ? Boolean(voiceStatus.azure_openai_available)
          : Boolean(
              settings?.voice?.azure_api_key_configured && settings?.voice?.azure_endpoint?.trim()
            );
      case "openai":
        return voiceStatus
          ? Boolean(voiceStatus.openai_stt_available)
          : Boolean(settings?.voice?.openai_api_key_configured);
      case "gemini":
        return voiceStatus
          ? Boolean(voiceStatus.gemini_stt_available)
          : Boolean(settings?.voice?.gemini_api_key_configured);
      case "custom_openai":
        return voiceStatus
          ? Boolean(voiceStatus.custom_openai_available)
          : Boolean(settings?.voice?.custom_base_url?.trim());
      case "local_whisper":
        return voiceStatus
          ? Boolean(voiceStatus.local_whisper_available)
          : Boolean(settings?.voice?.local_whisper_available);
      case "browser":
        return false;
    }
  };

  const getVoiceSetupHint = (): string => {
    switch (draft.sttProvider) {
      case "azure_openai": {
        const missing: string[] = [];
        const endpointTrimmed = draft.azureEndpoint.trim();
        const hasInlineDep = endpointTrimmed.toLowerCase().includes("/openai/deployments/");
        if (!endpointTrimmed) missing.push("Endpoint URL");
        if (!draft.azureDeployment.trim() && !hasInlineDep) missing.push("Deployment Name");
        if (!settings?.voice?.azure_api_key_configured && !keyDrafts.azure.trim()) {
          missing.push("API Key");
        }
        return missing.length > 0
          ? `Enter ${formatMissingList(missing)} below, then click Save.`
          : "Click Save Voice Settings below to activate Azure OpenAI.";
      }
      case "openai":
        return !settings?.voice?.openai_api_key_configured && !keyDrafts.openai.trim()
          ? "Enter your OpenAI API Key below, then click Save."
          : "Click Save Voice Settings below to activate OpenAI.";
      case "gemini":
        return !settings?.voice?.gemini_api_key_configured && !keyDrafts.gemini.trim()
          ? "Enter your Gemini API Key below, then click Save."
          : "Click Save Voice Settings below to activate Gemini.";
      case "custom_openai": {
        const missing: string[] = [];
        const baseTrimmed = draft.customBaseUrl.trim();
        const isLocal = /^https?:\/\/(localhost|127\.0\.0\.1|\[::1\])(?::\d+)?(\/|$)/i.test(
          baseTrimmed
        );
        if (!baseTrimmed) missing.push("Base URL");
        if (!draft.customSttModel.trim()) missing.push("Model");
        if (
          baseTrimmed &&
          !isLocal &&
          !settings?.voice?.custom_api_key_configured &&
          !keyDrafts.custom.trim()
        ) {
          missing.push("API Key");
        }
        return missing.length > 0
          ? `Enter ${formatMissingList(missing)} below, then click Save.`
          : "Click Save Voice Settings below to activate Other API.";
      }
      case "local_whisper":
        return !draft.whisperModelPath.trim()
          ? "Enter the Whisper Model Path (and CLI Path if not on PATH) below, then click Save."
          : "Verify your Whisper CLI and Model paths below, then click Save.";
      case "browser":
        return "WebView2 may block browser speech recognition.";
    }
  };

  return (
    <div className="secrets-section">
      {/* Compact Single-Line Status Header */}
      <div className="secrets-status-card" style={{ padding: "11px 14px" }}>
        <div className="secrets-status-top" style={{ alignItems: "center" }}>
          <div className="secrets-status-main">
            <div className="secrets-status-title-row">
              <span
                className={`secrets-shield-badge ${
                  effectiveVoiceSttAvailable
                    ? "is-ok"
                    : draft.sttProvider === "browser"
                      ? ""
                      : "is-warn"
                }`}
                style={
                  !effectiveVoiceSttAvailable && draft.sttProvider === "browser"
                    ? {
                        background: "var(--bg-tint-2)",
                        border: "1px solid var(--border)",
                        color: "var(--text-1)",
                      }
                    : undefined
                }
              >
                <svg
                  width="14"
                  height="14"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.9"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  <path d="M12 1a3 3 0 0 0-3 3v8a3 3 0 0 0 6 0V4a3 3 0 0 0-3-3z" />
                  <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
                  <line x1="12" y1="19" x2="12" y2="23" />
                  <line x1="8" y1="23" x2="16" y2="23" />
                </svg>
              </span>

              {effectiveVoiceSttAvailable ? (
                <>
                  <span className="secrets-health-pill is-ok">
                    <span className="settings-status-dot is-ok" />
                    Ready
                  </span>
                  <span className="secrets-backend-label">
                    Active: {effectiveVoiceProviderLabel}
                  </span>
                </>
              ) : draft.sttProvider === "browser" ? (
                <>
                  <span
                    className="secrets-health-pill"
                    style={{
                      background: "var(--bg-tint-2)",
                      border: "1px solid var(--border)",
                      color: "var(--text-1)",
                    }}
                  >
                    <span className="settings-status-dot is-muted" />
                    Browser only
                  </span>
                  <span className="secrets-backend-detail">
                    WebView2 may block browser speech recognition.
                  </span>
                </>
              ) : (
                <>
                  <span className="secrets-health-pill is-warn">
                    <span className="settings-status-dot is-warn" />
                    Needs setup
                  </span>
                  <span className="secrets-backend-detail">{getVoiceSetupHint()}</span>
                </>
              )}
            </div>
          </div>

          <div className="secrets-status-actions">
            <button
              type="button"
              className="settings-btn"
              disabled={refreshingVoice || !connected}
              onClick={() => void handleRefreshVoiceStatus()}
            >
              {refreshingVoice ? "Refreshing…" : "Refresh"}
            </button>
          </div>
        </div>
      </div>

      {/* Inline Feedback Toast */}
      {voiceFeedback && (
        <div
          className={`secrets-feedback-banner ${
            voiceFeedback.kind === "ok" ? "is-ok" : "is-warn"
          }`}
          role="status"
        >
          <span>{voiceFeedback.text}</span>
          <button
            type="button"
            className="secrets-banner-close"
            aria-label="Dismiss voice feedback"
            onClick={() => setVoiceFeedback(null)}
          >
            ×
          </button>
        </div>
      )}

      {/* Provider Selector + Single Selected Provider Card */}
      <div className="settings-group">
        <div className="settings-group-label">Speech-to-text provider</div>

        <div
          className="settings-preset-row"
          role="radiogroup"
          aria-label="Speech-to-text provider"
          style={{ marginTop: 2, marginBottom: 4 }}
        >
          {VOICE_PROVIDER_OPTIONS.map((opt) => {
            const isSelected = draft.sttProvider === opt.id;
            const configured = isVoiceProviderConfigured(opt.id);
            return (
              <button
                key={opt.id}
                type="button"
                role="radio"
                aria-checked={isSelected}
                disabled={!connected || savingVoice}
                className={`settings-preset-chip ${isSelected ? "is-active" : ""}`}
                style={{
                  display: "inline-flex",
                  alignItems: "center",
                  gap: "6px",
                  padding: "5px 10px",
                  fontWeight: isSelected ? 600 : 500,
                }}
                onClick={() => {
                  updateDraft({ sttProvider: opt.id });
                  setVoiceFeedback(null);
                }}
              >
                {configured && (
                  <span
                    className="settings-status-dot is-ok"
                    aria-label="Configured"
                  />
                )}
                <span>{opt.label}</span>
              </button>
            );
          })}
        </div>

        {/* Selected Provider Config Card */}
        <VoiceProviderCards
          draft={draft}
          onUpdateDraft={updateDraft}
          settings={settings}
          keyDrafts={keyDrafts}
          showKeys={showKeys}
          onChangeKeyDraft={handleChangeKeyDraft}
          onToggleShowKey={handleToggleShowKey}
          onOpenSecretInVault={onOpenSecretInVault}
        />
      </div>

      {/* Compact Behavior Section */}
      <div className="settings-group">
        <div className="settings-group-label">Behavior</div>

        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">Auto-send after dictation</div>
            <div className="settings-row-desc">
              Send transcribed speech immediately instead of leaving it in the draft box
            </div>
          </div>
          <Switch
            label="Auto-send after dictation"
            checked={draft.autoSend}
            disabled={!connected || savingVoice}
            onChange={(autoSend) => updateDraft({ autoSend })}
          />
        </div>

        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">Auto-speak replies in Voice Mode</div>
            <div className="settings-row-desc">
              Read Jarvis replies aloud automatically during Voice Mode
            </div>
          </div>
          <Switch
            label="Auto-speak replies in Voice Mode"
            checked={draft.autoSpeak}
            disabled={!connected || savingVoice}
            onChange={(autoSpeak) => updateDraft({ autoSpeak })}
          />
        </div>

        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">Silence timeout (ms)</div>
            <div className="settings-row-desc">
              Pause before recording stops automatically (300–10000 ms)
            </div>
          </div>
          <div className="settings-row-control settings-inline-input">
            <input
              type="number"
              className="settings-input secrets-mono-input"
              min={300}
              max={10000}
              step={100}
              value={draft.silenceTimeoutMs}
              disabled={!connected || savingVoice}
              onChange={(e) => {
                const nextVal = Number(e.target.value);
                updateDraft({
                  silenceTimeoutMs: Number.isFinite(nextVal) ? nextVal : 1400,
                });
              }}
            />
          </div>
        </div>
      </div>

      {/* Single Unified Save Action */}
      <div className="settings-byok-actions">
        <div className="settings-copilot-footnote">
          Saves settings to <code>jarvis.toml</code> and encrypts any entered API key in the Vault.
        </div>
        <button
          type="button"
          className="settings-btn-primary"
          disabled={savingVoice || !connected}
          onClick={() => void handleSaveVoiceSettings()}
        >
          {savingVoice ? "Saving…" : "Save Voice Settings"}
        </button>
      </div>
    </div>
  );
};
