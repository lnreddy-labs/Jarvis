//! Phase 2 Two-Stage Hard Budget Engine & Live `MissionBudgetWatchdog` (`01-mission-schema.md` §4.3).
//!
//! - **Stage 1 (Pre-Flight Gate)**: Synchronous check before spawning any mission run or swarm worker.
//! - **Stage 2 (Live `MissionBudgetWatchdog`)**: Zero-lag `BudgetSignalRegistry` + `EventBus` lag-recovery
//!   + active-only wall-clock timer (strictly suspended during `waiting_approval` / `waiting_input`).

use crate::state::{AgentRuntime, BudgetSignal, CancelReason};
use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use jarvis_core::{
    BudgetBreachInfo, BudgetDimension, BusEvent, CorrelationContext, EventKind, GuardrailsConfig,
    MissionBudget, MissionRecord, MissionStatus, MissionStepStatus, MissionUsageSnapshot,
    RunStatus,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};
use tracing::{info, warn};

static ACTIVE_WATCHDOGS: OnceLock<StdMutex<HashMap<String, watch::Sender<bool>>>> = OnceLock::new();

fn active_watchdogs() -> &'static StdMutex<HashMap<String, watch::Sender<bool>>> {
    ACTIVE_WATCHDOGS.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub(crate) fn dimension_label(dim: BudgetDimension) -> &'static str {
    match dim {
        BudgetDimension::Tokens => "tokens",
        BudgetDimension::ToolCalls => "tool_calls",
        BudgetDimension::WallClockSecs => "wall_clock_secs",
        BudgetDimension::AiCredits => "ai_credits",
        BudgetDimension::PremiumRequests => "premium_requests",
        BudgetDimension::Workers => "workers",
    }
}

/// Evaluates all cumulative budget dimensions against `usage` and returns the first breached
/// dimension, if any. BYOK-honest: `max_ai_credits` and `max_premium_requests` are only enforced
/// when `usage.ai_credits` / `usage.premium_requests` are `Some(_)`.
pub fn evaluate_budget_breach(
    budget: &MissionBudget,
    usage: &MissionUsageSnapshot,
    run_id: Option<String>,
    now: DateTime<Utc>,
) -> Option<BudgetBreachInfo> {
    if let Some(max_tok) = budget.max_tokens {
        if usage.total_tokens >= max_tok {
            return Some(BudgetBreachInfo {
                dimension: BudgetDimension::Tokens,
                limit: max_tok as f64,
                observed: usage.total_tokens as f64,
                run_id,
                triggered_at: now,
            });
        }
    }
    if let Some(max_tools) = budget.max_tool_calls {
        if usage.tool_calls >= max_tools {
            return Some(BudgetBreachInfo {
                dimension: BudgetDimension::ToolCalls,
                limit: max_tools as f64,
                observed: usage.tool_calls as f64,
                run_id,
                triggered_at: now,
            });
        }
    }
    if let Some(max_secs) = budget.max_wall_clock_secs {
        let limit_ms = max_secs.saturating_mul(1000);
        if usage.elapsed_active_ms >= limit_ms {
            return Some(BudgetBreachInfo {
                dimension: BudgetDimension::WallClockSecs,
                limit: max_secs as f64,
                observed: (usage.elapsed_active_ms as f64) / 1000.0,
                run_id,
                triggered_at: now,
            });
        }
    }
    if let (Some(max_credits), Some(obs_credits)) = (budget.max_ai_credits, usage.ai_credits) {
        if obs_credits >= max_credits {
            return Some(BudgetBreachInfo {
                dimension: BudgetDimension::AiCredits,
                limit: max_credits,
                observed: obs_credits,
                run_id,
                triggered_at: now,
            });
        }
    }
    if let (Some(max_prem), Some(obs_prem)) = (budget.max_premium_requests, usage.premium_requests)
    {
        if obs_prem >= max_prem {
            return Some(BudgetBreachInfo {
                dimension: BudgetDimension::PremiumRequests,
                limit: max_prem,
                observed: obs_prem,
                run_id,
                triggered_at: now,
            });
        }
    }
    None
}

/// Computes the effective per-mission concurrent worker cap (`min(budget.max_workers, guardrails.max_concurrent_workers_per_mission)`)
/// and returns `(effective_cap, at_or_above_cap)`.
pub fn evaluate_worker_cap(
    budget: &MissionBudget,
    guardrails: &GuardrailsConfig,
    active_working_workers: u32,
) -> (u32, bool) {
    let global_cap = guardrails.max_concurrent_workers_per_mission.max(1);
    let effective = budget
        .max_workers
        .map(|w| w.max(1).min(global_cap))
        .unwrap_or(global_cap);
    (effective, active_working_workers >= effective)
}

/// Returns every configured dimension currently at or above `budget.warn_threshold_pct` (1..=99)
/// and below 100%.
pub fn evaluate_budget_warnings(
    budget: &MissionBudget,
    usage: &MissionUsageSnapshot,
) -> Vec<(BudgetDimension, f64, f64, u8)> {
    let threshold = budget.warn_threshold_pct.clamp(1, 99) as f64;
    let mut warnings = Vec::new();

    let mut check = |dim: BudgetDimension, limit: f64, observed: f64| {
        if limit <= 0.0 || observed <= 0.0 {
            return;
        }
        let pct = (observed / limit) * 100.0;
        if pct >= threshold && pct < 100.0 {
            warnings.push((dim, limit, observed, pct.floor().min(99.0) as u8));
        }
    };

    if let Some(max_tok) = budget.max_tokens {
        check(
            BudgetDimension::Tokens,
            max_tok as f64,
            usage.total_tokens as f64,
        );
    }
    if let Some(max_tools) = budget.max_tool_calls {
        check(
            BudgetDimension::ToolCalls,
            max_tools as f64,
            usage.tool_calls as f64,
        );
    }
    if let Some(max_secs) = budget.max_wall_clock_secs {
        check(
            BudgetDimension::WallClockSecs,
            max_secs as f64,
            (usage.elapsed_active_ms as f64) / 1000.0,
        );
    }
    if let (Some(max_credits), Some(obs_credits)) = (budget.max_ai_credits, usage.ai_credits) {
        check(BudgetDimension::AiCredits, max_credits, obs_credits);
    }
    if let (Some(max_prem), Some(obs_prem)) = (budget.max_premium_requests, usage.premium_requests)
    {
        check(BudgetDimension::PremiumRequests, max_prem, obs_prem);
    }

    warnings
}

/// Stage 1 Pre-Flight Budget Gate (`01-mission-schema.md` §4.3).
/// Recomputes authoritative usage from SQLite and refuses launch if any budget cap is breached,
/// transitioning the mission cleanly to `paused_budget` and emitting `MissionBudgetExceeded`.
pub async fn check_preflight_budget(
    rt: &Arc<AgentRuntime>,
    mission_id: &str,
) -> Result<MissionUsageSnapshot> {
    let mission = rt
        .db
        .get_mission(mission_id)?
        .ok_or_else(|| anyhow!("mission `{mission_id}` not found"))?;
    let usage = rt.db.recompute_mission_usage(mission_id)?;

    if !rt.guardrails_config().budgets_enabled {
        return Ok(usage);
    }

    if let Some(breach) = evaluate_budget_breach(&mission.budget, &usage, None, Utc::now()) {
        let _ = enforce_budget_pause(rt, mission_id, breach.clone(), "preflight").await;
        return Err(anyhow!(
            "budget_exceeded: mission `{mission_id}` breached `{}` ({:.2} / {:.2})",
            dimension_label(breach.dimension),
            breach.observed,
            breach.limit
        ));
    }
    Ok(usage)
}

/// Executes the authoritative Hard Breach Enforcement Sequence (`01-mission-schema.md` §4.3):
/// 1. Atomically transitions `missions` -> `paused_budget` (guarding against concurrent duplicate triggers).
/// 2. Cancels all active runs belonging to `mission_id` with `CancelReason::BudgetExceeded`
///    and calls `harness.cancel_session(...)` (10s timeout per session).
/// 3. Marks running/waiting `mission_steps` -> `PausedBudget`.
/// 4. If linked to a swarm, pauses the swarm and marks working/blocked workers `stopped`
///    (with summary preventing auto-retry).
/// 5. Appends `mission_events(kind='budget_paused')` and publishes durable
///    `EventKind::MissionBudgetExceeded` + `EventKind::MissionUpdated`.
pub async fn enforce_budget_pause(
    rt: &Arc<AgentRuntime>,
    mission_id: &str,
    breach: BudgetBreachInfo,
    actor: &str,
) -> Result<Option<MissionRecord>> {
    let Some(current) = rt.db.get_mission(mission_id)? else {
        return Ok(None);
    };

    // Guard against duplicate triggers once already paused or terminal
    if current.status == MissionStatus::PausedBudget || current.status.is_terminal() {
        stop_mission_budget_watchdog(rt, mission_id);
        return Ok(Some(current));
    }

    let pause_reason = format!(
        "Paused: mission budget exceeded (`{}`: {:.0} / {:.0})",
        dimension_label(breach.dimension),
        breach.observed,
        breach.limit
    );

    let (prev_status, updated) = match rt.db.transition_mission_status(
        mission_id,
        MissionStatus::PausedBudget,
        Some(Some(&pause_reason)),
        Some(Some(&breach)),
        None,
        None,
    ) {
        Ok(res) => res,
        Err(err) => {
            warn!(mission_id = %mission_id, %err, "Skipping duplicate/invalid budget pause transition");
            return Ok(rt.db.get_mission(mission_id).ok().flatten());
        }
    };

    // Stop any live watchdog for this mission
    stop_mission_budget_watchdog(rt, mission_id);

    // Cancel all active runs belonging to this mission with typed `CancelReason::BudgetExceeded`
    let canceled_runs = rt.cancel_mission_runs(
        mission_id,
        CancelReason::BudgetExceeded(breach.clone()),
    );
    for (run_id, maybe_sid) in &canceled_runs {
        rt.clear_pending_for_run(run_id);
        if let Some(session_id) = maybe_sid {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                rt.harness.cancel_session(session_id, None),
            )
            .await;
        }
    }

    // Mark active/waiting mission steps as `paused_budget`
    if let Ok(steps) = rt.db.list_mission_steps(mission_id) {
        for step in steps {
            if matches!(
                step.status,
                MissionStepStatus::Running
                    | MissionStepStatus::WaitingApproval
                    | MissionStepStatus::WaitingInput
            ) {
                if let Ok(Some(updated_step)) = rt.db.update_mission_step(
                    &step.id,
                    Some(MissionStepStatus::PausedBudget),
                    None,
                    0,
                    Some(&pause_reason),
                    None,
                ) {
                    let _ = rt.bus.publish(
                        BusEvent::new(
                            format!("mission.{mission_id}.step"),
                            EventKind::MissionStepUpdated,
                            Some(updated_step.agent_id.clone()),
                            updated_step.thread_id.clone(),
                            updated_step.run_id.clone(),
                            CorrelationContext {
                                correlation_id: updated.correlation_id.clone(),
                                hop_count: 0,
                                causation_event_id: None,
                            },
                            json!({ "mission_id": mission_id, "step": updated_step }),
                        )
                        .with_mission_id(Some(mission_id.to_string())),
                    );
                }
            }
        }
    }

    // Pause linked swarm and stop active/blocked workers so auto-retry cannot respawn them
    if let Some(ref sid) = updated.swarm_id {
        let _ = rt.db.update_swarm_status(sid, "paused");
        if let Ok(workers) = rt.db.list_swarm_workers(sid) {
            for w in workers {
                if matches!(w.status.as_str(), "working" | "blocked") {
                    if let Ok(Some(updated_worker)) = rt.db.update_swarm_worker_state(
                        &w.id,
                        Some("stopped"),
                        Some(None),
                        None,
                        Some(Some("Paused: mission budget exceeded")),
                    ) {
                        let _ = rt.bus.publish(
                            BusEvent::new(
                                format!("swarm.{sid}.worker"),
                                EventKind::SwarmWorkerUpdated,
                                Some(updated_worker.agent_id.clone()),
                                Some(updated_worker.thread_id.clone()),
                                None,
                                CorrelationContext::root(),
                                json!({ "swarm_id": sid, "worker": updated_worker }),
                            )
                            .with_mission_id(Some(mission_id.to_string())),
                        );
                    }
                }
            }
        }
        let _ = rt.db.post_swarm_message(
            sid,
            "watchdog",
            &[],
            &format!("[budget_paused] {pause_reason}"),
            "update",
        );
    }

    let _ = rt.db.append_mission_event(
        mission_id,
        "budget_paused",
        actor,
        Some(prev_status),
        Some(MissionStatus::PausedBudget),
        breach.run_id.as_deref(),
        None,
        &pause_reason,
        json!({
            "dimension": breach.dimension,
            "limit": breach.limit,
            "observed": breach.observed,
            "canceled_runs": canceled_runs.len(),
        }),
    );

    let corr = CorrelationContext {
        correlation_id: updated.correlation_id.clone(),
        hop_count: 0,
        causation_event_id: None,
    };

    let _ = rt.bus.publish(
        BusEvent::new(
            format!("mission.{mission_id}.budget.exceeded"),
            EventKind::MissionBudgetExceeded,
            Some(updated.owner_agent_id.clone()),
            updated.coordinator_thread_id.clone(),
            breach.run_id.clone(),
            corr.clone(),
            json!({
                "mission_id": mission_id,
                "breach": breach,
                "mission": updated,
            }),
        )
        .with_mission_id(Some(mission_id.to_string())),
    );

    let _ = rt.bus.publish(
        BusEvent::new(
            format!("mission.{mission_id}.updated"),
            EventKind::MissionUpdated,
            Some(updated.owner_agent_id.clone()),
            updated.coordinator_thread_id.clone(),
            breach.run_id.clone(),
            corr,
            json!({
                "mission": updated,
                "from_status": prev_status,
                "to_status": MissionStatus::PausedBudget,
                "reason": pause_reason,
            }),
        )
        .with_mission_id(Some(mission_id.to_string())),
    );

    info!(
        mission_id = %mission_id,
        dimension = %dimension_label(breach.dimension),
        observed = breach.observed,
        limit = breach.limit,
        canceled_runs = canceled_runs.len(),
        "Mission paused due to hard budget breach"
    );

    Ok(Some(updated))
}

/// Stops any active `MissionBudgetWatchdog` task for `mission_id` and unregisters its signal channel.
pub fn stop_mission_budget_watchdog(rt: &AgentRuntime, mission_id: &str) {
    if let Ok(mut guard) = active_watchdogs().lock() {
        if let Some(tx) = guard.remove(mission_id) {
            let _ = tx.send(true);
        }
    }
    rt.budget_signals.unregister(mission_id);
}

/// Spawns the Stage 2 live `MissionBudgetWatchdog` for a `running` mission using the default 500ms tick.
pub fn spawn_mission_budget_watchdog(rt: Arc<AgentRuntime>, mission_id: String) {
    spawn_mission_budget_watchdog_with_tick(rt, mission_id, Duration::from_millis(500));
}

/// Spawns the Stage 2 live `MissionBudgetWatchdog` with a configurable tick interval (handy for fast tests).
pub fn spawn_mission_budget_watchdog_with_tick(
    rt: Arc<AgentRuntime>,
    mission_id: String,
    tick_duration: Duration,
) {
    // Supersede any existing watchdog for this mission cleanly
    let (stop_tx, mut stop_rx) = watch::channel(false);
    {
        let mut guard = active_watchdogs()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(old_tx) = guard.insert(mission_id.clone(), stop_tx) {
            let _ = old_tx.send(true);
        }
    }

    let mut signal_rx = rt.budget_signals.register(&mission_id);
    let mut bus_rx = rt.bus.subscribe();

    tokio::spawn(async move {
        let initial_mission = match rt.db.get_mission(&mission_id) {
            Ok(Some(m)) if m.status.is_active() => m,
            _ => {
                rt.budget_signals.unregister(&mission_id);
                return;
            }
        };

        let mut usage = rt
            .db
            .recompute_mission_usage(&mission_id)
            .unwrap_or_else(|_| initial_mission.usage.clone());
        let mut warned_dims: HashSet<BudgetDimension> = HashSet::new();
        let mut paused_human_runs: HashSet<String> = HashSet::new();
        let mut is_wall_clock_suspended = matches!(
            initial_mission.status,
            MissionStatus::WaitingApproval | MissionStatus::WaitingInput
        );
        let mut last_active_instant = Instant::now();
        let mut last_checkpoint_instant = Instant::now();
        let mut ticker = tokio::time::interval(tick_duration.max(Duration::from_millis(25)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        break;
                    }
                }
                maybe_signal = signal_rx.recv() => {
                    let Some(signal) = maybe_signal else {
                        break;
                    };
                    let Some(mission) = rt.db.get_mission(&mission_id).ok().flatten() else {
                        break;
                    };
                    if !mission.status.is_active() {
                        break;
                    }
                    let trigger_run_id: Option<String> = match signal {
                        BudgetSignal::ToolCallStarted { run_id, .. } => {
                            usage.tool_calls = usage.tool_calls.saturating_add(1);
                            Some(run_id)
                        }
                        BudgetSignal::UsageRecorded {
                            run_id,
                            input_tokens,
                            output_tokens,
                            ai_credits,
                            premium_requests,
                        } => {
                            usage.calls = usage.calls.saturating_add(1);
                            usage.input_tokens = usage.input_tokens.saturating_add(input_tokens);
                            usage.output_tokens = usage.output_tokens.saturating_add(output_tokens);
                            usage.total_tokens = usage.input_tokens.saturating_add(usage.output_tokens);
                            if let Some(c) = ai_credits.filter(|v| v.is_finite() && *v >= 0.0) {
                                usage.ai_credits = Some(usage.ai_credits.unwrap_or(0.0) + c);
                            }
                            if let Some(p) = premium_requests.filter(|v| v.is_finite() && *v >= 0.0) {
                                usage.premium_requests = Some(usage.premium_requests.unwrap_or(0.0) + p);
                            }
                            Some(run_id)
                        }
                        BudgetSignal::RunPausedForHuman { run_id } => {
                            if !is_wall_clock_suspended {
                                let delta_ms = last_active_instant.elapsed().as_millis() as u64;
                                usage.elapsed_active_ms = usage.elapsed_active_ms.saturating_add(delta_ms);
                                let _ = rt.db.update_mission_usage_snapshot(&mission_id, &usage);
                                last_checkpoint_instant = Instant::now();
                            }
                            paused_human_runs.insert(run_id);
                            if all_active_runs_blocked_on_human(&rt, &mission_id, &paused_human_runs) {
                                is_wall_clock_suspended = true;
                                sync_mission_human_wait_status(&rt, &mission_id);
                            }
                            continue;
                        }
                        BudgetSignal::RunResumedFromHuman { run_id } => {
                            paused_human_runs.remove(&run_id);
                            if is_wall_clock_suspended {
                                is_wall_clock_suspended = false;
                                last_active_instant = Instant::now();
                                sync_mission_resume_from_human_wait(&rt, &mission_id);
                            }
                            continue;
                        }
                    };

                    if !is_wall_clock_suspended {
                        let delta_ms = last_active_instant.elapsed().as_millis() as u64;
                        last_active_instant = Instant::now();
                        usage.elapsed_active_ms = usage.elapsed_active_ms.saturating_add(delta_ms);
                    }

                    let _ = rt.db.update_mission_usage_snapshot(&mission_id, &usage);
                    emit_usage_snapshot(&rt, &mission, &usage);
                    if rt.guardrails_config().budgets_enabled {
                        emit_new_budget_warnings(&rt, &mission, &usage, &mut warned_dims);

                        if let Some(breach) = evaluate_budget_breach(&mission.budget, &usage, trigger_run_id, Utc::now()) {
                            let _ = enforce_budget_pause(&rt, &mission_id, breach, "watchdog").await;
                            break;
                        }
                    }
                }
                bus_res = bus_rx.recv() => {
                    match bus_res {
                        Ok(ev) if ev.mission_id.as_deref() == Some(mission_id.as_str()) => {
                            match ev.kind {
                                EventKind::ApprovalRequested | EventKind::ClarificationRequested => {
                                    if let Some(rid) = ev.run_id {
                                        if !is_wall_clock_suspended {
                                            let delta_ms = last_active_instant.elapsed().as_millis() as u64;
                                            usage.elapsed_active_ms = usage.elapsed_active_ms.saturating_add(delta_ms);
                                            let _ = rt.db.update_mission_usage_snapshot(&mission_id, &usage);
                                            last_checkpoint_instant = Instant::now();
                                        }
                                        paused_human_runs.insert(rid);
                                        if all_active_runs_blocked_on_human(&rt, &mission_id, &paused_human_runs) {
                                            is_wall_clock_suspended = true;
                                            sync_mission_human_wait_status(&rt, &mission_id);
                                        }
                                    }
                                }
                                EventKind::ApprovalDecided | EventKind::ClarificationAnswered => {
                                    if let Some(rid) = ev.run_id {
                                        paused_human_runs.remove(&rid);
                                    }
                                    if is_wall_clock_suspended {
                                        is_wall_clock_suspended = false;
                                        last_active_instant = Instant::now();
                                        sync_mission_resume_from_human_wait(&rt, &mission_id);
                                    }
                                }
                                EventKind::MissionUpdated => {
                                    if let Ok(Some(m)) = rt.db.get_mission(&mission_id) {
                                        if !m.status.is_active() {
                                            break;
                                        }
                                        let now_waiting = matches!(
                                            m.status,
                                            MissionStatus::WaitingApproval | MissionStatus::WaitingInput
                                        );
                                        if now_waiting && !is_wall_clock_suspended {
                                            let delta_ms = last_active_instant.elapsed().as_millis() as u64;
                                            usage.elapsed_active_ms = usage.elapsed_active_ms.saturating_add(delta_ms);
                                            is_wall_clock_suspended = true;
                                        } else if !now_waiting && is_wall_clock_suspended {
                                            is_wall_clock_suspended = false;
                                            last_active_instant = Instant::now();
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(mission_id = %mission_id, skipped, "MissionBudgetWatchdog lagged on EventBus; reconciling from SQLite");
                            if let Ok(Some(mission)) = rt.db.get_mission(&mission_id) {
                                if !mission.status.is_active() {
                                    break;
                                }
                                if let Ok(reconciled) = rt.db.recompute_mission_usage(&mission_id) {
                                    usage = reconciled;
                                    emit_usage_snapshot(&rt, &mission, &usage);
                                    if rt.guardrails_config().budgets_enabled {
                                        emit_new_budget_warnings(&rt, &mission, &usage, &mut warned_dims);
                                        if let Some(breach) = evaluate_budget_breach(&mission.budget, &usage, None, Utc::now()) {
                                            let _ = enforce_budget_pause(&rt, &mission_id, breach, "watchdog").await;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                        _ => {}
                    }
                }
                _ = ticker.tick() => {
                    let Some(mission) = rt.db.get_mission(&mission_id).ok().flatten() else {
                        break;
                    };
                    if !mission.status.is_active() {
                        break;
                    }

                    // Keep suspension flag aligned with DB status as well
                    let db_waiting = matches!(
                        mission.status,
                        MissionStatus::WaitingApproval | MissionStatus::WaitingInput
                    );
                    if db_waiting {
                        if !is_wall_clock_suspended {
                            is_wall_clock_suspended = true;
                        }
                        last_active_instant = Instant::now();
                        continue;
                    }

                    if is_wall_clock_suspended {
                        // Do NOT advance active wall-clock time while parked on human input/approval
                        last_active_instant = Instant::now();
                        continue;
                    }

                    let delta_ms = last_active_instant.elapsed().as_millis() as u64;
                    last_active_instant = Instant::now();
                    usage.elapsed_active_ms = usage.elapsed_active_ms.saturating_add(delta_ms);

                    if last_checkpoint_instant.elapsed() >= Duration::from_secs(5) {
                        let _ = rt.db.update_mission_usage_snapshot(&mission_id, &usage);
                        emit_usage_snapshot(&rt, &mission, &usage);
                        last_checkpoint_instant = Instant::now();
                    }

                    if rt.guardrails_config().budgets_enabled {
                        emit_new_budget_warnings(&rt, &mission, &usage, &mut warned_dims);

                        if let Some(breach) = evaluate_budget_breach(&mission.budget, &usage, None, Utc::now()) {
                            let _ = rt.db.update_mission_usage_snapshot(&mission_id, &usage);
                            let _ = enforce_budget_pause(&rt, &mission_id, breach, "watchdog").await;
                            break;
                        }
                    }
                }
            }
        }

        // Clean up registry slot only if we are still the active watchdog for this mission
        if let Ok(mut guard) = active_watchdogs().lock() {
            if guard
                .get(&mission_id)
                .is_some_and(|tx| tx.is_closed() || *tx.borrow())
            {
                guard.remove(&mission_id);
            }
        }
        rt.budget_signals.unregister(&mission_id);
    });
}

fn all_active_runs_blocked_on_human(
    rt: &AgentRuntime,
    mission_id: &str,
    paused_human_runs: &HashSet<String>,
) -> bool {
    let Ok(runs) = rt.db.list_runs_for_mission(mission_id) else {
        return true;
    };
    let active_runs: Vec<_> = runs
        .into_iter()
        .filter(|r| {
            matches!(
                r.status,
                RunStatus::Running | RunStatus::WaitingApproval | RunStatus::WaitingInput
            )
        })
        .collect();
    if active_runs.is_empty() {
        return !paused_human_runs.is_empty();
    }
    active_runs.iter().all(|r| {
        matches!(r.status, RunStatus::WaitingApproval | RunStatus::WaitingInput)
            || paused_human_runs.contains(&r.id)
    })
}

fn sync_mission_human_wait_status(rt: &AgentRuntime, mission_id: &str) {
    let Ok(Some(mission)) = rt.db.get_mission(mission_id) else {
        return;
    };
    if mission.status != MissionStatus::Running {
        return;
    }
    let has_pending_approval = rt
        .db
        .list_approvals_for_mission(mission_id, true)
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let has_pending_clarification = rt
        .db
        .list_clarifications_for_mission(mission_id, true)
        .map(|v| !v.is_empty())
        .unwrap_or(false);

    let next_status = if has_pending_approval {
        Some(MissionStatus::WaitingApproval)
    } else if has_pending_clarification {
        Some(MissionStatus::WaitingInput)
    } else {
        None
    };

    if let Some(target) = next_status {
        if let Ok((prev, updated)) = rt.db.transition_mission_status(
            mission_id,
            target,
            None,
            None,
            None,
            None,
        ) {
            let reason = if target == MissionStatus::WaitingApproval {
                "Waiting for human approval"
            } else {
                "Waiting for human input"
            };
            let _ = rt.bus.publish(
                BusEvent::new(
                    format!("mission.{mission_id}.updated"),
                    EventKind::MissionUpdated,
                    Some(updated.owner_agent_id.clone()),
                    updated.coordinator_thread_id.clone(),
                    None,
                    CorrelationContext {
                        correlation_id: updated.correlation_id.clone(),
                        hop_count: 0,
                        causation_event_id: None,
                    },
                    json!({
                        "mission": updated,
                        "from_status": prev,
                        "to_status": target,
                        "reason": reason,
                    }),
                )
                .with_mission_id(Some(mission_id.to_string())),
            );
        }
    }
}

fn sync_mission_resume_from_human_wait(rt: &AgentRuntime, mission_id: &str) {
    let Ok(Some(mission)) = rt.db.get_mission(mission_id) else {
        return;
    };
    if !matches!(
        mission.status,
        MissionStatus::WaitingApproval | MissionStatus::WaitingInput
    ) {
        return;
    }
    if let Ok((prev, updated)) = rt.db.transition_mission_status(
        mission_id,
        MissionStatus::Running,
        Some(None),
        None,
        None,
        None,
    ) {
        let _ = rt.bus.publish(
            BusEvent::new(
                format!("mission.{mission_id}.updated"),
                EventKind::MissionUpdated,
                Some(updated.owner_agent_id.clone()),
                updated.coordinator_thread_id.clone(),
                None,
                CorrelationContext {
                    correlation_id: updated.correlation_id.clone(),
                    hop_count: 0,
                    causation_event_id: None,
                },
                json!({
                    "mission": updated,
                    "from_status": prev,
                    "to_status": MissionStatus::Running,
                    "reason": "Resumed after human response",
                }),
            )
            .with_mission_id(Some(mission_id.to_string())),
        );
    }
}

fn emit_usage_snapshot(
    rt: &AgentRuntime,
    mission: &MissionRecord,
    usage: &MissionUsageSnapshot,
) {
    rt.bus.publish_ephemeral(
        BusEvent::new(
            format!("mission.{}.usage", mission.id),
            EventKind::MissionUsageUpdated,
            Some(mission.owner_agent_id.clone()),
            mission.coordinator_thread_id.clone(),
            None,
            CorrelationContext {
                correlation_id: mission.correlation_id.clone(),
                hop_count: 0,
                causation_event_id: None,
            },
            json!({
                "mission_id": mission.id,
                "usage": usage,
                "budget": mission.budget,
            }),
        )
        .with_mission_id(Some(mission.id.clone())),
    );
}

fn emit_new_budget_warnings(
    rt: &AgentRuntime,
    mission: &MissionRecord,
    usage: &MissionUsageSnapshot,
    warned_dims: &mut HashSet<BudgetDimension>,
) {
    for (dim, limit, observed, pct) in evaluate_budget_warnings(&mission.budget, usage) {
        if !warned_dims.insert(dim) {
            continue;
        }
        let summary = format!(
            "Mission `{}` reached {}% of `{}` budget ({:.0} / {:.0})",
            mission.title,
            pct,
            dimension_label(dim),
            observed,
            limit
        );
        let _ = rt.db.append_mission_event(
            &mission.id,
            "budget_warning",
            "watchdog",
            None,
            None,
            None,
            None,
            &summary,
            json!({
                "dimension": dim,
                "limit": limit,
                "observed": observed,
                "pct": pct,
            }),
        );
        let _ = rt.bus.publish(
            BusEvent::new(
                format!("mission.{}.budget.warning", mission.id),
                EventKind::MissionBudgetWarning,
                Some(mission.owner_agent_id.clone()),
                mission.coordinator_thread_id.clone(),
                None,
                CorrelationContext {
                    correlation_id: mission.correlation_id.clone(),
                    hop_count: 0,
                    causation_event_id: None,
                },
                json!({
                    "mission_id": mission.id,
                    "dimension": dim,
                    "limit": limit,
                    "observed": observed,
                    "pct": pct,
                }),
            )
            .with_mission_id(Some(mission.id.clone())),
        );
    }
}
