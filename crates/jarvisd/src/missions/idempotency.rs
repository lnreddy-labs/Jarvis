//! Phase 2 Mission Idempotency & Payload Fingerprint Deduplication (`01-mission-schema.md` §4.1).

use crate::db::Database;
use anyhow::{anyhow, Result};
use chrono::Utc;
use jarvis_core::{CreateMissionRequest, InboxEventRequest, MissionRecord};
use ring::digest::{digest, SHA256};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static DEDUP_EVENT_RATE_LIMIT: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

fn dedup_event_rate_limit() -> &'static Mutex<HashMap<String, Instant>> {
    DEDUP_EVENT_RATE_LIMIT.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone)]
pub enum MissionIdempotencyOutcome {
    /// Fresh key — proceed to create the mission and record `(key, request_hash)`.
    New { key: String, request_hash: String },
    /// Exact replay with matching payload hash — return existing mission (`deduplicated: true`).
    Replay { mission: MissionRecord },
    /// Same key reused with a different payload — reject with conflict error.
    Conflict {
        key: String,
        existing_mission_id: String,
    },
}

/// Computes a lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = digest(&SHA256, bytes);
    let mut out = String::with_capacity(d.as_ref().len() * 2);
    for b in d.as_ref() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Computes the deterministic canonical payload fingerprint for `CreateMissionRequest`
/// (`01-mission-schema.md` §4.1: `goal`, `mode`, `owner_agent_id`, `source`, `source_ref`).
pub fn hash_mission_create_request(req: &CreateMissionRequest) -> String {
    let owner = req
        .owner_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("jarvis");
    let source = req.source.unwrap_or_default().as_str();
    let source_ref = req
        .source_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let canonical = json!({
        "goal": req.goal.trim(),
        "mode": req.mode.as_str(),
        "owner_agent_id": owner,
        "source": source,
        "source_ref": source_ref,
    });
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    sha256_hex(&bytes)
}

/// Derives an idempotency key for an incoming webhook/inbox event (`01-mission-schema.md` §4.1).
#[allow(dead_code)]
pub fn derive_inbox_idempotency_key(
    source: &str,
    req: &InboxEventRequest,
    delivery_header: Option<&str>,
) -> String {
    if let Some(explicit) = req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return explicit.to_string();
    }
    let clean_source = source.trim().to_ascii_lowercase();
    let delivery_id = delivery_header
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.metadata
                .get("delivery_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(did) = delivery_id {
        return format!("inbox:{clean_source}:{did}");
    }
    let ext = req
        .external_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("none");
    let ev_type = req
        .event_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("message")
        .to_ascii_lowercase();
    let payload = json!({
        "sender": req.sender,
        "message": req.message,
        "approval_id": req.approval_id,
        "clarification_id": req.clarification_id,
        "metadata": req.metadata,
    });
    let hash = sha256_hex(&serde_json::to_vec(&payload).unwrap_or_default());
    let short_hash = &hash[..16.min(hash.len())];
    format!("inbox:{clean_source}:{ext}:{ev_type}:{short_hash}")
}

/// Evaluates an incoming `CreateMissionRequest` + optional `Idempotency-Key` header against
/// `idempotency_records` (TTL-bound) and `missions.idempotency_key` (lifetime partial unique index).
pub fn check_mission_idempotency(
    db: &Database,
    req: &CreateMissionRequest,
    idempotency_header: Option<&str>,
) -> Result<Option<MissionIdempotencyOutcome>> {
    let effective_key = idempotency_header
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.idempotency_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string);

    let Some(key) = effective_key else {
        return Ok(None);
    };

    let request_hash = hash_mission_create_request(req);
    let now = Utc::now();

    // 1. Check active `idempotency_records` ledger first (carries request_hash for conflict detection)
    if let Some(rec) = db.get_idempotency_record(&key)? {
        if rec.expires_at > now && rec.resource_type == "mission" {
            if let Some(ref stored_hash) = rec.request_hash {
                if stored_hash != &request_hash {
                    return Ok(Some(MissionIdempotencyOutcome::Conflict {
                        key,
                        existing_mission_id: rec.resource_id,
                    }));
                }
            }
            if let Some(existing) = db.get_mission(&rec.resource_id)? {
                maybe_log_dedup_event(db, &key, &existing.id);
                return Ok(Some(MissionIdempotencyOutcome::Replay { mission: existing }));
            }
        }
    }

    // 2. Check lifetime `missions.idempotency_key` partial unique index (survives ledger TTL expiry)
    if let Some(existing) = db.find_mission_by_idempotency_key(&key)? {
        // Validate semantic payload match against persisted mission fields when no active ledger hash exists
        let existing_hash = hash_existing_mission(&existing);
        if existing_hash != request_hash {
            return Ok(Some(MissionIdempotencyOutcome::Conflict {
                key,
                existing_mission_id: existing.id,
            }));
        }
        maybe_log_dedup_event(db, &key, &existing.id);
        return Ok(Some(MissionIdempotencyOutcome::Replay { mission: existing }));
    }

    Ok(Some(MissionIdempotencyOutcome::New { key, request_hash }))
}

/// Persists a mission idempotency record in SQLite with the configured TTL.
pub fn record_mission_idempotency(
    db: &Database,
    key: &str,
    mission_id: &str,
    request_hash: &str,
    ttl_secs: u64,
) -> Result<()> {
    db.upsert_idempotency_record(
        key,
        "mission_create",
        "mission",
        mission_id,
        Some(request_hash),
        None,
        ttl_secs,
    )
}

/// Prunes expired `idempotency_records` rows cleanly.
pub fn prune_expired_idempotency(db: &Database) -> Result<usize> {
    db.prune_expired_idempotency_records()
}

/// Formats the canonical conflict error string so HTTP/API layers can map it cleanly to `409 Conflict`.
pub fn format_conflict_error(key: &str, existing_mission_id: &str) -> anyhow::Error {
    anyhow!(
        "idempotency_key_conflict: key `{key}` was already used for mission `{existing_mission_id}` with a different payload"
    )
}

fn hash_existing_mission(m: &MissionRecord) -> String {
    let source_ref = m
        .source_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let canonical = json!({
        "goal": m.goal.trim(),
        "mode": m.mode.as_str(),
        "owner_agent_id": m.owner_agent_id.trim(),
        "source": m.source.as_str(),
        "source_ref": source_ref,
    });
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    sha256_hex(&bytes)
}

/// Logs `mission_events(kind='idempotency_deduped')` at most once per 60s per key to avoid event bloat.
fn maybe_log_dedup_event(db: &Database, key: &str, mission_id: &str) {
    let should_log = {
        let mut guard = dedup_event_rate_limit()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        match guard.get(key) {
            Some(last) if now.duration_since(*last) < Duration::from_secs(60) => false,
            _ => {
                guard.insert(key.to_string(), now);
                true
            }
        }
    };
    if should_log {
        let _ = db.append_mission_event(
            mission_id,
            "idempotency_deduped",
            "system",
            None,
            None,
            None,
            None,
            &format!("Deduplicated repeat mission creation for idempotency key `{key}`"),
            json!({ "idempotency_key": key }),
        );
    }
}
