use crate::db::missions::MissionListFilter;
use crate::db::CreateThreadOptions;
use crate::missions::budget::dimension_label;
use crate::missions::MissionService;
use crate::policy::relay::{self, RelayAction, RelayVerifyError, TelegramBotCommand};
use crate::runtime::AgentRuntime;
use crate::teams_webhook;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use jarvis_core::{
    ApprovalRecord, ApprovalStatus, CancelMissionRequest, CorrelationContext, CreateMissionRequest,
    EventKind, MissionMode, MissionRecord, MissionSource, MissionStatus, ResumeMissionRequest,
    RunStatus, ThreadRecord,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tracing::{info, warn};

// ---------------------------------------------------------------------------
// Helpers: HTML rendering & content negotiation
// ---------------------------------------------------------------------------

fn wants_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|accept| {
            let lower = accept.to_ascii_lowercase();
            lower.contains("application/json") && !lower.contains("text/html")
        })
        .unwrap_or(false)
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn html_response(status: StatusCode, body: String) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store, max-age=0"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Html(body),
    )
        .into_response()
}

fn render_status_page(title: &str, heading: &str, message: &str, accent: &str) -> String {
    let safe_title = escape_html(title);
    let safe_heading = escape_html(heading);
    let safe_message = escape_html(message);
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{safe_title} · Jarvis</title>
  <style>
    :root {{ color-scheme: light dark; }}
    body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; margin: 0; padding: 32px 16px; background: #0f1115; color: #e8ecf1; }}
    .card {{ max-width: 520px; margin: 0 auto; background: #171b22; border: 1px solid #2b3240; border-radius: 12px; padding: 24px; box-shadow: 0 12px 32px rgba(0,0,0,0.35); }}
    .badge {{ display: inline-block; font-size: 12px; font-weight: 600; letter-spacing: 0.04em; text-transform: uppercase; padding: 4px 10px; border-radius: 999px; background: {accent}; color: #fff; margin-bottom: 12px; }}
    h1 {{ font-size: 20px; margin: 0 0 10px; }}
    p {{ font-size: 14px; line-height: 1.55; color: #b5bfce; margin: 0; }}
  </style>
</head>
<body>
  <main class="card">
    <div class="badge">Jarvis Remote Relay</div>
    <h1>{safe_heading}</h1>
    <p>{safe_message}</p>
  </main>
</body>
</html>"#
    )
}

fn render_confirmation_page(
    token: &str,
    action: RelayAction,
    channel: &str,
    expires_at_rfc3339: &str,
    approval: &ApprovalRecord,
) -> String {
    let is_approve = action.is_approved();
    let action_label = if is_approve {
        "Confirm Approve"
    } else {
        "Confirm Reject"
    };
    let badge_text = if is_approve {
        "Approve Action"
    } else {
        "Reject Action"
    };
    let accent = if is_approve { "#1f8f5f" } else { "#c93b3b" };
    let args_pretty = serde_json::to_string_pretty(&approval.tool_args).unwrap_or_default();
    let args_preview = if args_pretty.chars().count() > 800 {
        let clipped: String = args_pretty.chars().take(800).collect();
        format!("{clipped}…")
    } else {
        args_pretty
    };
    let risk_label = approval
        .risk
        .and_then(|r| serde_json::to_value(r).ok())
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "unspecified".to_string());

    let safe_token = escape_html(token);
    let safe_agent = escape_html(&approval.agent_id);
    let safe_tool = escape_html(&approval.tool_name);
    let safe_reason = escape_html(&approval.reason);
    let safe_risk = escape_html(&risk_label);
    let safe_channel = escape_html(channel);
    let safe_expires = escape_html(expires_at_rfc3339);
    let safe_args = escape_html(&args_preview);

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{badge_text} · Jarvis</title>
  <style>
    :root {{ color-scheme: light dark; }}
    body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; margin: 0; padding: 32px 16px; background: #0f1115; color: #e8ecf1; }}
    .card {{ max-width: 560px; margin: 0 auto; background: #171b22; border: 1px solid #2b3240; border-radius: 12px; padding: 24px; box-shadow: 0 12px 32px rgba(0,0,0,0.35); }}
    .badge {{ display: inline-block; font-size: 12px; font-weight: 600; letter-spacing: 0.04em; text-transform: uppercase; padding: 4px 10px; border-radius: 999px; background: {accent}; color: #fff; margin-bottom: 12px; }}
    h1 {{ font-size: 20px; margin: 0 0 8px; }}
    .sub {{ font-size: 13px; color: #98a4b8; margin: 0 0 18px; }}
    dl {{ display: grid; grid-template-columns: 110px 1fr; gap: 8px 12px; margin: 0 0 18px; font-size: 14px; }}
    dt {{ color: #8c98ab; font-weight: 600; }}
    dd {{ margin: 0; word-break: break-word; }}
    pre {{ background: #101319; border: 1px solid #252c38; border-radius: 8px; padding: 12px; font-size: 12px; overflow-x: auto; max-height: 220px; color: #d5dce6; }}
    .btn {{ width: 100%; border: 0; border-radius: 8px; padding: 12px 16px; font-size: 15px; font-weight: 600; cursor: pointer; color: #fff; background: {accent}; }}
    .btn:hover {{ opacity: 0.92; }}
    .meta {{ margin-top: 14px; font-size: 12px; color: #7e8a9e; }}
  </style>
</head>
<body>
  <main class="card">
    <div class="badge">{badge_text}</div>
    <h1>Confirm Remote Approval</h1>
    <p class="sub">This confirmation step prevents email or chat link scanners from automatically triggering decisions.</p>
    <dl>
      <dt>Agent</dt><dd>{safe_agent}</dd>
      <dt>Tool</dt><dd><code>{safe_tool}</code></dd>
      <dt>Risk</dt><dd>{safe_risk}</dd>
      <dt>Reason</dt><dd>{safe_reason}</dd>
      <dt>Channel</dt><dd>{safe_channel}</dd>
    </dl>
    <pre>{safe_args}</pre>
    <form method="post" action="/api/relay/approvals/{safe_token}/confirm">
      <button type="submit" class="btn">{action_label}</button>
    </form>
    <div class="meta">Single-use link · expires {safe_expires}</div>
  </main>
</body>
</html>"#
    )
}

fn verify_error_status(err: &RelayVerifyError) -> StatusCode {
    match err {
        RelayVerifyError::Malformed | RelayVerifyError::ActionMismatch => StatusCode::BAD_REQUEST,
        RelayVerifyError::InvalidSignature => StatusCode::UNAUTHORIZED,
        RelayVerifyError::Expired | RelayVerifyError::NotFoundOrConsumed => StatusCode::GONE,
    }
}

// ---------------------------------------------------------------------------
// GET /api/relay/approvals/:token (Scanner-safe confirmation page)
// ---------------------------------------------------------------------------

pub(super) async fn get_approval_confirmation_page(
    State(rt): State<Arc<AgentRuntime>>,
    Path(token): Path<String>,
) -> Response {
    let notif_cfg = rt.notifications_config();
    let secret = relay::resolve_relay_signing_secret(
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

pub(super) async fn confirm_approval_relay(
    State(rt): State<Arc<AgentRuntime>>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Response {
    let as_json = wants_json(&headers);
    let notif_cfg = rt.notifications_config();
    let secret = relay::resolve_relay_signing_secret(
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
pub(super) struct TelegramUpdate {
    #[serde(default)]
    callback_query: Option<TelegramCallbackQuery>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TelegramCallbackQuery {
    id: String,
    #[serde(default)]
    data: Option<String>,
}

pub(super) async fn telegram_webhook(
    State(rt): State<Arc<AgentRuntime>>,
    headers: HeaderMap,
    Json(update): Json<TelegramUpdate>,
) -> Response {
    let notif_cfg = rt.notifications_config();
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
    if let Some((id_prefix, opt_idx)) = relay::parse_telegram_clarification_callback(data) {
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
                    let _ = relay::answer_telegram_callback_query(&tok, &cb_id, &msg, true).await;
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
                    let _ = relay::answer_telegram_callback_query(&tok, &cb_id, &msg, true).await;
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
                        let _ = relay::answer_telegram_callback_query(&tok, &cb_id, &feedback, false)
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
                        let _ = relay::answer_telegram_callback_query(&tok, &cb_id, &msg, true).await;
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

    let signing_secret = relay::resolve_relay_signing_secret(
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
                            relay::answer_telegram_callback_query(&tok, &cb_id, &msg, true).await;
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
                        relay::answer_telegram_callback_query(&tok, &cb_id, &feedback, false).await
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
                    let _ = relay::answer_telegram_callback_query(&tok, &cb_id, &msg, true).await;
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

pub(super) async fn test_relay(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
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
        match relay::post_slack_notification(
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
        match relay::post_telegram_notification(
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

// ---------------------------------------------------------------------------
// Outbound Telegram Long-Polling (`getUpdates`) — Zero Public URL Required
// ---------------------------------------------------------------------------

/// Processes a single Telegram `callback_query` received via outbound long-polling,
/// enforcing configured `telegram_chat_id` authorization + HMAC single-use verification.
pub(crate) async fn process_telegram_poller_callback(
    rt: &Arc<AgentRuntime>,
    client: &reqwest::Client,
    bot_token: &str,
    configured_chat_id: &str,
    cb: &relay::TelegramPollCallbackQuery,
) -> Result<(String, RelayAction), String> {
    let msg_chat_id = cb.message.as_ref().map(|m| m.chat.id);
    let from_user_id = cb.from.as_ref().map(|u| u.id);
    if !relay::is_authorized_telegram_chat(configured_chat_id, msg_chat_id, from_user_id) {
        warn!(
            message_chat_id = ?msg_chat_id,
            from_user_id = ?from_user_id,
            "Ignored Telegram approval callback from unauthorized chat"
        );
        let _ = relay::answer_telegram_callback_query(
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
    let signing_secret = relay::resolve_relay_signing_secret(
        &rt.secrets,
        &notif_cfg.relay_signing_secret_env,
    );

    let (approval_id, action, channel) =
        match relay::consume_and_verify_telegram_callback(&rt.db, &signing_secret, data, Utc::now())
        {
            Ok(res) => res,
            Err(err) => {
                let _ = relay::answer_telegram_callback_query(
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
            let _ = relay::answer_telegram_callback_query(bot_token, &cb.id, &feedback, false).await;
            if let Some(ref msg) = cb.message {
                let status_line = if approved {
                    format!("✅ Approved in Jarvis ({})", record.tool_name)
                } else {
                    format!("❌ Rejected in Jarvis ({})", record.tool_name)
                };
                let _ = relay::mark_telegram_approval_decided(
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
            let _ = relay::answer_telegram_callback_query(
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
pub(crate) async fn process_telegram_clarification_callback(
    rt: &Arc<AgentRuntime>,
    client: &reqwest::Client,
    bot_token: &str,
    configured_chat_id: &str,
    cb: &relay::TelegramPollCallbackQuery,
) -> Result<(String, String), String> {
    let msg_chat_id = cb.message.as_ref().map(|m| m.chat.id);
    let from_user_id = cb.from.as_ref().map(|u| u.id);
    if !relay::is_authorized_telegram_chat(configured_chat_id, msg_chat_id, from_user_id) {
        warn!(
            message_chat_id = ?msg_chat_id,
            from_user_id = ?from_user_id,
            "Ignored Telegram clarification choice callback from unauthorized chat"
        );
        let _ = relay::answer_telegram_callback_query(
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

    let Some((id_prefix, opt_idx)) = relay::parse_telegram_clarification_callback(data) else {
        return Err("malformed clarification callback data".to_string());
    };

    let matches = rt
        .db
        .find_clarifications_by_prefix(&id_prefix, true)
        .map_err(|err| format!("failed to look up clarification: {err}"))?;
    if matches.is_empty() {
        let _ = relay::answer_telegram_callback_query(
            bot_token,
            &cb.id,
            "Jarvis: choice already answered or expired",
            true,
        )
        .await;
        return Err("clarification already answered or not found".to_string());
    }
    if matches.len() > 1 {
        let _ = relay::answer_telegram_callback_query(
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
        let _ = relay::answer_telegram_callback_query(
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
            let _ = relay::answer_telegram_callback_query(bot_token, &cb.id, &feedback, false).await;
            if let Some(ref msg) = cb.message {
                let status_line = format!("✅ Answered in Jarvis: {chosen}");
                let _ = relay::mark_telegram_approval_decided(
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
            let _ = relay::answer_telegram_callback_query(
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

// ---------------------------------------------------------------------------
// Two-Way Telegram Bot Control: Commands & Persistent Jarvis Chat
// ---------------------------------------------------------------------------

const TELEGRAM_JARVIS_THREAD_TITLE: &str = "Telegram · Jarvis";
const TELEGRAM_CHAT_WAIT_TIMEOUT: Duration = Duration::from_secs(90);
const TELEGRAM_TYPING_REFRESH_INTERVAL: Duration = Duration::from_secs(4);

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct TelegramMessageOutcome {
    pub command: String,
    pub reply_text: String,
    pub mission_id: Option<String>,
    pub deduplicated: bool,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
    pub approvals_listed: usize,
}

fn short_id(id: &str) -> &str {
    let end = id
        .char_indices()
        .nth(8)
        .map(|(idx, _)| idx)
        .unwrap_or(id.len());
    &id[..end]
}

fn truncate_inline(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let cut: String = collapsed.chars().take(max_chars).collect();
    format!("{cut}…")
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
            relay::escape_telegram_html(raw_prefix.trim())
        )),
        1 => Ok(matches.remove(0)),
        _ => {
            let candidates: Vec<String> = matches
                .iter()
                .take(5)
                .map(|m| {
                    format!(
                        "<code>{}</code> ({})",
                        relay::escape_telegram_html(short_id(&m.id)),
                        relay::escape_telegram_html(&truncate_inline(&m.title, 32))
                    )
                })
                .collect();
            Err(format!(
                "Prefix <code>{}</code> matched multiple missions — please provide more characters:\n• {}",
                relay::escape_telegram_html(raw_prefix.trim()),
                candidates.join("\n• ")
            ))
        }
    }
}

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

async fn handle_telegram_chat(
    rt: &Arc<AgentRuntime>,
    client: &reqwest::Client,
    bot_token: &str,
    msg: &relay::TelegramPollIncomingMessage,
    prompt: &str,
) -> Result<TelegramMessageOutcome, String> {
    let _ = relay::send_telegram_chat_action(client, bot_token, msg.chat.id, "typing").await;

    let thread = find_or_create_telegram_jarvis_thread(rt, msg.chat.id)?;
    let mut bus_rx = rt.bus.subscribe();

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
                        relay::escape_telegram_html(trimmed)
                    };
                    let _ = relay::send_telegram_text_reply(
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
                        relay::escape_telegram_html(err_detail)
                    );
                    let _ = relay::send_telegram_text_reply(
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
                    let _ = relay::send_telegram_text_reply(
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
                    let _ = relay::send_telegram_text_reply(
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
                        let _ = relay::send_telegram_text_reply(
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
                        let _ = relay::send_telegram_text_reply(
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
                        let _ = relay::send_telegram_text_reply(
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
                        let _ = relay::send_telegram_chat_action(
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
                    relay::escape_telegram_html(TELEGRAM_JARVIS_THREAD_TITLE)
                )
            };
            if !(status_now == RunStatus::WaitingApproval && notified_waiting_approval) {
                let _ = relay::send_telegram_text_reply(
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
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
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

/// Processes a single incoming Telegram `message` received via outbound long-polling.
/// Enforces strict `telegram_chat_id` authorization before executing any command or calling Jarvis.
pub(crate) async fn process_telegram_poller_message(
    rt: &Arc<AgentRuntime>,
    client: &reqwest::Client,
    bot_token: &str,
    configured_chat_id: &str,
    msg: &relay::TelegramPollIncomingMessage,
) -> Result<TelegramMessageOutcome, String> {
    let msg_chat_id = Some(msg.chat.id);
    let from_user_id = msg.from.as_ref().map(|u| u.id);
    if !relay::is_authorized_telegram_chat(configured_chat_id, msg_chat_id, from_user_id) {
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

    let Some(cmd) = relay::parse_telegram_command(raw_text) else {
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
            let _ = relay::send_telegram_text_reply(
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
                            relay::escape_telegram_html(short_id(&m.id)),
                            relay::escape_telegram_html(&truncate_inline(&m.title, 48)),
                            relay::escape_telegram_html(&breach_note),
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
                            relay::escape_telegram_html(short_id(&m.id)),
                            m.mode.as_str(),
                            m.status.as_str(),
                            relay::escape_telegram_html(&truncate_inline(&m.title, 48)),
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
            let _ = relay::send_telegram_text_reply(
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
                        relay::escape_telegram_html(short_id(&m.id)),
                        m.mode.as_str(),
                        m.status.as_str(),
                        relay::escape_telegram_html(&truncate_inline(&m.title, 56)),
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

            let _ = relay::send_telegram_text_reply(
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
                let _ = relay::send_telegram_text_reply(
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
            let signing_secret = relay::resolve_relay_signing_secret(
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
                        relay::escape_telegram_html(&truncate_inline(&args_compact, 220))
                    )
                };

                let card_text = format!(
                    "🔐 <b>Pending Approval</b> (<code>{}</code>)\n<b>Agent:</b> <code>{}</code> · <b>Tool:</b> <code>{}</code> · <b>Risk:</b> <code>{}</code>\n<b>Reason:</b> {}{}",
                    relay::escape_telegram_html(short_id(&appr.id)),
                    relay::escape_telegram_html(&appr.agent_id),
                    relay::escape_telegram_html(&appr.tool_name),
                    relay::escape_telegram_html(&risk_label),
                    relay::escape_telegram_html(&truncate_inline(&appr.reason, 280)),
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

                let _ = relay::send_telegram_reply_with_buttons(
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
                let _ = relay::send_telegram_text_reply(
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
                        relay::escape_telegram_html(&m.title),
                        relay::escape_telegram_html(sid),
                        m.mode.as_str(),
                        m.status.as_str(),
                        relay::escape_telegram_html(sid),
                    );
                    let _ = relay::send_telegram_text_reply(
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
                        relay::escape_telegram_html(&err.to_string())
                    );
                    let _ = relay::send_telegram_text_reply(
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
                    let _ = relay::send_telegram_text_reply(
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
                    relay::escape_telegram_html(short_id(&mission.id)),
                    relay::escape_telegram_html(&mission.title),
                    mission.status.as_str(),
                );
                let _ = relay::send_telegram_text_reply(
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
                        relay::escape_telegram_html(&canceled.title),
                        relay::escape_telegram_html(short_id(&canceled.id)),
                        canceled.status.as_str(),
                    );
                    let _ = relay::send_telegram_text_reply(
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
                        relay::escape_telegram_html(short_id(&mission.id)),
                        relay::escape_telegram_html(&err.to_string())
                    );
                    let _ = relay::send_telegram_text_reply(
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
                    let _ = relay::send_telegram_text_reply(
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
                    relay::escape_telegram_html(&mission.title),
                    relay::escape_telegram_html(short_id(&mission.id)),
                    breach_line,
                );
                let _ = relay::send_telegram_text_reply(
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
                    relay::escape_telegram_html(short_id(&mission.id)),
                    relay::escape_telegram_html(&mission.title),
                    mission.status.as_str(),
                );
                let _ = relay::send_telegram_text_reply(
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
                        relay::escape_telegram_html(&resumed.title),
                        relay::escape_telegram_html(short_id(&resumed.id)),
                        resumed.status.as_str(),
                    );
                    let _ = relay::send_telegram_text_reply(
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
                        relay::escape_telegram_html(short_id(&mission.id)),
                        relay::escape_telegram_html(&err.to_string())
                    );
                    let _ = relay::send_telegram_text_reply(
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
                relay::escape_telegram_html(&command),
                relay::escape_telegram_html(usage),
            );
            let _ = relay::send_telegram_text_reply(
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
                relay::escape_telegram_html(&name)
            );
            let _ = relay::send_telegram_text_reply(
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
                    info!("Telegram outbound long-polling paused (disabled, unconfigured, or webhook URL set)");
                }
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = tokio::time::sleep(Duration::from_secs(5)) => continue,
                }
            };

            let token_fp = relay::token_sha256_hex(&token);
            if active_token_fingerprint.as_deref() != Some(token_fp.as_str()) {
                if let Err(err) = relay::delete_telegram_webhook(&client, &token).await {
                    warn!(error = %err, "Telegram deleteWebhook before long-polling failed");
                } else {
                    info!(
                        chat_id = %notif.telegram_chat_id.trim(),
                        "Telegram two-way outbound long-polling started (zero public URL required)"
                    );
                }
                active_token_fingerprint = Some(token_fp);
                backoff_secs = 2;
            }

            let poll_fut = relay::get_telegram_updates(&client, &token, next_offset, 25);
            let poll_res = tokio::select! {
                _ = shutdown_rx.changed() => break,
                res = poll_fut => res,
            };

            match poll_res {
                Ok(updates) => {
                    backoff_secs = 2;
                    for upd in updates {
                        next_offset = Some(upd.update_id.saturating_add(1));
                        if let Some(cb) = upd.callback_query {
                            let chat_id = rt.notifications_config().telegram_chat_id;
                            let is_clarification = cb
                                .data
                                .as_deref()
                                .and_then(relay::parse_telegram_clarification_callback)
                                .is_some();
                            if is_clarification {
                                let _ = process_telegram_clarification_callback(
                                    &rt,
                                    &client,
                                    &token,
                                    &chat_id,
                                    &cb,
                                )
                                .await;
                            } else {
                                let _ = process_telegram_poller_callback(
                                    &rt,
                                    &client,
                                    &token,
                                    &chat_id,
                                    &cb,
                                )
                                .await;
                            }
                        }
                        if let Some(msg) = upd.message {
                            let chat_id = rt.notifications_config().telegram_chat_id;
                            let is_authorized = relay::is_authorized_telegram_chat(
                                &chat_id,
                                Some(msg.chat.id),
                                msg.from.as_ref().map(|u| u.id),
                            );
                            let is_chat = is_authorized
                                && msg
                                    .text
                                    .as_deref()
                                    .and_then(relay::parse_telegram_command)
                                    .is_some_and(|c| matches!(c, TelegramBotCommand::Chat(_)));
                            if is_chat {
                                // CRITICAL: Spawn Chat turns in the background so `getUpdates`
                                // never blocks and continues receiving 1-tap Approve/Reject taps!
                                let rt_bg = Arc::clone(&rt);
                                let client_bg = client.clone();
                                let token_bg = token.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = process_telegram_poller_message(
                                        &rt_bg,
                                        &client_bg,
                                        &token_bg,
                                        &chat_id,
                                        &msg,
                                    )
                                    .await
                                    {
                                        warn!(error = %err, "Telegram background chat turn failed");
                                    }
                                });
                            } else {
                                let _ = process_telegram_poller_message(
                                    &rt,
                                    &client,
                                    &token,
                                    &chat_id,
                                    &msg,
                                )
                                .await;
                            }
                        }
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::build_router;
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::copilot::CopilotSdkHarness;
    use crate::mcp_store::McpStore;
    use crate::secrets::SecretStore;
    use crate::wiki::KnowledgeBase;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use jarvis_core::JarvisConfig;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::RwLock as StdRwLock;
    use tower::ServiceExt;
    use uuid::Uuid;

    fn make_relay_test_app() -> (axum::Router, Arc<AgentRuntime>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-api-relay-test-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("agents")).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.providers.copilot.mock_mode = true;
        cfg.notifications.relay_enabled = true;
        cfg.notifications.public_callback_base_url = "https://jarvis.example.ts.net".to_string();

        let db = Arc::new(Database::open(std::path::Path::new(&cfg.daemon.db_path)).unwrap());
        let secrets = Arc::new(SecretStore::new_with_key(
            Arc::clone(&db),
            [0x55u8; 32],
            true,
            dir.join(".env"),
            HashMap::new(),
        ));
        secrets
            .set_secret(
                "JARVIS_RELAY_SECRET",
                "test-relay-hmac-secret-987654321",
                "security",
                "Test relay signing secret",
            )
            .unwrap();
        // Also configure API Bearer token to verify public relay callback exemption vs /api/relay/test protection!
        secrets
            .set_secret(
                "JARVIS_API_TOKEN",
                "test-bearer-api-token-123456",
                "security",
                "Test API bearer token",
            )
            .unwrap();

        let bus = Arc::new(EventBus::with_redaction(Arc::clone(&db), 3, true));
        let mcp_store = Arc::new(
            McpStore::load_or_migrate(PathBuf::from(&cfg.daemon.mcp_config_path), &[])
                .unwrap()
                .with_secrets(Arc::clone(&secrets)),
        );
        let kb = Arc::new(KnowledgeBase::open(PathBuf::from(&cfg.daemon.knowledge_dir)).unwrap());
        let live_copilot = Arc::new(StdRwLock::new(cfg.providers.copilot.clone()));
        let harness: Arc<dyn crate::harness::AgentHarness> = Arc::new(CopilotSdkHarness::new(
            Arc::clone(&live_copilot),
            Arc::clone(&secrets),
        ));
        let rt = Arc::new(
            AgentRuntime::new_with_copilot_cfg(
                cfg,
                db,
                bus,
                harness,
                live_copilot,
                mcp_store,
                secrets,
                kb,
                Vec::new(),
            )
            .with_config_path(dir.join("jarvis.toml")),
        );
        let router = build_router(Arc::clone(&rt));
        (router, rt, dir)
    }

    fn seed_pending_approval(
        rt: &AgentRuntime,
        approval_id: &str,
    ) -> (
        ApprovalRecord,
        tokio::sync::oneshot::Receiver<crate::runtime::AppToolApprovalDecision>,
    ) {
        let thread = rt.db.create_thread("jarvis", "Relay test thread").unwrap();
        let run = rt
            .db
            .create_run("jarvis", &thread.id, "corr-relay-1", "manual")
            .unwrap();
        let record = rt
            .db
            .create_approval_with_id(
                approval_id,
                &run.id,
                &thread.id,
                "deploy-bot",
                "shell",
                json!({ "command": "deploy --env staging" }),
                "Deploy build <v1.2> to staging",
            )
            .unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.pending_harness_approvals.write().unwrap().insert(
            approval_id.to_string(),
            crate::runtime::PendingHarnessApproval {
                run_id: run.id.clone(),
                thread_id: thread.id.clone(),
                agent_id: "deploy-bot".to_string(),
                wakeup: crate::runtime::ApprovalWakeup::InProcessTool(tx),
            },
        );
        (record, rx)
    }

    async fn body_string(resp: Response) -> String {
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn scanner_safe_get_confirmation_page_and_single_use_post_confirm() {
        let (app, rt, dir) = make_relay_test_app();
        let (_record, wakeup_rx) = seed_pending_approval(&rt, "appr-web-1");

        let secret = relay::resolve_relay_signing_secret(&rt.secrets, "JARVIS_RELAY_SECRET");
        let pair = relay::mint_approval_relay_pair(
            &rt.db,
            &secret,
            "https://jarvis.example.ts.net",
            "appr-web-1",
            "teams",
            3600,
        )
        .unwrap();

        // 1. Public GET /api/relay/approvals/:token works WITHOUT Bearer token and renders escaped HTML form
        let get_uri = format!("/api/relay/approvals/{}", pair.approve_token);
        let get_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(&get_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get_resp.status(), StatusCode::OK);
        let html = body_string(get_resp).await;
        assert!(html.contains("Confirm Approve"));
        assert!(html.contains(&format!("/api/relay/approvals/{}/confirm", pair.approve_token)));
        assert!(html.contains("Deploy build &lt;v1.2&gt; to staging"));

        // Scanner safety: repeated GET does NOT consume token or decide approval!
        let get_resp2 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(&get_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get_resp2.status(), StatusCode::OK);
        assert_eq!(
            rt.db.get_approval("appr-web-1").unwrap().unwrap().status,
            ApprovalStatus::Pending
        );

        // 2. Public POST /api/relay/approvals/:token/confirm atomically consumes & approves
        let post_uri = format!("/api/relay/approvals/{}/confirm", pair.approve_token);
        let post_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(&post_uri)
                    .header(header::ACCEPT, "application/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(post_resp.status(), StatusCode::OK);
        let post_json: Value = serde_json::from_str(&body_string(post_resp).await).unwrap();
        assert_eq!(post_json["ok"], true);
        assert_eq!(post_json["action"], "approve");
        assert_eq!(post_json["approval"]["status"], "approved");

        assert_eq!(
            rt.db.get_approval("appr-web-1").unwrap().unwrap().status,
            ApprovalStatus::Approved
        );
        let wakeup = wakeup_rx.await.expect("in-process approval wakeup delivered");
        assert!(wakeup.approved);

        // 3. Replaying the same confirm POST returns 410 Gone
        let replay_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(&post_uri)
                    .header(header::ACCEPT, "application/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(replay_resp.status(), StatusCode::GONE);

        // 4. Sibling reject token was also revoked on decision -> 410 Gone
        let sibling_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/relay/approvals/{}/confirm", pair.reject_token))
                    .header(header::ACCEPT, "application/json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sibling_resp.status(), StatusCode::GONE);

        // 5. Tampered token rejected with 401 Unauthorized
        let tampered_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/relay/approvals/eyJhIjoiMSJ9.invalid_sig")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(tampered_resp.status(), StatusCode::UNAUTHORIZED);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn telegram_webhook_validates_secret_and_decides_approval() {
        let (app, rt, dir) = make_relay_test_app();
        let (_record, wakeup_rx) = seed_pending_approval(&rt, "appr-tg-web-1");

        let secret = relay::resolve_relay_signing_secret(&rt.secrets, "JARVIS_RELAY_SECRET");
        let cbs = relay::mint_telegram_approval_callbacks(&rt.db, &secret, "appr-tg-web-1", 3600)
            .unwrap();

        let payload = json!({
            "update_id": 1001,
            "callback_query": {
                "id": "cbq-1",
                "data": cbs.reject_callback_data
            }
        });

        // 1. Missing/wrong Telegram secret header -> 401 Unauthorized
        let bad_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/relay/telegram/webhook")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-telegram-bot-api-secret-token", "wrong-secret")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::UNAUTHORIZED);

        // 2. Valid secret header -> decides approval as rejected
        let ok_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/relay/telegram/webhook")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(
                        "x-telegram-bot-api-secret-token",
                        "test-relay-hmac-secret-987654321",
                    )
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let ok_json: Value = serde_json::from_str(&body_string(ok_resp).await).unwrap();
        assert_eq!(ok_json["ok"], true);
        assert_eq!(ok_json["action"], "reject");
        assert_eq!(ok_json["status"], "rejected");
        assert_eq!(
            rt.db.get_approval("appr-tg-web-1").unwrap().unwrap().status,
            ApprovalStatus::Rejected
        );
        let wakeup = wakeup_rx
            .await
            .expect("telegram approval wakeup delivered");
        assert!(!wakeup.approved);

        // 3. Replaying Telegram callback -> 410 Gone
        let replay = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/relay/telegram/webhook")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(
                        "x-telegram-bot-api-secret-token",
                        "test-relay-hmac-secret-987654321",
                    )
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(replay.status(), StatusCode::GONE);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn relay_test_endpoint_requires_bearer_auth_and_reports_channel_status() {
        let (app, _rt, dir) = make_relay_test_app();

        // Without Bearer token -> 401 Unauthorized (NOT exempted!)
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/relay/test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // With valid Bearer token -> 200 OK with per-channel status
        let authed = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/relay/test")
                    .header(header::AUTHORIZATION, "Bearer test-bearer-api-token-123456")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(authed.status(), StatusCode::OK);
        let body: Value = serde_json::from_str(&body_string(authed).await).unwrap();
        assert_eq!(body["relay_enabled"], true);
        let channels = body["channels"].as_array().expect("channels array");
        assert_eq!(channels.len(), 3);
        assert_eq!(channels[0]["channel"], "teams");
        assert_eq!(channels[1]["channel"], "slack");
        assert_eq!(channels[2]["channel"], "telegram");

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn telegram_poller_authorizes_chat_and_resolves_approval() {
        let (_app, rt, dir) = make_relay_test_app();
        let (approval, rx) = seed_pending_approval(&rt, "appr-tg-poll-1");
        let secret = relay::resolve_relay_signing_secret(&rt.secrets, "JARVIS_RELAY_SECRET");
        let minted =
            relay::mint_telegram_approval_callbacks(&rt.db, &secret, &approval.id, 3600).unwrap();

        let client = reqwest::Client::new();
        // 1. Unauthorized chat is rejected WITHOUT consuming the single-use token
        let unauth_cb = relay::TelegramPollCallbackQuery {
            id: "cb-unauth".to_string(),
            from: Some(relay::TelegramPollUser { id: 999_999 }),
            message: Some(relay::TelegramPollMessage {
                message_id: 1,
                chat: relay::TelegramPollChat { id: 999_999 },
                text: Some("Approval needed".to_string()),
            }),
            data: Some(minted.approve_callback_data.clone()),
        };
        let err = process_telegram_poller_callback(&rt, &client, "", "123456", &unauth_cb)
            .await
            .unwrap_err();
        assert!(err.contains("unauthorized"));
        assert_eq!(
            rt.db.get_approval(&approval.id).unwrap().unwrap().status,
            ApprovalStatus::Pending
        );

        // 2. Authorized chat resolves approval, wakes the paused harness turn, and revokes sibling token
        let auth_cb = relay::TelegramPollCallbackQuery {
            id: "cb-auth".to_string(),
            from: Some(relay::TelegramPollUser { id: 123_456 }),
            message: Some(relay::TelegramPollMessage {
                message_id: 2,
                chat: relay::TelegramPollChat { id: 123_456 },
                text: Some("Approval needed".to_string()),
            }),
            data: Some(minted.approve_callback_data.clone()),
        };
        let (resolved_id, action) =
            process_telegram_poller_callback(&rt, &client, "", "123456", &auth_cb)
                .await
                .expect("authorized callback succeeds");
        assert_eq!(resolved_id, approval.id);
        assert_eq!(action, RelayAction::Approve);
        assert_eq!(
            rt.db.get_approval(&approval.id).unwrap().unwrap().status,
            ApprovalStatus::Approved
        );
        let decision = rx.await.expect("harness wakeup delivered");
        assert!(decision.approved);

        // 3. Replay on the same token is rejected
        let replay = process_telegram_poller_callback(&rt, &client, "", "123456", &auth_cb).await;
        assert!(replay.is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    struct MockTelegramHarness {
        reply: String,
        delay: Duration,
    }

    #[async_trait::async_trait]
    impl crate::harness::AgentHarness for MockTelegramHarness {
        fn name(&self) -> &str {
            "mock-telegram-harness"
        }

        fn capabilities(&self) -> jarvis_core::HarnessCapabilities {
            jarvis_core::HarnessCapabilities {
                filesystem: true,
                shell: true,
                mcp: true,
                subagents: true,
                streaming: true,
                approvals: true,
                clarifications: true,
                infinite_sessions: true,
            }
        }

        async fn list_builtin_tools(&self) -> anyhow::Result<Vec<jarvis_core::HarnessToolSummary>> {
            Ok(Vec::new())
        }

        async fn send_turn(
            &self,
            req: crate::harness::HarnessTurnRequest,
            _event_tx: tokio::sync::mpsc::UnboundedSender<crate::harness::HarnessEvent>,
        ) -> anyhow::Result<crate::harness::HarnessTurnResult> {
            tokio::time::sleep(self.delay).await;
            Ok(crate::harness::HarnessTurnResult {
                session_id: req.session_id,
                content: self.reply.clone(),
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

    fn make_telegram_twoway_test_rt(
        reply: &str,
        delay: Duration,
    ) -> (Arc<AgentRuntime>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-tg-twoway-test-{}", Uuid::new_v4()));
        let jarvis_dir = dir.join("agents").join("jarvis");
        fs::create_dir_all(&jarvis_dir).unwrap();
        fs::write(
            jarvis_dir.join("AGENT.md"),
            "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary orchestrator\nenabled: true\nautonomy_tier: execute\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
        )
        .unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.notifications.enabled = true;
        cfg.notifications.relay_enabled = true;
        cfg.notifications.telegram_chat_id = "123456".to_string();

        let db = Arc::new(Database::open(std::path::Path::new(&cfg.daemon.db_path)).unwrap());
        let secrets = Arc::new(SecretStore::new_with_key(
            Arc::clone(&db),
            [0x44u8; 32],
            true,
            dir.join(".env"),
            HashMap::new(),
        ));
        secrets
            .set_secret(
                "JARVIS_RELAY_SECRET",
                "test-tg-twoway-signing-secret-12345",
                "security",
                "Test relay signing secret",
            )
            .unwrap();
        let bus = Arc::new(EventBus::with_redaction(Arc::clone(&db), 3, true));
        let mcp_store = Arc::new(
            McpStore::load_or_migrate(PathBuf::from(&cfg.daemon.mcp_config_path), &[])
                .unwrap()
                .with_secrets(Arc::clone(&secrets)),
        );
        let kb = Arc::new(KnowledgeBase::open(PathBuf::from(&cfg.daemon.knowledge_dir)).unwrap());
        let live_copilot = Arc::new(StdRwLock::new(cfg.providers.copilot.clone()));
        let harness: Arc<dyn crate::harness::AgentHarness> = Arc::new(MockTelegramHarness {
            reply: reply.to_string(),
            delay,
        });
        let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
        let rt = Arc::new(
            AgentRuntime::new_with_copilot_cfg(
                cfg,
                db,
                bus,
                harness,
                live_copilot,
                mcp_store,
                secrets,
                kb,
                agents,
            )
            .with_config_path(dir.join("jarvis.toml")),
        );
        (rt, dir)
    }

    fn make_tg_msg(chat_id: i64, message_id: i64, text: &str) -> relay::TelegramPollIncomingMessage {
        relay::TelegramPollIncomingMessage {
            message_id,
            chat: relay::TelegramPollChat { id: chat_id },
            from: Some(relay::TelegramPollUser { id: chat_id }),
            text: Some(text.to_string()),
        }
    }

    #[tokio::test]
    async fn telegram_twoway_rejects_unauthorized_chat_and_handles_help_brief_missions_approvals() {
        let (rt, dir) = make_telegram_twoway_test_rt("Mock reply", Duration::from_secs(5));
        let client = reqwest::Client::new();

        // 1. Unauthorized chat is strictly rejected without creating missions or threads
        let unauth = make_tg_msg(999_999, 10, "/mission Should never launch");
        let err = process_telegram_poller_message(&rt, &client, "", "123456", &unauth)
            .await
            .unwrap_err();
        assert!(err.contains("unauthorized"));
        assert!(rt
            .db
            .list_missions(&MissionListFilter {
                include_terminal: true,
                ..Default::default()
            })
            .unwrap()
            .is_empty());

        // 2. /help returns command cheat-sheet
        let help = process_telegram_poller_message(
            &rt,
            &client,
            "",
            "123456",
            &make_tg_msg(123_456, 11, "/help"),
        )
        .await
        .expect("/help succeeds");
        assert_eq!(help.command, "help");
        assert!(help.reply_text.contains("/brief"));
        assert!(help.reply_text.contains("/mission"));
        assert!(help.reply_text.contains("/approvals"));

        // 3. Seed one pending approval + one paused_budget mission + one running mission
        let (approval, _rx) = seed_pending_approval(&rt, "appr-tg-list-1");
        let svc = MissionService::new(Arc::clone(&rt));
        let paused_resp = svc
            .create_mission(
                CreateMissionRequest {
                    title: Some("Budget Paused Audit".to_string()),
                    goal: "Audit budget guard".to_string(),
                    mode: MissionMode::Single,
                    source: Some(MissionSource::Api),
                    source_ref: Some("telegram".to_string()),
                    idempotency_key: None,
                    owner_agent_id: Some("jarvis".to_string()),
                    coordinator_thread_id: None,
                    working_directory: None,
                    model: None,
                    autonomy_tier: None,
                    priority: None,
                    budget: None,
                    workers: Vec::new(),
                    task_ids: Vec::new(),
                    auto_start: false,
                    metadata: json!({}),
                },
                None,
            )
            .await
            .unwrap();
        let breach = jarvis_core::BudgetBreachInfo {
            dimension: jarvis_core::BudgetDimension::Tokens,
            limit: 500_000.0,
            observed: 510_000.0,
            run_id: None,
            triggered_at: Utc::now(),
        };
        rt.db
            .transition_mission_status(
                &paused_resp.mission.id,
                MissionStatus::PausedBudget,
                Some(Some("Token limit reached")),
                Some(Some(&breach)),
                None,
                None,
            )
            .unwrap();

        // 4. /brief summarizes active missions, pending approvals, and paused_budget missions
        let brief = process_telegram_poller_message(
            &rt,
            &client,
            "",
            "123456",
            &make_tg_msg(123_456, 12, "/brief"),
        )
        .await
        .expect("/brief succeeds");
        assert_eq!(brief.command, "brief");
        assert_eq!(brief.approvals_listed, 1);
        assert!(brief.reply_text.contains("Pending approvals:</b> 1"));
        assert!(brief.reply_text.contains("Paused (budget):</b> 1"));
        assert!(brief.reply_text.contains("Budget Paused Audit"));

        // 5. /missions lists short 8-char ID, status, mode, and budget usage
        let missions_out = process_telegram_poller_message(
            &rt,
            &client,
            "",
            "123456",
            &make_tg_msg(123_456, 13, "/missions"),
        )
        .await
        .expect("/missions succeeds");
        assert_eq!(missions_out.command, "missions");
        assert!(missions_out
            .reply_text
            .contains(short_id(&paused_resp.mission.id)));
        assert!(missions_out.reply_text.contains("paused_budget"));
        assert!(missions_out.reply_text.contains("tok"));

        // 6. /approvals lists pending approval and mints Telegram callback tokens
        let approvals_out = process_telegram_poller_message(
            &rt,
            &client,
            "",
            "123456",
            &make_tg_msg(123_456, 14, "/approvals"),
        )
        .await
        .expect("/approvals succeeds");
        assert_eq!(approvals_out.command, "approvals");
        assert_eq!(approvals_out.approvals_listed, 1);
        assert!(approvals_out.reply_text.contains(short_id(&approval.id)));
        assert!(approvals_out.reply_text.contains("shell"));

        // 7. /resume on paused_budget clearly tells user to raise budget in Jarvis
        let resume_paused = process_telegram_poller_message(
            &rt,
            &client,
            "",
            "123456",
            &make_tg_msg(
                123_456,
                15,
                &format!("/resume {}", short_id(&paused_resp.mission.id)),
            ),
        )
        .await
        .expect("/resume on paused_budget returns guidance");
        assert_eq!(resume_paused.command, "resume");
        assert!(resume_paused.reply_text.contains("raise the mission's budget"));
        assert_eq!(
            rt.db
                .get_mission(&paused_resp.mission.id)
                .unwrap()
                .unwrap()
                .status,
            MissionStatus::PausedBudget
        );

        // 8. /resume on a queued mission transitions it cleanly to Running
        let queued_resp = svc
            .create_mission(
                CreateMissionRequest {
                    title: Some("Queued Mission Resume Test".to_string()),
                    goal: "Resume queued mission from Telegram".to_string(),
                    mode: MissionMode::Single,
                    source: Some(MissionSource::Api),
                    source_ref: Some("telegram".to_string()),
                    idempotency_key: None,
                    owner_agent_id: Some("jarvis".to_string()),
                    coordinator_thread_id: None,
                    working_directory: None,
                    model: None,
                    autonomy_tier: None,
                    priority: None,
                    budget: None,
                    workers: Vec::new(),
                    task_ids: Vec::new(),
                    auto_start: false,
                    metadata: json!({}),
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(queued_resp.mission.status, MissionStatus::Queued);
        let resumed = process_telegram_poller_message(
            &rt,
            &client,
            "",
            "123456",
            &make_tg_msg(
                123_456,
                16,
                &format!("/resume {}", short_id(&queued_resp.mission.id)),
            ),
        )
        .await
        .expect("/resume on queued mission succeeds");
        assert_eq!(resumed.command, "resume");
        assert!(resumed.reply_text.contains("Mission Resumed"));
        assert_eq!(
            rt.db
                .get_mission(&queued_resp.mission.id)
                .unwrap()
                .unwrap()
                .status,
            MissionStatus::Running
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn telegram_twoway_mission_create_idempotency_dedup_and_cancel_by_prefix() {
        let (rt, dir) = make_telegram_twoway_test_rt("Working on it", Duration::from_secs(10));
        let client = reqwest::Client::new();

        // 1. /mission <goal> creates a durable Mission with deterministic tg-msg idempotency key
        let create_msg = make_tg_msg(123_456, 42, "/mission Audit production logs");
        let created = process_telegram_poller_message(&rt, &client, "", "123456", &create_msg)
            .await
            .expect("/mission succeeds");
        assert_eq!(created.command, "mission");
        assert!(!created.deduplicated);
        let mission_id = created.mission_id.expect("mission_id returned");
        let rec = rt.db.get_mission(&mission_id).unwrap().unwrap();
        assert_eq!(rec.mode, MissionMode::Single);
        assert_eq!(rec.source, MissionSource::Api);
        assert_eq!(rec.source_ref.as_deref(), Some("telegram"));
        assert_eq!(rec.idempotency_key.as_deref(), Some("tg-msg:123456:42"));
        assert_eq!(rec.status, MissionStatus::Running);
        assert!(created.reply_text.contains(short_id(&mission_id)));

        // 2. Repeated delivery of the same message_id deduplicates cleanly (no duplicate mission!)
        let dup = process_telegram_poller_message(&rt, &client, "", "123456", &create_msg)
            .await
            .expect("duplicate /mission deduplicates");
        assert!(dup.deduplicated);
        assert_eq!(dup.mission_id.as_deref(), Some(mission_id.as_str()));
        let all_missions = rt
            .db
            .list_missions(&MissionListFilter {
                include_terminal: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(all_missions.len(), 1);

        // 3. /cancel <8-char prefix> cancels the running mission cleanly
        let cancel_cmd = format!("/cancel {}", short_id(&mission_id));
        let canceled = process_telegram_poller_message(
            &rt,
            &client,
            "",
            "123456",
            &make_tg_msg(123_456, 43, &cancel_cmd),
        )
        .await
        .expect("/cancel succeeds");
        assert_eq!(canceled.command, "cancel");
        assert_eq!(canceled.mission_id.as_deref(), Some(mission_id.as_str()));
        assert!(canceled.reply_text.contains("Mission Canceled"));
        assert_eq!(
            rt.db.get_mission(&mission_id).unwrap().unwrap().status,
            MissionStatus::Canceled
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn telegram_twoway_chat_reuses_persistent_thread_and_returns_jarvis_reply() {
        let (rt, dir) = make_telegram_twoway_test_rt(
            "All systems green <ok> & ready!",
            Duration::from_millis(10),
        );
        let client = reqwest::Client::new();

        // Turn 1: creates "Telegram · Jarvis" thread and returns HTML-escaped assistant reply
        let turn1 = process_telegram_poller_message(
            &rt,
            &client,
            "",
            "123456",
            &make_tg_msg(123_456, 100, "How is the server doing?"),
        )
        .await
        .expect("chat turn 1 succeeds");
        assert_eq!(turn1.command, "chat");
        assert!(turn1
            .reply_text
            .contains("All systems green &lt;ok&gt; &amp; ready!"));
        let thread_id_1 = turn1.thread_id.expect("thread_id present");
        let thread = rt.db.get_thread(&thread_id_1).unwrap().unwrap();
        assert_eq!(thread.title, TELEGRAM_JARVIS_THREAD_TITLE);

        // Turn 2: reuses the exact same persistent "Telegram · Jarvis" thread
        let turn2 = process_telegram_poller_message(
            &rt,
            &client,
            "",
            "123456",
            &make_tg_msg(123_456, 101, "Follow up question"),
        )
        .await
        .expect("chat turn 2 succeeds");
        assert_eq!(turn2.command, "chat");
        assert_eq!(turn2.thread_id.as_deref(), Some(thread_id_1.as_str()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn telegram_poller_authorizes_chat_and_resolves_clarification_choice() {
        let (rt, dir) = make_telegram_twoway_test_rt("Proceeding with Staging.", Duration::from_millis(10));
        let thread = rt.db.create_thread("jarvis", "Choice relay thread").unwrap();
        let run = rt
            .db
            .create_run("jarvis", &thread.id, "corr-cl-1", "manual")
            .unwrap();
        let cl_id = "550e8400-e29b-41d4-a716-446655440099".to_string();
        rt.db
            .create_clarification(jarvis_core::ClarificationRecord {
                id: cl_id.clone(),
                run_id: run.id,
                thread_id: thread.id,
                mission_id: None,
                parent_thread_id: None,
                parent_run_id: None,
                correlation_id: "corr-cl-1".to_string(),
                agent_id: "jarvis".to_string(),
                agent_name: "Jarvis".to_string(),
                question: "Which target?".to_string(),
                context: Some("Staging is safer.".to_string()),
                options: vec!["Staging".to_string(), "Production".to_string()],
                remember_key: None,
                status: "pending".to_string(),
                answer: None,
                remembered: false,
                created_at: Utc::now(),
                answered_at: None,
            })
            .unwrap();

        let cb_data = relay::build_telegram_clarification_callback(&cl_id, 1);
        assert!(cb_data.len() <= 64);

        let client = reqwest::Client::new();
        // 1. Unauthorized chat is rejected without answering the clarification
        let unauth_cb = relay::TelegramPollCallbackQuery {
            id: "cb-cl-unauth".to_string(),
            from: Some(relay::TelegramPollUser { id: 999_999 }),
            message: Some(relay::TelegramPollMessage {
                message_id: 1,
                chat: relay::TelegramPollChat { id: 999_999 },
                text: Some("Choice needed".to_string()),
            }),
            data: Some(cb_data.clone()),
        };
        let err = process_telegram_clarification_callback(&rt, &client, "", "123456", &unauth_cb)
            .await
            .unwrap_err();
        assert!(err.contains("unauthorized"));
        assert_eq!(
            rt.db.get_clarification(&cl_id).unwrap().unwrap().status,
            "pending"
        );

        // 2. Authorized chat resolves the clarification with the selected option
        let auth_cb = relay::TelegramPollCallbackQuery {
            id: "cb-cl-auth".to_string(),
            from: Some(relay::TelegramPollUser { id: 123_456 }),
            message: Some(relay::TelegramPollMessage {
                message_id: 2,
                chat: relay::TelegramPollChat { id: 123_456 },
                text: Some("Choice needed".to_string()),
            }),
            data: Some(cb_data),
        };
        let (resolved_id, answer) =
            process_telegram_clarification_callback(&rt, &client, "", "123456", &auth_cb)
                .await
                .expect("authorized choice callback succeeds");
        assert_eq!(resolved_id, cl_id);
        assert_eq!(answer, "Production");
        let saved = rt.db.get_clarification(&cl_id).unwrap().unwrap();
        assert_eq!(saved.status, "answered");
        assert_eq!(saved.answer.as_deref(), Some("Production"));

        // 3. Re-tapping after already answered is cleanly rejected
        let replay =
            process_telegram_clarification_callback(&rt, &client, "", "123456", &auth_cb).await;
        assert!(replay.is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
