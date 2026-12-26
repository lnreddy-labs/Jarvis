use crate::db::Database;
use crate::scheduler::{
    claim_scheduler_slot, event_idempotency_key, is_mission_guardrail_rejection,
    launch_scheduled_mission,
};
use crate::state::AgentRuntime;
use jarvis_core::BusEvent;
use serde_json::json;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use tokio::sync::watch;
use tracing::{info, warn};

pub(crate) const SEEN_EVENT_ID_CAP: usize = 512;
const LAG_CATCHUP_BATCH_SIZE: usize = 256;

/// Monotonic `events.seq` cursor (with a bounded FIFO recent-ID fallback for unsequenced
/// events) so SQLite outbox catch-up on broadcast lag replays every missed matching event
/// in strict ascending `seq` order without drops or duplicates.
#[derive(Debug)]
pub(crate) struct EventTriggerCursor {
    last_seq: i64,
    recent_ids: VecDeque<String>,
    recent_id_set: HashSet<String>,
}

impl EventTriggerCursor {
    pub(crate) fn new(initial_seq: i64) -> Self {
        Self {
            last_seq: initial_seq,
            recent_ids: VecDeque::with_capacity(SEEN_EVENT_ID_CAP),
            recent_id_set: HashSet::with_capacity(SEEN_EVENT_ID_CAP),
        }
    }

    pub(crate) fn last_seq(&self) -> i64 {
        self.last_seq
    }

    /// Advances the monotonic `seq` watermark without consuming unsequenced dedup capacity.
    pub(crate) fn advance_seq(&mut self, seq: Option<i64>) {
        if let Some(s) = seq {
            if s > self.last_seq {
                self.last_seq = s;
            }
        }
    }

    /// Records `event` as seen, returning `true` if it has not been processed yet or `false` if
    /// it is a duplicate (`seq <= last_seq`, or already in the bounded ring when `seq` is `None`).
    pub(crate) fn record_seen(&mut self, event: &BusEvent) -> bool {
        if let Some(seq) = event.seq {
            if seq <= self.last_seq {
                return false;
            }
            self.last_seq = seq;
            return true;
        }
        if !self.recent_id_set.insert(event.id.clone()) {
            return false;
        }
        self.recent_ids.push_back(event.id.clone());
        while self.recent_ids.len() > SEEN_EVENT_ID_CAP {
            if let Some(evicted) = self.recent_ids.pop_front() {
                self.recent_id_set.remove(&evicted);
            }
        }
        true
    }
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

fn truncate_event_payload(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    let mut out: String = raw.chars().take(max_chars).collect();
    out.push_str("\n...[truncated]");
    out
}

pub(crate) fn extract_event_external_key(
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

/// Paginates forward through the SQLite durable event outbox (`seq > cursor.last_seq()`)
/// to reconcile missed matching events in strict ascending `seq` order, advancing `cursor`
/// only after each event is processed by `on_match`.
pub(crate) fn reconcile_lagged_events<F>(
    db: &Database,
    topic: &str,
    cursor: &mut EventTriggerCursor,
    mut on_match: F,
) -> anyhow::Result<usize>
where
    F: FnMut(BusEvent),
{
    let mut dispatched = 0usize;
    loop {
        let batch = db.list_events_after_seq(cursor.last_seq(), LAG_CATCHUP_BATCH_SIZE)?;
        let count = batch.len();
        if count == 0 {
            break;
        }
        let prev_seq = cursor.last_seq();
        for event in batch {
            if event.seq.is_some_and(|s| s <= cursor.last_seq()) {
                continue;
            }
            let ev_seq = event.seq;
            if !event_topic_matches(topic, &event.topic) {
                cursor.advance_seq(ev_seq);
                continue;
            }
            if ev_seq.is_none() && !cursor.record_seen(&event) {
                continue;
            }
            on_match(event);
            cursor.advance_seq(ev_seq);
            dispatched += 1;
        }
        if count < LAG_CATCHUP_BATCH_SIZE || cursor.last_seq() <= prev_seq {
            break;
        }
    }
    Ok(dispatched)
}

/// Queries the SQLite durable event outbox to reconcile missed events after broadcast lag.
/// Returns matching, unseen events after `cursor.last_seq()` in strict ascending `seq` order.
#[cfg(test)]
pub(crate) fn collect_lagged_events(
    db: &Database,
    topic: &str,
    cursor: &mut EventTriggerCursor,
) -> anyhow::Result<Vec<BusEvent>> {
    let mut recovered = Vec::new();
    reconcile_lagged_events(db, topic, cursor, |event| recovered.push(event))?;
    Ok(recovered)
}

/// Executes a matched event trigger once via `MissionService` (single tracked run), falling back
/// to `trigger_agent_with_fresh_thread` ONLY if mission creation itself fails for a non-guardrail
/// reason. Never double-fires.
pub(crate) async fn execute_matching_event(
    rt: Arc<AgentRuntime>,
    agent_id: String,
    event: BusEvent,
) {
    if event.agent_id.as_deref() == Some(agent_id.as_str()) {
        return;
    }
    let max_hops = rt.guardrails_config().max_event_hops;
    if event.correlation.hop_count >= max_hops {
        warn!(
            agent_id = %agent_id,
            topic = %event.topic,
            hop = event.correlation.hop_count,
            max_hops,
            "Skipping event trigger because max_event_hops guardrail was reached"
        );
        return;
    }
    let slot_key = event_idempotency_key(&agent_id, &event.id);
    if !claim_scheduler_slot(&rt, &slot_key, &agent_id, "event_bus") {
        return;
    }
    let next_corr = event.correlation.next_hop(&event.id);
    let pretty_payload = serde_json::to_string_pretty(&event.payload).unwrap_or_default();
    let truncated_payload = truncate_event_payload(&pretty_payload, 16_000);
    let prompt = format!(
        "Triggered by event `{}` (correlation {}):\n{}",
        event.topic, next_corr.correlation_id, truncated_payload
    );
    let ext_key = extract_event_external_key(&event, &agent_id);
    let event_payload = event.payload;
    let event_topic = event.topic;

    if let Some((composite_source, ext_id, title_opt)) = ext_key {
        let existing_thread_id = match rt.db.get_external_thread(&composite_source, &ext_id) {
            Ok(Some(existing)) => match rt.db.get_thread(&existing.thread_id) {
                Ok(Some(_)) => Some(existing.thread_id),
                Ok(None) => None,
                Err(err) => {
                    warn!(
                        agent_id = %agent_id,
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
                    agent_id = %agent_id,
                    composite_source = %composite_source,
                    external_id = %ext_id,
                    %err,
                    "Failed to query external thread mapping; starting fresh thread"
                );
                None
            }
        };
        let extra = json!({
            "event_topic": event_topic,
            "external_id": ext_id,
            "correlation_id": next_corr.correlation_id,
        });
        match launch_scheduled_mission(
            &rt,
            &agent_id,
            "event_bus",
            &slot_key,
            prompt.clone(),
            existing_thread_id.clone(),
            Some(extra),
        )
        .await
        {
            Ok(resp) => {
                let effective_thread = resp.mission.coordinator_thread_id.or(existing_thread_id);
                let run_id = rt
                    .db
                    .list_mission_steps(&resp.mission.id)
                    .ok()
                    .and_then(|steps| steps.into_iter().last().and_then(|s| s.run_id));
                if let Some(tid) = effective_thread {
                    if let Err(err) = rt.db.upsert_external_thread(
                        &composite_source,
                        &ext_id,
                        &tid,
                        run_id.as_deref(),
                        &agent_id,
                        title_opt.as_deref(),
                        &event_payload,
                    ) {
                        warn!(
                            agent_id = %agent_id,
                            composite_source = %composite_source,
                            external_id = %ext_id,
                            %err,
                            "Failed to upsert external thread mapping"
                        );
                    }
                }
            }
            Err(err) => {
                if is_mission_guardrail_rejection(&err) {
                    warn!(
                        agent_id = %agent_id,
                        idempotency_key = %slot_key,
                        %err,
                        "Event-triggered mission rejected by guardrail; skipping fallback trigger"
                    );
                    return;
                }
                warn!(
                    agent_id = %agent_id,
                    idempotency_key = %slot_key,
                    %err,
                    "Failed to create tracked Mission for event run; falling back to direct trigger"
                );
                let (thread_id_opt, fresh_thread_opt) = match existing_thread_id {
                    Some(tid) => (Some(tid), Some(false)),
                    None => (None, Some(true)),
                };
                match rt
                    .trigger_agent_with_fresh_thread(
                        &agent_id,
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
                            &agent_id,
                            title_opt.as_deref(),
                            &event_payload,
                        ) {
                            warn!(
                                agent_id = %agent_id,
                                composite_source = %composite_source,
                                external_id = %ext_id,
                                %err,
                                "Failed to upsert external thread mapping"
                            );
                        }
                    }
                    Err(err) => {
                        warn!(agent_id = %agent_id, %err, "Event-triggered agent run skipped or failed");
                    }
                }
            }
        }
    } else {
        let extra = json!({
            "event_topic": event_topic,
            "correlation_id": next_corr.correlation_id,
        });
        match launch_scheduled_mission(
            &rt,
            &agent_id,
            "event_bus",
            &slot_key,
            prompt.clone(),
            None,
            Some(extra),
        )
        .await
        {
            Ok(_) => {}
            Err(err) => {
                if is_mission_guardrail_rejection(&err) {
                    warn!(
                        agent_id = %agent_id,
                        idempotency_key = %slot_key,
                        %err,
                        "Event-triggered mission rejected by guardrail; skipping fallback trigger"
                    );
                    return;
                }
                warn!(
                    agent_id = %agent_id,
                    idempotency_key = %slot_key,
                    %err,
                    "Failed to create tracked Mission for event run; falling back to direct trigger"
                );
                if let Err(err) = rt
                    .trigger_agent_with_fresh_thread(
                        &agent_id,
                        Some(prompt),
                        None,
                        None,
                        "event_bus",
                        next_corr,
                        false,
                        Vec::new(),
                    )
                    .await
                {
                    warn!(agent_id = %agent_id, %err, "Event-triggered agent run skipped or failed");
                }
            }
        }
    }
}

fn dispatch_matching_event(runtime: &Arc<AgentRuntime>, agent_id: &str, event: BusEvent) {
    let rt = Arc::clone(runtime);
    let id = agent_id.to_string();
    tokio::spawn(async move {
        execute_matching_event(rt, id, event).await;
    });
}

pub(crate) fn spawn_event_trigger(
    agent_id: String,
    topic: String,
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut gen_rx: watch::Receiver<bool>,
) {
    // Subscribe BEFORE loading/seeding the persistent cursor so no event committed
    // in between can be missed.
    let mut bus_rx = runtime.bus.subscribe_durable();
    let consumer_id = format!("scheduler_event:{agent_id}:{topic}");
    let saved_cursor = runtime
        .db
        .get_event_consumer_cursor(&consumer_id)
        .ok()
        .flatten();
    let (initial_seq, should_replay) = match saved_cursor {
        Some(seq) => (seq, true),
        None => {
            let latest = runtime.db.latest_event_seq().unwrap_or(0);
            if let Err(err) = runtime.db.upsert_event_consumer_cursor(&consumer_id, latest) {
                warn!(
                    agent_id = %agent_id,
                    topic = %topic,
                    %err,
                    latest,
                    "Failed to seed initial event trigger consumer cursor"
                );
            }
            (latest, false)
        }
    };
    tokio::spawn(async move {
        info!(
            agent_id = %agent_id,
            topic = %topic,
            initial_seq,
            replaying_from_cursor = should_replay,
            "Event bus subscription active"
        );
        let mut cursor = EventTriggerCursor::new(initial_seq);
        if should_replay && !*shutdown_rx.borrow() && !*gen_rx.borrow() {
            let prev_seq = cursor.last_seq();
            match reconcile_lagged_events(&runtime.db, &topic, &mut cursor, |event| {
                dispatch_matching_event(&runtime, &agent_id, event)
            }) {
                Ok(replayed) => {
                    if cursor.last_seq() > prev_seq {
                        if let Err(err) = runtime
                            .db
                            .upsert_event_consumer_cursor(&consumer_id, cursor.last_seq())
                        {
                            warn!(
                                agent_id = %agent_id,
                                topic = %topic,
                                last_seq = cursor.last_seq(),
                                %err,
                                "Failed to persist event trigger cursor after startup replay"
                            );
                        }
                    }
                    if replayed > 0 {
                        info!(
                            agent_id = %agent_id,
                            topic = %topic,
                            replayed,
                            last_seq = cursor.last_seq(),
                            "Replayed missed durable events from persistent consumer cursor"
                        );
                    }
                }
                Err(err) => {
                    warn!(
                        agent_id = %agent_id,
                        topic = %topic,
                        last_seq = cursor.last_seq(),
                        %err,
                        "Event subscriber startup cursor replay failed"
                    );
                }
            }
        }
        loop {
            if *shutdown_rx.borrow() || *gen_rx.borrow() {
                break;
            }
            tokio::select! {
                recv = bus_rx.recv() => {
                    match recv {
                        Ok(event) => {
                            if event.seq.is_some_and(|s| s <= cursor.last_seq()) {
                                continue;
                            }
                            let prev_seq = cursor.last_seq();
                            let ev_seq = event.seq;
                            if !event_topic_matches(&topic, &event.topic) {
                                cursor.advance_seq(ev_seq);
                            } else if ev_seq.is_some() || cursor.record_seen(&event) {
                                dispatch_matching_event(&runtime, &agent_id, event);
                                cursor.advance_seq(ev_seq);
                            }
                            if cursor.last_seq() > prev_seq {
                                if let Err(err) = runtime
                                    .db
                                    .upsert_event_consumer_cursor(&consumer_id, cursor.last_seq())
                                {
                                    warn!(
                                        agent_id = %agent_id,
                                        topic = %topic,
                                        last_seq = cursor.last_seq(),
                                        %err,
                                        "Failed to persist event trigger consumer cursor"
                                    );
                                }
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(
                                agent_id = %agent_id,
                                topic = %topic,
                                skipped,
                                last_seq = cursor.last_seq(),
                                "Event subscriber lagged; reconciling forward from SQLite outbox"
                            );
                            let prev_seq = cursor.last_seq();
                            if let Err(err) = reconcile_lagged_events(
                                &runtime.db,
                                &topic,
                                &mut cursor,
                                |event| dispatch_matching_event(&runtime, &agent_id, event),
                            ) {
                                warn!(
                                    agent_id = %agent_id,
                                    topic = %topic,
                                    skipped,
                                    last_seq = cursor.last_seq(),
                                    %err,
                                    "Event subscriber SQLite outbox catch-up query failed"
                                );
                            }
                            if cursor.last_seq() > prev_seq {
                                if let Err(err) = runtime
                                    .db
                                    .upsert_event_consumer_cursor(&consumer_id, cursor.last_seq())
                                {
                                    warn!(
                                        agent_id = %agent_id,
                                        topic = %topic,
                                        last_seq = cursor.last_seq(),
                                        %err,
                                        "Failed to persist event trigger cursor after lag catch-up"
                                    );
                                }
                            }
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
