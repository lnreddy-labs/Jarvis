import React from "react";
import type { SettingsResponse } from "../../types/jarvis";
import { VoiceEyeIcon } from "./SettingsPrimitives";
import type {
  CustomVoicePreset,
  VoiceDraft,
  VoiceKeyDrafts,
  VoiceKeyProvider,
  VoiceKeyVisibility,
} from "./types";

const CUSTOM_VOICE_PRESETS: CustomVoicePreset[] = [
  {
    id: "groq",
    label: "Groq",
    custom_label: "Groq Whisper",
    custom_base_url: "https://api.groq.com/openai/v1",
    custom_stt_model: "whisper-large-v3-turbo",
  },
  {
    id: "local_whisper_server",
    label: "Local Whisper Server",
    custom_label: "Local Whisper Server",
    custom_base_url: "http://127.0.0.1:8000/v1",
    custom_stt_model: "Systran/faster-whisper-small",
  },
];

interface VoiceApiKeyFieldProps {
  inputId: string;
  label: string;
  configured: boolean;
  value: string;
  show: boolean;
  emptyPlaceholder: string;
  secretName: string;
  onChange: (value: string) => void;
  onToggleShow: () => void;
  onOpenSecretInVault: (secretName?: string) => void;
}

const VoiceApiKeyField: React.FC<VoiceApiKeyFieldProps> = ({
  inputId,
  label,
  configured,
  value,
  show,
  emptyPlaceholder,
  secretName,
  onChange,
  onToggleShow,
  onOpenSecretInVault,
}) => (
  <div className="settings-byok-field settings-byok-field-full">
    <div className="settings-byok-label-row">
      <label htmlFor={inputId} className="settings-byok-label-main">
        <span>{label}</span>
        {configured && <span className="secrets-health-pill is-ok">Saved in Vault</span>}
      </label>
      <button
        type="button"
        className="settings-secret-link"
        onClick={() => onOpenSecretInVault(secretName)}
      >
        Secrets →
      </button>
    </div>
    <div className="secrets-password-wrap">
      <input
        id={inputId}
        type={show ? "text" : "password"}
        className="settings-input secrets-mono-input"
        value={value}
        placeholder={configured ? "Saved in Vault — paste new key to replace…" : emptyPlaceholder}
        spellCheck={false}
        autoComplete="new-password"
        onChange={(e) => onChange(e.target.value)}
      />
      <button
        type="button"
        className="secrets-eye-btn"
        aria-label={show ? "Hide key" : "Show key"}
        onClick={onToggleShow}
      >
        <VoiceEyeIcon open={show} />
      </button>
    </div>
  </div>
);

export interface VoiceProviderCardsProps {
  draft: VoiceDraft;
  onUpdateDraft: (patch: Partial<VoiceDraft>) => void;
  settings: SettingsResponse | null;
  keyDrafts: VoiceKeyDrafts;
  showKeys: VoiceKeyVisibility;
  onChangeKeyDraft: (provider: VoiceKeyProvider, value: string) => void;
  onToggleShowKey: (provider: VoiceKeyProvider) => void;
  onOpenSecretInVault: (secretName?: string) => void;
}

export const VoiceProviderCards: React.FC<VoiceProviderCardsProps> = ({
  draft,
  onUpdateDraft,
  settings,
  keyDrafts,
  showKeys,
  onChangeKeyDraft,
  onToggleShowKey,
  onOpenSecretInVault,
}) => {
  if (draft.sttProvider === "azure_openai") {
    return (
      <div className="settings-copilot-card">
        <div className="settings-byok-grid">
          <label className="settings-byok-field settings-byok-field-full">
            <span>Endpoint URL</span>
            <input
              type="text"
              className="settings-input"
              value={draft.azureEndpoint}
              placeholder="https://<resource>.openai.azure.com or Foundry Target URI"
              spellCheck={false}
              onChange={(e) => onUpdateDraft({ azureEndpoint: e.target.value })}
            />
            <span className="settings-copilot-footnote">
              Supports Azure OpenAI endpoint, Foundry project endpoint, or the deployment&apos;s full Target URI.
            </span>
          </label>

          <label className="settings-byok-field">
            <span>Deployment Name</span>
            <input
              type="text"
              className="settings-input"
              value={draft.azureDeployment}
              placeholder="gpt-4o-mini-transcribe or whisper"
              spellCheck={false}
              onChange={(e) => onUpdateDraft({ azureDeployment: e.target.value })}
            />
          </label>

          <label className="settings-byok-field">
            <span>API Version</span>
            <input
              type="text"
              className="settings-input"
              value={draft.azureApiVersion}
              placeholder="2025-03-01-preview"
              spellCheck={false}
              onChange={(e) => onUpdateDraft({ azureApiVersion: e.target.value })}
            />
            <span className="settings-copilot-footnote">
              Default <code>2025-03-01-preview</code> works with{" "}
              <code>gpt-4o-mini-transcribe</code> and <code>whisper</code> (ignored if full Target URI includes{" "}
              <code>api-version</code>).
            </span>
          </label>

          <VoiceApiKeyField
            inputId="voice-azure-key-input"
            label="API Key"
            configured={Boolean(settings?.voice?.azure_api_key_configured)}
            value={keyDrafts.azure}
            show={showKeys.azure}
            emptyPlaceholder="Paste Azure OpenAI / Foundry API key…"
            secretName={draft.azureApiKeyEnv.trim() || "VOICE_AZURE_OPENAI_API_KEY"}
            onChange={(value) => onChangeKeyDraft("azure", value)}
            onToggleShow={() => onToggleShowKey("azure")}
            onOpenSecretInVault={onOpenSecretInVault}
          />
        </div>
      </div>
    );
  }

  if (draft.sttProvider === "openai") {
    return (
      <div className="settings-copilot-card">
        <div className="settings-byok-grid">
          <label className="settings-byok-field settings-byok-field-full">
            <span>Model</span>
            <input
              type="text"
              className="settings-input"
              value={draft.openaiSttModel}
              placeholder="whisper-1 or gpt-4o-mini-transcribe"
              spellCheck={false}
              onChange={(e) => onUpdateDraft({ openaiSttModel: e.target.value })}
            />
          </label>

          <VoiceApiKeyField
            inputId="voice-openai-key-input"
            label="API Key"
            configured={Boolean(settings?.voice?.openai_api_key_configured)}
            value={keyDrafts.openai}
            show={showKeys.openai}
            emptyPlaceholder="Paste OpenAI Voice API key…"
            secretName={draft.openaiApiKeyEnv.trim() || "VOICE_OPENAI_API_KEY"}
            onChange={(value) => onChangeKeyDraft("openai", value)}
            onToggleShow={() => onToggleShowKey("openai")}
            onOpenSecretInVault={onOpenSecretInVault}
          />
        </div>
      </div>
    );
  }

  if (draft.sttProvider === "gemini") {
    return (
      <div className="settings-copilot-card">
        <div className="settings-byok-grid">
          <label className="settings-byok-field settings-byok-field-full">
            <span>Model</span>
            <input
              type="text"
              className="settings-input"
              value={draft.geminiSttModel}
              placeholder="gemini-2.5-flash"
              spellCheck={false}
              onChange={(e) => onUpdateDraft({ geminiSttModel: e.target.value })}
            />
          </label>

          <VoiceApiKeyField
            inputId="voice-gemini-key-input"
            label="API Key"
            configured={Boolean(settings?.voice?.gemini_api_key_configured)}
            value={keyDrafts.gemini}
            show={showKeys.gemini}
            emptyPlaceholder="Paste Gemini Voice API key…"
            secretName={draft.geminiApiKeyEnv.trim() || "VOICE_GEMINI_API_KEY"}
            onChange={(value) => onChangeKeyDraft("gemini", value)}
            onToggleShow={() => onToggleShowKey("gemini")}
            onOpenSecretInVault={onOpenSecretInVault}
          />
        </div>
      </div>
    );
  }

  if (draft.sttProvider === "custom_openai") {
    return (
      <div className="settings-copilot-card">
        <div className="settings-preset-row">
          <span className="settings-preset-label">Presets:</span>
          {CUSTOM_VOICE_PRESETS.map((preset) => (
            <button
              key={preset.id}
              type="button"
              className={`settings-preset-chip ${
                draft.customBaseUrl.trim() === preset.custom_base_url ? "is-active" : ""
              }`}
              onClick={() =>
                onUpdateDraft({
                  customLabel: preset.custom_label,
                  customBaseUrl: preset.custom_base_url,
                  customSttModel: preset.custom_stt_model,
                })
              }
            >
              {preset.label}
            </button>
          ))}
        </div>

        <div className="settings-byok-grid">
          <label className="settings-byok-field settings-byok-field-full">
            <span>Base URL</span>
            <input
              type="text"
              className="settings-input"
              value={draft.customBaseUrl}
              placeholder="https://api.groq.com/openai/v1 or http://127.0.0.1:8000/v1"
              spellCheck={false}
              onChange={(e) => onUpdateDraft({ customBaseUrl: e.target.value })}
            />
          </label>

          <label className="settings-byok-field settings-byok-field-full">
            <span>Model</span>
            <input
              type="text"
              className="settings-input"
              value={draft.customSttModel}
              placeholder="whisper-large-v3-turbo"
              spellCheck={false}
              onChange={(e) => onUpdateDraft({ customSttModel: e.target.value })}
            />
          </label>

          <VoiceApiKeyField
            inputId="voice-custom-key-input"
            label="API Key (optional for localhost)"
            configured={Boolean(settings?.voice?.custom_api_key_configured)}
            value={keyDrafts.custom}
            show={showKeys.custom}
            emptyPlaceholder="Optional for localhost; paste API key if required…"
            secretName={draft.customApiKeyEnv.trim() || "VOICE_CUSTOM_API_KEY"}
            onChange={(value) => onChangeKeyDraft("custom", value)}
            onToggleShow={() => onToggleShowKey("custom")}
            onOpenSecretInVault={onOpenSecretInVault}
          />
        </div>
      </div>
    );
  }

  if (draft.sttProvider === "local_whisper") {
    return (
      <div className="settings-copilot-card">
        <div className="settings-byok-grid">
          <label className="settings-byok-field settings-byok-field-full">
            <span>CLI Path</span>
            <input
              type="text"
              className="settings-input secrets-mono-input"
              value={draft.whisperCliPath}
              placeholder="whisper-cli.exe (leave blank to auto-detect on PATH)"
              spellCheck={false}
              onChange={(e) => onUpdateDraft({ whisperCliPath: e.target.value })}
            />
          </label>

          <label className="settings-byok-field settings-byok-field-full">
            <span>Model Path</span>
            <input
              type="text"
              className="settings-input secrets-mono-input"
              value={draft.whisperModelPath}
              placeholder="e.g. C:\models\ggml-base.en.bin"
              spellCheck={false}
              onChange={(e) => onUpdateDraft({ whisperModelPath: e.target.value })}
            />
          </label>
        </div>
      </div>
    );
  }

  return (
    <div className="settings-copilot-card">
      <div className="settings-copilot-footnote">
        Uses the browser&apos;s built-in speech recognition with no API key. Desktop WebView2 may block this API — select a cloud or local provider above for reliable transcription.
      </div>
    </div>
  );
};
