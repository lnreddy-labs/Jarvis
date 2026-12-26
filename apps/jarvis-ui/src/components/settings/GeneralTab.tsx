import React, { useEffect, useState } from "react";
import { jarvisClient } from "../../lib/client";
import type { DaemonDisplayEndpoint } from "../../lib/daemonConnection";
import type { ThemePreference } from "../../lib/theme";
import type {
  NewThreadDefaults,
  SettingsResponse,
  SettingsSection,
  ThreadAgentMode,
  ThreadPermissionMode,
  UpdateSettingsRequest,
} from "../../types/jarvis";
import { Switch } from "./SettingsPrimitives";
import type { DesktopStatus } from "./types";

export interface GeneralTabProps {
  connected: boolean;
  loading: boolean;
  settings: SettingsResponse | null;
  preferredName: string | null;
  onSavePreferredName: (name: string) => Promise<void> | void;
  themePreference: ThemePreference;
  onSetTheme: (theme: ThemePreference) => void;
  newThreadDefaults: NewThreadDefaults;
  onUpdateNewThreadDefaults: (next: NewThreadDefaults) => void;
  isRemoteDaemon: boolean;
  displayEndpoint: DaemonDisplayEndpoint;
  compactDaemonHost: string;
  desktopStatus: DesktopStatus | null;
  desktopBusy: boolean;
  onToggleAutostart: (enabled: boolean) => Promise<void>;
  onNavigateSection: (section: SettingsSection) => void;
  onPatchSettings: (patch: UpdateSettingsRequest, savedText?: string) => Promise<void>;
  onFlashSaved: (msg?: string) => void;
  onError: (msg: string | null) => void;
}

export const GeneralTab: React.FC<GeneralTabProps> = ({
  connected,
  loading,
  settings,
  preferredName,
  onSavePreferredName,
  themePreference,
  onSetTheme,
  newThreadDefaults,
  onUpdateNewThreadDefaults,
  isRemoteDaemon,
  displayEndpoint,
  compactDaemonHost,
  desktopStatus,
  desktopBusy,
  onToggleAutostart,
  onNavigateSection,
  onPatchSettings,
  onFlashSaved,
  onError,
}) => {
  const [nameDraft, setNameDraft] = useState(preferredName ?? "");
  const [savingName, setSavingName] = useState(false);
  const [pickingFolder, setPickingFolder] = useState(false);

  useEffect(() => {
    setNameDraft(preferredName ?? "");
  }, [preferredName]);

  const isDesktop = desktopStatus?.is_desktop === true;

  const handleCommitName = async () => {
    const trimmed = nameDraft.trim();
    if (trimmed === (preferredName ?? "").trim()) return;
    setSavingName(true);
    onError(null);
    try {
      await onSavePreferredName(trimmed);
      onFlashSaved("Name updated");
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to update name");
    } finally {
      setSavingName(false);
    }
  };

  const handlePickDefaultFolder = async () => {
    setPickingFolder(true);
    onError(null);
    try {
      const picked = await jarvisClient.pickWorkspaceFolder(
        settings?.default_working_directory,
        "Select Default Working Folder"
      );
      if (!picked.canceled && picked.path) {
        await onPatchSettings({ default_working_directory: picked.path }, "Folder updated");
      }
    } catch (err) {
      onError(err instanceof Error ? err.message : "Could not open folder picker");
    } finally {
      setPickingFolder(false);
    }
  };

  return (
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
                    onFlashSaved("Theme updated");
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
        <div className="settings-group-label">Daemon Connection</div>
        <div className="calm-daemon-summary">
          <div className="calm-daemon-summary-left">
            <span className={`calm-daemon-dot ${connected ? "is-ok" : ""}`} />
            <span className="calm-daemon-summary-text">
              <strong>{isRemoteDaemon ? "Remote Daemon" : "Local Daemon"}</strong>
              <span className="calm-daemon-sep">·</span>
              <span>{connected ? "Connected" : "Offline"}</span>
              <span className="calm-daemon-sep">·</span>
              <code className="calm-daemon-host" title={displayEndpoint.url}>
                {compactDaemonHost}
              </code>
              {displayEndpoint.viaDevProxy && (
                <span
                  className="calm-proxy-tag"
                  title={`Requests proxied through ${displayEndpoint.proxyOrigin}`}
                >
                  local proxy
                </span>
              )}
            </span>
          </div>
          <button
            type="button"
            className="calm-daemon-config-btn"
            onClick={() => onNavigateSection("system")}
          >
            Configure Remote →
          </button>
        </div>
      </div>

      <div className="settings-group">
        <div className="settings-group-label">Desktop &amp; Always-On</div>

        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">Start Jarvis on Windows Login</div>
            <div className="settings-row-desc">
              Launch quietly in the background so automations and hotkeys are ready
            </div>
          </div>
          <div className="settings-row-control">
            {isDesktop ? (
              <Switch
                checked={desktopStatus?.autostart ?? false}
                disabled={desktopBusy}
                label="Start Jarvis on Windows Login"
                onChange={(next) => void onToggleAutostart(next)}
              />
            ) : (
              <>
                <span className="muted" style={{ fontSize: 11.5, marginRight: 8 }}>
                  Desktop app only
                </span>
                <Switch
                  checked={false}
                  disabled
                  label="Start Jarvis on Windows Login"
                  onChange={() => undefined}
                />
              </>
            )}
          </div>
        </div>

        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">Global Quick-Command Hotkey</div>
            <div className="settings-row-desc">
              Summon Jarvis from any app to ask, dictate, or capture a note
            </div>
          </div>
          <div className="settings-row-control">
            <span className="kb-mini-tag mono-id">
              {isDesktop && desktopStatus?.hotkey
                ? desktopStatus.hotkey.replace(/\+/g, " + ")
                : "Alt + Space / Ctrl + Shift + J"}
            </span>
          </div>
        </div>

        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">System Tray Mode</div>
            <div className="settings-row-desc">
              Closing the window minimizes Jarvis to the Windows System Tray so automations
              and hotkeys stay active
            </div>
          </div>
          <div className="settings-row-control">
            <span className="kb-mini-tag">{isDesktop ? "Active" : "Desktop app only"}</span>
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
                    onFlashSaved();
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
                    onFlashSaved();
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
  );
};
