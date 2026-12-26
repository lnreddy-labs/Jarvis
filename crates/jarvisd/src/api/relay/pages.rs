use crate::policy::relay::{RelayAction, RelayVerifyError};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use jarvis_core::ApprovalRecord;

// ---------------------------------------------------------------------------
// Helpers: HTML rendering & content negotiation
// ---------------------------------------------------------------------------

pub(super) fn wants_json(headers: &HeaderMap) -> bool {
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

pub(super) fn html_response(status: StatusCode, body: String) -> Response {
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

pub(super) fn render_status_page(title: &str, heading: &str, message: &str, accent: &str) -> String {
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

pub(super) fn render_confirmation_page(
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

pub(super) fn verify_error_status(err: &RelayVerifyError) -> StatusCode {
    match err {
        RelayVerifyError::Malformed | RelayVerifyError::ActionMismatch => StatusCode::BAD_REQUEST,
        RelayVerifyError::InvalidSignature => StatusCode::UNAUTHORIZED,
        RelayVerifyError::Expired | RelayVerifyError::NotFoundOrConsumed => StatusCode::GONE,
    }
}
