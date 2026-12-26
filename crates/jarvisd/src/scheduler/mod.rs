pub(crate) mod continuity;
mod cron_interval;
mod events;
mod librarian;
mod reminders;
mod watch_folder;

#[cfg(test)]
mod tests;

pub use cron_interval::parse_cron_schedule;
#[cfg(test)]
pub use cron_interval::{compute_backoff_secs, is_within_quiet_hours};
pub use events::event_topic_matches;
#[cfg(test)]
pub use watch_folder::filename_matches_watch_patterns;

use crate::missions::MissionService;
use crate::state::{AgentRuntime, SchedulerPort};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use jarvis_core::{
    AgentDefinition, CreateMissionRequest, MissionMode, MissionSource, TriggerSpec,
};
use ring::digest::{digest, SHA256};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tracing::{info, warn};

struct SchedulerInner {
    runtime: Option<Weak<AgentRuntime>>,
    shutdown_rx: Option<watch::Receiver<bool>>,
    active_handles: HashMap<String, (String /* fingerprint */, watch::Sender<bool>)>,
    generation_id: u64,
}

fn trigger_fingerprint(trigger: &TriggerSpec) -> String {
    serde_json::to_string(trigger).unwrap_or_else(|_| format!("{trigger:?}"))
}

/// Live, dynamically-reconcilable scheduler for cron, interval, once, watch-folder, and event-bus triggers.
/// Whenever automations or AGENT.md files are created, modified, toggled, or deleted,
/// calling `reconcile()` diffs per-trigger fingerprints and only stops/respawns changed or
/// removed triggers while preserving untouched agents' live timers, backoff, debounce, and
/// EventBus subscriptions.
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
                active_handles: HashMap::new(),
                generation_id: 0,
            }),
            interval_next_runs: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn start(&self, runtime: Arc<AgentRuntime>, shutdown_rx: watch::Receiver<bool>) {
        reminders::spawn_task_reminder_loop(runtime.clone(), shutdown_rx.clone());
        librarian::spawn_wiki_librarian_loop(runtime.clone(), shutdown_rx.clone());
        continuity::spawn_continuity_loop(Arc::clone(&runtime), shutdown_rx.clone());
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.runtime = Some(Arc::downgrade(&runtime));
            guard.shutdown_rx = Some(shutdown_rx);
        }
        self.reconcile();
    }

    pub fn reconcile(&self) {
        let (runtime, shutdown_rx) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(rt_weak) = guard.runtime.as_ref() else {
                return;
            };
            let Some(rt) = rt_weak.upgrade() else {
                return;
            };
            let Some(shutdown_rx) = guard.shutdown_rx.clone() else {
                return;
            };
            (rt, shutdown_rx)
        };

        let agents: Vec<AgentDefinition> = {
            let guard = runtime.agents.read().unwrap_or_else(|e| e.into_inner());
            guard.values().cloned().collect()
        };

        let mut desired: HashMap<String, (String, String, TriggerSpec)> = HashMap::new();
        for agent in agents {
            if !agent.meta.enabled || agent.meta.archived || agent.meta.draft {
                continue;
            }
            for (idx, trigger) in agent.meta.triggers.iter().enumerate() {
                if matches!(trigger, TriggerSpec::Manual) {
                    continue;
                }
                let key = format!("{}:{}", agent.meta.id, idx);
                let fp = trigger_fingerprint(trigger);
                desired.insert(key, (fp, agent.meta.id.clone(), trigger.clone()));
            }
        }

        let (gen_id, active_triggers, kept_triggers, stopped_count, to_spawn) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut stopped_keys: Vec<String> = Vec::new();

            let stale_keys: Vec<String> = guard
                .active_handles
                .iter()
                .filter_map(|(key, (existing_fp, _))| match desired.get(key) {
                    Some((desired_fp, _, _)) if desired_fp == existing_fp => None,
                    _ => Some(key.clone()),
                })
                .collect();

            for key in stale_keys {
                if let Some((_, stop_tx)) = guard.active_handles.remove(&key) {
                    let _ = stop_tx.send(true);
                    stopped_keys.push(key);
                }
            }

            if !stopped_keys.is_empty() {
                if let Ok(mut next_map) = self.interval_next_runs.write() {
                    for key in &stopped_keys {
                        next_map.remove(key);
                    }
                }
            }

            let mut kept_triggers = 0usize;
            let mut to_spawn: Vec<(String, String, TriggerSpec, watch::Receiver<bool>)> =
                Vec::new();
            for (key, (fp, agent_id, trigger)) in desired {
                if guard.active_handles.contains_key(&key) {
                    kept_triggers += 1;
                    continue;
                }
                let (stop_tx, stop_rx) = watch::channel(false);
                guard.active_handles.insert(key.clone(), (fp, stop_tx));
                to_spawn.push((key, agent_id, trigger, stop_rx));
            }

            guard.generation_id += 1;
            (
                guard.generation_id,
                guard.active_handles.len(),
                kept_triggers,
                stopped_keys.len(),
                to_spawn,
            )
        };

        let spawned_count = to_spawn.len();
        for (key, agent_id, trigger, stop_rx) in to_spawn {
            match trigger {
                TriggerSpec::Cron { expression } => {
                    cron_interval::spawn_cron_trigger(
                        agent_id,
                        expression,
                        runtime.clone(),
                        shutdown_rx.clone(),
                        stop_rx,
                    );
                }
                TriggerSpec::Interval { every_secs } => {
                    let interval_secs = every_secs.max(15);
                    cron_interval::spawn_interval_trigger(
                        agent_id,
                        key,
                        interval_secs,
                        runtime.clone(),
                        self.interval_next_runs.clone(),
                        shutdown_rx.clone(),
                        stop_rx,
                    );
                }
                TriggerSpec::Event { topic } => {
                    events::spawn_event_trigger(
                        agent_id,
                        topic,
                        runtime.clone(),
                        shutdown_rx.clone(),
                        stop_rx,
                    );
                }
                TriggerSpec::WatchFolder {
                    path,
                    patterns,
                    debounce_secs,
                } => {
                    watch_folder::spawn_watch_folder_trigger(
                        agent_id,
                        path,
                        patterns,
                        debounce_secs,
                        runtime.clone(),
                        shutdown_rx.clone(),
                        stop_rx,
                    );
                }
                TriggerSpec::Once { run_at } => {
                    cron_interval::spawn_once_trigger(
                        agent_id,
                        run_at,
                        runtime.clone(),
                        shutdown_rx.clone(),
                        stop_rx,
                    );
                }
                TriggerSpec::Manual => {}
            }
        }

        info!(
            generation = gen_id,
            active_triggers,
            kept = kept_triggers,
            spawned = spawned_count,
            stopped = stopped_count,
            "Reconciled live automation scheduler"
        );
    }

    /// Compute the earliest upcoming execution timestamp for an enabled, non-archived, non-draft
    /// agent across all of its active cron, interval, and one-time triggers.
    pub fn next_run_for_agent(&self, agent: &AgentDefinition) -> Option<DateTime<Utc>> {
        if !agent.meta.enabled || agent.meta.archived || agent.meta.draft {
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
                TriggerSpec::Event { .. }
                | TriggerSpec::WatchFolder { .. }
                | TriggerSpec::Manual => None,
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

impl SchedulerPort for SchedulerManager {
    fn reconcile(&self) {
        SchedulerManager::reconcile(self);
    }

    fn next_run_for_agent(&self, agent: &AgentDefinition) -> Option<DateTime<Utc>> {
        SchedulerManager::next_run_for_agent(self, agent)
    }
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
            TriggerSpec::WatchFolder { path, .. } => {
                let trimmed = path.trim();
                if trimmed.is_empty() {
                    return Err("watch-folder trigger `path` cannot be empty".to_string());
                }
                if trimmed.contains('\0')
                    || trimmed.chars().any(|c| c.is_control())
                    || trimmed
                        .chars()
                        .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
                {
                    return Err(format!(
                        "invalid watch-folder trigger `path`: `{path}`"
                    ));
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

// ---------------------------------------------------------------------------
// Deterministic Idempotency Slot Keys & Mission Tracking (`01-mission-schema.md` §4.1)
// ---------------------------------------------------------------------------

fn sha256_hex_prefix(input: &str, hex_chars: usize) -> String {
    let hash = digest(&SHA256, input.as_bytes());
    let mut out = String::with_capacity(hex_chars);
    for byte in hash.as_ref() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
        if out.len() >= hex_chars {
            out.truncate(hex_chars);
            break;
        }
    }
    out
}

/// Deterministic slot idempotency key for scheduled cron triggers:
/// `sched:cron:<agent_id>:<slot_rfc3339>`.
pub fn cron_slot_idempotency_key(agent_id: &str, slot_utc: DateTime<Utc>) -> String {
    format!(
        "sched:cron:{}:{}",
        agent_id.trim(),
        slot_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    )
}

/// Deterministic slot idempotency key for scheduled interval triggers:
/// `sched:interval:<agent_id>:<slot_bucket>`.
pub fn interval_slot_idempotency_key(
    agent_id: &str,
    fired_utc: DateTime<Utc>,
    every_secs: u64,
) -> String {
    let denom = every_secs.max(1) as i64;
    let bucket = fired_utc.timestamp().div_euclid(denom);
    format!("sched:interval:{}:{bucket}", agent_id.trim())
}

/// Deterministic slot idempotency key for one-time triggers:
/// `sched:once:<agent_id>:<run_at_rfc3339>`.
pub fn once_slot_idempotency_key(agent_id: &str, run_at_utc: DateTime<Utc>) -> String {
    format!(
        "sched:once:{}:{}",
        agent_id.trim(),
        run_at_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    )
}

/// Deterministic idempotency key for event-bus triggered runs:
/// `event:<agent_id>:<event_id>`.
pub fn event_idempotency_key(agent_id: &str, event_id: &str) -> String {
    format!("event:{}:{}", agent_id.trim(), event_id.trim())
}

/// Deterministic idempotency key for watch-folder file triggers:
/// `sched:watch:<agent_id>:<sha256_12(path)>:<sha256_12(size:mtime_ms)>`.
pub fn watch_folder_idempotency_key(
    agent_id: &str,
    file_path: &str,
    size_bytes: u64,
    mtime: SystemTime,
) -> String {
    let path_hash = sha256_hex_prefix(file_path, 12);
    let mtime_ms = mtime
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let fingerprint = format!("{size_bytes}:{mtime_ms}");
    let fp_hash = sha256_hex_prefix(&fingerprint, 12);
    format!("sched:watch:{}:{path_hash}:{fp_hash}", agent_id.trim())
}

/// Atomically checks and records a deterministic scheduler idempotency key in SQLite.
/// Returns `true` if this slot was newly claimed (caller should proceed), or `false` if it was
/// already claimed within the TTL window or if the DB check failed (fail-closed to prevent
/// duplicate firing).
pub(crate) fn claim_scheduler_slot(
    rt: &AgentRuntime,
    idempotency_key: &str,
    agent_id: &str,
    trigger_kind: &str,
) -> bool {
    let ttl_secs = rt.guardrails_config().idempotency_ttl_secs;
    match rt.db.try_claim_idempotency_key(
        idempotency_key,
        "scheduler_trigger",
        "trigger_slot",
        agent_id,
        ttl_secs,
    ) {
        Ok(true) => true,
        Ok(false) => {
            info!(
                agent_id = %agent_id,
                trigger = trigger_kind,
                idempotency_key = %idempotency_key,
                "Skipping duplicate scheduler trigger slot (idempotency hit)"
            );
            false
        }
        Err(err) => {
            warn!(
                agent_id = %agent_id,
                trigger = trigger_kind,
                idempotency_key = %idempotency_key,
                %err,
                "Failed to atomically claim scheduler idempotency slot; failing closed"
            );
            false
        }
    }
}

/// Returns `true` when `create_mission` failed due to a policy/budget/idempotency guardrail,
/// in which case callers must NOT fall back to a direct unguarded `trigger_agent_with_fresh_thread`.
pub(crate) fn is_mission_guardrail_rejection(err: &anyhow::Error) -> bool {
    let msg = err.to_string();
    msg.contains("idempotency_key_conflict") || msg.contains("budget")
}

/// Creates (or deduplicates) a tracked `Mission` for a scheduled/event-triggered run and
/// automatically launches its single execution turn (`auto_start: true`).
/// Callers must NOT invoke `trigger_agent_with_fresh_thread` after this succeeds — the mission
/// lifecycle already owns the single agent run, step tracking, and budget watchdog.
pub(crate) async fn launch_scheduled_mission(
    rt: &Arc<AgentRuntime>,
    agent_id: &str,
    trigger_kind: &str,
    idempotency_key: &str,
    goal: String,
    existing_thread_id: Option<String>,
    extra_metadata: Option<serde_json::Value>,
) -> anyhow::Result<jarvis_core::CreateMissionResponse> {
    let agent_name = rt
        .get_agent(agent_id)
        .map(|a| a.meta.name)
        .unwrap_or_else(|_| agent_id.to_string());
    let title = format!("{agent_name} ({trigger_kind})");
    let mut metadata = json!({
        "trigger_kind": trigger_kind,
        "idempotency_key": idempotency_key,
    });
    if let (Some(dst), Some(serde_json::Value::Object(src))) =
        (metadata.as_object_mut(), extra_metadata)
    {
        for (k, v) in src {
            dst.insert(k, v);
        }
    }
    let svc = MissionService::new(Arc::clone(rt));
    svc.create_mission(
        CreateMissionRequest {
            title: Some(title),
            goal,
            mode: MissionMode::Single,
            source: Some(MissionSource::Automation),
            source_ref: Some(format!("{trigger_kind}:{agent_id}")),
            idempotency_key: Some(idempotency_key.to_string()),
            owner_agent_id: Some(agent_id.to_string()),
            coordinator_thread_id: existing_thread_id,
            working_directory: None,
            model: None,
            autonomy_tier: None,
            priority: Some("normal".to_string()),
            budget: None,
            workers: Vec::new(),
            task_ids: Vec::new(),
            auto_start: true,
            metadata,
        },
        Some(idempotency_key),
    )
    .await
}

/// Best-effort creation/deduplication and single-run launch of a tracked `Mission` for a
/// scheduled/event-triggered run. Returns `Some((mission_id, coordinator_thread_id))` when the
/// mission was created/deduplicated and its single run was already launched by `MissionService`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn ensure_scheduled_mission(
    rt: &Arc<AgentRuntime>,
    agent_id: &str,
    trigger_kind: &str,
    idempotency_key: &str,
    goal: String,
    existing_thread_id: Option<String>,
) -> Option<(String, Option<String>)> {
    match launch_scheduled_mission(
        rt,
        agent_id,
        trigger_kind,
        idempotency_key,
        goal,
        existing_thread_id,
        None,
    )
    .await
    {
        Ok(resp) => Some((resp.mission.id, resp.mission.coordinator_thread_id)),
        Err(err) => {
            warn!(
                agent_id = %agent_id,
                trigger = trigger_kind,
                idempotency_key = %idempotency_key,
                %err,
                "Failed to create tracked Mission for scheduled run"
            );
            None
        }
    }
}
