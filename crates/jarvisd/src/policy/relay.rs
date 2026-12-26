//! Phase 3B: Interactive Remote Approval Relays — Layer 2 Cryptographic Core.
//!
//! Provides pure Layer 2 policy/security primitives:
//! - Cryptographic HMAC-SHA256 signed single-use callback tokens (`ring::hmac` + `ring::rand::SystemRandom`)
//! - Compact Telegram `callback_data` tokens guaranteed to stay well under Telegram's 64-byte limit
//! - Paired Approve / Reject URL minting backed by SHA-256 `token_hash` rows in SQLite `approval_relay_tokens`
//! - Atomic single-use nonce consumption and constant-time webhook secret verification
//!
//! Outbound Slack/Telegram payload formatting, command parsing, and HTTP delivery live in Layer 6
//! (`crate::api::relay_transport`).

use crate::db::Database;
use crate::secrets::SecretStore;
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use ring::digest::{self, SHA256};
use ring::hmac::{self, Key, HMAC_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::fmt;

const COMPACT_TG_PREFIX: &str = "tg.";
const COMPACT_TG_DOMAIN: &[u8] = b"jarvis-relay-tg-v1|";
const SIGNED_URL_DOMAIN: &[u8] = b"jarvis-relay-url-v1|";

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

/// Generates a cryptographically random 32-byte ephemeral HMAC-SHA256 signing key
/// owned by a `PolicyEngine` instance (avoiding process-global `OnceLock` state).
pub fn generate_ephemeral_relay_secret() -> Vec<u8> {
    let mut buf = vec![0u8; 32];
    let rng = SystemRandom::new();
    rng.fill(&mut buf)
        .expect("SystemRandom failed generating ephemeral relay secret");
    buf
}

/// Resolves the HMAC-SHA256 signing secret from `SecretStore` using `env_name`
/// (default `"JARVIS_RELAY_SECRET"`), falling back to the caller-owned `fallback_secret`
/// (e.g. per-instance ephemeral key held by `DefaultPolicyEngine`) when unset. Never logs the secret.
pub fn resolve_relay_signing_secret(
    secrets: &SecretStore,
    env_name: &str,
    fallback_secret: &[u8],
) -> Vec<u8> {
    let trimmed = env_name.trim();
    if !trimmed.is_empty() {
        if let Some(secret) = secrets.get_non_placeholder(trimmed) {
            return secret.into_bytes();
        }
    }
    fallback_secret.to_vec()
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

#[cfg(test)]
mod tests {
    use super::*;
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
    fn ephemeral_relay_secret_is_instance_scoped_and_fallback_works() {
        let (dir, db) = make_temp_db();
        let db = std::sync::Arc::new(db);
        let secrets = SecretStore::new_in_memory(db, true);

        let key_a = generate_ephemeral_relay_secret();
        let key_b = generate_ephemeral_relay_secret();
        assert_eq!(key_a.len(), 32);
        assert_eq!(key_b.len(), 32);
        assert_ne!(key_a, key_b);

        // Falls back to instance-owned ephemeral secret when env key is unset
        assert_eq!(
            resolve_relay_signing_secret(&secrets, "JARVIS_RELAY_SECRET", &key_a),
            key_a
        );

        // Uses configured SecretStore value when present
        secrets
            .set_secret("JARVIS_RELAY_SECRET", "configured-secret-value", "custom", "test")
            .unwrap();
        assert_eq!(
            resolve_relay_signing_secret(&secrets, "JARVIS_RELAY_SECRET", &key_a),
            b"configured-secret-value".to_vec()
        );

        crate::redact::set_runtime_secrets(Vec::new());
        let _ = fs::remove_dir_all(&dir);
    }
}
