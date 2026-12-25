use crate::redact::{redact_json, redact_str, REDACTED};
use anyhow::{anyhow, Result};
use jarvis_core::{
    ContextZone, ContinuitySignal, UpdateContinuityMemoryRequest, UpsertContinuityMemory,
};
use serde_json::Value;

/// Normalized, secret-scrubbed signal ready for extraction and consolidation.
#[derive(Debug, Clone)]
pub struct NormalizedSignal {
    pub event_id: String,
    pub source_kind: String,
    pub agent_id: Option<String>,
    pub thread_id: Option<String>,
    pub run_id: Option<String>,
    pub mission_id: Option<String>,
    pub zone: ContextZone,
    pub scope: String,
    pub title: Option<String>,
    pub text: String,
    pub metadata: Value,
    pub occurred_at: chrono::DateTime<chrono::Utc>,
    #[allow(dead_code)]
    pub raw_had_secrets: bool,
    pub blocked_as_secret_only: bool,
}

const EXTRA_TOKEN_PREFIXES: &[(&str, usize)] = &[
    ("glpat-", 6),
    ("npm_", 8),
    ("sq0atp-", 6),
    ("sq0csp-", 6),
    ("EAAG", 8),
    ("eyJhbGci", 12),
];

const NATURAL_SECRET_PHRASES: &[&str] = &[
    "password is",
    "password:",
    "passwd is",
    "passwd:",
    "passcode is",
    "passcode:",
    "api key is",
    "api key:",
    "api_key is",
    "api_key:",
    "apikey is",
    "apikey:",
    "secret key is",
    "secret key:",
    "client secret is",
    "client secret:",
    "access token is",
    "access token:",
    "bearer token is",
    "bearer token:",
    "auth token is",
    "auth token:",
    "private key is",
    "private key:",
    "my secret is",
    "my token is",
];

const ENTERPRISE_PATH_HINTS: &[&str] = &[
    "corp",
    "enterprise",
    "company",
    "work",
    "client",
    "clients",
    "internal",
    "prod",
    "production",
    "org",
    "azure-devops",
    "jira",
    "confluence",
];

const PERSONAL_PATH_HINTS: &[&str] = &[
    "personal",
    "private",
    "homelab",
    "home-lab",
    "journal",
    "diary",
    "family",
    "hobby",
    "hobbies",
    "side-project",
    "sideprojects",
    "side-projects",
];

const GENERIC_DIR_NAMES: &[&str] = &[
    "users",
    "user",
    "home",
    "github",
    "git",
    "repos",
    "repo",
    "projects",
    "project",
    "work",
    "workspace",
    "workspaces",
    "code",
    "dev",
    "src",
    "tmp",
    "temp",
    "desktop",
    "documents",
    "downloads",
];

/// Infer the active `ContextZone` from working directory, explicit scope hint, and configured default.
pub fn infer_zone_from_context(
    working_directory: Option<&str>,
    scope: Option<&str>,
    default_zone: &str,
) -> ContextZone {
    if let Some(sc) = scope.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = sc.to_ascii_lowercase();
        if lower == "enterprise"
            || lower.starts_with("enterprise:")
            || lower.starts_with("work:")
            || lower.starts_with("corp:")
            || lower.starts_with("company:")
        {
            return ContextZone::Enterprise;
        }
        if lower == "personal"
            || lower.starts_with("personal:")
            || lower.starts_with("private:")
            || lower.starts_with("home:")
        {
            return ContextZone::Personal;
        }
    }

    if let Some(wd) = working_directory.map(str::trim).filter(|s| !s.is_empty()) {
        for seg in wd.split(['/', '\\']) {
            let clean = seg.trim().to_ascii_lowercase();
            if clean.is_empty() {
                continue;
            }
            if PERSONAL_PATH_HINTS.iter().any(|h| clean == *h) {
                return ContextZone::Personal;
            }
            if ENTERPRISE_PATH_HINTS.iter().any(|h| clean == *h) {
                return ContextZone::Enterprise;
            }
        }
    }

    ContextZone::from_str_loose(default_zone)
}

/// Extract a stable project/repo scope (`project:<slug>`) from working directory or metadata.
pub fn infer_scope_from_context(working_directory: Option<&str>, metadata: &Value) -> String {
    if let Some(s) = metadata
        .get("scope")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return s.to_string();
    }
    for key in ["project", "repo", "repository"] {
        if let Some(v) = metadata
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let slug = slugify_scope(v);
            if !slug.is_empty() {
                return format!("project:{slug}");
            }
        }
    }

    let wd = working_directory
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            metadata
                .get("working_directory")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    if let Some(dir) = wd {
        if let Some(last) = dir
            .split(['/', '\\'])
            .map(str::trim)
            .filter(|seg| !seg.is_empty() && !seg.ends_with(':'))
            .last()
        {
            let slug = slugify_scope(last);
            if !slug.is_empty() && !GENERIC_DIR_NAMES.iter().any(|g| *g == slug) {
                return format!("project:{slug}");
            }
        }
    }

    "global".to_string()
}

/// Sanitize arbitrary text by redacting runtime secrets, Bearer tokens, API key prefixes,
/// inline credential key-value pairs, PEM private key blocks, URI credentials, and natural-language
/// credential phrases (e.g. "my password is ...").
pub fn sanitize_text(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let step1 = redact_pem_blocks(input);
    let step2 = redact_str(&step1);
    let step3 = redact_extra_prefixed_tokens(&step2);
    let step4 = redact_uri_credentials(&step3);
    redact_natural_secret_phrases(&step4)
}

/// Returns true if the raw text contained any secret pattern that was redacted or blocked.
pub fn contains_secret_material(raw: &str) -> bool {
    if raw.is_empty() {
        return false;
    }
    let sanitized = sanitize_text(raw);
    sanitized != raw || raw.contains("PRIVATE KEY-----")
}

/// Returns true when the text carries no meaningful non-credential statement once secrets are scrubbed.
pub fn is_secret_only_text(raw: &str, sanitized: &str) -> bool {
    let had_secret = sanitized != raw
        || raw.to_ascii_uppercase().contains("PRIVATE KEY-----")
        || sanitized.contains(REDACTED);
    if !had_secret {
        return false;
    }
    if raw.to_ascii_uppercase().contains("PRIVATE KEY-----") {
        return true;
    }

    // Count remaining non-filler words after stripping `[REDACTED]` and credential label boilerplate.
    let without_marker = sanitized.replace(REDACTED, " ");
    let meaningful_words = without_marker
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(|w| w.trim().to_ascii_lowercase())
        .filter(|w| w.len() >= 2 && !is_secret_filler_word(w))
        .count();

    meaningful_words < 3
}

/// Sanitize and validate an incoming `UpsertContinuityMemory` payload before persistence.
/// Rejects attempts to store raw credentials/secrets with no non-secret content.
pub fn sanitize_memory_upsert(input: &mut UpsertContinuityMemory) -> Result<()> {
    let raw_title = input.title.clone();
    let raw_content = input.content.clone();

    let clean_title = sanitize_text(&raw_title);
    let clean_content = sanitize_text(&raw_content);

    let combined_raw = format!("{raw_title} {raw_content}");
    let combined_clean = format!("{clean_title} {clean_content}");
    if is_secret_only_text(&combined_raw, &combined_clean) {
        return Err(anyhow!(
            "refusing to store credential or secret value in continuity memory"
        ));
    }

    input.title = clean_title.trim().to_string();
    input.content = clean_content.trim().to_string();
    input.tags = input
        .tags
        .iter()
        .map(|t| sanitize_text(t))
        .filter(|t| !t.trim().is_empty() && !t.contains(REDACTED))
        .collect();
    if let Some(ref structured) = input.structured {
        input.structured = Some(redact_json(structured));
    }
    Ok(())
}

/// Sanitize and validate an incoming `UpdateContinuityMemoryRequest` patch.
pub fn sanitize_memory_patch(patch: &mut UpdateContinuityMemoryRequest) -> Result<()> {
    if let Some(ref raw_title) = patch.title {
        let clean = sanitize_text(raw_title);
        if is_secret_only_text(raw_title, &clean) {
            return Err(anyhow!(
                "refusing to store credential or secret value in continuity memory title"
            ));
        }
        patch.title = Some(clean.trim().to_string());
    }
    if let Some(ref raw_content) = patch.content {
        let clean = sanitize_text(raw_content);
        if is_secret_only_text(raw_content, &clean) {
            return Err(anyhow!(
                "refusing to store credential or secret value in continuity memory content"
            ));
        }
        patch.content = Some(clean.trim().to_string());
    }
    if let Some(ref tags) = patch.tags {
        patch.tags = Some(
            tags.iter()
                .map(|t| sanitize_text(t))
                .filter(|t| !t.trim().is_empty() && !t.contains(REDACTED))
                .collect(),
        );
    }
    Ok(())
}

/// Normalize, zone/scope-resolve, and secret-scrub an inbound `ContinuitySignal`.
pub fn normalize_signal(signal: ContinuitySignal, default_zone: &str) -> NormalizedSignal {
    let raw_title = signal.title.clone().unwrap_or_default();
    let raw_text = signal.text.clone();

    let clean_title = signal
        .title
        .as_deref()
        .map(sanitize_text)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let clean_text = sanitize_text(&raw_text).trim().to_string();
    let clean_metadata = redact_json(&signal.metadata);

    let raw_had_secrets = contains_secret_material(&raw_text)
        || (!raw_title.is_empty() && contains_secret_material(&raw_title));
    let blocked_as_secret_only = is_secret_only_text(&raw_text, &clean_text);

    let wd = clean_metadata
        .get("working_directory")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let scope = {
        let s = signal.scope.trim();
        if s.is_empty() || s.eq_ignore_ascii_case("global") {
            infer_scope_from_context(wd, &clean_metadata)
        } else {
            s.to_string()
        }
    };

    let zone = if signal.zone == ContextZone::Global {
        infer_zone_from_context(wd, Some(&scope), default_zone)
    } else {
        signal.zone
    };

    NormalizedSignal {
        event_id: signal.event_id.trim().to_string(),
        source_kind: signal.source_kind.trim().to_string(),
        agent_id: signal.agent_id,
        thread_id: signal.thread_id,
        run_id: signal.run_id,
        mission_id: signal.mission_id,
        zone,
        scope,
        title: clean_title,
        text: clean_text,
        metadata: clean_metadata,
        occurred_at: signal.occurred_at,
        raw_had_secrets,
        blocked_as_secret_only,
    }
}

pub fn slugify_scope(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

fn is_secret_filler_word(w: &str) -> bool {
    matches!(
        w,
        "my"
            | "the"
            | "this"
            | "that"
            | "is"
            | "are"
            | "was"
            | "to"
            | "of"
            | "for"
            | "use"
            | "using"
            | "save"
            | "store"
            | "remember"
            | "please"
            | "here"
            | "password"
            | "passwd"
            | "passcode"
            | "secret"
            | "secrets"
            | "token"
            | "tokens"
            | "bearer"
            | "api"
            | "key"
            | "keys"
            | "api_key"
            | "api-key"
            | "apikey"
            | "auth"
            | "authorization"
            | "credential"
            | "credentials"
            | "private"
            | "client"
            | "access"
            | "db"
            | "prod"
            | "production"
    )
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("-----BEGIN ") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start..];
        if let Some(end_marker) = after_start.find("-----END ") {
            let after_end = &after_start[end_marker..];
            if let Some(close_dashes) = after_end[9..].find("-----") {
                let block_end = end_marker + 9 + close_dashes + 5;
                out.push_str(REDACTED);
                rest = &after_start[block_end..];
                continue;
            }
        }
        // Unterminated PEM header: redact remainder of line/block conservatively
        out.push_str(REDACTED);
        return out;
    }
    out.push_str(rest);
    out
}

fn redact_extra_prefixed_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut prev: Option<char> = None;

    while i < bytes.len() {
        let boundary = prev.map_or(true, |c| !c.is_ascii_alphanumeric() && c != '_');
        if boundary {
            let rest = &input[i..];
            let mut matched_end: Option<usize> = None;
            for (prefix, min_suffix) in EXTRA_TOKEN_PREFIXES {
                if rest.starts_with(prefix) {
                    let mut end = i + prefix.len();
                    while end < bytes.len()
                        && (bytes[end].is_ascii_alphanumeric()
                            || matches!(bytes[end], b'.' | b'_' | b'-'))
                    {
                        end += 1;
                    }
                    if end - (i + prefix.len()) >= *min_suffix {
                        matched_end = Some(end);
                        break;
                    }
                }
            }
            if let Some(end) = matched_end {
                out.push_str(REDACTED);
                i = end;
                prev = Some(']');
                continue;
            }
        }
        let ch = input[i..].chars().next().expect("valid char boundary");
        out.push(ch);
        prev = Some(ch);
        i += ch.len_utf8();
    }

    out
}

fn redact_uri_credentials(input: &str) -> String {
    // Scrub `scheme://user:password@host` -> `scheme://user:[REDACTED]@host`
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let auth_start = scheme_pos + 3;
        out.push_str(&rest[..auth_start]);
        let after = &rest[auth_start..];
        // Find end of authority segment (first whitespace, `/`, `?`, `#`)
        let authority_end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')'))
            .unwrap_or(after.len());
        let authority = &after[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            let userinfo = &authority[..at_pos];
            if let Some(colon_pos) = userinfo.find(':') {
                let user = &userinfo[..colon_pos];
                let host = &authority[at_pos + 1..];
                out.push_str(user);
                out.push(':');
                out.push_str(REDACTED);
                out.push('@');
                out.push_str(host);
                rest = &after[authority_end..];
                continue;
            }
        }
        out.push_str(authority);
        rest = &after[authority_end..];
    }
    out.push_str(rest);
    out
}

fn redact_natural_secret_phrases(input: &str) -> String {
    let mut current = input.to_string();
    for phrase in NATURAL_SECRET_PHRASES {
        current = redact_after_phrase(&current, phrase);
    }
    current
}

fn redact_after_phrase(input: &str, phrase: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;

    while let Some(rel) = lower[cursor..].find(phrase) {
        let match_start = cursor + rel;
        let left_ok = match_start == 0
            || !input.as_bytes()[match_start - 1].is_ascii_alphanumeric();
        let after_phrase = match_start + phrase.len();
        if !left_ok {
            out.push_str(&input[cursor..after_phrase]);
            cursor = after_phrase;
            continue;
        }

        // Skip whitespace after phrase
        let bytes = input.as_bytes();
        let mut val_start = after_phrase;
        while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
            val_start += 1;
        }

        if val_start >= bytes.len() || bytes[val_start] == b'\n' || bytes[val_start] == b'\r' {
            out.push_str(&input[cursor..val_start]);
            cursor = val_start;
            continue;
        }

        if input[val_start..].starts_with(REDACTED) {
            let end = val_start + REDACTED.len();
            out.push_str(&input[cursor..end]);
            cursor = end;
            continue;
        }

        // Handle quoted value or single non-whitespace token
        let quote = if matches!(bytes[val_start], b'"' | b'\'' | b'`') {
            Some(bytes[val_start])
        } else {
            None
        };

        let val_end = if let Some(q) = quote {
            let mut j = val_start + 1;
            while j < bytes.len() && bytes[j] != q && bytes[j] != b'\n' && bytes[j] != b'\r' {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == q {
                j + 1
            } else {
                j
            }
        } else {
            let mut j = val_start;
            for ch in input[val_start..].chars() {
                if ch.is_whitespace() || matches!(ch, ',' | ';' | ')' | ']' | '}') {
                    break;
                }
                j += ch.len_utf8();
            }
            // Strip trailing period if sentence ended
            while j > val_start && bytes[j - 1] == b'.' {
                j -= 1;
            }
            j
        };

        if val_end > val_start {
            out.push_str(&input[cursor..val_start]);
            if let Some(q) = quote {
                out.push(q as char);
                out.push_str(REDACTED);
                out.push(q as char);
            } else {
                out.push_str(REDACTED);
            }
            cursor = val_end;
        } else {
            out.push_str(&input[cursor..after_phrase]);
            cursor = after_phrase;
        }
    }

    out.push_str(&input[cursor..]);
    out
}
