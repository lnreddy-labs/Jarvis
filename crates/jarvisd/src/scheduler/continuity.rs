use crate::state::AgentRuntime;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use jarvis_core::{BusEvent, ContextZone, ContinuitySignal, EventKind, MissionRecord, MissionStatus};
use serde_json::json;
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch, Semaphore};
use tracing::{debug, info, warn};

const SIGNAL_QUEUE_CAPACITY: usize = 128;
const MAX_CONCURRENT_INGESTS: usize = 4;
const MIN_EXCHANGE_CHARS: usize = 20;
const MAX_SIGNAL_TEXT_CHARS: usize = 8_000;
const RECENT_EVENT_ID_CAP: usize = 512;

/// Tracks the continuity collector's durable event cursor and bounded recent-ID set so
/// SQLite outbox catch-up on broadcast lag replays missed domain events without duplicating
/// recently seen events.
struct ContinuityEventCursor {
    last_seen_at: DateTime<Utc>,
    recent_ids: VecDeque<String>,
    recent_id_set: HashSet<String>,
}

impl ContinuityEventCursor {
    fn new(now: DateTime<Utc>) -> Self {
        Self {
            last_seen_at: now,
            recent_ids: VecDeque::with_capacity(RECENT_EVENT_ID_CAP),
            recent_id_set: HashSet::with_capacity(RECENT_EVENT_ID_CAP),
        }
    }

    fn catchup_cutoff(&self) -> DateTime<Utc> {
        self.last_seen_at - ChronoDuration::seconds(1)
    }

    fn record_and_forward(
        &mut self,
        rt: &AgentRuntime,
        signal_tx: &mpsc::Sender<BusEvent>,
        event: BusEvent,
    ) {
        if !is_relevant_continuity_event(&event.kind) {
            return;
        }
        if !rt.continuity_config().enabled {
            return;
        }
        if !self.recent_id_set.insert(event.id.clone()) {
            return;
        }
        self.recent_ids.push_back(event.id.clone());
        if self.recent_ids.len() > RECENT_EVENT_ID_CAP {
            if let Some(evicted) = self.recent_ids.pop_front() {
                self.recent_id_set.remove(&evicted);
            }
        }
        if event.created_at > self.last_seen_at {
            self.last_seen_at = event.created_at;
        }
        if let Err(err) = signal_tx.try_send(event) {
            debug!(%err, "Continuity signal queue full; dropping event to avoid backpressure");
        }
    }
}

/// Spawns the event-driven Continuity background pipeline and periodic maintenance ticker.
pub(crate) fn spawn_continuity_loop(
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let (signal_tx, mut signal_rx) = mpsc::channel::<BusEvent>(SIGNAL_QUEUE_CAPACITY);
    let ingest_permits = Arc::new(Semaphore::new(MAX_CONCURRENT_INGESTS));

    // 1. Non-blocking durable EventBus subscriber that filters domain events and forwards into a
    //    bounded queue, reconciling from the SQLite event outbox if the broadcast channel lags.
    {
        let rt_bus = Arc::clone(&runtime);
        let mut bus_rx = runtime.bus.subscribe_durable();
        let mut bus_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            info!("Continuity event-driven collector active");
            let mut cursor = ContinuityEventCursor::new(Utc::now());
            loop {
                if *bus_shutdown.borrow() {
                    break;
                }
                tokio::select! {
                    recv = bus_rx.recv() => {
                        match recv {
                            Ok(event) => {
                                cursor.record_and_forward(&rt_bus, &signal_tx, event);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                warn!(skipped, "Continuity durable EventBus subscriber lagged; reconciling from SQLite outbox");
                                if rt_bus.continuity_config().enabled {
                                    let fetch_limit = (skipped as usize).clamp(32, 256);
                                    let cutoff = cursor.catchup_cutoff();
                                    match rt_bus.db.list_events(fetch_limit) {
                                        Ok(missed) => {
                                            for event in missed.into_iter().rev() {
                                                if event.created_at >= cutoff {
                                                    cursor.record_and_forward(&rt_bus, &signal_tx, event);
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            warn!(%err, "Continuity SQLite outbox catch-up query failed");
                                        }
                                    }
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    _ = bus_shutdown.changed() => {
                        if *bus_shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        });
    }

    // 2. Bounded background ingestion worker draining filtered events with concurrency caps.
    {
        let rt_worker = Arc::clone(&runtime);
        let mut worker_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            loop {
                if *worker_shutdown.borrow() {
                    break;
                }
                tokio::select! {
                    maybe_event = signal_rx.recv() => {
                        let Some(event) = maybe_event else {
                            break;
                        };
                        if !rt_worker.continuity_config().enabled {
                            continue;
                        }
                        let Ok(permit) = Arc::clone(&ingest_permits).acquire_owned().await else {
                            break;
                        };
                        let rt_task = Arc::clone(&rt_worker);
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Some(signal) = build_signal_from_event(&rt_task, &event) {
                                match rt_task.continuity.ingest_signal(signal).await {
                                    Ok(outcome) => {
                                        if outcome.memories_created > 0 || outcome.memories_updated > 0 {
                                            debug!(
                                                event_id = %event.id,
                                                created = outcome.memories_created,
                                                updated = outcome.memories_updated,
                                                superseded = outcome.memories_superseded,
                                                used_llm = outcome.used_llm,
                                                "Ingested Continuity signal"
                                            );
                                        }
                                    }
                                    Err(err) => {
                                        warn!(
                                            event_id = %event.id,
                                            kind = ?event.kind,
                                            %err,
                                            "Continuity signal ingestion failed"
                                        );
                                    }
                                }
                            }
                        });
                    }
                    _ = worker_shutdown.changed() => {
                        if *worker_shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        });
    }

    // 3. Periodic Continuity maintenance ticker (decay + stale open-loop bumps + snapshot refresh).
    tokio::spawn(async move {
        info!("Continuity periodic maintenance loop active");
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            let interval_secs = runtime
                .continuity_config()
                .maintenance_interval_secs
                .max(60);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(interval_secs)) => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    if !runtime.continuity_config().enabled {
                        continue;
                    }
                    match runtime.continuity.run_maintenance_tick(false).await {
                        Ok(report) => {
                            if report.decayed_count > 0
                                || report.stale_loops_bumped > 0
                                || report.snapshots_refreshed > 0
                            {
                                info!(
                                    decayed = report.decayed_count,
                                    stale_loops = report.stale_loops_bumped,
                                    snapshots = report.snapshots_refreshed,
                                    "Completed Continuity maintenance tick"
                                );
                            }
                        }
                        Err(err) => {
                            warn!(%err, "Continuity periodic maintenance tick failed");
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

/// Filters durable events that carry signal for Continuity while explicitly ignoring
/// ephemeral streaming deltas and `Continuity*` events to prevent infinite feedback loops.
fn is_relevant_continuity_event(kind: &EventKind) -> bool {
    match kind {
        EventKind::AgentRunCompleted
        | EventKind::MissionUpdated
        | EventKind::MissionDeliverableCreated
        | EventKind::TaskUpdated
        | EventKind::InboxEventReceived => true,
        EventKind::MessageDelta
        | EventKind::ReasoningDelta
        | EventKind::ContinuitySignalIngested
        | EventKind::ContinuityMemoryUpdated
        | EventKind::ContinuitySnapshotRefreshed => false,
        _ => false,
    }
}

fn build_signal_from_event(rt: &AgentRuntime, event: &BusEvent) -> Option<ContinuitySignal> {
    match event.kind {
        EventKind::AgentRunCompleted => build_agent_run_signal(rt, event),
        EventKind::MissionUpdated => build_mission_updated_signal(rt, event),
        EventKind::MissionDeliverableCreated => build_deliverable_signal(rt, event),
        EventKind::TaskUpdated => build_task_updated_signal(rt, event),
        EventKind::InboxEventReceived => build_inbox_signal(rt, event),
        _ => None,
    }
}

fn build_agent_run_signal(rt: &AgentRuntime, event: &BusEvent) -> Option<ContinuitySignal> {
    if event
        .payload
        .get("dry_run")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return None;
    }

    if let Some(run_id) = event.run_id.as_deref() {
        if let Ok(Some(run)) = rt.db.get_run(run_id) {
            if run.dry_run {
                return None;
            }
        }
    }

    let thread_id = event.thread_id.as_deref()?.trim();
    if thread_id.is_empty() {
        return None;
    }

    let messages = rt.db.list_messages(thread_id, 500).ok()?;
    let last_assistant = messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant" && !m.content.trim().is_empty());
    let last_user = messages
        .iter()
        .rev()
        .find(|m| m.role == "user" && !m.content.trim().is_empty());

    let user_text = last_user.map(|m| m.content.trim()).unwrap_or("");
    let assistant_text = last_assistant.map(|m| m.content.trim()).unwrap_or("");
    if user_text.chars().count() + assistant_text.chars().count() < MIN_EXCHANGE_CHARS {
        return None;
    }

    let thread = rt.db.get_thread(thread_id).ok().flatten();
    let workdir = thread
        .as_ref()
        .and_then(|t| t.working_directory.clone());
    let thread_mission_id = thread.as_ref().and_then(|t| t.mission_id.clone());
    let thread_title = thread.map(|t| t.title);
    let default_zone = rt.continuity_config().default_zone;
    let (zone, scope) = infer_zone_and_scope(workdir.as_deref(), None, &default_zone);

    let mut parts = Vec::new();
    if !user_text.is_empty() {
        parts.push(format!("User: {}", truncate_chars(user_text, 3_500)));
    }
    if !assistant_text.is_empty() {
        parts.push(format!("Assistant: {}", truncate_chars(assistant_text, 4_000)));
    }
    let text = truncate_chars(&parts.join("\n\n"), MAX_SIGNAL_TEXT_CHARS);

    Some(ContinuitySignal {
        event_id: event.id.clone(),
        source_kind: "agent_run_completed".to_string(),
        agent_id: event.agent_id.clone(),
        thread_id: Some(thread_id.to_string()),
        run_id: event.run_id.clone(),
        mission_id: event.mission_id.clone().or(thread_mission_id),
        zone,
        scope,
        title: thread_title,
        text,
        metadata: json!({
            "topic": event.topic,
            "working_directory": workdir,
        }),
        occurred_at: event.created_at,
    })
}

fn build_mission_updated_signal(rt: &AgentRuntime, event: &BusEvent) -> Option<ContinuitySignal> {
    let mission_from_payload = event
        .payload
        .get("mission")
        .and_then(|v| serde_json::from_value::<MissionRecord>(v.clone()).ok());
    let mission = mission_from_payload.or_else(|| {
        event
            .mission_id
            .as_deref()
            .and_then(|id| rt.db.get_mission(id).ok().flatten())
    })?;

    if !(mission.status.is_terminal() || mission.status.is_paused()) {
        return None;
    }

    let reason = event
        .payload
        .get("reason")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let default_zone = rt.continuity_config().default_zone;
    let (zone, scope) = infer_zone_and_scope(
        mission.working_directory.as_deref(),
        None,
        &default_zone,
    );

    let status_label = mission.status.as_str();
    let mut lines = vec![
        format!("Mission `{}` transitioned to `{status_label}`.", mission.title),
        format!("Goal: {}", truncate_chars(mission.goal.trim(), 1_500)),
    ];
    if let Some(summary) = mission
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("Summary: {}", truncate_chars(summary, 3_000)));
    }
    if let Some(r) = reason {
        lines.push(format!("Reason: {}", truncate_chars(r, 1_000)));
    }
    if matches!(
        mission.status,
        MissionStatus::WaitingApproval
            | MissionStatus::WaitingInput
            | MissionStatus::PausedBudget
            | MissionStatus::Interrupted
    ) {
        lines.push("Status note: Mission is currently paused and awaiting follow-up.".to_string());
    }

    Some(ContinuitySignal {
        event_id: event.id.clone(),
        source_kind: "mission_updated".to_string(),
        agent_id: Some(mission.owner_agent_id.clone()),
        thread_id: mission
            .coordinator_thread_id
            .clone()
            .or_else(|| event.thread_id.clone()),
        run_id: event.run_id.clone(),
        mission_id: Some(mission.id.clone()),
        zone,
        scope,
        title: Some(format!("Mission: {}", mission.title)),
        text: truncate_chars(&lines.join("\n"), MAX_SIGNAL_TEXT_CHARS),
        metadata: json!({
            "topic": event.topic,
            "mission_id": mission.id,
            "status": status_label,
            "mode": mission.mode.as_str(),
        }),
        occurred_at: event.created_at,
    })
}

fn build_deliverable_signal(rt: &AgentRuntime, event: &BusEvent) -> Option<ContinuitySignal> {
    let del = event.payload.get("deliverable")?;
    let title = del
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let kind = del
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("artifact");
    let summary = del
        .get("summary")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let content = del
        .get("content")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let file_path = del
        .get("file_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mission_id = event.mission_id.clone().or_else(|| {
        event
            .payload
            .get("mission_id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    });
    let workdir = mission_id
        .as_deref()
        .and_then(|id| rt.db.get_mission(id).ok().flatten())
        .and_then(|m| m.working_directory);
    let default_zone = rt.continuity_config().default_zone;
    let (zone, scope) = infer_zone_and_scope(workdir.as_deref(), None, &default_zone);

    let mut lines = vec![format!("Mission deliverable created ({kind}): {title}")];
    if let Some(s) = summary {
        lines.push(format!("Summary: {}", truncate_chars(s, 2_000)));
    }
    if let Some(c) = content {
        lines.push(format!("Content:\n{}", truncate_chars(c, 4_000)));
    }
    if let Some(p) = file_path {
        lines.push(format!("File: {p}"));
    }

    Some(ContinuitySignal {
        event_id: event.id.clone(),
        source_kind: "mission_deliverable".to_string(),
        agent_id: event.agent_id.clone(),
        thread_id: event.thread_id.clone(),
        run_id: event.run_id.clone(),
        mission_id,
        zone,
        scope,
        title: Some(title.to_string()),
        text: truncate_chars(&lines.join("\n"), MAX_SIGNAL_TEXT_CHARS),
        metadata: json!({
            "topic": event.topic,
            "deliverable_kind": kind,
            "file_path": file_path,
        }),
        occurred_at: event.created_at,
    })
}

fn build_task_updated_signal(rt: &AgentRuntime, event: &BusEvent) -> Option<ContinuitySignal> {
    let action = event
        .payload
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("updated");
    if action.eq_ignore_ascii_case("deleted") {
        return None;
    }

    let mut task_lines = Vec::new();
    let mut project_hint: Option<String> = None;

    let mut push_task = |t: &serde_json::Value| {
        let Some(title) = t
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let status = t.get("status").and_then(|v| v.as_str()).unwrap_or("todo");
        let priority = t
            .get("priority")
            .and_then(|v| v.as_str())
            .unwrap_or("medium");
        let due_at = t.get("due_at").and_then(|v| v.as_str());
        let project = t
            .get("project")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let notes = t
            .get("notes")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if project_hint.is_none() {
            if let Some(p) = project {
                project_hint = Some(p.to_string());
            }
        }

        let mut line = format!("- Task [{status}/{priority}]: {title}");
        if let Some(due) = due_at {
            line.push_str(&format!(" (due: {due})"));
        }
        if let Some(p) = project {
            line.push_str(&format!(" [project: {p}]"));
        }
        if let Some(n) = notes {
            line.push_str(&format!(" — {}", truncate_chars(n, 400)));
        }
        task_lines.push(line);
    };

    if let Some(arr) = event.payload.get("tasks").and_then(|v| v.as_array()) {
        for item in arr.iter().take(20) {
            push_task(item);
        }
    } else if let Some(single) = event.payload.get("task") {
        push_task(single);
    } else if event.payload.get("title").is_some() {
        push_task(&event.payload);
    }

    if task_lines.is_empty() {
        return None;
    }

    let default_zone = rt.continuity_config().default_zone;
    let scope_override = project_hint
        .as_deref()
        .map(|p| format!("project:{}", slugify_scope(p)));
    let (zone, scope) = infer_zone_and_scope(None, scope_override.as_deref(), &default_zone);

    Some(ContinuitySignal {
        event_id: event.id.clone(),
        source_kind: "task_updated".to_string(),
        agent_id: event.agent_id.clone(),
        thread_id: event.thread_id.clone(),
        run_id: event.run_id.clone(),
        mission_id: event.mission_id.clone(),
        zone,
        scope,
        title: Some(format!("Task {action}")),
        text: truncate_chars(
            &format!("Task update ({action}):\n{}", task_lines.join("\n")),
            MAX_SIGNAL_TEXT_CHARS,
        ),
        metadata: json!({
            "topic": event.topic,
            "action": action,
            "project": project_hint,
        }),
        occurred_at: event.created_at,
    })
}

fn build_inbox_signal(rt: &AgentRuntime, event: &BusEvent) -> Option<ContinuitySignal> {
    let source = event
        .payload
        .get("source")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("inbox");
    let title = event
        .payload
        .get("title")
        .or_else(|| event.payload.get("subject"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let body = event
        .payload
        .get("body")
        .or_else(|| event.payload.get("text"))
        .or_else(|| event.payload.get("summary"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            serde_json::to_string_pretty(&event.payload).unwrap_or_default()
        });

    let combined_len = title.as_deref().map(str::len).unwrap_or(0) + body.len();
    if combined_len < 10 {
        return None;
    }

    let default_zone = rt.continuity_config().default_zone;
    let (zone, scope) = infer_zone_and_scope(None, Some(&format!("inbox:{source}")), &default_zone);

    let mut text = format!("External inbox event from `{source}` ({})", event.topic);
    if let Some(ref t) = title {
        text.push_str(&format!("\nSubject: {t}"));
    }
    text.push_str(&format!("\n{}", truncate_chars(&body, 5_000)));

    Some(ContinuitySignal {
        event_id: event.id.clone(),
        source_kind: "inbox_event".to_string(),
        agent_id: event.agent_id.clone(),
        thread_id: event.thread_id.clone(),
        run_id: event.run_id.clone(),
        mission_id: event.mission_id.clone(),
        zone,
        scope,
        title,
        text: truncate_chars(&text, MAX_SIGNAL_TEXT_CHARS),
        metadata: json!({
            "topic": event.topic,
            "source": source,
        }),
        occurred_at: event.created_at,
    })
}

fn infer_zone_and_scope(
    working_directory: Option<&str>,
    explicit_scope: Option<&str>,
    default_zone: &str,
) -> (ContextZone, String) {
    let scope = if let Some(s) = explicit_scope.map(str::trim).filter(|s| !s.is_empty()) {
        s.to_string()
    } else if let Some(dir) = working_directory.map(str::trim).filter(|s| !s.is_empty()) {
        let base = Path::new(dir)
            .file_name()
            .and_then(|n| n.to_str())
            .map(slugify_scope)
            .filter(|s| !s.is_empty());
        match base {
            Some(slug) => format!("project:{slug}"),
            None => "global".to_string(),
        }
    } else {
        "global".to_string()
    };

    let combined = format!(
        "{} {}",
        working_directory.unwrap_or(""),
        scope
    )
    .to_ascii_lowercase();

    let zone = if combined.contains("enterprise")
        || combined.contains("corp")
        || combined.contains("\\work\\")
        || combined.contains("/work/")
        || combined.contains("company")
        || combined.contains("client")
    {
        ContextZone::Enterprise
    } else if combined.contains("personal")
        || combined.contains("\\home\\")
        || combined.contains("/home/")
        || combined.contains("private")
    {
        ContextZone::Personal
    } else {
        ContextZone::from_str_loose(default_zone)
    };

    (zone, scope)
}

fn slugify_scope(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch == '.' || ch.is_whitespace())
            && !out.is_empty()
            && !prev_dash
        {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}
