import React, { useEffect, useState } from "react";
import { jarvisClient } from "../../lib/client";
import type { DaemonDisplayEndpoint } from "../../lib/daemonConnection";
import { DaemonConnectionSettings } from "../../surfaces/settings/DaemonConnectionSettings";
import type { SettingsResponse, UpdateSettingsRequest } from "../../types/jarvis";
import { Switch } from "./SettingsPrimitives";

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

export interface SystemRemoteTabProps {
  connected: boolean;
  loading: boolean;
  settings: SettingsResponse | null;
  isRemoteDaemon: boolean;
  displayEndpoint: DaemonDisplayEndpoint;
  connectionRevision: number;
  onDaemonReconnected: (ok: boolean) => void;
  onPatchSettings: (patch: UpdateSettingsRequest, savedText?: string) => Promise<void>;
  onOpenSecretInVault: (secretName?: string) => void;
  onSettingsMutated?: () => void;
  onFlashSaved: (msg?: string) => void;
  onError: (msg: string | null) => void;
}

export const SystemRemoteTab: React.FC<SystemRemoteTabProps> = ({
  connected,
  loading,
  settings,
  isRemoteDaemon,
  displayEndpoint,
  connectionRevision,
  onDaemonReconnected,
  onPatchSettings,
  onOpenSecretInVault,
  onSettingsMutated,
  onFlashSaved,
  onError,
}) => {
  const [rebuildingKb, setRebuildingKb] = useState(false);
  const [cleaningTraces, setCleaningTraces] = useState(false);
  const [maintenanceNote, setMaintenanceNote] = useState<string | null>(null);

  useEffect(() => {
    setMaintenanceNote(null);
  }, [connectionRevision]);

  const handleRebuildKbIndex = async () => {
    setRebuildingKb(true);
    setMaintenanceNote(null);
    onError(null);
    try {
      await jarvisClient.rebuildKbIndex();
      setMaintenanceNote("Knowledge Base index rebuilt.");
      onSettingsMutated?.();
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to rebuild KB index");
    } finally {
      setRebuildingKb(false);
    }
  };

  const handleCleanupTraces = async () => {
    setCleaningTraces(true);
    setMaintenanceNote(null);
    onError(null);
    try {
      const res = await jarvisClient.cleanupOrphanedTraces();
      setMaintenanceNote(
        res.deleted_events > 0
          ? `Removed ${res.deleted_events} orphaned trace event${res.deleted_events === 1 ? "" : "s"}.`
          : "No orphaned trace events found."
      );
      onSettingsMutated?.();
    } catch (err) {
      onError(err instanceof Error ? err.message : "Failed to clean traces");
    } finally {
      setCleaningTraces(false);
    }
  };

  return (
    <>
      <DaemonConnectionSettings
        connected={connected}
        daemonBindAddr={settings?.daemon?.bind_addr}
        onReconnected={onDaemonReconnected}
        onFlashSaved={onFlashSaved}
      />

      <div className="settings-group">
        <div className="settings-group-label">Memory &amp; Recall</div>

        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">Proactive Wiki Recall</div>
            <div className="settings-row-desc">
              Automatically surface relevant Knowledge Base pages &amp; preferences during
              chat turns
            </div>
          </div>
          <div className="settings-row-control">
            <Switch
              checked={settings?.memory?.proactive_wiki_recall ?? true}
              disabled={!connected || loading}
              label="Proactive Wiki Recall"
              onChange={(next) =>
                void onPatchSettings(
                  { memory: { proactive_wiki_recall: next } },
                  "Memory settings saved"
                )
              }
            />
          </div>
        </div>

        <div className="settings-row">
          <div className="settings-row-info">
            <div className="settings-row-title">Automatic Wiki Librarian</div>
            <div className="settings-row-desc">
              Automatically compile uncompiled raw notes into your Wiki in the background
            </div>
          </div>
          <div className="settings-row-control">
            <Switch
              checked={settings?.memory?.auto_librarian_enabled ?? false}
              disabled={!connected || loading}
              label="Automatic Wiki Librarian"
              onChange={(next) =>
                void onPatchSettings(
                  { memory: { auto_librarian_enabled: next } },
                  "Memory settings saved"
                )
              }
            />
          </div>
        </div>
      </div>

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
              void onPatchSettings({ redact_secrets_in_logs })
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
                onOpenSecretInVault(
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
                onOpenSecretInVault(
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
            <span>Endpoint</span>
            <code
              title={
                displayEndpoint.viaDevProxy
                  ? `${displayEndpoint.url} (via dev proxy ${displayEndpoint.proxyOrigin})`
                  : displayEndpoint.url
              }
            >
              {isRemoteDaemon
                ? `Remote (${displayEndpoint.url})`
                : displayEndpoint.viaDevProxy
                  ? `Local (${displayEndpoint.url} · proxy)`
                  : `Local (${displayEndpoint.url})`}
            </code>
          </div>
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
  );
};
