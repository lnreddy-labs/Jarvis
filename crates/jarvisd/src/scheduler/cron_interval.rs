use crate::db::missions::MissionListFilter;
use crate::state::AgentRuntime;
use crate::scheduler::{
    claim_scheduler_slot, cron_slot_idempotency_key, interval_slot_idempotency_key,
    is_mission_guardrail_rejection, launch_scheduled_mission, once_slot_idempotency_key,
};
use chrono::{DateTime, Datelike, Duration as ChronoDuration, Local, Timelike, Utc, Weekday};
use cron::Schedule;
use jarvis_core::{CorrelationContext, MissionSource, MissionStatus, SchedulerConfig};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::watch;
use tracing::{error, info, warn};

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
/// active or blocked run (`running`, `waiting_approval`, `waiting_input`, `waiting_auth`)
/// or an active `automation`-sourced mission (`queued`, `running`, `waiting_approval`,
/// `waiting_input`). `paused_budget` and `interrupted` missions intentionally do NOT block
/// future scheduled runs (`01-mission-schema.md` §4.2).
pub(crate) fn has_single_flight_blocker(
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
            return true;
        }
        Ok(None) => {}
        Err(err) => {
            warn!(
                agent_id = %agent_id,
                trigger = trigger_kind,
                %err,
                "Failed to query active/blocked runs for single-flight check; proceeding"
            );
        }
    }

    if let Ok(missions) = runtime.db.list_missions(&MissionListFilter {
        owner_agent_id: Some(agent_id.to_string()),
        source: Some(MissionSource::Automation),
        include_terminal: false,
        limit: Some(10),
        ..Default::default()
    }) {
        if let Some(active) = missions.into_iter().find(|m| m.status.is_active()) {
            info!(
                agent_id = %agent_id,
                trigger = trigger_kind,
                existing_mission_id = %active.id,
                existing_status = %active.status.as_str(),
                "Skipping scheduled trigger because agent already has an active automation mission"
            );
            return true;
        }
    }

    false
}

pub(crate) async fn dispatch_cron_trigger(
    rt: &Arc<AgentRuntime>,
    agent_id: &str,
    expression: &str,
    slot_utc: DateTime<Utc>,
    slot_key: &str,
) {
    let goal = format!(
        "Scheduled cron run for `{agent_id}` (`{expression}` at {}). Follow your AGENT.md runbook and report status.",
        slot_utc.to_rfc3339()
    );
    match launch_scheduled_mission(rt, agent_id, "cron", slot_key, goal, None, None).await {
        Ok(_) => {}
        Err(err) => {
            if is_mission_guardrail_rejection(&err) {
                warn!(
                    agent_id = %agent_id,
                    idempotency_key = %slot_key,
                    %err,
                    "Cron mission rejected by guardrail; skipping fallback trigger"
                );
                return;
            }
            warn!(
                agent_id = %agent_id,
                idempotency_key = %slot_key,
                %err,
                "Failed to create tracked Mission for cron run; falling back to direct trigger"
            );
            if let Err(err) = rt
                .trigger_agent_with_fresh_thread(
                    agent_id,
                    None,
                    None,
                    None,
                    "cron",
                    CorrelationContext::root(),
                    false,
                    Vec::new(),
                )
                .await
            {
                error!(agent_id = %agent_id, %err, "Cron agent run failed");
            }
        }
    }
}

pub(crate) async fn dispatch_interval_trigger(
    rt: &Arc<AgentRuntime>,
    agent_id: &str,
    every_secs: u64,
    slot_key: &str,
) -> anyhow::Result<()> {
    let goal = format!(
        "Scheduled interval polling run for `{agent_id}` (every {every_secs}s). Follow your AGENT.md runbook and report status."
    );
    match launch_scheduled_mission(rt, agent_id, "interval", slot_key, goal, None, None).await {
        Ok(resp) => {
            if resp.mission.status == MissionStatus::Failed {
                let msg = resp
                    .mission
                    .error
                    .unwrap_or_else(|| "scheduled interval mission failed at launch".to_string());
                return Err(anyhow::anyhow!(msg));
            }
            Ok(())
        }
        Err(err) => {
            if is_mission_guardrail_rejection(&err) {
                warn!(
                    agent_id = %agent_id,
                    idempotency_key = %slot_key,
                    %err,
                    "Interval mission rejected by guardrail; skipping fallback trigger"
                );
                return Err(err);
            }
            warn!(
                agent_id = %agent_id,
                idempotency_key = %slot_key,
                %err,
                "Failed to create tracked Mission for interval run; falling back to direct trigger"
            );
            rt.trigger_agent_with_fresh_thread(
                agent_id,
                None,
                None,
                None,
                "interval",
                CorrelationContext::root(),
                false,
                Vec::new(),
            )
            .await
            .map(|_| ())
        }
    }
}

pub(crate) async fn dispatch_once_trigger(
    rt: &Arc<AgentRuntime>,
    agent_id: &str,
    target_utc: DateTime<Utc>,
    slot_key: &str,
) {
    let goal = format!(
        "Scheduled one-time run for `{agent_id}` at {}. Follow your AGENT.md runbook and report status.",
        target_utc.to_rfc3339()
    );
    match launch_scheduled_mission(rt, agent_id, "once", slot_key, goal, None, None).await {
        Ok(_) => {}
        Err(err) => {
            if is_mission_guardrail_rejection(&err) {
                warn!(
                    agent_id = %agent_id,
                    idempotency_key = %slot_key,
                    %err,
                    "One-time mission rejected by guardrail; skipping fallback trigger"
                );
                return;
            }
            warn!(
                agent_id = %agent_id,
                idempotency_key = %slot_key,
                %err,
                "Failed to create tracked Mission for one-time run; falling back to direct trigger"
            );
            if let Err(err) = rt
                .trigger_agent_with_fresh_thread(
                    agent_id,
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
        }
    }
}

pub(crate) fn spawn_cron_trigger(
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
                    let slot_key = cron_slot_idempotency_key(&agent_id, next);
                    if !claim_scheduler_slot(&runtime, &slot_key, &agent_id, "cron") {
                        continue;
                    }
                    info!(
                        agent_id = %agent_id,
                        idempotency_key = %slot_key,
                        "Firing scheduled cron trigger"
                    );
                    let rt = runtime.clone();
                    let id = agent_id.clone();
                    let expr = expression.clone();
                    tokio::spawn(async move {
                        dispatch_cron_trigger(&rt, &id, &expr, next, &slot_key).await;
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

pub(crate) fn spawn_interval_trigger(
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
                    let fired_at = Utc::now();
                    let slot_key = interval_slot_idempotency_key(&agent_id, fired_at, every_secs);
                    if !claim_scheduler_slot(&runtime, &slot_key, &agent_id, "interval") {
                        continue;
                    }
                    info!(
                        agent_id = %agent_id,
                        idempotency_key = %slot_key,
                        "Firing interval polling trigger"
                    );
                    match dispatch_interval_trigger(&runtime, &agent_id, every_secs, &slot_key).await
                    {
                        Ok(()) => {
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

pub(crate) fn spawn_once_trigger(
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

        // Durable deterministic idempotency guard + dedup window check so one-time triggers
        // NEVER fire twice across crashes between firing and archiving.
        let slot_key = once_slot_idempotency_key(&agent_id, target_utc);
        let dedup_since = target_utc - ChronoDuration::seconds(60);
        if !claim_scheduler_slot(&runtime, &slot_key, &agent_id, "once")
            || runtime
                .db
                .has_run_for_agent_since(&agent_id, dedup_since)
                .unwrap_or(false)
        {
            info!(
                agent_id = %agent_id,
                run_at = %target_utc.to_rfc3339(),
                idempotency_key = %slot_key,
                "One-time trigger already fired; archiving without re-firing"
            );
            if is_one_time {
                let _ = runtime.archive_automation_on_disk(&agent_id, true);
            }
            return;
        }

        info!(
            agent_id = %agent_id,
            run_at = %target_utc.to_rfc3339(),
            idempotency_key = %slot_key,
            "Firing one-time trigger"
        );
        dispatch_once_trigger(&runtime, &agent_id, target_utc, &slot_key).await;

        if is_one_time {
            if let Err(err) = runtime.archive_automation_on_disk(&agent_id, true) {
                warn!(agent_id = %agent_id, %err, "Failed to auto-archive one-time automation after firing");
            }
        }
    });
}
