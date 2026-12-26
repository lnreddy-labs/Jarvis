//! Swarm shared message board persistence, `@mention` parsing, and wake routing.

use super::dispatch::{schedule_coordinator_wakeup, trigger_worker_turn};
use super::swarm_correlation_context;
use crate::state::AgentRuntime;
use anyhow::{anyhow, Result};
use jarvis_core::{BusEvent, EventKind, SwarmMessageRecord};
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use tracing::warn;

/// Evaluates whether a newly posted board message should trigger a coordinator wakeup,
/// returning `Some(force_immediate)` when a wakeup should be scheduled, or `None` otherwise.
pub fn board_post_coordinator_wake_mode(
    sender: &str,
    mentions: &[String],
    content: &str,
    kind: &str,
) -> Option<bool> {
    let clean_sender = sender.trim();
    if clean_sender.eq_ignore_ascii_case("coordinator") {
        return None;
    }
    let mentions_coordinator = mentions
        .iter()
        .any(|m| m.eq_ignore_ascii_case("coordinator") || m.eq_ignore_ascii_case("all"));
    if !mentions_coordinator {
        return None;
    }
    if clean_sender.eq_ignore_ascii_case("user") {
        return Some(true);
    }
    let is_done_post = kind.eq_ignore_ascii_case("done")
        || content.to_ascii_lowercase().contains("[done]");
    Some(!is_done_post)
}

/// Returns `true` if any unread board message from another sender mentions `@all`
/// or this worker's `roster_name` (case-insensitive).
pub fn has_queued_worker_mentions(messages: &[SwarmMessageRecord], roster_name: &str) -> bool {
    messages.iter().any(|m| {
        !m.sender.eq_ignore_ascii_case(roster_name)
            && m.mentions
                .iter()
                .any(|x| x == "all" || x.eq_ignore_ascii_case(roster_name))
    })
}

/// Extracts deduplicated lowercase `@name` mentions from a swarm board message,
/// ignoring email addresses (e.g. `dev@example.com`) and file paths (e.g. `@src/main.rs`, `@Cargo.toml`).
pub fn parse_swarm_mentions(content: &str) -> Vec<String> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    while i < len {
        if bytes[i] == b'@' {
            let preceded_by_ident = i > 0
                && matches!(
                    bytes[i - 1],
                    b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-'
                );
            if !preceded_by_ident && i + 1 < len && bytes[i + 1].is_ascii_alphanumeric() {
                let start = i + 1;
                let mut end = start;
                while end < len
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'-'
                        || bytes[end] == b'_')
                {
                    end += 1;
                }
                let next_is_path_or_ext = if end < len {
                    match bytes[end] {
                        b'/' | b'\\' => true,
                        b'.' => end + 1 < len && bytes[end + 1].is_ascii_alphanumeric(),
                        _ => false,
                    }
                } else {
                    false
                };
                if !next_is_path_or_ext && end > start {
                    let token = content[start..end].to_ascii_lowercase();
                    if seen.insert(token.clone()) {
                        out.push(token);
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }

    out
}

pub fn normalize_message_kind(raw: Option<&str>) -> &'static str {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("brief") => "brief",
        Some("done") => "done",
        Some("review") => "review",
        Some("user_steer") | Some("steer") => "user_steer",
        _ => "update",
    }
}

pub async fn post_board_message(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    sender: &str,
    content: &str,
    kind: &str,
) -> Result<SwarmMessageRecord> {
    post_board_message_internal(rt, swarm_id, sender, content, kind, true, true).await
}

pub(super) async fn post_board_message_internal(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    sender: &str,
    content: &str,
    kind: &str,
    trigger_worker_wakes: bool,
    trigger_coordinator_wakeup: bool,
) -> Result<SwarmMessageRecord> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;

    let clean_content = content.trim();
    if clean_content.is_empty() {
        return Err(anyhow!("swarm message `content` must not be empty"));
    }

    let clean_sender = {
        let s = sender.trim();
        if s.is_empty() {
            "user".to_string()
        } else {
            s.to_string()
        }
    };
    let clean_kind = normalize_message_kind(Some(kind));
    let mentions = parse_swarm_mentions(clean_content);

    let msg = rt
        .db
        .post_swarm_message(swarm_id, &clean_sender, &mentions, clean_content, clean_kind)?;

    // Keep coordinator's seen cursor ahead of its own posts/briefs so it never wakes itself.
    if clean_sender.eq_ignore_ascii_case("coordinator") {
        let prev_seen = rt.db.get_swarm_coordinator_seen_seq(swarm_id).unwrap_or(0);
        if msg.seq > prev_seen {
            let _ = rt.db.set_swarm_coordinator_seen_seq(swarm_id, msg.seq);
        }
    }

    let corr = swarm_correlation_context(rt, swarm.mission_id.as_deref());
    let _ = rt.bus.publish(
        BusEvent::new(
            format!("swarm.{swarm_id}.message"),
            EventKind::SwarmMessagePosted,
            None,
            swarm.coordinator_thread_id.clone(),
            None,
            corr.clone(),
            json!({ "swarm_id": swarm_id, "message": msg }),
        )
        .with_mission_id(swarm.mission_id.clone()),
    );

    // Wake mentioned workers (or all non-stopped workers on @all) when swarm is active
    if trigger_worker_wakes && swarm.status == "active" && !mentions.is_empty() {
        let wake_all = mentions.iter().any(|m| m == "all");
        let sender_can_revive = clean_sender.eq_ignore_ascii_case("user")
            || clean_sender.eq_ignore_ascii_case("coordinator");
        let workers = rt.db.list_swarm_workers(swarm_id)?;
        for mut worker in workers {
            if worker.roster_name.eq_ignore_ascii_case(&clean_sender) {
                continue;
            }
            let explicitly_mentioned = mentions
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&worker.roster_name));
            if worker.status == "stopped" {
                // Skip stopped workers for @all or peer mentions; allow explicit revival by user/coordinator
                if !(sender_can_revive && explicitly_mentioned) {
                    continue;
                }
                if let Ok(Some(revived)) = rt.db.update_swarm_worker_state(
                    &worker.id,
                    Some("waiting"),
                    Some(None),
                    None,
                    None,
                ) {
                    let _ = rt.bus.publish(
                        BusEvent::new(
                            format!("swarm.{swarm_id}.worker"),
                            EventKind::SwarmWorkerUpdated,
                            Some(revived.agent_id.clone()),
                            Some(revived.thread_id.clone()),
                            None,
                            corr.clone(),
                            json!({ "swarm_id": swarm_id, "worker": revived }),
                        )
                        .with_mission_id(swarm.mission_id.clone()),
                    );
                    worker = revived;
                }
            }
            let targeted = wake_all || explicitly_mentioned;
            if !targeted {
                continue;
            }
            // Avoid spawning duplicate concurrent turns on a worker that already has an active run
            if worker.status == "working" || worker.status == "blocked" {
                if let Some(ref rid) = worker.active_run_id {
                    let is_still_live = rt
                        .active_cancels
                        .read()
                        .map(|g| g.contains_key(rid))
                        .unwrap_or(false);
                    if is_still_live {
                        continue;
                    }
                }
            }

            if let Err(err) = trigger_worker_turn(rt, &swarm, &worker, msg.seq).await {
                warn!(
                    swarm_id = %swarm_id,
                    worker = %worker.roster_name,
                    %err,
                    "Failed to wake swarm worker"
                );
            }
        }
    }

    // Reactive coordinator wakeup when a user or worker mentions @coordinator or @all
    if trigger_coordinator_wakeup && swarm.status == "active" {
        if let Some(force_immediate) =
            board_post_coordinator_wake_mode(&clean_sender, &mentions, clean_content, clean_kind)
        {
            schedule_coordinator_wakeup(Arc::clone(rt), swarm_id.to_string(), force_immediate);
        }
    }

    Ok(msg)
}
