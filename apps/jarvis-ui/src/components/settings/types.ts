import type React from "react";
import type { ThemePreference } from "../../lib/theme";
import type {
  NewThreadDefaults,
  ProvidersStatusResponse,
  SettingsSection,
} from "../../types/jarvis";

export type SettingsGroupId = "general" | "models" | "mcp" | "autonomy" | "system";

export function resolveSettingsGroup(sec: SettingsSection): SettingsGroupId {
  switch (sec) {
    case "general":
      return "general";
    case "models":
    case "voice":
      return "models";
    case "mcp":
    case "secrets":
    case "notifications":
      return "mcp";
    case "autonomy":
    case "guardrails":
      return "autonomy";
    case "system":
      return "system";
  }
}

export interface SettingsModalProps {
  open: boolean;
  onClose: () => void;
  embedded?: boolean;
  activeSection?: SettingsSection;
  onSectionChange?: (section: SettingsSection) => void;
  renderCustomSection?: (section: SettingsSection) => React.ReactNode;
  backLabel?: string;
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

export interface DesktopStatus {
  hotkey: string;
  autostart: boolean;
  is_desktop: boolean;
}

export interface ByokPreset {
  id: string;
  label: string;
  type: "openai" | "azure" | "anthropic";
  wire_api: "completions" | "responses";
  base_url: string;
  api_key_env: string;
  azure_api_version?: string;
}

export type VoiceProviderTab =
  | "azure_openai"
  | "openai"
  | "gemini"
  | "custom_openai"
  | "local_whisper"
  | "browser";

export interface CustomVoicePreset {
  id: string;
  label: string;
  custom_label: string;
  custom_base_url: string;
  custom_stt_model: string;
}

export interface VoiceFeedback {
  kind: "ok" | "warn";
  text: string;
}

export interface VoiceDraft {
  sttProvider: VoiceProviderTab;
  azureEndpoint: string;
  azureDeployment: string;
  azureApiVersion: string;
  azureApiKeyEnv: string;
  openaiBaseUrl: string;
  openaiSttModel: string;
  openaiApiKeyEnv: string;
  geminiBaseUrl: string;
  geminiSttModel: string;
  geminiApiKeyEnv: string;
  customLabel: string;
  customBaseUrl: string;
  customSttModel: string;
  customApiKeyEnv: string;
  whisperCliPath: string;
  whisperModelPath: string;
  autoSend: boolean;
  autoSpeak: boolean;
  silenceTimeoutMs: number;
}

export type VoiceKeyProvider = "azure" | "openai" | "gemini" | "custom";

export interface VoiceKeyDrafts {
  azure: string;
  openai: string;
  gemini: string;
  custom: string;
}

export interface VoiceKeyVisibility {
  azure: boolean;
  openai: boolean;
  gemini: boolean;
  custom: boolean;
}
