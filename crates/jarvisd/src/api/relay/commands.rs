use super::chat_bridge::handle_telegram_chat;
use super::{short_id, truncate_inline};
use crate::db::missions::MissionListFilter;
use crate::missions::budget::dimension_label;
use crate::missions::MissionService;
use crate::policy::relay;
use crate::relay_transport::{self, TelegramBotCommand};
use crate::state::AgentRuntime;
use jarvis_core::{
    CancelMissionRequest, CreateMissionRequest, MissionMode, MissionRecord, MissionSource,
    MissionStatus, ResumeMissionRequest,
};
use serde_json::json;
use std::sync::Arc;
use tracing::{debug, info, warn};

#[derive(Debug, Clone)]
pub(super) struct TelegramMessageOutcome {
    pub command: String,
    pub reply_text: String,
    pub mission_id: Option<String>,
    pub deduplicated: bool,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
    pub approvals_listed: usize,
}

impl TelegramMessageOutcome {
    pub(super) fn log_debug(&self) {
        debug!(
            command = %self.command,
            reply_len = self.reply_text.len(),
            mission_id = ?self.mission_id,
            deduplicated = self.deduplicated,
            thread_id = ?self.thread_id,
            run_id = ?self.run_id,
            approvals_listed = self.approvals_listed,
            "Handled Telegram message"
        );
    }
}

fn mission_status_emoji(status: MissionStatus) -> &'static str {
    match status {
        MissionStatus::Running => "🟢",
        MissionStatus::Queued => "🕒",
        MissionStatus::WaitingApproval => "🔐",
        MissionStatus::WaitingInput => "❓",
        MissionStatus::PausedBudget => "💸",
        MissionStatus::Interrupted => "⚠️",
        MissionStatus::Completed => "✅",
        MissionStatus::Failed => "❌",
        MissionStatus::Canceled => "🛑",
    }
}

fn format_compact_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", (n as f64) / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", (n as f64) / 1_000.0)
    } else {
        n.to_string()
    }
}

fn format_mission_budget_usage(m: &MissionRecord) -> String {
    let tok_part = match m.budget.max_tokens {
        Some(cap) => format!(
            "{}/{} tok",
            format_compact_tokens(m.usage.total_tokens),
            format_compact_tokens(cap)
        ),
        None => format!("{} tok", format_compact_tokens(m.usage.total_tokens)),
    };
    let tool_part = match m.budget.max_tool_calls {
        Some(cap) => format!("{}/{} tools", m.usage.tool_calls, cap),
        None => format!("{} tools", m.usage.tool_calls),
    };
    let active_secs = m.usage.elapsed_active_ms / 1_000;
    let time_part = match m.budget.max_wall_clock_secs {
        Some(cap) => format!("{active_secs}s/{cap}s"),
        None => format!("{active_secs}s"),
    };
    format!("{tok_part} · {tool_part} · {time_part}")
}

fn format_help_reply() -> String {
    [
        "<b>🤖 Jarvis Telegram Commands</b>",
        "",
        "• <code>/brief</code> (or <code>/status</code>) — Active missions, pending approvals &amp; paused-budget summary",
        "• <code>/missions</code> — Active &amp; recent missions with short IDs and budget usage",
        "• <code>/approvals</code> — Pending approvals with 1-tap ✅ Approve / ❌ Reject buttons",
        "• <code>/mission &lt;goal&gt;</code> — Launch a durable single-agent mission",
        "• <code>/swarm &lt;goal&gt;</code> — Launch a multi-agent swarm mission",
        "• <code>/cancel &lt;id&gt;</code> — Cancel an active mission by ID prefix",
        "• <code>/resume &lt;id&gt;</code> — Resume a queued or interrupted mission",
        "• <code>/help</code> — Show this command cheat-sheet",
        "",
        "<i>Or send any plain text message to chat directly with Jarvis.</i>",
    ]
    .join("\n")
}

fn resolve_mission_by_prefix(
    svc: &MissionService,
    raw_prefix: &str,
    prefer_non_terminal: bool,
) -> Result<MissionRecord, String> {
    let prefix = raw_prefix.trim().to_ascii_lowercase();
    if prefix.is_empty() {
        return Err("Mission ID prefix is required.".to_string());
    }

    let find_in = |include_terminal: bool| -> Result<Vec<MissionRecord>, String> {
        let list = svc
            .list_missions(&MissionListFilter {
                include_terminal,
                limit: Some(250),
                ..Default::default()
            })
            .map_err(|err| format!("Failed to query missions: {err}"))?;
        if let Some(exact) = list
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(&prefix))
            .cloned()
        {
            return Ok(vec![exact]);
        }
        Ok(list
            .into_iter()
            .filter(|m| m.id.to_ascii_lowercase().starts_with(&prefix))
            .collect())
    };

    let mut matches = if prefer_non_terminal {
        find_in(false)?
    } else {
        find_in(true)?
    };
    if matches.is_empty() && prefer_non_terminal {
        matches = find_in(true)?;
    }

    match matches.len() {
        0 => Err(format!(
            "No mission found matching ID prefix <code>{}</code>.",
            relay_transport::escape_telegram_html(raw_prefix.trim())
        )),
        1 => Ok(matches.remove(0)),
        _ => {
            let candidates: Vec<String> = matches
                .iter()
                .take(5)
                .map(|m| {
                    format!(
                        "<code>{}</code> ({})",
                        relay_transport::escape_telegram_html(short_id(&m.id)),
                        relay_transport::escape_telegram_html(&truncate_inline(&m.title, 32))
                    )
                })
                .collect();
            Err(format!(
                "Prefix <code>{}</code> matched multiple missions — please provide more characters:\n• {}",
                relay_transport::escape_telegram_html(raw_prefix.trim()),
                candidates.join("\n• ")
            ))
        }
    }
}

/// Processes a single incoming Telegram `message` received via outbound long-polling.
/// Enforces strict `telegram_chat_id` authorization before executing any command or calling Jarvis.
pub(super) async fn process_telegram_poller_message(
    rt: &Arc<AgentRuntime>,
    client: &reqwest::Client,
    bot_token: &str,
    configured_chat_id: &str,
    msg: &relay_transport::TelegramPollIncomingMessage,
) -> Result<TelegramMessageOutcome, String> {
    let msg_chat_id = Some(msg.chat.id);
    let from_user_id = msg.from.as_ref().map(|u| u.id);
    if !relay_transport::is_authorized_telegram_chat(configured_chat_id, msg_chat_id, from_user_id) {
        warn!(
            message_chat_id = msg.chat.id,
            from_user_id = ?from_user_id,
            "Ignored Telegram message from unauthorized chat"
        );
        return Err("unauthorized chat".to_string());
    }

    let Some(raw_text) = msg.text.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(TelegramMessageOutcome {
            command: "ignored".to_string(),
            reply_text: String::new(),
            mission_id: None,
            deduplicated: false,
            thread_id: None,
            run_id: None,
            approvals_listed: 0,
        });
    };

    let Some(cmd) = relay_transport::parse_telegram_command(raw_text) else {
        return Ok(TelegramMessageOutcome {
            command: "ignored".to_string(),
            reply_text: String::new(),
            mission_id: None,
            deduplicated: false,
            thread_id: None,
            run_id: None,
            approvals_listed: 0,
        });
    };

    let svc = MissionService::new(Arc::clone(rt));

    match cmd {
        TelegramBotCommand::Help => {
            let reply = format_help_reply();
            let _ = relay_transport::send_telegram_text_reply(
                client,
                bot_token,
                msg.chat.id,
                &reply,
                Some(msg.message_id),
            )
            .await;
            Ok(TelegramMessageOutcome {
                command: "help".to_string(),
                reply_text: reply,
                mission_id: None,
                deduplicated: false,
                thread_id: None,
                run_id: None,
                approvals_listed: 0,
            })
        }

        TelegramBotCommand::Brief => {
            let open_missions = svc
                .list_missions(&MissionListFilter {
                    include_terminal: false,
                    limit: Some(50),
                    ..Default::default()
                })
                .map_err(|err| format!("failed to list missions: {err}"))?;
            let pending_approvals = rt
                .db
                .list_approvals(true)
                .map_err(|err| format!("failed to list approvals: {err}"))?;

            let active_count = open_missions
                .iter()
                .filter(|m| m.status.is_active())
                .count();
            let running_count = open_missions
                .iter()
                .filter(|m| m.status == MissionStatus::Running)
                .count();
            let waiting_human_count = open_missions
                .iter()
                .filter(|m| {
                    matches!(
                        m.status,
                        MissionStatus::WaitingApproval | MissionStatus::WaitingInput
                    )
                })
                .count();
            let paused_budget: Vec<&MissionRecord> = open_missions
                .iter()
                .filter(|m| m.status == MissionStatus::PausedBudget)
                .collect();
            let interrupted_count = open_missions
                .iter()
                .filter(|m| m.status == MissionStatus::Interrupted)
                .count();

            let mut lines = vec![
                "📊 <b>Jarvis Status Brief</b>".to_string(),
                String::new(),
                format!(
                    "• <b>Active missions:</b> {active_count} (running: {running_count}, waiting human: {waiting_human_count})"
                ),
                format!("• <b>Pending approvals:</b> {}", pending_approvals.len()),
                format!("• <b>Paused (budget):</b> {}", paused_budget.len()),
            ];
            if interrupted_count > 0 {
                lines.push(format!("• <b>Interrupted:</b> {interrupted_count}"));
            }

            if open_missions.is_empty() && pending_approvals.is_empty() {
                lines.push(String::new());
                lines.push("✨ All quiet — no active missions or pending approvals.".to_string());
            } else {
                if !paused_budget.is_empty() {
                    lines.push(String::new());
                    lines.push("💸 <b>Paused on Budget</b>".to_string());
                    for m in paused_budget.iter().take(5) {
                        let breach_note = m
                            .budget_breach
                            .as_ref()
                            .map(|b| format!(" ({})", dimension_label(b.dimension)))
                            .unwrap_or_default();
                        lines.push(format!(
                            "• <code>{}</code> <b>{}</b>{}",
                            relay_transport::escape_telegram_html(short_id(&m.id)),
                            relay_transport::escape_telegram_html(&truncate_inline(&m.title, 48)),
                            relay_transport::escape_telegram_html(&breach_note),
                        ));
                    }
                }

                let active_list: Vec<&MissionRecord> = open_missions
                    .iter()
                    .filter(|m| m.status.is_active())
                    .take(5)
                    .collect();
                if !active_list.is_empty() {
                    lines.push(String::new());
                    lines.push("🚀 <b>Active Missions</b>".to_string());
                    for m in active_list {
                        lines.push(format!(
                            "{} <code>{}</code> [{} · {}] {}",
                            mission_status_emoji(m.status),
                            relay_transport::escape_telegram_html(short_id(&m.id)),
                            m.mode.as_str(),
                            m.status.as_str(),
                            relay_transport::escape_telegram_html(&truncate_inline(&m.title, 48)),
                        ));
                    }
                }

                if !pending_approvals.is_empty() {
                    lines.push(String::new());
                    lines.push(
                        "Send <code>/approvals</code> to review &amp; decide pending approvals."
                            .to_string(),
                    );
                }
            }

            let reply = lines.join("\n");
            let _ = relay_transport::send_telegram_text_reply(
                client,
                bot_token,
                msg.chat.id,
                &reply,
                Some(msg.message_id),
            )
            .await;

            Ok(TelegramMessageOutcome {
                command: "brief".to_string(),
                reply_text: reply,
                mission_id: None,
                deduplicated: false,
                thread_id: None,
                run_id: None,
                approvals_listed: pending_approvals.len(),
            })
        }

        TelegramBotCommand::Missions => {
            let missions = svc
                .list_missions(&MissionListFilter {
                    include_terminal: true,
                    limit: Some(12),
                    ..Default::default()
                })
                .map_err(|err| format!("failed to list missions: {err}"))?;

            let reply = if missions.is_empty() {
                "📋 <b>No missions yet.</b>\nStart one with <code>/mission &lt;goal&gt;</code> or <code>/swarm &lt;goal&gt;</code>."
                    .to_string()
            } else {
                let mut lines = vec![format!(
                    "📋 <b>Missions</b> (showing {})",
                    missions.len()
                )];
                lines.push(String::new());
                for m in &missions {
                    lines.push(format!(
                        "{} <code>{}</code> [{} · {}] <b>{}</b>",
                        mission_status_emoji(m.status),
                        relay_transport::escape_telegram_html(short_id(&m.id)),
                        m.mode.as_str(),
                        m.status.as_str(),
                        relay_transport::escape_telegram_html(&truncate_inline(&m.title, 56)),
                    ));
                    lines.push(format!("   {}", format_mission_budget_usage(m)));
                }
                lines.push(String::new());
                lines.push(
                    "Use <code>/cancel &lt;id&gt;</code> or <code>/resume &lt;id&gt;</code>."
                        .to_string(),
                );
                lines.join("\n")
            };

            let _ = relay_transport::send_telegram_text_reply(
                client,
                bot_token,
                msg.chat.id,
                &reply,
                Some(msg.message_id),
            )
            .await;

            Ok(TelegramMessageOutcome {
                command: "missions".to_string(),
                reply_text: reply,
                mission_id: None,
                deduplicated: false,
                thread_id: None,
                run_id: None,
                approvals_listed: 0,
            })
        }

        TelegramBotCommand::Approvals => {
            let pending = rt
                .db
                .list_approvals(true)
                .map_err(|err| format!("failed to list pending approvals: {err}"))?;

            if pending.is_empty() {
                let reply = "✅ No pending approvals right now.".to_string();
                let _ = relay_transport::send_telegram_text_reply(
                    client,
                    bot_token,
                    msg.chat.id,
                    &reply,
                    Some(msg.message_id),
                )
                .await;
                return Ok(TelegramMessageOutcome {
                    command: "approvals".to_string(),
                    reply_text: reply,
                    mission_id: None,
                    deduplicated: false,
                    thread_id: None,
                    run_id: None,
                    approvals_listed: 0,
                });
            }

            let notif_cfg = rt.notifications_config();
            let signing_secret = rt.policy.resolve_relay_signing_secret(
                &rt.secrets,
                &notif_cfg.relay_signing_secret_env,
            );
            let ttl_secs = notif_cfg.relay_token_ttl_secs;

            let mut rendered_cards = Vec::new();
            let max_show = 10usize;
            for (idx, appr) in pending.iter().take(max_show).enumerate() {
                let risk_label = appr
                    .risk
                    .and_then(|r| serde_json::to_value(r).ok())
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_else(|| "unspecified".to_string());
                let args_compact = serde_json::to_string(&appr.tool_args).unwrap_or_default();
                let args_line = if args_compact.is_empty() || args_compact == "{}" {
                    String::new()
                } else {
                    format!(
                        "\n<b>Args:</b> <code>{}</code>",
                        relay_transport::escape_telegram_html(&truncate_inline(&args_compact, 220))
                    )
                };

                let card_text = format!(
                    "🔐 <b>Pending Approval</b> (<code>{}</code>)\n<b>Agent:</b> <code>{}</code> · <b>Tool:</b> <code>{}</code> · <b>Risk:</b> <code>{}</code>\n<b>Reason:</b> {}{}",
                    relay_transport::escape_telegram_html(short_id(&appr.id)),
                    relay_transport::escape_telegram_html(&appr.agent_id),
                    relay_transport::escape_telegram_html(&appr.tool_name),
                    relay_transport::escape_telegram_html(&risk_label),
                    relay_transport::escape_telegram_html(&truncate_inline(&appr.reason, 280)),
                    args_line,
                );

                let buttons = match relay::mint_telegram_approval_callbacks(
                    &rt.db,
                    &signing_secret,
                    &appr.id,
                    ttl_secs,
                ) {
                    Ok(minted) => Some(vec![
                        ("✅ Approve", minted.approve_callback_data),
                        ("❌ Reject", minted.reject_callback_data),
                    ]),
                    Err(err) => {
                        warn!(
                            approval_id = %appr.id,
                            error = %err,
                            "Failed to mint Telegram callback buttons for /approvals"
                        );
                        None
                    }
                };

                let _ = relay_transport::send_telegram_reply_with_buttons(
                    client,
                    bot_token,
                    msg.chat.id,
                    &card_text,
                    if idx == 0 { Some(msg.message_id) } else { None },
                    buttons.as_deref(),
                )
                .await;
                rendered_cards.push(card_text);
            }

            if pending.len() > max_show {
                let extra = format!(
                    "…and {} more pending approval(s) in Jarvis.",
                    pending.len() - max_show
                );
                let _ = relay_transport::send_telegram_text_reply(
                    client,
                    bot_token,
                    msg.chat.id,
                    &extra,
                    None,
                )
                .await;
                rendered_cards.push(extra);
            }

            Ok(TelegramMessageOutcome {
                command: "approvals".to_string(),
                reply_text: rendered_cards.join("\n\n"),
                mission_id: None,
                deduplicated: false,
                thread_id: None,
                run_id: None,
                approvals_listed: pending.len().min(max_show),
            })
        }

        TelegramBotCommand::CreateMission { mode, goal } => {
            let idempotency_key = format!("tg-msg:{}:{}", msg.chat.id, msg.message_id);
            let req = CreateMissionRequest {
                title: None,
                goal: goal.clone(),
                mode,
                source: Some(MissionSource::Api),
                source_ref: Some("telegram".to_string()),
                idempotency_key: Some(idempotency_key.clone()),
                owner_agent_id: Some("jarvis".to_string()),
                coordinator_thread_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: None,
                priority: None,
                budget: None,
                workers: Vec::new(),
                task_ids: Vec::new(),
                auto_start: true,
                metadata: json!({
                    "channel": "telegram",
                    "chat_id": msg.chat.id,
                    "message_id": msg.message_id,
                }),
            };

            match svc.create_mission(req, Some(&idempotency_key)).await {
                Ok(resp) => {
                    let m = resp.mission;
                    let sid = short_id(&m.id);
                    let header = if resp.deduplicated {
                        "♻️ <b>Mission Already Created</b> (deduplicated)"
                    } else {
                        "🚀 <b>Mission Created</b>"
                    };
                    let reply = format!(
                        "{header}\n<b>Title:</b> {}\n<b>ID:</b> <code>{}</code>\n<b>Mode:</b> <code>{}</code> · <b>Status:</b> <code>{}</code>\n\nSend <code>/cancel {}</code> to cancel or <code>/missions</code> to track progress.",
                        relay_transport::escape_telegram_html(&m.title),
                        relay_transport::escape_telegram_html(sid),
                        m.mode.as_str(),
                        m.status.as_str(),
                        relay_transport::escape_telegram_html(sid),
                    );
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    info!(
                        mission_id = %m.id,
                        mode = m.mode.as_str(),
                        deduplicated = resp.deduplicated,
                        "Handled Telegram mission creation command"
                    );
                    Ok(TelegramMessageOutcome {
                        command: if mode == MissionMode::Swarm {
                            "swarm".to_string()
                        } else {
                            "mission".to_string()
                        },
                        reply_text: reply,
                        mission_id: Some(m.id),
                        deduplicated: resp.deduplicated,
                        thread_id: m.coordinator_thread_id,
                        run_id: None,
                        approvals_listed: 0,
                    })
                }
                Err(err) => {
                    let reply = format!(
                        "❌ <b>Could not create mission</b>\n{}",
                        relay_transport::escape_telegram_html(&err.to_string())
                    );
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    Err(err.to_string())
                }
            }
        }

        TelegramBotCommand::CancelMission { id_prefix } => {
            let mission = match resolve_mission_by_prefix(&svc, &id_prefix, true) {
                Ok(m) => m,
                Err(msg_text) => {
                    let reply = format!("❌ {msg_text}");
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    return Ok(TelegramMessageOutcome {
                        command: "cancel".to_string(),
                        reply_text: reply,
                        mission_id: None,
                        deduplicated: false,
                        thread_id: None,
                        run_id: None,
                        approvals_listed: 0,
                    });
                }
            };

            if mission.status.is_terminal() {
                let reply = format!(
                    "ℹ️ Mission <code>{}</code> (<b>{}</b>) is already <code>{}</code>.",
                    relay_transport::escape_telegram_html(short_id(&mission.id)),
                    relay_transport::escape_telegram_html(&mission.title),
                    mission.status.as_str(),
                );
                let _ = relay_transport::send_telegram_text_reply(
                    client,
                    bot_token,
                    msg.chat.id,
                    &reply,
                    Some(msg.message_id),
                )
                .await;
                return Ok(TelegramMessageOutcome {
                    command: "cancel".to_string(),
                    reply_text: reply,
                    mission_id: Some(mission.id),
                    deduplicated: false,
                    thread_id: None,
                    run_id: None,
                    approvals_listed: 0,
                });
            }

            match svc
                .cancel_mission(
                    &mission.id,
                    CancelMissionRequest {
                        reason: Some("Canceled via Telegram".to_string()),
                    },
                )
                .await
            {
                Ok(canceled) => {
                    let reply = format!(
                        "🛑 <b>Mission Canceled</b>\n<b>Title:</b> {}\n<b>ID:</b> <code>{}</code>\n<b>Status:</b> <code>{}</code>",
                        relay_transport::escape_telegram_html(&canceled.title),
                        relay_transport::escape_telegram_html(short_id(&canceled.id)),
                        canceled.status.as_str(),
                    );
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    Ok(TelegramMessageOutcome {
                        command: "cancel".to_string(),
                        reply_text: reply,
                        mission_id: Some(canceled.id),
                        deduplicated: false,
                        thread_id: None,
                        run_id: None,
                        approvals_listed: 0,
                    })
                }
                Err(err) => {
                    let reply = format!(
                        "❌ <b>Could not cancel mission</b> <code>{}</code>\n{}",
                        relay_transport::escape_telegram_html(short_id(&mission.id)),
                        relay_transport::escape_telegram_html(&err.to_string())
                    );
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    Err(err.to_string())
                }
            }
        }

        TelegramBotCommand::ResumeMission { id_prefix } => {
            let mission = match resolve_mission_by_prefix(&svc, &id_prefix, true) {
                Ok(m) => m,
                Err(msg_text) => {
                    let reply = format!("❌ {msg_text}");
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    return Ok(TelegramMessageOutcome {
                        command: "resume".to_string(),
                        reply_text: reply,
                        mission_id: None,
                        deduplicated: false,
                        thread_id: None,
                        run_id: None,
                        approvals_listed: 0,
                    });
                }
            };

            if mission.status == MissionStatus::PausedBudget {
                let breach_line = mission
                    .budget_breach
                    .as_ref()
                    .map(|b| {
                        format!(
                            "\n<b>Breached limit:</b> <code>{}</code> (observed {:.0} / limit {:.0})",
                            dimension_label(b.dimension),
                            b.observed,
                            b.limit
                        )
                    })
                    .unwrap_or_default();
                let reply = format!(
                    "💸 <b>Mission Paused on Budget</b>\n<b>Title:</b> {}\n<b>ID:</b> <code>{}</code>{}\n\nPlease raise the mission's budget in Jarvis before resuming.",
                    relay_transport::escape_telegram_html(&mission.title),
                    relay_transport::escape_telegram_html(short_id(&mission.id)),
                    breach_line,
                );
                let _ = relay_transport::send_telegram_text_reply(
                    client,
                    bot_token,
                    msg.chat.id,
                    &reply,
                    Some(msg.message_id),
                )
                .await;
                return Ok(TelegramMessageOutcome {
                    command: "resume".to_string(),
                    reply_text: reply,
                    mission_id: Some(mission.id),
                    deduplicated: false,
                    thread_id: None,
                    run_id: None,
                    approvals_listed: 0,
                });
            }

            if !matches!(
                mission.status,
                MissionStatus::Queued | MissionStatus::Interrupted
            ) {
                let reply = format!(
                    "ℹ️ Mission <code>{}</code> (<b>{}</b>) is currently <code>{}</code> and cannot be resumed.",
                    relay_transport::escape_telegram_html(short_id(&mission.id)),
                    relay_transport::escape_telegram_html(&mission.title),
                    mission.status.as_str(),
                );
                let _ = relay_transport::send_telegram_text_reply(
                    client,
                    bot_token,
                    msg.chat.id,
                    &reply,
                    Some(msg.message_id),
                )
                .await;
                return Ok(TelegramMessageOutcome {
                    command: "resume".to_string(),
                    reply_text: reply,
                    mission_id: Some(mission.id),
                    deduplicated: false,
                    thread_id: None,
                    run_id: None,
                    approvals_listed: 0,
                });
            }

            match svc
                .resume_mission(
                    &mission.id,
                    ResumeMissionRequest {
                        instruction: None,
                        budget_override: None,
                        retry_interrupted_steps: true,
                    },
                )
                .await
            {
                Ok(resumed) => {
                    let reply = format!(
                        "▶️ <b>Mission Resumed</b>\n<b>Title:</b> {}\n<b>ID:</b> <code>{}</code>\n<b>Status:</b> <code>{}</code>",
                        relay_transport::escape_telegram_html(&resumed.title),
                        relay_transport::escape_telegram_html(short_id(&resumed.id)),
                        resumed.status.as_str(),
                    );
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    Ok(TelegramMessageOutcome {
                        command: "resume".to_string(),
                        reply_text: reply,
                        mission_id: Some(resumed.id),
                        deduplicated: false,
                        thread_id: resumed.coordinator_thread_id,
                        run_id: None,
                        approvals_listed: 0,
                    })
                }
                Err(err) => {
                    let reply = format!(
                        "❌ <b>Could not resume mission</b> <code>{}</code>\n{}",
                        relay_transport::escape_telegram_html(short_id(&mission.id)),
                        relay_transport::escape_telegram_html(&err.to_string())
                    );
                    let _ = relay_transport::send_telegram_text_reply(
                        client,
                        bot_token,
                        msg.chat.id,
                        &reply,
                        Some(msg.message_id),
                    )
                    .await;
                    Err(err.to_string())
                }
            }
        }

        TelegramBotCommand::InvalidUsage { command, usage } => {
            let reply = format!(
                "ℹ️ <b>{}</b>\n<code>{}</code>",
                relay_transport::escape_telegram_html(&command),
                relay_transport::escape_telegram_html(usage),
            );
            let _ = relay_transport::send_telegram_text_reply(
                client,
                bot_token,
                msg.chat.id,
                &reply,
                Some(msg.message_id),
            )
            .await;
            Ok(TelegramMessageOutcome {
                command: "invalid_usage".to_string(),
                reply_text: reply,
                mission_id: None,
                deduplicated: false,
                thread_id: None,
                run_id: None,
                approvals_listed: 0,
            })
        }

        TelegramBotCommand::UnknownCommand(name) => {
            let reply = format!(
                "❓ Unknown command <code>/{}</code>. Send <code>/help</code> to see available commands.",
                relay_transport::escape_telegram_html(&name)
            );
            let _ = relay_transport::send_telegram_text_reply(
                client,
                bot_token,
                msg.chat.id,
                &reply,
                Some(msg.message_id),
            )
            .await;
            Ok(TelegramMessageOutcome {
                command: "unknown".to_string(),
                reply_text: reply,
                mission_id: None,
                deduplicated: false,
                thread_id: None,
                run_id: None,
                approvals_listed: 0,
            })
        }

        TelegramBotCommand::Chat(prompt) => {
            handle_telegram_chat(rt, client, bot_token, msg, &prompt).await
        }
    }
}
