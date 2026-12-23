import React, { useEffect, useState } from "react";
import { getLocalApiToken, resolveDefaultBase } from "../../lib/client";
import type {
  RelayTestResponse,
  SettingsResponse,
  UpdateSettingsRequest,
} from "../../types/settings";

export interface RemoteRelaySettingsProps {
  settings: SettingsResponse | null;
  connected: boolean;
  onPatchSettings: (patch: UpdateSettingsRequest, savedText?: string) => Promise<void>;
  onOpenSecretInVault: (secretName?: string) => void;
}

const RelaySwitch: React.FC<{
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

function formatTtlHint(secs: number): string {
  if (!Number.isFinite(secs) || secs <= 0) return "60 min";
  if (secs < 120) return `${secs}s`;
  if (secs < 7200) return `${Math.round(secs / 60)} min`;
  return `${(secs / 3600).toFixed(1)} hrs`;
}

export const RemoteRelaySettings: React.FC<RemoteRelaySettingsProps> = ({
  settings,
  connected,
  onPatchSettings,
  onOpenSecretInVault,
}) => {
  const notif = settings?.notifications;
  const sec = settings?.security;

  const [callbackBaseUrl, setCallbackBaseUrl] = useState("");
  const [tokenTtlSecs, setTokenTtlSecs] = useState(3600);
  const [telegramChatId, setTelegramChatId] = useState("");
  const [savingRelay, setSavingRelay] = useState(false);
  const [testingRelay, setTestingRelay] = useState(false);
  const [testResult, setTestResult] = useState<RelayTestResponse | null>(null);
  const [testError, setTestError] = useState<string | null>(null);

  useEffect(() => {
    if (!notif) return;
    setCallbackBaseUrl(notif.public_callback_base_url ?? "");
    setTokenTtlSecs(
      typeof notif.relay_token_ttl_secs === "number" && notif.relay_token_ttl_secs >= 60
        ? notif.relay_token_ttl_secs
        : 3600
    );
    setTelegramChatId(notif.telegram_chat_id ?? "");
  }, [
    notif?.public_callback_base_url,
    notif?.relay_token_ttl_secs,
    notif?.telegram_chat_id,
    notif,
  ]);

  const handleSaveRelayFields = async () => {
    setSavingRelay(true);
    setTestError(null);
    try {
      const clampedTtl = Math.max(60, Math.min(86400, Math.round(tokenTtlSecs || 3600)));
      await onPatchSettings(
        {
          notifications: {
            public_callback_base_url: callbackBaseUrl.trim(),
            relay_token_ttl_secs: clampedTtl,
            telegram_chat_id: telegramChatId.trim(),
          },
        },
        "Remote relay saved"
      );
    } finally {
      setSavingRelay(false);
    }
  };

  const handleTestRelay = async () => {
    setTestingRelay(true);
    setTestError(null);
    setTestResult(null);
    try {
      const clampedTtl = Math.max(60, Math.min(86400, Math.round(tokenTtlSecs || 3600)));
      const hasUnsavedChanges =
        callbackBaseUrl.trim() !== (notif?.public_callback_base_url ?? "").trim() ||
        telegramChatId.trim() !== (notif?.telegram_chat_id ?? "").trim() ||
        clampedTtl !== (notif?.relay_token_ttl_secs ?? 3600);
      if (hasUnsavedChanges) {
        await onPatchSettings(
          {
            notifications: {
              public_callback_base_url: callbackBaseUrl.trim(),
              relay_token_ttl_secs: clampedTtl,
              telegram_chat_id: telegramChatId.trim(),
            },
          },
          "Remote relay saved"
        );
      }
      const headers: Record<string, string> = {
        "Content-Type": "application/json",
      };
      const token = getLocalApiToken();
      if (token) {
        headers.Authorization = `Bearer ${token}`;
      }
      const resp = await fetch(`${resolveDefaultBase()}/api/relay/test`, {
        method: "POST",
        headers,
      });
      if (!resp.ok) {
        const text = await resp.text();
        throw new Error(text || `HTTP ${resp.status}`);
      }
      const data = (await resp.json()) as RelayTestResponse;
      setTestResult(data);
    } catch (err) {
      setTestError(err instanceof Error ? err.message : "Failed to send test relay");
    } finally {
      setTestingRelay(false);
    }
  };

  const relayEnabled = Boolean(notif?.relay_enabled);
  const relaySecretEnv =
    sec?.relay_signing_secret_env ?? notif?.relay_signing_secret_env ?? "JARVIS_RELAY_SECRET";
  const teamsEnv = sec?.teams_webhook_env ?? notif?.teams_webhook_url_env ?? "TEAMS_WEBHOOK_URL";
  const slackEnv = sec?.slack_webhook_env ?? notif?.slack_webhook_url_env ?? "SLACK_WEBHOOK_URL";
  const telegramEnv =
    sec?.telegram_bot_token_env ?? notif?.telegram_bot_token_env ?? "TELEGRAM_BOT_TOKEN";

  const teamsReady = Boolean(sec?.teams_webhook_configured);
  const slackReady = Boolean(sec?.slack_webhook_configured);
  const telegramTokenReady = Boolean(sec?.telegram_bot_token_configured);
  const telegramReady = telegramTokenReady && Boolean(telegramChatId.trim());
  const relaySecretConfigured = Boolean(sec?.relay_signing_secret_configured);
  const hasPublicCallback = Boolean(callbackBaseUrl.trim());

  return (
    <div className="settings-group">
      <div className="settings-group-label">Remote Approval Relays &amp; Mission Alerts</div>

      <div className="settings-row">
        <div className="settings-row-info">
          <div className="settings-row-title">Mission budget paused</div>
          <div className="settings-row-desc">
            Alert when a Mission pauses automatically after hitting a hard budget cap
          </div>
        </div>
        <RelaySwitch
          label="Mission budget paused notifications"
          checked={notif?.notify_on_mission_budget_paused ?? true}
          disabled={!notif || !notif.enabled || !connected}
          onChange={(notify_on_mission_budget_paused) =>
            void onPatchSettings({ notifications: { notify_on_mission_budget_paused } })
          }
        />
      </div>

      <div className="settings-row">
        <div className="settings-row-info">
          <div className="settings-row-title">Mission completed</div>
          <div className="settings-row-desc">
            Notify when a background Mission finishes successfully
          </div>
        </div>
        <RelaySwitch
          label="Mission completed notifications"
          checked={Boolean(notif?.notify_on_mission_completed)}
          disabled={!notif || !notif.enabled || !connected}
          onChange={(notify_on_mission_completed) =>
            void onPatchSettings({ notifications: { notify_on_mission_completed } })
          }
        />
      </div>

      <div className="settings-row">
        <div className="settings-row-info">
          <div className="settings-row-title">Interactive approval relays</div>
          <div className="settings-row-desc">
            Attach signed, single-use Approve / Reject buttons to Teams, Slack &amp; Telegram alerts
          </div>
        </div>
        <RelaySwitch
          label="Enable interactive approval relays"
          checked={relayEnabled}
          disabled={!notif || !connected}
          onChange={(relay_enabled) =>
            void onPatchSettings(
              { notifications: { relay_enabled } },
              relay_enabled ? "Approval relay enabled" : "Approval relay disabled"
            )
          }
        />
      </div>

      <div className="settings-copilot-card" style={{ marginTop: 10 }}>
        <div className="settings-byok-grid">
          <label className="settings-byok-field settings-byok-field-full">
            <span>Public Callback Base URL (optional — only for Teams / Slack buttons)</span>
            <input
              type="text"
              className="settings-input secrets-mono-input"
              value={callbackBaseUrl}
              disabled={!connected || savingRelay}
              placeholder="Leave blank for Telegram Long-Polling (no tunnel needed)"
              spellCheck={false}
              onChange={(e) => setCallbackBaseUrl(e.target.value)}
            />
            <span className="settings-copilot-footnote">
              <strong>Telegram works out of the box with no public URL</strong> via outbound
              Long-Polling. Only set an HTTPS URL (e.g. Tailscale Funnel) if you want clickable
              Approve / Reject links in Microsoft Teams or Slack.
            </span>
          </label>

          <label className="settings-byok-field">
            <span>Token TTL (seconds · {formatTtlHint(tokenTtlSecs)})</span>
            <input
              type="number"
              min={60}
              max={86400}
              step={60}
              className="settings-input secrets-mono-input"
              value={tokenTtlSecs}
              disabled={!connected || savingRelay}
              onChange={(e) => {
                const parsed = Number(e.target.value);
                setTokenTtlSecs(Number.isFinite(parsed) ? parsed : 3600);
              }}
            />
          </label>

          <label className="settings-byok-field">
            <span>Telegram Chat ID</span>
            <input
              type="text"
              className="settings-input secrets-mono-input"
              value={telegramChatId}
              disabled={!connected || savingRelay}
              placeholder="e.g. 123456789 or -100..."
              spellCheck={false}
              onChange={(e) => setTelegramChatId(e.target.value)}
            />
          </label>
        </div>

        <div className="settings-byok-actions" style={{ marginTop: 12 }}>
          <div className="settings-copilot-footnote">
            {relayEnabled && telegramReady && !hasPublicCallback
              ? "Telegram outbound Long-Polling active — 1-tap Approve / Reject works with zero public URL."
              : relayEnabled && !hasPublicCallback
                ? "Configure Telegram Bot Token + Chat ID for zero-tunnel Long-Polling, or set a Public Callback Base URL for Teams / Slack."
                : "Tokens are HMAC-SHA256 signed and stored only as SHA-256 hashes in SQLite."}
          </div>
          <div style={{ display: "flex", gap: 8 }}>
            <button
              type="button"
              className="settings-btn-secondary"
              disabled={!connected || testingRelay}
              onClick={() => void handleTestRelay()}
            >
              {testingRelay ? "Sending…" : "Test Relay"}
            </button>
            <button
              type="button"
              className="settings-btn-primary"
              disabled={!connected || savingRelay}
              onClick={() => void handleSaveRelayFields()}
            >
              {savingRelay ? "Saving…" : "Save Relay Settings"}
            </button>
          </div>
        </div>
      </div>

      {testError && (
        <div className="secrets-feedback-banner is-warn" role="alert" style={{ marginTop: 10 }}>
          <span>Relay test failed: {testError}</span>
          <button
            type="button"
            className="secrets-banner-close"
            aria-label="Dismiss relay test error"
            onClick={() => setTestError(null)}
          >
            ×
          </button>
        </div>
      )}

      {testResult && (
        <div
          className={`secrets-feedback-banner ${
            testResult.any_sent ? "is-ok" : "is-warn"
          }`}
          role="status"
          style={{ marginTop: 10, flexDirection: "column", alignItems: "stretch", gap: 6 }}
        >
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            <strong>
              {testResult.any_sent
                ? "Test relay dispatched"
                : testResult.any_configured
                  ? "Test relay failed on configured channels"
                  : "No relay channels configured yet"}
            </strong>
            <button
              type="button"
              className="secrets-banner-close"
              aria-label="Dismiss relay test results"
              onClick={() => setTestResult(null)}
            >
              ×
            </button>
          </div>
          <div style={{ display: "flex", flexDirection: "column", gap: 3, fontSize: 12 }}>
            {testResult.channels.map((ch) => (
              <div key={ch.channel} style={{ display: "flex", gap: 8, alignItems: "center" }}>
                <span
                  className={`settings-status-dot ${
                    ch.sent ? "is-ok" : ch.configured ? "is-warn" : "is-muted"
                  }`}
                />
                <span style={{ textTransform: "capitalize", fontWeight: 600, minWidth: 68 }}>
                  {ch.channel}
                </span>
                <span>{ch.detail}</span>
              </div>
            ))}
          </div>
        </div>
      )}

      <div className="settings-row" style={{ marginTop: 10 }}>
        <div className="settings-row-info">
          <div className="settings-row-title">Relay signing secret</div>
          <div className="settings-row-desc">
            HMAC key &amp; Telegram webhook secret from <code>{relaySecretEnv}</code>
          </div>
        </div>
        <div className="settings-env-status">
          <span
            className={`settings-status-dot ${relaySecretConfigured ? "is-ok" : "is-muted"}`}
          />
          <span className="settings-env-label">
            {relaySecretConfigured ? "Configured" : "Ephemeral"}
          </span>
          <button
            type="button"
            className="settings-secret-link"
            onClick={() => onOpenSecretInVault(relaySecretEnv)}
          >
            Secrets →
          </button>
        </div>
      </div>

      <div className="settings-row">
        <div className="settings-row-info">
          <div className="settings-row-title">Microsoft Teams channel</div>
          <div className="settings-row-desc">
            Adaptive Card v1.4 Approve / Reject buttons via <code>{teamsEnv}</code>
          </div>
        </div>
        <div className="settings-env-status">
          <span className={`settings-status-dot ${teamsReady ? "is-ok" : "is-muted"}`} />
          <span className="settings-env-label">{teamsReady ? "Configured" : "Not set"}</span>
          <button
            type="button"
            className="settings-secret-link"
            onClick={() => onOpenSecretInVault(teamsEnv)}
          >
            Secrets →
          </button>
        </div>
      </div>

      <div className="settings-row">
        <div className="settings-row-info">
          <div className="settings-row-title">Slack Incoming Webhook</div>
          <div className="settings-row-desc">
            Block Kit Approve / Reject buttons via <code>{slackEnv}</code>
          </div>
        </div>
        <div className="settings-env-status">
          <span className={`settings-status-dot ${slackReady ? "is-ok" : "is-muted"}`} />
          <span className="settings-env-label">{slackReady ? "Configured" : "Not set"}</span>
          <button
            type="button"
            className="settings-secret-link"
            onClick={() => onOpenSecretInVault(slackEnv)}
          >
            Secrets →
          </button>
        </div>
      </div>

      <div className="settings-row">
        <div className="settings-row-info">
          <div className="settings-row-title">Telegram Bot</div>
          <div className="settings-row-desc">
            1-tap Approve / Reject via <code>{telegramEnv}</code> (
            {hasPublicCallback ? "Webhook mode" : "Outbound Long-Polling — no public URL needed"})
          </div>
        </div>
        <div className="settings-env-status">
          <span className={`settings-status-dot ${telegramReady ? "is-ok" : "is-muted"}`} />
          <span className="settings-env-label">
            {telegramReady
              ? hasPublicCallback
                ? "Ready (Webhook)"
                : "Ready (Long-Poll)"
              : telegramTokenReady
                ? "Chat ID needed"
                : "Not set"}
          </span>
          <button
            type="button"
            className="settings-secret-link"
            onClick={() => onOpenSecretInVault(telegramEnv)}
          >
            Secrets →
          </button>
        </div>
      </div>
    </div>
  );
};
