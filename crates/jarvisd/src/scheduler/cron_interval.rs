use crate::db::missions::MissionListFilter;
use crate::scheduler::{
    claim_scheduler_slot, cron_slot_idempotency_key, interval_slot_idempotency_key,
    is_mission_guardrail_rejection, launch_scheduled_mission, once_slot_idempotency_key,
};
use crate::state::AgentRuntime;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, Local, Timelike, Utc, Weekday};
use cron::Schedule;
use jarvis_core::{
    BusEvent, CorrelationContext, EventKind, MissionSource, MissionStatus, RunStatus,
    SchedulerConfig,
};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tracing::{error, info, warn};

pub(crate) const CRON_MAX_SLEEP_CHUNK_MS: u64 = 60_000;
pub(crate) const CRON_MISSED_SLOT_GRACE_MINS: i64 = 15;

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

/// Returns the most recent cron slot in `(now - grace, now]` so a daemon restart or OS wake
/// within the grace window can recover a missed slot once without replaying ancient slots.
pub(crate) fn latest_missed_cron_slot(
    schedule: &Schedule,
    now: DateTime<Utc>,
    grace: ChronoDuration,
) -> Option<DateTime<Utc>> {
    let window_start = now - grace;
    schedule
        .after(&window_start)
        .take_while(|slot| *slot <= now)
        .last()
}

/// Computes the next bounded sleep chunk (in milliseconds, capped at `max_chunk_ms`) until
/// `target`. Returns `None` once `now >= target`, ensuring cron never fires before `target`.
pub(crate) fn next_cron_sleep_chunk_ms(
    now: DateTime<Utc>,
    target: DateTime<Utc>,
    max_chunk_ms: u64,
) -> Option<u64> {
    if now >= target {
        return None;
    }
    let remaining_ms = (target - now).num_milliseconds().max(1) as u64;
    Some(remaining_ms.min(max_chunk_ms.max(1)))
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

#[derive(Debug, Clone)]
pub(crate) enum IntervalDispatchTarget {
    Mission(String),
    Run(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IntervalOutcome {
    Completed,
    Failed,
    Neutral,
}

fn outcome_from_run_status(status: RunStatus) -> Option<IntervalOutcome> {
    match status {
        RunStatus::Completed => Some(IntervalOutcome::Completed),
        RunStatus::Failed => Some(IntervalOutcome::Failed),
        RunStatus::Canceled | RunStatus::Interrupted => Some(IntervalOutcome::Neutral),
        RunStatus::Running
        | RunStatus::WaitingApproval
        | RunStatus::WaitingInput
        | RunStatus::WaitingAuth => None,
    }
}

pub(crate) fn inspect_interval_target_outcome(
    rt: &AgentRuntime,
    target: &IntervalDispatchTarget,
) -> Option<IntervalOutcome> {
    match target {
        IntervalDispatchTarget::Run(run_id) => rt
            .db
            .get_run(run_id)
            .ok()
            .flatten()
            .and_then(|run| outcome_from_run_status(run.status)),
        IntervalDispatchTarget::Mission(mission_id) => {
            if let Ok(Some(mission)) = rt.db.get_mission(mission_id) {
                match mission.status {
                    MissionStatus::Completed => return Some(IntervalOutcome::Completed),
                    MissionStatus::Failed => return Some(IntervalOutcome::Failed),
                    MissionStatus::Canceled
                    | MissionStatus::Interrupted
                    | MissionStatus::PausedBudget => return Some(IntervalOutcome::Neutral),
                    _ => {}
                }
            }
            // Check latest step's run status so fast failures are detected even before the
            // mission watcher finishes transitioning the mission record.
            let latest_run_id = rt
                .db
                .list_mission_steps(mission_id)
                .ok()
                .and_then(|steps| steps.into_iter().rev().find_map(|s| s.run_id));
            latest_run_id
                .and_then(|rid| rt.db.get_run(&rid).ok().flatten())
                .and_then(|run| outcome_from_run_status(run.status))
        }
    }
}

async fn await_interval_target_outcome(
    rt: &AgentRuntime,
    target: &IntervalDispatchTarget,
    bus_rx: &mut broadcast::Receiver<BusEvent>,
    shutdown_rx: &mut watch::Receiver<bool>,
    gen_rx: &mut watch::Receiver<bool>,
    max_wait: Duration,
) -> Option<IntervalOutcome> {
    if let Some(outcome) = inspect_interval_target_outcome(rt, target) {
        return Some(outcome);
    }

    let deadline = tokio::time::Instant::now() + max_wait;
    let mut poll_interval = tokio::time::interval(Duration::from_millis(50));
    poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        if *shutdown_rx.borrow() || *gen_rx.borrow() {
            return None;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return inspect_interval_target_outcome(rt, target);
        }
        let remaining = deadline.saturating_duration_since(now);
        tokio::select! {
            _ = tokio::time::sleep(remaining) => {
                return inspect_interval_target_outcome(rt, target);
            }
            _ = poll_interval.tick() => {
                if let Some(outcome) = inspect_interval_target_outcome(rt, target) {
                    return Some(outcome);
                }
            }
            ev = bus_rx.recv() => {
                if let Ok(event) = ev {
                    if matches!(
                        event.kind,
                        EventKind::AgentRunCompleted
                            | EventKind::AgentRunFailed
                            | EventKind::AgentRunCanceled
                            | EventKind::MissionUpdated
                    ) {
                        if let Some(outcome) = inspect_interval_target_outcome(rt, target) {
                            return Some(outcome);
                        }
                    }
                }
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return None;
                }
            }
            _ = gen_rx.changed() => {
                if *gen_rx.borrow() {
                    return None;
                }
            }
        }
    }
}

fn apply_interval_outcome(
    agent_id: &str,
    rt: &AgentRuntime,
    consecutive_failures: &mut u32,
    outcome: IntervalOutcome,
) -> bool {
    match outcome {
        IntervalOutcome::Completed => {
            if *consecutive_failures > 0 {
                info!(
                    agent_id = %agent_id,
                    previous_failures = *consecutive_failures,
                    "Interval agent trigger recovered; resetting failure backoff"
                );
            }
            *consecutive_failures = 0;
            false
        }
        IntervalOutcome::Failed => {
            *consecutive_failures = consecutive_failures.saturating_add(1);
            let sched_cfg = rt.scheduler_config();
            let next_backoff = compute_backoff_secs(
                *consecutive_failures,
                sched_cfg.failure_backoff_base_secs,
                sched_cfg.failure_backoff_max_secs,
            );
            error!(
                agent_id = %agent_id,
                consecutive_failures = *consecutive_failures,
                backoff_secs = next_backoff,
                "Interval agent run failed; applying exponential backoff"
            );
            true
        }
        IntervalOutcome::Neutral => false,
    }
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
) -> anyhow::Result<IntervalDispatchTarget> {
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
            Ok(IntervalDispatchTarget::Mission(resp.mission.id))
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
            .map(|run| IntervalDispatchTarget::Run(run.id))
        }
    }
}

pub(crate) async fn dispatch_once_trigger(
    rt: &Arc<AgentRuntime>,
    agent_id: &str,
    target_utc: DateTime<Utc>,
    slot_key: &str,
) -> anyhow::Result<()> {
    let goal = format!(
        "Scheduled one-time run for `{agent_id}` at {}. Follow your AGENT.md runbook and report status.",
        target_utc.to_rfc3339()
    );
    match launch_scheduled_mission(rt, agent_id, "once", slot_key, goal, None, None).await {
        Ok(resp) => {
            if resp.mission.status == MissionStatus::Failed {
                let msg = resp
                    .mission
                    .error
                    .unwrap_or_else(|| "scheduled one-time mission failed at launch".to_string());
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
                    "One-time mission rejected by guardrail; skipping fallback trigger"
                );
                return Err(err);
            }
            warn!(
                agent_id = %agent_id,
                idempotency_key = %slot_key,
                %err,
                "Failed to create tracked Mission for one-time run; falling back to direct trigger"
            );
            rt.trigger_agent_with_fresh_thread(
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
            .map(|_| ())
            .map_err(|fallback_err| {
                error!(agent_id = %agent_id, %fallback_err, "One-time agent run failed");
                fallback_err
            })
        }
    }
}

fn maybe_fire_cron_slot(
    runtime: &Arc<AgentRuntime>,
    agent_id: &str,
    expression: &str,
    slot_utc: DateTime<Utc>,
    is_missed_recovery: bool,
) -> bool {
    if is_within_quiet_hours(Local::now(), &runtime.scheduler_config()) {
        info!(
            agent_id = %agent_id,
            slot = %slot_utc.to_rfc3339(),
            is_missed_recovery,
            "Skipping scheduled cron trigger during quiet hours"
        );
        return false;
    }
    if has_single_flight_blocker(runtime, agent_id, "cron") {
        return false;
    }
    let slot_key = cron_slot_idempotency_key(agent_id, slot_utc);
    if !claim_scheduler_slot(runtime, &slot_key, agent_id, "cron") {
        return false;
    }
    info!(
        agent_id = %agent_id,
        slot = %slot_utc.to_rfc3339(),
        idempotency_key = %slot_key,
        is_missed_recovery,
        "Firing scheduled cron trigger"
    );
    let rt = runtime.clone();
    let id = agent_id.to_string();
    let expr = expression.to_string();
    tokio::spawn(async move {
        dispatch_cron_trigger(&rt, &id, &expr, slot_utc, &slot_key).await;
    });
    true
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

        let grace = ChronoDuration::minutes(CRON_MISSED_SLOT_GRACE_MINS);
        let mut last_handled_slot: Option<DateTime<Utc>> = None;

        // Recover at most one recently missed cron slot within the 15-minute grace window on startup.
        if !(*shutdown_rx.borrow() || *gen_rx.borrow()) {
            let startup_now = Utc::now();
            if let Some(missed_slot) = latest_missed_cron_slot(&schedule, startup_now, grace) {
                maybe_fire_cron_slot(&runtime, &agent_id, &expression, missed_slot, true);
                last_handled_slot = Some(missed_slot);
            }
        }

        loop {
            if *shutdown_rx.borrow() || *gen_rx.borrow() {
                break;
            }
            let anchor = last_handled_slot
                .map(|slot| slot.max(Utc::now()))
                .unwrap_or_else(Utc::now);
            let next = match schedule.after(&anchor).next() {
                Some(dt) => dt,
                None => break,
            };

            // Bounded sleep chunks (<= 60s, millisecond precision) until Utc::now() >= next so
            // cron never fires early across quiet-hour boundaries and never drifts across OS suspend.
            let mut stopped = false;
            while let Some(chunk_ms) =
                next_cron_sleep_chunk_ms(Utc::now(), next, CRON_MAX_SLEEP_CHUNK_MS)
            {
                if *shutdown_rx.borrow() || *gen_rx.borrow() {
                    stopped = true;
                    break;
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(chunk_ms)) => {}
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            stopped = true;
                            break;
                        }
                    }
                    _ = gen_rx.changed() => {
                        if *gen_rx.borrow() {
                            stopped = true;
                            break;
                        }
                    }
                }
            }
            if stopped || *shutdown_rx.borrow() || *gen_rx.borrow() {
                break;
            }

            let woken_now = Utc::now();
            if woken_now - next > grace {
                // OS slept well past `next`; recover only the most recent slot within grace, if any.
                if let Some(recent_slot) = latest_missed_cron_slot(&schedule, woken_now, grace) {
                    maybe_fire_cron_slot(&runtime, &agent_id, &expression, recent_slot, true);
                    last_handled_slot = Some(recent_slot);
                } else {
                    warn!(
                        agent_id = %agent_id,
                        stale_slot = %next.to_rfc3339(),
                        "Skipping stale cron slot after clock jump / OS suspend"
                    );
                    last_handled_slot = Some(woken_now);
                }
                continue;
            }

            last_handled_slot = Some(next);
            maybe_fire_cron_slot(&runtime, &agent_id, &expression, next, false);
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
        let mut last_target: Option<IntervalDispatchTarget> = None;

        // Wait one full interval on startup so the daemon finishes booting cleanly first
        loop {
            if *shutdown_rx.borrow() || *gen_rx.borrow() {
                break;
            }

            // Reconcile terminal status of any previous run/mission before computing backoff.
            if let Some(ref target) = last_target {
                if let Some(outcome) = inspect_interval_target_outcome(&runtime, target) {
                    apply_interval_outcome(&agent_id, &runtime, &mut consecutive_failures, outcome);
                    last_target = None;
                }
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
                    // If the previously dispatched run/mission finished while we slept, apply its
                    // outcome first; if it failed, loop to honor the newly computed backoff delay.
                    if let Some(ref target) = last_target {
                        if let Some(outcome) = inspect_interval_target_outcome(&runtime, target) {
                            let failed = apply_interval_outcome(
                                &agent_id,
                                &runtime,
                                &mut consecutive_failures,
                                outcome,
                            );
                            last_target = None;
                            if failed {
                                continue;
                            }
                        }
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
                    let mut bus_rx = runtime.bus.subscribe();
                    match dispatch_interval_trigger(&runtime, &agent_id, every_secs, &slot_key).await
                    {
                        Ok(target) => {
                            let watch_window = Duration::from_secs(every_secs.clamp(1, 15));
                            if let Some(outcome) = await_interval_target_outcome(
                                &runtime,
                                &target,
                                &mut bus_rx,
                                &mut shutdown_rx,
                                &mut gen_rx,
                                watch_window,
                            )
                            .await
                            {
                                apply_interval_outcome(
                                    &agent_id,
                                    &runtime,
                                    &mut consecutive_failures,
                                    outcome,
                                );
                                last_target = None;
                            } else {
                                last_target = Some(target);
                            }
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
                                "Interval agent run failed at dispatch; applying exponential backoff"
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
        match dispatch_once_trigger(&runtime, &agent_id, target_utc, &slot_key).await {
            Ok(()) => {
                if is_one_time {
                    if let Err(err) = runtime.archive_automation_on_disk(&agent_id, true) {
                        warn!(agent_id = %agent_id, %err, "Failed to auto-archive one-time automation after firing");
                    }
                }
            }
            Err(err) => {
                warn!(
                    agent_id = %agent_id,
                    run_at = %target_utc.to_rfc3339(),
                    idempotency_key = %slot_key,
                    %err,
                    "One-time trigger dispatch failed; leaving automation unarchived"
                );
            }
        }
    });
}
