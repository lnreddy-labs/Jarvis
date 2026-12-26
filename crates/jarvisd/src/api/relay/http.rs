use super::pages::{
    html_response, render_confirmation_page, render_status_page, verify_error_status, wants_json,
};
use super::truncate_inline;
use crate::policy::relay;
use crate::relay_transport;
use crate::state::AgentRuntime;
use crate::teams_webhook;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use jarvis_core::ApprovalStatus;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tracing::{info, warn};

// ---------------------------------------------------------------------------
// GET /api/relay/approvals/:token (Scanner-safe confirmation page)
// ---------------------------------------------------------------------------

pub(in crate::api) async fn get_approval_confirmation_page(
    State(rt): State<Arc<AgentRuntime>>,
    Path(token): Path<String>,
) -> Response {
    let notif_cfg = rt.notifications_config();
    if !notif_cfg.relay_enabled {
        return html_response(
            StatusCode::FORBIDDEN,
            render_status_page(
                "Relay Disabled",
                "Remote approval relay is disabled",
                "Remote approval callbacks are currently disabled in Jarvis settings.",
                "#b54708",
            ),
        );
    }
    let secret = rt.policy.resolve_relay_signing_secret(
        &rt.secrets,
        &notif_cfg.relay_signing_secret_env,
    );
    let now = Utc::now();

    let claims = match relay::verify_signed_token(&secret, &token, now) {
        Ok(c) => c,
        Err(err) => {
            return html_response(
                verify_error_status(&err),
                render_status_page(
                    "Invalid Approval Link",
                    "Approval link unavailable",
                    &err.to_string(),
                    "#b54708",
                ),
            );
        }
    };

    let token_hash = relay::token_sha256_hex(token.trim());
    let stored = match rt.db.get_relay_token(&token_hash) {
        Ok(Some(row)) => row,
        Ok(None) => {
            return html_response(
                StatusCode::GONE,
                render_status_page(
                    "Link Expired",
                    "Approval link not recognized",
                    "This single-use approval link is unknown or has been cleared.",
                    "#b54708",
                ),
            );
        }
        Err(err) => {
            return html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                render_status_page(
                    "Error",
                    "Could not verify approval link",
                    &err.to_string(),
                    "#c93b3b",
                ),
            );
        }
    };

    if stored.consumed_at.is_some() || stored.expires_at <= now {
        return html_response(
            StatusCode::GONE,
            render_status_page(
                "Link Already Used",
                "This approval link has already been used or expired",
                "Remote approval links are single-use and cannot be replayed.",
                "#b54708",
            ),
        );
    }

    let approval = match rt.db.get_approval(&claims.approval_id) {
        Ok(Some(a)) => a,
        Ok(None) => {
            return html_response(
                StatusCode::NOT_FOUND,
                render_status_page(
                    "Not Found",
                    "Approval request not found",
                    "The referenced approval no longer exists.",
                    "#b54708",
                ),
            );
        }
        Err(err) => {
            return html_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                render_status_page(
                    "Error",
                    "Could not load approval details",
                    &err.to_string(),
                    "#c93b3b",
                ),
            );
        }
    };

    if approval.status != ApprovalStatus::Pending {
        return html_response(
            StatusCode::CONFLICT,
            render_status_page(
                "Already Decided",
                "Approval already decided",
                &format!(
                    "Tool `{}` for agent `{}` was already marked `{}`.",
                    approval.tool_name,
                    approval.agent_id,
                    approval.status.as_str()
                ),
                "#3b6cb7",
            ),
        );
    }

    html_response(
        StatusCode::OK,
        render_confirmation_page(
            token.trim(),
            claims.action,
            &claims.channel,
            &stored.expires_at.to_rfc3339(),
            &approval,
        ),
    )
}

// ---------------------------------------------------------------------------
// POST /api/relay/approvals/:token/confirm (Atomic consume + decide_approval)
// ---------------------------------------------------------------------------

pub(in crate::api) async fn confirm_approval_relay(
    State(rt): State<Arc<AgentRuntime>>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    let as_json = wants_json(&headers);
    let notif_cfg = rt.notifications_config();
    if !notif_cfg.relay_enabled {
        if as_json {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": "remote approval relay is disabled" })),
            )
                .into_response();
        }
        return html_response(
            StatusCode::FORBIDDEN,
            render_status_page(
                "Relay Disabled",
                "Remote approval relay is disabled",
                "Remote approval callbacks are currently disabled in Jarvis settings.",
                "#b54708",
            ),
        );
    }
    let secret = rt.policy.resolve_relay_signing_secret(
        &rt.secrets,
        &notif_cfg.relay_signing_secret_env,
    );
    let now = Utc::now();

    let claims = match relay::consume_and_verify_signed_token(&rt.db, &secret, &token, now) {
        Ok(c) => c,
        Err(err) => {
            let status = verify_error_status(&err);
            if as_json {
                return (
                    status,
                    Json(json!({ "ok": false, "error": err.to_string() })),
                )
                    .into_response();
            }
            return html_response(
                status,
                render_status_page(
                    "Approval Link Rejected",
                    "Could not apply decision",
                    &err.to_string(),
                    "#b54708",
                ),
            );
        }
    };

    let note = Some(format!(
        "Decided via remote approval relay ({})",
        claims.channel
    ));
    match rt
        .resolve_approval(&claims.approval_id, claims.action.is_approved(), "once", note)
        .await
    {
        Ok(record) => {
            let _ = rt.db.revoke_relay_tokens_for_approval(&record.id);
            info!(
                approval_id = %record.id,
                action = claims.action.as_str(),
                channel = %claims.channel,
                "Resolved approval via remote relay callback"
            );
            if as_json {
                return (
                    StatusCode::OK,
                    Json(json!({
                        "ok": true,
                        "action": claims.action.as_str(),
                        "channel": claims.channel,
                        "approval": record,
                    })),
                )
                    .into_response();
            }
            let (heading, accent) = if claims.action.is_approved() {
                ("Action Approved", "#1f8f5f")
            } else {
                ("Action Rejected", "#c93b3b")
            };
            html_response(
                StatusCode::OK,
                render_status_page(
                    heading,
                    heading,
                    &format!(
                        "Tool `{}` for agent `{}` has been marked `{}`. You can close this tab.",
                        record.tool_name,
                        record.agent_id,
                        record.status.as_str()
                    ),
                    accent,
                ),
            )
        }
        Err(err) => {
            let _ = rt.db.revoke_relay_tokens_for_approval(&claims.approval_id);
            if as_json {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({ "ok": false, "error": err.to_string() })),
                )
                    .into_response();
            }
            html_response(
                StatusCode::CONFLICT,
                render_status_page(
                    "Already Decided",
                    "Approval could not be updated",
                    &err.to_string(),
                    "#3b6cb7",
                ),
            )
        }
    }
}

// ---------------------------------------------------------------------------
// POST /api/relay/telegram/webhook
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(in crate::api) struct TelegramUpdate {
    #[serde(default)]
    callback_query: Option<TelegramCallbackQuery>,
}

#[derive(Debug, Deserialize)]
pub(in crate::api) struct TelegramWebhookUser {
    id: i64,
}

#[derive(Debug, Deserialize)]
pub(in crate::api) struct TelegramWebhookChat {
    id: i64,
}

#[derive(Debug, Deserialize)]
pub(in crate::api) struct TelegramWebhookMessage {
    chat: TelegramWebhookChat,
}

#[derive(Debug, Deserialize)]
pub(in crate::api) struct TelegramCallbackQuery {
    id: String,
    #[serde(default)]
    from: Option<TelegramWebhookUser>,
    #[serde(default)]
    message: Option<TelegramWebhookMessage>,
    #[serde(default)]
    data: Option<String>,
}

pub(in crate::api) async fn telegram_webhook(
    State(rt): State<Arc<AgentRuntime>>,
    headers: HeaderMap,
    Json(update): Json<TelegramUpdate>,
) -> Response {
    let notif_cfg = rt.notifications_config();
    if !notif_cfg.relay_enabled {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "remote approval relay is disabled" })),
        )
            .into_response();
    }

    let provided_secret = headers
        .get("x-telegram-bot-api-secret-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    if !relay::verify_telegram_webhook_secret(
        &rt.secrets,
        &notif_cfg.relay_signing_secret_env,
        provided_secret,
    ) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "invalid Telegram webhook secret token" })),
        )
            .into_response();
    }

    let Some(cb) = update.callback_query else {
        return (StatusCode::OK, Json(json!({ "ok": true, "ignored": true }))).into_response();
    };

    let msg_chat_id = cb.message.as_ref().map(|m| m.chat.id);
    let from_user_id = cb.from.as_ref().map(|u| u.id);
    if !relay_transport::is_authorized_telegram_chat(
        &notif_cfg.telegram_chat_id,
        msg_chat_id,
        from_user_id,
    ) {
        warn!(
            message_chat_id = ?msg_chat_id,
            from_user_id = ?from_user_id,
            "Rejected Telegram webhook callback from unauthorized chat"
        );
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "unauthorized Telegram chat" })),
        )
            .into_response();
    }

    let Some(data) = cb.data.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "callback_query.data is missing" })),
        )
            .into_response();
    };

    let bot_token = rt
        .secrets
        .get_non_placeholder(&notif_cfg.telegram_bot_token_env);

    // Handle 1-tap clarification choice callbacks (`cl:<short_id>:<idx>` / `clarify:<id>:<idx>`)
    if let Some((id_prefix, opt_idx)) = relay_transport::parse_telegram_clarification_callback(data) {
        let matches = match rt.db.find_clarifications_by_prefix(&id_prefix, true) {
            Ok(m) => m,
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": err.to_string() })),
                )
                    .into_response();
            }
        };
        if matches.len() != 1 {
            let err_msg = if matches.is_empty() {
                "choice already answered or expired"
            } else {
                "ambiguous choice ID prefix"
            };
            if let Some(tok) = bot_token {
                let cb_id = cb.id.clone();
                let msg = format!("Jarvis: {err_msg}");
                tokio::spawn(async move {
                    let _ = relay_transport::answer_telegram_callback_query(&tok, &cb_id, &msg, true).await;
                });
            }
            return (
                StatusCode::GONE,
                Json(json!({ "ok": false, "error": err_msg })),
            )
                .into_response();
        }
        let target = &matches[0];
        let Some(chosen) = target.options.get(opt_idx).cloned() else {
            let err_msg = format!("choice option index {opt_idx} out of range");
            if let Some(tok) = bot_token {
                let cb_id = cb.id.clone();
                let msg = format!("Jarvis: {err_msg}");
                tokio::spawn(async move {
                    let _ = relay_transport::answer_telegram_callback_query(&tok, &cb_id, &msg, true).await;
                });
            }
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": err_msg })),
            )
                .into_response();
        };

        return match rt
            .resolve_clarification(&target.id, Some(chosen.clone()), false, false)
            .await
        {
            Ok((updated, _)) => {
                let feedback = format!("Jarvis: selected \"{}\"", truncate_inline(&chosen, 120));
                if let Some(tok) = bot_token {
                    let cb_id = cb.id.clone();
                    tokio::spawn(async move {
                        let _ = relay_transport::answer_telegram_callback_query(&tok, &cb_id, &feedback, false)
                            .await;
                    });
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "ok": true,
                        "clarification_id": updated.id,
                        "option_index": opt_idx,
                        "answer": chosen,
                        "clarification": updated,
                    })),
                )
                    .into_response()
            }
            Err(err) => {
                if let Some(tok) = bot_token {
                    let cb_id = cb.id.clone();
                    let msg = format!("Jarvis: {err}");
                    tokio::spawn(async move {
                        let _ = relay_transport::answer_telegram_callback_query(&tok, &cb_id, &msg, true).await;
                    });
                }
                (
                    StatusCode::CONFLICT,
                    Json(json!({ "ok": false, "error": err.to_string() })),
                )
                    .into_response()
            }
        };
    }

    let signing_secret = rt.policy.resolve_relay_signing_secret(
        &rt.secrets,
        &notif_cfg.relay_signing_secret_env,
    );

    let (approval_id, action, channel) =
        match relay::consume_and_verify_telegram_callback(&rt.db, &signing_secret, data, Utc::now())
        {
            Ok(res) => res,
            Err(err) => {
                if let Some(tok) = bot_token {
                    let cb_id = cb.id.clone();
                    let msg = format!("Jarvis: {err}");
                    tokio::spawn(async move {
                        let _ =
                            relay_transport::answer_telegram_callback_query(&tok, &cb_id, &msg, true).await;
                    });
                }
                return (
                    verify_error_status(&err),
                    Json(json!({ "ok": false, "error": err.to_string() })),
                )
                    .into_response();
            }
        };

    match rt
        .resolve_approval(
            &approval_id,
            action.is_approved(),
            "once",
            Some(format!("Decided via Telegram relay ({channel})")),
        )
        .await
    {
        Ok(record) => {
            let _ = rt.db.revoke_relay_tokens_for_approval(&record.id);
            let feedback = format!(
                "Jarvis: {} `{}` ({})",
                if action.is_approved() {
                    "Approved"
                } else {
                    "Rejected"
                },
                record.tool_name,
                record.agent_id
            );
            if let Some(tok) = bot_token {
                let cb_id = cb.id.clone();
                tokio::spawn(async move {
                    if let Err(err) =
                        relay_transport::answer_telegram_callback_query(&tok, &cb_id, &feedback, false).await
                    {
                        warn!(error = %err, "Failed to answer Telegram callback query");
                    }
                });
            }
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "approval_id": record.id,
                    "action": action.as_str(),
                    "status": record.status.as_str(),
                    "approval": record,
                })),
            )
                .into_response()
        }
        Err(err) => {
            let _ = rt.db.revoke_relay_tokens_for_approval(&approval_id);
            if let Some(tok) = bot_token {
                let cb_id = cb.id.clone();
                let msg = format!("Jarvis: {err}");
                tokio::spawn(async move {
                    let _ = relay_transport::answer_telegram_callback_query(&tok, &cb_id, &msg, true).await;
                });
            }
            (
                StatusCode::CONFLICT,
                Json(json!({ "ok": false, "error": err.to_string() })),
            )
                .into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// POST /api/relay/test (Authenticated test dispatch across configured channels)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
struct RelayChannelTestResult {
    channel: &'static str,
    configured: bool,
    sent: bool,
    detail: String,
}

pub(in crate::api) async fn test_relay(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    let notif = rt.notifications_config();
    let title = "Jarvis Remote Relay Test";
    let summary = "Test notification from Jarvis. Interactive approval relays are ready for away-from-desk decisions.";
    let facts = vec![
        ("Relay Enabled", notif.relay_enabled.to_string()),
        (
            "Callback Mode",
            if !notif.public_callback_base_url.trim().is_empty() {
                notif.public_callback_base_url.clone()
            } else if !notif.telegram_chat_id.trim().is_empty() {
                "Telegram Long-Polling (outbound, no public URL)".to_string()
            } else {
                "Not set".to_string()
            },
        ),
    ];
    let action_url = format!("{}/", notif.ui_base_url.trim().trim_end_matches('/'));

    let mut channels: Vec<RelayChannelTestResult> = Vec::with_capacity(3);

    // 1. Microsoft Teams
    let teams_url = rt
        .secrets
        .get_non_placeholder(&notif.teams_webhook_url_env);
    if let Some(url) = teams_url {
        match teams_webhook::post_teams_notification(
            &url,
            title,
            summary,
            "info",
            Some(&action_url),
            &facts,
        )
        .await
        {
            Ok(v) => channels.push(RelayChannelTestResult {
                channel: "teams",
                configured: true,
                sent: true,
                detail: format!("Delivered (HTTP {})", v["status"]),
            }),
            Err(err) => channels.push(RelayChannelTestResult {
                channel: "teams",
                configured: true,
                sent: false,
                detail: err.to_string(),
            }),
        }
    } else {
        channels.push(RelayChannelTestResult {
            channel: "teams",
            configured: false,
            sent: false,
            detail: format!("{} not configured", notif.teams_webhook_url_env),
        });
    }

    // 2. Slack
    let slack_url = rt
        .secrets
        .get_non_placeholder(&notif.slack_webhook_url_env);
    if let Some(url) = slack_url {
        match relay_transport::post_slack_notification(
            &url,
            title,
            summary,
            "info",
            Some(&action_url),
            &facts,
            None,
        )
        .await
        {
            Ok(v) => channels.push(RelayChannelTestResult {
                channel: "slack",
                configured: true,
                sent: true,
                detail: format!("Delivered (HTTP {})", v["status"]),
            }),
            Err(err) => channels.push(RelayChannelTestResult {
                channel: "slack",
                configured: true,
                sent: false,
                detail: err.to_string(),
            }),
        }
    } else {
        channels.push(RelayChannelTestResult {
            channel: "slack",
            configured: false,
            sent: false,
            detail: format!("{} not configured", notif.slack_webhook_url_env),
        });
    }

    // 3. Telegram
    let tg_token = rt
        .secrets
        .get_non_placeholder(&notif.telegram_bot_token_env);
    let tg_chat = notif.telegram_chat_id.trim();
    if let (Some(token), false) = (tg_token, tg_chat.is_empty()) {
        match relay_transport::post_telegram_notification(
            &token,
            tg_chat,
            title,
            summary,
            "info",
            Some(&action_url),
            &facts,
            None,
        )
        .await
        {
            Ok(v) => channels.push(RelayChannelTestResult {
                channel: "telegram",
                configured: true,
                sent: true,
                detail: format!("Delivered (HTTP {})", v["status"]),
            }),
            Err(err) => channels.push(RelayChannelTestResult {
                channel: "telegram",
                configured: true,
                sent: false,
                detail: err.to_string(),
            }),
        }
    } else {
        let missing = if tg_chat.is_empty() {
            format!(
                "{} or telegram_chat_id not configured",
                notif.telegram_bot_token_env
            )
        } else {
            format!("{} not configured", notif.telegram_bot_token_env)
        };
        channels.push(RelayChannelTestResult {
            channel: "telegram",
            configured: false,
            sent: false,
            detail: missing,
        });
    }

    let any_sent = channels.iter().any(|c| c.sent);
    let any_configured = channels.iter().any(|c| c.configured);

    let body: Value = json!({
        "ok": any_sent || !any_configured,
        "any_configured": any_configured,
        "any_sent": any_sent,
        "relay_enabled": notif.relay_enabled,
        "public_callback_base_url": notif.public_callback_base_url,
        "channels": channels,
    });
    (StatusCode::OK, Json(body))
}
