use crate::bus::EventBus;
use crate::policy::relay;
use crate::secrets::SecretStore;
use crate::teams_webhook;
use chrono::{Datelike, Local, Timelike, Weekday};
use jarvis_core::{BusEvent, EventKind, NotificationsConfig};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};

const MAX_BODY_CHARS: usize = 500;

/// Formatted notification ready to broadcast to UI clients and external channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationMessage {
    pub title: String,
    pub body: String,
    pub severity: &'static str,
    pub action_url: String,
    pub source_kind: &'static str,
    pub facts: Vec<(&'static str, String)>,
}

/// Key used for in-memory notification deduplication: `(kind, agent_id, thread_id, run_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DedupKey {
    pub kind: &'static str,
    pub agent_id: Option<String>,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
}

/// In-memory sliding-window deduplication cache so repeated failures or auth
/// prompts do not flood the user.
#[derive(Debug)]
pub struct DedupCache {
    window: Duration,
    seen: HashMap<DedupKey, Instant>,
}

impl DedupCache {
    pub fn new(window_secs: u64) -> Self {
        Self {
            window: Duration::from_secs(window_secs),
            seen: HashMap::new(),
        }
    }

    /// Returns `true` if the notification should be dispatched (not seen within
    /// the deduplication window), recording `now` for the key.
    /// Returns `false` if it should be suppressed as a duplicate.
    pub fn check_and_record(&mut self, key: DedupKey, now: Instant) -> bool {
        if self.window.is_zero() {
            return true;
        }

        if self.seen.len() > 256 {
            let window = self.window;
            self.seen
                .retain(|_, ts| now.saturating_duration_since(*ts) < window);
        }

        if let Some(last_seen) = self.seen.get(&key) {
            if now.saturating_duration_since(*last_seen) < self.window {
                return false;
            }
        }

        self.seen.insert(key, now);
        true
    }
}

/// Subscribes to the in-process `EventBus` and routes high-signal human-in-the-loop
/// events (approvals, clarifications, SSO auth waits, run failures) to the desktop UI
/// (as ephemeral `NotificationDispatched` events) and optionally Microsoft Teams.
pub struct NotificationRouter;

impl NotificationRouter {
    pub fn spawn(
        cfg: Arc<RwLock<NotificationsConfig>>,
        bus: Arc<EventBus>,
        secrets: Arc<SecretStore>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let initial = cfg
            .read()
            .expect("notifications config rwlock poisoned")
            .clone();
        let mut rx = bus.subscribe();
        info!(
            enabled = initial.enabled,
            teams_env = %initial.teams_webhook_url_env,
            dedup_window_secs = initial.dedup_window_secs,
            weekdays_only = initial.weekdays_only,
            quiet_start = ?initial.quiet_hours_start,
            quiet_end = ?initial.quiet_hours_end,
            "NotificationRouter started"
        );

        tokio::spawn(async move {
            let mut dedup = DedupCache::new(initial.dedup_window_secs);

            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            info!("NotificationRouter shutting down");
                            break;
                        }
                    }
                    recv = rx.recv() => {
                        match recv {
                            Ok(event) => {
                                let snapshot = cfg
                                    .read()
                                    .expect("notifications config rwlock poisoned")
                                    .clone();
                                if !snapshot.enabled {
                                    continue;
                                }
                                Self::handle_event(&snapshot, &bus, &secrets, &mut dedup, &event);
                            }
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                warn!(skipped, "NotificationRouter lagged behind EventBus");
                            }
                            Err(broadcast::error::RecvError::Closed) => {
                                info!("EventBus closed; stopping NotificationRouter");
                                break;
                            }
                        }
                    }
                }
            }
        });
    }

    fn handle_event(
        cfg: &NotificationsConfig,
        bus: &Arc<EventBus>,
        secrets: &Arc<SecretStore>,
        dedup: &mut DedupCache,
        event: &BusEvent,
    ) {
        let Some(notification) = format_notification(cfg, event) else {
            return;
        };

        let now_local = Local::now();
        if is_suppressed_by_schedule(cfg, now_local.hour() as u8, now_local.weekday()) {
            debug!(
                source_kind = notification.source_kind,
                hour = now_local.hour(),
                weekday = ?now_local.weekday(),
                "Suppressed notification due to quiet hours / weekdays_only schedule"
            );
            return;
        }

        let approval_id = if event.kind == EventKind::ApprovalRequested {
            event
                .payload
                .pointer("/approval/id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };

        let dedup_run_or_entity = approval_id
            .clone()
            .or_else(|| event.run_id.clone())
            .or_else(|| event.mission_id.clone());

        let dedup_key = DedupKey {
            kind: notification.source_kind,
            agent_id: event.agent_id.clone(),
            thread_id: event.thread_id.clone(),
            run_id: dedup_run_or_entity,
        };
        if !dedup.check_and_record(dedup_key, Instant::now()) {
            debug!(
                source_kind = notification.source_kind,
                agent_id = ?event.agent_id,
                thread_id = ?event.thread_id,
                run_id = ?event.run_id,
                "Suppressed duplicate notification within dedup window"
            );
            return;
        }

        // 1. Emit ephemeral BusEvent for connected UI / desktop clients.
        let dispatched = BusEvent::new(
            "notification.dispatched",
            EventKind::NotificationDispatched,
            event.agent_id.clone(),
            event.thread_id.clone(),
            event.run_id.clone(),
            event.correlation.clone(),
            json!({
                "title": notification.title,
                "body": notification.body,
                "severity": notification.severity,
                "action_url": notification.action_url,
                "source_kind": notification.source_kind,
                "agent_id": event.agent_id,
                "thread_id": event.thread_id,
                "run_id": event.run_id,
                "mission_id": event.mission_id,
            }),
        )
        .with_mission_id(event.mission_id.clone());
        bus.publish_ephemeral(dispatched);

        let public_base = cfg.public_callback_base_url.trim();
        let is_approval_event =
            event.kind == EventKind::ApprovalRequested && approval_id.is_some();
        // Teams & Slack use HTTPS callback URLs (require public_callback_base_url).
        let should_mint_url_relay = cfg.relay_enabled && !public_base.is_empty() && is_approval_event;
        // Telegram uses compact inline `callback_data` delivered via outbound Long-Polling
        // (or webhook when configured), so it works with zero public URL!
        let should_mint_telegram_relay = cfg.relay_enabled && is_approval_event;
        let signing_secret = if should_mint_url_relay || should_mint_telegram_relay {
            Some(relay::resolve_relay_signing_secret(
                secrets,
                &cfg.relay_signing_secret_env,
            ))
        } else {
            None
        };
        let url_signing_secret = if should_mint_url_relay {
            signing_secret.as_ref()
        } else {
            None
        };
        let db = bus.db();

        // 2. Optionally dispatch an Adaptive Card to Microsoft Teams without blocking.
        let teams_env = cfg.teams_webhook_url_env.trim();
        if !teams_env.is_empty() {
            if let Some(webhook_url) = secrets.get_non_placeholder(teams_env) {
                let relay_actions = if let (Some(ref appr_id), Some(secret)) =
                    (&approval_id, url_signing_secret)
                {
                    match relay::mint_approval_relay_pair(
                        &db,
                        secret,
                        public_base,
                        appr_id,
                        "teams",
                        cfg.relay_token_ttl_secs,
                    ) {
                        Ok(pair) => {
                            Some(vec![("Approve", pair.approve_url), ("Reject", pair.reject_url)])
                        }
                        Err(err) => {
                            warn!(error = %err, "Failed to mint Teams approval relay tokens");
                            None
                        }
                    }
                } else {
                    None
                };

                let title = notification.title.clone();
                let body = notification.body.clone();
                let severity = notification.severity;
                let action_url = notification.action_url.clone();
                let source_kind = notification.source_kind;
                let facts = notification.facts.clone();
                tokio::spawn(async move {
                    if let Err(err) = teams_webhook::post_teams_notification_with_relay_actions(
                        &webhook_url,
                        &title,
                        &body,
                        severity,
                        Some(&action_url),
                        &facts,
                        relay_actions.as_deref(),
                    )
                    .await
                    {
                        warn!(
                            source_kind,
                            error = %err,
                            "Failed to post Microsoft Teams notification"
                        );
                    }
                });
            }
        }

        // 3. Optionally dispatch Block Kit message to Slack Incoming Webhook without blocking.
        let slack_env = cfg.slack_webhook_url_env.trim();
        if !slack_env.is_empty() {
            if let Some(slack_url) = secrets.get_non_placeholder(slack_env) {
                let relay_actions = if let (Some(ref appr_id), Some(secret)) =
                    (&approval_id, url_signing_secret)
                {
                    match relay::mint_approval_relay_pair(
                        &db,
                        secret,
                        public_base,
                        appr_id,
                        "slack",
                        cfg.relay_token_ttl_secs,
                    ) {
                        Ok(pair) => {
                            Some(vec![("Approve", pair.approve_url), ("Reject", pair.reject_url)])
                        }
                        Err(err) => {
                            warn!(error = %err, "Failed to mint Slack approval relay tokens");
                            None
                        }
                    }
                } else {
                    None
                };

                let title = notification.title.clone();
                let body = notification.body.clone();
                let severity = notification.severity;
                let action_url = notification.action_url.clone();
                let source_kind = notification.source_kind;
                let facts = notification.facts.clone();
                tokio::spawn(async move {
                    if let Err(err) = relay::post_slack_notification(
                        &slack_url,
                        &title,
                        &body,
                        severity,
                        Some(&action_url),
                        &facts,
                        relay_actions.as_deref(),
                    )
                    .await
                    {
                        warn!(
                            source_kind,
                            error = %err,
                            "Failed to post Slack notification"
                        );
                    }
                });
            }
        }

        // 4. Optionally dispatch Telegram Bot API message with interactive inline keyboard.
        let tg_env = cfg.telegram_bot_token_env.trim();
        let tg_chat_id = cfg.telegram_chat_id.trim().to_string();
        if !tg_env.is_empty() && !tg_chat_id.is_empty() {
            if let Some(bot_token) = secrets.get_non_placeholder(tg_env) {
                let callback_buttons = if let (Some(ref appr_id), Some(ref secret)) =
                    (&approval_id, &signing_secret)
                {
                    match relay::mint_telegram_approval_callbacks(
                        &db,
                        secret,
                        appr_id,
                        cfg.relay_token_ttl_secs,
                    ) {
                        Ok(cb) => Some(vec![
                            ("✅ Approve", cb.approve_callback_data),
                            ("❌ Reject", cb.reject_callback_data),
                        ]),
                        Err(err) => {
                            warn!(error = %err, "Failed to mint Telegram approval relay tokens");
                            None
                        }
                    }
                } else {
                    None
                };

                let title = notification.title;
                let body = notification.body;
                let severity = notification.severity;
                let action_url = notification.action_url;
                let source_kind = notification.source_kind;
                let facts = notification.facts;
                tokio::spawn(async move {
                    if let Err(err) = relay::post_telegram_notification(
                        &bot_token,
                        &tg_chat_id,
                        &title,
                        &body,
                        severity,
                        Some(&action_url),
                        &facts,
                        callback_buttons.as_deref(),
                    )
                    .await
                    {
                        warn!(
                            source_kind,
                            error = %err,
                            "Failed to post Telegram notification"
                        );
                    }
                });
            }
        }
    }
}

/// Checks whether notifications should be suppressed based on local `hour` (0..=23),
/// `weekday`, and the configured quiet-hours / `weekdays_only` schedule.
///
/// Supports both normal same-day windows (e.g. `13..15`) and overnight wrap-around
/// windows (e.g. `22..7`).
pub fn is_suppressed_by_schedule(cfg: &NotificationsConfig, hour: u8, weekday: Weekday) -> bool {
    if cfg.weekdays_only && matches!(weekday, Weekday::Sat | Weekday::Sun) {
        return true;
    }

    if let (Some(start), Some(end)) = (cfg.quiet_hours_start, cfg.quiet_hours_end) {
        let start = start % 24;
        let end = end % 24;
        let hour = hour % 24;
        if start == end {
            return false;
        }
        if start < end {
            if hour >= start && hour < end {
                return true;
            }
        } else if hour >= start || hour < end {
            return true;
        }
    }

    false
}

/// Constructs a UI deep-link URL such as `{ui_base_url}/?thread={thread_id}&tab={tab}`.
pub fn build_action_url(
    ui_base_url: &str,
    thread_id: Option<&str>,
    tab: Option<&str>,
) -> String {
    let base = ui_base_url.trim().trim_end_matches('/');
    let thread = thread_id.map(str::trim).filter(|s| !s.is_empty());
    let tab = tab.map(str::trim).filter(|s| !s.is_empty());

    let mut params: Vec<String> = Vec::new();
    if let Some(tid) = thread {
        params.push(format!("thread={tid}"));
    }
    if let Some(t) = tab {
        params.push(format!("tab={t}"));
    }

    if params.is_empty() {
        format!("{base}/")
    } else {
        format!("{base}/?{}", params.join("&"))
    }
}

/// Formats a supported `BusEvent` into a `NotificationMessage` if the corresponding
/// notification flag is enabled in `cfg`. Returns `None` for events that should not
/// produce a notification.
pub fn format_notification(
    cfg: &NotificationsConfig,
    event: &BusEvent,
) -> Option<NotificationMessage> {
    let agent_label = event.agent_id.as_deref().unwrap_or("jarvis");
    let thread_id = event.thread_id.as_deref();
    let run_id = event.run_id.as_deref();

    match event.kind {
        EventKind::ApprovalRequested => {
            if !cfg.notify_on_approval {
                return None;
            }
            let tool_name = event
                .payload
                .pointer("/approval/tool_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let reason = event
                .payload
                .pointer("/approval/reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let fallback_msg = event
                .payload
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let raw_body = match (tool_name, reason) {
                (Some(tool), Some(r)) => format!("Tool `{tool}` requires approval: {r}"),
                (Some(tool), None) => format!("Tool `{tool}` requires approval to continue."),
                (None, Some(r)) => r.to_string(),
                (None, None) => fallback_msg
                    .unwrap_or("An agent action is waiting for your approval.")
                    .to_string(),
            };

            let mut facts = vec![("Agent", agent_label.to_string())];
            if let Some(tool) = tool_name {
                facts.push(("Tool", tool.to_string()));
            }
            if let Some(tid) = thread_id {
                facts.push(("Thread", tid.to_string()));
            }
            if let Some(rid) = run_id {
                facts.push(("Run", rid.to_string()));
            }

            Some(NotificationMessage {
                title: format!("Approval required · {agent_label}"),
                body: truncate_chars(&raw_body, MAX_BODY_CHARS),
                severity: "warning",
                action_url: build_action_url(&cfg.ui_base_url, thread_id, Some("approvals")),
                source_kind: "approval_requested",
                facts,
            })
        }
        EventKind::ClarificationRequested => {
            if !cfg.notify_on_clarification {
                return None;
            }
            let display_agent = event
                .payload
                .pointer("/clarification/agent_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(agent_label);
            let question = event
                .payload
                .pointer("/clarification/question")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("An agent needs your input to continue.");

            let mut facts = vec![("Agent", display_agent.to_string())];
            if let Some(tid) = thread_id {
                facts.push(("Thread", tid.to_string()));
            }
            if let Some(rid) = run_id {
                facts.push(("Run", rid.to_string()));
            }

            Some(NotificationMessage {
                title: format!("Input needed · {display_agent}"),
                body: truncate_chars(question, MAX_BODY_CHARS),
                severity: "info",
                action_url: build_action_url(&cfg.ui_base_url, thread_id, Some("chat")),
                source_kind: "clarification_requested",
                facts,
            })
        }
        EventKind::AgentWaitingForAuth => {
            if !cfg.notify_on_auth_required {
                return None;
            }
            let tool = event
                .payload
                .get("tool")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let raw_body = match tool {
                Some(t) => format!(
                    "Sign-in is required while running `{t}`. Complete authentication in the Browser tab."
                ),
                None => "Browser sign-in is required to resume this agent run.".to_string(),
            };

            let mut facts = vec![("Agent", agent_label.to_string())];
            if let Some(t) = tool {
                facts.push(("Tool", t.to_string()));
            }
            if let Some(tid) = thread_id {
                facts.push(("Thread", tid.to_string()));
            }
            if let Some(rid) = run_id {
                facts.push(("Run", rid.to_string()));
            }

            Some(NotificationMessage {
                title: format!("Sign-in required · {agent_label}"),
                body: truncate_chars(&raw_body, MAX_BODY_CHARS),
                severity: "warning",
                action_url: build_action_url(&cfg.ui_base_url, thread_id, Some("browser")),
                source_kind: "agent_waiting_for_auth",
                facts,
            })
        }
        EventKind::AgentRunFailed => {
            if !cfg.notify_on_failure {
                return None;
            }
            let err_msg = event
                .payload
                .get("error")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("An agent run failed unexpectedly.");

            let mut facts = vec![("Agent", agent_label.to_string())];
            if let Some(tid) = thread_id {
                facts.push(("Thread", tid.to_string()));
            }
            if let Some(rid) = run_id {
                facts.push(("Run", rid.to_string()));
            }

            Some(NotificationMessage {
                title: format!("Run failed · {agent_label}"),
                body: truncate_chars(err_msg, MAX_BODY_CHARS),
                severity: "error",
                action_url: build_action_url(&cfg.ui_base_url, thread_id, Some("chat")),
                source_kind: "agent_run_failed",
                facts,
            })
        }
        EventKind::MissionBudgetExceeded => {
            if !cfg.notify_on_mission_budget_paused {
                return None;
            }
            let mission_id = event
                .mission_id
                .as_deref()
                .or_else(|| event.payload.get("mission_id").and_then(|v| v.as_str()))
                .or_else(|| event.payload.pointer("/mission/id").and_then(|v| v.as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mission_title = event
                .payload
                .pointer("/mission/title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Mission");
            let pause_reason = event
                .payload
                .pointer("/mission/pause_reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let dimension = event
                .payload
                .pointer("/breach/dimension")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let observed = event
                .payload
                .pointer("/breach/observed")
                .and_then(|v| v.as_f64());
            let limit = event
                .payload
                .pointer("/breach/limit")
                .and_then(|v| v.as_f64());

            let raw_body = if let Some(reason) = pause_reason {
                reason.to_string()
            } else if let (Some(dim), Some(obs), Some(lim)) = (dimension, observed, limit) {
                format!(
                    "Mission `{mission_title}` paused after exceeding {dim} budget ({obs:.0} / {lim:.0})."
                )
            } else {
                format!("Mission `{mission_title}` paused because its budget cap was exceeded.")
            };

            let mut facts = vec![
                ("Agent", agent_label.to_string()),
                ("Mission", mission_title.to_string()),
            ];
            if let Some(mid) = mission_id {
                facts.push(("Mission ID", mid.to_string()));
            }
            if let Some(dim) = dimension {
                facts.push(("Budget Cap", dim.to_string()));
            }

            let action_url = match mission_id {
                Some(mid) => format!(
                    "{}/?mission={mid}&tab=missions",
                    cfg.ui_base_url.trim().trim_end_matches('/')
                ),
                None => build_action_url(&cfg.ui_base_url, thread_id, Some("missions")),
            };

            Some(NotificationMessage {
                title: format!("Mission paused (budget) · {mission_title}"),
                body: truncate_chars(&raw_body, MAX_BODY_CHARS),
                severity: "warning",
                action_url,
                source_kind: "mission_budget_exceeded",
                facts,
            })
        }
        EventKind::MissionUpdated => {
            if !cfg.notify_on_mission_completed {
                return None;
            }
            let to_status = event
                .payload
                .get("to_status")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    event
                        .payload
                        .pointer("/mission/status")
                        .and_then(|v| v.as_str())
                })
                .map(|s| s.trim().to_ascii_lowercase());
            if to_status.as_deref() != Some("completed") {
                return None;
            }
            let from_status = event
                .payload
                .get("from_status")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            if from_status.as_deref() == Some("completed") {
                return None;
            }

            let mission_id = event
                .mission_id
                .as_deref()
                .or_else(|| event.payload.pointer("/mission/id").and_then(|v| v.as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mission_title = event
                .payload
                .pointer("/mission/title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Mission");
            let summary = event
                .payload
                .pointer("/mission/summary")
                .and_then(|v| v.as_str())
                .or_else(|| event.payload.get("reason").and_then(|v| v.as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Mission completed successfully.");

            let mut facts = vec![
                ("Agent", agent_label.to_string()),
                ("Mission", mission_title.to_string()),
            ];
            if let Some(mid) = mission_id {
                facts.push(("Mission ID", mid.to_string()));
            }

            let action_url = match mission_id {
                Some(mid) => format!(
                    "{}/?mission={mid}&tab=missions",
                    cfg.ui_base_url.trim().trim_end_matches('/')
                ),
                None => build_action_url(&cfg.ui_base_url, thread_id, Some("missions")),
            };

            Some(NotificationMessage {
                title: format!("Mission completed · {mission_title}"),
                body: truncate_chars(summary, MAX_BODY_CHARS),
                severity: "success",
                action_url,
                source_kind: "mission_completed",
                facts,
            })
        }
        _ => None,
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut iter = text.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jarvis_core::CorrelationContext;

    #[test]
    fn quiet_hours_normal_range() {
        let cfg = NotificationsConfig {
            quiet_hours_start: Some(13),
            quiet_hours_end: Some(15),
            weekdays_only: false,
            ..NotificationsConfig::default()
        };

        assert!(!is_suppressed_by_schedule(&cfg, 12, Weekday::Wed));
        assert!(is_suppressed_by_schedule(&cfg, 13, Weekday::Wed));
        assert!(is_suppressed_by_schedule(&cfg, 14, Weekday::Wed));
        assert!(!is_suppressed_by_schedule(&cfg, 15, Weekday::Wed));
    }

    #[test]
    fn quiet_hours_overnight_wrap() {
        let cfg = NotificationsConfig {
            quiet_hours_start: Some(22),
            quiet_hours_end: Some(7),
            weekdays_only: false,
            ..NotificationsConfig::default()
        };

        assert!(!is_suppressed_by_schedule(&cfg, 21, Weekday::Tue));
        assert!(is_suppressed_by_schedule(&cfg, 22, Weekday::Tue));
        assert!(is_suppressed_by_schedule(&cfg, 23, Weekday::Tue));
        assert!(is_suppressed_by_schedule(&cfg, 0, Weekday::Wed));
        assert!(is_suppressed_by_schedule(&cfg, 6, Weekday::Wed));
        assert!(!is_suppressed_by_schedule(&cfg, 7, Weekday::Wed));
        assert!(!is_suppressed_by_schedule(&cfg, 12, Weekday::Wed));
    }

    #[test]
    fn quiet_hours_equal_bounds_does_not_suppress() {
        let cfg = NotificationsConfig {
            quiet_hours_start: Some(9),
            quiet_hours_end: Some(9),
            weekdays_only: false,
            ..NotificationsConfig::default()
        };
        assert!(!is_suppressed_by_schedule(&cfg, 9, Weekday::Mon));
    }

    #[test]
    fn weekdays_only_suppresses_saturday_and_sunday() {
        let cfg = NotificationsConfig {
            quiet_hours_start: None,
            quiet_hours_end: None,
            weekdays_only: true,
            ..NotificationsConfig::default()
        };

        assert!(!is_suppressed_by_schedule(&cfg, 10, Weekday::Mon));
        assert!(!is_suppressed_by_schedule(&cfg, 10, Weekday::Fri));
        assert!(is_suppressed_by_schedule(&cfg, 10, Weekday::Sat));
        assert!(is_suppressed_by_schedule(&cfg, 10, Weekday::Sun));
    }

    #[test]
    fn dedup_cache_suppresses_within_window_and_allows_after() {
        let mut cache = DedupCache::new(60);
        let t0 = Instant::now();
        let key = DedupKey {
            kind: "agent_run_failed",
            agent_id: Some("pr-reviewer".to_string()),
            thread_id: Some("t-1".to_string()),
            run_id: Some("r-1".to_string()),
        };

        // First event passes
        assert!(cache.check_and_record(key.clone(), t0));
        // Duplicate within 60s window is suppressed
        assert!(!cache.check_and_record(key.clone(), t0 + Duration::from_secs(30)));
        // Different run_id is allowed
        let other_run = DedupKey {
            run_id: Some("r-2".to_string()),
            ..key.clone()
        };
        assert!(cache.check_and_record(other_run, t0 + Duration::from_secs(30)));
        // Original key allowed again once window expires
        assert!(cache.check_and_record(key, t0 + Duration::from_secs(60)));
    }

    #[test]
    fn dedup_cache_zero_window_disables_dedup() {
        let mut cache = DedupCache::new(0);
        let t0 = Instant::now();
        let key = DedupKey {
            kind: "agent_waiting_for_auth",
            agent_id: Some("timesheet".to_string()),
            thread_id: Some("t-1".to_string()),
            run_id: Some("r-1".to_string()),
        };
        assert!(cache.check_and_record(key.clone(), t0));
        assert!(cache.check_and_record(key, t0));
    }

    #[test]
    fn build_action_url_formats_deep_links_cleanly() {
        assert_eq!(
            build_action_url("http://127.0.0.1:5173/", Some("thread-42"), Some("approvals")),
            "http://127.0.0.1:5173/?thread=thread-42&tab=approvals"
        );
        assert_eq!(
            build_action_url("http://127.0.0.1:5173", Some("thread-42"), Some("browser")),
            "http://127.0.0.1:5173/?thread=thread-42&tab=browser"
        );
        assert_eq!(
            build_action_url("http://127.0.0.1:5173", None, Some("approvals")),
            "http://127.0.0.1:5173/?tab=approvals"
        );
        assert_eq!(
            build_action_url("http://127.0.0.1:5173/", None, None),
            "http://127.0.0.1:5173/"
        );
    }

    #[test]
    fn format_notification_covers_all_supported_events_and_toggles() {
        let cfg = NotificationsConfig {
            ui_base_url: "http://127.0.0.1:5173".to_string(),
            ..NotificationsConfig::default()
        };

        let approval_evt = BusEvent::new(
            "approval.requested.ops",
            EventKind::ApprovalRequested,
            Some("ops".to_string()),
            Some("t-1".to_string()),
            Some("r-1".to_string()),
            CorrelationContext::root(),
            json!({
                "approval": {
                    "tool_name": "teams_post_message",
                    "reason": "Requires human sign-off"
                }
            }),
        );
        let msg = format_notification(&cfg, &approval_evt).expect("approval notification");
        assert_eq!(msg.source_kind, "approval_requested");
        assert_eq!(msg.severity, "warning");
        assert_eq!(msg.title, "Approval required · ops");
        assert!(msg.body.contains("teams_post_message"));
        assert!(msg.body.contains("Requires human sign-off"));
        assert_eq!(
            msg.action_url,
            "http://127.0.0.1:5173/?thread=t-1&tab=approvals"
        );

        let auth_evt = BusEvent::new(
            "agent.timesheet.waiting_auth",
            EventKind::AgentWaitingForAuth,
            Some("timesheet".to_string()),
            Some("t-2".to_string()),
            Some("r-2".to_string()),
            CorrelationContext::root(),
            json!({ "tool": "playwright_check_page" }),
        );
        let auth_msg = format_notification(&cfg, &auth_evt).expect("auth notification");
        assert_eq!(auth_msg.source_kind, "agent_waiting_for_auth");
        assert_eq!(auth_msg.severity, "warning");
        assert_eq!(
            auth_msg.action_url,
            "http://127.0.0.1:5173/?thread=t-2&tab=browser"
        );

        let clar_evt = BusEvent::new(
            "clarification.requested.jarvis",
            EventKind::ClarificationRequested,
            Some("jarvis".to_string()),
            Some("t-3".to_string()),
            Some("r-3".to_string()),
            CorrelationContext::root(),
            json!({
                "clarification": {
                    "agent_name": "Jarvis",
                    "question": "Which environment should I deploy to?"
                }
            }),
        );
        let clar_msg = format_notification(&cfg, &clar_evt).expect("clarification notification");
        assert_eq!(clar_msg.source_kind, "clarification_requested");
        assert_eq!(clar_msg.severity, "info");
        assert_eq!(clar_msg.title, "Input needed · Jarvis");
        assert_eq!(clar_msg.body, "Which environment should I deploy to?");
        assert_eq!(
            clar_msg.action_url,
            "http://127.0.0.1:5173/?thread=t-3&tab=chat"
        );

        let fail_evt = BusEvent::new(
            "agent.ci.failed",
            EventKind::AgentRunFailed,
            Some("ci".to_string()),
            Some("t-4".to_string()),
            Some("r-4".to_string()),
            CorrelationContext::root(),
            json!({ "error": "upstream timeout" }),
        );
        let fail_msg = format_notification(&cfg, &fail_evt).expect("failure notification");
        assert_eq!(fail_msg.source_kind, "agent_run_failed");
        assert_eq!(fail_msg.severity, "error");
        assert_eq!(fail_msg.body, "upstream timeout");

        // Respect per-event toggle
        let mut muted = cfg.clone();
        muted.notify_on_failure = false;
        assert!(format_notification(&muted, &fail_evt).is_none());

        // Ignore unrelated events (and NotificationDispatched to avoid recursion)
        let dispatched_evt = BusEvent::new(
            "notification.dispatched",
            EventKind::NotificationDispatched,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({}),
        );
        assert!(format_notification(&cfg, &dispatched_evt).is_none());

        // MissionBudgetExceeded enabled by default
        let budget_evt = BusEvent::new(
            "mission.m-42.budget.exceeded",
            EventKind::MissionBudgetExceeded,
            Some("jarvis".to_string()),
            Some("t-42".to_string()),
            None,
            CorrelationContext::root(),
            json!({
                "mission_id": "m-42",
                "breach": { "dimension": "tokens", "observed": 520000, "limit": 500000 },
                "mission": {
                    "id": "m-42",
                    "title": "Nightly Security Audit",
                    "pause_reason": "Token budget exceeded (520000 / 500000)"
                }
            }),
        )
        .with_mission_id(Some("m-42".to_string()));
        let budget_msg = format_notification(&cfg, &budget_evt).expect("budget notification");
        assert_eq!(budget_msg.source_kind, "mission_budget_exceeded");
        assert_eq!(budget_msg.severity, "warning");
        assert!(budget_msg.title.contains("Nightly Security Audit"));
        assert!(budget_msg.body.contains("Token budget exceeded"));
        assert_eq!(
            budget_msg.action_url,
            "http://127.0.0.1:5173/?mission=m-42&tab=missions"
        );

        // MissionUpdated completion is opt-in (default false)
        let completed_evt = BusEvent::new(
            "mission.m-42.updated",
            EventKind::MissionUpdated,
            Some("jarvis".to_string()),
            Some("t-42".to_string()),
            None,
            CorrelationContext::root(),
            json!({
                "from_status": "running",
                "to_status": "completed",
                "mission": {
                    "id": "m-42",
                    "title": "Nightly Security Audit",
                    "status": "completed",
                    "summary": "All 12 repos scanned cleanly."
                }
            }),
        )
        .with_mission_id(Some("m-42".to_string()));
        assert!(format_notification(&cfg, &completed_evt).is_none());

        let mut with_completion = cfg.clone();
        with_completion.notify_on_mission_completed = true;
        let done_msg =
            format_notification(&with_completion, &completed_evt).expect("completion notification");
        assert_eq!(done_msg.source_kind, "mission_completed");
        assert_eq!(done_msg.severity, "success");
        assert_eq!(done_msg.title, "Mission completed · Nightly Security Audit");
        assert_eq!(done_msg.body, "All 12 repos scanned cleanly.");

        // Non-completion MissionUpdated transitions do not notify
        let running_evt = BusEvent::new(
            "mission.m-42.updated",
            EventKind::MissionUpdated,
            Some("jarvis".to_string()),
            None,
            None,
            CorrelationContext::root(),
            json!({
                "from_status": "queued",
                "to_status": "running",
                "mission": { "id": "m-42", "title": "Nightly Security Audit", "status": "running" }
            }),
        );
        assert!(format_notification(&with_completion, &running_evt).is_none());
    }
}
