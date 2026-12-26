import React from "react";
import type {
  AutomationRecord,
  EventRecipesResponse,
  TriggerSpec,
} from "../../types/jarvis";
import { resolveDraftEventTopic } from "./draftHelpers";
import {
  format12Hour,
  primaryScheduleSummary,
  resolveWebhookSamplePayload,
  resolveWebhookUrl,
  slugify,
  suggestNextLocalTime,
} from "./scheduleHelpers";
import {
  DAY_NAMES,
  WATCH_PATTERN_PRESETS,
  WEBHOOK_SOURCES,
  type EditorDraft,
  type EventSubMode,
  type ScheduleKind,
} from "./types";

export interface AutomationScheduleBuilderProps {
  editorDraft: EditorDraft;
  automations: AutomationRecord[];
  eventRecipes: EventRecipesResponse | null;
  draftPreviewTriggers: TriggerSpec[];
  pickingWatchDir: boolean;
  onUpdateDraft: (updater: (prev: EditorDraft) => EditorDraft) => void;
  onCopyText: (text: string, title: string, detail?: string) => Promise<void>;
  onBrowseWatchDir: () => Promise<void>;
}

export const AutomationScheduleBuilder: React.FC<AutomationScheduleBuilderProps> = ({
  editorDraft,
  automations,
  eventRecipes,
  draftPreviewTriggers,
  pickingWatchDir,
  onUpdateDraft,
  onCopyText,
  onBrowseWatchDir,
}) => {
  return (
    <div className="auto-schedule-box">
      <div className="auto-schedule-header">
        <span className="field-label" style={{ marginBottom: 0 }}>
          Trigger & Schedule
        </span>
        <label className="auto-checkbox-inline">
          <input
            type="checkbox"
            checked={editorDraft.enabled}
            onChange={(e) => {
              const checked = e.target.checked;
              onUpdateDraft((prev) => ({ ...prev, enabled: checked }));
            }}
          />
          <span>Active immediately</span>
        </label>
      </div>

      <div className="auto-schedule-tabs">
        {(
          [
            ["daily", "Daily"],
            ["weekdays", "Weekdays"],
            ["weekly", "Weekly"],
            ["once", "Once (One-Time)"],
            ["interval", "Interval"],
            ["event", "Event / Webhook"],
            ["watch-folder", "Watched Folder"],
            ["manual", "Manual Only"],
            ["custom_cron", "Custom Cron"],
          ] as Array<[ScheduleKind, string]>
        ).map(([kind, label]) => (
          <button
            key={kind}
            type="button"
            className={`auto-filter-pill ${editorDraft.scheduleKind === kind ? "active" : ""}`}
            onClick={() => onUpdateDraft((prev) => ({ ...prev, scheduleKind: kind }))}
          >
            {label}
          </button>
        ))}
      </div>

      {(editorDraft.scheduleKind === "daily" ||
        editorDraft.scheduleKind === "weekdays" ||
        editorDraft.scheduleKind === "weekly") && (
        <div className="auto-schedule-controls">
          <div className="auto-field">
            <div className="auto-times-header">
              <label className="field-label" htmlFor="auto-time-0">
                Run time{editorDraft.localTimes.length > 1 ? "s" : ""} (your local time)
              </label>
              {editorDraft.localTimes.length < 12 && (
                <button
                  type="button"
                  className="btn-ghost btn-xs auto-add-time-btn"
                  onClick={() =>
                    onUpdateDraft((prev) => ({
                      ...prev,
                      localTimes: [
                        ...prev.localTimes,
                        suggestNextLocalTime(prev.localTimes),
                      ],
                    }))
                  }
                >
                  + Add time
                </button>
              )}
            </div>
            <div className="auto-times-list">
              {editorDraft.localTimes.map((timeVal, idx) => (
                <div key={`time-slot-${idx}`} className="auto-time-chip">
                  <input
                    id={idx === 0 ? "auto-time-0" : `auto-time-${idx}`}
                    type="time"
                    value={timeVal}
                    onChange={(e) => {
                      const nextVal = e.target.value;
                      onUpdateDraft((prev) => {
                        const next = [...prev.localTimes];
                        next[idx] = nextVal;
                        return { ...prev, localTimes: next };
                      });
                    }}
                  />
                  {editorDraft.localTimes.length > 1 && (
                    <button
                      type="button"
                      className="auto-time-remove"
                      title="Remove run time"
                      aria-label={`Remove ${format12Hour(timeVal)}`}
                      onClick={() =>
                        onUpdateDraft((prev) => {
                          if (prev.localTimes.length <= 1) return prev;
                          return {
                            ...prev,
                            localTimes: prev.localTimes.filter((_, i) => i !== idx),
                          };
                        })
                      }
                    >
                      ×
                    </button>
                  )}
                </div>
              ))}
            </div>
          </div>

          {editorDraft.scheduleKind === "weekly" && (
            <div className="auto-field">
              <span className="field-label">Days of Week</span>
              <div className="auto-days-row">
                {DAY_NAMES.map((day, idx) => {
                  const active = editorDraft.localDays.includes(idx);
                  return (
                    <button
                      key={day}
                      type="button"
                      className={`auto-day-btn ${active ? "active" : ""}`}
                      onClick={() =>
                        onUpdateDraft((prev) => {
                          const exists = prev.localDays.includes(idx);
                          const nextDays = exists
                            ? prev.localDays.filter((d) => d !== idx)
                            : [...prev.localDays, idx].sort((a, b) => a - b);
                          return {
                            ...prev,
                            localDays: nextDays.length > 0 ? nextDays : [idx],
                          };
                        })
                      }
                    >
                      {day}
                    </button>
                  );
                })}
              </div>
            </div>
          )}
        </div>
      )}

      {editorDraft.scheduleKind === "once" && (
        <div className="auto-schedule-controls auto-once-controls">
          <div className="auto-field">
            <label className="field-label" htmlFor="auto-once-date">
              Date
            </label>
            <input
              id="auto-once-date"
              type="date"
              value={editorDraft.onceDate}
              onChange={(e) => {
                const value = e.target.value;
                onUpdateDraft((prev) => ({ ...prev, onceDate: value }));
              }}
            />
          </div>
          <div className="auto-field">
            <label className="field-label" htmlFor="auto-once-time">
              Time (your local time)
            </label>
            <input
              id="auto-once-time"
              type="time"
              value={editorDraft.onceTime}
              onChange={(e) => {
                const value = e.target.value;
                onUpdateDraft((prev) => ({ ...prev, onceTime: value }));
              }}
            />
          </div>
          <p className="muted auto-once-note">
            Runs once at this date &amp; time, then automatically moves to Archived so you can
            inspect the result anytime.
          </p>
        </div>
      )}

      {editorDraft.scheduleKind === "interval" && (
        <div className="auto-schedule-controls">
          <div className="auto-field" style={{ maxWidth: "140px" }}>
            <label className="field-label" htmlFor="auto-interval-val">
              Every
            </label>
            <input
              id="auto-interval-val"
              type="number"
              min={1}
              max={1440}
              value={editorDraft.intervalValue}
              onChange={(e) => {
                const value = Math.max(1, Number(e.target.value) || 1);
                onUpdateDraft((prev) => ({ ...prev, intervalValue: value }));
              }}
            />
          </div>
          <div className="auto-field" style={{ maxWidth: "160px" }}>
            <label className="field-label" htmlFor="auto-interval-unit">
              Unit
            </label>
            <select
              id="auto-interval-unit"
              value={editorDraft.intervalUnit}
              onChange={(e) => {
                const unit = e.target.value === "hours" ? "hours" : "minutes";
                onUpdateDraft((prev) => ({ ...prev, intervalUnit: unit }));
              }}
            >
              <option value="minutes">Minutes</option>
              <option value="hours">Hours</option>
            </select>
          </div>
        </div>
      )}

      {editorDraft.scheduleKind === "event" && (
        <div className="auto-reactive-builder">
          <div
            className="auto-submode-pills"
            role="tablist"
            aria-label="Event trigger mode"
          >
            {(
              [
                ["webhook", "Webhook Inbox"],
                ["agent", "Agent Finishes"],
                ["custom", "Custom Topic"],
              ] as Array<[EventSubMode, string]>
            ).map(([mode, label]) => (
              <button
                key={mode}
                type="button"
                role="tab"
                aria-selected={editorDraft.eventSubMode === mode}
                className={`auto-submode-pill ${
                  editorDraft.eventSubMode === mode ? "active" : ""
                }`}
                onClick={() => onUpdateDraft((prev) => ({ ...prev, eventSubMode: mode }))}
              >
                {label}
              </button>
            ))}
          </div>

          {editorDraft.eventSubMode === "webhook" && (() => {
            const activeSource =
              editorDraft.eventWebhookSource === "custom"
                ? slugify(editorDraft.eventWebhookCustomSource) || "custom"
                : editorDraft.eventWebhookSource;
            const webhookUrl = resolveWebhookUrl(activeSource, eventRecipes);
            const samplePayload = resolveWebhookSamplePayload(activeSource, eventRecipes);
            const secretHeader =
              eventRecipes?.inbox_secret_header || "X-Jarvis-Inbox-Secret";
            return (
              <div className="auto-reactive-body">
                <div className="auto-form-grid">
                  <div className="auto-field">
                    <label className="field-label" htmlFor="auto-webhook-source">
                      Webhook Source
                    </label>
                    <select
                      id="auto-webhook-source"
                      value={editorDraft.eventWebhookSource}
                      onChange={(e) => {
                        const value = e.target.value;
                        onUpdateDraft((prev) => ({ ...prev, eventWebhookSource: value }));
                      }}
                    >
                      {WEBHOOK_SOURCES.map((s) => (
                        <option key={s.id} value={s.id}>
                          {s.label}
                        </option>
                      ))}
                    </select>
                  </div>
                  {editorDraft.eventWebhookSource === "custom" && (
                    <div className="auto-field">
                      <label className="field-label" htmlFor="auto-webhook-custom-source">
                        Custom Source Name
                      </label>
                      <input
                        id="auto-webhook-custom-source"
                        type="text"
                        placeholder="e.g., linear, slack, pagerduty"
                        value={editorDraft.eventWebhookCustomSource}
                        onChange={(e) => {
                          const value = e.target.value;
                          onUpdateDraft((prev) => ({ ...prev, eventWebhookCustomSource: value }));
                        }}
                      />
                    </div>
                  )}
                </div>

                <div className="auto-webhook-endpoint-card">
                  <div className="auto-webhook-endpoint-row">
                    <span className="auto-http-method">POST</span>
                    <code className="auto-webhook-url" title={webhookUrl}>
                      {webhookUrl}
                    </code>
                  </div>
                  <div className="auto-webhook-meta-row">
                    <span className="muted">
                      Topic: <code>inbox.{activeSource}.*</code>
                      {eventRecipes?.inbox_secret_required
                        ? ` · Requires header ${secretHeader}`
                        : ` · Optional header ${secretHeader}`}
                    </span>
                    <div className="auto-webhook-actions">
                      <button
                        type="button"
                        className="auto-card-btn"
                        onClick={() =>
                          void onCopyText(webhookUrl, "Copied Webhook URL", webhookUrl)
                        }
                      >
                        Copy URL
                      </button>
                      <button
                        type="button"
                        className="auto-card-btn"
                        onClick={() =>
                          void onCopyText(
                            JSON.stringify(samplePayload, null, 2),
                            "Copied Sample Payload",
                            `POST ${webhookUrl}`
                          )
                        }
                      >
                        Copy Sample Payload
                      </button>
                    </div>
                  </div>
                </div>
              </div>
            );
          })()}

          {editorDraft.eventSubMode === "agent" && (
            <div className="auto-reactive-body">
              <div className="auto-form-grid">
                <div className="auto-field">
                  <label className="field-label" htmlFor="auto-event-agent">
                    Source Agent
                  </label>
                  <select
                    id="auto-event-agent"
                    value={editorDraft.eventAgentId}
                    onChange={(e) => {
                      const value = e.target.value;
                      onUpdateDraft((prev) => ({ ...prev, eventAgentId: value }));
                    }}
                  >
                    <option value="*">Any agent (*)</option>
                    {automations
                      .filter((a) => a.id !== editorDraft.id)
                      .map((a) => (
                        <option key={a.id} value={a.id}>
                          {a.name} ({a.id})
                        </option>
                      ))}
                    {editorDraft.eventAgentId &&
                      editorDraft.eventAgentId !== "*" &&
                      !automations.some((a) => a.id === editorDraft.eventAgentId) && (
                        <option value={editorDraft.eventAgentId}>
                          {editorDraft.eventAgentId}
                        </option>
                      )}
                  </select>
                </div>
                <div className="auto-field">
                  <label className="field-label" htmlFor="auto-event-outcome">
                    Outcome
                  </label>
                  <select
                    id="auto-event-outcome"
                    value={editorDraft.eventAgentOutcome}
                    onChange={(e) => {
                      const outcome = e.target.value === "failed" ? "failed" : "completed";
                      onUpdateDraft((prev) => ({ ...prev, eventAgentOutcome: outcome }));
                    }}
                  >
                    <option value="completed">Completed</option>
                    <option value="failed">Failed</option>
                  </select>
                </div>
              </div>
              <div className="muted auto-reactive-hint">
                Generated topic: <code>{resolveDraftEventTopic(editorDraft)}</code>
              </div>
            </div>
          )}

          {editorDraft.eventSubMode === "custom" && (
            <div className="auto-field">
              <label className="field-label" htmlFor="auto-event-topic">
                Event Bus Topic
              </label>
              <input
                id="auto-event-topic"
                type="text"
                placeholder="e.g., inbox.outlook.* or agent.*.failed"
                value={editorDraft.eventTopic}
                onChange={(e) => {
                  const value = e.target.value;
                  onUpdateDraft((prev) => ({ ...prev, eventTopic: value }));
                }}
              />
              <span className="muted auto-reactive-hint">
                Supports wildcards like <code>inbox.outlook.*</code> or{" "}
                <code>agent.*.failed</code>
              </span>
            </div>
          )}
        </div>
      )}

      {editorDraft.scheduleKind === "watch-folder" && (
        <div className="auto-reactive-builder">
          <div className="auto-field">
            <label className="field-label" htmlFor="auto-watch-path">
              Folder Path to Watch
            </label>
            <div className="auto-workdir-row">
              <input
                id="auto-watch-path"
                type="text"
                placeholder="e.g., C:\Users\you\Documents\MeetingNotes"
                value={editorDraft.watchPath}
                onChange={(e) => {
                  const value = e.target.value;
                  onUpdateDraft((prev) => ({ ...prev, watchPath: value }));
                }}
              />
              <button
                type="button"
                className="btn-secondary auto-dir-browse-btn"
                title="Browse for folder to watch…"
                disabled={pickingWatchDir}
                onClick={() => void onBrowseWatchDir()}
              >
                {pickingWatchDir ? "…" : "Browse…"}
              </button>
            </div>
          </div>

          <div className="auto-field">
            <span className="field-label">Quick File Presets</span>
            <div className="auto-preset-chips">
              {WATCH_PATTERN_PRESETS.map((preset) => {
                const isActive =
                  editorDraft.watchPatterns.trim() === preset.patterns.trim();
                return (
                  <button
                    key={preset.label}
                    type="button"
                    className={`auto-preset-chip ${isActive ? "active" : ""}`}
                    onClick={() =>
                      onUpdateDraft((prev) => ({ ...prev, watchPatterns: preset.patterns }))
                    }
                  >
                    {preset.label}
                  </button>
                );
              })}
            </div>
          </div>

          <div className="auto-form-grid">
            <div className="auto-field">
              <label className="field-label" htmlFor="auto-watch-patterns">
                File Patterns (comma-separated, blank for all)
              </label>
              <input
                id="auto-watch-patterns"
                type="text"
                placeholder="*.md, *.txt, *.pdf"
                value={editorDraft.watchPatterns}
                onChange={(e) => {
                  const value = e.target.value;
                  onUpdateDraft((prev) => ({ ...prev, watchPatterns: value }));
                }}
              />
            </div>
            <div className="auto-field" style={{ maxWidth: "160px" }}>
              <label className="field-label" htmlFor="auto-watch-debounce">
                Debounce (seconds)
              </label>
              <input
                id="auto-watch-debounce"
                type="number"
                min={1}
                max={300}
                value={editorDraft.watchDebounceSecs}
                onChange={(e) => {
                  const value = Math.max(1, Math.min(300, Number(e.target.value) || 5));
                  onUpdateDraft((prev) => ({ ...prev, watchDebounceSecs: value }));
                }}
              />
            </div>
          </div>
        </div>
      )}

      {editorDraft.scheduleKind === "custom_cron" && (
        <div className="auto-field">
          <label className="field-label" htmlFor="auto-cron">
            Cron Expression (5-field or 6-field UTC)
          </label>
          <input
            id="auto-cron"
            type="text"
            placeholder="0 30 10 * * Fri"
            value={editorDraft.customCron}
            onChange={(e) => {
              const value = e.target.value;
              onUpdateDraft((prev) => ({ ...prev, customCron: value }));
            }}
          />
        </div>
      )}

      <div className="auto-schedule-preview">
        <span>
          <strong>Summary:</strong> {primaryScheduleSummary(draftPreviewTriggers)}
        </span>
        {draftPreviewTriggers.some((t) => t.type === "cron") && (
          <div className="auto-cron-preview-list">
            {draftPreviewTriggers
              .filter((t): t is { type: "cron"; expression: string } => t.type === "cron")
              .map((t, i) => (
                <code key={`${t.expression}-${i}`} className="auto-cron-code">
                  {t.expression} UTC
                </code>
              ))}
          </div>
        )}
      </div>
    </div>
  );
};
