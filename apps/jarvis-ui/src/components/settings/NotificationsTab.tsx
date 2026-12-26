import React from "react";
import { RemoteRelaySettings } from "../../surfaces/settings/RemoteRelaySettings";
import type { SettingsResponse, UpdateSettingsRequest } from "../../types/jarvis";
import { Switch } from "./SettingsPrimitives";

const HOURS = Array.from({ length: 24 }, (_, i) => i);

function formatHour(h: number): string {
  const padded = String(h).padStart(2, "0");
  return `${padded}:00`;
}

export interface NotificationsTabProps {
  settings: SettingsResponse | null;
  connected: boolean;
  onPatchSettings: (patch: UpdateSettingsRequest, savedText?: string) => Promise<void>;
  onOpenSecretInVault: (secretName?: string) => void;
}

export const NotificationsTab: React.FC<NotificationsTabProps> = ({
  settings,
  connected,
  onPatchSettings,
  onOpenSecretInVault,
}) => {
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

  return (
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
            onChange={(enabled) => void onPatchSettings({ notifications: { enabled } })}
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
              void onPatchSettings({ notifications: { notify_on_approval } })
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
              void onPatchSettings({ notifications: { notify_on_clarification } })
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
              void onPatchSettings({ notifications: { notify_on_auth_required } })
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
              void onPatchSettings({ notifications: { notify_on_failure } })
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
                    void onPatchSettings({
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
                    void onPatchSettings({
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
                void onPatchSettings({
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
              void onPatchSettings({ notifications: { weekdays_only } })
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
                onOpenSecretInVault(
                  settings?.security.teams_webhook_env ?? "TEAMS_WEBHOOK_URL"
                )
              }
            >
              Secrets →
            </button>
          </div>
        </div>
      </div>

      <RemoteRelaySettings
        settings={settings}
        connected={connected}
        onPatchSettings={onPatchSettings}
        onOpenSecretInVault={onOpenSecretInVault}
      />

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
              void onPatchSettings({ scheduler: { single_flight_per_agent } })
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
                    void onPatchSettings({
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
                    void onPatchSettings({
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
                void onPatchSettings({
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
              void onPatchSettings({ scheduler: { weekdays_only } })
            }
          />
        </div>
      </div>
    </>
  );
};
