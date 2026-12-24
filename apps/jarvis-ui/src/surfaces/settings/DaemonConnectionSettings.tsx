import React, { useEffect, useRef, useState } from "react";
import {
  getDaemonConnection,
  getDaemonDisplayEndpoint,
  getLocalDaemonBaseUrl,
  testDaemonConnection,
  validateDaemonUrl,
  type DaemonConnectionTestResult,
  type DaemonMode,
} from "../../lib/daemonConnection";
import { connectionActions, useConnectionStore } from "../../state/connectionStore";
import "./DaemonConnectionSettings.css";

export interface DaemonConnectionSettingsProps {
  connected: boolean;
  daemonBindAddr?: string | null;
  onReconnected?: (ok: boolean, url: string) => void;
  onFlashSaved?: (msg: string) => void;
}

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

export const DaemonConnectionSettings: React.FC<DaemonConnectionSettingsProps> = ({
  connected,
  daemonBindAddr,
  onReconnected,
  onFlashSaved,
}) => {
  const { daemonMode, daemonUrl, isRemoteDaemon, daemonHasToken, reconnectingDaemon } =
    useConnectionStore();

  const [mode, setMode] = useState<DaemonMode>(() => getDaemonConnection().mode);
  const [remoteUrl, setRemoteUrl] = useState<string>(() => getDaemonConnection().remoteUrl);
  const [apiToken, setApiToken] = useState<string>(() => getDaemonConnection().apiToken);
  const [showToken, setShowToken] = useState(false);

  const [testing, setTesting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testResult, setTestResult] = useState<DaemonConnectionTestResult | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [reconnectNote, setReconnectNote] = useState<{
    kind: "ok" | "warn";
    text: string;
  } | null>(null);

  const abortRef = useRef<AbortController | null>(null);
  const localDefaultUrl = getLocalDaemonBaseUrl();
  const displayEndpoint = getDaemonDisplayEndpoint(
    {
      mode: daemonMode,
      remoteUrl: isRemoteDaemon ? daemonUrl : "",
      apiToken: "",
    },
    daemonBindAddr
  );

  useEffect(() => {
    const stored = getDaemonConnection();
    setMode(stored.mode);
    setRemoteUrl(stored.remoteUrl);
    setApiToken(stored.apiToken);
  }, [daemonMode, daemonUrl]);

  useEffect(() => {
    return () => {
      abortRef.current?.abort();
    };
  }, []);

  const targetUrlForTest = mode === "remote" ? remoteUrl.trim() : localDefaultUrl;

  const handleModeChange = (nextMode: DaemonMode) => {
    setMode(nextMode);
    setFormError(null);
    setTestResult(null);
    setReconnectNote(null);
  };

  const handleTestConnection = async () => {
    setFormError(null);
    setReconnectNote(null);
    if (mode === "remote") {
      const check = validateDaemonUrl(remoteUrl);
      if (!check.ok) {
        setFormError(check.error);
        return;
      }
    }

    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setTesting(true);
    setTestResult(null);
    try {
      const res = await testDaemonConnection(targetUrlForTest, apiToken, controller.signal);
      if (!controller.signal.aborted) {
        setTestResult(res);
      }
    } finally {
      if (!controller.signal.aborted) {
        setTesting(false);
      }
    }
  };

  const handleSaveAndReconnect = async () => {
    setFormError(null);
    setReconnectNote(null);

    let normalizedRemote = remoteUrl.trim();
    if (mode === "remote") {
      const check = validateDaemonUrl(remoteUrl);
      if (!check.ok) {
        setFormError(check.error);
        return;
      }
      normalizedRemote = check.url;
      setRemoteUrl(normalizedRemote);
    }

    setSaving(true);
    try {
      const result = await connectionActions.applyDaemonConnection({
        mode,
        remoteUrl: normalizedRemote,
        apiToken: apiToken.trim(),
      });

      const shownUrl = getDaemonDisplayEndpoint(
        result.profile,
        result.testResult.bindAddr ?? daemonBindAddr
      ).url;

      if (result.connected) {
        setTestResult(result.testResult);
        setReconnectNote({
          kind: "ok",
          text:
            mode === "remote"
              ? `Connected to remote daemon at ${shownUrl}`
              : `Connected to local daemon at ${shownUrl}`,
        });
        onFlashSaved?.(mode === "remote" ? "Connected to remote daemon" : "Connected to local daemon");
      } else {
        setTestResult(result.testResult);
        setReconnectNote({
          kind: "warn",
          text:
            result.testResult.status === "unauthorized"
              ? `Saved ${shownUrl}, but authentication failed — check JARVIS_API_TOKEN.`
              : `Saved ${shownUrl}, but daemon did not connect. Check reachability or reset to Local.`,
        });
      }
      onReconnected?.(result.connected, shownUrl);
    } finally {
      setSaving(false);
    }
  };

  const handleResetToLocal = async () => {
    abortRef.current?.abort();
    setFormError(null);
    setTestResult(null);
    setReconnectNote(null);
    setSaving(true);
    try {
      const result = await connectionActions.resetToLocalDaemon();
      const shownUrl = getDaemonDisplayEndpoint(
        result.profile,
        result.testResult.bindAddr ?? daemonBindAddr
      ).url;
      setMode("local");
      setRemoteUrl("");
      setApiToken("");
      setShowToken(false);
      setReconnectNote({
        kind: result.connected ? "ok" : "warn",
        text: result.connected
          ? `Reset to local daemon (${shownUrl})`
          : `Reset to local daemon (${shownUrl}), but local jarvisd is currently offline.`,
      });
      onFlashSaved?.("Reset to local daemon");
      onReconnected?.(result.connected, shownUrl);
    } finally {
      setSaving(false);
    }
  };

  const busy = saving || reconnectingDaemon;
  const canReset =
    isRemoteDaemon ||
    daemonHasToken ||
    mode === "remote" ||
    Boolean(remoteUrl.trim()) ||
    Boolean(apiToken.trim());

  const statusTone = busy ? "is-warn" : connected ? "is-ok" : "is-err";
  const statusLabel = busy
    ? "Reconnecting…"
    : connected
      ? isRemoteDaemon
        ? "Remote · Online"
        : "Local · Online"
      : isRemoteDaemon
        ? "Remote · Disconnected"
        : "Local · Offline";

  return (
    <div className="settings-group dcs-root" id="settings-daemon-connection">
      <div className="settings-group-label-row">
        <span className="settings-group-label">Daemon Connection · Clamshell Mode</span>
        <span className={`dcs-status-pill ${statusTone}`}>
          <span className={`dcs-status-dot ${statusTone}`} />
          <span>{statusLabel}</span>
        </span>
      </div>

      <div className="dcs-card">
        {/* Active Endpoint Bar */}
        <div className="dcs-active-bar">
          <div className="dcs-active-endpoint">
            <span className="dcs-active-label">Active endpoint</span>
            <code
              className="dcs-active-url"
              title={
                displayEndpoint.viaDevProxy
                  ? `${displayEndpoint.url} (via dev proxy ${displayEndpoint.proxyOrigin})`
                  : displayEndpoint.url
              }
            >
              {displayEndpoint.url}
            </code>
            {displayEndpoint.viaDevProxy && (
              <span
                className="dcs-proxy-chip"
                title={`Requests proxied through ${displayEndpoint.proxyOrigin}`}
              >
                local proxy
              </span>
            )}
          </div>
          <span className={`dcs-auth-chip ${daemonHasToken ? "is-set" : ""}`}>
            {daemonHasToken ? "Bearer token set" : "No API token"}
          </span>
        </div>

        {/* Mode Toggle */}
        <div
          className="dcs-mode-grid"
          role="radiogroup"
          aria-label="Daemon connection mode"
        >
          <button
            type="button"
            role="radio"
            aria-checked={mode === "local"}
            className={`dcs-mode-option ${mode === "local" ? "is-active" : ""}`}
            disabled={busy}
            onClick={() => handleModeChange("local")}
          >
            <div className="dcs-mode-head">
              <span className="dcs-mode-radio" aria-hidden="true" />
              <span className="dcs-mode-title">Local Daemon</span>
              <code className="dcs-mode-tag">127.0.0.1:4789</code>
            </div>
            <div className="dcs-mode-desc">
              Connect to the <code>jarvisd</code> instance running on this computer.
            </div>
          </button>

          <button
            type="button"
            role="radio"
            aria-checked={mode === "remote"}
            className={`dcs-mode-option ${mode === "remote" ? "is-active" : ""}`}
            disabled={busy}
            onClick={() => handleModeChange("remote")}
          >
            <div className="dcs-mode-head">
              <span className="dcs-mode-radio" aria-hidden="true" />
              <span className="dcs-mode-title">Remote Always-On Daemon</span>
              <span className="dcs-mode-badge">Clamshell</span>
            </div>
            <div className="dcs-mode-desc">
              Connect to an always-on desktop, mini-PC, or VPS over Tailscale / LAN so closing your
              laptop lid never interrupts missions or Telegram control.
            </div>
          </button>
        </div>

        {/* Connection Inputs */}
        <div className="dcs-fields">
          {mode === "remote" && (
            <label className="dcs-field">
              <span className="dcs-field-label">Remote Daemon URL</span>
              <input
                type="url"
                className="settings-input secrets-mono-input"
                value={remoteUrl}
                disabled={busy}
                placeholder="https://home-pc.ts.net:4789 or http://192.168.1.50:4789"
                spellCheck={false}
                autoComplete="off"
                onChange={(e) => {
                  setRemoteUrl(e.target.value);
                  setFormError(null);
                  setTestResult(null);
                }}
              />
              <span className="dcs-field-hint">
                Supports <code>http://</code> and <code>https://</code> (WebSockets automatically
                map to <code>ws://</code> / <code>wss://</code>).
              </span>
            </label>
          )}

          <div className="dcs-field">
            <label htmlFor="dcs-api-token-input" className="dcs-field-label">
              <span>
                API Token (<code>JARVIS_API_TOKEN</code>)
              </span>
              <span className="dcs-field-opt">
                {mode === "remote" ? "Required if protected on host" : "Optional for local daemon"}
              </span>
            </label>
            <div className="secrets-password-wrap">
              <input
                id="dcs-api-token-input"
                type={showToken ? "text" : "password"}
                className="settings-input secrets-mono-input"
                value={apiToken}
                disabled={busy}
                placeholder={
                  mode === "remote"
                    ? "Paste Bearer token configured on the remote host…"
                    : "Leave blank unless local jarvisd has JARVIS_API_TOKEN set…"
                }
                spellCheck={false}
                autoComplete="new-password"
                onChange={(e) => {
                  setApiToken(e.target.value);
                  setFormError(null);
                  setTestResult(null);
                }}
              />
              <button
                type="button"
                className="secrets-eye-btn"
                aria-label={showToken ? "Hide API token" : "Show API token"}
                onClick={() => setShowToken((v) => !v)}
              >
                <EyeIcon open={showToken} />
              </button>
            </div>
          </div>
        </div>

        {/* Validation Error */}
        {formError && (
          <div className="dcs-feedback is-err" role="alert">
            <span>{formError}</span>
          </div>
        )}

        {/* Test Connection Diagnostic Banner */}
        {testResult && (
          <div
            className={`dcs-feedback ${
              testResult.ok
                ? "is-ok"
                : testResult.status === "unauthorized"
                  ? "is-warn"
                  : "is-err"
            }`}
            role="status"
          >
            <div className="dcs-feedback-main">
              <span
                className={`dcs-status-dot ${
                  testResult.ok
                    ? "is-ok"
                    : testResult.status === "unauthorized"
                      ? "is-warn"
                      : "is-err"
                }`}
              />
              <span className="dcs-feedback-text">{testResult.message}</span>
            </div>
            {testResult.latencyMs !== null && (
              <span
                className={`dcs-latency-badge ${
                  testResult.ok ? "is-ok" : "is-warn"
                }`}
              >
                {testResult.latencyMs} ms
              </span>
            )}
          </div>
        )}

        {/* Reconnect Result Banner */}
        {reconnectNote && (
          <div
            className={`dcs-feedback ${reconnectNote.kind === "ok" ? "is-ok" : "is-warn"}`}
            role="status"
          >
            <div className="dcs-feedback-main">
              <span
                className={`dcs-status-dot ${reconnectNote.kind === "ok" ? "is-ok" : "is-warn"}`}
              />
              <span className="dcs-feedback-text">{reconnectNote.text}</span>
            </div>
          </div>
        )}

        {/* Actions */}
        <div className="dcs-actions">
          <button
            type="button"
            className="settings-btn dcs-reset-btn"
            disabled={busy || !canReset}
            onClick={() => void handleResetToLocal()}
          >
            Reset to Local
          </button>

          <div className="dcs-actions-right">
            <button
              type="button"
              className="settings-btn"
              disabled={busy || testing}
              onClick={() => void handleTestConnection()}
            >
              {testing ? "Testing…" : "Test Connection"}
            </button>
            <button
              type="button"
              className="settings-btn-primary"
              disabled={busy || testing || (mode === "remote" && !remoteUrl.trim())}
              onClick={() => void handleSaveAndReconnect()}
            >
              {busy ? "Reconnecting…" : "Save & Reconnect"}
            </button>
          </div>
        </div>

        {/* Collapsible 3-Step Clamshell Setup Guide */}
        <details className="dcs-tip-details">
          <summary className="dcs-tip-summary">
            <span>How to set up an always-on host</span>
            <span className="dcs-tip-chevron" aria-hidden="true">
              ▸
            </span>
          </summary>
          <ol className="dcs-tip-steps">
            <li>
              Set <code>bind_addr = &quot;0.0.0.0:4789&quot;</code> in <code>jarvis.toml</code> on
              your always-on desktop / mini-PC and restart <code>jarvisd</code>.
            </li>
            <li>
              Add <code>JARVIS_API_TOKEN</code> in <strong>Integrations &amp; Vault → Secrets</strong>{" "}
              (or <code>.env</code>) on that host to require Bearer auth.
            </li>
            <li>
              Connect here over <strong>Tailscale</strong> (<code>http://host.ts.net:4789</code>) or
              your private LAN — closing your laptop lid will keep missions &amp; Telegram alive.
            </li>
          </ol>
        </details>
      </div>
    </div>
  );
};
