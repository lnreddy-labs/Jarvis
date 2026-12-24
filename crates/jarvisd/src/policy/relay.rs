//! Phase 3B: Interactive Remote Approval Relays (Away-from-Desk Approvals).
//!
//! Provides:
//! - Cryptographic HMAC-SHA256 signed single-use callback tokens (`ring::hmac` + `ring::rand::SystemRandom`)
//! - Compact Telegram `callback_data` tokens guaranteed to stay well under Telegram's 64-byte limit
//! - Paired Approve / Reject URL minting backed by SHA-256 `token_hash` rows in SQLite `approval_relay_tokens`
//! - Channel payload builders + async HTTP senders for Slack Incoming Webhooks and Telegram Bot API
//!   (Microsoft Teams Adaptive Card v1.4 relay buttons live in `crate::teams_webhook`).

use crate::db::Database;
use crate::secrets::SecretStore;
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use jarvis_core::MissionMode;
use ring::digest::{self, SHA256};
use ring::hmac::{self, Key, HMAC_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::sync::OnceLock;
use std::time::Duration;

const COMPACT_TG_PREFIX: &str = "tg.";
const COMPACT_TG_DOMAIN: &[u8] = b"jarvis-relay-tg-v1|";
const SIGNED_URL_DOMAIN: &[u8] = b"jarvis-relay-url-v1|";
const TELEGRAM_API_BASE: &str = "https://api.telegram.org";

static EPHEMERAL_RELAY_SECRET: OnceLock<Vec<u8>> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelayAction {
    Approve,
    Reject,
}

impl RelayAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Reject => "reject",
        }
    }

    #[allow(dead_code)]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Approve => "Approve",
            Self::Reject => "Reject",
        }
    }

    pub fn is_approved(&self) -> bool {
        matches!(self, Self::Approve)
    }

    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "approve" | "approved" => Some(Self::Approve),
            "reject" | "rejected" | "deny" | "denied" => Some(Self::Reject),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayTokenClaims {
    #[serde(rename = "a")]
    pub approval_id: String,
    #[serde(rename = "o")]
    pub action: RelayAction,
    #[serde(rename = "c")]
    pub channel: String,
    #[serde(rename = "e")]
    pub exp: i64,
    #[serde(rename = "n")]
    pub nonce: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayVerifyError {
    Malformed,
    InvalidSignature,
    Expired,
    NotFoundOrConsumed,
    ActionMismatch,
}

impl fmt::Display for RelayVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => write!(f, "malformed relay token"),
            Self::InvalidSignature => write!(f, "invalid relay token signature"),
            Self::Expired => write!(f, "relay token has expired"),
            Self::NotFoundOrConsumed => {
                write!(f, "relay token was already used, revoked, or is unknown")
            }
            Self::ActionMismatch => write!(f, "relay token action does not match request"),
        }
    }
}

impl std::error::Error for RelayVerifyError {}

#[derive(Debug, Clone)]
pub struct MintedApprovalRelayPair {
    #[allow(dead_code)]
    pub approve_token: String,
    #[allow(dead_code)]
    pub reject_token: String,
    pub approve_url: String,
    pub reject_url: String,
    #[allow(dead_code)]
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct MintedTelegramCallbacks {
    pub approve_callback_data: String,
    pub reject_callback_data: String,
    #[allow(dead_code)]
    pub expires_at: DateTime<Utc>,
}

fn process_ephemeral_secret() -> &'static [u8] {
    EPHEMERAL_RELAY_SECRET
        .get_or_init(|| {
            let mut buf = vec![0u8; 32];
            let rng = SystemRandom::new();
            rng.fill(&mut buf)
                .expect("SystemRandom failed generating ephemeral relay secret");
            buf
        })
        .as_slice()
}

/// Resolves the HMAC-SHA256 signing secret from `SecretStore` using `env_name`
/// (default `"JARVIS_RELAY_SECRET"`), falling back to a cryptographically random
/// process-ephemeral 32-byte key when unset. Never logs the secret.
pub fn resolve_relay_signing_secret(secrets: &SecretStore, env_name: &str) -> Vec<u8> {
    let trimmed = env_name.trim();
    if !trimmed.is_empty() {
        if let Some(secret) = secrets.get_non_placeholder(trimmed) {
            return secret.into_bytes();
        }
    }
    process_ephemeral_secret().to_vec()
}

/// Constant-time byte-slice equality check (avoids deprecated `ring::constant_time`).
fn ct_slice_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Constant-time verification of Telegram's `X-Telegram-Bot-Api-Secret-Token` header
/// against the configured relay signing secret. Rejects if no explicit signing secret
/// is configured so unconfigured webhooks cannot be spoofed.
pub fn verify_telegram_webhook_secret(
    secrets: &SecretStore,
    env_name: &str,
    provided: &str,
) -> bool {
    let trimmed_env = env_name.trim();
    if trimmed_env.is_empty() || provided.trim().is_empty() {
        return false;
    }
    let Some(expected) = secrets.get_non_placeholder(trimmed_env) else {
        return false;
    };
    ct_slice_eq(expected.as_bytes(), provided.trim().as_bytes())
}

/// Computes the lowercase hex SHA-256 hash of a raw token string for storage in SQLite
/// `approval_relay_tokens.token_hash`. Raw tokens are never stored in the database.
pub fn token_sha256_hex(token: &str) -> String {
    let digest = digest::digest(&SHA256, token.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest.as_ref() {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn random_nonce_b64(num_bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; num_bytes];
    let rng = SystemRandom::new();
    rng.fill(&mut buf)
        .map_err(|_| anyhow!("SystemRandom failed generating relay nonce"))?;
    Ok(URL_SAFE_NO_PAD.encode(&buf))
}

/// Signs a self-contained URL-safe relay token (`<b64url(claims_json)>.<b64url(hmac_sha256)>`).
pub fn sign_relay_token(
    secret: &[u8],
    approval_id: &str,
    action: RelayAction,
    channel: &str,
    expires_at: DateTime<Utc>,
) -> Result<String> {
    if secret.is_empty() {
        return Err(anyhow!("relay signing secret must not be empty"));
    }
    let claims = RelayTokenClaims {
        approval_id: approval_id.trim().to_string(),
        action,
        channel: channel.trim().to_ascii_lowercase(),
        exp: expires_at.timestamp(),
        nonce: random_nonce_b64(16)?,
    };
    let payload_bytes =
        serde_json::to_vec(&claims).context("failed to serialize relay token claims")?;
    let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_bytes);

    let key = Key::new(HMAC_SHA256, secret);
    let mut mac_input = Vec::with_capacity(SIGNED_URL_DOMAIN.len() + payload_b64.len());
    mac_input.extend_from_slice(SIGNED_URL_DOMAIN);
    mac_input.extend_from_slice(payload_b64.as_bytes());
    let tag = hmac::sign(&key, &mac_input);
    let sig_b64 = URL_SAFE_NO_PAD.encode(tag.as_ref());

    Ok(format!("{payload_b64}.{sig_b64}"))
}

/// Statelessly verifies the HMAC-SHA256 signature and expiration timestamp of a signed URL token.
pub fn verify_signed_token(
    secret: &[u8],
    token: &str,
    now: DateTime<Utc>,
) -> std::result::Result<RelayTokenClaims, RelayVerifyError> {
    let trimmed = token.trim();
    let Some((payload_b64, sig_b64)) = trimmed.split_once('.') else {
        return Err(RelayVerifyError::Malformed);
    };
    if payload_b64.is_empty() || sig_b64.is_empty() || sig_b64.contains('.') {
        return Err(RelayVerifyError::Malformed);
    }

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| RelayVerifyError::Malformed)?;

    let key = Key::new(HMAC_SHA256, secret);
    let mut mac_input = Vec::with_capacity(SIGNED_URL_DOMAIN.len() + payload_b64.len());
    mac_input.extend_from_slice(SIGNED_URL_DOMAIN);
    mac_input.extend_from_slice(payload_b64.as_bytes());
    hmac::verify(&key, &mac_input, &sig_bytes).map_err(|_| RelayVerifyError::InvalidSignature)?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| RelayVerifyError::Malformed)?;
    let claims: RelayTokenClaims =
        serde_json::from_slice(&payload_bytes).map_err(|_| RelayVerifyError::Malformed)?;

    if claims.approval_id.is_empty() || claims.nonce.is_empty() {
        return Err(RelayVerifyError::Malformed);
    }
    if claims.exp <= now.timestamp() {
        return Err(RelayVerifyError::Expired);
    }

    Ok(claims)
}

fn compact_tg_mac_input(
    nonce_b64: &str,
    approval_id: &str,
    action: RelayAction,
    exp_secs: i64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(COMPACT_TG_DOMAIN.len() + nonce_b64.len() + approval_id.len() + 32);
    out.extend_from_slice(COMPACT_TG_DOMAIN);
    out.extend_from_slice(nonce_b64.as_bytes());
    out.push(b'|');
    out.extend_from_slice(approval_id.as_bytes());
    out.push(b'|');
    out.extend_from_slice(action.as_str().as_bytes());
    out.push(b'|');
    out.extend_from_slice(exp_secs.to_string().as_bytes());
    out
}

/// Signs a compact Telegram token (`tg.<b64url(nonce12)>.<b64url(hmac16)>`, 42 chars total)
/// so `approve:<token>` is 50 bytes — safely under Telegram Bot API's 64-byte `callback_data` cap.
pub fn sign_telegram_compact_token(
    secret: &[u8],
    approval_id: &str,
    action: RelayAction,
    expires_at: DateTime<Utc>,
) -> Result<String> {
    if secret.is_empty() {
        return Err(anyhow!("relay signing secret must not be empty"));
    }
    let nonce_b64 = random_nonce_b64(12)?;
    let mac_input = compact_tg_mac_input(&nonce_b64, approval_id.trim(), action, expires_at.timestamp());
    let key = Key::new(HMAC_SHA256, secret);
    let tag = hmac::sign(&key, &mac_input);
    let mac16_b64 = URL_SAFE_NO_PAD.encode(&tag.as_ref()[..16]);
    Ok(format!("{COMPACT_TG_PREFIX}{nonce_b64}.{mac16_b64}"))
}

/// Verifies a compact Telegram token against the stored `(approval_id, action, expires_at)` tuple.
pub fn verify_telegram_compact_token(
    secret: &[u8],
    token: &str,
    approval_id: &str,
    action: RelayAction,
    expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> std::result::Result<(), RelayVerifyError> {
    let rest = token
        .trim()
        .strip_prefix(COMPACT_TG_PREFIX)
        .ok_or(RelayVerifyError::Malformed)?;
    let Some((nonce_b64, mac16_b64)) = rest.split_once('.') else {
        return Err(RelayVerifyError::Malformed);
    };
    if nonce_b64.is_empty() || mac16_b64.is_empty() || mac16_b64.contains('.') {
        return Err(RelayVerifyError::Malformed);
    }
    let provided_mac = URL_SAFE_NO_PAD
        .decode(mac16_b64)
        .map_err(|_| RelayVerifyError::Malformed)?;
    if provided_mac.len() != 16 {
        return Err(RelayVerifyError::Malformed);
    }

    let mac_input = compact_tg_mac_input(nonce_b64, approval_id, action, expires_at.timestamp());
    let key = Key::new(HMAC_SHA256, secret);
    let expected_tag = hmac::sign(&key, &mac_input);
    if !ct_slice_eq(&expected_tag.as_ref()[..16], &provided_mac) {
        return Err(RelayVerifyError::InvalidSignature);
    }

    if expires_at <= now {
        return Err(RelayVerifyError::Expired);
    }
    Ok(())
}

/// Builds `<public_callback_base_url>/api/relay/approvals/<signed_token>`.
pub fn build_approval_callback_url(public_callback_base_url: &str, signed_token: &str) -> String {
    let base = public_callback_base_url.trim().trim_end_matches('/');
    format!("{base}/api/relay/approvals/{signed_token}")
}

/// Mints a paired Approve / Reject signed callback URL bundle and inserts only their SHA-256
/// `token_hash` values into SQLite `approval_relay_tokens`.
pub fn mint_approval_relay_pair(
    db: &Database,
    secret: &[u8],
    public_callback_base_url: &str,
    approval_id: &str,
    channel: &str,
    ttl_secs: u64,
) -> Result<MintedApprovalRelayPair> {
    let clamped_ttl = ttl_secs.clamp(60, 86_400) as i64;
    let expires_at = Utc::now() + ChronoDuration::seconds(clamped_ttl);

    let approve_token =
        sign_relay_token(secret, approval_id, RelayAction::Approve, channel, expires_at)?;
    let reject_token =
        sign_relay_token(secret, approval_id, RelayAction::Reject, channel, expires_at)?;

    db.insert_relay_token(
        &token_sha256_hex(&approve_token),
        approval_id,
        RelayAction::Approve.as_str(),
        channel,
        expires_at,
    )?;
    db.insert_relay_token(
        &token_sha256_hex(&reject_token),
        approval_id,
        RelayAction::Reject.as_str(),
        channel,
        expires_at,
    )?;

    Ok(MintedApprovalRelayPair {
        approve_url: build_approval_callback_url(public_callback_base_url, &approve_token),
        reject_url: build_approval_callback_url(public_callback_base_url, &reject_token),
        approve_token,
        reject_token,
        expires_at,
    })
}

/// Mints compact Telegram Approve / Reject `callback_data` payloads (`approve:<tok>` / `reject:<tok>`)
/// guaranteed to stay under Telegram's 64-byte `callback_data` limit, persisting SHA-256 hashes in SQLite.
pub fn mint_telegram_approval_callbacks(
    db: &Database,
    secret: &[u8],
    approval_id: &str,
    ttl_secs: u64,
) -> Result<MintedTelegramCallbacks> {
    let clamped_ttl = ttl_secs.clamp(60, 86_400) as i64;
    let expires_at = Utc::now() + ChronoDuration::seconds(clamped_ttl);

    let approve_tok =
        sign_telegram_compact_token(secret, approval_id, RelayAction::Approve, expires_at)?;
    let reject_tok =
        sign_telegram_compact_token(secret, approval_id, RelayAction::Reject, expires_at)?;

    db.insert_relay_token(
        &token_sha256_hex(&approve_tok),
        approval_id,
        RelayAction::Approve.as_str(),
        "telegram",
        expires_at,
    )?;
    db.insert_relay_token(
        &token_sha256_hex(&reject_tok),
        approval_id,
        RelayAction::Reject.as_str(),
        "telegram",
        expires_at,
    )?;

    Ok(MintedTelegramCallbacks {
        approve_callback_data: format!("approve:{approve_tok}"),
        reject_callback_data: format!("reject:{reject_tok}"),
        expires_at,
    })
}

/// Verifies a signed URL token's HMAC + expiry and atomically consumes its single-use DB nonce.
pub fn consume_and_verify_signed_token(
    db: &Database,
    secret: &[u8],
    token: &str,
    now: DateTime<Utc>,
) -> std::result::Result<RelayTokenClaims, RelayVerifyError> {
    let claims = verify_signed_token(secret, token, now)?;
    let hash = token_sha256_hex(token.trim());
    let consumed = db
        .consume_relay_token(&hash)
        .map_err(|_| RelayVerifyError::NotFoundOrConsumed)?;
    let Some(rec) = consumed else {
        return Err(RelayVerifyError::NotFoundOrConsumed);
    };
    if rec.approval_id != claims.approval_id || rec.action != claims.action.as_str() {
        return Err(RelayVerifyError::ActionMismatch);
    }
    Ok(claims)
}

/// Verifies and atomically consumes a Telegram `callback_query.data` string (`approve:<token>` or
/// `reject:<token>`). Supports both compact `tg.<nonce>.<mac>` tokens and full signed URL tokens.
/// Returns `(approval_id, action, channel)` on success.
pub fn consume_and_verify_telegram_callback(
    db: &Database,
    secret: &[u8],
    callback_data: &str,
    now: DateTime<Utc>,
) -> std::result::Result<(String, RelayAction, String), RelayVerifyError> {
    let Some((prefix, raw_token)) = callback_data.trim().split_once(':') else {
        return Err(RelayVerifyError::Malformed);
    };
    let expected_action = RelayAction::from_str_opt(prefix).ok_or(RelayVerifyError::Malformed)?;
    let token = raw_token.trim();
    if token.is_empty() {
        return Err(RelayVerifyError::Malformed);
    }

    if token.starts_with(COMPACT_TG_PREFIX) {
        let hash = token_sha256_hex(token);
        let row = db
            .get_relay_token(&hash)
            .map_err(|_| RelayVerifyError::NotFoundOrConsumed)?
            .ok_or(RelayVerifyError::NotFoundOrConsumed)?;
        let stored_action =
            RelayAction::from_str_opt(&row.action).ok_or(RelayVerifyError::Malformed)?;
        if stored_action != expected_action {
            return Err(RelayVerifyError::ActionMismatch);
        }
        verify_telegram_compact_token(
            secret,
            token,
            &row.approval_id,
            stored_action,
            row.expires_at,
            now,
        )?;
        let consumed = db
            .consume_relay_token(&hash)
            .map_err(|_| RelayVerifyError::NotFoundOrConsumed)?
            .ok_or(RelayVerifyError::NotFoundOrConsumed)?;
        return Ok((consumed.approval_id, stored_action, consumed.channel));
    }

    let claims = verify_signed_token(secret, token, now)?;
    if claims.action != expected_action {
        return Err(RelayVerifyError::ActionMismatch);
    }
    let hash = token_sha256_hex(token);
    let consumed = db
        .consume_relay_token(&hash)
        .map_err(|_| RelayVerifyError::NotFoundOrConsumed)?
        .ok_or(RelayVerifyError::NotFoundOrConsumed)?;
    if consumed.approval_id != claims.approval_id || consumed.action != claims.action.as_str() {
        return Err(RelayVerifyError::ActionMismatch);
    }
    Ok((claims.approval_id, claims.action, claims.channel))
}

// ---------------------------------------------------------------------------
// Slack Incoming Webhook (Block Kit)
// ---------------------------------------------------------------------------

fn severity_badge(severity: &str) -> &'static str {
    match severity.trim().to_ascii_lowercase().as_str() {
        "error" | "critical" | "danger" | "failed" => "🔴",
        "warning" | "warn" => "🟠",
        "success" | "ok" | "good" => "🟢",
        _ => "🔵",
    }
}

/// Builds a Slack Incoming Webhook Block Kit payload with optional Approve / Reject link
/// buttons (`style: "primary"` / `"danger"`) and an `Open in Jarvis` button.
pub fn build_slack_payload(
    title: &str,
    summary: &str,
    severity: &str,
    action_url: Option<&str>,
    facts: &[(&str, String)],
    relay_actions: Option<&[(&str, String)]>,
) -> Value {
    let badge = severity_badge(severity);
    let cleaned_action_url = action_url.map(str::trim).filter(|u| !u.is_empty());

    let mut blocks: Vec<Value> = vec![
        json!({
            "type": "header",
            "text": {
                "type": "plain_text",
                "text": format!("{badge} {title}"),
                "emoji": true
            }
        }),
        json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": summary
            }
        }),
    ];

    if !facts.is_empty() {
        let fields: Vec<Value> = facts
            .iter()
            .take(10)
            .map(|(k, v)| {
                json!({
                    "type": "mrkdwn",
                    "text": format!("*{k}:*\n{v}")
                })
            })
            .collect();
        blocks.push(json!({
            "type": "section",
            "fields": fields
        }));
    }

    let mut elements: Vec<Value> = Vec::new();
    if let Some(relays) = relay_actions {
        for (idx, (label, url)) in relays.iter().enumerate() {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = label.to_ascii_lowercase();
            let style = if lower.contains("approve") {
                Some("primary")
            } else if lower.contains("reject") || lower.contains("deny") {
                Some("danger")
            } else {
                None
            };
            let mut btn = json!({
                "type": "button",
                "text": {
                    "type": "plain_text",
                    "text": label,
                    "emoji": true
                },
                "url": trimmed,
                "action_id": format!("jarvis_relay_{idx}")
            });
            if let Some(s) = style {
                if let Some(obj) = btn.as_object_mut() {
                    obj.insert("style".to_string(), json!(s));
                }
            }
            elements.push(btn);
        }
    }

    if let Some(url) = cleaned_action_url {
        elements.push(json!({
            "type": "button",
            "text": {
                "type": "plain_text",
                "text": "Open in Jarvis",
                "emoji": true
            },
            "url": url,
            "action_id": "jarvis_open_ui"
        }));
    }

    if !elements.is_empty() {
        blocks.push(json!({
            "type": "actions",
            "elements": elements
        }));
    }

    json!({
        "text": format!("{title}: {summary}"),
        "blocks": blocks
    })
}

pub async fn post_slack_notification(
    webhook_url: &str,
    title: &str,
    summary: &str,
    severity: &str,
    action_url: Option<&str>,
    facts: &[(&str, String)],
    relay_actions: Option<&[(&str, String)]>,
) -> Result<Value> {
    let trimmed_url = webhook_url.trim();
    if trimmed_url.is_empty() {
        return Err(anyhow!("Slack webhook URL is empty"));
    }

    let payload = build_slack_payload(title, summary, severity, action_url, facts, relay_actions);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("failed to initialize HTTP client for Slack webhook")?;

    let resp = client
        .post(trimmed_url)
        .json(&payload)
        .send()
        .await
        .map_err(|err| anyhow!("failed to send Slack webhook request: {}", err.without_url()))?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!("Slack webhook returned {status}: {body}"));
    }

    Ok(json!({
        "sent": true,
        "status": status.as_u16(),
        "channel": "slack"
    }))
}

// ---------------------------------------------------------------------------
// Telegram Bot API (`sendMessage` + `answerCallbackQuery`)
// ---------------------------------------------------------------------------

pub fn escape_telegram_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Returns `true` only for non-loopback `https://` URLs that Telegram accepts in
/// `inline_keyboard` `url` buttons (Telegram returns HTTP 400 for `localhost` / `127.0.0.1`).
pub fn is_public_telegram_button_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return false;
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split('@')
        .last()
        .unwrap_or("");
    let host_no_port = if host.starts_with('[') {
        host.trim_start_matches('[')
            .split(']')
            .next()
            .unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    }
    .to_ascii_lowercase();
    if host_no_port.is_empty()
        || host_no_port == "localhost"
        || host_no_port == "127.0.0.1"
        || host_no_port == "0.0.0.0"
        || host_no_port == "::1"
        || host_no_port.ends_with(".local")
    {
        return false;
    }
    host_no_port.contains('.')
}

/// Returns `true` when an incoming Telegram callback belongs to the configured `telegram_chat_id`.
pub fn is_authorized_telegram_chat(
    configured_chat_id: &str,
    message_chat_id: Option<i64>,
    from_user_id: Option<i64>,
) -> bool {
    let expected = configured_chat_id.trim();
    if expected.is_empty() {
        return false;
    }
    if let Some(cid) = message_chat_id {
        if cid.to_string() == expected {
            return true;
        }
    }
    // Private chat fallback when message object is omitted by Telegram
    if message_chat_id.is_none() {
        if let Some(uid) = from_user_id {
            if uid.to_string() == expected {
                return true;
            }
        }
    }
    false
}

/// Builds a Telegram Bot API `sendMessage` payload with optional Approve / Reject
/// `inline_keyboard` callback buttons + an `Open in Jarvis` URL button (when public HTTPS).
pub fn build_telegram_payload(
    chat_id: &str,
    title: &str,
    summary: &str,
    severity: &str,
    action_url: Option<&str>,
    facts: &[(&str, String)],
    callback_buttons: Option<&[(&str, String)]>,
) -> Value {
    let badge = severity_badge(severity);
    let mut text = format!(
        "{badge} <b>{}</b>\n\n{}",
        escape_telegram_html(title),
        escape_telegram_html(summary)
    );
    if !facts.is_empty() {
        text.push('\n');
        for (k, v) in facts {
            text.push_str(&format!(
                "\n<b>{}:</b> <code>{}</code>",
                escape_telegram_html(k),
                escape_telegram_html(v)
            ));
        }
    }

    let mut keyboard: Vec<Vec<Value>> = Vec::new();
    if let Some(buttons) = callback_buttons {
        let mut row: Vec<Value> = Vec::new();
        for (label, cb_data) in buttons {
            let trimmed = cb_data.trim();
            if trimmed.is_empty() {
                continue;
            }
            row.push(json!({
                "text": label,
                "callback_data": trimmed
            }));
        }
        if !row.is_empty() {
            keyboard.push(row);
        }
    }

    if let Some(url) = action_url
        .map(str::trim)
        .filter(|u| is_public_telegram_button_url(u))
    {
        keyboard.push(vec![json!({
            "text": "Open in Jarvis",
            "url": url
        })]);
    }

    let mut payload = json!({
        "chat_id": chat_id.trim(),
        "text": text,
        "parse_mode": "HTML",
        "disable_web_page_preview": true
    });
    if !keyboard.is_empty() {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert(
                "reply_markup".to_string(),
                json!({ "inline_keyboard": keyboard }),
            );
        }
    }
    payload
}

pub async fn post_telegram_notification(
    bot_token: &str,
    chat_id: &str,
    title: &str,
    summary: &str,
    severity: &str,
    action_url: Option<&str>,
    facts: &[(&str, String)],
    callback_buttons: Option<&[(&str, String)]>,
) -> Result<Value> {
    let trimmed_token = bot_token.trim();
    let trimmed_chat = chat_id.trim();
    if trimmed_token.is_empty() {
        return Err(anyhow!("Telegram bot token is empty"));
    }
    if trimmed_chat.is_empty() {
        return Err(anyhow!("Telegram chat_id is empty"));
    }

    let payload = build_telegram_payload(
        trimmed_chat,
        title,
        summary,
        severity,
        action_url,
        facts,
        callback_buttons,
    );
    let url = format!("{TELEGRAM_API_BASE}/bot{trimmed_token}/sendMessage");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("failed to initialize HTTP client for Telegram Bot API")?;

    let resp = client
        .post(&url)
        .json(&payload)
        .send()
        .await
        .map_err(|err| anyhow!("failed to send Telegram message: {}", err.without_url()))?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!("Telegram API returned {status}: {body}"));
    }

    Ok(json!({
        "sent": true,
        "status": status.as_u16(),
        "channel": "telegram"
    }))
}

/// Sends a concise Telegram notification when an agent pauses browser automation to request
/// human input (SSO login, MFA, CAPTCHA, or OS passkey prompt).
pub async fn post_telegram_browser_handoff_alert(
    bot_token: &str,
    chat_id: &str,
    reason: &str,
    url: Option<&str>,
    agent_name: Option<&str>,
    action_url: Option<&str>,
) -> Result<Value> {
    let clean_reason = reason.trim();
    let title = format!("🔐 Browser input needed: {clean_reason}");
    let summary = match agent_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => format!(
            "{name} paused the shared browser and is waiting for you to complete this step and click Hand Back."
        ),
        None => "Jarvis paused the shared browser and is waiting for you to complete this step and click Hand Back.".to_string(),
    };
    let mut facts: Vec<(&str, String)> = Vec::new();
    if let Some(name) = agent_name.map(str::trim).filter(|s| !s.is_empty()) {
        facts.push(("Agent", name.to_string()));
    }
    if let Some(u) = url.map(str::trim).filter(|s| !s.is_empty()) {
        facts.push(("URL", u.to_string()));
    }
    post_telegram_notification(
        bot_token,
        chat_id,
        &title,
        &summary,
        "warning",
        action_url,
        &facts,
        None,
    )
    .await
}

/// Builds a compact Telegram `callback_data` string for a 1-tap clarification choice:
/// `cl:<id_prefix>:<idx>`. Guaranteed to stay strictly `<= 64` bytes (Telegram Bot API limit).
pub fn build_telegram_clarification_callback(clarification_id: &str, option_index: usize) -> String {
    let idx_str = option_index.to_string();
    let overhead = "cl:".len() + 1 + idx_str.len();
    let max_id_bytes = 64usize.saturating_sub(overhead).min(36);
    let trimmed = clarification_id.trim();
    let mut end = 0usize;
    for (byte_idx, ch) in trimmed.char_indices() {
        let next = byte_idx + ch.len_utf8();
        if next > max_id_bytes {
            break;
        }
        end = next;
    }
    let short_id = &trimmed[..end];
    format!("cl:{short_id}:{idx_str}")
}

/// Parses a Telegram clarification choice `callback_data` string (`cl:<id_prefix>:<idx>` or
/// `clarify:<id_prefix>:<idx>`) into `(id_prefix, option_index)`.
pub fn parse_telegram_clarification_callback(callback_data: &str) -> Option<(String, usize)> {
    let trimmed = callback_data.trim();
    let rest = trimmed
        .strip_prefix("cl:")
        .or_else(|| trimmed.strip_prefix("clarify:"))?;
    let (id_part, idx_part) = rest.rsplit_once(':')?;
    let id_clean = id_part.trim();
    if id_clean.is_empty() {
        return None;
    }
    let idx = idx_part.trim().parse::<usize>().ok()?;
    Some((id_clean.to_string(), idx))
}

fn clip_telegram_button_label(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let head: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

/// Builds a Telegram Bot API `sendMessage` payload for a structured user choice prompt with
/// 1-tap inline buttons (`cl:<short_id>:<idx>`), one choice per row for mobile clarity.
#[allow(clippy::too_many_arguments)]
pub fn build_telegram_clarification_payload(
    chat_id: &str,
    agent_name: &str,
    question: &str,
    context: Option<&str>,
    options: &[String],
    recommended_index: Option<usize>,
    clarification_id: &str,
    action_url: Option<&str>,
) -> Value {
    let mut text = format!(
        "❓ <b>Choice needed · {}</b>\n\n{}",
        escape_telegram_html(agent_name),
        escape_telegram_html(question),
    );
    if let Some(ctx_str) = context.map(str::trim).filter(|s| !s.is_empty()) {
        text.push_str(&format!("\n\n<i>{}</i>", escape_telegram_html(ctx_str)));
    }
    if !options.is_empty() {
        text.push('\n');
        for (idx, opt) in options.iter().enumerate() {
            let rec_tag = if recommended_index == Some(idx) {
                " <i>(Recommended)</i>"
            } else {
                ""
            };
            text.push_str(&format!(
                "\n{}. {}{}",
                idx + 1,
                escape_telegram_html(opt),
                rec_tag
            ));
        }
    }

    let mut keyboard: Vec<Vec<Value>> = Vec::new();
    for (idx, opt) in options.iter().enumerate() {
        let cb_data = build_telegram_clarification_callback(clarification_id, idx);
        let prefix = if recommended_index == Some(idx) {
            format!("⭐ {}. ", idx + 1)
        } else {
            format!("{}. ", idx + 1)
        };
        let label = format!("{prefix}{}", clip_telegram_button_label(opt, 44));
        keyboard.push(vec![json!({
            "text": label,
            "callback_data": cb_data,
        })]);
    }

    if let Some(url) = action_url
        .map(str::trim)
        .filter(|u| is_public_telegram_button_url(u))
    {
        keyboard.push(vec![json!({
            "text": "Open in Jarvis",
            "url": url,
        })]);
    }

    let mut payload = json!({
        "chat_id": chat_id.trim(),
        "text": text,
        "parse_mode": "HTML",
        "disable_web_page_preview": true
    });
    if !keyboard.is_empty() {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert(
                "reply_markup".to_string(),
                json!({ "inline_keyboard": keyboard }),
            );
        }
    }
    payload
}

/// Sends a Telegram notification with 1-tap inline choice buttons for a pending clarification.
#[allow(clippy::too_many_arguments)]
pub async fn post_telegram_clarification_choices(
    bot_token: &str,
    chat_id: &str,
    agent_name: &str,
    question: &str,
    context: Option<&str>,
    options: &[String],
    recommended_index: Option<usize>,
    clarification_id: &str,
    action_url: Option<&str>,
) -> Result<Value> {
    let trimmed_token = bot_token.trim();
    let trimmed_chat = chat_id.trim();
    if trimmed_token.is_empty() {
        return Err(anyhow!("Telegram bot token is empty"));
    }
    if trimmed_chat.is_empty() {
        return Err(anyhow!("Telegram chat_id is empty"));
    }

    let payload = build_telegram_clarification_payload(
        trimmed_chat,
        agent_name,
        question,
        context,
        options,
        recommended_index,
        clarification_id,
        action_url,
    );
    let url = format!("{TELEGRAM_API_BASE}/bot{trimmed_token}/sendMessage");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("failed to initialize HTTP client for Telegram Bot API")?;

    let resp = client
        .post(&url)
        .json(&payload)
        .send()
        .await
        .map_err(|err| anyhow!("failed to send Telegram choice message: {}", err.without_url()))?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!("Telegram API returned {status}: {body}"));
    }

    Ok(json!({
        "sent": true,
        "status": status.as_u16(),
        "channel": "telegram"
    }))
}

pub async fn answer_telegram_callback_query(
    bot_token: &str,
    callback_query_id: &str,
    text: &str,
    show_alert: bool,
) -> Result<()> {
    let trimmed_token = bot_token.trim();
    if trimmed_token.is_empty() || callback_query_id.trim().is_empty() {
        return Ok(());
    }
    let url = format!("{TELEGRAM_API_BASE}/bot{trimmed_token}/answerCallbackQuery");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .context("failed to initialize HTTP client for Telegram callback answer")?;
    let resp = client
        .post(&url)
        .json(&json!({
            "callback_query_id": callback_query_id,
            "text": text,
            "show_alert": show_alert
        }))
        .send()
        .await
        .map_err(|err| {
            anyhow!(
                "failed to answer Telegram callback_query: {}",
                err.without_url()
            )
        })?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!(
            "Telegram answerCallbackQuery returned {status}: {body}"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Telegram Outbound Long-Polling (`deleteWebhook`, `getUpdates`, `editMessageReplyMarkup`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramPollChat {
    pub id: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramPollUser {
    pub id: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramPollMessage {
    pub message_id: i64,
    pub chat: TelegramPollChat,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramPollIncomingMessage {
    pub message_id: i64,
    pub chat: TelegramPollChat,
    #[serde(default)]
    pub from: Option<TelegramPollUser>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramPollCallbackQuery {
    pub id: String,
    #[serde(default)]
    pub from: Option<TelegramPollUser>,
    #[serde(default)]
    pub message: Option<TelegramPollMessage>,
    #[serde(default)]
    pub data: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramPollUpdate {
    pub update_id: i64,
    #[serde(default)]
    pub callback_query: Option<TelegramPollCallbackQuery>,
    #[serde(default)]
    pub message: Option<TelegramPollIncomingMessage>,
}

#[derive(Debug, Deserialize)]
struct TelegramGetUpdatesResponse {
    ok: bool,
    #[serde(default)]
    result: Vec<TelegramPollUpdate>,
    #[serde(default)]
    description: Option<String>,
}

/// Clears any previously registered Telegram webhook so outbound `getUpdates` long-polling
/// never fails with HTTP 409 Conflict. Preserves pending updates (`drop_pending_updates: false`).
pub async fn delete_telegram_webhook(client: &reqwest::Client, bot_token: &str) -> Result<()> {
    let trimmed = bot_token.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let url = format!("{TELEGRAM_API_BASE}/bot{trimmed}/deleteWebhook");
    let resp = client
        .post(&url)
        .json(&json!({ "drop_pending_updates": false }))
        .send()
        .await
        .map_err(|err| anyhow!("failed to call Telegram deleteWebhook: {}", err.without_url()))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Telegram deleteWebhook returned {status}: {body}"));
    }
    Ok(())
}

/// Polls Telegram Bot API `getUpdates` for interactive `callback_query` button taps
/// and incoming two-way `message` commands/chat.
pub async fn get_telegram_updates(
    client: &reqwest::Client,
    bot_token: &str,
    offset: Option<i64>,
    timeout_secs: u64,
) -> Result<Vec<TelegramPollUpdate>> {
    let trimmed = bot_token.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Telegram bot token is empty"));
    }
    let url = format!("{TELEGRAM_API_BASE}/bot{trimmed}/getUpdates");
    let mut body = json!({
        "timeout": timeout_secs.clamp(1, 50),
        "allowed_updates": ["callback_query", "message"],
    });
    if let Some(off) = offset {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("offset".to_string(), json!(off));
        }
    }
    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|err| anyhow!("failed to poll Telegram getUpdates: {}", err.without_url()))?;
    let status = resp.status();
    let raw = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!("Telegram getUpdates returned {status}: {raw}"));
    }
    let parsed: TelegramGetUpdatesResponse = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse Telegram getUpdates response: {raw}"))?;
    if !parsed.ok {
        return Err(anyhow!(
            "Telegram getUpdates error: {}",
            parsed.description.unwrap_or_else(|| "unknown error".to_string())
        ));
    }
    Ok(parsed.result)
}

/// Removes the Approve / Reject inline keyboard buttons after a decision and optionally appends
/// a concise decision badge to the original Telegram alert message.
pub async fn mark_telegram_approval_decided(
    client: &reqwest::Client,
    bot_token: &str,
    chat_id: i64,
    message_id: i64,
    original_text: Option<&str>,
    status_line: &str,
) -> Result<()> {
    let trimmed = bot_token.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if let Some(orig) = original_text.map(str::trim).filter(|s| !s.is_empty()) {
        let updated_text = format!(
            "{}\n\n<b>{}</b>",
            escape_telegram_html(orig),
            escape_telegram_html(status_line)
        );
        let edit_url = format!("{TELEGRAM_API_BASE}/bot{trimmed}/editMessageText");
        let resp = client
            .post(&edit_url)
            .json(&json!({
                "chat_id": chat_id,
                "message_id": message_id,
                "text": updated_text,
                "parse_mode": "HTML",
                "disable_web_page_preview": true,
                "reply_markup": { "inline_keyboard": [] }
            }))
            .send()
            .await;
        if let Ok(r) = resp {
            if r.status().is_success() {
                return Ok(());
            }
        }
    }
    // Fallback: just clear the inline keyboard buttons.
    let url = format!("{TELEGRAM_API_BASE}/bot{trimmed}/editMessageReplyMarkup");
    let _ = client
        .post(&url)
        .json(&json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "reply_markup": { "inline_keyboard": [] }
        }))
        .send()
        .await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Two-Way Telegram Bot Control: Typing, Chunked Replies & Command Parser
// ---------------------------------------------------------------------------

pub const TELEGRAM_MAX_CHUNK_CHARS: usize = 3_900;

/// Splits a Telegram text reply into clean sequential chunks of at most `max_chars` Unicode
/// scalar values, preferring paragraph (`\n\n`), line (`\n`), and whitespace boundaries.
pub fn split_telegram_message_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let limit = max_chars.max(1);
    if text.is_empty() {
        return Vec::new();
    }
    if text.chars().count() <= limit {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut remaining = text;

    while !remaining.is_empty() {
        if remaining.chars().count() <= limit {
            let trimmed = remaining.trim_end_matches('\n');
            if !trimmed.is_empty() {
                chunks.push(trimmed.to_string());
            }
            break;
        }

        let hard_byte_end = remaining
            .char_indices()
            .nth(limit)
            .map(|(idx, _)| idx)
            .unwrap_or(remaining.len());

        let window = &remaining[..hard_byte_end];
        let min_preferred = hard_byte_end / 4;
        let split_at = window
            .rfind("\n\n")
            .filter(|&pos| pos >= min_preferred)
            .or_else(|| window.rfind('\n').filter(|&pos| pos >= min_preferred))
            .or_else(|| {
                window
                    .rfind(|c: char| c.is_whitespace())
                    .filter(|&pos| pos >= min_preferred)
            })
            .unwrap_or(hard_byte_end);

        let cut = if split_at == 0 {
            hard_byte_end
        } else {
            split_at
        };

        let piece = remaining[..cut].trim_end();
        if !piece.is_empty() {
            chunks.push(piece.to_string());
        }

        remaining = remaining[cut..].trim_start_matches(['\n', '\r', ' ']);
    }

    chunks
}

/// Sends a Telegram Bot API `sendChatAction` indicator (e.g. `"typing"`).
pub async fn send_telegram_chat_action(
    client: &reqwest::Client,
    bot_token: &str,
    chat_id: i64,
    action: &str,
) -> Result<()> {
    let trimmed_token = bot_token.trim();
    let trimmed_action = action.trim();
    if trimmed_token.is_empty() || trimmed_action.is_empty() {
        return Ok(());
    }
    let url = format!("{TELEGRAM_API_BASE}/bot{trimmed_token}/sendChatAction");
    let resp = client
        .post(&url)
        .json(&json!({
            "chat_id": chat_id,
            "action": trimmed_action,
        }))
        .send()
        .await
        .map_err(|err| {
            anyhow!(
                "failed to call Telegram sendChatAction: {}",
                err.without_url()
            )
        })?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Telegram sendChatAction returned {status}: {body}"));
    }
    Ok(())
}

/// Sends a Telegram text reply, automatically splitting messages > 3,900 chars into clean
/// sequential chunks and falling back to plain text if Telegram HTML parsing fails.
pub async fn send_telegram_text_reply(
    client: &reqwest::Client,
    bot_token: &str,
    chat_id: i64,
    text: &str,
    reply_to_message_id: Option<i64>,
) -> Result<()> {
    send_telegram_reply_with_buttons(client, bot_token, chat_id, text, reply_to_message_id, None)
        .await
}

/// Sends a Telegram text reply with optional inline keyboard buttons attached to the final chunk.
/// Automatically splits messages > 3,900 chars and falls back to plain text if HTML parse fails.
pub async fn send_telegram_reply_with_buttons(
    client: &reqwest::Client,
    bot_token: &str,
    chat_id: i64,
    text: &str,
    reply_to_message_id: Option<i64>,
    callback_buttons: Option<&[(&str, String)]>,
) -> Result<()> {
    let trimmed_token = bot_token.trim();
    if trimmed_token.is_empty() || text.trim().is_empty() {
        return Ok(());
    }

    let chunks = split_telegram_message_chunks(text, TELEGRAM_MAX_CHUNK_CHARS);
    if chunks.is_empty() {
        return Ok(());
    }

    let keyboard_row: Vec<Value> = callback_buttons
        .map(|buttons| {
            buttons
                .iter()
                .filter_map(|(label, cb_data)| {
                    let trimmed = cb_data.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(json!({
                            "text": label,
                            "callback_data": trimmed
                        }))
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let url = format!("{TELEGRAM_API_BASE}/bot{trimmed_token}/sendMessage");
    let total_chunks = chunks.len();

    for (idx, chunk) in chunks.into_iter().enumerate() {
        let mut html_payload = json!({
            "chat_id": chat_id,
            "text": chunk,
            "parse_mode": "HTML",
            "disable_web_page_preview": true,
        });
        if idx == 0 {
            if let Some(reply_id) = reply_to_message_id {
                if let Some(obj) = html_payload.as_object_mut() {
                    obj.insert("reply_to_message_id".to_string(), json!(reply_id));
                    obj.insert("allow_sending_without_reply".to_string(), json!(true));
                }
            }
        }
        if idx + 1 == total_chunks && !keyboard_row.is_empty() {
            if let Some(obj) = html_payload.as_object_mut() {
                obj.insert(
                    "reply_markup".to_string(),
                    json!({ "inline_keyboard": [keyboard_row] }),
                );
            }
        }

        let resp = client
            .post(&url)
            .json(&html_payload)
            .send()
            .await
            .map_err(|err| anyhow!("failed to send Telegram reply: {}", err.without_url()))?;

        if resp.status().is_success() {
            continue;
        }

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();

        // Fall back to plain text (without `parse_mode`) when Telegram rejects HTML entities/tags
        if status.as_u16() == 400 {
            let mut plain_payload = html_payload;
            if let Some(obj) = plain_payload.as_object_mut() {
                obj.remove("parse_mode");
            }
            let retry = client
                .post(&url)
                .json(&plain_payload)
                .send()
                .await
                .map_err(|err| {
                    anyhow!(
                        "failed to send Telegram plain-text fallback reply: {}",
                        err.without_url()
                    )
                })?;
            if retry.status().is_success() {
                continue;
            }
            let retry_status = retry.status();
            let retry_body = retry.text().await.unwrap_or_default();
            return Err(anyhow!(
                "Telegram sendMessage failed (HTML {status}: {body}; plain {retry_status}: {retry_body})"
            ));
        }

        return Err(anyhow!("Telegram sendMessage returned {status}: {body}"));
    }

    Ok(())
}

/// Parsed two-way Telegram bot command or freeform Jarvis chat prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelegramBotCommand {
    Help,
    Brief,
    Missions,
    Approvals,
    CreateMission {
        mode: MissionMode,
        goal: String,
    },
    CancelMission {
        id_prefix: String,
    },
    ResumeMission {
        id_prefix: String,
    },
    InvalidUsage {
        command: String,
        usage: &'static str,
    },
    UnknownCommand(String),
    Chat(String),
}

/// Parses an incoming Telegram text message into a structured `TelegramBotCommand`.
/// Supports optional `@BotUsername` suffixes (e.g. `/status@MyJarvisBot`).
/// Returns `None` for empty or whitespace-only text.
pub fn parse_telegram_command(raw: &str) -> Option<TelegramBotCommand> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(after_slash) = trimmed.strip_prefix('/') {
        let (head, rest) = match after_slash.find(char::is_whitespace) {
            Some(idx) => (&after_slash[..idx], after_slash[idx..].trim()),
            None => (after_slash, ""),
        };
        let cmd_name = head
            .split('@')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        return Some(match cmd_name.as_str() {
            "start" | "help" => TelegramBotCommand::Help,
            "brief" | "status" => TelegramBotCommand::Brief,
            "missions" => TelegramBotCommand::Missions,
            "approvals" => TelegramBotCommand::Approvals,
            "mission" => {
                if rest.is_empty() {
                    TelegramBotCommand::InvalidUsage {
                        command: "/mission".to_string(),
                        usage: "Usage: /mission <goal>",
                    }
                } else {
                    TelegramBotCommand::CreateMission {
                        mode: MissionMode::Single,
                        goal: rest.to_string(),
                    }
                }
            }
            "swarm" => {
                if rest.is_empty() {
                    TelegramBotCommand::InvalidUsage {
                        command: "/swarm".to_string(),
                        usage: "Usage: /swarm <goal>",
                    }
                } else {
                    TelegramBotCommand::CreateMission {
                        mode: MissionMode::Swarm,
                        goal: rest.to_string(),
                    }
                }
            }
            "cancel" => {
                let prefix = rest.split_whitespace().next().unwrap_or("").trim();
                if prefix.is_empty() {
                    TelegramBotCommand::InvalidUsage {
                        command: "/cancel".to_string(),
                        usage: "Usage: /cancel <mission_id_prefix>",
                    }
                } else {
                    TelegramBotCommand::CancelMission {
                        id_prefix: prefix.to_string(),
                    }
                }
            }
            "resume" => {
                let prefix = rest.split_whitespace().next().unwrap_or("").trim();
                if prefix.is_empty() {
                    TelegramBotCommand::InvalidUsage {
                        command: "/resume".to_string(),
                        usage: "Usage: /resume <mission_id_prefix>",
                    }
                } else {
                    TelegramBotCommand::ResumeMission {
                        id_prefix: prefix.to_string(),
                    }
                }
            }
            other => TelegramBotCommand::UnknownCommand(other.to_string()),
        });
    }

    Some(TelegramBotCommand::Chat(trimmed.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::teams_webhook;
    use std::fs;
    use uuid::Uuid;

    fn make_temp_db() -> (std::path::PathBuf, Database) {
        let dir = std::env::temp_dir().join(format!("jarvis-relay-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = Database::open(&dir.join("jarvis.db")).unwrap();
        (dir, db)
    }

    #[test]
    fn hmac_sign_verify_and_tamper_rejection() {
        let secret = b"super-secret-relay-key-for-unit-tests";
        let now = Utc::now();
        let exp = now + ChronoDuration::seconds(600);

        let token =
            sign_relay_token(secret, "appr-123", RelayAction::Approve, "slack", exp).unwrap();
        let claims = verify_signed_token(secret, &token, now).expect("valid token");
        assert_eq!(claims.approval_id, "appr-123");
        assert_eq!(claims.action, RelayAction::Approve);
        assert_eq!(claims.channel, "slack");
        assert_eq!(claims.exp, exp.timestamp());

        // Wrong secret fails signature verification
        assert_eq!(
            verify_signed_token(b"wrong-secret", &token, now),
            Err(RelayVerifyError::InvalidSignature)
        );

        // Tampered payload fails signature verification
        let (payload_b64, sig_b64) = token.split_once('.').unwrap();
        let mut raw_payload = URL_SAFE_NO_PAD.decode(payload_b64).unwrap();
        raw_payload[0] ^= 0x01;
        let tampered_token = format!("{}.{sig_b64}", URL_SAFE_NO_PAD.encode(raw_payload));
        assert_eq!(
            verify_signed_token(secret, &tampered_token, now),
            Err(RelayVerifyError::InvalidSignature)
        );

        // Tampered signature fails verification
        let mut raw_sig = URL_SAFE_NO_PAD.decode(sig_b64).unwrap();
        raw_sig[0] ^= 0xFF;
        let tampered_sig = format!("{payload_b64}.{}", URL_SAFE_NO_PAD.encode(raw_sig));
        assert_eq!(
            verify_signed_token(secret, &tampered_sig, now),
            Err(RelayVerifyError::InvalidSignature)
        );

        // Malformed token rejected
        assert_eq!(
            verify_signed_token(secret, "not-a-valid-token", now),
            Err(RelayVerifyError::Malformed)
        );
    }

    #[test]
    fn expiry_rejection_enforced_statelessly_and_in_db() {
        let (dir, db) = make_temp_db();
        let secret = b"expiry-test-secret";
        let now = Utc::now();
        let expired_at = now - ChronoDuration::seconds(5);

        let token =
            sign_relay_token(secret, "appr-exp", RelayAction::Reject, "teams", expired_at).unwrap();
        assert_eq!(
            verify_signed_token(secret, &token, now),
            Err(RelayVerifyError::Expired)
        );

        // Also verify DB consume refuses expired rows even if checked directly
        let hash = token_sha256_hex(&token);
        db.insert_relay_token(&hash, "appr-exp", "reject", "teams", expired_at)
            .unwrap();
        assert!(db.consume_relay_token(&hash).unwrap().is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_use_replay_rejection_for_url_and_telegram_tokens() {
        let (dir, db) = make_temp_db();
        let secret = b"single-use-test-secret";
        let now = Utc::now();

        let pair = mint_approval_relay_pair(
            &db,
            secret,
            "https://jarvis.tailnet.ts.net/",
            "appr-replay-1",
            "slack",
            3600,
        )
        .unwrap();
        assert!(pair
            .approve_url
            .starts_with("https://jarvis.tailnet.ts.net/api/relay/approvals/"));
        assert!(pair
            .reject_url
            .starts_with("https://jarvis.tailnet.ts.net/api/relay/approvals/"));

        // First consumption succeeds
        let claims =
            consume_and_verify_signed_token(&db, secret, &pair.approve_token, now).unwrap();
        assert_eq!(claims.approval_id, "appr-replay-1");
        assert_eq!(claims.action, RelayAction::Approve);

        // Second consumption (replay) is rejected atomically
        assert_eq!(
            consume_and_verify_signed_token(&db, secret, &pair.approve_token, now),
            Err(RelayVerifyError::NotFoundOrConsumed)
        );

        // Telegram compact callback tokens stay strictly <= 64 bytes and are single-use
        let tg = mint_telegram_approval_callbacks(&db, secret, "appr-tg-1", 3600).unwrap();
        assert!(
            tg.approve_callback_data.len() <= 64,
            "Telegram approve callback_data must be <= 64 bytes, got {}",
            tg.approve_callback_data.len()
        );
        assert!(
            tg.reject_callback_data.len() <= 64,
            "Telegram reject callback_data must be <= 64 bytes, got {}",
            tg.reject_callback_data.len()
        );

        // Mismatched action prefix rejected without consuming
        let swapped = tg.approve_callback_data.replacen("approve:", "reject:", 1);
        assert_eq!(
            consume_and_verify_telegram_callback(&db, secret, &swapped, now),
            Err(RelayVerifyError::ActionMismatch)
        );

        // Valid callback succeeds once
        let (appr_id, action, chan) =
            consume_and_verify_telegram_callback(&db, secret, &tg.approve_callback_data, now)
                .unwrap();
        assert_eq!(appr_id, "appr-tg-1");
        assert_eq!(action, RelayAction::Approve);
        assert_eq!(chan, "telegram");

        // Replay rejected
        assert_eq!(
            consume_and_verify_telegram_callback(&db, secret, &tg.approve_callback_data, now),
            Err(RelayVerifyError::NotFoundOrConsumed)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn slack_telegram_and_teams_payload_formats() {
        let facts = vec![
            ("Agent", "deploy-bot".to_string()),
            ("Tool", "shell".to_string()),
        ];
        let relay_urls = vec![
            (
                "Approve",
                "https://jarvis.tailnet.ts.net/api/relay/approvals/tok-a".to_string(),
            ),
            (
                "Reject",
                "https://jarvis.tailnet.ts.net/api/relay/approvals/tok-r".to_string(),
            ),
        ];

        // 1. Slack Block Kit
        let slack = build_slack_payload(
            "Approval required · deploy-bot",
            "Tool `shell` requires approval: deploy staging",
            "warning",
            Some("http://127.0.0.1:3000/?tab=approvals"),
            &facts,
            Some(&relay_urls),
        );
        let blocks = slack["blocks"].as_array().expect("slack blocks");
        assert_eq!(blocks.len(), 4);
        assert_eq!(blocks[0]["type"], "header");
        assert_eq!(blocks[3]["type"], "actions");
        let elements = blocks[3]["elements"].as_array().expect("slack buttons");
        assert_eq!(elements.len(), 3);
        assert_eq!(elements[0]["text"]["text"], "Approve");
        assert_eq!(elements[0]["style"], "primary");
        assert_eq!(elements[1]["text"]["text"], "Reject");
        assert_eq!(elements[1]["style"], "danger");
        assert_eq!(elements[2]["text"]["text"], "Open in Jarvis");

        // 2. Telegram Bot API inline_keyboard
        let tg_buttons = vec![
            ("✅ Approve", "approve:tg.abc.def".to_string()),
            ("❌ Reject", "reject:tg.xyz.uvw".to_string()),
        ];
        let tg = build_telegram_payload(
            "987654321",
            "Approval required · deploy-bot",
            "Run <script> safely",
            "warning",
            Some("https://jarvis.tailnet.ts.net/?tab=approvals"),
            &facts,
            Some(&tg_buttons),
        );
        assert_eq!(tg["chat_id"], "987654321");
        assert_eq!(tg["parse_mode"], "HTML");
        assert!(tg["text"]
            .as_str()
            .unwrap()
            .contains("Run &lt;script&gt; safely"));
        let kb = tg["reply_markup"]["inline_keyboard"]
            .as_array()
            .expect("inline_keyboard");
        assert_eq!(kb.len(), 2);
        assert_eq!(kb[0][0]["callback_data"], "approve:tg.abc.def");
        assert_eq!(kb[0][1]["callback_data"], "reject:tg.xyz.uvw");
        assert_eq!(kb[1][0]["text"], "Open in Jarvis");

        // 3. Microsoft Teams Adaptive Card v1.4 with relay actions
        let teams = teams_webhook::build_teams_payload_with_relay_actions(
            "Approval required · deploy-bot",
            "Tool `shell` requires approval",
            "warning",
            Some("http://127.0.0.1:3000/?tab=approvals"),
            &facts,
            Some(&relay_urls),
            false,
        );
        let actions = teams["attachments"][0]["content"]["actions"]
            .as_array()
            .expect("teams actions");
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[0]["title"], "Approve");
        assert_eq!(actions[0]["style"], "positive");
        assert_eq!(actions[1]["title"], "Reject");
        assert_eq!(actions[1]["style"], "destructive");
        assert_eq!(actions[2]["title"], "Open in Jarvis");
    }

    #[test]
    fn telegram_strips_loopback_urls_and_authorizes_configured_chat_only() {
        assert!(!is_public_telegram_button_url("http://127.0.0.1:3000/?tab=approvals"));
        assert!(!is_public_telegram_button_url("http://localhost:1420/"));
        assert!(!is_public_telegram_button_url("https://localhost:4789/"));
        assert!(!is_public_telegram_button_url("https://127.0.0.1:4789/"));
        assert!(is_public_telegram_button_url("https://jarvis.tailnet.ts.net/?tab=approvals"));

        let tg_buttons = vec![
            ("✅ Approve", "approve:tg.abc.def".to_string()),
            ("❌ Reject", "reject:tg.xyz.uvw".to_string()),
        ];
        let payload = build_telegram_payload(
            "123456",
            "Approval required",
            "Run command",
            "warning",
            Some("http://127.0.0.1:3000/?tab=approvals"),
            &[],
            Some(&tg_buttons),
        );
        let kb = payload["reply_markup"]["inline_keyboard"]
            .as_array()
            .expect("inline_keyboard");
        // Only the Approve/Reject row is present; loopback URL button is omitted!
        assert_eq!(kb.len(), 1);
        assert_eq!(kb[0].as_array().unwrap().len(), 2);

        assert!(is_authorized_telegram_chat("123456", Some(123456), Some(123456)));
        assert!(is_authorized_telegram_chat("-100999888", Some(-100999888), Some(42)));
        assert!(!is_authorized_telegram_chat("123456", Some(999999), Some(999999)));
        assert!(!is_authorized_telegram_chat("", Some(123456), Some(123456)));
    }

    #[test]
    fn parse_telegram_command_handles_all_commands_mentions_and_chat() {
        assert_eq!(parse_telegram_command(""), None);
        assert_eq!(parse_telegram_command("   \n\t "), None);

        assert_eq!(parse_telegram_command("/start"), Some(TelegramBotCommand::Help));
        assert_eq!(parse_telegram_command("/help"), Some(TelegramBotCommand::Help));
        assert_eq!(
            parse_telegram_command("/HELP@JarvisPersonalBot"),
            Some(TelegramBotCommand::Help)
        );

        assert_eq!(parse_telegram_command("/brief"), Some(TelegramBotCommand::Brief));
        assert_eq!(parse_telegram_command("/status"), Some(TelegramBotCommand::Brief));
        assert_eq!(
            parse_telegram_command("/status@JarvisPersonalBot"),
            Some(TelegramBotCommand::Brief)
        );

        assert_eq!(
            parse_telegram_command("/missions"),
            Some(TelegramBotCommand::Missions)
        );
        assert_eq!(
            parse_telegram_command("/approvals"),
            Some(TelegramBotCommand::Approvals)
        );

        assert_eq!(
            parse_telegram_command("/mission Audit API auth endpoints"),
            Some(TelegramBotCommand::CreateMission {
                mode: MissionMode::Single,
                goal: "Audit API auth endpoints".to_string(),
            })
        );
        assert_eq!(
            parse_telegram_command("/swarm@JarvisBot Build docs and tests"),
            Some(TelegramBotCommand::CreateMission {
                mode: MissionMode::Swarm,
                goal: "Build docs and tests".to_string(),
            })
        );
        assert!(matches!(
            parse_telegram_command("/mission   "),
            Some(TelegramBotCommand::InvalidUsage { .. })
        ));
        assert!(matches!(
            parse_telegram_command("/swarm"),
            Some(TelegramBotCommand::InvalidUsage { .. })
        ));

        assert_eq!(
            parse_telegram_command("/cancel a1b2c3d4"),
            Some(TelegramBotCommand::CancelMission {
                id_prefix: "a1b2c3d4".to_string(),
            })
        );
        assert!(matches!(
            parse_telegram_command("/cancel"),
            Some(TelegramBotCommand::InvalidUsage { .. })
        ));

        assert_eq!(
            parse_telegram_command("/resume deadbeef extra"),
            Some(TelegramBotCommand::ResumeMission {
                id_prefix: "deadbeef".to_string(),
            })
        );
        assert!(matches!(
            parse_telegram_command("/resume   "),
            Some(TelegramBotCommand::InvalidUsage { .. })
        ));

        assert_eq!(
            parse_telegram_command("/unknownfoo bar"),
            Some(TelegramBotCommand::UnknownCommand("unknownfoo".to_string()))
        );

        assert_eq!(
            parse_telegram_command("  Hey Jarvis, summarize my inbox  "),
            Some(TelegramBotCommand::Chat(
                "Hey Jarvis, summarize my inbox".to_string()
            ))
        );
    }

    #[test]
    fn split_telegram_message_chunks_respects_limit_boundaries_and_utf8() {
        assert!(split_telegram_message_chunks("", 3900).is_empty());

        let short = "Hello Jarvis!";
        assert_eq!(
            split_telegram_message_chunks(short, 3900),
            vec!["Hello Jarvis!".to_string()]
        );

        // Multi-paragraph text exceeding 3900 chars splits cleanly on paragraph boundaries
        let p1 = "A".repeat(2200);
        let p2 = "B".repeat(2200);
        let p3 = "C".repeat(1200);
        let combined = format!("{p1}\n\n{p2}\n\n{p3}");
        let chunks = split_telegram_message_chunks(&combined, TELEGRAM_MAX_CHUNK_CHARS);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0], p1);
        assert_eq!(chunks[1], format!("{p2}\n\n{p3}"));
        assert!(chunks
            .iter()
            .all(|c| c.chars().count() <= TELEGRAM_MAX_CHUNK_CHARS));

        // Unbroken multi-byte UTF-8 emojis split safely on char boundaries without panic
        let emojis = "🚀".repeat(50);
        let emoji_chunks = split_telegram_message_chunks(&emojis, 20);
        assert_eq!(emoji_chunks.len(), 3);
        assert_eq!(emoji_chunks[0].chars().count(), 20);
        assert_eq!(emoji_chunks[1].chars().count(), 20);
        assert_eq!(emoji_chunks[2].chars().count(), 10);
        assert_eq!(emoji_chunks.concat(), emojis);
    }

    #[test]
    fn telegram_poll_update_deserializes_incoming_message() {
        let raw = json!({
            "update_id": 42,
            "message": {
                "message_id": 777,
                "chat": { "id": 123456 },
                "from": { "id": 123456 },
                "text": "/brief"
            }
        });
        let upd: TelegramPollUpdate = serde_json::from_value(raw).expect("parse update");
        assert_eq!(upd.update_id, 42);
        assert!(upd.callback_query.is_none());
        let msg = upd.message.expect("message present");
        assert_eq!(msg.message_id, 777);
        assert_eq!(msg.chat.id, 123456);
        assert_eq!(msg.from.unwrap().id, 123456);
        assert_eq!(msg.text.as_deref(), Some("/brief"));
    }

    #[test]
    fn telegram_clarification_callback_respects_64_byte_limit_and_parses_cleanly() {
        let uuid_id = "550e8400-e29b-41d4-a716-446655440000";
        let cb = build_telegram_clarification_callback(uuid_id, 2);
        assert!(cb.len() <= 64, "callback_data exceeded 64 bytes: {}", cb.len());
        assert_eq!(
            parse_telegram_clarification_callback(&cb),
            Some((uuid_id.to_string(), 2))
        );

        // Long IDs still stay strictly <= 64 bytes
        let long_id = "x".repeat(80);
        let long_cb = build_telegram_clarification_callback(&long_id, 5);
        assert!(long_cb.len() <= 64);
        let (parsed_prefix, parsed_idx) =
            parse_telegram_clarification_callback(&long_cb).expect("parse long callback");
        assert!(long_id.starts_with(&parsed_prefix));
        assert_eq!(parsed_idx, 5);

        // Also accepts `clarify:<id>:<idx>` prefix
        assert_eq!(
            parse_telegram_clarification_callback("clarify:abc123:0"),
            Some(("abc123".to_string(), 0))
        );

        // Rejects non-clarification or malformed callbacks
        assert_eq!(parse_telegram_clarification_callback("approve:tg.abc.def"), None);
        assert_eq!(parse_telegram_clarification_callback("cl::0"), None);
        assert_eq!(parse_telegram_clarification_callback("cl:abc:notanumber"), None);

        // Payload includes one row per option and stars recommended_index
        let payload = build_telegram_clarification_payload(
            "123456",
            "Jarvis",
            "Pick deployment target",
            Some("Staging is faster."),
            &["Deploy to Staging".to_string(), "Deploy to Prod".to_string()],
            Some(0),
            uuid_id,
            None,
        );
        let rows = payload["reply_markup"]["inline_keyboard"]
            .as_array()
            .expect("inline_keyboard array");
        assert_eq!(rows.len(), 2);
        assert!(rows[0][0]["text"].as_str().unwrap().starts_with("⭐ 1."));
        assert!(rows[0][0]["callback_data"].as_str().unwrap().len() <= 64);
        assert!(rows[1][0]["text"].as_str().unwrap().starts_with("2."));
    }
}
