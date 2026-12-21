import React, { useCallback, useEffect, useMemo, useState } from "react";
import { jarvisClient } from "../lib/client";
import type { ThemePreference } from "../lib/theme";
import {
  fetchVoiceStatus,
  formatSttProviderLabel,
  type VoiceStatusResponse,
} from "../lib/voice";
import type {
  NewThreadDefaults,
  ProvidersStatusResponse,
  SettingsResponse,
  ThreadAgentMode,
  ThreadPermissionMode,
  UpdateSettingsRequest,
  VoiceSttProviderPreference,
} from "../types/jarvis";
import { SecretsSettingsSection } from "./SecretsSettingsSection";

type SettingsSection = "general" | "models" | "voice" | "secrets" | "notifications" | "system";

interface SettingsModalProps {
  open: boolean;
  onClose: () => void;
  connected: boolean;
  preferredName: string | null;
  onSavePreferredName: (name: string) => Promise<void> | void;
  themePreference: ThemePreference;
  onSetTheme: (theme: ThemePreference) => void;
  newThreadDefaults: NewThreadDefaults;
  onUpdateNewThreadDefaults: (next: NewThreadDefaults) => void;
  providersStatus: ProvidersStatusResponse | null;
  onSelectProvider: (provider: string, model?: string) => Promise<void>;
  onRefreshProviders: () => Promise<void>;
  onSettingsMutated?: () => void;
}

const HOURS = Array.from({ length: 24 }, (_, i) => i);

interface ByokPreset {
  id: string;
  label: string;
  type: "openai" | "azure" | "anthropic";
  wire_api: "completions" | "responses";
  base_url: string;
  api_key_env: string;
  azure_api_version?: string;
}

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

interface CustomVoicePreset {
  id: string;
  label: string;
  custom_label: string;
  custom_base_url: string;
  custom_stt_model: string;
}

const CUSTOM_VOICE_PRESETS: CustomVoicePreset[] = [
  {
    id: "groq",
    label: "Groq Whisper",
    custom_label: "Groq Whisper",
    custom_base_url: "https://api.groq.com/openai/v1",
    custom_stt_model: "whisper-large-v3-turbo",
  },
  {
    id: "speaches",
    label: "Speaches / Faster-Whisper (Local)",
    custom_label: "Local Faster-Whisper",
    custom_base_url: "http://127.0.0.1:8000/v1",
    custom_stt_model: "Systran/faster-whisper-small",
  },
];

const VoiceEyeIcon: React.FC<{ open: boolean }> = ({ open }) =>
  open ? (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94" />
      <path d="M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19" />
      <path d="M14.12 14.12a3 3 0 1 1-4.24-4.24" />
      <line x1="1" y1="1" x2="23" y2="23" />
    </svg>
  ) : (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z" />
      <circle cx="12" cy="12" r="3" />
    </svg>
  );

function formatHour(h: number): string {
  const padded = String(h).padStart(2, "0");
  return `${padded}:00`;
}

function formatUptime(secs: number): string {
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m`;
  const hrs = Math.floor(mins / 60);
  const remMins = mins % 60;
  if (hrs < 24) return remMins > 0 ? `${hrs}h ${remMins}m` : `${hrs}h`;
  const days = Math.floor(hrs / 24);
  const remHrs = hrs % 24;
  return remHrs > 0 ? `${days}d ${remHrs}h` : `${days}d`;
}

const Switch: React.FC<{
  checked: boolean;
  disabled?: boolean;
  label: string;
  onChange: (next: boolean) => void;
}> = ({ checked, disabled, label, onChange }) => (
  <button
    type="button"
    role="switch"
    aria-checked={checked}
    aria-label={label}
    disabled={disabled}
    className={`mcp-switch settings-switch ${checked ? "is-on" : ""}`}
    onClick={() => onChange(!checked)}
  >
    <span className="mcp-switch-thumb" />
  </button>
);

export const SettingsModal: React.FC<SettingsModalProps> = ({
  open,
  onClose,
  connected,
  preferredName,
  onSavePreferredName,
  themePreference,
  onSetTheme,
  newThreadDefaults,
  onUpdateNewThreadDefaults,
  providersStatus,
  onSelectProvider,
  onRefreshProviders,
  onSettingsMutated,
}) => {
  const [section, setSection] = useState<SettingsSection>("general");
  const [focusedSecretName, setFocusedSecretName] = useState<string | null>(null);
  const [settings, setSettings] = useState<SettingsResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [savingHint, setSavingHint] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Preferred name input state
  const [nameDraft, setNameDraft] = useState(preferredName ?? "");
  const [savingName, setSavingName] = useState(false);

  // Providers refresh / switch state
  const [refreshingModels, setRefreshingModels] = useState(false);
  const [switchingModel, setSwitchingModel] = useState(false);

  // Copilot Native <-> BYOK switcher state
  const [copilotUiMode, setCopilotUiMode] = useState<"github" | "byok">("github");
  const [byokType, setByokType] = useState<"openai" | "azure" | "anthropic">("openai");
  const [byokWireApi, setByokWireApi] = useState<"completions" | "responses">("completions");
  const [byokBaseUrl, setByokBaseUrl] = useState(
    "https://generativelanguage.googleapis.com/v1beta/openai"
  );
  const [byokApiKeyEnv, setByokApiKeyEnv] = useState("GEMINI_API_KEY");
  const [byokAzureVersion, setByokAzureVersion] = useState("");
  const [savingCopilot, setSavingCopilot] = useState(false);
  const [checkingCopilotAuth, setCheckingCopilotAuth] = useState(false);

  // Folder picker state
  const [pickingFolder, setPickingFolder] = useState(false);

  // Maintenance actions state
  const [rebuildingKb, setRebuildingKb] = useState(false);
  const [cleaningTraces, setCleaningTraces] = useState(false);
  const [maintenanceNote, setMaintenanceNote] = useState<string | null>(null);

  // Voice settings & live status state
  const [voiceStatus, setVoiceStatus] = useState<VoiceStatusResponse | null>(null);
  const [refreshingVoice, setRefreshingVoice] = useState(false);
  const [savingVoice, setSavingVoice] = useState(false);
  const [savingVoiceKey, setSavingVoiceKey] = useState<
    "azure" | "gemini" | "openai" | "custom" | null
  >(null);
  const [voiceFeedback, setVoiceFeedback] = useState<{
    kind: "ok" | "warn";
    text: string;
  } | null>(null);

  const [voiceProvider, setVoiceProvider] = useState<VoiceSttProviderPreference>("auto");
  const [voiceAzureEndpoint, setVoiceAzureEndpoint] = useState("");
  const [voiceAzureDeployment, setVoiceAzureDeployment] = useState("whisper");
  const [voiceAzureApiVersion, setVoiceAzureApiVersion] = useState("2024-06-01");
  const [voiceAzureApiKeyEnv, setVoiceAzureApiKeyEnv] = useState("VOICE_AZURE_OPENAI_API_KEY");
  const [voiceOpenaiBaseUrl, setVoiceOpenaiBaseUrl] = useState("https://api.openai.com/v1");
  const [voiceOpenaiSttModel, setVoiceOpenaiSttModel] = useState("whisper-1");
  const [voiceOpenaiApiKeyEnv, setVoiceOpenaiApiKeyEnv] = useState("VOICE_OPENAI_API_KEY");
  const [voiceGeminiBaseUrl, setVoiceGeminiBaseUrl] = useState(
    "https://generativelanguage.googleapis.com/v1beta"
  );
  const [voiceGeminiSttModel, setVoiceGeminiSttModel] = useState("gemini-2.5-flash");
  const [voiceGeminiApiKeyEnv, setVoiceGeminiApiKeyEnv] = useState("VOICE_GEMINI_API_KEY");
  const [voiceCustomLabel, setVoiceCustomLabel] = useState("");
  const [voiceCustomBaseUrl, setVoiceCustomBaseUrl] = useState("");
  const [voiceCustomSttModel, setVoiceCustomSttModel] = useState("");
  const [voiceCustomApiKeyEnv, setVoiceCustomApiKeyEnv] = useState("VOICE_CUSTOM_API_KEY");
  const [voiceWhisperCliPath, setVoiceWhisperCliPath] = useState("");
  const [voiceWhisperModelPath, setVoiceWhisperModelPath] = useState("");
  const [voiceAutoSend, setVoiceAutoSend] = useState(false);
  const [voiceAutoSpeak, setVoiceAutoSpeak] = useState(false);
  const [voiceSilenceTimeoutMs, setVoiceSilenceTimeoutMs] = useState(1400);

  // Write-only inline API key drafts for Voice providers (never populated from GET /api/settings)
  const [azureKeyDraft, setAzureKeyDraft] = useState("");
  const [showAzureKey, setShowAzureKey] = useState(false);
  const [geminiKeyDraft, setGeminiKeyDraft] = useState("");
  const [showGeminiKey, setShowGeminiKey] = useState(false);
  const [openaiKeyDraft, setOpenaiKeyDraft] = useState("");
  const [showOpenaiKey, setShowOpenaiKey] = useState(false);
  const [customKeyDraft, setCustomKeyDraft] = useState("");
  const [showCustomKey, setShowCustomKey] = useState(false);

  const flashSaved = useCallback((msg = "Saved") => {
    setSavingHint(msg);
    window.setTimeout(() => {
      setSavingHint((prev) => (prev === msg ? null : prev));
    }, 1800);
  }, []);

  const syncCopilotDraft = useCallback((data: SettingsResponse) => {
    const cp = data.copilot;
    if (!cp) return;
    setCopilotUiMode(cp.mode === "byok" ? "byok" : "github");
    if (cp.byok) {
      const t = cp.byok.type?.toLowerCase();
      setByokType(t === "azure" || t === "anthropic" ? t : "openai");
      setByokWireApi(cp.byok.wire_api === "responses" ? "responses" : "completions");
      setByokBaseUrl(cp.byok.base_url ?? "");
      setByokApiKeyEnv(cp.byok.api_key_env ?? "");
      setByokAzureVersion(cp.byok.azure_api_version ?? "");
    }
  }, []);

  const syncVoiceDraft = useCallback((data: SettingsResponse) => {
    const v = data.voice;
    if (!v) return;
    setVoiceProvider(v.stt_provider || "auto");
    setVoiceAzureEndpoint(v.azure_endpoint ?? "");
    setVoiceAzureDeployment(v.azure_deployment ?? "whisper");
    setVoiceAzureApiVersion(v.azure_api_version ?? "2024-06-01");
    setVoiceAzureApiKeyEnv(v.azure_api_key_env || "VOICE_AZURE_OPENAI_API_KEY");
    setVoiceOpenaiBaseUrl(v.openai_base_url || "https://api.openai.com/v1");
    setVoiceOpenaiSttModel(v.openai_stt_model || "whisper-1");
    setVoiceOpenaiApiKeyEnv(v.openai_api_key_env || "VOICE_OPENAI_API_KEY");
    setVoiceGeminiBaseUrl(
      v.gemini_base_url || "https://generativelanguage.googleapis.com/v1beta"
    );
    setVoiceGeminiSttModel(v.gemini_stt_model || "gemini-2.5-flash");
    setVoiceGeminiApiKeyEnv(v.gemini_api_key_env || "VOICE_GEMINI_API_KEY");
    setVoiceCustomLabel(v.custom_label ?? "");
    setVoiceCustomBaseUrl(v.custom_base_url ?? "");
    setVoiceCustomSttModel(v.custom_stt_model ?? "");
    setVoiceCustomApiKeyEnv(v.custom_api_key_env || "VOICE_CUSTOM_API_KEY");
    setVoiceWhisperCliPath(v.whisper_cli_path ?? "");
    setVoiceWhisperModelPath(v.whisper_model_path ?? "");
    setVoiceAutoSend(Boolean(v.auto_send_after_dictation));
    setVoiceAutoSpeak(Boolean(v.auto_speak_responses));
    setVoiceSilenceTimeoutMs(
      typeof v.silence_timeout_ms === "number" && v.silence_timeout_ms >= 300
        ? v.silence_timeout_ms
        : 1400
    );
  }, []);

  const loadSettings = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [data, liveVoice] = await Promise.all([
        jarvisClient.getSettings(),
        fetchVoiceStatus().catch(() => null),
      ]);
      setSettings(data);
      syncCopilotDraft(data);
      syncVoiceDraft(data);
      if (liveVoice) {
        setVoiceStatus(liveVoice);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load settings");
    } finally {
      setLoading(false);
    }
  }, [syncCopilotDraft, syncVoiceDraft]);

  useEffect(() => {
    if (!open) {
      setFocusedSecretName(null);
      setAzureKeyDraft("");
      setGeminiKeyDraft("");
      setOpenaiKeyDraft("");
      setCustomKeyDraft("");
      setShowAzureKey(false);
      setShowGeminiKey(false);
      setShowOpenaiKey(false);
      setShowCustomKey(false);
      setVoiceFeedback(null);
      return;
    }
    setNameDraft(preferredName ?? "");
    setMaintenanceNote(null);
    setVoiceFeedback(null);
    setError(null);
    void loadSettings();
  }, [open, preferredName, loadSettings]);

  const openSecretInVault = useCallback((secretName?: string) => {
    setFocusedSecretName(secretName?.trim() || null);
    setSection("secrets");
  }, []);

  const handleSecretsMutated = useCallback(() => {
    void loadSettings();
    onSettingsMutated?.();
  }, [loadSettings, onSettingsMutated]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.defaultPrevented) {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  const patchSettings = useCallback(
    async (patch: UpdateSettingsRequest, savedText = "Saved") => {
      setError(null);
      try {
        const updated = await jarvisClient.updateSettings(patch);
        setSettings(updated);
        flashSaved(savedText);
        onSettingsMutated?.();
      } catch (err) {
        setError(err instanceof Error ? err.message : "Failed to save settings");
      }
    },
    [flashSaved, onSettingsMutated]
  );

  const handleCommitName = async () => {
    const trimmed = nameDraft.trim();
    if (trimmed === (preferredName ?? "").trim()) return;
    setSavingName(true);
    setError(null);
    try {
      await onSavePreferredName(trimmed);
      flashSaved("Name updated");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update name");
    } finally {
      setSavingName(false);
    }
  };

  const handlePickDefaultFolder = async () => {
    setPickingFolder(true);
    setError(null);
    try {
      const picked = await jarvisClient.pickWorkspaceFolder(
        settings?.default_working_directory,
        "Select Default Working Folder"
      );
      if (!picked.canceled && picked.path) {
        await patchSettings({ default_working_directory: picked.path }, "Folder updated");
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not open folder picker");
    } finally {
      setPickingFolder(false);
    }
  };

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
    setError(null);
    try {
      await onSelectProvider(nextProviderId, nextModel);
      flashSaved("Default model saved");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to switch provider");
    } finally {
      setSwitchingModel(false);
    }
  };

  const handleChangeModel = async (nextModel: string) => {
    if (!providersStatus) return;
    setSwitchingModel(true);
    setError(null);
    try {
      await onSelectProvider(providersStatus.active_provider, nextModel);
      flashSaved("Default model saved");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to switch model");
    } finally {
      setSwitchingModel(false);
    }
  };

  const handleRefreshModels = async () => {
    setRefreshingModels(true);
    setError(null);
    try {
      await onRefreshProviders();
      const fresh = await jarvisClient.getSettings();
      setSettings(fresh);
      syncCopilotDraft(fresh);
      flashSaved("Models refreshed");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to refresh models");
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
    setError(null);
    try {
      const updated = await jarvisClient.updateSettings({
        copilot: { mode: nextMode },
      });
      setSettings(updated);
      syncCopilotDraft(updated);
      await onRefreshProviders();
      // Reload settings so cached native auth populated during model discovery is shown immediately
      const refreshed = await jarvisClient.getSettings();
      setSettings(refreshed);
      syncCopilotDraft(refreshed);
      onSettingsMutated?.();
      flashSaved(
        nextMode === "github"
          ? "Switched to GitHub Copilot"
          : "Switched to Copilot BYOK"
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to switch Copilot mode");
    } finally {
      setSavingCopilot(false);
    }
  };

  const handleSaveCopilotByok = async () => {
    const trimmedUrl = byokBaseUrl.trim();
    if (!trimmedUrl) {
      setError("Enter a BYOK Base URL (or choose a preset above).");
      return;
    }
    setSavingCopilot(true);
    setError(null);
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
      setSettings(updated);
      syncCopilotDraft(updated);
      await onRefreshProviders();
      onSettingsMutated?.();
      flashSaved("Copilot BYOK saved");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save Copilot BYOK settings");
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
    setError(null);
    try {
      const auth = await jarvisClient.checkCopilotAuthStatus();
      setSettings((prev) =>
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
        setSettings(refreshed);
        syncCopilotDraft(refreshed);
        flashSaved(auth.login ? `Signed in as @${auth.login}` : "Copilot authenticated");
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to check Copilot auth status");
    } finally {
      setCheckingCopilotAuth(false);
    }
  };

  const handleRefreshVoiceStatus = async () => {
    setRefreshingVoice(true);
    setError(null);
    try {
      const [freshSettings, freshStatus] = await Promise.all([
        jarvisClient.getSettings(),
        fetchVoiceStatus().catch(() => null),
      ]);
      setSettings(freshSettings);
      syncCopilotDraft(freshSettings);
      syncVoiceDraft(freshSettings);
      if (freshStatus) {
        setVoiceStatus(freshStatus);
      }
      flashSaved("Voice status refreshed");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to refresh voice status");
    } finally {
      setRefreshingVoice(false);
    }
  };

  const handleSaveVoiceKey = async (
    providerKind: "azure" | "gemini" | "openai" | "custom",
    rawEnvName: string,
    defaultEnvName: string,
    rawValue: string,
    description: string
  ) => {
    const val = rawValue.trim();
    const keyEnv = (rawEnvName.trim() || defaultEnvName).toUpperCase();
    if (!val) return;
    setSavingVoiceKey(providerKind);
    setError(null);
    setVoiceFeedback(null);
    try {
      await jarvisClient.upsertSecret(keyEnv, {
        value: val,
        scope: "voice",
        description,
      });
      if (providerKind === "azure") {
        setAzureKeyDraft("");
        setShowAzureKey(false);
      } else if (providerKind === "gemini") {
        setGeminiKeyDraft("");
        setShowGeminiKey(false);
      } else if (providerKind === "openai") {
        setOpenaiKeyDraft("");
        setShowOpenaiKey(false);
      } else {
        setCustomKeyDraft("");
        setShowCustomKey(false);
      }
      const [freshSettings, freshStatus] = await Promise.all([
        jarvisClient.getSettings(),
        fetchVoiceStatus().catch(() => null),
      ]);
      setSettings(freshSettings);
      syncVoiceDraft(freshSettings);
      if (freshStatus) setVoiceStatus(freshStatus);
      onSettingsMutated?.();
      setVoiceFeedback({
        kind: "ok",
        text: `Encrypted ${keyEnv} saved to Secrets Vault.`,
      });
      flashSaved(`Saved ${keyEnv}`);
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to save ${keyEnv}`);
    } finally {
      setSavingVoiceKey(null);
    }
  };

  const handleSaveVoiceSettings = async () => {
    setSavingVoice(true);
    setError(null);
    setVoiceFeedback(null);
    try {
      const savedKeys: string[] = [];
      const pendingKeys: Array<{
        env: string;
        value: string;
        description: string;
        clear: () => void;
      }> = [
        {
          env: (voiceAzureApiKeyEnv.trim() || "VOICE_AZURE_OPENAI_API_KEY").toUpperCase(),
          value: azureKeyDraft.trim(),
          description: "Azure OpenAI Voice STT key",
          clear: () => {
            setAzureKeyDraft("");
            setShowAzureKey(false);
          },
        },
        {
          env: (voiceGeminiApiKeyEnv.trim() || "VOICE_GEMINI_API_KEY").toUpperCase(),
          value: geminiKeyDraft.trim(),
          description: "Gemini Voice STT key",
          clear: () => {
            setGeminiKeyDraft("");
            setShowGeminiKey(false);
          },
        },
        {
          env: (voiceOpenaiApiKeyEnv.trim() || "VOICE_OPENAI_API_KEY").toUpperCase(),
          value: openaiKeyDraft.trim(),
          description: "OpenAI Voice STT key",
          clear: () => {
            setOpenaiKeyDraft("");
            setShowOpenaiKey(false);
          },
        },
        {
          env: (voiceCustomApiKeyEnv.trim() || "VOICE_CUSTOM_API_KEY").toUpperCase(),
          value: customKeyDraft.trim(),
          description: "Custom OpenAI-compatible Voice API key",
          clear: () => {
            setCustomKeyDraft("");
            setShowCustomKey(false);
          },
        },
      ];

      for (const item of pendingKeys) {
        if (!item.value) continue;
        await jarvisClient.upsertSecret(item.env, {
          value: item.value,
          scope: "voice",
          description: item.description,
        });
        item.clear();
        savedKeys.push(item.env);
      }

      const clampedTimeout = Math.min(
        10000,
        Math.max(300, Math.round(Number(voiceSilenceTimeoutMs) || 1400))
      );

      const updated = await jarvisClient.updateSettings({
        voice: {
          stt_provider: voiceProvider,
          azure_endpoint: voiceAzureEndpoint.trim(),
          azure_deployment: voiceAzureDeployment.trim(),
          azure_api_version: voiceAzureApiVersion.trim() || "2024-06-01",
          azure_api_key_env:
            (voiceAzureApiKeyEnv.trim() || "VOICE_AZURE_OPENAI_API_KEY").toUpperCase(),
          openai_base_url: voiceOpenaiBaseUrl.trim() || "https://api.openai.com/v1",
          openai_stt_model: voiceOpenaiSttModel.trim() || "whisper-1",
          openai_api_key_env:
            (voiceOpenaiApiKeyEnv.trim() || "VOICE_OPENAI_API_KEY").toUpperCase(),
          gemini_base_url:
            voiceGeminiBaseUrl.trim() || "https://generativelanguage.googleapis.com/v1beta",
          gemini_stt_model: voiceGeminiSttModel.trim() || "gemini-2.5-flash",
          gemini_api_key_env:
            (voiceGeminiApiKeyEnv.trim() || "VOICE_GEMINI_API_KEY").toUpperCase(),
          custom_label: voiceCustomLabel.trim(),
          custom_base_url: voiceCustomBaseUrl.trim(),
          custom_stt_model: voiceCustomSttModel.trim(),
          custom_api_key_env:
            (voiceCustomApiKeyEnv.trim() || "VOICE_CUSTOM_API_KEY").toUpperCase(),
          whisper_cli_path: voiceWhisperCliPath.trim(),
          whisper_model_path: voiceWhisperModelPath.trim(),
          auto_send_after_dictation: voiceAutoSend,
          auto_speak_responses: voiceAutoSpeak,
          silence_timeout_ms: clampedTimeout,
        },
      });

      setSettings(updated);
      syncVoiceDraft(updated);
      const freshStatus = await fetchVoiceStatus().catch(() => null);
      if (freshStatus) {
        setVoiceStatus(freshStatus);
      }
      onSettingsMutated?.();

      const activeProviderName = formatSttProviderLabel(
        freshStatus?.active_provider ?? updated.voice?.active_provider ?? "browser"
      );
      const isReady = Boolean(freshStatus?.stt_available ?? updated.voice?.stt_available);
      const keyNote =
        savedKeys.length > 0 ? ` Stored ${savedKeys.join(", ")} in encrypted vault.` : "";
      setVoiceFeedback({
        kind: isReady ? "ok" : "warn",
        text: isReady
          ? `Voice settings saved. Active provider: ${activeProviderName}.${keyNote}`
          : `Voice settings saved (currently using Browser Dictation fallback).${keyNote}`,
      });
      flashSaved("Voice settings saved");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save voice settings");
    } finally {
      setSavingVoice(false);
    }
  };

  const handleRebuildKbIndex = async () => {
    setRebuildingKb(true);
    setMaintenanceNote(null);
    setError(null);
    try {
      await jarvisClient.rebuildKbIndex();
      setMaintenanceNote("Knowledge Base index rebuilt.");
      onSettingsMutated?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to rebuild KB index");
    } finally {
      setRebuildingKb(false);
    }
  };

  const handleCleanupTraces = async () => {
    setCleaningTraces(true);
    setMaintenanceNote(null);
    setError(null);
    try {
      const res = await jarvisClient.cleanupOrphanedTraces();
      setMaintenanceNote(
        res.deleted_events > 0
          ? `Removed ${res.deleted_events} orphaned trace event${res.deleted_events === 1 ? "" : "s"}.`
          : "No orphaned trace events found."
      );
      onSettingsMutated?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to clean traces");
    } finally {
      setCleaningTraces(false);
    }
  };

  if (!open) return null;

  const notif = settings?.notifications;
  const sched = settings?.scheduler;
  const notifQuietOn =
    notif?.quiet_hours_start !== null &&
    notif?.quiet_hours_start !== undefined &&
    notif?.quiet_hours_end !== null &&
    notif?.quiet_hours_end !== undefined;
  const schedQuietOn =
    sched?.quiet_hours_start !== null &&
    sched?.quiet_hours_start !== undefined &&
    sched?.quiet_hours_end !== null &&
    sched?.quiet_hours_end !== undefined;

  const navItems: Array<{ id: SettingsSection; label: string }> = [
    { id: "general", label: "General" },
    { id: "models", label: "Models" },
    { id: "voice", label: "Voice" },
    { id: "secrets", label: "Secrets" },
    { id: "notifications", label: "Notifications & Schedule" },
    { id: "system", label: "System & Privacy" },
  ];

  const effectiveVoiceSttAvailable = Boolean(
    voiceStatus?.stt_available ?? settings?.voice?.stt_available
  );
  const effectiveVoiceActiveProvider =
    voiceStatus?.active_provider ?? settings?.voice?.active_provider ?? "browser";
  const effectiveVoiceAvailableProviders = voiceStatus?.available_providers ?? [];
  const effectiveVoiceProviderLabel = formatSttProviderLabel(effectiveVoiceActiveProvider);

  return (
    <div
      className="settings-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Settings"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="settings-modal">
        <aside className="settings-nav" aria-label="Settings sections">
          <div className="settings-nav-title">Settings</div>
          <div className="settings-nav-list">
            {navItems.map((item) => (
              <button
                key={item.id}
                type="button"
                className={`settings-nav-item ${section === item.id ? "is-active" : ""}`}
                onClick={() => setSection(item.id)}
              >
                {item.id === "voice" && (
                  <svg
                    className="settings-nav-icon"
                    width="14"
                    height="14"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.8"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    aria-hidden="true"
                  >
                    <path d="M12 1a3 3 0 0 0-3 3v8a3 3 0 0 0 6 0V4a3 3 0 0 0-3-3z" />
                    <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
                    <line x1="12" y1="19" x2="12" y2="23" />
                    <line x1="8" y1="23" x2="16" y2="23" />
                  </svg>
                )}
                {item.id === "secrets" && (
                  <svg
                    className="settings-nav-icon"
                    width="14"
                    height="14"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.8"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    aria-hidden="true"
                  >
                    <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
                    <circle cx="12" cy="11" r="2" />
                    <path d="M12 13v3" />
                  </svg>
                )}
                <span>{item.label}</span>
              </button>
            ))}
          </div>
          <div className="settings-nav-foot">
            <span className={`settings-conn-dot ${connected ? "is-on" : ""}`} />
            <span>{connected ? "jarvisd online" : "jarvisd offline"}</span>
          </div>
        </aside>

        <div className="settings-content-wrap">
          <header className="settings-head">
            <div className="settings-head-left">
              <h2>{navItems.find((n) => n.id === section)?.label}</h2>
              {savingHint && <span className="settings-saved-pill">{savingHint}</span>}
            </div>
            <button
              type="button"
              className="settings-close-btn"
              onClick={onClose}
              aria-label="Close settings"
              title="Close (Esc)"
            >
              ×
            </button>
          </header>

          {error && (
            <div className="settings-error-bar" role="alert">
              <span>{error}</span>
              <button type="button" onClick={() => setError(null)} aria-label="Dismiss">
                ×
              </button>
            </div>
          )}

          <div className="settings-body">
            {section === "general" && (
              <>
                <div className="settings-group">
                  <div className="settings-group-label">Personalization</div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Preferred name</div>
                      <div className="settings-row-desc">
                        Used in home greetings and synced to memory
                      </div>
                    </div>
                    <div className="settings-row-control settings-inline-input">
                      <input
                        type="text"
                        className="settings-input"
                        value={nameDraft}
                        placeholder="e.g. Alex"
                        maxLength={40}
                        disabled={savingName}
                        onChange={(e) => setNameDraft(e.target.value)}
                        onBlur={() => void handleCommitName()}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            e.currentTarget.blur();
                          }
                        }}
                      />
                    </div>
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Appearance</div>
                      <div className="settings-row-desc">Choose interface theme</div>
                    </div>
                    <div className="settings-row-control">
                      <div className="settings-segmented" role="radiogroup" aria-label="Theme">
                        {(["system", "dark", "light"] as ThemePreference[]).map((opt) => (
                          <button
                            key={opt}
                            type="button"
                            className={`settings-seg-btn ${themePreference === opt ? "is-active" : ""}`}
                            onClick={() => {
                              onSetTheme(opt);
                              flashSaved("Theme updated");
                            }}
                          >
                            {opt[0].toUpperCase() + opt.slice(1)}
                          </button>
                        ))}
                      </div>
                    </div>
                  </div>
                </div>

                <div className="settings-group">
                  <div className="settings-group-label">New thread defaults</div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Working folder</div>
                      <div
                        className="settings-row-desc settings-mono-truncate"
                        title={settings?.default_working_directory ?? ""}
                      >
                        {settings?.default_working_directory || (loading ? "Loading…" : "Not set")}
                      </div>
                    </div>
                    <div className="settings-row-control">
                      <button
                        type="button"
                        className="settings-btn"
                        disabled={pickingFolder || !connected}
                        onClick={() => void handlePickDefaultFolder()}
                      >
                        {pickingFolder ? "Choosing…" : "Choose…"}
                      </button>
                    </div>
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Permissions</div>
                      <div className="settings-row-desc">
                        Default approval level for new sessions
                      </div>
                    </div>
                    <div className="settings-row-control">
                      <div className="settings-segmented" role="radiogroup" aria-label="Permissions">
                        {(
                          [
                            { id: "manual", label: "Ask" },
                            { id: "assisted", label: "Assisted" },
                            { id: "allow-all", label: "Allow all" },
                          ] as Array<{ id: ThreadPermissionMode; label: string }>
                        ).map((opt) => (
                          <button
                            key={opt.id}
                            type="button"
                            className={`settings-seg-btn ${
                              newThreadDefaults.permission_mode === opt.id ? "is-active" : ""
                            }`}
                            onClick={() => {
                              onUpdateNewThreadDefaults({
                                ...newThreadDefaults,
                                permission_mode: opt.id,
                              });
                              flashSaved();
                            }}
                          >
                            {opt.label}
                          </button>
                        ))}
                      </div>
                    </div>
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Agent mode</div>
                      <div className="settings-row-desc">
                        Starting execution style for new sessions
                      </div>
                    </div>
                    <div className="settings-row-control">
                      <div className="settings-segmented" role="radiogroup" aria-label="Agent mode">
                        {(
                          [
                            { id: "interactive", label: "Interactive" },
                            { id: "plan", label: "Plan" },
                            { id: "autopilot", label: "Autopilot" },
                          ] as Array<{ id: ThreadAgentMode; label: string }>
                        ).map((opt) => (
                          <button
                            key={opt.id}
                            type="button"
                            className={`settings-seg-btn ${
                              newThreadDefaults.agent_mode === opt.id ? "is-active" : ""
                            }`}
                            onClick={() => {
                              onUpdateNewThreadDefaults({
                                ...newThreadDefaults,
                                agent_mode: opt.id,
                              });
                              flashSaved();
                            }}
                          >
                            {opt.label}
                          </button>
                        ))}
                      </div>
                    </div>
                  </div>
                </div>
              </>
            )}

            {section === "models" && (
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
                            onClick={() => openSecretInVault("GITHUB_TOKEN")}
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
                                  openSecretInVault(byokApiKeyEnv.trim() || undefined)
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
                                openSecretInVault(byokApiKeyEnv.trim() || undefined)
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
            )}

            {section === "voice" && (
              <div className="secrets-section">
                {/* Live Voice Status Header Card */}
                <div className="secrets-status-card">
                  <div className="secrets-status-top">
                    <div className="secrets-status-main">
                      <div className="secrets-status-title-row">
                        <span
                          className={`secrets-shield-badge ${
                            effectiveVoiceSttAvailable ? "is-ok" : "is-warn"
                          }`}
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
                        <span className="secrets-backend-label">
                          {effectiveVoiceProviderLabel}
                        </span>
                        <span
                          className={`secrets-health-pill ${
                            effectiveVoiceSttAvailable ? "is-ok" : "is-warn"
                          }`}
                        >
                          <span
                            className={`settings-status-dot ${
                              effectiveVoiceSttAvailable ? "is-ok" : "is-warn"
                            }`}
                          />
                          {effectiveVoiceSttAvailable ? "Ready" : "Needs Setup"}
                        </span>
                      </div>
                      <div className="secrets-backend-detail">
                        {effectiveVoiceSttAvailable
                          ? "Backend speech-to-text is active for dictation and Live Voice Mode."
                          : "No backend STT provider is ready yet. Configure Azure OpenAI, Gemini, OpenAI, Custom API, or Local Whisper below."}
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

                  <div className="secrets-status-pills">
                    <span className="secrets-meta-pill is-muted">
                      Active: {effectiveVoiceProviderLabel}
                    </span>
                    {effectiveVoiceAvailableProviders.length > 0 ? (
                      effectiveVoiceAvailableProviders.map((prov) => (
                        <span key={prov} className="secrets-meta-pill is-ok">
                          {formatSttProviderLabel(prov)}
                        </span>
                      ))
                    ) : (
                      <span className="secrets-meta-pill is-muted">
                        Fallback: Browser Dictation
                      </span>
                    )}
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

                {/* Provider Selection */}
                <div className="settings-group">
                  <div className="settings-group-label">Speech-to-text provider</div>
                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Active STT provider</div>
                      <div className="settings-row-desc">
                        Auto selects the best configured backend; pin a provider to override fallback order
                      </div>
                    </div>
                    <div className="settings-row-control">
                      <select
                        className="settings-select"
                        aria-label="Speech-to-text provider"
                        value={voiceProvider}
                        disabled={!connected || savingVoice}
                        onChange={(e) =>
                          setVoiceProvider(e.target.value as VoiceSttProviderPreference)
                        }
                      >
                        <option value="auto">Auto</option>
                        <option value="azure_openai">Azure OpenAI</option>
                        <option value="gemini">Gemini</option>
                        <option value="openai">OpenAI</option>
                        <option value="custom_openai">Custom / Other API</option>
                        <option value="local_whisper">Local Whisper</option>
                        <option value="browser">Browser Only</option>
                      </select>
                    </div>
                  </div>
                </div>

                {/* Azure OpenAI Voice Card */}
                <div className="settings-group">
                  <div className="settings-group-label-row">
                    <span className="settings-group-label">Azure OpenAI Voice</span>
                    <div className="settings-env-status">
                      <span
                        className={`settings-status-dot ${
                          settings?.voice?.azure_api_key_configured ? "is-ok" : "is-muted"
                        }`}
                      />
                      <span className="settings-env-label">
                        {settings?.voice?.azure_api_key_configured ? "Configured" : "Not set"}
                      </span>
                      <button
                        type="button"
                        className="settings-secret-link"
                        onClick={() =>
                          openSecretInVault(
                            voiceAzureApiKeyEnv.trim() || "VOICE_AZURE_OPENAI_API_KEY"
                          )
                        }
                      >
                        Secrets →
                      </button>
                    </div>
                  </div>
                  <div className="settings-copilot-card" style={{ marginTop: 4 }}>
                    <div className="settings-byok-grid">
                      <label className="settings-byok-field settings-byok-field-full">
                        <span>Endpoint URL</span>
                        <input
                          type="text"
                          className="settings-input"
                          value={voiceAzureEndpoint}
                          placeholder="https://<resource>.openai.azure.com"
                          spellCheck={false}
                          onChange={(e) => setVoiceAzureEndpoint(e.target.value)}
                        />
                      </label>

                      <label className="settings-byok-field">
                        <span>Deployment Name</span>
                        <input
                          type="text"
                          className="settings-input"
                          value={voiceAzureDeployment}
                          placeholder="whisper or gpt-4o-mini-transcribe"
                          spellCheck={false}
                          onChange={(e) => setVoiceAzureDeployment(e.target.value)}
                        />
                      </label>

                      <label className="settings-byok-field">
                        <span>API Version</span>
                        <input
                          type="text"
                          className="settings-input"
                          value={voiceAzureApiVersion}
                          placeholder="2024-06-01"
                          spellCheck={false}
                          onChange={(e) => setVoiceAzureApiVersion(e.target.value)}
                        />
                      </label>

                      <div className="settings-byok-field settings-byok-field-full">
                        <div className="settings-byok-label-row">
                          <label
                            htmlFor="voice-azure-key-input"
                            className="settings-byok-label-main"
                          >
                            <span>
                              API Key (<code>{voiceAzureApiKeyEnv || "VOICE_AZURE_OPENAI_API_KEY"}</code>)
                            </span>
                            {settings?.voice?.azure_api_key_configured && (
                              <span className="secrets-health-pill is-ok">Configured</span>
                            )}
                          </label>
                        </div>
                        <div style={{ display: "flex", gap: "8px", alignItems: "center" }}>
                          <div className="secrets-password-wrap" style={{ flex: 1 }}>
                            <input
                              id="voice-azure-key-input"
                              type={showAzureKey ? "text" : "password"}
                              className="settings-input secrets-mono-input"
                              value={azureKeyDraft}
                              placeholder={
                                settings?.voice?.azure_api_key_configured
                                  ? "Stored in encrypted vault — paste new key to rotate…"
                                  : "Paste Azure OpenAI Voice API key (write-only)…"
                              }
                              spellCheck={false}
                              autoComplete="new-password"
                              onChange={(e) => setAzureKeyDraft(e.target.value)}
                            />
                            <button
                              type="button"
                              className="secrets-eye-btn"
                              aria-label={showAzureKey ? "Hide key" : "Show key"}
                              onClick={() => setShowAzureKey((v) => !v)}
                            >
                              <VoiceEyeIcon open={showAzureKey} />
                            </button>
                          </div>
                          <button
                            type="button"
                            className="settings-btn"
                            disabled={
                              !connected ||
                              !azureKeyDraft.trim() ||
                              savingVoiceKey === "azure" ||
                              savingVoice
                            }
                            onClick={() =>
                              void handleSaveVoiceKey(
                                "azure",
                                voiceAzureApiKeyEnv,
                                "VOICE_AZURE_OPENAI_API_KEY",
                                azureKeyDraft,
                                "Azure OpenAI Voice STT key"
                              )
                            }
                          >
                            {savingVoiceKey === "azure" ? "Saving…" : "Save Key"}
                          </button>
                        </div>
                        <span className="settings-copilot-footnote">
                          Encrypted in Vault under <code>{voiceAzureApiKeyEnv || "VOICE_AZURE_OPENAI_API_KEY"}</code> — separate from Chat LLM keys.
                        </span>
                      </div>
                    </div>
                  </div>
                </div>

                {/* Gemini Voice Card */}
                <div className="settings-group">
                  <div className="settings-group-label-row">
                    <span className="settings-group-label">Gemini Voice</span>
                    <div className="settings-env-status">
                      <span
                        className={`settings-status-dot ${
                          settings?.voice?.gemini_api_key_configured ? "is-ok" : "is-muted"
                        }`}
                      />
                      <span className="settings-env-label">
                        {settings?.voice?.gemini_api_key_configured ? "Configured" : "Not set"}
                      </span>
                      <button
                        type="button"
                        className="settings-secret-link"
                        onClick={() =>
                          openSecretInVault(
                            voiceGeminiApiKeyEnv.trim() || "VOICE_GEMINI_API_KEY"
                          )
                        }
                      >
                        Secrets →
                      </button>
                    </div>
                  </div>
                  <div className="settings-copilot-card" style={{ marginTop: 4 }}>
                    <div className="settings-byok-grid">
                      <label className="settings-byok-field">
                        <span>Base URL</span>
                        <input
                          type="text"
                          className="settings-input"
                          value={voiceGeminiBaseUrl}
                          placeholder="https://generativelanguage.googleapis.com/v1beta"
                          spellCheck={false}
                          onChange={(e) => setVoiceGeminiBaseUrl(e.target.value)}
                        />
                      </label>

                      <label className="settings-byok-field">
                        <span>Model</span>
                        <input
                          type="text"
                          className="settings-input"
                          value={voiceGeminiSttModel}
                          placeholder="gemini-2.5-flash"
                          spellCheck={false}
                          onChange={(e) => setVoiceGeminiSttModel(e.target.value)}
                        />
                      </label>

                      <div className="settings-byok-field settings-byok-field-full">
                        <div className="settings-byok-label-row">
                          <label
                            htmlFor="voice-gemini-key-input"
                            className="settings-byok-label-main"
                          >
                            <span>
                              API Key (<code>{voiceGeminiApiKeyEnv || "VOICE_GEMINI_API_KEY"}</code>)
                            </span>
                            {settings?.voice?.gemini_api_key_configured && (
                              <span className="secrets-health-pill is-ok">Configured</span>
                            )}
                          </label>
                        </div>
                        <div style={{ display: "flex", gap: "8px", alignItems: "center" }}>
                          <div className="secrets-password-wrap" style={{ flex: 1 }}>
                            <input
                              id="voice-gemini-key-input"
                              type={showGeminiKey ? "text" : "password"}
                              className="settings-input secrets-mono-input"
                              value={geminiKeyDraft}
                              placeholder={
                                settings?.voice?.gemini_api_key_configured
                                  ? "Configured — paste new key to save to Vault…"
                                  : "Paste Gemini Voice API key (write-only)…"
                              }
                              spellCheck={false}
                              autoComplete="new-password"
                              onChange={(e) => setGeminiKeyDraft(e.target.value)}
                            />
                            <button
                              type="button"
                              className="secrets-eye-btn"
                              aria-label={showGeminiKey ? "Hide key" : "Show key"}
                              onClick={() => setShowGeminiKey((v) => !v)}
                            >
                              <VoiceEyeIcon open={showGeminiKey} />
                            </button>
                          </div>
                          <button
                            type="button"
                            className="settings-btn"
                            disabled={
                              !connected ||
                              !geminiKeyDraft.trim() ||
                              savingVoiceKey === "gemini" ||
                              savingVoice
                            }
                            onClick={() =>
                              void handleSaveVoiceKey(
                                "gemini",
                                voiceGeminiApiKeyEnv,
                                "VOICE_GEMINI_API_KEY",
                                geminiKeyDraft,
                                "Gemini Voice STT key"
                              )
                            }
                          >
                            {savingVoiceKey === "gemini" ? "Saving…" : "Save Key"}
                          </button>
                        </div>
                        <span className="settings-copilot-footnote">
                          Saves to <code>{voiceGeminiApiKeyEnv || "VOICE_GEMINI_API_KEY"}</code> in Vault (falls back to <code>GEMINI_API_KEY</code> if unset).
                        </span>
                      </div>
                    </div>
                  </div>
                </div>

                {/* OpenAI Voice Card */}
                <div className="settings-group">
                  <div className="settings-group-label-row">
                    <span className="settings-group-label">OpenAI Voice</span>
                    <div className="settings-env-status">
                      <span
                        className={`settings-status-dot ${
                          settings?.voice?.openai_api_key_configured ? "is-ok" : "is-muted"
                        }`}
                      />
                      <span className="settings-env-label">
                        {settings?.voice?.openai_api_key_configured ? "Configured" : "Not set"}
                      </span>
                      <button
                        type="button"
                        className="settings-secret-link"
                        onClick={() =>
                          openSecretInVault(
                            voiceOpenaiApiKeyEnv.trim() || "VOICE_OPENAI_API_KEY"
                          )
                        }
                      >
                        Secrets →
                      </button>
                    </div>
                  </div>
                  <div className="settings-copilot-card" style={{ marginTop: 4 }}>
                    <div className="settings-byok-grid">
                      <label className="settings-byok-field">
                        <span>Base URL</span>
                        <input
                          type="text"
                          className="settings-input"
                          value={voiceOpenaiBaseUrl}
                          placeholder="https://api.openai.com/v1"
                          spellCheck={false}
                          onChange={(e) => setVoiceOpenaiBaseUrl(e.target.value)}
                        />
                      </label>

                      <label className="settings-byok-field">
                        <span>Model</span>
                        <input
                          type="text"
                          className="settings-input"
                          value={voiceOpenaiSttModel}
                          placeholder="whisper-1 or gpt-4o-mini-transcribe"
                          spellCheck={false}
                          onChange={(e) => setVoiceOpenaiSttModel(e.target.value)}
                        />
                      </label>

                      <div className="settings-byok-field settings-byok-field-full">
                        <div className="settings-byok-label-row">
                          <label
                            htmlFor="voice-openai-key-input"
                            className="settings-byok-label-main"
                          >
                            <span>
                              API Key (<code>{voiceOpenaiApiKeyEnv || "VOICE_OPENAI_API_KEY"}</code>)
                            </span>
                            {settings?.voice?.openai_api_key_configured && (
                              <span className="secrets-health-pill is-ok">Configured</span>
                            )}
                          </label>
                        </div>
                        <div style={{ display: "flex", gap: "8px", alignItems: "center" }}>
                          <div className="secrets-password-wrap" style={{ flex: 1 }}>
                            <input
                              id="voice-openai-key-input"
                              type={showOpenaiKey ? "text" : "password"}
                              className="settings-input secrets-mono-input"
                              value={openaiKeyDraft}
                              placeholder={
                                settings?.voice?.openai_api_key_configured
                                  ? "Configured — paste new key to save to Vault…"
                                  : "Paste OpenAI Voice API key (write-only)…"
                              }
                              spellCheck={false}
                              autoComplete="new-password"
                              onChange={(e) => setOpenaiKeyDraft(e.target.value)}
                            />
                            <button
                              type="button"
                              className="secrets-eye-btn"
                              aria-label={showOpenaiKey ? "Hide key" : "Show key"}
                              onClick={() => setShowOpenaiKey((v) => !v)}
                            >
                              <VoiceEyeIcon open={showOpenaiKey} />
                            </button>
                          </div>
                          <button
                            type="button"
                            className="settings-btn"
                            disabled={
                              !connected ||
                              !openaiKeyDraft.trim() ||
                              savingVoiceKey === "openai" ||
                              savingVoice
                            }
                            onClick={() =>
                              void handleSaveVoiceKey(
                                "openai",
                                voiceOpenaiApiKeyEnv,
                                "VOICE_OPENAI_API_KEY",
                                openaiKeyDraft,
                                "OpenAI Voice STT key"
                              )
                            }
                          >
                            {savingVoiceKey === "openai" ? "Saving…" : "Save Key"}
                          </button>
                        </div>
                        <span className="settings-copilot-footnote">
                          Saves to <code>{voiceOpenaiApiKeyEnv || "VOICE_OPENAI_API_KEY"}</code> in Vault (falls back to <code>JARVIS_OPENAI_API_KEY</code> if unset).
                        </span>
                      </div>
                    </div>
                  </div>
                </div>

                {/* Custom / Other API Card */}
                <div className="settings-group">
                  <div className="settings-group-label-row">
                    <span className="settings-group-label">Custom / Other API (OpenAI-Compatible)</span>
                    <div className="settings-env-status">
                      <span
                        className={`settings-status-dot ${
                          settings?.voice?.custom_api_key_configured || voiceCustomBaseUrl.trim()
                            ? "is-ok"
                            : "is-muted"
                        }`}
                      />
                      <span className="settings-env-label">
                        {settings?.voice?.custom_api_key_configured
                          ? "Key Set"
                          : voiceCustomBaseUrl.trim()
                            ? "URL Set"
                            : "Optional"}
                      </span>
                      <button
                        type="button"
                        className="settings-secret-link"
                        onClick={() =>
                          openSecretInVault(
                            voiceCustomApiKeyEnv.trim() || "VOICE_CUSTOM_API_KEY"
                          )
                        }
                      >
                        Secrets →
                      </button>
                    </div>
                  </div>
                  <div className="settings-copilot-card" style={{ marginTop: 4 }}>
                    <div className="settings-preset-row">
                      <span className="settings-preset-label">Presets:</span>
                      {CUSTOM_VOICE_PRESETS.map((preset) => (
                        <button
                          key={preset.id}
                          type="button"
                          className={`settings-preset-chip ${
                            voiceCustomBaseUrl.trim() === preset.custom_base_url ? "is-active" : ""
                          }`}
                          onClick={() => {
                            setVoiceCustomLabel(preset.custom_label);
                            setVoiceCustomBaseUrl(preset.custom_base_url);
                            setVoiceCustomSttModel(preset.custom_stt_model);
                          }}
                        >
                          {preset.label}
                        </button>
                      ))}
                    </div>

                    <div className="settings-byok-grid">
                      <label className="settings-byok-field">
                        <span>Label</span>
                        <input
                          type="text"
                          className="settings-input"
                          value={voiceCustomLabel}
                          placeholder="e.g. Groq Whisper or Local Speaches"
                          onChange={(e) => setVoiceCustomLabel(e.target.value)}
                        />
                      </label>

                      <label className="settings-byok-field">
                        <span>Model</span>
                        <input
                          type="text"
                          className="settings-input"
                          value={voiceCustomSttModel}
                          placeholder="whisper-large-v3-turbo"
                          spellCheck={false}
                          onChange={(e) => setVoiceCustomSttModel(e.target.value)}
                        />
                      </label>

                      <label className="settings-byok-field settings-byok-field-full">
                        <span>Base URL</span>
                        <input
                          type="text"
                          className="settings-input"
                          value={voiceCustomBaseUrl}
                          placeholder="https://api.groq.com/openai/v1 or http://127.0.0.1:8000/v1"
                          spellCheck={false}
                          onChange={(e) => setVoiceCustomBaseUrl(e.target.value)}
                        />
                      </label>

                      <div className="settings-byok-field settings-byok-field-full">
                        <div className="settings-byok-label-row">
                          <label
                            htmlFor="voice-custom-key-input"
                            className="settings-byok-label-main"
                          >
                            <span>
                              API Key (<code>{voiceCustomApiKeyEnv || "VOICE_CUSTOM_API_KEY"}</code>)
                            </span>
                            {settings?.voice?.custom_api_key_configured && (
                              <span className="secrets-health-pill is-ok">Configured</span>
                            )}
                          </label>
                        </div>
                        <div style={{ display: "flex", gap: "8px", alignItems: "center" }}>
                          <div className="secrets-password-wrap" style={{ flex: 1 }}>
                            <input
                              id="voice-custom-key-input"
                              type={showCustomKey ? "text" : "password"}
                              className="settings-input secrets-mono-input"
                              value={customKeyDraft}
                              placeholder={
                                settings?.voice?.custom_api_key_configured
                                  ? "Stored in encrypted vault — paste new key to rotate…"
                                  : "Optional for localhost servers; paste API key if required…"
                              }
                              spellCheck={false}
                              autoComplete="new-password"
                              onChange={(e) => setCustomKeyDraft(e.target.value)}
                            />
                            <button
                              type="button"
                              className="secrets-eye-btn"
                              aria-label={showCustomKey ? "Hide key" : "Show key"}
                              onClick={() => setShowCustomKey((v) => !v)}
                            >
                              <VoiceEyeIcon open={showCustomKey} />
                            </button>
                          </div>
                          <button
                            type="button"
                            className="settings-btn"
                            disabled={
                              !connected ||
                              !customKeyDraft.trim() ||
                              savingVoiceKey === "custom" ||
                              savingVoice
                            }
                            onClick={() =>
                              void handleSaveVoiceKey(
                                "custom",
                                voiceCustomApiKeyEnv,
                                "VOICE_CUSTOM_API_KEY",
                                customKeyDraft,
                                "Custom OpenAI-compatible Voice API key"
                              )
                            }
                          >
                            {savingVoiceKey === "custom" ? "Saving…" : "Save Key"}
                          </button>
                        </div>
                        <span className="settings-copilot-footnote">
                          Works with Groq, local Faster-Whisper / Speaches, or any OpenAI <code>/audio/transcriptions</code> server. API key is optional for localhost.
                        </span>
                      </div>
                    </div>
                  </div>
                </div>

                {/* Local Whisper (Offline) Card */}
                <div className="settings-group">
                  <div className="settings-group-label-row">
                    <span className="settings-group-label">Local Whisper (Offline)</span>
                    <div className="settings-env-status">
                      <span
                        className={`settings-status-dot ${
                          settings?.voice?.local_whisper_available ? "is-ok" : "is-muted"
                        }`}
                      />
                      <span className="settings-env-label">
                        {settings?.voice?.local_whisper_available ? "Available" : "Not detected"}
                      </span>
                    </div>
                  </div>
                  <div className="settings-copilot-card" style={{ marginTop: 4 }}>
                    <div className="settings-byok-grid">
                      <label className="settings-byok-field settings-byok-field-full">
                        <span>Whisper CLI Path</span>
                        <input
                          type="text"
                          className="settings-input secrets-mono-input"
                          value={voiceWhisperCliPath}
                          placeholder="Leave blank to auto-detect whisper-cli / whisper.exe on PATH"
                          spellCheck={false}
                          onChange={(e) => setVoiceWhisperCliPath(e.target.value)}
                        />
                      </label>

                      <label className="settings-byok-field settings-byok-field-full">
                        <span>Model .bin Path</span>
                        <input
                          type="text"
                          className="settings-input secrets-mono-input"
                          value={voiceWhisperModelPath}
                          placeholder="e.g. C:\models\ggml-base.en.bin"
                          spellCheck={false}
                          onChange={(e) => setVoiceWhisperModelPath(e.target.value)}
                        />
                      </label>
                    </div>
                  </div>
                </div>

                {/* Behavior Toggles */}
                <div className="settings-group">
                  <div className="settings-group-label">Behavior</div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Auto-send after dictation</div>
                      <div className="settings-row-desc">
                        Submit transcribed speech immediately instead of inserting into the draft box
                      </div>
                    </div>
                    <Switch
                      label="Auto-send after dictation"
                      checked={voiceAutoSend}
                      disabled={!connected || savingVoice}
                      onChange={setVoiceAutoSend}
                    />
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Auto-speak responses in Voice Mode</div>
                      <div className="settings-row-desc">
                        Read Jarvis replies aloud automatically during hands-free Voice Mode
                      </div>
                    </div>
                    <Switch
                      label="Auto-speak responses in Voice Mode"
                      checked={voiceAutoSpeak}
                      disabled={!connected || savingVoice}
                      onChange={setVoiceAutoSpeak}
                    />
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Silence timeout (ms)</div>
                      <div className="settings-row-desc">
                        Pause duration after speech before Voice Activity Detection stops recording (300–10000 ms)
                      </div>
                    </div>
                    <div className="settings-row-control settings-inline-input">
                      <input
                        type="number"
                        className="settings-input secrets-mono-input"
                        min={300}
                        max={10000}
                        step={100}
                        value={voiceSilenceTimeoutMs}
                        disabled={!connected || savingVoice}
                        onChange={(e) => {
                          const nextVal = Number(e.target.value);
                          setVoiceSilenceTimeoutMs(Number.isFinite(nextVal) ? nextVal : 1400);
                        }}
                      />
                    </div>
                  </div>
                </div>

                {/* Save Action Footer */}
                <div className="settings-byok-actions">
                  <div className="settings-copilot-footnote">
                    Settings persist to <code>jarvis.toml</code>. API keys are encrypted in the Vault and activate Voice immediately.
                  </div>
                  <button
                    type="button"
                    className="settings-btn-primary"
                    disabled={savingVoice || savingVoiceKey !== null || !connected}
                    onClick={() => void handleSaveVoiceSettings()}
                  >
                    {savingVoice ? "Saving…" : "Save Voice Settings"}
                  </button>
                </div>
              </div>
            )}

            {section === "secrets" && (
              <SecretsSettingsSection
                connected={connected}
                initialFocusSecret={focusedSecretName}
                onClearInitialFocus={() => setFocusedSecretName(null)}
                onRefreshProviders={onRefreshProviders}
                onSettingsMutated={handleSecretsMutated}
                onFlashSaved={flashSaved}
                onError={setError}
              />
            )}

            {section === "notifications" && (
              <>
                <div className="settings-group">
                  <div className="settings-group-label">Notifications</div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Enable notifications</div>
                      <div className="settings-row-desc">
                        Dispatch desktop & webhook alerts when agents need attention
                      </div>
                    </div>
                    <Switch
                      label="Enable notifications"
                      checked={Boolean(notif?.enabled)}
                      disabled={!notif}
                      onChange={(enabled) => void patchSettings({ notifications: { enabled } })}
                    />
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Approval requests</div>
                      <div className="settings-row-desc">Notify when a gated action waits</div>
                    </div>
                    <Switch
                      label="Approval requests"
                      checked={Boolean(notif?.notify_on_approval)}
                      disabled={!notif || !notif.enabled}
                      onChange={(notify_on_approval) =>
                        void patchSettings({ notifications: { notify_on_approval } })
                      }
                    />
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Clarifications</div>
                      <div className="settings-row-desc">Notify when Jarvis asks a question</div>
                    </div>
                    <Switch
                      label="Clarifications"
                      checked={Boolean(notif?.notify_on_clarification)}
                      disabled={!notif || !notif.enabled}
                      onChange={(notify_on_clarification) =>
                        void patchSettings({ notifications: { notify_on_clarification } })
                      }
                    />
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Sign-in required</div>
                      <div className="settings-row-desc">Notify when browser auth is paused</div>
                    </div>
                    <Switch
                      label="Sign-in required"
                      checked={Boolean(notif?.notify_on_auth_required)}
                      disabled={!notif || !notif.enabled}
                      onChange={(notify_on_auth_required) =>
                        void patchSettings({ notifications: { notify_on_auth_required } })
                      }
                    />
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Run failures</div>
                      <div className="settings-row-desc">Notify when a run fails</div>
                    </div>
                    <Switch
                      label="Run failures"
                      checked={Boolean(notif?.notify_on_failure)}
                      disabled={!notif || !notif.enabled}
                      onChange={(notify_on_failure) =>
                        void patchSettings({ notifications: { notify_on_failure } })
                      }
                    />
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Quiet hours</div>
                      <div className="settings-row-desc">Suppress alerts during local hours</div>
                    </div>
                    <div className="settings-row-control settings-quiet-controls">
                      {notifQuietOn && notif && (
                        <>
                          <select
                            className="settings-select settings-select-sm"
                            aria-label="Notification quiet hours start"
                            value={notif.quiet_hours_start ?? 22}
                            onChange={(e) =>
                              void patchSettings({
                                notifications: {
                                  quiet_hours_start: Number(e.target.value),
                                  quiet_hours_end: notif.quiet_hours_end ?? 7,
                                },
                              })
                            }
                          >
                            {HOURS.map((h) => (
                              <option key={h} value={h}>
                                {formatHour(h)}
                              </option>
                            ))}
                          </select>
                          <span className="settings-sep">to</span>
                          <select
                            className="settings-select settings-select-sm"
                            aria-label="Notification quiet hours end"
                            value={notif.quiet_hours_end ?? 7}
                            onChange={(e) =>
                              void patchSettings({
                                notifications: {
                                  quiet_hours_start: notif.quiet_hours_start ?? 22,
                                  quiet_hours_end: Number(e.target.value),
                                },
                              })
                            }
                          >
                            {HOURS.map((h) => (
                              <option key={h} value={h}>
                                {formatHour(h)}
                              </option>
                            ))}
                          </select>
                        </>
                      )}
                      <Switch
                        label="Notification quiet hours"
                        checked={notifQuietOn}
                        disabled={!notif}
                        onChange={(on) =>
                          void patchSettings({
                            notifications: on
                              ? { quiet_hours_start: 22, quiet_hours_end: 7 }
                              : { clear_quiet_hours: true },
                          })
                        }
                      />
                    </div>
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Weekdays only</div>
                      <div className="settings-row-desc">Mute notifications on weekends</div>
                    </div>
                    <Switch
                      label="Notification weekdays only"
                      checked={Boolean(notif?.weekdays_only)}
                      disabled={!notif}
                      onChange={(weekdays_only) =>
                        void patchSettings({ notifications: { weekdays_only } })
                      }
                    />
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Teams webhook</div>
                      <div className="settings-row-desc">
                        Read from <code>{settings?.security.teams_webhook_env ?? "TEAMS_WEBHOOK_URL"}</code>
                      </div>
                    </div>
                    <div className="settings-env-status">
                      <span
                        className={`settings-status-dot ${
                          settings?.security.teams_webhook_configured ? "is-ok" : "is-muted"
                        }`}
                      />
                      <span className="settings-env-label">
                        {settings?.security.teams_webhook_configured ? "Configured" : "Not set"}
                      </span>
                      <button
                        type="button"
                        className="settings-secret-link"
                        onClick={() =>
                          openSecretInVault(
                            settings?.security.teams_webhook_env ?? "TEAMS_WEBHOOK_URL"
                          )
                        }
                      >
                        Secrets →
                      </button>
                    </div>
                  </div>
                </div>

                <div className="settings-group">
                  <div className="settings-group-label">Background scheduler</div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Single-flight per agent</div>
                      <div className="settings-row-desc">
                        Skip scheduled ticks if an agent already has an active run
                      </div>
                    </div>
                    <Switch
                      label="Single-flight per agent"
                      checked={Boolean(sched?.single_flight_per_agent)}
                      disabled={!sched}
                      onChange={(single_flight_per_agent) =>
                        void patchSettings({ scheduler: { single_flight_per_agent } })
                      }
                    />
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Scheduler quiet hours</div>
                      <div className="settings-row-desc">
                        Pause cron & interval automations during local hours
                      </div>
                    </div>
                    <div className="settings-row-control settings-quiet-controls">
                      {schedQuietOn && sched && (
                        <>
                          <select
                            className="settings-select settings-select-sm"
                            aria-label="Scheduler quiet hours start"
                            value={sched.quiet_hours_start ?? 23}
                            onChange={(e) =>
                              void patchSettings({
                                scheduler: {
                                  quiet_hours_start: Number(e.target.value),
                                  quiet_hours_end: sched.quiet_hours_end ?? 7,
                                },
                              })
                            }
                          >
                            {HOURS.map((h) => (
                              <option key={h} value={h}>
                                {formatHour(h)}
                              </option>
                            ))}
                          </select>
                          <span className="settings-sep">to</span>
                          <select
                            className="settings-select settings-select-sm"
                            aria-label="Scheduler quiet hours end"
                            value={sched.quiet_hours_end ?? 7}
                            onChange={(e) =>
                              void patchSettings({
                                scheduler: {
                                  quiet_hours_start: sched.quiet_hours_start ?? 23,
                                  quiet_hours_end: Number(e.target.value),
                                },
                              })
                            }
                          >
                            {HOURS.map((h) => (
                              <option key={h} value={h}>
                                {formatHour(h)}
                              </option>
                            ))}
                          </select>
                        </>
                      )}
                      <Switch
                        label="Scheduler quiet hours"
                        checked={schedQuietOn}
                        disabled={!sched}
                        onChange={(on) =>
                          void patchSettings({
                            scheduler: on
                              ? { quiet_hours_start: 23, quiet_hours_end: 7 }
                              : { clear_quiet_hours: true },
                          })
                        }
                      />
                    </div>
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Weekdays only</div>
                      <div className="settings-row-desc">
                        Skip scheduled automations on Saturday and Sunday
                      </div>
                    </div>
                    <Switch
                      label="Scheduler weekdays only"
                      checked={Boolean(sched?.weekdays_only)}
                      disabled={!sched}
                      onChange={(weekdays_only) =>
                        void patchSettings({ scheduler: { weekdays_only } })
                      }
                    />
                  </div>
                </div>
              </>
            )}

            {section === "system" && (
              <>
                <div className="settings-group">
                  <div className="settings-group-label">Privacy & security</div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Redact secrets in logs</div>
                      <div className="settings-row-desc">
                        Scrub API keys and tokens from audit bundles and trace exports
                      </div>
                    </div>
                    <Switch
                      label="Redact secrets in logs"
                      checked={Boolean(settings?.security.redact_secrets_in_logs)}
                      disabled={!settings}
                      onChange={(redact_secrets_in_logs) =>
                        void patchSettings({ redact_secrets_in_logs })
                      }
                    />
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">API bearer token</div>
                      <div className="settings-row-desc">
                        Env var <code>{settings?.security.api_token_env ?? "JARVIS_API_TOKEN"}</code>
                      </div>
                    </div>
                    <div className="settings-env-status">
                      <span
                        className={`settings-status-dot ${
                          settings?.security.api_token_configured ? "is-ok" : "is-muted"
                        }`}
                      />
                      <span className="settings-env-label">
                        {settings?.security.api_token_configured ? "Enabled" : "Local only"}
                      </span>
                      <button
                        type="button"
                        className="settings-secret-link"
                        onClick={() =>
                          openSecretInVault(
                            settings?.security.api_token_env ?? "JARVIS_API_TOKEN"
                          )
                        }
                      >
                        Secrets →
                      </button>
                    </div>
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Inbox webhook secret</div>
                      <div className="settings-row-desc">
                        Env var{" "}
                        <code>{settings?.security.inbox_secret_env ?? "JARVIS_INBOX_SECRET"}</code>
                      </div>
                    </div>
                    <div className="settings-env-status">
                      <span
                        className={`settings-status-dot ${
                          settings?.security.inbox_secret_configured ? "is-ok" : "is-muted"
                        }`}
                      />
                      <span className="settings-env-label">
                        {settings?.security.inbox_secret_configured ? "Configured" : "Not set"}
                      </span>
                      <button
                        type="button"
                        className="settings-secret-link"
                        onClick={() =>
                          openSecretInVault(
                            settings?.security.inbox_secret_env ?? "JARVIS_INBOX_SECRET"
                          )
                        }
                      >
                        Secrets →
                      </button>
                    </div>
                  </div>
                </div>

                <div className="settings-group">
                  <div className="settings-group-label">Daemon</div>
                  <div className="settings-kv-grid">
                    <div className="settings-kv">
                      <span>Version</span>
                      <code>v{settings?.daemon.version ?? "—"}</code>
                    </div>
                    <div className="settings-kv">
                      <span>Address</span>
                      <code>{settings?.daemon.bind_addr ?? "—"}</code>
                    </div>
                    <div className="settings-kv">
                      <span>Uptime</span>
                      <code>
                        {settings ? formatUptime(settings.daemon.uptime_secs) : "—"}
                      </code>
                    </div>
                    <div className="settings-kv">
                      <span>Harness</span>
                      <code>{settings?.daemon.active_harness ?? "—"}</code>
                    </div>
                    <div className="settings-kv">
                      <span>Config file</span>
                      <code title={settings?.config_path ?? ""}>
                        {settings?.config_path ?? "—"}
                      </code>
                    </div>
                    <div className="settings-kv">
                      <span>Knowledge Base</span>
                      <code title={settings?.daemon.knowledge_dir ?? ""}>
                        {settings?.daemon.knowledge_dir ?? "—"}
                      </code>
                    </div>
                  </div>
                </div>

                <div className="settings-group">
                  <div className="settings-group-label">Maintenance</div>
                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Knowledge Base index</div>
                      <div className="settings-row-desc">
                        Regenerate wiki index and backlinks from markdown files
                      </div>
                    </div>
                    <button
                      type="button"
                      className="settings-btn"
                      disabled={rebuildingKb || !connected}
                      onClick={() => void handleRebuildKbIndex()}
                    >
                      {rebuildingKb ? "Rebuilding…" : "Rebuild index"}
                    </button>
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Orphaned traces</div>
                      <div className="settings-row-desc">
                        Remove stray events that are no longer attached to any run
                      </div>
                    </div>
                    <button
                      type="button"
                      className="settings-btn"
                      disabled={cleaningTraces || !connected}
                      onClick={() => void handleCleanupTraces()}
                    >
                      {cleaningTraces ? "Cleaning…" : "Clean traces"}
                    </button>
                  </div>

                  {maintenanceNote && (
                    <div className="settings-maintenance-note">{maintenanceNote}</div>
                  )}
                </div>
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
