use super::types::{
    sanitize_error_text, MissionVoiceBriefingItem, MissionVoiceBriefingResponse,
    PendingApprovalVoiceItem,
};
use crate::db::missions::MissionListFilter;
use crate::missions::MissionService;
use crate::redact;
use crate::state::AgentRuntime;
use anyhow::Result;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::{ApprovalRecord, MissionRecord, MissionStatus};
use serde_json::json;
use std::sync::Arc;

pub(super) fn clip_spoken_label(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = redact::redact_str(&collapsed);
    if cleaned.chars().count() <= max_chars {
        cleaned
    } else {
        let mut out: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Formats a concise, speech-friendly status summary for zero-latency voice checks.
pub fn format_mission_briefing_speech(
    missions: &[MissionRecord],
    pending_approvals: &[ApprovalRecord],
) -> String {
    let active: Vec<&MissionRecord> = missions.iter().filter(|m| m.status.is_active()).collect();
    let paused_budget: Vec<&MissionRecord> = missions
        .iter()
        .filter(|m| m.status == MissionStatus::PausedBudget)
        .collect();
    let interrupted: Vec<&MissionRecord> = missions
        .iter()
        .filter(|m| m.status == MissionStatus::Interrupted)
        .collect();

    if active.is_empty()
        && paused_budget.is_empty()
        && interrupted.is_empty()
        && pending_approvals.is_empty()
    {
        return "All clear. You have no active missions and no pending approvals.".to_string();
    }

    let mut sentences: Vec<String> = Vec::new();

    if !active.is_empty() {
        let titles: Vec<String> = active
            .iter()
            .take(2)
            .map(|m| clip_spoken_label(&m.title, 56))
            .collect();
        let noun = if active.len() == 1 {
            "active mission"
        } else {
            "active missions"
        };
        let suffix = if active.len() > 2 {
            format!(", and {} more", active.len() - 2)
        } else {
            String::new()
        };
        sentences.push(format!(
            "You have {} {}: {}{}.",
            active.len(),
            noun,
            titles.join(" and "),
            suffix
        ));
    } else {
        sentences.push("You have no actively running missions.".to_string());
    }

    if !paused_budget.is_empty() {
        if paused_budget.len() == 1 {
            sentences.push(format!(
                "One mission, {}, is paused at its budget limit.",
                clip_spoken_label(&paused_budget[0].title, 56)
            ));
        } else {
            sentences.push(format!(
                "{} missions are paused at their budget limits.",
                paused_budget.len()
            ));
        }
    }

    if !interrupted.is_empty() {
        let verb = if interrupted.len() == 1 {
            "1 mission was interrupted and can be resumed."
        } else {
            ""
        };
        if !verb.is_empty() {
            sentences.push(verb.to_string());
        } else {
            sentences.push(format!(
                "{} missions were interrupted and can be resumed.",
                interrupted.len()
            ));
        }
    }

    if !pending_approvals.is_empty() {
        if pending_approvals.len() == 1 {
            let a = &pending_approvals[0];
            let tool = clip_spoken_label(&a.tool_name, 40);
            let agent = clip_spoken_label(&a.agent_id, 32);
            sentences.push(format!(
                "One approval is waiting for your decision: {tool} on {agent}."
            ));
        } else {
            sentences.push(format!(
                "{} approvals are waiting for your decision.",
                pending_approvals.len()
            ));
        }
    }

    sentences.join(" ")
}

pub fn build_mission_voice_briefing(
    rt: &Arc<AgentRuntime>,
) -> Result<MissionVoiceBriefingResponse> {
    let svc = MissionService::new(Arc::clone(rt));
    let missions = svc.list_missions(&MissionListFilter {
        include_terminal: false,
        limit: Some(25),
        ..Default::default()
    })?;
    let pending_approvals_raw = rt.db.list_approvals(true)?;

    let active_count = missions.iter().filter(|m| m.status.is_active()).count();
    let waiting_approval_count = missions
        .iter()
        .filter(|m| m.status == MissionStatus::WaitingApproval)
        .count();
    let paused_budget_count = missions
        .iter()
        .filter(|m| m.status == MissionStatus::PausedBudget)
        .count();

    let spoken_summary = format_mission_briefing_speech(&missions, &pending_approvals_raw);

    let active_missions = missions
        .into_iter()
        .take(10)
        .map(|m| MissionVoiceBriefingItem {
            id: m.id,
            title: m.title,
            status: m.status.as_str().to_string(),
            mode: m.mode.as_str().to_string(),
            owner_agent_id: m.owner_agent_id,
            step_count: m.step_count,
            completed_step_count: m.completed_step_count,
            pending_approval_count: m.pending_approval_count,
            pause_reason: m.pause_reason,
        })
        .collect();

    let pending_approvals = pending_approvals_raw
        .into_iter()
        .take(10)
        .map(|a| PendingApprovalVoiceItem {
            id: a.id,
            tool_name: a.tool_name,
            agent_id: a.agent_id,
            reason: clip_spoken_label(&a.reason, 160),
            mission_id: a.mission_id,
        })
        .collect();

    Ok(MissionVoiceBriefingResponse {
        spoken_summary,
        active_count,
        waiting_approval_count,
        paused_budget_count,
        pending_approvals,
        active_missions,
    })
}

pub(super) async fn mission_voice_briefing(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match build_mission_voice_briefing(&rt) {
        Ok(briefing) => (StatusCode::OK, Json(json!(briefing))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": sanitize_error_text(&err.to_string()) })),
        )
            .into_response(),
    }
}
