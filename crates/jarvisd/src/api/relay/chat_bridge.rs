use super::commands::TelegramMessageOutcome;
use crate::api::relay_transport;
use crate::db::CreateThreadOptions;
use crate::state::AgentRuntime;
use jarvis_core::{CorrelationContext, EventKind, RunStatus, ThreadRecord};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::warn;

pub(super) const TELEGRAM_JARVIS_THREAD_TITLE: &str = "Telegram · Jarvis";
const TELEGRAM_CHAT_WAIT_TIMEOUT: Duration = Duration::from_secs(90);
const TELEGRAM_TYPING_REFRESH_INTERVAL: Duration = Duration::from_secs(4);

fn find_or_create_telegram_jarvis_thread(
    rt: &Arc<AgentRuntime>,
    chat_id: i64,
) -> Result<ThreadRecord, String> {
    let chat_key = chat_id.to_string();

    if let Ok(Some(ext)) = rt.db.get_external_thread("telegram", &chat_key) {
        if let Ok(Some(thread)) = rt.db.get_thread(&ext.thread_id) {
            return Ok(thread);
        }
    }

    if let Ok(threads) = rt.db.list_threads() {
        if let Some(existing) = threads
            .into_iter()
            .find(|t| t.agent_id == "jarvis" && t.title == TELEGRAM_JARVIS_THREAD_TITLE)
        {
            let _ = rt.db.upsert_external_thread(
                "telegram",
                &chat_key,
                &existing.id,
                None,
                "jarvis",
                Some(TELEGRAM_JARVIS_THREAD_TITLE),
                &json!({ "channel": "telegram", "chat_id": chat_id }),
            );
            return Ok(existing);
        }
    }

    let default_dir = rt.current_default_working_directory();
    let default_mcps = rt.default_chat_mcp_names();
    let created = rt
        .db
        .create_thread_with_options(
            "jarvis",
            TELEGRAM_JARVIS_THREAD_TITLE,
            CreateThreadOptions::default(),
            Some(&default_dir),
            &default_mcps,
        )
        .map_err(|err| format!("failed to create Telegram Jarvis thread: {err}"))?;

    let _ = rt.db.upsert_external_thread(
        "telegram",
        &chat_key,
        &created.id,
        None,
        "jarvis",
        Some(TELEGRAM_JARVIS_THREAD_TITLE),
        &json!({ "channel": "telegram", "chat_id": chat_id }),
    );
    Ok(created)
}

pub(super) async fn handle_telegram_chat(
    rt: &Arc<AgentRuntime>,
    client: &reqwest::Client,
    bot_token: &str,
    msg: &relay_transport::TelegramPollIncomingMessage,
    prompt: &str,
) -> Result<TelegramMessageOutcome, String> {
    let _ = relay_transport::send_telegram_chat_action(client, bot_token, msg.chat.id, "typing").await;

    let thread = find_or_create_telegram_jarvis_thread(rt, msg.chat.id)?;
    let mut bus_rx = rt.bus.subscribe_durable();

    let run = rt
        .trigger_agent(
            "jarvis",
            Some(prompt.to_string()),
            Some(thread.id.clone()),
            "telegram",
            CorrelationContext::root(),
            false,
            Vec::new(),
        )
        .await
        .map_err(|err| format!("failed to submit message to Jarvis: {err}"))?;

    let _ = rt.db.upsert_external_thread(
        "telegram",
        &msg.chat.id.to_string(),
        &thread.id,
        Some(&run.id),
        "jarvis",
        Some(TELEGRAM_JARVIS_THREAD_TITLE),
        &json!({ "channel": "telegram", "chat_id": msg.chat.id }),
    );

    let deadline = tokio::time::Instant::now() + TELEGRAM_CHAT_WAIT_TIMEOUT;
    let mut poll_tick = tokio::time::interval(Duration::from_millis(350));
    let mut last_typing_ping = tokio::time::Instant::now();
    let mut notified_waiting_approval = false;
    let mut notified_waiting_input = false;
    let mut notified_waiting_auth = false;

    let final_reply = loop {
        if let Ok(Some(cur)) = rt.db.get_run(&run.id) {
            match cur.status {
                RunStatus::Completed => {
                    let assistant_text = rt
                        .latest_assistant_message_since(&thread.id, Some(run.started_at))
                        .map(|m| m.content)
                        .unwrap_or_default();
                    let trimmed = assistant_text.trim();
                    let reply = if trimmed.is_empty() {
                        "✅ Done.".to_string()
                    } else {
                        relay_transport::escape_telegram_html(trimmed)
                    };
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    break reply;
                }
                RunStatus::Failed => {
                    let err_detail = cur
                        .error
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("unknown error");
                    let reply = format!(
                        "❌ <b>Jarvis run failed</b>\n{}",
                        relay_transport::escape_telegram_html(err_detail)
                    );
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    break reply;
                }
                RunStatus::Canceled => {
                    let reply = "🛑 <b>Jarvis run was canceled.</b>".to_string();
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    break reply;
                }
                RunStatus::Interrupted => {
                    let reply = "⚠️ <b>Jarvis run was interrupted.</b>".to_string();
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    break reply;
                }
                RunStatus::WaitingApproval => {
                    if !notified_waiting_approval {
                        notified_waiting_approval = true;
                        let note = "🔐 <b>Waiting for Approval</b>\nJarvis paused for your approval — tap ✅ Approve / ❌ Reject above (or send <code>/approvals</code>). I'll reply here once it finishes.";
                        let _ = relay_transport::send_telegram_text_reply(
                            client,
                            bot_token,
                            msg.chat.id,
                            note,
                            Some(msg.message_id),
                        )
                        .await;
                    }
                }
                RunStatus::WaitingInput => {
                    if !notified_waiting_input {
                        notified_waiting_input = true;
                        let note = "❓ <b>Waiting for Input</b>\nJarvis paused waiting for clarification in the Jarvis desktop app.";
                        let _ = relay_transport::send_telegram_text_reply(
                            client,
                            bot_token,
                            msg.chat.id,
                            note,
                            Some(msg.message_id),
                        )
                        .await;
                    }
                }
                RunStatus::WaitingAuth => {
                    if !notified_waiting_auth {
                        notified_waiting_auth = true;
                        let note = "🔑 <b>Sign-In Required</b>\nJarvis paused waiting for authentication in the Jarvis desktop app.";
                        let _ = relay_transport::send_telegram_text_reply(
                            client,
                            bot_token,
                            msg.chat.id,
                            note,
                            Some(msg.message_id),
                        )
                        .await;
                    }
                }
                RunStatus::Running => {
                    if last_typing_ping.elapsed() >= TELEGRAM_TYPING_REFRESH_INTERVAL {
                        last_typing_ping = tokio::time::Instant::now();
                        let _ = relay_transport::send_telegram_chat_action(
                            client,
                            bot_token,
                            msg.chat.id,
                            "typing",
                        )
                        .await;
                    }
                }
            }
        }

        if tokio::time::Instant::now() >= deadline {
            let status_now = rt
                .db
                .get_run(&run.id)
                .ok()
                .flatten()
                .map(|r| r.status)
                .unwrap_or(RunStatus::Running);
            let reply = if status_now == RunStatus::WaitingApproval {
                "🔐 <b>Still Waiting for Approval</b>\nSend <code>/approvals</code> or tap the approval buttons to let Jarvis continue.".to_string()
            } else {
                format!(
                    "⏳ <b>Still working in the background</b>\nJarvis is still finishing your turn on thread <code>{}</code>. Send <code>/status</code> or check Jarvis desktop shortly.",
                    relay_transport::escape_telegram_html(TELEGRAM_JARVIS_THREAD_TITLE)
                )
            };
            if !(status_now == RunStatus::WaitingApproval && notified_waiting_approval) {
                let _ = relay_transport::send_telegram_text_reply(
                    client,
                    bot_token,
                    msg.chat.id,
                    &reply,
                    Some(msg.message_id),
                )
                .await;
            }
            break reply;
        }

        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {}
            ev = bus_rx.recv() => {
                match ev {
                    Ok(event) => {
                        if event.run_id.as_deref() == Some(run.id.as_str())
                            && matches!(
                                event.kind,
                                EventKind::AgentRunCompleted
                                    | EventKind::AgentRunFailed
                                    | EventKind::AgentRunCanceled
                                    | EventKind::ApprovalRequested
                                    | EventKind::ApprovalDecided
                                    | EventKind::ClarificationRequested
                                    | EventKind::ClarificationAnswered
                                    | EventKind::AgentWaitingForAuth
                            )
                        {
                            continue;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(
                            skipped,
                            run_id = %run.id,
                            "Telegram chat bridge lagged behind durable EventBus; reconciling run status from SQLite"
                        );
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        break "⚠️ Jarvis daemon is shutting down.".to_string();
                    }
                }
            }
            _ = poll_tick.tick() => {}
        }
    };

    Ok(TelegramMessageOutcome {
        command: "chat".to_string(),
        reply_text: final_reply,
        mission_id: None,
        deduplicated: false,
        thread_id: Some(thread.id),
        run_id: Some(run.id),
        approvals_listed: 0,
    })
}
