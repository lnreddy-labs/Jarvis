use super::commands::process_telegram_poller_message;
use super::truncate_inline;
use crate::policy::relay::{self, RelayAction};
use crate::relay_transport::{self, TelegramBotCommand};
use crate::state::AgentRuntime;
use chrono::Utc;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tracing::{info, warn};

// ---------------------------------------------------------------------------
// Outbound Telegram Long-Polling (`getUpdates`) — Zero Public URL Required
// ---------------------------------------------------------------------------

/// Processes a single Telegram `callback_query` received via outbound long-polling,
/// enforcing configured `telegram_chat_id` authorization + HMAC single-use verification.
pub(super) async fn process_telegram_poller_callback(
    rt: &Arc<AgentRuntime>,
    client: &reqwest::Client,
    bot_token: &str,
    configured_chat_id: &str,
    cb: &relay_transport::TelegramPollCallbackQuery,
) -> Result<(String, RelayAction), String> {
    let msg_chat_id = cb.message.as_ref().map(|m| m.chat.id);
    let from_user_id = cb.from.as_ref().map(|u| u.id);
    if !relay_transport::is_authorized_telegram_chat(configured_chat_id, msg_chat_id, from_user_id) {
        warn!(
            message_chat_id = ?msg_chat_id,
            from_user_id = ?from_user_id,
            "Ignored Telegram approval callback from unauthorized chat"
        );
        let _ = relay_transport::answer_telegram_callback_query(
            bot_token,
            &cb.id,
            "Jarvis: unauthorized Telegram chat",
            true,
        )
        .await;
        return Err("unauthorized chat".to_string());
    }

    let Some(data) = cb.data.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("callback_query.data is missing".to_string());
    };

    let notif_cfg = rt.notifications_config();
    let signing_secret = rt.policy.resolve_relay_signing_secret(
        &rt.secrets,
        &notif_cfg.relay_signing_secret_env,
    );

    let (approval_id, action, channel) =
        match relay::consume_and_verify_telegram_callback(&rt.db, &signing_secret, data, Utc::now())
        {
            Ok(res) => res,
            Err(err) => {
                let _ = relay_transport::answer_telegram_callback_query(
                    bot_token,
                    &cb.id,
                    &format!("Jarvis: {err}"),
                    true,
                )
                .await;
                return Err(err.to_string());
            }
        };

    let approved = action == RelayAction::Approve;
    let note = format!("Decided via {channel} long-polling ({})", action.as_str());
    match rt
        .resolve_approval(&approval_id, approved, "once", Some(note))
        .await
    {
        Ok(record) => {
            let _ = rt.db.revoke_relay_tokens_for_approval(&record.id);
            let feedback = if approved {
                format!("Approved `{}` in Jarvis ✅", record.tool_name)
            } else {
                format!("Rejected `{}` in Jarvis ❌", record.tool_name)
            };
            let _ = relay_transport::answer_telegram_callback_query(bot_token, &cb.id, &feedback, false).await;
            if let Some(ref msg) = cb.message {
                let status_line = if approved {
                    format!("✅ Approved in Jarvis ({})", record.tool_name)
                } else {
                    format!("❌ Rejected in Jarvis ({})", record.tool_name)
                };
                let _ = relay_transport::mark_telegram_approval_decided(
                    client,
                    bot_token,
                    msg.chat.id,
                    msg.message_id,
                    msg.text.as_deref(),
                    &status_line,
                )
                .await;
            }
            info!(
                approval_id = %record.id,
                action = action.as_str(),
                "Resolved approval via Telegram outbound long-polling"
            );
            Ok((record.id, action))
        }
        Err(err) => {
            let _ = rt.db.revoke_relay_tokens_for_approval(&approval_id);
            let _ = relay_transport::answer_telegram_callback_query(
                bot_token,
                &cb.id,
                &format!("Jarvis: {err}"),
                true,
            )
            .await;
            Err(err.to_string())
        }
    }
}

/// Processes a single Telegram 1-tap clarification choice `callback_query` (`cl:<short_id>:<idx>`)
/// received via outbound long-polling, enforcing configured `telegram_chat_id` authorization.
pub(super) async fn process_telegram_clarification_callback(
    rt: &Arc<AgentRuntime>,
    client: &reqwest::Client,
    bot_token: &str,
    configured_chat_id: &str,
    cb: &relay_transport::TelegramPollCallbackQuery,
) -> Result<(String, String), String> {
    let msg_chat_id = cb.message.as_ref().map(|m| m.chat.id);
    let from_user_id = cb.from.as_ref().map(|u| u.id);
    if !relay_transport::is_authorized_telegram_chat(configured_chat_id, msg_chat_id, from_user_id) {
        warn!(
            message_chat_id = ?msg_chat_id,
            from_user_id = ?from_user_id,
            "Ignored Telegram clarification choice callback from unauthorized chat"
        );
        let _ = relay_transport::answer_telegram_callback_query(
            bot_token,
            &cb.id,
            "Jarvis: unauthorized Telegram chat",
            true,
        )
        .await;
        return Err("unauthorized chat".to_string());
    }

    let Some(data) = cb.data.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("callback_query.data is missing".to_string());
    };

    let Some((id_prefix, opt_idx)) = relay_transport::parse_telegram_clarification_callback(data) else {
        return Err("malformed clarification callback data".to_string());
    };

    let matches = rt
        .db
        .find_clarifications_by_prefix(&id_prefix, true)
        .map_err(|err| format!("failed to look up clarification: {err}"))?;
    if matches.is_empty() {
        let _ = relay_transport::answer_telegram_callback_query(
            bot_token,
            &cb.id,
            "Jarvis: choice already answered or expired",
            true,
        )
        .await;
        return Err("clarification already answered or not found".to_string());
    }
    if matches.len() > 1 {
        let _ = relay_transport::answer_telegram_callback_query(
            bot_token,
            &cb.id,
            "Jarvis: ambiguous choice ID",
            true,
        )
        .await;
        return Err("ambiguous clarification ID prefix".to_string());
    }

    let target = &matches[0];
    let Some(chosen) = target.options.get(opt_idx).cloned() else {
        let _ = relay_transport::answer_telegram_callback_query(
            bot_token,
            &cb.id,
            "Jarvis: invalid choice option",
            true,
        )
        .await;
        return Err(format!("option index {opt_idx} out of range"));
    };

    match rt
        .resolve_clarification(&target.id, Some(chosen.clone()), false, false)
        .await
    {
        Ok((updated, _)) => {
            let feedback = format!("Selected: {} ✅", truncate_inline(&chosen, 120));
            let _ = relay_transport::answer_telegram_callback_query(bot_token, &cb.id, &feedback, false).await;
            if let Some(ref msg) = cb.message {
                let status_line = format!("✅ Answered in Jarvis: {chosen}");
                let _ = relay_transport::mark_telegram_approval_decided(
                    client,
                    bot_token,
                    msg.chat.id,
                    msg.message_id,
                    msg.text.as_deref(),
                    &status_line,
                )
                .await;
            }
            info!(
                clarification_id = %updated.id,
                option_index = opt_idx,
                "Resolved clarification choice via Telegram outbound long-polling"
            );
            Ok((updated.id, chosen))
        }
        Err(err) => {
            let _ = relay_transport::answer_telegram_callback_query(
                bot_token,
                &cb.id,
                &format!("Jarvis: {err}"),
                true,
            )
            .await;
            Err(err.to_string())
        }
    }
}

const TELEGRAM_POLLER_MEMORY_SCOPE: &str = "system";

pub(super) fn telegram_offset_memory_key(token_sha256_hex: &str) -> String {
    let prefix_len = token_sha256_hex.len().min(16);
    format!("telegram_poller_offset:{}", &token_sha256_hex[..prefix_len])
}

pub(super) fn load_persisted_telegram_offset(
    db: &crate::db::Database,
    token_sha256_hex: &str,
) -> Option<i64> {
    let key = telegram_offset_memory_key(token_sha256_hex);
    match db.search_memories(&key, Some(TELEGRAM_POLLER_MEMORY_SCOPE), 50) {
        Ok(rows) => rows
            .into_iter()
            .find(|m| m.scope == TELEGRAM_POLLER_MEMORY_SCOPE && m.key == key)
            .and_then(|m| m.value.trim().parse::<i64>().ok()),
        Err(err) => {
            warn!(
                error = %err,
                key = %key,
                "Failed to load persisted Telegram poller offset"
            );
            None
        }
    }
}

pub(super) fn persist_telegram_offset(
    db: &crate::db::Database,
    token_sha256_hex: &str,
    next_offset: i64,
) {
    let key = telegram_offset_memory_key(token_sha256_hex);
    if let Err(err) = db.upsert_memory_record(
        TELEGRAM_POLLER_MEMORY_SCOPE,
        &key,
        &next_offset.to_string(),
    ) {
        warn!(
            error = %err,
            key = %key,
            next_offset,
            "Failed to persist Telegram poller offset"
        );
    }
}

/// Processes a batch of polled Telegram updates, skipping any update with `update_id < next_offset`
/// and persisting `next_offset` in SQLite so daemon restarts do not replay handled updates.
pub(super) async fn process_telegram_poll_updates(
    rt: &Arc<AgentRuntime>,
    client: &reqwest::Client,
    token: &str,
    token_fp: &str,
    next_offset: &mut Option<i64>,
    updates: Vec<relay_transport::TelegramPollUpdate>,
) -> usize {
    let mut processed = 0usize;
    for upd in updates {
        if next_offset.is_some_and(|persisted| upd.update_id < persisted) {
            continue;
        }
        let candidate_offset = upd.update_id.saturating_add(1);
        if let Some(cb) = upd.callback_query {
            let chat_id = rt.notifications_config().telegram_chat_id;
            let is_clarification = cb
                .data
                .as_deref()
                .and_then(relay_transport::parse_telegram_clarification_callback)
                .is_some();
            if is_clarification {
                let _ = process_telegram_clarification_callback(rt, client, token, &chat_id, &cb)
                    .await;
            } else {
                let _ =
                    process_telegram_poller_callback(rt, client, token, &chat_id, &cb).await;
            }
        }
        if let Some(msg) = upd.message {
            let chat_id = rt.notifications_config().telegram_chat_id;
            let is_authorized = relay_transport::is_authorized_telegram_chat(
                &chat_id,
                Some(msg.chat.id),
                msg.from.as_ref().map(|u| u.id),
            );
            let is_chat = is_authorized
                && msg
                    .text
                    .as_deref()
                    .and_then(relay_transport::parse_telegram_command)
                    .is_some_and(|c| matches!(c, TelegramBotCommand::Chat(_)));
            if is_chat {
                // CRITICAL: Spawn Chat turns in the background so `getUpdates`
                // never blocks and continues receiving 1-tap Approve/Reject taps!
                let rt_bg = Arc::clone(rt);
                let client_bg = client.clone();
                let token_bg = token.to_string();
                tokio::spawn(async move {
                    match process_telegram_poller_message(
                        &rt_bg,
                        &client_bg,
                        &token_bg,
                        &chat_id,
                        &msg,
                    )
                    .await
                    {
                        Ok(outcome) => outcome.log_debug(),
                        Err(err) => {
                            warn!(error = %err, "Telegram background chat turn failed");
                        }
                    }
                });
            } else if let Ok(outcome) =
                process_telegram_poller_message(rt, client, token, &chat_id, &msg).await
            {
                outcome.log_debug();
            }
        }
        let advanced = next_offset.map_or(candidate_offset, |cur| cur.max(candidate_offset));
        *next_offset = Some(advanced);
        persist_telegram_offset(&rt.db, token_fp, advanced);
        processed += 1;
    }
    processed
}

/// Spawns the outbound Telegram `getUpdates` long-polling loop.
/// Automatically activates whenever `notifications.enabled && notifications.relay_enabled`,
/// `TELEGRAM_BOT_TOKEN` + `telegram_chat_id` are configured, and `public_callback_base_url`
/// is blank (so it never conflicts with an explicitly configured webhook).
pub fn spawn_telegram_poller(rt: Arc<AgentRuntime>, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(45))
            .build()
        {
            Ok(c) => c,
            Err(err) => {
                warn!(error = %err, "Failed to initialize HTTP client for Telegram long-poller");
                return;
            }
        };

        let mut next_offset: Option<i64> = None;
        let mut active_token_fingerprint: Option<String> = None;
        let mut backoff_secs: u64 = 2;

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            let notif = rt.notifications_config();
            let wants_polling = notif.enabled
                && notif.relay_enabled
                && notif.public_callback_base_url.trim().is_empty()
                && !notif.telegram_chat_id.trim().is_empty()
                && !notif.telegram_bot_token_env.trim().is_empty();

            let bot_token = if wants_polling {
                rt.secrets
                    .get_non_placeholder(notif.telegram_bot_token_env.trim())
            } else {
                None
            };

            let Some(token) = bot_token else {
                if active_token_fingerprint.take().is_some() {
                    next_offset = None;
                    info!("Telegram outbound long-polling paused (disabled, unconfigured, or webhook URL set)");
                }
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = tokio::time::sleep(Duration::from_secs(5)) => continue,
                }
            };

            let token_fp = relay::token_sha256_hex(&token);
            if active_token_fingerprint.as_deref() != Some(token_fp.as_str()) {
                next_offset = load_persisted_telegram_offset(&rt.db, &token_fp);
                if let Err(err) = relay_transport::delete_telegram_webhook(&client, &token).await {
                    warn!(error = %err, "Telegram deleteWebhook before long-polling failed");
                } else {
                    info!(
                        chat_id = %notif.telegram_chat_id.trim(),
                        initial_offset = ?next_offset,
                        "Telegram two-way outbound long-polling started (zero public URL required)"
                    );
                }
                active_token_fingerprint = Some(token_fp.clone());
                backoff_secs = 2;
            }

            let poll_fut = relay_transport::get_telegram_updates(&client, &token, next_offset, 25);
            let poll_res = tokio::select! {
                _ = shutdown_rx.changed() => break,
                res = poll_fut => res,
            };

            match poll_res {
                Ok(updates) => {
                    backoff_secs = 2;
                    let _ = process_telegram_poll_updates(
                        &rt,
                        &client,
                        &token,
                        &token_fp,
                        &mut next_offset,
                        updates,
                    )
                    .await;
                }
                Err(err) => {
                    warn!(
                        error = %err,
                        retry_in_secs = backoff_secs,
                        "Telegram getUpdates poll error; backing off"
                    );
                    let wait = Duration::from_secs(backoff_secs);
                    backoff_secs = (backoff_secs * 2).min(30);
                    tokio::select! {
                        _ = shutdown_rx.changed() => break,
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
        info!("Telegram outbound long-polling stopped");
    });
}
