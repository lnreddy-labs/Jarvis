use crate::policy::relay::{
    self, RelayAction, RelayVerifyError,
};
use crate::runtime::AgentRuntime;
use crate::teams_webhook;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use jarvis_core::{ApprovalRecord, ApprovalStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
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

    let signing_secret = relay::resolve_relay_signing_secret(
        &rt.secrets,
        &notif_cfg.relay_signing_secret_env,
    );
    let bot_token = rt
        .secrets
        .get_non_placeholder(&notif_cfg.telegram_bot_token_env);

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
            "Callback URL",
            if notif.public_callback_base_url.trim().is_empty() {
                "Not set".to_string()
            } else {
                notif.public_callback_base_url.clone()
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
}
