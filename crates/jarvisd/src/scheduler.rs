use crate::runtime::AgentRuntime;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use cron::Schedule;
use jarvis_core::{AgentDefinition, CorrelationContext, TriggerSpec};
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
            if !agent.meta.enabled {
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

    /// Compute the earliest upcoming execution timestamp for an enabled agent across
    /// all of its active cron and interval triggers.
    pub fn next_run_for_agent(&self, agent: &AgentDefinition) -> Option<DateTime<Utc>> {
        if !agent.meta.enabled {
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
            TriggerSpec::Manual => {}
        }
    }
    Ok(())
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
        if let Ok(mut map) = interval_next_runs.write() {
            map.insert(
                key.clone(),
                Utc::now() + ChronoDuration::seconds(every_secs as i64),
            );
        }
        let mut ticker = tokio::time::interval(Duration::from_secs(every_secs));
        // Skip the immediate startup tick so the daemon finishes booting cleanly first
        ticker.tick().await;
        loop {
            if *shutdown_rx.borrow() || *gen_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = ticker.tick() => {
                    if *shutdown_rx.borrow() || *gen_rx.borrow() {
                        break;
                    }
                    if let Ok(mut map) = interval_next_runs.write() {
                        map.insert(
                            key.clone(),
                            Utc::now() + ChronoDuration::seconds(every_secs as i64),
                        );
                    }
                    info!(agent_id = %agent_id, "Firing interval polling trigger");
                    let rt = runtime.clone();
                    let id = agent_id.clone();
                    tokio::spawn(async move {
                        if let Err(err) = rt.trigger_agent(&id, None, None, "interval", CorrelationContext::root(), false, Vec::new()).await {
                            error!(agent_id = %id, %err, "Interval agent run failed");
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
