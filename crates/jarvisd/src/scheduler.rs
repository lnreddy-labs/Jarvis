use crate::runtime::AgentRuntime;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, Local, Timelike, Utc, Weekday};
use cron::Schedule;
use jarvis_core::{
    AgentDefinition, BusEvent, CorrelationContext, EventKind, SchedulerConfig, TriggerSpec,
};
use serde_json::json;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;
use tokio::sync::watch;
use tracing::{error, info, warn};

struct SchedulerInner {
    runtime: Option<Weak<AgentRuntime>>,
    shutdown_rx: Option<watch::Receiver<bool>>,
    generation_tx: Option<watch::Sender<bool>>,
    generation_id: u64,
}

/// Live, dynamically-reconcilable scheduler for cron, interval, and event-bus triggers.
/// Whenever automations or AGENT.md files are created, modified, toggled, or deleted,
/// calling `reconcile()` tears down the previous generation's trigger tasks and spawns
/// fresh tasks without restarting `jarvisd`.
pub struct SchedulerManager {
    inner: Mutex<SchedulerInner>,
    interval_next_runs: Arc<RwLock<HashMap<String, DateTime<Utc>>>>,
}

impl SchedulerManager {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(SchedulerInner {
                runtime: None,
                shutdown_rx: None,
                generation_tx: None,
                generation_id: 0,
            }),
            interval_next_runs: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn start(&self, runtime: Arc<AgentRuntime>, shutdown_rx: watch::Receiver<bool>) {
        spawn_task_reminder_loop(runtime.clone(), shutdown_rx.clone());
        {
            let mut guard = self.inner.lock().expect("scheduler mutex poisoned");
            guard.runtime = Some(Arc::downgrade(&runtime));
            guard.shutdown_rx = Some(shutdown_rx);
        }
        self.reconcile();
    }

    pub fn reconcile(&self) {
        let (runtime, shutdown_rx, gen_rx, gen_id) = {
            let mut guard = self.inner.lock().expect("scheduler mutex poisoned");
            if let Some(prev_tx) = guard.generation_tx.take() {
                let _ = prev_tx.send(true);
            }
            let Some(rt_weak) = guard.runtime.as_ref() else {
                return;
            };
            let Some(rt) = rt_weak.upgrade() else {
                return;
            };
            let Some(shutdown_rx) = guard.shutdown_rx.clone() else {
                return;
            };
            guard.generation_id += 1;
            let (gen_tx, gen_rx) = watch::channel(false);
            guard.generation_tx = Some(gen_tx);
            (rt, shutdown_rx, gen_rx, guard.generation_id)
        };

        if let Ok(mut next_map) = self.interval_next_runs.write() {
            next_map.clear();
        }

        let agents: Vec<AgentDefinition> = {
            let guard = runtime.agents.read().expect("agents rwlock poisoned");
            guard.values().cloned().collect()
        };

        let mut active_triggers = 0usize;
        for agent in agents {
            if !agent.meta.enabled || agent.meta.archived {
                continue;
            }
            for (idx, trigger) in agent.meta.triggers.iter().enumerate() {
                match trigger {
                    TriggerSpec::Cron { expression } => {
                        active_triggers += 1;
                        spawn_cron_trigger(
                            agent.meta.id.clone(),
                            expression.clone(),
                            runtime.clone(),
                            shutdown_rx.clone(),
                            gen_rx.clone(),
                        );
                    }
                    TriggerSpec::Interval { every_secs } => {
                        active_triggers += 1;
                        let interval_secs = (*every_secs).max(15);
                        let key = format!("{}:{}", agent.meta.id, idx);
                        spawn_interval_trigger(
                            agent.meta.id.clone(),
                            key,
                            interval_secs,
                            runtime.clone(),
                            self.interval_next_runs.clone(),
                            shutdown_rx.clone(),
                            gen_rx.clone(),
                        );
                    }
                    TriggerSpec::Event { topic } => {
                        active_triggers += 1;
                        spawn_event_trigger(
                            agent.meta.id.clone(),
                            topic.clone(),
                            runtime.clone(),
                            shutdown_rx.clone(),
                            gen_rx.clone(),
                        );
                    }
                    TriggerSpec::Once { run_at } => {
                        active_triggers += 1;
                        spawn_once_trigger(
                            agent.meta.id.clone(),
                            run_at.clone(),
                            runtime.clone(),
                            shutdown_rx.clone(),
                            gen_rx.clone(),
                        );
                    }
                    TriggerSpec::Manual => {}
                }
            }
        }

        info!(
            generation = gen_id,
            active_triggers,
            "Reconciled live automation scheduler"
        );
    }

    /// Compute the earliest upcoming execution timestamp for an enabled, non-archived agent
    /// across all of its active cron, interval, and one-time triggers.
    pub fn next_run_for_agent(&self, agent: &AgentDefinition) -> Option<DateTime<Utc>> {
        if !agent.meta.enabled || agent.meta.archived {
            return None;
        }
        let now = Utc::now();
        let mut earliest: Option<DateTime<Utc>> = None;
        let interval_snapshot = self.interval_next_runs.read().ok();

        for (idx, trigger) in agent.meta.triggers.iter().enumerate() {
            let candidate = match trigger {
                TriggerSpec::Cron { expression } => parse_cron_schedule(expression)
                    .ok()
                    .and_then(|sched| sched.upcoming(Utc).next()),
                TriggerSpec::Interval { every_secs } => {
                    let key = format!("{}:{}", agent.meta.id, idx);
                    interval_snapshot
                        .as_ref()
                        .and_then(|map| map.get(&key).copied())
                        .or_else(|| {
                            Some(now + ChronoDuration::seconds((*every_secs).max(15) as i64))
                        })
                }
                TriggerSpec::Once { run_at } => DateTime::parse_from_rfc3339(run_at.trim())
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc))
                    .filter(|dt| *dt > now),
                TriggerSpec::Event { .. } | TriggerSpec::Manual => None,
            };

            if let Some(dt) = candidate {
                earliest = match earliest {
                    Some(prev) if prev <= dt => Some(prev),
                    _ => Some(dt),
                };
            }
        }

        earliest
    }
}

/// Parse either a standard 6/7-field cron expression (`sec min hour dom month dow`)
/// or a classic 5-field expression (`min hour dom month dow`, auto-prepending `0 `).
pub fn parse_cron_schedule(expression: &str) -> Result<Schedule, String> {
    let trimmed = expression.trim();
    if trimmed.is_empty() {
        return Err("cron expression cannot be empty".to_string());
    }
    let field_count = trimmed.split_whitespace().count();
    let normalized = if field_count == 5 {
        format!("0 {trimmed}")
    } else {
        trimmed.to_string()
    };
    Schedule::from_str(&normalized)
        .map_err(|err| format!("invalid cron expression `{expression}`: {err}"))
}

pub fn validate_triggers(triggers: &[TriggerSpec]) -> Result<(), String> {
    for trigger in triggers {
        match trigger {
            TriggerSpec::Cron { expression } => {
                parse_cron_schedule(expression)?;
            }
            TriggerSpec::Interval { every_secs } => {
                if *every_secs < 15 {
                    return Err("interval trigger must be at least 15 seconds".to_string());
                }
            }
            TriggerSpec::Event { topic } => {
                if topic.trim().is_empty() {
                    return Err("event trigger topic cannot be empty".to_string());
                }
            }
            TriggerSpec::Once { run_at } => {
                let trimmed = run_at.trim();
                if trimmed.is_empty() {
                    return Err("once trigger `run_at` cannot be empty".to_string());
                }
                DateTime::parse_from_rfc3339(trimmed).map_err(|err| {
                    format!(
                        "invalid once trigger `run_at` timestamp `{run_at}` (expected RFC3339, e.g. 2026-12-22T22:00:00+05:30): {err}"
                    )
                })?;
            }
            TriggerSpec::Manual => {}
        }
    }
    Ok(())
}

/// Returns `true` if scheduled proactive runs (`cron` / `interval`) should be skipped
/// at `now` according to `weekdays_only` and `quiet_hours_start`..`quiet_hours_end`.
pub fn is_within_quiet_hours(now: DateTime<Local>, cfg: &SchedulerConfig) -> bool {
    if cfg.weekdays_only && matches!(now.weekday(), Weekday::Sat | Weekday::Sun) {
        return true;
    }

    if let (Some(start), Some(end)) = (cfg.quiet_hours_start, cfg.quiet_hours_end) {
        let start = start.min(23);
        let end = end.min(23);
        if start == end {
            return false;
        }
        let hour = now.hour() as u8;
        if start < end {
            return hour >= start && hour < end;
        }
        // Overnight wrap (e.g., 22..7)
        return hour >= start || hour < end;
    }

    false
}

/// Computes exponential backoff delay (in seconds) for consecutive interval failures.
/// `0` failures -> `0`; `1` failure -> `base_secs`, doubling each failure capped at `max_secs`.
pub fn compute_backoff_secs(consecutive_failures: u32, base_secs: u64, max_secs: u64) -> u64 {
    if consecutive_failures == 0 || base_secs == 0 || max_secs == 0 {
        return 0;
    }
    let shift = (consecutive_failures - 1).min(63);
    let factor = 1u64 << shift;
    base_secs.saturating_mul(factor).min(max_secs)
}

/// Returns `true` if `single_flight_per_agent` is enabled and the agent already has an
/// active or blocked run (`running`, `waiting_approval`, `waiting_input`, `waiting_auth`).
fn has_single_flight_blocker(
    runtime: &AgentRuntime,
    agent_id: &str,
    trigger_kind: &str,
) -> bool {
    if !runtime.scheduler_config().single_flight_per_agent {
        return false;
    }
    match runtime.db.has_active_or_blocked_run_for_agent(agent_id) {
        Ok(Some(existing)) => {
            info!(
                agent_id = %agent_id,
                trigger = trigger_kind,
                existing_run_id = %existing.id,
                existing_status = %existing.status.as_str(),
                "Skipping scheduled trigger because agent already has an active or blocked run"
            );
            true
        }
        Ok(None) => false,
        Err(err) => {
            warn!(
                agent_id = %agent_id,
                trigger = trigger_kind,
                %err,
                "Failed to query active/blocked runs for single-flight check; proceeding"
            );
            false
        }
    }
}

fn spawn_cron_trigger(
    agent_id: String,
    expression: String,
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut gen_rx: watch::Receiver<bool>,
) {
    let schedule = match parse_cron_schedule(&expression) {
        Ok(s) => s,
        Err(err) => {
            error!(agent_id = %agent_id, expression = %expression, %err, "Invalid cron expression");
            return;
        }
    };

    tokio::spawn(async move {
        info!(agent_id = %agent_id, expression = %expression, "Cron trigger active");
        loop {
            if *shutdown_rx.borrow() || *gen_rx.borrow() {
                break;
            }
            let next = match schedule.upcoming(Utc).next() {
                Some(dt) => dt,
                None => break,
            };
            let wait_secs = (next - Utc::now()).num_seconds().max(1) as u64;
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {
                    if *shutdown_rx.borrow() || *gen_rx.borrow() {
                        break;
                    }
                    if is_within_quiet_hours(Local::now(), &runtime.scheduler_config()) {
                        info!(
                            agent_id = %agent_id,
                            "Skipping scheduled cron trigger during quiet hours"
                        );
                        continue;
                    }
                    if has_single_flight_blocker(&runtime, &agent_id, "cron") {
                        continue;
                    }
                    info!(agent_id = %agent_id, "Firing scheduled cron trigger");
                    let rt = runtime.clone();
                    let id = agent_id.clone();
                    tokio::spawn(async move {
                        if let Err(err) = rt.trigger_agent(&id, None, None, "cron", CorrelationContext::root(), false, Vec::new()).await {
                            error!(agent_id = %id, %err, "Cron agent run failed");
                        }
                    });
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = gen_rx.changed() => {
                    if *gen_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
}

fn spawn_interval_trigger(
    agent_id: String,
    key: String,
    every_secs: u64,
    runtime: Arc<AgentRuntime>,
    interval_next_runs: Arc<RwLock<HashMap<String, DateTime<Utc>>>>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut gen_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        info!(agent_id = %agent_id, every_secs, "Interval polling trigger active");
        let mut consecutive_failures: u32 = 0;

        // Wait one full interval on startup so the daemon finishes booting cleanly first
        loop {
            if *shutdown_rx.borrow() || *gen_rx.borrow() {
                break;
            }
            let sched_cfg = runtime.scheduler_config();
            let backoff_secs = compute_backoff_secs(
                consecutive_failures,
                sched_cfg.failure_backoff_base_secs,
                sched_cfg.failure_backoff_max_secs,
            );
            let sleep_secs = every_secs.saturating_add(backoff_secs);
            let next_run_at = Utc::now()
                + ChronoDuration::seconds(sleep_secs.min(i64::MAX as u64) as i64);
            if let Ok(mut map) = interval_next_runs.write() {
                map.insert(key.clone(), next_run_at);
            }

            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {
                    if *shutdown_rx.borrow() || *gen_rx.borrow() {
                        break;
                    }
                    if is_within_quiet_hours(Local::now(), &runtime.scheduler_config()) {
                        info!(
                            agent_id = %agent_id,
                            "Skipping interval polling trigger during quiet hours"
                        );
                        continue;
                    }
                    if has_single_flight_blocker(&runtime, &agent_id, "interval") {
                        continue;
                    }
                    info!(agent_id = %agent_id, "Firing interval polling trigger");
                    match runtime
                        .trigger_agent(
                            &agent_id,
                            None,
                            None,
                            "interval",
                            CorrelationContext::root(),
                            false,
                            Vec::new(),
                        )
                        .await
                    {
                        Ok(_) => {
                            if consecutive_failures > 0 {
                                info!(
                                    agent_id = %agent_id,
                                    previous_failures = consecutive_failures,
                                    "Interval agent trigger recovered; resetting failure backoff"
                                );
                            }
                            consecutive_failures = 0;
                        }
                        Err(err) => {
                            consecutive_failures = consecutive_failures.saturating_add(1);
                            let sched_cfg = runtime.scheduler_config();
                            let next_backoff = compute_backoff_secs(
                                consecutive_failures,
                                sched_cfg.failure_backoff_base_secs,
                                sched_cfg.failure_backoff_max_secs,
                            );
                            error!(
                                agent_id = %agent_id,
                                consecutive_failures,
                                backoff_secs = next_backoff,
                                %err,
                                "Interval agent run failed; applying exponential backoff"
                            );
                        }
                    }
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = gen_rx.changed() => {
                    if *gen_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
}

fn spawn_event_trigger(
    agent_id: String,
    topic: String,
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut gen_rx: watch::Receiver<bool>,
) {
    let mut bus_rx = runtime.bus.subscribe();
    tokio::spawn(async move {
        info!(agent_id = %agent_id, topic = %topic, "Event bus subscription active");
        loop {
            if *shutdown_rx.borrow() || *gen_rx.borrow() {
                break;
            }
            tokio::select! {
                recv = bus_rx.recv() => {
                    match recv {
                        Ok(event) if event.topic == topic => {
                            if event.agent_id.as_deref() == Some(agent_id.as_str()) {
                                continue;
                            }
                            let next_corr = event.correlation.next_hop(&event.id);
                            let prompt = format!(
                                "Triggered by event `{}` (correlation {}):\n{}",
                                event.topic,
                                next_corr.correlation_id,
                                serde_json::to_string_pretty(&event.payload).unwrap_or_default()
                            );
                            let rt = runtime.clone();
                            let id = agent_id.clone();
                            tokio::spawn(async move {
                                if let Err(err) = rt.trigger_agent(&id, Some(prompt), None, "event_bus", next_corr, false, Vec::new()).await {
                                    warn!(agent_id = %id, %err, "Event-triggered agent run skipped or failed");
                                }
                            });
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            warn!(agent_id = %agent_id, skipped = n, "Event subscriber lagged");
                        }
                        Err(_) => break,
                    }
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = gen_rx.changed() => {
                    if *gen_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
}

fn spawn_once_trigger(
    agent_id: String,
    run_at: String,
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut gen_rx: watch::Receiver<bool>,
) {
    let target_utc = match DateTime::parse_from_rfc3339(run_at.trim()) {
        Ok(dt) => dt.with_timezone(&Utc),
        Err(err) => {
            error!(agent_id = %agent_id, run_at = %run_at, %err, "Invalid `once` trigger timestamp");
            return;
        }
    };

    tokio::spawn(async move {
        info!(agent_id = %agent_id, run_at = %target_utc.to_rfc3339(), "One-time trigger scheduled");

        // Bounded sleep loop (max 1h chunks) so OS sleep/clock adjustments never drift
        loop {
            if *shutdown_rx.borrow() || *gen_rx.borrow() {
                return;
            }
            let now = Utc::now();
            if now >= target_utc {
                break;
            }
            let remaining_ms = (target_utc - now).num_milliseconds().max(1) as u64;
            let chunk_ms = remaining_ms.min(3_600_000);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(chunk_ms)) => {}
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        return;
                    }
                }
                _ = gen_rx.changed() => {
                    if *gen_rx.borrow() {
                        return;
                    }
                }
            }
        }

        if *shutdown_rx.borrow() || *gen_rx.borrow() {
            return;
        }

        let is_one_time = runtime
            .get_agent(&agent_id)
            .map(|a| a.is_one_time())
            .unwrap_or(false);

        let now = Utc::now();
        let overdue_secs = (now - target_utc).num_seconds();
        if overdue_secs > 900 {
            warn!(
                agent_id = %agent_id,
                run_at = %target_utc.to_rfc3339(),
                overdue_secs,
                "Skipping stale past-due one-time trigger (>15m overdue)"
            );
            if is_one_time {
                let _ = runtime.archive_automation_on_disk(&agent_id, true);
            }
            return;
        }

        // Within grace window: guard against double-firing if a run already happened near target_utc
        let dedup_since = target_utc - ChronoDuration::seconds(60);
        if runtime
            .db
            .has_run_for_agent_since(&agent_id, dedup_since)
            .unwrap_or(false)
        {
            info!(
                agent_id = %agent_id,
                run_at = %target_utc.to_rfc3339(),
                "One-time trigger already fired within dedup window; archiving without re-firing"
            );
            if is_one_time {
                let _ = runtime.archive_automation_on_disk(&agent_id, true);
            }
            return;
        }

        info!(agent_id = %agent_id, run_at = %target_utc.to_rfc3339(), "Firing one-time trigger");
        if let Err(err) = runtime
            .trigger_agent_with_fresh_thread(
                &agent_id,
                None,
                None,
                Some(true),
                "once",
                CorrelationContext::root(),
                false,
                Vec::new(),
            )
            .await
        {
            error!(agent_id = %agent_id, %err, "One-time agent run failed");
        }

        if is_one_time {
            if let Err(err) = runtime.archive_automation_on_disk(&agent_id, true) {
                warn!(agent_id = %agent_id, %err, "Failed to auto-archive one-time automation after firing");
            }
        }
    });
}

fn spawn_task_reminder_loop(
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        info!("Native task reminder ticker active (30s interval)");
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(30)) => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    let now = Utc::now();
                    let due_tasks = match runtime.db.list_due_task_reminders(now) {
                        Ok(tasks) => tasks,
                        Err(err) => {
                            warn!(%err, "Failed to query due task reminders");
                            continue;
                        }
                    };
                    for mut task in due_tasks {
                        if let Err(err) = runtime.db.mark_task_reminded(&task.id, now) {
                            warn!(task_id = %task.id, %err, "Failed to mark task reminded; skipping dispatch");
                            continue;
                        }
                        task.reminded_at = Some(now);
                        task.updated_at = now;

                        let message = format!("Reminder: {}", task.title);
                        let _ = runtime.bus.publish(BusEvent::new(
                            format!("task.{}.reminder", task.id),
                            EventKind::TaskReminderDue,
                            None,
                            task.source_thread_id.clone(),
                            None,
                            CorrelationContext::root(),
                            json!({
                                "task": task,
                                "message": message,
                            }),
                        ));

                        let notif_cfg = runtime.notifications_config();
                        if task.notify_teams && notif_cfg.enabled {
                            let webhook_env = if notif_cfg.teams_webhook_url_env.trim().is_empty() {
                                "TEAMS_WEBHOOK_URL"
                            } else {
                                notif_cfg.teams_webhook_url_env.trim()
                            };
                            if let Some(webhook_url) =
                                runtime.secrets.get_non_placeholder(webhook_env)
                            {
                                let title = format!("Task Reminder: {}", task.title);
                                let summary = if task.notes.trim().is_empty() {
                                    format!("Your task \"{}\" is due.", task.title)
                                } else {
                                    task.notes.clone()
                                };
                                let severity = match task.priority.as_str() {
                                    "urgent" | "high" => "warning",
                                    _ => "info",
                                };
                                let action_url = if !notif_cfg.ui_base_url.trim().is_empty() {
                                    Some(crate::notifications::build_action_url(
                                        &notif_cfg.ui_base_url,
                                        task.source_thread_id.as_deref(),
                                        Some("today"),
                                    ))
                                } else {
                                    None
                                };
                                let mut facts: Vec<(&'static str, String)> =
                                    vec![("Priority", task.priority.to_uppercase())];
                                if let Some(due) = task.due_at {
                                    facts.push((
                                        "Due",
                                        due.with_timezone(&Local)
                                            .format("%Y-%m-%d %H:%M %Z")
                                            .to_string(),
                                    ));
                                }
                                if let Some(project) = task.project.as_deref() {
                                    facts.push(("Project", project.to_string()));
                                }
                                let task_id = task.id.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = crate::teams_webhook::post_teams_notification(
                                        &webhook_url,
                                        &title,
                                        &summary,
                                        severity,
                                        action_url.as_deref(),
                                        &facts,
                                    )
                                    .await
                                    {
                                        warn!(
                                            task_id = %task_id,
                                            %err,
                                            "Best-effort Microsoft Teams task reminder failed"
                                        );
                                    }
                                });
                            }
                        }
                    }
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone};

    fn local_dt(year: i32, month: u32, day: u32, hour: u32) -> DateTime<Local> {
        let naive = NaiveDate::from_ymd_opt(year, month, day)
            .expect("valid date")
            .and_hms_opt(hour, 15, 0)
            .expect("valid time");
        Local
            .from_local_datetime(&naive)
            .earliest()
            .expect("valid local datetime")
    }

    #[test]
    fn quiet_hours_normal_range() {
        let cfg = SchedulerConfig {
            quiet_hours_start: Some(9),
            quiet_hours_end: Some(17),
            weekdays_only: false,
            ..SchedulerConfig::default()
        };
        let mon = |hour| local_dt(2026, 1, 5, hour);
        assert_eq!(mon(12).weekday(), Weekday::Mon);

        assert!(!is_within_quiet_hours(mon(8), &cfg));
        assert!(is_within_quiet_hours(mon(9), &cfg));
        assert!(is_within_quiet_hours(mon(12), &cfg));
        assert!(is_within_quiet_hours(mon(16), &cfg));
        assert!(!is_within_quiet_hours(mon(17), &cfg));
        assert!(!is_within_quiet_hours(mon(23), &cfg));
    }

    #[test]
    fn quiet_hours_overnight_wrap() {
        let cfg = SchedulerConfig {
            quiet_hours_start: Some(22),
            quiet_hours_end: Some(7),
            weekdays_only: false,
            ..SchedulerConfig::default()
        };
        let mon = |hour| local_dt(2026, 1, 5, hour);

        assert!(!is_within_quiet_hours(mon(21), &cfg));
        assert!(is_within_quiet_hours(mon(22), &cfg));
        assert!(is_within_quiet_hours(mon(23), &cfg));
        assert!(is_within_quiet_hours(mon(0), &cfg));
        assert!(is_within_quiet_hours(mon(6), &cfg));
        assert!(!is_within_quiet_hours(mon(7), &cfg));
        assert!(!is_within_quiet_hours(mon(12), &cfg));
    }

    #[test]
    fn quiet_hours_equal_bounds_disabled() {
        let cfg = SchedulerConfig {
            quiet_hours_start: Some(10),
            quiet_hours_end: Some(10),
            weekdays_only: false,
            ..SchedulerConfig::default()
        };
        let mon = |hour| local_dt(2026, 1, 5, hour);

        assert!(!is_within_quiet_hours(mon(10), &cfg));
        assert!(!is_within_quiet_hours(mon(0), &cfg));
        assert!(!is_within_quiet_hours(mon(23), &cfg));
    }

    #[test]
    fn quiet_hours_weekdays_only() {
        let cfg = SchedulerConfig {
            quiet_hours_start: None,
            quiet_hours_end: None,
            weekdays_only: true,
            ..SchedulerConfig::default()
        };
        let mon = local_dt(2026, 1, 5, 14);
        let sat = local_dt(2026, 1, 10, 14);
        let sun = local_dt(2026, 1, 11, 14);
        assert_eq!(mon.weekday(), Weekday::Mon);
        assert_eq!(sat.weekday(), Weekday::Sat);
        assert_eq!(sun.weekday(), Weekday::Sun);

        assert!(!is_within_quiet_hours(mon, &cfg));
        assert!(is_within_quiet_hours(sat, &cfg));
        assert!(is_within_quiet_hours(sun, &cfg));
    }

    #[test]
    fn quiet_hours_clamps_out_of_range_hours() {
        let cfg = SchedulerConfig {
            quiet_hours_start: Some(25), // clamped to 23
            quiet_hours_end: Some(7),
            weekdays_only: false,
            ..SchedulerConfig::default()
        };
        let mon = |hour| local_dt(2026, 1, 5, hour);

        assert!(!is_within_quiet_hours(mon(22), &cfg));
        assert!(is_within_quiet_hours(mon(23), &cfg));
        assert!(is_within_quiet_hours(mon(3), &cfg));
        assert!(!is_within_quiet_hours(mon(7), &cfg));
    }

    #[test]
    fn backoff_computes_exponential_and_caps() {
        assert_eq!(compute_backoff_secs(0, 60, 1800), 0);
        assert_eq!(compute_backoff_secs(1, 60, 1800), 60);
        assert_eq!(compute_backoff_secs(2, 60, 1800), 120);
        assert_eq!(compute_backoff_secs(3, 60, 1800), 240);
        assert_eq!(compute_backoff_secs(4, 60, 1800), 480);
        assert_eq!(compute_backoff_secs(5, 60, 1800), 960);
        assert_eq!(compute_backoff_secs(6, 60, 1800), 1800);
        assert_eq!(compute_backoff_secs(100, 60, 1800), 1800);
        assert_eq!(compute_backoff_secs(u32::MAX, 60, 1800), 1800);
        assert_eq!(compute_backoff_secs(2, 0, 1800), 0);
        assert_eq!(compute_backoff_secs(2, 60, 0), 0);
        assert_eq!(compute_backoff_secs(1, 500, 100), 100);
    }

    #[test]
    fn validate_triggers_accepts_rfc3339_once_and_rejects_invalid() {
        assert!(validate_triggers(&[TriggerSpec::Once {
            run_at: "2026-12-22T22:00:00+05:30".to_string(),
        }])
        .is_ok());
        assert!(validate_triggers(&[TriggerSpec::Once {
            run_at: "2026-12-22T16:30:00Z".to_string(),
        }])
        .is_ok());
        assert!(validate_triggers(&[TriggerSpec::Once {
            run_at: "not-a-timestamp".to_string(),
        }])
        .is_err());
        assert!(validate_triggers(&[TriggerSpec::Once {
            run_at: "   ".to_string(),
        }])
        .is_err());
    }

    #[test]
    fn next_run_for_agent_handles_once_and_archived() {
        let sched = SchedulerManager::new();
        let future = Utc::now() + ChronoDuration::hours(2);
        let past = Utc::now() - ChronoDuration::hours(2);

        let make_def = |enabled: bool, archived: bool, run_at: DateTime<Utc>| AgentDefinition {
            meta: jarvis_core::AgentFrontmatter {
                id: "one-shot".to_string(),
                name: "One Shot".to_string(),
                version: "1.0.0".to_string(),
                description: String::new(),
                enabled,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: Some(true),
                max_steps: 5,
                triggers: vec![TriggerSpec::Once {
                    run_at: run_at.to_rfc3339(),
                }],
                mcp_servers: Vec::new(),
                tools: Vec::new(),
                permissions: jarvis_core::AgentPermissions::default(),
                archived,
                archived_at: archived.then(|| Utc::now().to_rfc3339()),
            },
            instructions: "Remind me".to_string(),
            source_path: std::path::PathBuf::from("AGENT.md"),
        };

        let active_future = make_def(true, false, future);
        let next = sched.next_run_for_agent(&active_future).expect("future once has next_run");
        assert_eq!(next.timestamp(), future.timestamp());

        // Past once has no next_run
        let active_past = make_def(true, false, past);
        assert!(sched.next_run_for_agent(&active_past).is_none());

        // Archived agent always has None even if enabled & future
        let archived_future = make_def(true, true, future);
        assert!(sched.next_run_for_agent(&archived_future).is_none());

        // Disabled agent always has None
        let disabled_future = make_def(false, false, future);
        assert!(sched.next_run_for_agent(&disabled_future).is_none());
    }
}
