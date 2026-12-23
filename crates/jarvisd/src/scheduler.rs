use crate::runtime::AgentRuntime;
use chrono::{DateTime, Datelike, Duration as ChronoDuration, Local, Timelike, Utc, Weekday};
use cron::Schedule;
use jarvis_core::{
    AgentDefinition, BusEvent, CorrelationContext, EventKind, SchedulerConfig, TriggerSpec,
};
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};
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
        spawn_wiki_librarian_loop(runtime.clone(), shutdown_rx.clone());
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
                    TriggerSpec::WatchFolder {
                        path,
                        patterns,
                        debounce_secs,
                    } => {
                        active_triggers += 1;
                        spawn_watch_folder_trigger(
                            agent.meta.id.clone(),
                            path.clone(),
                            patterns.clone(),
                            *debounce_secs,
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

/// Case-insensitive wildcard topic matcher for `EventBus` subscriptions.
/// - Empty patterns or empty topics never match.
/// - Split on `.`: `*` matches any single segment, `**` (or a trailing `*` at the end of
///   the pattern, e.g. `inbox.outlook.*`) matches one or more remaining segments.
pub fn event_topic_matches(pattern: &str, topic: &str) -> bool {
    let pat = pattern.trim().to_ascii_lowercase();
    let top = topic.trim().to_ascii_lowercase();
    if pat.is_empty() || top.is_empty() {
        return false;
    }
    let p_segs: Vec<&str> = pat.split('.').collect();
    let t_segs: Vec<&str> = top.split('.').collect();
    if p_segs.iter().any(|s| s.is_empty()) || t_segs.iter().any(|s| s.is_empty()) {
        return false;
    }

    fn match_segs(p: &[&str], t: &[&str]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        // Trailing `*` or `**` matches one or more remaining segments.
        if p.len() == 1 && (p[0] == "*" || p[0] == "**") {
            return !t.is_empty();
        }
        if p[0] == "**" {
            for consume in 1..=t.len() {
                if match_segs(&p[1..], &t[consume..]) {
                    return true;
                }
            }
            return false;
        }
        if t.is_empty() {
            return false;
        }
        if p[0] == "*" || p[0] == t[0] {
            return match_segs(&p[1..], &t[1..]);
        }
        false
    }

    match_segs(&p_segs, &t_segs)
}

/// Returns `true` if `filename` should be processed by a `watch-folder` trigger with `patterns`.
/// Always ignores hidden dotfiles, Office lock files (`~$*`), partial downloads, and OS junk.
pub fn filename_matches_watch_patterns(filename: &str, patterns: &[String]) -> bool {
    let trimmed = filename.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with('.') || lower.starts_with("~$") {
        return false;
    }
    if lower == "thumbs.db"
        || lower == "desktop.ini"
        || lower.ends_with(".tmp")
        || lower.ends_with(".part")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".download")
    {
        return false;
    }

    let active_patterns: Vec<String> = patterns
        .iter()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if active_patterns.is_empty() {
        return true;
    }

    active_patterns
        .iter()
        .any(|pat| simple_glob_match(pat, &lower))
}

fn simple_glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn truncate_event_payload(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    let mut out: String = raw.chars().take(max_chars).collect();
    out.push_str("\n...[truncated]");
    out
}

fn extract_event_external_key(
    event: &BusEvent,
    agent_id: &str,
) -> Option<(String, String, Option<String>)> {
    let external_id = event
        .payload
        .get("external_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let source = event
        .payload
        .get("source")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            event
                .topic
                .split('.')
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("event")
        });
    let composite_source = format!("{source}:{agent_id}");
    let title = event
        .payload
        .get("title")
        .or_else(|| event.payload.get("subject"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    Some((composite_source, external_id, title))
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
                        Ok(event) if event_topic_matches(&topic, &event.topic) => {
                            if event.agent_id.as_deref() == Some(agent_id.as_str()) {
                                continue;
                            }
                            let max_hops = runtime.guardrails_config().max_event_hops;
                            if event.correlation.hop_count >= max_hops {
                                warn!(
                                    agent_id = %agent_id,
                                    topic = %event.topic,
                                    hop = event.correlation.hop_count,
                                    max_hops,
                                    "Skipping event trigger because max_event_hops guardrail was reached"
                                );
                                continue;
                            }
                            let next_corr = event.correlation.next_hop(&event.id);
                            let pretty_payload = serde_json::to_string_pretty(&event.payload).unwrap_or_default();
                            let truncated_payload = truncate_event_payload(&pretty_payload, 16_000);
                            let prompt = format!(
                                "Triggered by event `{}` (correlation {}):\n{}",
                                event.topic,
                                next_corr.correlation_id,
                                truncated_payload
                            );
                            let rt = runtime.clone();
                            let id = agent_id.clone();
                            let ext_key = extract_event_external_key(&event, &id);
                            let event_payload = event.payload.clone();
                            tokio::spawn(async move {
                                if let Some((composite_source, ext_id, title_opt)) = ext_key {
                                    let existing_thread_id = match rt.db.get_external_thread(&composite_source, &ext_id) {
                                        Ok(Some(existing)) => match rt.db.get_thread(&existing.thread_id) {
                                            Ok(Some(_)) => Some(existing.thread_id),
                                            Ok(None) => None,
                                            Err(err) => {
                                                warn!(
                                                    agent_id = %id,
                                                    composite_source = %composite_source,
                                                    external_id = %ext_id,
                                                    %err,
                                                    "Failed to verify external thread existence; starting fresh thread"
                                                );
                                                None
                                            }
                                        },
                                        Ok(None) => None,
                                        Err(err) => {
                                            warn!(
                                                agent_id = %id,
                                                composite_source = %composite_source,
                                                external_id = %ext_id,
                                                %err,
                                                "Failed to query external thread mapping; starting fresh thread"
                                            );
                                            None
                                        }
                                    };
                                    let (thread_id_opt, fresh_thread_opt) = match existing_thread_id {
                                        Some(tid) => (Some(tid), Some(false)),
                                        None => (None, Some(true)),
                                    };
                                    match rt
                                        .trigger_agent_with_fresh_thread(
                                            &id,
                                            Some(prompt),
                                            thread_id_opt,
                                            fresh_thread_opt,
                                            "event_bus",
                                            next_corr,
                                            false,
                                            Vec::new(),
                                        )
                                        .await
                                    {
                                        Ok(run) => {
                                            if let Err(err) = rt.db.upsert_external_thread(
                                                &composite_source,
                                                &ext_id,
                                                &run.thread_id,
                                                Some(&run.id),
                                                &id,
                                                title_opt.as_deref(),
                                                &event_payload,
                                            ) {
                                                warn!(
                                                    agent_id = %id,
                                                    composite_source = %composite_source,
                                                    external_id = %ext_id,
                                                    %err,
                                                    "Failed to upsert external thread mapping"
                                                );
                                            }
                                        }
                                        Err(err) => {
                                            warn!(agent_id = %id, %err, "Event-triggered agent run skipped or failed");
                                        }
                                    }
                                } else if let Err(err) = rt.trigger_agent(&id, Some(prompt), None, "event_bus", next_corr, false, Vec::new()).await {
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

fn scan_watch_directory(dir: &Path, patterns: &[String]) -> HashMap<PathBuf, (u64, SystemTime)> {
    let mut snapshot = HashMap::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return snapshot;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !filename_matches_watch_patterns(fname, patterns) {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        snapshot.insert(path, (meta.len(), mtime));
    }
    snapshot
}

fn is_previewable_text_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "yaml"
            | "yml"
            | "toml"
            | "xml"
            | "log"
            | "html"
            | "htm"
            | "rs"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "py"
            | "sql"
            | "sh"
            | "ps1"
    )
}

fn read_utf8_preview(path: &Path, max_bytes: usize) -> Option<String> {
    if !is_previewable_text_file(path) {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(8192));
    let n = file.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    if n == 0 || buf.contains(&0u8) {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn spawn_watch_folder_trigger(
    agent_id: String,
    raw_path: String,
    patterns: Vec<String>,
    debounce_secs: Option<u64>,
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut gen_rx: watch::Receiver<bool>,
) {
    let watch_path = PathBuf::from(raw_path.trim());
    let debounce = Duration::from_secs(debounce_secs.unwrap_or(5).clamp(2, 300));

    tokio::spawn(async move {
        // Baseline snapshot on startup so pre-existing files never fire a burst.
        let mut baseline = scan_watch_directory(&watch_path, &patterns);
        let mut pending: HashMap<PathBuf, (u64, SystemTime, Instant)> = HashMap::new();
        info!(
            agent_id = %agent_id,
            path = %watch_path.display(),
            debounce_secs = debounce.as_secs(),
            baseline_files = baseline.len(),
            "Watch-folder trigger active"
        );

        loop {
            if *shutdown_rx.borrow() || *gen_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(2)) => {
                    if *shutdown_rx.borrow() || *gen_rx.borrow() {
                        break;
                    }
                    let current = scan_watch_directory(&watch_path, &patterns);
                    // Drop removed files from pending & baseline so re-dropped files can fire later.
                    pending.retain(|p, _| current.contains_key(p));
                    baseline.retain(|p, _| current.contains_key(p));

                    let now = Instant::now();
                    let mut ready: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
                    for (file_path, (len, mtime)) in current {
                        if baseline.get(&file_path) == Some(&(len, mtime)) {
                            continue;
                        }
                        match pending.get(&file_path) {
                            Some(&(p_len, p_mtime, first_seen)) if p_len == len && p_mtime == mtime => {
                                if now.duration_since(first_seen) >= debounce {
                                    ready.push((file_path, len, mtime));
                                }
                            }
                            _ => {
                                pending.insert(file_path, (len, mtime, now));
                            }
                        }
                    }

                    for (file_path, size_bytes, mtime) in ready {
                        pending.remove(&file_path);
                        baseline.insert(file_path.clone(), (size_bytes, mtime));

                        let filename = file_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("file")
                            .to_string();
                        let abs_path = fs::canonicalize(&file_path).unwrap_or_else(|_| file_path.clone());
                        let abs_str = abs_path
                            .to_string_lossy()
                            .trim_start_matches(r"\\?\")
                            .to_string();

                        let _ = runtime.bus.publish(BusEvent::new(
                            format!("watch.{agent_id}"),
                            EventKind::InboxEventReceived,
                            None,
                            None,
                            None,
                            CorrelationContext::root(),
                            json!({
                                "path": abs_str,
                                "filename": filename,
                                "size_bytes": size_bytes,
                            }),
                        ));

                        let preview_section = match read_utf8_preview(&file_path, 24_000) {
                            Some(text) if !text.trim().is_empty() => {
                                let truncated = if size_bytes > 24_000 {
                                    "\n...[preview truncated at 24,000 bytes]"
                                } else {
                                    ""
                                };
                                format!("\n\n### File Preview\n```\n{text}{truncated}\n```")
                            }
                            _ => String::new(),
                        };

                        let prompt = format!(
                            "Watch-folder trigger detected new or updated file `{filename}` ({size_bytes} bytes).\n- Path: `{abs_str}`{preview_section}\n\nFollow your AGENT.md runbook to process this file."
                        );
                        let attachment = json!({
                            "kind": "file",
                            "name": filename,
                            "path": abs_str,
                            "size_bytes": size_bytes,
                            "source": "watch_folder",
                        });

                        let rt = runtime.clone();
                        let id = agent_id.clone();
                        tokio::spawn(async move {
                            if let Err(err) = rt
                                .trigger_agent_with_fresh_thread(
                                    &id,
                                    Some(prompt),
                                    None,
                                    Some(true),
                                    "watch_folder",
                                    CorrelationContext::root(),
                                    false,
                                    vec![attachment],
                                )
                                .await
                            {
                                warn!(agent_id = %id, %err, "Watch-folder agent run skipped or failed");
                            }
                        });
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

fn spawn_wiki_librarian_loop(
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        info!("Automatic Wiki Librarian background checker active (30m interval)");
        let mut last_run: Option<DateTime<Utc>> = None;
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1800)) => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    let mem_cfg = runtime.memory_config();
                    if !mem_cfg.auto_librarian_enabled {
                        continue;
                    }
                    if last_run.is_some_and(|prev| (Utc::now() - prev).num_hours() < 18) {
                        continue;
                    }
                    if matches!(runtime.db.has_active_or_blocked_run_for_agent("jarvis"), Ok(Some(_))) {
                        continue;
                    }
                    let uncompiled = runtime
                        .kb
                        .lint()
                        .map(|r| r.uncompiled_raw_sources.len())
                        .unwrap_or(0);
                    let target_hour = mem_cfg.librarian_hour_local.min(23);
                    let should_run = (uncompiled >= 1 && Local::now().hour() as u8 == target_hour)
                        || uncompiled >= 4;
                    if !should_run {
                        continue;
                    }
                    info!(
                        uncompiled,
                        target_hour,
                        "Firing Automatic Wiki Librarian sweep"
                    );
                    match runtime.trigger_wiki_librarian("wiki_librarian").await {
                        Ok(resp) if resp.triggered => {
                            last_run = Some(Utc::now());
                        }
                        Ok(_) => {}
                        Err(err) => {
                            warn!(%err, "Automatic Wiki Librarian run failed");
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
                archetype: None,
                autonomy_tier: None,
                default_budget: None,
                memory_scope: None,
                tags: Vec::new(),
                draft: false,
                last_dry_run_at: None,
                last_dry_run_passed: None,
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

    #[test]
    fn event_topic_matches_exact_wildcards_and_negative_cases() {
        // Exact & case-insensitive / trimmed
        assert!(event_topic_matches("inbox.outlook.email", "inbox.outlook.email"));
        assert!(event_topic_matches(" Inbox.Outlook.Email ", "inbox.outlook.email"));
        assert!(!event_topic_matches("inbox.outlook.email", "inbox.jira.email"));

        // Single-segment wildcard `*` in middle
        assert!(event_topic_matches("agent.*.completed", "agent.coder.completed"));
        assert!(!event_topic_matches("agent.*.completed", "agent.a.b.completed"));
        assert!(!event_topic_matches("agent.*.completed", "agent.completed"));

        // Trailing `.*` matches one or more remaining segments
        assert!(event_topic_matches("inbox.outlook.*", "inbox.outlook.email"));
        assert!(event_topic_matches("inbox.outlook.*", "inbox.outlook.mail.received"));
        assert!(!event_topic_matches("inbox.outlook.*", "inbox.outlook"));

        // Multi-segment `**`
        assert!(event_topic_matches("inbox.**", "inbox.github.pr.opened"));
        assert!(event_topic_matches("agent.**.completed", "agent.team.coder.completed"));
        assert!(event_topic_matches("**", "anything.at.all"));
        assert!(!event_topic_matches("agent.**.completed", "agent.completed"));

        // Empty / malformed
        assert!(!event_topic_matches("", "inbox.outlook.email"));
        assert!(!event_topic_matches("   ", "inbox.outlook.email"));
        assert!(!event_topic_matches("inbox.*", ""));
    }

    #[test]
    fn filename_matches_watch_patterns_globs_and_exclusions() {
        // Hidden dotfiles, Office locks, partial downloads, OS junk always excluded
        assert!(!filename_matches_watch_patterns(".DS_Store", &[]));
        assert!(!filename_matches_watch_patterns(".hidden.pdf", &["*.pdf".into()]));
        assert!(!filename_matches_watch_patterns("~$report.docx", &[]));
        assert!(!filename_matches_watch_patterns("download.crdownload", &[]));
        assert!(!filename_matches_watch_patterns("notes.tmp", &[]));
        assert!(!filename_matches_watch_patterns("video.part", &[]));
        assert!(!filename_matches_watch_patterns("archive.download", &[]));
        assert!(!filename_matches_watch_patterns("Thumbs.db", &[]));
        assert!(!filename_matches_watch_patterns("desktop.ini", &[]));

        // Empty patterns matches any normal file
        assert!(filename_matches_watch_patterns("invoice.pdf", &[]));
        assert!(filename_matches_watch_patterns("meeting-notes.md", &[]));

        // Glob patterns (case-insensitive)
        let pats = vec!["*.pdf".to_string(), "meeting-*.txt".to_string()];
        assert!(filename_matches_watch_patterns("Q4-Report.PDF", &pats));
        assert!(filename_matches_watch_patterns("meeting-2026-12-22.txt", &pats));
        assert!(!filename_matches_watch_patterns("notes.md", &pats));
        assert!(!filename_matches_watch_patterns("meeting.txt", &pats));
    }

    #[test]
    fn validate_triggers_handles_watch_folder() {
        assert!(validate_triggers(&[TriggerSpec::WatchFolder {
            path: r"C:\Users\demo\Downloads".to_string(),
            patterns: vec!["*.pdf".to_string()],
            debounce_secs: Some(5),
        }])
        .is_ok());
        assert!(validate_triggers(&[TriggerSpec::WatchFolder {
            path: "   ".to_string(),
            patterns: vec![],
            debounce_secs: None,
        }])
        .is_err());
        assert!(validate_triggers(&[TriggerSpec::WatchFolder {
            path: "bad\0path".to_string(),
            patterns: vec![],
            debounce_secs: None,
        }])
        .is_err());
    }

    #[test]
    fn extract_event_external_key_builds_per_agent_composite_source() {
        let jira_event = BusEvent::new(
            "inbox.jira.issue_commented",
            EventKind::InboxEventReceived,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({
                "source": "jira",
                "external_id": " PROJ-142 ",
                "title": "Fix retry backoff"
            }),
        );
        let (src_a, ext_a, title_a) =
            extract_event_external_key(&jira_event, "triage-bot").expect("has external key");
        let (src_b, ext_b, _) =
            extract_event_external_key(&jira_event, "security-bot").expect("has external key");
        assert_eq!(src_a, "jira:triage-bot");
        assert_eq!(src_b, "jira:security-bot");
        assert_eq!(ext_a, "PROJ-142");
        assert_eq!(ext_b, "PROJ-142");
        assert_eq!(title_a.as_deref(), Some("Fix retry backoff"));

        // Falls back to first dot-segment of topic when payload.source is missing/blank
        let alert_event = BusEvent::new(
            "alert.prod.anomaly",
            EventKind::InboxEventReceived,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({
                "source": "   ",
                "external_id": "inc-991",
                "subject": "Latency spike"
            }),
        );
        let (src_alert, ext_alert, title_alert) =
            extract_event_external_key(&alert_event, "oncall-bot").expect("fallback source");
        assert_eq!(src_alert, "alert:oncall-bot");
        assert_eq!(ext_alert, "inc-991");
        assert_eq!(title_alert.as_deref(), Some("Latency spike"));

        // Returns None when external_id is absent or whitespace
        let no_ext = BusEvent::new(
            "inbox.outlook.email",
            EventKind::InboxEventReceived,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({ "source": "outlook", "external_id": "   " }),
        );
        assert!(extract_event_external_key(&no_ext, "triage-bot").is_none());
    }
}
