use crate::state::AgentRuntime;
use jarvis_core::{
    infer_scope_from_context, infer_zone_from_context, BusEvent, ContinuitySignal, EventKind,
    MissionRecord, MissionStatus,
};
use serde_json::json;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch, Semaphore};
use tracing::{debug, info, warn};

const SIGNAL_QUEUE_CAPACITY: usize = 128;
const MAX_CONCURRENT_INGESTS: usize = 4;
const MIN_EXCHANGE_CHARS: usize = 20;
const MAX_SIGNAL_TEXT_CHARS: usize = 8_000;
const RECENT_EVENT_ID_CAP: usize = 512;
const LAG_CATCHUP_BATCH_SIZE: usize = 256;
const CONTINUITY_CONSUMER_ID: &str = "continuity_collector";

/// Tracks the continuity collector's monotonic `events.seq` cursor (with a bounded recent-ID
/// fallback for unsequenced events) so SQLite outbox catch-up on broadcast lag replays every
/// missed domain event in strict ascending `seq` order without drops or duplicates.
struct ContinuityEventCursor {
    last_seq: i64,
    recent_ids: VecDeque<String>,
    recent_id_set: HashSet<String>,
}

impl ContinuityEventCursor {
    fn new(initial_seq: i64) -> Self {
        Self {
            last_seq: initial_seq,
            recent_ids: VecDeque::with_capacity(RECENT_EVENT_ID_CAP),
            recent_id_set: HashSet::with_capacity(RECENT_EVENT_ID_CAP),
        }
    }

    fn last_seq(&self) -> i64 {
        self.last_seq
    }

    fn advance_seq(&mut self, seq: Option<i64>) {
        if let Some(s) = seq {
            if s > self.last_seq {
                self.last_seq = s;
            }
        }
    }

    fn record_unsequenced_id(&mut self, id: &str) -> bool {
        if !self.recent_id_set.insert(id.to_string()) {
            return false;
        }
        self.recent_ids.push_back(id.to_string());
        while self.recent_ids.len() > RECENT_EVENT_ID_CAP {
            if let Some(evicted) = self.recent_ids.pop_front() {
                self.recent_id_set.remove(&evicted);
            }
        }
        true
    }

    /// Processes a single event, awaiting `signal_tx.send(event)` under backpressure so `last_seq`
    /// is NEVER advanced past a dropped or unforwarded event. Returns `false` if shutdown fired or
    /// the downstream channel closed.
    async fn forward_event(
        &mut self,
        rt: &AgentRuntime,
        signal_tx: &mpsc::Sender<BusEvent>,
        bus_shutdown: &mut watch::Receiver<bool>,
        event: BusEvent,
    ) -> bool {
        if event.seq.is_some_and(|s| s <= self.last_seq) {
            return true;
        }
        let ev_seq = event.seq;
        if !is_relevant_continuity_event(&event.kind) || !rt.continuity_config().enabled {
            self.advance_seq(ev_seq);
            return true;
        }
        if ev_seq.is_none() && !self.record_unsequenced_id(&event.id) {
            return true;
        }
        let sent = tokio::select! {
            res = signal_tx.send(event) => res.is_ok(),
            _ = bus_shutdown.changed() => false,
        };
        if !sent {
            return false;
        }
        self.advance_seq(ev_seq);
        true
    }
}

async fn replay_continuity_events_from_sqlite(
    rt_bus: &AgentRuntime,
    signal_tx: &mpsc::Sender<BusEvent>,
    bus_shutdown: &mut watch::Receiver<bool>,
    cursor: &mut ContinuityEventCursor,
) -> bool {
    loop {
        if *bus_shutdown.borrow() {
            return false;
        }
        match rt_bus
            .db
            .list_events_after_seq(cursor.last_seq(), LAG_CATCHUP_BATCH_SIZE)
        {
            Ok(batch) => {
                let count = batch.len();
                if count == 0 {
                    return true;
                }
                let prev_seq = cursor.last_seq();
                let mut stop = false;
                for event in batch {
                    if !cursor
                        .forward_event(rt_bus, signal_tx, bus_shutdown, event)
                        .await
                    {
                        stop = true;
                        break;
                    }
                }
                if cursor.last_seq() > prev_seq {
                    if let Err(err) = rt_bus
                        .db
                        .upsert_event_consumer_cursor(CONTINUITY_CONSUMER_ID, cursor.last_seq())
                    {
                        warn!(
                            %err,
                            last_seq = cursor.last_seq(),
                            "Failed to persist Continuity consumer cursor during replay"
                        );
                    }
                }
                if stop {
                    return false;
                }
                if count < LAG_CATCHUP_BATCH_SIZE || cursor.last_seq() <= prev_seq {
                    return true;
                }
            }
            Err(err) => {
                warn!(
                    %err,
                    last_seq = cursor.last_seq(),
                    "Continuity SQLite outbox catch-up query failed"
                );
                return true;
            }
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

    // 1. Durable EventBus subscriber that filters domain events and forwards into a bounded queue,
    //    persisting its monotonic `seq` cursor and reconciling forward from SQLite across restarts
    //    or broadcast lag.
    {
        let rt_bus = Arc::clone(&runtime);
        // Subscribe BEFORE loading/seeding the persistent cursor so no event committed
        // in between can be missed.
        let mut bus_rx = runtime.bus.subscribe_durable();
        let saved_cursor = runtime
            .db
            .get_event_consumer_cursor(CONTINUITY_CONSUMER_ID)
            .ok()
            .flatten();
        let (initial_seq, should_replay) = match saved_cursor {
            Some(seq) => (seq, true),
            None => {
                let latest = runtime.db.latest_event_seq().unwrap_or(0);
                if let Err(err) = runtime
                    .db
                    .upsert_event_consumer_cursor(CONTINUITY_CONSUMER_ID, latest)
                {
                    warn!(
                        %err,
                        latest,
                        "Failed to seed initial Continuity event consumer cursor"
                    );
                }
                (latest, false)
            }
        };
        let mut bus_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            info!(
                initial_seq,
                replaying_from_cursor = should_replay,
                "Continuity event-driven collector active"
            );
            let mut cursor = ContinuityEventCursor::new(initial_seq);
            if should_replay
                && !replay_continuity_events_from_sqlite(
                    &rt_bus,
                    &signal_tx,
                    &mut bus_shutdown,
                    &mut cursor,
                )
                .await
            {
                return;
            }
            loop {
                if *bus_shutdown.borrow() {
                    break;
                }
                tokio::select! {
                    recv = bus_rx.recv() => {
                        match recv {
                            Ok(event) => {
                                let prev_seq = cursor.last_seq();
                                if !cursor
                                    .forward_event(&rt_bus, &signal_tx, &mut bus_shutdown, event)
                                    .await
                                {
                                    break;
                                }
                                if cursor.last_seq() > prev_seq {
                                    if let Err(err) = rt_bus.db.upsert_event_consumer_cursor(
                                        CONTINUITY_CONSUMER_ID,
                                        cursor.last_seq(),
                                    ) {
                                        warn!(
                                            %err,
                                            last_seq = cursor.last_seq(),
                                            "Failed to persist Continuity consumer cursor"
                                        );
                                    }
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                warn!(
                                    skipped,
                                    last_seq = cursor.last_seq(),
                                    "Continuity durable EventBus subscriber lagged; reconciling forward from SQLite outbox"
                                );
                                if !replay_continuity_events_from_sqlite(
                                    &rt_bus,
                                    &signal_tx,
                                    &mut bus_shutdown,
                                    &mut cursor,
                                )
                                .await
                                {
                                    break;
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
    let metadata = json!({
        "topic": event.topic,
        "working_directory": workdir,
    });
    let scope = infer_scope_from_context(workdir.as_deref(), &metadata);
    let zone = infer_zone_from_context(workdir.as_deref(), Some(&scope), &default_zone);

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
        metadata,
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
    let status_label = mission.status.as_str();
    let metadata = json!({
        "topic": event.topic,
        "mission_id": mission.id,
        "status": status_label,
        "mode": mission.mode.as_str(),
    });
    let scope = infer_scope_from_context(mission.working_directory.as_deref(), &metadata);
    let zone = infer_zone_from_context(
        mission.working_directory.as_deref(),
        Some(&scope),
        &default_zone,
    );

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
        metadata,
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
    let metadata = json!({
        "topic": event.topic,
        "deliverable_kind": kind,
        "file_path": file_path,
    });
    let scope = infer_scope_from_context(workdir.as_deref(), &metadata);
    let zone = infer_zone_from_context(workdir.as_deref(), Some(&scope), &default_zone);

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
        metadata,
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
    let mut primary_title: Option<String> = None;
    let mut primary_status: Option<String> = None;
    let mut primary_due_at: Option<String> = None;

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
        let due_at = t
            .get("due_at")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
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

        if primary_title.is_none() {
            primary_title = Some(title.to_string());
            primary_status = Some(status.to_string());
            primary_due_at = due_at.map(str::to_string);
        }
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
    let metadata = json!({
        "topic": event.topic,
        "action": action,
        "project": project_hint,
        "status": primary_status,
        "due_at": primary_due_at,
    });
    let scope = infer_scope_from_context(None, &metadata);
    let zone = infer_zone_from_context(None, Some(&scope), &default_zone);

    Some(ContinuitySignal {
        event_id: event.id.clone(),
        source_kind: "task_updated".to_string(),
        agent_id: event.agent_id.clone(),
        thread_id: event.thread_id.clone(),
        run_id: event.run_id.clone(),
        mission_id: event.mission_id.clone(),
        zone,
        scope,
        title: primary_title.or_else(|| Some(format!("Task {action}"))),
        text: truncate_chars(
            &format!("Task update ({action}):\n{}", task_lines.join("\n")),
            MAX_SIGNAL_TEXT_CHARS,
        ),
        metadata,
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
    let scope_hint = json!({ "scope": format!("inbox:{source}") });
    let scope = infer_scope_from_context(None, &scope_hint);
    let zone = infer_zone_from_context(None, Some(&scope), &default_zone);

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

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use async_trait::async_trait;
    use jarvis_core::{
        CorrelationContext, HarnessCapabilities, HarnessToolSummary, JarvisConfig,
    };
    use std::fs;
    use uuid::Uuid;

    struct NoopHarness;

    #[async_trait]
    impl AgentHarness for NoopHarness {
        fn name(&self) -> &str {
            "copilot"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: false,
                shell: false,
                mcp: false,
                subagents: false,
                streaming: false,
                approvals: false,
                clarifications: false,
                infinite_sessions: false,
            }
        }
        async fn list_builtin_tools(&self) -> anyhow::Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> anyhow::Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: String::new(),
                reasoning_text: None,
                already_committed: false,
                tool_executions: Vec::new(),
            })
        }
        async fn respond_permission(
            &self,
            _: &str,
            _: bool,
            _: &str,
            _: Option<String>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn configure_session(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn respond_user_input(
            &self,
            _: &str,
            _: String,
            _: bool,
            _: bool,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn respond_tool_invocation(
            &self,
            _: &str,
            _: bool,
            _: String,
            _: Option<String>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete_session(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn continuity_cursor_never_advances_seq_past_unforwarded_event_when_queue_full() {
        let dir = std::env::temp_dir().join(format!("jarvis-cont-cursor-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("agents")).unwrap();
        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.memory.continuity.enabled = true;

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db,
            bus,
            Arc::new(NoopHarness),
            mcp_store,
            kb,
            Vec::new(),
        ));

        let (signal_tx, mut signal_rx) = mpsc::channel::<BusEvent>(1);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let mut cursor = ContinuityEventCursor::new(0);

        let mut ev1 = BusEvent::new(
            "task.1.updated",
            EventKind::TaskUpdated,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({ "title": "first" }),
        );
        ev1.seq = Some(1);
        assert!(cursor.forward_event(&rt, &signal_tx, &mut shutdown_rx, ev1).await);
        assert_eq!(cursor.last_seq(), 1);

        // Queue is now full (capacity 1). Forwarding ev2 while shutdown fires must NOT advance last_seq!
        let mut ev2 = BusEvent::new(
            "task.2.updated",
            EventKind::TaskUpdated,
            None,
            None,
            None,
            CorrelationContext::root(),
            json!({ "title": "second" }),
        );
        ev2.seq = Some(2);
        let shutdown_trigger = shutdown_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = shutdown_trigger.send(true);
        });
        assert!(!cursor.forward_event(&rt, &signal_tx, &mut shutdown_rx, ev2.clone()).await);
        assert_eq!(
            cursor.last_seq(),
            1,
            "last_seq must not advance when signal_tx could not accept the event"
        );

        // Once queue is drained and shutdown is clear, ev2 forwards and advances last_seq to 2
        let drained = signal_rx.recv().await.expect("ev1 queued");
        assert_eq!(drained.seq, Some(1));
        let (_shutdown_tx2, mut shutdown_rx2) = watch::channel(false);
        assert!(cursor.forward_event(&rt, &signal_tx, &mut shutdown_rx2, ev2).await);
        assert_eq!(cursor.last_seq(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn linux_home_path_with_global_default_zone_stays_global() {
        use crate::db::CreateThreadOptions;
        use jarvis_core::ContextZone;

        let dir = std::env::temp_dir().join(format!("jarvis-cont-zone-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("agents")).unwrap();
        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.memory.continuity.enabled = true;
        cfg.memory.continuity.default_zone = "global".to_string();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db.clone(),
            bus,
            Arc::new(NoopHarness),
            mcp_store,
            kb,
            Vec::new(),
        ));

        let thread = db
            .create_thread_with_options(
                "jarvis",
                "Linux project chat",
                CreateThreadOptions {
                    working_directory: Some("/home/alice/my-project".to_string()),
                    ..Default::default()
                },
                None,
                &[],
            )
            .unwrap();
        db.append_message(
            &thread.id,
            "user",
            "Please check the build configuration for my-project.",
            None,
            None,
        )
        .unwrap();
        db.append_message(
            &thread.id,
            "assistant",
            "Build configuration verified and ready to ship.",
            None,
            None,
        )
        .unwrap();

        let ev = BusEvent::new(
            "agent.jarvis.completed",
            EventKind::AgentRunCompleted,
            Some("jarvis".to_string()),
            Some(thread.id.clone()),
            None,
            CorrelationContext::root(),
            json!({}),
        );
        let signal = build_agent_run_signal(&rt, &ev).expect("signal built");
        assert_eq!(
            signal.zone,
            ContextZone::Global,
            "Linux /home/alice/my-project with default_zone=global must NOT be misclassified as Personal"
        );
        assert_eq!(signal.scope, "project:my-project");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_task_updated_signal_preserves_title_status_and_due_at() {
        let dir = std::env::temp_dir().join(format!("jarvis-cont-task-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("agents")).unwrap();
        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.memory.continuity.enabled = true;
        cfg.memory.continuity.default_zone = "global".to_string();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db,
            bus,
            Arc::new(NoopHarness),
            mcp_store,
            kb,
            Vec::new(),
        ));

        let due = "2026-12-31T17:00:00Z";
        let ev = BusEvent::new(
            "task.42.updated",
            EventKind::TaskUpdated,
            Some("jarvis".to_string()),
            Some("t-42".to_string()),
            None,
            CorrelationContext::root(),
            json!({
                "action": "updated",
                "task": {
                    "id": "task-42",
                    "title": "Submit Q4 Architecture Review",
                    "status": "done",
                    "priority": "high",
                    "due_at": due,
                    "project": "Jarvis Core"
                }
            }),
        );
        let signal = build_task_updated_signal(&rt, &ev).expect("task signal built");
        assert_eq!(signal.title.as_deref(), Some("Submit Q4 Architecture Review"));
        assert_eq!(signal.metadata["status"].as_str(), Some("done"));
        assert_eq!(signal.metadata["due_at"].as_str(), Some(due));
        assert_eq!(signal.scope, "project:jarvis-core");

        let _ = fs::remove_dir_all(&dir);
    }
}
