import React, { useCallback, useEffect, useMemo, useState } from "react";
import { jarvisClient } from "../lib/client";
import type { ThemePreference } from "../lib/theme";
import type {
  NewThreadDefaults,
  ProvidersStatusResponse,
  SettingsResponse,
  ThreadAgentMode,
  ThreadPermissionMode,
  UpdateSettingsRequest,
} from "../types/jarvis";

type SettingsSection = "general" | "models" | "notifications" | "system";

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

  // Folder picker state
  const [pickingFolder, setPickingFolder] = useState(false);

  // Maintenance actions state
  const [rebuildingKb, setRebuildingKb] = useState(false);
  const [cleaningTraces, setCleaningTraces] = useState(false);
  const [maintenanceNote, setMaintenanceNote] = useState<string | null>(null);

  const flashSaved = useCallback((msg = "Saved") => {
    setSavingHint(msg);
    window.setTimeout(() => {
      setSavingHint((prev) => (prev === msg ? null : prev));
    }, 1800);
  }, []);

  const loadSettings = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const data = await jarvisClient.getSettings();
      setSettings(data);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load settings");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!open) return;
    setNameDraft(preferredName ?? "");
    setMaintenanceNote(null);
    setError(null);
    void loadSettings();
  }, [open, preferredName, loadSettings]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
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
      flashSaved("Models refreshed");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to refresh models");
    } finally {
      setRefreshingModels(false);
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
    { id: "notifications", label: "Notifications & Schedule" },
    { id: "system", label: "System & Privacy" },
  ];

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
                {item.label}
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
                    <span className="settings-group-label">Default model</span>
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
                      <div className="settings-row-desc">Active provider for Jarvis & agents</div>
                    </div>
                    <div className="settings-row-control">
                      <select
                        className="settings-select"
                        value={providersStatus?.active_provider ?? ""}
                        disabled={switchingModel || !providersStatus}
                        onChange={(e) => void handleChangeProvider(e.target.value)}
                      >
                        {(providersStatus?.providers ?? []).map((p) => (
                          <option key={p.id} value={p.id}>
                            {p.label}
                          </option>
                        ))}
                      </select>
                    </div>
                  </div>

                  <div className="settings-row">
                    <div className="settings-row-info">
                      <div className="settings-row-title">Model</div>
                      <div className="settings-row-desc">
                        Persisted to config as default across restarts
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

                <div className="settings-group">
                  <div className="settings-group-label">Configured providers</div>
                  <div className="settings-list">
                    {(settings?.providers_env_status ?? []).map((env) => {
                      const info = providersStatus?.providers.find((p) => p.id === env.id);
                      const modelCount = info?.available_models.length ?? 0;
                      const isActive = providersStatus?.active_provider === env.id;
                      return (
                        <div key={env.id} className="settings-provider-row">
                          <div className="settings-row-info">
                            <div className="settings-row-title">
                              <span>{env.label}</span>
                              {isActive && <span className="settings-badge-subtle">Active</span>}
                            </div>
                            <div className="settings-row-desc settings-mono-truncate">
                              {env.endpoint
                                ? env.endpoint
                                : `${modelCount} model${modelCount === 1 ? "" : "s"}`}
                              {env.endpoint && modelCount > 0 ? ` · ${modelCount} models` : ""}
                            </div>
                          </div>
                          <div className="settings-env-status">
                            <span
                              className={`settings-status-dot ${env.configured ? "is-ok" : "is-warn"}`}
                            />
                            <span className="settings-env-label">
                              {env.configured
                                ? env.env_var
                                  ? `${env.env_var} set`
                                  : "Ready"
                                : `Missing ${env.env_var}`}
                            </span>
                          </div>
                        </div>
                      );
                    })}
                    {!settings && loading && (
                      <div className="settings-empty">Loading providers…</div>
                    )}
                  </div>
                </div>
              </>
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
