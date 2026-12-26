use crate::state::AgentRuntime;
use crate::scheduler::{
    claim_scheduler_slot, ensure_scheduled_mission, event_idempotency_key,
};
use jarvis_core::BusEvent;
use std::sync::Arc;
use tokio::sync::watch;
use tracing::{info, warn};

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

pub(crate) fn spawn_event_trigger(
    agent_id: String,
    topic: String,
    runtime: Arc<AgentRuntime>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut gen_rx: watch::Receiver<bool>,
) {
    let mut bus_rx = runtime.bus.subscribe_durable();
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
                            let slot_key = event_idempotency_key(&agent_id, &event.id);
                            if !claim_scheduler_slot(&runtime, &slot_key, &agent_id, "event_bus") {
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
                            let event_topic = event.topic.clone();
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
                                    let goal = format!(
                                        "Handle event `{event_topic}` (external_id `{ext_id}`) for `{id}`."
                                    );
                                    let tracked = ensure_scheduled_mission(
                                        &rt,
                                        &id,
                                        "event_bus",
                                        &slot_key,
                                        goal,
                                        existing_thread_id.clone(),
                                    )
                                    .await;
                                    let effective_thread = existing_thread_id
                                        .or_else(|| tracked.and_then(|(_, tid)| tid));
                                    let (thread_id_opt, fresh_thread_opt) = match effective_thread {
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
                                } else {
                                    let goal = format!("Handle event `{event_topic}` for `{id}`.");
                                    let tracked = ensure_scheduled_mission(
                                        &rt,
                                        &id,
                                        "event_bus",
                                        &slot_key,
                                        goal,
                                        None,
                                    )
                                    .await;
                                    let thread_id = tracked.and_then(|(_, tid)| tid);
                                    let fresh = if thread_id.is_some() { Some(false) } else { None };
                                    if let Err(err) = rt
                                        .trigger_agent_with_fresh_thread(
                                            &id,
                                            Some(prompt),
                                            thread_id,
                                            fresh,
                                            "event_bus",
                                            next_corr,
                                            false,
                                            Vec::new(),
                                        )
                                        .await
                                    {
                                        warn!(agent_id = %id, %err, "Event-triggered agent run skipped or failed");
                                    }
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
