import React, { useCallback, useEffect, useMemo, useState } from "react";
import { jarvisClient } from "../lib/client";
import {
  formatCompactDaemonHost,
  getDaemonDisplayEndpoint,
} from "../lib/daemonConnection";
import { fetchVoiceStatus, type VoiceStatusResponse } from "../lib/voice";
import { connectionActions, useConnectionStore } from "../state/connectionStore";
import type {
  SettingsResponse,
  SettingsSection,
  UpdateSettingsRequest,
} from "../types/jarvis";
import { SecretsSettingsSection } from "./SecretsSettingsSection";
import { GeneralTab } from "./settings/GeneralTab";
import { ModelsTab } from "./settings/ModelsTab";
import { NotificationsTab } from "./settings/NotificationsTab";
import { SettingsNavIcon } from "./settings/SettingsPrimitives";
import { SystemRemoteTab } from "./settings/SystemRemoteTab";
import {
  resolveSettingsGroup,
  type DesktopStatus,
  type SettingsGroupId,
  type SettingsModalProps,
} from "./settings/types";
import { VoiceTab } from "./settings/VoiceTab";
import "../surfaces/settings/CalmSettings.css";

export type { SettingsModalProps };

export const SettingsModal: React.FC<SettingsModalProps> = ({
  open,
  onClose,
  embedded = false,
  activeSection,
  onSectionChange,
  renderCustomSection,
  backLabel,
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
  const [internalSection, setInternalSection] = useState<SettingsSection>(
    activeSection ?? "general"
  );
  const section = activeSection ?? internalSection;
  const setSection = useCallback(
    (next: SettingsSection) => {
      setInternalSection(next);
      onSectionChange?.(next);
    },
    [onSectionChange]
  );

  const { daemonMode, daemonUrl, isRemoteDaemon, connectionRevision } = useConnectionStore();
  const [focusedSecretName, setFocusedSecretName] = useState<string | null>(null);
  const [settings, setSettings] = useState<SettingsResponse | null>(null);
  const [voiceStatus, setVoiceStatus] = useState<VoiceStatusResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [savingHint, setSavingHint] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const displayEndpoint = useMemo(
    () =>
      getDaemonDisplayEndpoint(
        {
          mode: daemonMode,
          remoteUrl: isRemoteDaemon ? daemonUrl : "",
          apiToken: "",
        },
        settings?.daemon?.bind_addr
      ),
    [daemonMode, daemonUrl, isRemoteDaemon, settings?.daemon?.bind_addr]
  );
  const compactDaemonHost = formatCompactDaemonHost(displayEndpoint.url);

  const flashSaved = useCallback((msg = "Saved") => {
    setSavingHint(msg);
    window.setTimeout(() => {
      setSavingHint((prev) => (prev === msg ? null : prev));
    }, 1800);
  }, []);

  // Desktop (Tauri) status — safely probed; browser dev mode stays desktop=false
  const [desktopStatus, setDesktopStatus] = useState<DesktopStatus | null>(null);
  const [desktopBusy, setDesktopBusy] = useState(false);

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    void (async () => {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        const status = await invoke<DesktopStatus>("get_desktop_status");
        if (!cancelled) setDesktopStatus({ ...status, is_desktop: status.is_desktop !== false });
      } catch {
        if (!cancelled) setDesktopStatus(null);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [open]);

  const handleToggleAutostart = useCallback(
    async (enabled: boolean) => {
      setDesktopBusy(true);
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        const applied = await invoke<boolean>("set_autostart", { enabled });
        setDesktopStatus((prev) => (prev ? { ...prev, autostart: applied } : prev));
        flashSaved("Startup preference updated");
      } catch (err) {
        setError(err instanceof Error ? err.message : "Could not update startup preference");
      } finally {
        setDesktopBusy(false);
      }
    },
    [flashSaved]
  );

  const loadSettings = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [data, liveVoice] = await Promise.all([
        jarvisClient.getSettings(),
        fetchVoiceStatus().catch(() => null),
      ]);
      setSettings(data);
      if (liveVoice) {
        setVoiceStatus(liveVoice);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load settings");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!open) {
      setFocusedSecretName(null);
      return;
    }
    setError(null);
    void loadSettings();
  }, [open, loadSettings, connectionRevision]);

  const handleDaemonReconnected = useCallback(
    (ok: boolean) => {
      if (ok) {
        setError(null);
        void loadSettings();
        onSettingsMutated?.();
      }
    },
    [loadSettings, onSettingsMutated]
  );

  const openSecretInVault = useCallback(
    (secretName?: string) => {
      setFocusedSecretName(secretName?.trim() || null);
      setSection("secrets");
    },
    [setSection]
  );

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

  if (!open) return null;

  const activeGroup = resolveSettingsGroup(section);
  const hasCustomSections = Boolean(embedded || renderCustomSection);

  const navItems: Array<{
    id: SettingsGroupId;
    label: string;
    defaultSection: SettingsSection;
  }> = hasCustomSections
    ? [
        { id: "general", label: "General", defaultSection: "general" },
        { id: "models", label: "Models & Voice", defaultSection: "models" },
        { id: "mcp", label: "Integrations & Vault", defaultSection: "mcp" },
        { id: "autonomy", label: "Autonomy & Safety", defaultSection: "autonomy" },
        { id: "system", label: "System & Remote", defaultSection: "system" },
      ]
    : [
        { id: "general", label: "General", defaultSection: "general" },
        { id: "models", label: "Models & Voice", defaultSection: "models" },
        { id: "mcp", label: "Integrations & Vault", defaultSection: "notifications" },
        { id: "system", label: "System & Remote", defaultSection: "system" },
      ];

  const effectiveIntegrationsTab: "mcp" | "notifications" | "secrets" =
    section === "secrets"
      ? "secrets"
      : section === "notifications" || !hasCustomSections
        ? "notifications"
        : "mcp";

  const innerContent = (
    <div className={embedded ? "settings-modal settings-surface-embedded" : "settings-modal"}>
      <aside className="settings-nav" aria-label="Settings sections">
        {embedded && (
          <button
            type="button"
            className="calm-settings-back-btn"
            onClick={onClose}
            title={`Return to ${backLabel || "previous view"} (Esc)`}
          >
            <span className="calm-settings-back-arrow" aria-hidden="true">
              ←
            </span>
            <span>Back{backLabel ? ` · ${backLabel}` : ""}</span>
          </button>
        )}
        <div className="settings-nav-title">Settings</div>
        <div className="settings-nav-list">
          {navItems.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`settings-nav-item ${activeGroup === item.id ? "is-active" : ""}`}
              onClick={() => {
                if (activeGroup !== item.id) {
                  setSection(item.defaultSection);
                }
              }}
            >
              <SettingsNavIcon section={item.id} />
              <span>{item.label}</span>
            </button>
          ))}
        </div>
        <div className="settings-nav-foot" title={displayEndpoint.url}>
          <span className={`settings-conn-dot ${connected ? "is-on" : ""}`} />
          <span>
            {isRemoteDaemon
              ? connected
                ? "Remote · online"
                : "Remote · offline"
              : connected
                ? "jarvisd online"
                : "jarvisd offline"}
          </span>
        </div>
      </aside>

      <div className="settings-content-wrap">
        <header className="settings-head">
          <div className="settings-head-left">
            <h2>{navItems.find((n) => n.id === activeGroup)?.label ?? "Settings"}</h2>
            {savingHint && <span className="settings-saved-pill">{savingHint}</span>}
          </div>
          {!embedded && (
            <button
              type="button"
              className="settings-close-btn"
              onClick={onClose}
              aria-label="Close settings"
              title="Close (Esc)"
            >
              ×
            </button>
          )}
        </header>

        {!connected && (isRemoteDaemon || activeGroup !== "system") && (
          <div className="dcs-offline-banner" role="status">
            <div className="dcs-offline-copy">
              <strong>
                {isRemoteDaemon ? "Disconnected from remote daemon" : "Daemon offline"}
              </strong>
              <span>
                Unable to reach <code>{displayEndpoint.url}</code>. Update your endpoint/token or
                switch back to local mode.
              </span>
            </div>
            <div className="dcs-offline-actions">
              {isRemoteDaemon && (
                <button
                  type="button"
                  className="settings-btn"
                  onClick={() => {
                    void connectionActions.resetToLocalDaemon().then((res) => {
                      handleDaemonReconnected(res.connected);
                      flashSaved("Reset to local daemon");
                    });
                  }}
                >
                  Reset to Local
                </button>
              )}
              {activeGroup !== "system" && (
                <button
                  type="button"
                  className="settings-btn-primary"
                  onClick={() => setSection("system")}
                >
                  System &amp; Remote →
                </button>
              )}
            </div>
          </div>
        )}

        {error && (
          <div className="settings-error-bar" role="alert">
            <span>{error}</span>
            <button type="button" onClick={() => setError(null)} aria-label="Dismiss">
              ×
            </button>
          </div>
        )}

        <div className="settings-body">
          {activeGroup === "models" && (
            <div className="calm-subtabs" role="tablist" aria-label="Models and Voice">
              <button
                type="button"
                role="tab"
                aria-selected={section === "models"}
                className={`calm-subtab-btn ${section === "models" ? "is-active" : ""}`}
                onClick={() => setSection("models")}
              >
                Models
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={section === "voice"}
                className={`calm-subtab-btn ${section === "voice" ? "is-active" : ""}`}
                onClick={() => setSection("voice")}
              >
                Voice
              </button>
            </div>
          )}

          {activeGroup === "mcp" && (
            <div className="calm-subtabs" role="tablist" aria-label="Integrations and Vault">
              {hasCustomSections && (
                <button
                  type="button"
                  role="tab"
                  aria-selected={effectiveIntegrationsTab === "mcp"}
                  className={`calm-subtab-btn ${effectiveIntegrationsTab === "mcp" ? "is-active" : ""}`}
                  onClick={() => setSection("mcp")}
                >
                  MCP Servers
                </button>
              )}
              <button
                type="button"
                role="tab"
                aria-selected={effectiveIntegrationsTab === "notifications"}
                className={`calm-subtab-btn ${effectiveIntegrationsTab === "notifications" ? "is-active" : ""}`}
                onClick={() => setSection("notifications")}
              >
                Notifications &amp; Relay
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={effectiveIntegrationsTab === "secrets"}
                className={`calm-subtab-btn ${effectiveIntegrationsTab === "secrets" ? "is-active" : ""}`}
                onClick={() => setSection("secrets")}
              >
                Secrets Vault
              </button>
            </div>
          )}

          {((activeGroup === "mcp" && effectiveIntegrationsTab === "mcp") ||
            activeGroup === "autonomy") &&
            renderCustomSection?.(section)}

          {section === "general" && (
            <GeneralTab
              connected={connected}
              loading={loading}
              settings={settings}
              preferredName={preferredName}
              onSavePreferredName={onSavePreferredName}
              themePreference={themePreference}
              onSetTheme={onSetTheme}
              newThreadDefaults={newThreadDefaults}
              onUpdateNewThreadDefaults={onUpdateNewThreadDefaults}
              isRemoteDaemon={isRemoteDaemon}
              displayEndpoint={displayEndpoint}
              compactDaemonHost={compactDaemonHost}
              desktopStatus={desktopStatus}
              desktopBusy={desktopBusy}
              onToggleAutostart={handleToggleAutostart}
              onNavigateSection={setSection}
              onPatchSettings={patchSettings}
              onFlashSaved={flashSaved}
              onError={setError}
            />
          )}

          {section === "models" && (
            <ModelsTab
              connected={connected}
              settings={settings}
              providersStatus={providersStatus}
              onSelectProvider={onSelectProvider}
              onRefreshProviders={onRefreshProviders}
              onUpdateSettingsState={setSettings}
              onSettingsMutated={onSettingsMutated}
              onOpenSecretInVault={openSecretInVault}
              onFlashSaved={flashSaved}
              onError={setError}
            />
          )}

          {section === "voice" && (
            <VoiceTab
              connected={connected}
              settings={settings}
              voiceStatus={voiceStatus}
              connectionRevision={connectionRevision}
              onSettingsUpdated={setSettings}
              onVoiceStatusUpdated={setVoiceStatus}
              onSettingsMutated={onSettingsMutated}
              onOpenSecretInVault={openSecretInVault}
              onFlashSaved={flashSaved}
              onError={setError}
            />
          )}

          {activeGroup === "mcp" && effectiveIntegrationsTab === "secrets" && (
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

          {activeGroup === "mcp" && effectiveIntegrationsTab === "notifications" && (
            <NotificationsTab
              settings={settings}
              connected={connected}
              onPatchSettings={patchSettings}
              onOpenSecretInVault={openSecretInVault}
            />
          )}

          {section === "system" && (
            <SystemRemoteTab
              connected={connected}
              loading={loading}
              settings={settings}
              isRemoteDaemon={isRemoteDaemon}
              displayEndpoint={displayEndpoint}
              connectionRevision={connectionRevision}
              onDaemonReconnected={handleDaemonReconnected}
              onPatchSettings={patchSettings}
              onOpenSecretInVault={openSecretInVault}
              onSettingsMutated={onSettingsMutated}
              onFlashSaved={flashSaved}
              onError={setError}
            />
          )}
        </div>
      </div>
    </div>
  );

  if (embedded) {
    return innerContent;
  }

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
      {innerContent}
    </div>
  );
};
