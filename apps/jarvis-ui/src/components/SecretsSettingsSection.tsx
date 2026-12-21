import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { jarvisClient } from "../lib/client";
import type {
  ImportDotenvResponse,
  SecretScope,
  SecretSource,
  SecretsListResponse,
  SecretSummary,
} from "../types/jarvis";

export interface SecretsSettingsSectionProps {
  connected: boolean;
  initialFocusSecret?: string | null;
  onClearInitialFocus?: () => void;
  onRefreshProviders: () => Promise<void>;
  onSettingsMutated?: () => void;
  onFlashSaved: (msg?: string) => void;
  onError: (msg: string | null) => void;
}

type ScopeFilter = "all" | SecretScope;

const SECRET_NAME_PATTERN = /^[A-Za-z0-9_.-]+$/;

const SCOPE_OPTIONS: Array<{ id: ScopeFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "provider", label: "Providers" },
  { id: "voice", label: "Voice" },
  { id: "mcp", label: "MCP" },
  { id: "notification", label: "Notifications" },
  { id: "security", label: "Security" },
  { id: "custom", label: "Custom" },
];

const SCOPE_LABELS: Record<SecretScope, string> = {
  provider: "Provider",
  voice: "Voice",
  mcp: "MCP",
  notification: "Notification",
  security: "Security",
  custom: "Custom",
};

interface SecretPreset {
  name: string;
  label: string;
  scope: SecretScope;
  description: string;
}

const VOICE_KEY_PRESETS: SecretPreset[] = [
  {
    name: "VOICE_AZURE_OPENAI_API_KEY",
    label: "Azure OpenAI Voice",
    scope: "voice",
    description: "Azure OpenAI Voice STT key (dedicated to Voice, separate from Chat LLM)",
  },
  {
    name: "VOICE_GEMINI_API_KEY",
    label: "Gemini Voice",
    scope: "voice",
    description: "Gemini Voice STT key (dedicated to Voice, separate from Chat LLM)",
  },
  {
    name: "VOICE_OPENAI_API_KEY",
    label: "OpenAI Voice",
    scope: "voice",
    description: "OpenAI Voice STT key (dedicated to Voice, separate from Chat LLM)",
  },
  {
    name: "VOICE_CUSTOM_API_KEY",
    label: "Custom Voice API",
    scope: "voice",
    description: "Custom OpenAI-compatible Voice API key (e.g. Groq / Speaches)",
  },
];

const COMMON_KEY_PRESETS: SecretPreset[] = [
  {
    name: "GEMINI_API_KEY",
    label: "Gemini Chat",
    scope: "provider",
    description: "Google Gemini Chat LLM API key",
  },
  {
    name: "OPENAI_API_KEY",
    label: "OpenAI Chat",
    scope: "provider",
    description: "OpenAI Chat LLM API key",
  },
  {
    name: "AZURE_OPENAI_API_KEY",
    label: "Azure OpenAI Chat",
    scope: "provider",
    description: "Azure OpenAI Chat LLM API key",
  },
  {
    name: "TEAMS_WEBHOOK_URL",
    label: "Teams Webhook",
    scope: "notification",
    description: "Microsoft Teams incoming webhook URL for notifications",
  },
];

const ALL_SECRET_PRESETS: SecretPreset[] = [...VOICE_KEY_PRESETS, ...COMMON_KEY_PRESETS];

const SOURCE_META: Record<SecretSource, { label: string; className: string }> = {
  vault: { label: "Vault", className: "secrets-source-vault" },
  env: { label: "Env Override", className: "secrets-source-env" },
  dotenv: { label: ".env Legacy", className: "secrets-source-dotenv" },
  missing: { label: "Not Configured", className: "secrets-source-missing" },
};

async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // fall back below
  }
  try {
    const el = document.createElement("textarea");
    el.value = text;
    el.setAttribute("readonly", "");
    el.style.position = "fixed";
    el.style.opacity = "0";
    document.body.appendChild(el);
    el.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(el);
    return ok;
  } catch {
    return false;
  }
}

function formatUpdatedAt(iso: string | null): string | null {
  if (!iso) return null;
  const parsed = new Date(iso);
  if (Number.isNaN(parsed.getTime())) return null;
  return parsed.toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
    year: "numeric",
  });
}

const ShieldIcon: React.FC<{ size?: number }> = ({ size = 15 }) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.8"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
    <path d="M9 12l2 2 4-4" />
  </svg>
);

const EyeIcon: React.FC<{ open: boolean }> = ({ open }) =>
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

const CopyIcon: React.FC = () => (
  <svg
    width="12"
    height="12"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.8"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <rect x="9" y="9" width="13" height="13" rx="2" ry="2" />
    <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
  </svg>
);

const SearchIcon: React.FC = () => (
  <svg
    width="13"
    height="13"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.8"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <circle cx="11" cy="11" r="8" />
    <line x1="21" y1="21" x2="16.65" y2="16.65" />
  </svg>
);

export const SecretsSettingsSection: React.FC<SecretsSettingsSectionProps> = ({
  connected,
  initialFocusSecret,
  onClearInitialFocus,
  onRefreshProviders,
  onSettingsMutated,
  onFlashSaved,
  onError,
}) => {
  const [data, setData] = useState<SecretsListResponse | null>(null);
  const [loading, setLoading] = useState(false);

  // Filters
  const [scopeFilter, setScopeFilter] = useState<ScopeFilter>("all");
  const [searchQuery, setSearchQuery] = useState("");

  // .env migration state
  const [scrubDotenv, setScrubDotenv] = useState(true);
  const [migrating, setMigrating] = useState(false);
  const [migrationBanner, setMigrationBanner] = useState<{
    kind: "ok" | "warn";
    text: string;
  } | null>(null);

  // Add secret form state
  const [addOpen, setAddOpen] = useState(false);
  const [addName, setAddName] = useState("");
  const [addValue, setAddValue] = useState("");
  const [addShowValue, setAddShowValue] = useState(false);
  const [addScope, setAddScope] = useState<SecretScope>("custom");
  const [addDescription, setAddDescription] = useState("");
  const [savingAdd, setSavingAdd] = useState(false);

  // Inline edit state (write-only)
  const [editingName, setEditingName] = useState<string | null>(null);
  const [editValue, setEditValue] = useState("");
  const [editShowValue, setEditShowValue] = useState(false);
  const [savingEdit, setSavingEdit] = useState(false);

  // 2-step remove confirmation
  const [confirmRemoveName, setConfirmRemoveName] = useState<string | null>(null);
  const [removingName, setRemovingName] = useState<string | null>(null);

  // Copy placeholder feedback
  const [copiedName, setCopiedName] = useState<string | null>(null);

  // Highlighted row (when jumped from Models tab)
  const [highlightedName, setHighlightedName] = useState<string | null>(null);
  const rowRefs = useRef<Record<string, HTMLDivElement | null>>({});
  const addValueInputRef = useRef<HTMLInputElement | null>(null);

  const loadSecrets = useCallback(async () => {
    setLoading(true);
    onError(null);
    try {
      const res = await jarvisClient.listSecrets();
      setData(res);
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to load secrets vault");
    } finally {
      setLoading(false);
    }
  }, [onError]);

  useEffect(() => {
    void loadSecrets();
  }, [loadSecrets]);

  // Handle cross-link focus from Models / other tabs once secrets are loaded
  useEffect(() => {
    if (!initialFocusSecret || !data) return;
    const target = initialFocusSecret.trim();
    if (!target) {
      onClearInitialFocus?.();
      return;
    }

    const match = data.secrets.find(
      (s) => s.name === target || s.name.toUpperCase() === target.toUpperCase()
    );

    if (match) {
      setScopeFilter("all");
      setSearchQuery("");
      setAddOpen(false);
      setConfirmRemoveName(null);
      setEditingName(match.name);
      setEditValue("");
      setEditShowValue(false);
      setHighlightedName(match.name);

      window.setTimeout(() => {
        rowRefs.current[match.name]?.scrollIntoView({
          behavior: "smooth",
          block: "nearest",
        });
      }, 60);

      window.setTimeout(() => {
        setHighlightedName((prev) => (prev === match.name ? null : prev));
      }, 2800);
    } else {
      // Pre-open Add Secret form for a custom key not yet in catalog
      const upperTarget = target.toUpperCase();
      const preset = ALL_SECRET_PRESETS.find((p) => p.name === upperTarget);
      setEditingName(null);
      setAddName(upperTarget);
      setAddValue("");
      setAddShowValue(false);
      setAddScope(preset?.scope ?? (upperTarget.startsWith("VOICE_") ? "voice" : "provider"));
      setAddDescription(preset?.description ?? "");
      setAddOpen(true);
      window.setTimeout(() => {
        addValueInputRef.current?.focus();
      }, 60);
    }

    onClearInitialFocus?.();
  }, [initialFocusSecret, data, onClearInitialFocus]);

  const scopeCounts = useMemo(() => {
    const counts: Record<ScopeFilter, number> = {
      all: 0,
      provider: 0,
      voice: 0,
      mcp: 0,
      notification: 0,
      security: 0,
      custom: 0,
    };
    if (!data) return counts;
    counts.all = data.secrets.length;
    for (const s of data.secrets) {
      if (s.scope in counts) {
        counts[s.scope] += 1;
      }
    }
    return counts;
  }, [data]);

  const filteredSecrets = useMemo(() => {
    if (!data) return [];
    const q = searchQuery.trim().toLowerCase();
    return data.secrets.filter((item) => {
      if (scopeFilter !== "all" && item.scope !== scopeFilter) return false;
      if (!q) return true;
      if (item.name.toLowerCase().includes(q)) return true;
      if (item.description.toLowerCase().includes(q)) return true;
      if (item.scope.toLowerCase().includes(q)) return true;
      if (item.referenced_by.some((ref) => ref.toLowerCase().includes(q))) return true;
      return false;
    });
  }, [data, scopeFilter, searchQuery]);

  const trimmedAddName = addName.trim();
  const addNameInvalid =
    trimmedAddName.length > 0 && !SECRET_NAME_PATTERN.test(trimmedAddName);

  const resetAddForm = () => {
    setAddOpen(false);
    setAddName("");
    setAddValue("");
    setAddShowValue(false);
    setAddScope("custom");
    setAddDescription("");
  };

  const openAddForm = () => {
    setEditingName(null);
    setEditValue("");
    setEditShowValue(false);
    setConfirmRemoveName(null);
    setAddOpen((prev) => !prev);
  };

  const handleSelectPreset = (preset: SecretPreset) => {
    const existing = data?.secrets.find(
      (s) => s.name.toUpperCase() === preset.name.toUpperCase()
    );
    if (existing && !addOpen) {
      setScopeFilter("all");
      setSearchQuery("");
      setConfirmRemoveName(null);
      setEditingName(existing.name);
      setEditValue("");
      setEditShowValue(false);
      setHighlightedName(existing.name);
      window.setTimeout(() => {
        rowRefs.current[existing.name]?.scrollIntoView({
          behavior: "smooth",
          block: "nearest",
        });
      }, 60);
      window.setTimeout(() => {
        setHighlightedName((prev) => (prev === existing.name ? null : prev));
      }, 2400);
      return;
    }

    setEditingName(null);
    setConfirmRemoveName(null);
    setAddName(preset.name);
    setAddScope(preset.scope);
    setAddDescription(preset.description);
    setAddOpen(true);
    window.setTimeout(() => {
      addValueInputRef.current?.focus();
    }, 50);
  };

  const handleSaveAdd = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!trimmedAddName || addNameInvalid || !addValue.trim() || savingAdd) return;
    setSavingAdd(true);
    onError(null);
    try {
      await jarvisClient.upsertSecret(trimmedAddName, {
        value: addValue.trim(),
        scope: addScope,
        description: addDescription.trim() || undefined,
      });
      const savedName = trimmedAddName;
      resetAddForm();
      await loadSecrets();
      await onRefreshProviders();
      onSettingsMutated?.();
      onFlashSaved(`Saved ${savedName}`);
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to save secret");
    } finally {
      setSavingAdd(false);
    }
  };

  const openInlineEditor = (secret: SecretSummary) => {
    if (editingName === secret.name) {
      setEditingName(null);
      setEditValue("");
      setEditShowValue(false);
      return;
    }
    setAddOpen(false);
    setConfirmRemoveName(null);
    setEditingName(secret.name);
    setEditValue("");
    setEditShowValue(false);
  };

  const cancelInlineEditor = () => {
    setEditingName(null);
    setEditValue("");
    setEditShowValue(false);
  };

  const handleSaveInlineEdit = async (secret: SecretSummary) => {
    const val = editValue.trim();
    if (!val || savingEdit) return;
    setSavingEdit(true);
    onError(null);
    try {
      await jarvisClient.upsertSecret(secret.name, {
        value: val,
        scope: secret.scope,
        description: secret.description || undefined,
      });
      cancelInlineEditor();
      await loadSecrets();
      await onRefreshProviders();
      onSettingsMutated?.();
      onFlashSaved(secret.stored_in_vault ? `Rotated ${secret.name}` : `Saved ${secret.name}`);
    } catch (err) {
      onError(err instanceof Error ? err.message : `Failed to save ${secret.name}`);
    } finally {
      setSavingEdit(false);
    }
  };

  const handleDeleteSecret = async (name: string) => {
    if (removingName) return;
    setRemovingName(name);
    onError(null);
    try {
      await jarvisClient.deleteSecret(name);
      setConfirmRemoveName(null);
      if (editingName === name) {
        cancelInlineEditor();
      }
      await loadSecrets();
      await onRefreshProviders();
      onSettingsMutated?.();
      onFlashSaved(`Removed ${name}`);
    } catch (err) {
      onError(err instanceof Error ? err.message : `Failed to remove ${name}`);
    } finally {
      setRemovingName(null);
    }
  };

  const handleMigrateDotenv = async () => {
    if (migrating) return;
    setMigrating(true);
    onError(null);
    setMigrationBanner(null);
    try {
      const res: ImportDotenvResponse = await jarvisClient.importDotenvSecrets(scrubDotenv);
      const importedCount = res.imported.length;
      const skippedCount = res.skipped.length;
      const parts: string[] = [];
      if (importedCount > 0) {
        parts.push(
          `Migrated ${importedCount} secret${importedCount === 1 ? "" : "s"} to encrypted vault`
        );
      } else {
        parts.push("No new secrets imported");
      }
      if (skippedCount > 0) {
        parts.push(`${skippedCount} skipped`);
      }
      if (res.scrubbed_dotenv) {
        parts.push("plaintext values scrubbed from .env");
      }
      setMigrationBanner({
        kind: importedCount > 0 ? "ok" : "warn",
        text: `${parts.join(" · ")}.`,
      });
      await loadSecrets();
      await onRefreshProviders();
      onSettingsMutated?.();
      if (importedCount > 0) {
        onFlashSaved(`Migrated ${importedCount} secret${importedCount === 1 ? "" : "s"}`);
      }
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to migrate .env secrets");
    } finally {
      setMigrating(false);
    }
  };

  const handleCopyPlaceholder = async (name: string) => {
    const ok = await copyText(`\${secret:${name}}`);
    if (ok) {
      setCopiedName(name);
      window.setTimeout(() => {
        setCopiedName((prev) => (prev === name ? null : prev));
      }, 1500);
    }
  };

  const handleEditorEscape = (e: React.KeyboardEvent, onCancel: () => void) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      onCancel();
    }
  };

  return (
    <div className="secrets-section">
      {/* Vault Status Header Card */}
      <div className="secrets-status-card">
        <div className="secrets-status-top">
          <div className="secrets-status-main">
            <div className="secrets-status-title-row">
              <span
                className={`secrets-shield-badge ${
                  data?.backend_healthy === false ? "is-warn" : "is-ok"
                }`}
              >
                <ShieldIcon size={14} />
              </span>
              <span className="secrets-backend-label">
                {data?.backend_label || (loading ? "Loading vault…" : "Encrypted Secrets Vault")}
              </span>
              {data && (
                <span
                  className={`secrets-health-pill ${
                    data.backend_healthy ? "is-ok" : "is-warn"
                  }`}
                >
                  <span
                    className={`settings-status-dot ${
                      data.backend_healthy ? "is-ok" : "is-warn"
                    }`}
                  />
                  {data.backend_healthy ? "Protected" : "Check Backend"}
                </span>
              )}
            </div>
            {data?.backend_detail && (
              <div className="secrets-backend-detail">{data.backend_detail}</div>
            )}
          </div>

          <div className="secrets-status-actions">
            <button
              type="button"
              className="settings-btn"
              disabled={loading || !connected}
              onClick={() => void loadSecrets()}
            >
              {loading ? "Refreshing…" : "Refresh"}
            </button>
            <button
              type="button"
              className="settings-btn-primary"
              disabled={!connected}
              onClick={openAddForm}
            >
              {addOpen ? "Close" : "+ Add Secret"}
            </button>
          </div>
        </div>

        {data && (
          <div className="secrets-status-pills">
            <span
              className={`secrets-meta-pill ${
                data.scrub_subprocess_env ? "is-ok" : "is-muted"
              }`}
            >
              Subprocess Env Scrubbing: {data.scrub_subprocess_env ? "Active" : "Inactive"}
            </span>
            <span className="secrets-meta-pill is-muted">
              {data.secrets.filter((s) => s.stored_in_vault).length} in vault ·{" "}
              {data.secrets.filter((s) => s.configured).length}/{data.secrets.length} configured
            </span>
          </div>
        )}
      </div>

      {/* Inline Migration Feedback Toast */}
      {migrationBanner && (
        <div
          className={`secrets-feedback-banner ${
            migrationBanner.kind === "ok" ? "is-ok" : "is-warn"
          }`}
          role="status"
        >
          <span>{migrationBanner.text}</span>
          <button
            type="button"
            className="secrets-banner-close"
            aria-label="Dismiss"
            onClick={() => setMigrationBanner(null)}
          >
            ×
          </button>
        </div>
      )}

      {/* One-Click .env Migration Banner */}
      {data && data.dotenv_migratable_count > 0 && (
        <div className="secrets-migration-banner">
          <div className="secrets-migration-head">
            <div className="secrets-migration-title">
              {data.dotenv_migratable_count} plaintext secret
              {data.dotenv_migratable_count === 1 ? "" : "s"} found in <code>.env</code>
            </div>
            <div className="secrets-migration-desc">
              Move these keys into the encrypted vault so they are protected by your OS keychain.
            </div>
          </div>

          {data.dotenv_migratable_keys.length > 0 && (
            <div className="secrets-migration-keys">
              {data.dotenv_migratable_keys.map((key) => (
                <code key={key} className="secrets-migration-key-chip">
                  {key}
                </code>
              ))}
            </div>
          )}

          <div className="secrets-migration-foot">
            <label className="secrets-checkbox-label">
              <input
                type="checkbox"
                checked={scrubDotenv}
                disabled={migrating}
                onChange={(e) => setScrubDotenv(e.target.checked)}
              />
              <span>Scrub plaintext values from .env after importing</span>
            </label>
            <button
              type="button"
              className="settings-btn-primary"
              disabled={migrating || !connected}
              onClick={() => void handleMigrateDotenv()}
            >
              {migrating ? "Migrating…" : "Migrate to Encrypted Vault"}
            </button>
          </div>
        </div>
      )}

      {/* + Add Secret Form */}
      {addOpen && (
        <form
          className="secrets-add-card"
          onSubmit={(e) => void handleSaveAdd(e)}
          onKeyDown={(e) => handleEditorEscape(e, resetAddForm)}
        >
          <div className="secrets-add-head">
            <span className="secrets-add-title">Add Secret to Vault</span>
            <button
              type="button"
              className="settings-text-btn"
              onClick={resetAddForm}
            >
              Cancel
            </button>
          </div>

          <div className="settings-preset-row">
            <span className="settings-preset-label">Voice STT keys:</span>
            {VOICE_KEY_PRESETS.map((preset) => (
              <button
                key={preset.name}
                type="button"
                className={`settings-preset-chip ${
                  trimmedAddName === preset.name ? "is-active" : ""
                }`}
                title={`${preset.name} — ${preset.description}`}
                onClick={() => handleSelectPreset(preset)}
              >
                {preset.label}
              </button>
            ))}
          </div>

          <div className="settings-preset-row">
            <span className="settings-preset-label">Chat &amp; alerts:</span>
            {COMMON_KEY_PRESETS.map((preset) => (
              <button
                key={preset.name}
                type="button"
                className={`settings-preset-chip ${
                  trimmedAddName === preset.name ? "is-active" : ""
                }`}
                title={`${preset.name} — ${preset.description}`}
                onClick={() => handleSelectPreset(preset)}
              >
                {preset.label}
              </button>
            ))}
          </div>

          <div className="secrets-add-grid">
            <label className="settings-byok-field">
              <span>Secret Name</span>
              <input
                type="text"
                className={`settings-input secrets-mono-input ${
                  addNameInvalid ? "is-invalid" : ""
                }`}
                value={addName}
                placeholder="e.g. VOICE_AZURE_OPENAI_API_KEY or OPENAI_API_KEY"
                spellCheck={false}
                autoComplete="off"
                autoFocus
                onChange={(e) => setAddName(e.target.value.toUpperCase())}
              />
              {addNameInvalid && (
                <span className="secrets-field-error">
                  Use only letters, numbers, underscores, dots, or hyphens.
                </span>
              )}
            </label>

            <label className="settings-byok-field">
              <span>Scope</span>
              <select
                className="settings-select"
                value={addScope}
                onChange={(e) => setAddScope(e.target.value as SecretScope)}
              >
                <option value="provider">Providers</option>
                <option value="voice">Voice</option>
                <option value="mcp">MCP</option>
                <option value="notification">Notifications</option>
                <option value="security">Security</option>
                <option value="custom">Custom</option>
              </select>
            </label>

            <label className="settings-byok-field settings-byok-field-full">
              <span>Value (write-only)</span>
              <div className="secrets-password-wrap">
                <input
                  ref={addValueInputRef}
                  type={addShowValue ? "text" : "password"}
                  className="settings-input secrets-mono-input"
                  value={addValue}
                  placeholder="Paste API key or token…"
                  spellCheck={false}
                  autoComplete="new-password"
                  onChange={(e) => setAddValue(e.target.value)}
                />
                <button
                  type="button"
                  className="secrets-eye-btn"
                  aria-label={addShowValue ? "Hide value" : "Show value"}
                  title={addShowValue ? "Hide value" : "Show value while typing"}
                  onClick={() => setAddShowValue((v) => !v)}
                >
                  <EyeIcon open={addShowValue} />
                </button>
              </div>
            </label>

            <label className="settings-byok-field settings-byok-field-full">
              <span>Description (optional)</span>
              <input
                type="text"
                className="settings-input"
                value={addDescription}
                placeholder="What service or integration uses this secret?"
                onChange={(e) => setAddDescription(e.target.value)}
              />
            </label>
          </div>

          <div className="secrets-security-note">
            Secrets are encrypted at rest with AES-256-GCM using your OS Credential Manager
            master key and are never exposed to agent shells or returned by the API.
          </div>

          <div className="secrets-add-actions">
            <button
              type="button"
              className="settings-btn"
              onClick={resetAddForm}
            >
              Cancel
            </button>
            <button
              type="submit"
              className="settings-btn-primary"
              disabled={
                savingAdd ||
                !connected ||
                !trimmedAddName ||
                addNameInvalid ||
                !addValue.trim()
              }
            >
              {savingAdd ? "Encrypting…" : "Save Secret"}
            </button>
          </div>
        </form>
      )}

      {/* Purpose-Named Voice API Keys Quick Hint */}
      {data && (scopeFilter === "voice" || (scopeFilter === "all" && !searchQuery.trim())) && (
        <div className="settings-copilot-card" style={{ marginTop: 0 }}>
          <div className="settings-byok-label-row">
            <span className="settings-row-title" style={{ fontSize: "12px" }}>
              Dedicated Voice STT keys
            </span>
            <span className="settings-copilot-footnote">
              Kept separate from Chat LLM keys (<code>OPENAI_API_KEY</code>,{" "}
              <code>GEMINI_API_KEY</code>, <code>AZURE_OPENAI_API_KEY</code>)
            </span>
          </div>
          <div className="settings-preset-row">
            {VOICE_KEY_PRESETS.map((preset) => {
              const match = data.secrets.find(
                (s) => s.name.toUpperCase() === preset.name.toUpperCase()
              );
              const configured = Boolean(match?.configured);
              return (
                <button
                  key={preset.name}
                  type="button"
                  className={`settings-preset-chip ${configured ? "is-active" : ""}`}
                  title={`${preset.name}: ${preset.description}`}
                  disabled={!connected}
                  onClick={() => handleSelectPreset(preset)}
                  style={{ display: "inline-flex", alignItems: "center", gap: "6px" }}
                >
                  <span
                    className={`settings-status-dot ${configured ? "is-ok" : "is-muted"}`}
                    aria-hidden="true"
                  />
                  <code>{preset.name}</code>
                </button>
              );
            })}
          </div>
        </div>
      )}

      {/* Filter Bar: Scope Chips + Search Input */}
      <div className="secrets-toolbar">
        <div className="secrets-scope-chips" role="tablist" aria-label="Filter secrets by scope">
          {SCOPE_OPTIONS.map((opt) => (
            <button
              key={opt.id}
              type="button"
              role="tab"
              aria-selected={scopeFilter === opt.id}
              className={`settings-preset-chip secrets-scope-chip ${
                scopeFilter === opt.id ? "is-active" : ""
              }`}
              onClick={() => setScopeFilter(opt.id)}
            >
              <span>{opt.label}</span>
              {data && <span className="secrets-chip-count">{scopeCounts[opt.id]}</span>}
            </button>
          ))}
        </div>

        <div className="secrets-search-wrap">
          <span className="secrets-search-icon">
            <SearchIcon />
          </span>
          <input
            type="text"
            className="settings-input secrets-search-input"
            placeholder="Filter by name, description, or reference…"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
          />
          {searchQuery && (
            <button
              type="button"
              className="secrets-search-clear"
              aria-label="Clear search"
              onClick={() => setSearchQuery("")}
            >
              ×
            </button>
          )}
        </div>
      </div>

      {/* Secrets List */}
      {loading && !data ? (
        <div className="settings-empty">Loading encrypted vault…</div>
      ) : !data ? (
        <div className="settings-empty">
          Could not connect to the secrets vault. Ensure <code>jarvisd</code> is running and click
          Refresh.
        </div>
      ) : filteredSecrets.length === 0 ? (
        <div className="settings-empty">
          {searchQuery.trim() || scopeFilter !== "all"
            ? "No secrets match your current filter."
            : "No secrets configured yet. Click + Add Secret to store your first key."}
        </div>
      ) : (
        <div className="secrets-list" role="list">
          {filteredSecrets.map((secret) => {
            const sourceInfo = SOURCE_META[secret.source] ?? SOURCE_META.missing;
            const isEditing = editingName === secret.name;
            const isConfirmingRemove = confirmRemoveName === secret.name;
            const isRemoving = removingName === secret.name;
            const isCopied = copiedName === secret.name;
            const isHighlighted = highlightedName === secret.name;
            const updatedLabel = formatUpdatedAt(secret.updated_at);

            return (
              <div
                key={secret.name}
                ref={(el) => {
                  rowRefs.current[secret.name] = el;
                }}
                role="listitem"
                className={`secrets-card ${isHighlighted ? "is-highlighted" : ""} ${
                  isEditing ? "is-editing" : ""
                }`}
              >
                <div className="secrets-card-top">
                  <div className="secrets-card-ident">
                    <div className="secrets-name-row">
                      <code className="secrets-name" title={secret.name}>
                        {secret.name}
                      </code>
                      <button
                        type="button"
                        className={`secrets-copy-btn ${isCopied ? "is-copied" : ""}`}
                        title={`Copy \${secret:${secret.name}}`}
                        onClick={() => void handleCopyPlaceholder(secret.name)}
                      >
                        <CopyIcon />
                        <span>{isCopied ? "Copied!" : "${secret:…}"}</span>
                      </button>
                    </div>

                    <div className="secrets-badges-row">
                      <span className="settings-badge-subtle secrets-scope-pill">
                        {SCOPE_LABELS[secret.scope] ?? secret.scope}
                      </span>
                      <span className={`secrets-source-badge ${sourceInfo.className}`}>
                        {sourceInfo.label}
                      </span>
                      {secret.configured && secret.masked_hint && (
                        <code className="secrets-masked-hint" title="Masked fingerprint">
                          {secret.masked_hint}
                        </code>
                      )}
                      {updatedLabel && (
                        <span className="secrets-updated-at" title={secret.updated_at ?? ""}>
                          Updated {updatedLabel}
                        </span>
                      )}
                    </div>
                  </div>

                  <div className="secrets-card-actions">
                    <button
                      type="button"
                      className="settings-btn secrets-btn-sm"
                      disabled={!connected || isRemoving}
                      onClick={() => openInlineEditor(secret)}
                    >
                      {isEditing ? "Close" : secret.stored_in_vault ? "Rotate" : "Set Key"}
                    </button>

                    {secret.stored_in_vault &&
                      (isConfirmingRemove ? (
                        <div className="secrets-confirm-group">
                          <button
                            type="button"
                            className="settings-btn secrets-btn-sm secrets-btn-danger"
                            disabled={!connected || isRemoving}
                            onClick={() => void handleDeleteSecret(secret.name)}
                          >
                            {isRemoving ? "Removing…" : "Confirm Remove"}
                          </button>
                          <button
                            type="button"
                            className="settings-btn secrets-btn-sm"
                            disabled={isRemoving}
                            onClick={() => setConfirmRemoveName(null)}
                          >
                            Cancel
                          </button>
                        </div>
                      ) : (
                        <button
                          type="button"
                          className="settings-btn secrets-btn-sm secrets-btn-danger-hover"
                          disabled={!connected || isRemoving}
                          onClick={() => {
                            setEditingName(null);
                            setConfirmRemoveName(secret.name);
                          }}
                        >
                          Remove
                        </button>
                      ))}
                  </div>
                </div>

                {(secret.description || secret.referenced_by.length > 0) && (
                  <div className="secrets-card-meta">
                    {secret.description && (
                      <div className="secrets-card-desc">{secret.description}</div>
                    )}
                    {secret.referenced_by.length > 0 && (
                      <div className="secrets-refs-row">
                        <span className="secrets-refs-label">Used by:</span>
                        {secret.referenced_by.map((ref) => (
                          <code key={ref} className="secrets-ref-tag">
                            {ref}
                          </code>
                        ))}
                      </div>
                    )}
                  </div>
                )}

                {isEditing && (
                  <div
                    className="secrets-inline-editor"
                    onKeyDown={(e) => handleEditorEscape(e, cancelInlineEditor)}
                  >
                    <div className="secrets-password-wrap">
                      <input
                        type={editShowValue ? "text" : "password"}
                        className="settings-input secrets-mono-input"
                        value={editValue}
                        placeholder={
                          secret.stored_in_vault
                            ? "Enter new secret value to rotate…"
                            : `Enter value for ${secret.name}…`
                        }
                        spellCheck={false}
                        autoComplete="new-password"
                        autoFocus
                        onChange={(e) => setEditValue(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" && editValue.trim()) {
                            e.preventDefault();
                            void handleSaveInlineEdit(secret);
                          }
                        }}
                      />
                      <button
                        type="button"
                        className="secrets-eye-btn"
                        aria-label={editShowValue ? "Hide value" : "Show value"}
                        title={editShowValue ? "Hide value" : "Show value while typing"}
                        onClick={() => setEditShowValue((v) => !v)}
                      >
                        <EyeIcon open={editShowValue} />
                      </button>
                    </div>
                    <div className="secrets-inline-editor-actions">
                      <span className="secrets-writeonly-hint">
                        Write-only · stored encrypted in vault
                      </span>
                      <div className="secrets-inline-editor-btns">
                        <button
                          type="button"
                          className="settings-btn secrets-btn-sm"
                          disabled={savingEdit}
                          onClick={cancelInlineEditor}
                        >
                          Cancel
                        </button>
                        <button
                          type="button"
                          className="settings-btn-primary secrets-btn-sm"
                          disabled={savingEdit || !connected || !editValue.trim()}
                          onClick={() => void handleSaveInlineEdit(secret)}
                        >
                          {savingEdit ? "Saving…" : "Save"}
                        </button>
                      </div>
                    </div>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
};
