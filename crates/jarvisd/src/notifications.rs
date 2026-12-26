use crate::bus::EventBus;
use crate::policy::{relay, PolicyEngine};
use crate::relay_transport;
use crate::secrets::SecretStore;
use crate::teams_webhook;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, Local, Timelike, Utc, Weekday};
pub use jarvis_core::build_action_url;
use jarvis_core::{BusEvent, EventKind, NotificationsConfig};
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};

const MAX_BODY_CHARS: usize = 500;
const SEEN_EVENT_CACHE_CAPACITY: usize = 512;
const LAG_CATCHUP_BATCH_SIZE: usize = 256;
const NOTIFICATION_CONSUMER_ID: &str = "notification_router";
const CRASH_REPLAY_MAX_AGE_SECS: i64 = 3600;
const ALERT_MAX_ATTEMPTS: usize = 3;
const ALERT_RETRY_BACKOFFS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(4),
    Duration::from_secs(15),
];

static DELIVERY_OK: AtomicU64 = AtomicU64::new(0);
static DELIVERY_FAILED: AtomicU64 = AtomicU64::new(0);

/// Returns cumulative `(delivery_ok, delivery_failed)` external alert delivery counters.
#[allow(dead_code)]
pub fn delivery_counters() -> (u64, u64) {
    (
        DELIVERY_OK.load(Ordering::Relaxed),
        DELIVERY_FAILED.load(Ordering::Relaxed),
    )
}

/// Alias returning cumulative `(delivery_ok, delivery_failed)` alert delivery metrics.
#[allow(dead_code)]
pub fn notification_delivery_metrics() -> (u64, u64) {
    delivery_counters()
}

/// Bounded exponential-backoff retry helper for outbound notification channels (Teams/Slack/Telegram).
/// Retries up to `max_attempts` times using `backoffs`, incrementing `DELIVERY_OK` on success
/// or `DELIVERY_FAILED` when all attempts fail.
async fn dispatch_with_retry<T, F, Fut>(
    channel: &'static str,
    source_kind: &'static str,
    max_attempts: usize,
    backoffs: &[Duration],
    mut op: F,
) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    let attempts = max_attempts.max(1);
    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 1..=attempts {
        match op().await {
            Ok(val) => {
                DELIVERY_OK.fetch_add(1, Ordering::Relaxed);
                return Ok(val);
            }
            Err(err) => {
                if attempt < attempts {
                    let delay = backoffs
                        .get(attempt - 1)
                        .copied()
                        .or_else(|| backoffs.last().copied())
                        .unwrap_or_default();
                    warn!(
                        channel,
                        source_kind,
                        attempt,
                        max_attempts = attempts,
                        retry_in_ms = delay.as_millis() as u64,
                        error = %err,
                        "Outbound notification delivery failed; retrying"
                    );
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
                last_err = Some(err);
            }
        }
    }

    DELIVERY_FAILED.fetch_add(1, Ordering::Relaxed);
    let err = last_err.unwrap_or_else(|| anyhow::anyhow!("notification delivery failed"));
    warn!(
        channel,
        source_kind,
        attempts,
        error = %err,
        "Outbound notification delivery failed after all retry attempts"
    );
    Err(err)
}

/// Bounded FIFO set tracking recently handled event IDs as a fallback when an event
/// carries `seq: None` so lag catch-up never double-dispatches an already-seen event.
#[derive(Debug, Default)]
struct SeenEventIds {
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl SeenEventIds {
    fn record(&mut self, id: &str) -> bool {
        if self.set.contains(id) {
            return false;
        }
        let owned = id.to_string();
        self.set.insert(owned.clone());
        self.order.push_back(owned);
        while self.order.len() > SEEN_EVENT_CACHE_CAPACITY {
            if let Some(evicted) = self.order.pop_front() {
                self.set.remove(&evicted);
            }
        }
        true
    }
}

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

    /// Returns `true` if `key` was already dispatched within `window_secs` and should be
    /// suppressed as a duplicate; otherwise records `now` and returns `false`.
    pub fn should_suppress(&mut self, key: &DedupKey, window_secs: u64) -> bool {
        self.should_suppress_at(key, window_secs, Instant::now())
    }

    pub fn should_suppress_at(&mut self, key: &DedupKey, window_secs: u64, now: Instant) -> bool {
        !self.check_and_record_with_window(key.clone(), Duration::from_secs(window_secs), now)
    }

    /// Returns `true` if the notification should be dispatched (not seen within
    /// the deduplication window), recording `now` for the key.
    /// Returns `false` if it should be suppressed as a duplicate.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn check_and_record(&mut self, key: DedupKey, now: Instant) -> bool {
        self.check_and_record_with_window(key, self.window, now)
    }

    pub fn check_and_record_with_window(
        &mut self,
        key: DedupKey,
        window: Duration,
        now: Instant,
    ) -> bool {
        if window.is_zero() {
            return true;
        }

        if self.seen.len() > 256 {
            self.seen
                .retain(|_, ts| now.saturating_duration_since(*ts) < window);
        }

        if let Some(last_seen) = self.seen.get(&key) {
            if now.saturating_duration_since(*last_seen) < window {
                return false;
            }
        }

        self.seen.insert(key, now);
        true
    }
}

/// Subscribes to the durable `EventBus` channel (with persistent SQLite cursor + lag catch-up)
/// and routes high-signal human-in-the-loop events (approvals, clarifications, SSO auth waits,
/// browser handoffs, task reminders, run failures, mission alerts) to the desktop UI
/// (as ephemeral `NotificationDispatched` events) and external channels (Teams, Slack, Telegram).
pub struct NotificationRouter;

impl NotificationRouter {
    pub fn spawn(
        cfg: Arc<RwLock<NotificationsConfig>>,
        bus: Arc<EventBus>,
        secrets: Arc<SecretStore>,
        policy: Arc<dyn PolicyEngine>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let initial = cfg
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // Subscribe BEFORE loading/seeding the persistent cursor so no event committed
        // in between can be missed.
        let mut rx = bus.subscribe_durable();
        let db = bus.db();
        let saved_cursor = db
            .get_event_consumer_cursor(NOTIFICATION_CONSUMER_ID)
            .ok()
            .flatten();
        let (initial_seq, should_replay) = match saved_cursor {
            Some(seq) => (seq, true),
            None => {
                let latest = db.latest_event_seq().unwrap_or(0);
                if let Err(err) = db.upsert_event_consumer_cursor(NOTIFICATION_CONSUMER_ID, latest) {
                    warn!(
                        %err,
                        latest,
                        "Failed to seed initial NotificationRouter event consumer cursor"
                    );
                }
                (latest, false)
            }
        };
        info!(
            enabled = initial.enabled,
            initial_seq,
            replaying_from_cursor = should_replay,
            teams_env = %initial.teams_webhook_url_env,
            dedup_window_secs = initial.dedup_window_secs,
            weekdays_only = initial.weekdays_only,
            quiet_start = ?initial.quiet_hours_start,
            quiet_end = ?initial.quiet_hours_end,
            "NotificationRouter started"
        );

        tokio::spawn(async move {
            let mut dedup = DedupCache::new(initial.dedup_window_secs);
            let mut seen_ids = SeenEventIds::default();
            let mut last_seq: i64 = initial_seq;

            if should_replay {
                Self::replay_after_cursor(
                    &cfg,
                    &bus,
                    &secrets,
                    &policy,
                    &mut dedup,
                    &mut seen_ids,
                    &mut last_seq,
                    &shutdown_rx,
                    true,
                );
            }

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
                                if event.seq.is_some_and(|s| s <= last_seq) {
                                    continue;
                                }
                                if event.seq.is_none() && !seen_ids.record(&event.id) {
                                    continue;
                                }
                                let snapshot = cfg
                                    .read()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .clone();
                                if snapshot.enabled {
                                    Self::handle_event(
                                        &snapshot,
                                        &bus,
                                        &secrets,
                                        &policy,
                                        &mut dedup,
                                        &event,
                                    );
                                }
                                if let Some(seq) = event.seq {
                                    last_seq = seq;
                                    if let Err(err) = bus
                                        .db()
                                        .upsert_event_consumer_cursor(NOTIFICATION_CONSUMER_ID, last_seq)
                                    {
                                        warn!(
                                            %err,
                                            last_seq,
                                            "Failed to persist NotificationRouter event consumer cursor"
                                        );
                                    }
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                warn!(
                                    skipped,
                                    last_seq,
                                    "NotificationRouter lagged behind durable EventBus; catching up forward from SQLite"
                                );
                                Self::replay_after_cursor(
                                    &cfg,
                                    &bus,
                                    &secrets,
                                    &policy,
                                    &mut dedup,
                                    &mut seen_ids,
                                    &mut last_seq,
                                    &shutdown_rx,
                                    false,
                                );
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

    #[allow(clippy::too_many_arguments)]
    fn replay_after_cursor(
        cfg: &Arc<RwLock<NotificationsConfig>>,
        bus: &Arc<EventBus>,
        secrets: &Arc<SecretStore>,
        policy: &Arc<dyn PolicyEngine>,
        dedup: &mut DedupCache,
        seen_ids: &mut SeenEventIds,
        last_seq: &mut i64,
        shutdown_rx: &watch::Receiver<bool>,
        skip_stale_alerts: bool,
    ) {
        let stale_cutoff = Utc::now() - ChronoDuration::seconds(CRASH_REPLAY_MAX_AGE_SECS);
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            match bus
                .db()
                .list_events_after_seq(*last_seq, LAG_CATCHUP_BATCH_SIZE)
            {
                Ok(batch) => {
                    let count = batch.len();
                    if count == 0 {
                        break;
                    }
                    let prev_seq = *last_seq;
                    let snapshot = cfg
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    for event in batch {
                        if event.seq.is_some_and(|s| s <= *last_seq) {
                            continue;
                        }
                        if event.seq.is_none() && !seen_ids.record(&event.id) {
                            continue;
                        }
                        let is_stale = skip_stale_alerts && event.created_at < stale_cutoff;
                        if is_stale {
                            debug!(
                                event_id = %event.id,
                                seq = ?event.seq,
                                created_at = %event.created_at,
                                "Skipping stale event during NotificationRouter crash replay"
                            );
                        } else if snapshot.enabled {
                            Self::handle_event(
                                &snapshot,
                                bus,
                                secrets,
                                policy,
                                dedup,
                                &event,
                            );
                        }
                        if let Some(seq) = event.seq {
                            *last_seq = seq;
                        }
                    }
                    if *last_seq > prev_seq {
                        if let Err(err) = bus
                            .db()
                            .upsert_event_consumer_cursor(NOTIFICATION_CONSUMER_ID, *last_seq)
                        {
                            warn!(
                                %err,
                                last_seq = *last_seq,
                                "Failed to persist NotificationRouter cursor during replay"
                            );
                        }
                    }
                    if count < LAG_CATCHUP_BATCH_SIZE || *last_seq <= prev_seq {
                        break;
                    }
                }
                Err(err) => {
                    warn!(
                        %err,
                        last_seq = *last_seq,
                        "Failed to replay NotificationRouter events from SQLite"
                    );
                    break;
                }
            }
        }
    }

    fn handle_event(
        cfg: &NotificationsConfig,
        bus: &Arc<EventBus>,
        secrets: &Arc<SecretStore>,
        policy: &Arc<dyn PolicyEngine>,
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

        let clarification_id = if event.kind == EventKind::ClarificationRequested {
            event
                .payload
                .pointer("/clarification/id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };

        let task_id = if event.kind == EventKind::TaskReminderDue {
            event
                .payload
                .pointer("/task/id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };

        let dedup_run_or_entity = approval_id
            .clone()
            .or_else(|| clarification_id.clone())
            .or_else(|| task_id.clone())
            .or_else(|| event.run_id.clone())
            .or_else(|| event.mission_id.clone());

        let dedup_key = DedupKey {
            kind: notification.source_kind,
            agent_id: event.agent_id.clone(),
            thread_id: event.thread_id.clone(),
            run_id: dedup_run_or_entity,
        };
        if dedup.should_suppress(&dedup_key, cfg.dedup_window_secs) {
            debug!(
                source_kind = notification.source_kind,
                agent_id = ?event.agent_id,
                thread_id = ?event.thread_id,
                run_id = ?event.run_id,
                dedup_window_secs = cfg.dedup_window_secs,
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
        let should_mint_url_relay =
            cfg.relay_enabled && !public_base.is_empty() && is_approval_event;
        // Telegram uses compact inline `callback_data` delivered via outbound Long-Polling
        // (or webhook when configured), so it works with zero public URL!
        let should_mint_telegram_relay = cfg.relay_enabled && is_approval_event;
        let signing_secret = if should_mint_url_relay || should_mint_telegram_relay {
            Some(policy.resolve_relay_signing_secret(secrets, &cfg.relay_signing_secret_env))
        } else {
            None
        };
        let url_signing_secret = if should_mint_url_relay {
            signing_secret.as_ref()
        } else {
            None
        };
        let db = bus.db();

        // For task reminders, honor the per-task `notify_teams` opt-in flag.
        let teams_allowed_for_event = if event.kind == EventKind::TaskReminderDue {
            event
                .payload
                .pointer("/task/notify_teams")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        } else {
            true
        };

        // 2. Optionally dispatch an Adaptive Card to Microsoft Teams without blocking.
        let teams_env = if cfg.teams_webhook_url_env.trim().is_empty()
            && event.kind == EventKind::TaskReminderDue
        {
            "TEAMS_WEBHOOK_URL"
        } else {
            cfg.teams_webhook_url_env.trim()
        };
        if teams_allowed_for_event && !teams_env.is_empty() {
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
                    let _ = dispatch_with_retry(
                        "teams",
                        source_kind,
                        ALERT_MAX_ATTEMPTS,
                        &ALERT_RETRY_BACKOFFS,
                        || {
                            teams_webhook::post_teams_notification_with_relay_actions(
                                &webhook_url,
                                &title,
                                &body,
                                severity,
                                Some(&action_url),
                                &facts,
                                relay_actions.as_deref(),
                            )
                        },
                    )
                    .await;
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
                    let _ = dispatch_with_retry(
                        "slack",
                        source_kind,
                        ALERT_MAX_ATTEMPTS,
                        &ALERT_RETRY_BACKOFFS,
                        || {
                            relay_transport::post_slack_notification(
                                &slack_url,
                                &title,
                                &body,
                                severity,
                                Some(&action_url),
                                &facts,
                                relay_actions.as_deref(),
                            )
                        },
                    )
                    .await;
                });
            }
        }

        // 4. Optionally dispatch Telegram Bot API message with interactive inline keyboard.
        let tg_env = cfg.telegram_bot_token_env.trim();
        let tg_chat_id = cfg.telegram_chat_id.trim().to_string();
        if !tg_env.is_empty() && !tg_chat_id.is_empty() {
            if let Some(bot_token) = secrets.get_non_placeholder(tg_env) {
                // 4a. Structured 1-tap clarification choices when relay is enabled and options exist.
                if event.kind == EventKind::ClarificationRequested && cfg.relay_enabled {
                    let options: Vec<String> = event
                        .payload
                        .pointer("/clarification/options")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|item| item.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();

                    if let (Some(cl_id), true) = (clarification_id.clone(), !options.is_empty()) {
                        let tg_agent = event
                            .payload
                            .pointer("/clarification/agent_name")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .or(event.agent_id.as_deref())
                            .unwrap_or("Jarvis")
                            .to_string();
                        let tg_question = event
                            .payload
                            .pointer("/clarification/question")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&notification.body)
                            .to_string();
                        let tg_context = event
                            .payload
                            .pointer("/clarification/context")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let recommended_index = event
                            .payload
                            .get("recommended_index")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as usize);
                        let action_url = notification.action_url;
                        let source_kind = notification.source_kind;
                        tokio::spawn(async move {
                            let _ = dispatch_with_retry(
                                "telegram",
                                source_kind,
                                ALERT_MAX_ATTEMPTS,
                                &ALERT_RETRY_BACKOFFS,
                                || {
                                    relay_transport::post_telegram_clarification_choices(
                                        &bot_token,
                                        &tg_chat_id,
                                        &tg_agent,
                                        &tg_question,
                                        tg_context.as_deref(),
                                        &options,
                                        recommended_index,
                                        &cl_id,
                                        Some(&action_url),
                                    )
                                },
                            )
                            .await;
                        });
                        return;
                    }
                }

                // 4b. Concise browser handoff alert when relay is enabled.
                if is_browser_handoff_event(event) && cfg.relay_enabled {
                    let reason = event
                        .payload
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&notification.body)
                        .to_string();
                    let handoff_url = event
                        .payload
                        .get("url")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let agent_name = event
                        .payload
                        .get("agent_name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or(event.agent_id.as_deref())
                        .map(str::to_string);
                    let action_url = notification.action_url;
                    let source_kind = notification.source_kind;
                    tokio::spawn(async move {
                        let _ = dispatch_with_retry(
                            "telegram",
                            source_kind,
                            ALERT_MAX_ATTEMPTS,
                            &ALERT_RETRY_BACKOFFS,
                            || {
                                relay_transport::post_telegram_browser_handoff_alert(
                                    &bot_token,
                                    &tg_chat_id,
                                    &reason,
                                    handoff_url.as_deref(),
                                    agent_name.as_deref(),
                                    Some(&action_url),
                                )
                            },
                        )
                        .await;
                    });
                    return;
                }

                // 4c. Standard Telegram notification (with Approve/Reject callback buttons if applicable).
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
                    let _ = dispatch_with_retry(
                        "telegram",
                        source_kind,
                        ALERT_MAX_ATTEMPTS,
                        &ALERT_RETRY_BACKOFFS,
                        || {
                            relay_transport::post_telegram_notification(
                                &bot_token,
                                &tg_chat_id,
                                &title,
                                &body,
                                severity,
                                Some(&action_url),
                                &facts,
                                callback_buttons.as_deref(),
                            )
                        },
                    )
                    .await;
                });
            }
        }
    }
}

fn is_browser_handoff_event(event: &BusEvent) -> bool {
    event.kind == EventKind::BrowserHandoffRequested
        || (event.kind == EventKind::CustomTopic && event.topic == "browser.handoff_requested")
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

            let action_thread = event
                .payload
                .pointer("/clarification/parent_thread_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(thread_id);

            Some(NotificationMessage {
                title: format!("Input needed · {display_agent}"),
                body: truncate_chars(question, MAX_BODY_CHARS),
                severity: "info",
                action_url: build_action_url(&cfg.ui_base_url, action_thread, Some("chat")),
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
        EventKind::TaskReminderDue => {
            let task_title = event
                .payload
                .pointer("/task/title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    event
                        .payload
                        .get("message")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("Task Reminder");
            let notes = event
                .payload
                .pointer("/task/notes")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let summary = match notes {
                Some(n) => n.to_string(),
                None => format!("Your task \"{task_title}\" is due."),
            };
            let priority = event
                .payload
                .pointer("/task/priority")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("medium");
            let severity = match priority.to_ascii_lowercase().as_str() {
                "urgent" | "high" => "warning",
                _ => "info",
            };

            let mut facts = vec![("Priority", priority.to_ascii_uppercase())];
            if let Some(due_raw) = event
                .payload
                .pointer("/task/due_at")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let due_display = DateTime::parse_from_rfc3339(due_raw)
                    .map(|dt| {
                        dt.with_timezone(&Local)
                            .format("%Y-%m-%d %H:%M %Z")
                            .to_string()
                    })
                    .unwrap_or_else(|_| due_raw.to_string());
                facts.push(("Due", due_display));
            }
            if let Some(project) = event
                .payload
                .pointer("/task/project")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                facts.push(("Project", project.to_string()));
            }

            let source_thread = thread_id.or_else(|| {
                event
                    .payload
                    .pointer("/task/source_thread_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });

            Some(NotificationMessage {
                title: format!("Task Reminder: {task_title}"),
                body: truncate_chars(&summary, MAX_BODY_CHARS),
                severity,
                action_url: build_action_url(&cfg.ui_base_url, source_thread, Some("today")),
                source_kind: "task_reminder_due",
                facts,
            })
        }
        EventKind::BrowserHandoffRequested
        | EventKind::CustomTopic
            if is_browser_handoff_event(event) =>
        {
            if !cfg.notify_on_auth_required {
                return None;
            }
            let display_agent = event
                .payload
                .get("agent_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(agent_label);
            let reason = event
                .payload
                .get("reason")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Browser automation paused and requires your input.");
            let handoff_url = event
                .payload
                .get("url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let mut facts = vec![("Agent", display_agent.to_string())];
            if let Some(u) = handoff_url {
                facts.push(("URL", u.to_string()));
            }
            if let Some(tid) = thread_id {
                facts.push(("Thread", tid.to_string()));
            }
            if let Some(rid) = run_id {
                facts.push(("Run", rid.to_string()));
            }

            Some(NotificationMessage {
                title: format!("Browser input needed · {display_agent}"),
                body: truncate_chars(reason, MAX_BODY_CHARS),
                severity: "warning",
                action_url: build_action_url(&cfg.ui_base_url, thread_id, Some("browser")),
                source_kind: "browser_handoff_requested",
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

    #[test]
    fn format_notification_handles_task_reminder_and_browser_handoff() {
        let cfg = NotificationsConfig {
            ui_base_url: "http://127.0.0.1:5173".to_string(),
            ..NotificationsConfig::default()
        };

        // 1. TaskReminderDue (urgent -> warning, tab=today, facts include Priority & Project)
        let reminder_evt = BusEvent::new(
            "task.task-9.reminder",
            EventKind::TaskReminderDue,
            None,
            Some("t-9".to_string()),
            None,
            CorrelationContext::root(),
            json!({
                "task": {
                    "id": "task-9",
                    "title": "Submit quarterly report",
                    "notes": "Include Q4 metrics summary.",
                    "priority": "urgent",
                    "project": "Finance",
                    "notify_teams": true
                },
                "message": "Reminder: Submit quarterly report"
            }),
        );
        let rem_msg = format_notification(&cfg, &reminder_evt).expect("reminder notification");
        assert_eq!(rem_msg.source_kind, "task_reminder_due");
        assert_eq!(rem_msg.severity, "warning");
        assert_eq!(rem_msg.title, "Task Reminder: Submit quarterly report");
        assert_eq!(rem_msg.body, "Include Q4 metrics summary.");
        assert_eq!(
            rem_msg.action_url,
            "http://127.0.0.1:5173/?thread=t-9&tab=today"
        );
        assert!(rem_msg
            .facts
            .iter()
            .any(|(k, v)| *k == "Priority" && v == "URGENT"));
        assert!(rem_msg
            .facts
            .iter()
            .any(|(k, v)| *k == "Project" && v == "Finance"));

        // 2. BrowserHandoffRequested (typed EventKind + tab=browser + toggleable via notify_on_auth_required)
        let handoff_evt = BusEvent::new(
            "browser.handoff_requested",
            EventKind::BrowserHandoffRequested,
            Some("timesheet".to_string()),
            Some("t-10".to_string()),
            Some("r-10".to_string()),
            CorrelationContext::root(),
            json!({
                "reason": "Complete SSO MFA prompt",
                "url": "https://login.example.com/mfa",
                "agent_name": "Timesheet Assistant"
            }),
        );
        let handoff_msg =
            format_notification(&cfg, &handoff_evt).expect("browser handoff notification");
        assert_eq!(handoff_msg.source_kind, "browser_handoff_requested");
        assert_eq!(handoff_msg.severity, "warning");
        assert_eq!(handoff_msg.title, "Browser input needed · Timesheet Assistant");
        assert_eq!(handoff_msg.body, "Complete SSO MFA prompt");
        assert_eq!(
            handoff_msg.action_url,
            "http://127.0.0.1:5173/?thread=t-10&tab=browser"
        );
        assert!(handoff_msg
            .facts
            .iter()
            .any(|(k, v)| *k == "URL" && v == "https://login.example.com/mfa"));

        // Legacy CustomTopic with topic="browser.handoff_requested" also formats cleanly
        let legacy_handoff = BusEvent::new(
            "browser.handoff_requested",
            EventKind::CustomTopic,
            Some("jarvis".to_string()),
            Some("t-11".to_string()),
            None,
            CorrelationContext::root(),
            json!({ "reason": "Solve CAPTCHA" }),
        );
        let legacy_msg =
            format_notification(&cfg, &legacy_handoff).expect("legacy handoff notification");
        assert_eq!(legacy_msg.source_kind, "browser_handoff_requested");

        // Respects notify_on_auth_required toggle
        let mut muted = cfg.clone();
        muted.notify_on_auth_required = false;
        assert!(format_notification(&muted, &handoff_evt).is_none());
    }

    #[test]
    fn seen_event_ids_deduplicates_and_stays_bounded() {
        let mut seen = SeenEventIds::default();
        assert!(seen.record("evt-1"));
        assert!(!seen.record("evt-1"));
        assert!(seen.record("evt-2"));

        for i in 0..(SEEN_EVENT_CACHE_CAPACITY + 20) {
            seen.record(&format!("bulk-{i}"));
        }
        assert!(seen.set.len() <= SEEN_EVENT_CACHE_CAPACITY);
        // Evicted earliest ID can be recorded again without leaking memory
        assert!(seen.record("evt-1"));
    }

    #[test]
    fn live_dedup_window_change_takes_effect_immediately() {
        let mut cache = DedupCache::new(60);
        let t0 = Instant::now();
        let key = DedupKey {
            kind: "agent_run_failed",
            agent_id: Some("jarvis".to_string()),
            thread_id: Some("t-live".to_string()),
            run_id: Some("r-live".to_string()),
        };

        // First event allowed (not suppressed) with 60s window
        assert!(!cache.should_suppress_at(&key, 60, t0));
        // Duplicate 15s later is suppressed under 60s window
        assert!(cache.should_suppress_at(&key, 60, t0 + Duration::from_secs(15)));
        // Live settings change lowers dedup_window_secs to 10s -> 15s later is now allowed!
        assert!(!cache.should_suppress_at(&key, 10, t0 + Duration::from_secs(15)));
        // Live settings change disables dedup (0s) -> immediate repeat is allowed!
        assert!(!cache.should_suppress_at(&key, 0, t0 + Duration::from_secs(15)));
    }

    #[tokio::test]
    async fn dispatch_with_retry_succeeds_on_third_attempt_and_tracks_counters() {
        let fast_backoffs = [
            Duration::from_millis(2),
            Duration::from_millis(4),
            Duration::from_millis(8),
        ];

        let (ok_before, fail_before) = delivery_counters();
        let attempts = Arc::new(AtomicU64::new(0));
        let attempts_clone = Arc::clone(&attempts);
        let res: anyhow::Result<&'static str> = dispatch_with_retry(
            "teams",
            "approval_requested",
            ALERT_MAX_ATTEMPTS,
            &fast_backoffs,
            move || {
                let c = Arc::clone(&attempts_clone);
                async move {
                    let n = c.fetch_add(1, Ordering::SeqCst) + 1;
                    if n < 3 {
                        Err(anyhow::anyhow!("transient 503 on attempt {n}"))
                    } else {
                        Ok("delivered")
                    }
                }
            },
        )
        .await;
        assert_eq!(res.expect("3rd attempt succeeds"), "delivered");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        let (ok_after, fail_after) = delivery_counters();
        assert!(ok_after > ok_before);
        assert_eq!(fail_after, fail_before);

        // Exhausting all 3 attempts increments delivery_failed
        let fail_attempts = Arc::new(AtomicU64::new(0));
        let fail_clone = Arc::clone(&fail_attempts);
        let err: anyhow::Result<()> = dispatch_with_retry(
            "slack",
            "agent_run_failed",
            ALERT_MAX_ATTEMPTS,
            &fast_backoffs,
            move || {
                let c = Arc::clone(&fail_clone);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Err(anyhow::anyhow!("permanent failure"))
                }
            },
        )
        .await;
        assert!(err.is_err());
        assert_eq!(fail_attempts.load(Ordering::SeqCst), 3);
        let (_, fail_after_exhaust) = delivery_counters();
        assert!(fail_after_exhaust > fail_after);
    }

    #[tokio::test]
    async fn notification_router_replays_after_persisted_cursor_across_restart() {
        use crate::db::Database;
        use crate::mcp_store::McpStore;
        use crate::policy::DefaultPolicyEngine;
        use std::fs;
        use uuid::Uuid;

        let dir = std::env::temp_dir().join(format!("jarvis-notif-replay-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 4));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let secrets = Arc::new(SecretStore::new_in_memory(Arc::clone(&db), false));
        let policy: Arc<dyn PolicyEngine> = Arc::new(DefaultPolicyEngine::new(
            Arc::clone(&db),
            Arc::clone(&mcp_store),
        ));

        // Seed event 1 (already processed before crash) and persist cursor = 1
        let ev1 = BusEvent::new(
            "approval.requested.old",
            EventKind::ApprovalRequested,
            Some("ops".to_string()),
            Some("t-1".to_string()),
            Some("r-1".to_string()),
            CorrelationContext::root(),
            json!({ "approval": { "id": "ap-1", "tool_name": "bash", "reason": "Before crash" } }),
        );
        let seq1 = db.insert_event(&ev1).unwrap();
        assert_eq!(seq1, 1);
        db.upsert_event_consumer_cursor(NOTIFICATION_CONSUMER_ID, seq1)
            .unwrap();

        // Seed event 2 (committed during downtime, fresh) and event 3 (committed during downtime, stale > 2h)
        let ev2 = BusEvent::new(
            "approval.requested.missed",
            EventKind::ApprovalRequested,
            Some("ops".to_string()),
            Some("t-2".to_string()),
            Some("r-2".to_string()),
            CorrelationContext::root(),
            json!({ "approval": { "id": "ap-2", "tool_name": "deploy", "reason": "Missed while down" } }),
        );
        assert_eq!(db.insert_event(&ev2).unwrap(), 2);

        let mut ev3 = BusEvent::new(
            "approval.requested.stale",
            EventKind::ApprovalRequested,
            Some("ops".to_string()),
            Some("t-3".to_string()),
            Some("r-3".to_string()),
            CorrelationContext::root(),
            json!({ "approval": { "id": "ap-3", "tool_name": "old_tool", "reason": "Stale 2h old alert" } }),
        );
        ev3.created_at = Utc::now() - ChronoDuration::hours(2);
        assert_eq!(db.insert_event(&ev3).unwrap(), 3);

        let mut eph_rx = bus.subscribe_ephemeral();
        let cfg = Arc::new(RwLock::new(NotificationsConfig {
            enabled: true,
            weekdays_only: false,
            quiet_hours_start: None,
            quiet_hours_end: None,
            teams_webhook_url_env: String::new(),
            slack_webhook_url_env: String::new(),
            telegram_bot_token_env: String::new(),
            telegram_chat_id: String::new(),
            ..NotificationsConfig::default()
        }));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        NotificationRouter::spawn(
            Arc::clone(&cfg),
            Arc::clone(&bus),
            Arc::clone(&secrets),
            Arc::clone(&policy),
            shutdown_rx,
        );

        // Must replay ev2 (fresh missed event) and emit ephemeral NotificationDispatched
        let replayed = tokio::time::timeout(Duration::from_secs(2), eph_rx.recv())
            .await
            .expect("replayed notification should arrive promptly")
            .expect("ephemeral notification received");
        assert_eq!(replayed.kind, EventKind::NotificationDispatched);
        assert_eq!(replayed.thread_id.as_deref(), Some("t-2"));
        assert!(replayed.payload["body"]
            .as_str()
            .unwrap_or("")
            .contains("Missed while down"));

        // Allow cursor persistence to settle and confirm stale ev3 did NOT emit a notification
        let no_stale = tokio::time::timeout(Duration::from_millis(120), eph_rx.recv()).await;
        assert!(
            no_stale.is_err(),
            "stale >1h event should be skipped during crash replay"
        );

        // Persisted cursor advanced to 3
        assert_eq!(
            db.get_event_consumer_cursor(NOTIFICATION_CONSUMER_ID)
                .unwrap(),
            Some(3)
        );

        let _ = shutdown_tx.send(true);
        let _ = fs::remove_dir_all(&dir);
    }
}
