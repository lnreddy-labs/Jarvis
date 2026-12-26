use serde_json::{Map, Value};
use std::collections::HashSet;
#[cfg(not(test))]
use std::sync::OnceLock;
use std::sync::{Arc, RwLock};

pub const REDACTED: &str = "[REDACTED]";

/// Scoped exact-value + pattern secret redactor.
///
/// Holds an isolated, longest-first list of runtime secret values behind `Arc<RwLock<Vec<String>>>`.
/// Module-level [`redact_str`] / [`redact_json`] / [`set_runtime_secrets`] delegate to a shared
/// process-wide `SecretRedactor` in production and to a `thread_local!` `SecretRedactor` under
/// `#[cfg(test)]` so parallel Rust unit tests never bleed runtime secrets across threads.
#[derive(Debug, Default, Clone)]
pub struct SecretRedactor {
    secrets: Arc<RwLock<Vec<String>>>,
}

impl SecretRedactor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the exact-value secret list used by this redactor.
    /// Strings shorter than 6 characters or equal to `[REDACTED]` are ignored to avoid false positives.
    /// Values are deduplicated and sorted longest-first so longer tokens/URLs match before substrings.
    pub fn set_secrets(&self, secrets: Vec<String>) {
        let mut seen = HashSet::new();
        let mut cleaned: Vec<String> = secrets
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| s.chars().count() >= 6 && s != REDACTED)
            .filter(|s| seen.insert(s.clone()))
            .collect();
        cleaned.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

        if let Ok(mut guard) = self.secrets.write() {
            *guard = cleaned;
        }
    }

    fn redact_registered_secrets(&self, input: &str) -> String {
        let Ok(guard) = self.secrets.read() else {
            return input.to_string();
        };
        if guard.is_empty() {
            return input.to_string();
        }
        let mut out = input.to_string();
        for secret in guard.iter() {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), REDACTED);
            }
        }
        out
    }

    /// Recursively redacts sensitive keys, registered exact secrets, and inline secret patterns across a JSON value.
    pub fn redact_json(&self, value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut out = Map::with_capacity(map.len());
                for (k, v) in map {
                    if is_sensitive_key(k) {
                        out.insert(k.clone(), Value::String(REDACTED.to_string()));
                    } else {
                        out.insert(k.clone(), self.redact_json(v));
                    }
                }
                Value::Object(out)
            }
            Value::Array(items) => {
                Value::Array(items.iter().map(|v| self.redact_json(v)).collect())
            }
            Value::String(s) => Value::String(self.redact_str(s)),
            other => other.clone(),
        }
    }

    /// Redacts exact registered secrets as well as inline secret patterns
    /// (PEM private keys, Bearer/Basic auth, well-known API key prefixes, Telegram bot tokens,
    /// and inline sensitive `key=value` / `"key": "value"` / `header: value` pairs).
    pub fn redact_str(&self, input: &str) -> String {
        if input.is_empty() {
            return String::new();
        }
        let step0 = self.redact_registered_secrets(input);
        let step1 = redact_pem_private_keys(&step0);
        let step2 = redact_bearer_tokens(&step1);
        let step3 = redact_prefixed_tokens(&step2);
        let step4 = redact_telegram_tokens(&step3);
        redact_inline_kv_pairs(&step4)
    }
}

#[cfg(not(test))]
static RUNTIME_SECRETS: OnceLock<SecretRedactor> = OnceLock::new();

#[cfg(not(test))]
fn default_redactor() -> &'static SecretRedactor {
    RUNTIME_SECRETS.get_or_init(SecretRedactor::new)
}

#[cfg(test)]
thread_local! {
    static TEST_RUNTIME_SECRETS: SecretRedactor = SecretRedactor::new();
}

/// Updates the runtime exact-value secret registry used by `redact_str` and `redact_json`.
/// Strings shorter than 6 characters or equal to `[REDACTED]` are ignored to avoid false positives.
/// Values are deduplicated and sorted longest-first so longer tokens/URLs match before substrings.
///
/// Under `#[cfg(test)]`, updates are isolated to the calling thread so parallel tests never interfere.
pub fn set_runtime_secrets(secrets: Vec<String>) {
    #[cfg(not(test))]
    {
        default_redactor().set_secrets(secrets);
    }
    #[cfg(test)]
    {
        TEST_RUNTIME_SECRETS.with(|r| r.set_secrets(secrets));
    }
}

const SENSITIVE_KEY_TERMS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "api-key",
    "apikey",
    "authorization",
    "cookie",
    "set-cookie",
    "private_key",
    "private-key",
    "client_secret",
    "client-secret",
    "access_key",
    "access-key",
    "webhook_url",
    "webhook-url",
    "credential",
];

const INLINE_KV_SENSITIVE_TERMS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "api-key",
    "apikey",
    "authorization",
    "cookie",
    "set-cookie",
    "private_key",
    "private-key",
    "client_secret",
    "client-secret",
    "access_key",
    "access-key",
    "webhook_url",
    "webhook-url",
    "credential",
];

const SENSITIVE_HEADER_NAMES: &[&str] = &[
    "api-key",
    "api_key",
    "apikey",
    "x-api-key",
    "x-goog-api-key",
    "x-auth-token",
    "x-access-token",
    "x-api-token",
    "x-secret-key",
    "x-client-secret",
    "x-webhook-secret",
    "x-csrf-token",
    "x-xsrf-token",
    "authorization",
    "proxy-authorization",
];

/// Well-known secret token prefixes paired with a minimum suffix length to avoid
/// false positives on short unrelated fragments.
const KNOWN_TOKEN_PREFIXES: &[(&str, usize)] = &[
    ("github_pat_", 4),
    ("ghp_", 4),
    ("gho_", 4),
    ("glpat-", 4),
    ("AIza", 6),
    ("xoxb-", 4),
    ("xoxp-", 4),
    ("xapp-", 4),
    ("xoxe-", 4),
    ("npm_", 6),
    ("AKIA", 6),
    ("sk-", 6),
];

/// Non-secret LLM token-count telemetry keys that contain the substring `"token"`
/// (e.g. `max_tokens`, `total_tokens`, `input_tokens`, `token_count`) and must not
/// be overwritten with `"[REDACTED]"` in structured JSON telemetry payloads.
fn is_llm_token_metric_key(lower: &str) -> bool {
    lower == "tokens"
        || lower.ends_with("_tokens")
        || lower.ends_with("-tokens")
        || matches!(
            lower,
            "token_count" | "token_limit" | "token_budget" | "tokens_used" | "tokens_remaining"
        )
}

/// Returns `true` if a JSON object key name contains any sensitive credential term.
pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if is_llm_token_metric_key(&lower) {
        return false;
    }
    SENSITIVE_KEY_TERMS.iter().any(|term| lower.contains(term))
}

/// Recursively redacts sensitive keys and inline secret patterns across a JSON value.
pub fn redact_json(value: &Value) -> Value {
    #[cfg(not(test))]
    {
        default_redactor().redact_json(value)
    }
    #[cfg(test)]
    {
        TEST_RUNTIME_SECRETS.with(|r| r.redact_json(value))
    }
}

/// Redacts exact registered runtime secrets as well as inline secret patterns
/// (PEM private keys, Bearer/Basic auth, well-known API key prefixes, Telegram bot tokens,
/// and inline sensitive `key=value` / `"key": "value"` / `header: value` pairs).
pub fn redact_str(input: &str) -> String {
    #[cfg(not(test))]
    {
        default_redactor().redact_str(input)
    }
    #[cfg(test)]
    {
        TEST_RUNTIME_SECRETS.with(|r| r.redact_str(input))
    }
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn is_telegram_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn is_bearer_value_char(b: u8) -> bool {
    b.is_ascii_graphic()
        && !matches!(
            b,
            b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'<' | b'>'
        )
}

fn is_word_boundary_before(prev: Option<char>) -> bool {
    prev.map_or(true, |c| !c.is_ascii_alphanumeric() && c != '_')
}

fn is_sensitive_inline_kv_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    for term in INLINE_KV_SENSITIVE_TERMS {
        if lower == *term {
            return true;
        }
        if lower.len() > term.len() && lower.ends_with(term) {
            let sep = lower.as_bytes()[lower.len() - term.len() - 1];
            if sep == b'_' || sep == b'-' {
                return true;
            }
        }
    }
    false
}

fn is_sensitive_header_name(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if SENSITIVE_HEADER_NAMES.contains(&lower.as_str()) {
        return true;
    }
    lower.starts_with("x-")
        && (lower.ends_with("-api-key")
            || lower.ends_with("-token")
            || lower.ends_with("-secret"))
}

fn redact_pem_private_keys(input: &str) -> String {
    const BEGIN_PREFIX: &str = "-----BEGIN ";
    const END_PREFIX: &str = "-----END ";
    const DASHES: &str = "-----";

    if !input.contains(BEGIN_PREFIX) {
        return input.to_string();
    }

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if input[i..].starts_with(BEGIN_PREFIX) {
            let label_start = i + BEGIN_PREFIX.len();
            let max_label_end = (label_start + 64).min(bytes.len());
            let mut label_end: Option<usize> = None;
            let mut cursor = label_start;
            while cursor < max_label_end {
                let b = bytes[cursor];
                if b == b'\n' || b == b'\r' {
                    break;
                }
                if input[cursor..].starts_with(DASHES) {
                    label_end = Some(cursor);
                    break;
                }
                cursor += 1;
            }

            if let Some(l_end) = label_end {
                let label = &input[label_start..l_end];
                if label.to_ascii_lowercase().contains("private key") {
                    let after_begin = l_end + DASHES.len();
                    let mut search_pos = after_begin;
                    let mut block_end: Option<usize> = None;

                    while let Some(rel_end) = input[search_pos..].find(END_PREFIX) {
                        let end_start = search_pos + rel_end;
                        let end_label_start = end_start + END_PREFIX.len();
                        let end_max = (end_label_start + 64).min(bytes.len());
                        let mut end_cursor = end_label_start;
                        let mut end_label_close: Option<usize> = None;
                        while end_cursor < end_max {
                            let b = bytes[end_cursor];
                            if b == b'\n' || b == b'\r' {
                                break;
                            }
                            if input[end_cursor..].starts_with(DASHES) {
                                end_label_close = Some(end_cursor);
                                break;
                            }
                            end_cursor += 1;
                        }
                        if let Some(e_close) = end_label_close {
                            let end_label = &input[end_label_start..e_close];
                            if end_label.to_ascii_lowercase().contains("private key") {
                                block_end = Some(e_close + DASHES.len());
                                break;
                            }
                        }
                        search_pos = end_label_start;
                    }

                    let final_end = match block_end {
                        Some(end) => end,
                        None => {
                            // Truncated PEM private key block without closing footer:
                            // consume base64/escaped-newline body until quote or blank line.
                            let mut pos = after_begin;
                            while pos < bytes.len() {
                                if input[pos..].starts_with("\n\n")
                                    || input[pos..].starts_with("\r\n\r\n")
                                {
                                    break;
                                }
                                if bytes[pos] == b'\\'
                                    && pos + 1 < bytes.len()
                                    && matches!(bytes[pos + 1], b'n' | b'r')
                                {
                                    pos += 2;
                                    continue;
                                }
                                let b = bytes[pos];
                                if b.is_ascii_alphanumeric()
                                    || matches!(b, b'+' | b'/' | b'=' | b'\n' | b'\r' | b' ' | b'\t')
                                {
                                    pos += 1;
                                } else {
                                    break;
                                }
                            }
                            pos
                        }
                    };

                    out.push_str(REDACTED);
                    i = final_end;
                    continue;
                }
            }
        }

        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn redact_telegram_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut prev: Option<char> = None;

    while i < bytes.len() {
        // Case A: `bot<digits>:<token>` (e.g. `https://api.telegram.org/bot12345678:AAH.../sendMessage`)
        if is_word_boundary_before(prev)
            && i + 3 < bytes.len()
            && bytes[i..i + 3].eq_ignore_ascii_case(b"bot")
        {
            let d_start = i + 3;
            let mut d_end = d_start;
            while d_end < bytes.len() && bytes[d_end].is_ascii_digit() {
                d_end += 1;
            }
            let digit_len = d_end - d_start;
            if (6..=15).contains(&digit_len) && d_end < bytes.len() && bytes[d_end] == b':' {
                let t_start = d_end + 1;
                let mut t_end = t_start;
                while t_end < bytes.len() && is_telegram_token_char(bytes[t_end]) {
                    t_end += 1;
                }
                if t_end - t_start >= 15 {
                    out.push_str(REDACTED);
                    i = t_end;
                    prev = Some(']');
                    continue;
                }
            }
        }

        // Case B: standalone `<8-12 digits>:AA<alnum_- 28+>` (total 30+ chars after `:`)
        if is_word_boundary_before(prev) && prev != Some(':') && bytes[i].is_ascii_digit() {
            let mut d_end = i;
            while d_end < bytes.len() && bytes[d_end].is_ascii_digit() {
                d_end += 1;
            }
            let digit_len = d_end - i;
            if (8..=12).contains(&digit_len)
                && d_end + 3 <= bytes.len()
                && &bytes[d_end..d_end + 3] == b":AA"
            {
                let t_start = d_end + 3;
                let mut t_end = t_start;
                while t_end < bytes.len() && is_telegram_token_char(bytes[t_end]) {
                    t_end += 1;
                }
                if t_end - t_start >= 28 {
                    out.push_str(REDACTED);
                    i = t_end;
                    prev = Some(']');
                    continue;
                }
            }
        }

        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        out.push(ch);
        prev = Some(ch);
        i += ch.len_utf8();
    }

    out
}

fn redact_bearer_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut prev: Option<char> = None;

    while i < bytes.len() {
        if is_word_boundary_before(prev)
            && i + 6 < bytes.len()
            && bytes[i..i + 6].eq_ignore_ascii_case(b"bearer")
        {
            let mut ws_end = i + 6;
            while ws_end < bytes.len() && matches!(bytes[ws_end], b' ' | b'\t') {
                ws_end += 1;
            }
            if ws_end > i + 6 && ws_end < bytes.len() {
                if input[ws_end..].starts_with(REDACTED) {
                    let end = ws_end + REDACTED.len();
                    out.push_str(&input[i..end]);
                    i = end;
                    prev = Some(']');
                    continue;
                }
                let mut val_end = ws_end;
                while val_end < bytes.len() && is_bearer_value_char(bytes[val_end]) {
                    val_end += 1;
                }
                if val_end > ws_end {
                    out.push_str(&input[i..ws_end]);
                    out.push_str(REDACTED);
                    i = val_end;
                    prev = Some(']');
                    continue;
                }
            }
        }

        let ch = input[i..].chars().next().expect("valid char boundary");
        out.push(ch);
        prev = Some(ch);
        i += ch.len_utf8();
    }

    out
}

fn redact_prefixed_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut prev: Option<char> = None;

    while i < bytes.len() {
        if is_word_boundary_before(prev) {
            let rest = &input[i..];
            let mut matched_end: Option<usize> = None;
            for (prefix, min_suffix_len) in KNOWN_TOKEN_PREFIXES {
                if rest.starts_with(prefix) {
                    let mut end = i + prefix.len();
                    while end < bytes.len() && is_token_char(bytes[end]) {
                        end += 1;
                    }
                    if end - (i + prefix.len()) >= *min_suffix_len {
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

const AUTH_SCHEMES: &[&str] = &["bearer", "basic", "token", "apikey", "digest", "negotiate"];

fn match_auth_scheme_prefix(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut end = start;
    while end < bytes.len() && (bytes[end].is_ascii_alphabetic() || bytes[end] == b'-') {
        end += 1;
    }
    if end == start {
        return None;
    }
    let word = &input[start..end];
    if !AUTH_SCHEMES.iter().any(|s| word.eq_ignore_ascii_case(s)) {
        return None;
    }
    let mut ws_end = end;
    while ws_end < bytes.len() && matches!(bytes[ws_end], b' ' | b'\t') {
        ws_end += 1;
    }
    if ws_end > end && ws_end < bytes.len() {
        Some(ws_end)
    } else {
        None
    }
}

fn redact_inline_kv_pairs(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut prev: Option<char> = None;

    while i < bytes.len() {
        // Case 1: Embedded JSON-like `"sensitive_key": "value"`
        if bytes[i] == b'"' {
            if let Some((prefix_end, close_quote)) = match_quoted_kv(input, i) {
                out.push_str(&input[i..prefix_end]);
                out.push_str(REDACTED);
                out.push('"');
                i = close_quote + 1;
                prev = Some('"');
                continue;
            }
        }

        // Case 2 & 3: Unquoted key followed by `=` (sensitive inline KV) or `:` (sensitive HTTP header)
        if is_word_boundary_before(prev)
            && prev != Some('-')
            && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_')
        {
            let mut key_end = i;
            while key_end < bytes.len()
                && (bytes[key_end].is_ascii_alphanumeric()
                    || bytes[key_end] == b'_'
                    || bytes[key_end] == b'-')
            {
                key_end += 1;
            }

            let key = &input[i..key_end];
            let mut sep_pos = key_end;
            while sep_pos < bytes.len() && matches!(bytes[sep_pos], b' ' | b'\t') {
                sep_pos += 1;
            }

            if sep_pos < bytes.len() && bytes[sep_pos] == b'=' && is_sensitive_inline_kv_key(key) {
                let mut val_start = sep_pos + 1;
                while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
                    val_start += 1;
                }

                if val_start < bytes.len() {
                    if input[val_start..].starts_with(REDACTED) {
                        let end = val_start + REDACTED.len();
                        out.push_str(&input[i..end]);
                        i = end;
                        prev = Some(']');
                        continue;
                    }

                    if bytes[val_start] == b'"' || bytes[val_start] == b'\'' {
                        let quote = bytes[val_start];
                        if let Some(close_q) = find_closing_quote(input, val_start + 1, quote) {
                            out.push_str(&input[i..val_start + 1]);
                            out.push_str(REDACTED);
                            out.push(quote as char);
                            i = close_q + 1;
                            prev = Some(quote as char);
                            continue;
                        }
                    } else {
                        let val_end = scan_unquoted_kv_value(input, val_start);
                        if val_end > val_start {
                            out.push_str(&input[i..val_start]);
                            out.push_str(REDACTED);
                            i = val_end;
                            prev = Some(']');
                            continue;
                        }
                    }
                }
            } else if sep_pos < bytes.len()
                && bytes[sep_pos] == b':'
                && is_sensitive_header_name(key)
            {
                let mut val_start = sep_pos + 1;
                while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
                    val_start += 1;
                }

                if val_start < bytes.len() {
                    // For `Authorization:` / `Proxy-Authorization:`, preserve scheme prefix
                    // (e.g. `Authorization: Basic [REDACTED]`, `Authorization: Bearer [REDACTED]`).
                    if key.eq_ignore_ascii_case("authorization")
                        || key.eq_ignore_ascii_case("proxy-authorization")
                    {
                        if let Some(cred_start) = match_auth_scheme_prefix(input, val_start) {
                            if input[cred_start..].starts_with(REDACTED) {
                                let end = cred_start + REDACTED.len();
                                out.push_str(&input[i..end]);
                                i = end;
                                prev = Some(']');
                                continue;
                            }
                            let cred_end = scan_unquoted_kv_value(input, cred_start);
                            if cred_end > cred_start {
                                out.push_str(&input[i..cred_start]);
                                out.push_str(REDACTED);
                                i = cred_end;
                                prev = Some(']');
                                continue;
                            }
                        }
                    }

                    if input[val_start..].starts_with(REDACTED) {
                        let end = val_start + REDACTED.len();
                        out.push_str(&input[i..end]);
                        i = end;
                        prev = Some(']');
                        continue;
                    }

                    if bytes[val_start] == b'"' || bytes[val_start] == b'\'' {
                        let quote = bytes[val_start];
                        if let Some(close_q) = find_closing_quote(input, val_start + 1, quote) {
                            out.push_str(&input[i..val_start + 1]);
                            out.push_str(REDACTED);
                            out.push(quote as char);
                            i = close_q + 1;
                            prev = Some(quote as char);
                            continue;
                        }
                    } else {
                        let val_end = scan_unquoted_kv_value(input, val_start);
                        if val_end > val_start {
                            out.push_str(&input[i..val_start]);
                            out.push_str(REDACTED);
                            i = val_end;
                            prev = Some(']');
                            continue;
                        }
                    }
                }
            }
        }

        let ch = input[i..].chars().next().expect("valid char boundary");
        out.push(ch);
        prev = Some(ch);
        i += ch.len_utf8();
    }

    out
}

/// Attempts to match a quoted JSON-style `"sensitive_key": "value"` starting at `start` (which points to `"`).
/// Returns `Some((value_content_start, closing_quote_index))` if matched and non-empty.
fn match_quoted_kv(input: &str, start: usize) -> Option<(usize, usize)> {
    let bytes = input.as_bytes();
    let mut k = start + 1;
    while k < bytes.len()
        && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_' || bytes[k] == b'-')
    {
        k += 1;
    }
    if k == start + 1 || k >= bytes.len() || bytes[k] != b'"' {
        return None;
    }
    let key = &input[start + 1..k];
    if !is_sensitive_key(key) {
        return None;
    }

    let mut pos = k + 1;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= bytes.len() || bytes[pos] != b':' {
        return None;
    }
    pos += 1;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= bytes.len() || bytes[pos] != b'"' {
        return None;
    }

    let val_content_start = pos + 1;
    let close_quote = find_closing_quote(input, val_content_start, b'"')?;
    if close_quote == val_content_start {
        return None;
    }
    Some((val_content_start, close_quote))
}

fn find_closing_quote(input: &str, start: usize, quote: u8) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut j = start;
    while j < bytes.len() {
        let b = bytes[j];
        if b == b'\n' || b == b'\r' {
            return None;
        }
        if b == b'\\' {
            j += 1;
            if let Some(escaped) = input[j..].chars().next() {
                j += escaped.len_utf8();
            }
            continue;
        }
        if b == quote {
            return Some(j);
        }
        let ch = input[j..].chars().next()?;
        j += ch.len_utf8();
    }
    None
}

fn scan_unquoted_kv_value(input: &str, start: usize) -> usize {
    let mut j = start;
    for ch in input[start..].chars() {
        if ch.is_whitespace()
            || matches!(
                ch,
                '&' | ';' | ',' | ')' | ']' | '}' | '"' | '\'' | '<' | '>'
            )
        {
            break;
        }
        j += ch.len_utf8();
    }
    j
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_nested_json_keys_and_arrays() {
        let input = json!({
            "user": "alice",
            "password": "super-secret-password",
            "api_key": "raw-key",
            "apikey": "raw-key-2",
            "Authorization": "Bearer abc123",
            "Set-Cookie": "sid=xyz",
            "webhook_url": "https://prod.logic.azure.com/workflows/secret",
            "nested": {
                "client_secret": "cs_123",
                "private_key": "-----BEGIN KEY-----",
                "access_key": "ak_999",
                "credential_id": "cred_1",
                "passwd": "p",
                "auth_token": "tok_1",
                "safe_field": "hello world",
                "count": 42
            },
            "items": [
                { "cookie": "session=abc", "label": "ok" },
                "inline token=should_hide and Bearer my.jwt.token"
            ]
        });

        let redacted = redact_json(&input);
        assert_eq!(redacted["user"], "alice");
        assert_eq!(redacted["password"], "[REDACTED]");
        assert_eq!(redacted["api_key"], "[REDACTED]");
        assert_eq!(redacted["apikey"], "[REDACTED]");
        assert_eq!(redacted["Authorization"], "[REDACTED]");
        assert_eq!(redacted["Set-Cookie"], "[REDACTED]");
        assert_eq!(redacted["webhook_url"], "[REDACTED]");
        assert_eq!(redacted["nested"]["client_secret"], "[REDACTED]");
        assert_eq!(redacted["nested"]["private_key"], "[REDACTED]");
        assert_eq!(redacted["nested"]["access_key"], "[REDACTED]");
        assert_eq!(redacted["nested"]["credential_id"], "[REDACTED]");
        assert_eq!(redacted["nested"]["passwd"], "[REDACTED]");
        assert_eq!(redacted["nested"]["auth_token"], "[REDACTED]");
        assert_eq!(redacted["nested"]["safe_field"], "hello world");
        assert_eq!(redacted["nested"]["count"], 42);
        assert_eq!(redacted["items"][0]["cookie"], "[REDACTED]");
        assert_eq!(redacted["items"][0]["label"], "ok");
        assert_eq!(
            redacted["items"][1],
            "inline token=[REDACTED] and Bearer [REDACTED]"
        );
    }

    #[test]
    fn redacts_bearer_tokens_and_is_idempotent() {
        let raw = "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload_123.sig-456";
        let once = redact_str(raw);
        assert_eq!(once, "Authorization: Bearer [REDACTED]");
        assert_eq!(redact_str(&once), once);

        let lower = "header bearer my_secret_token_99, next=ok";
        assert_eq!(redact_str(lower), "header bearer [REDACTED], next=ok");
    }

    #[test]
    fn redacts_well_known_provider_token_prefixes() {
        let samples = [
            "ghp_1234567890abcdef123456",
            "gho_abcdef1234567890",
            "github_pat_11ABCDEF_xyz123456",
            "AIzaSyDummyGeminiKey1234567890",
            "sk-proj-abc1234567890xyz",
            "sk-ant-api03-abcdef123456",
            "xoxb-123456-789012-abcdef",
            "xoxp-123456-789012-fedcba",
            "AKIAIOSFODNN7EXAMPLE",
        ];

        for sample in samples {
            let line = format!("Found key {sample} in output");
            assert_eq!(
                redact_str(&line),
                "Found key [REDACTED] in output",
                "failed to redact {sample}"
            );
        }
    }

    #[test]
    fn redacts_inline_key_value_pairs_and_query_params() {
        assert_eq!(
            redact_str("https://api.example.com/v1/data?api_key=abc12345&limit=10"),
            "https://api.example.com/v1/data?api_key=[REDACTED]&limit=10"
        );
        assert_eq!(
            redact_str("connect with password=\"my secret pass\" and secret=xyz_99"),
            "connect with password=\"[REDACTED]\" and secret=[REDACTED]"
        );
        assert_eq!(
            redact_str("env: GITHUB_TOKEN=gh_custom_val; db_password=hunter2"),
            "env: GITHUB_TOKEN=[REDACTED]; db_password=[REDACTED]"
        );
        assert_eq!(
            redact_str("payload: {\"api_key\": \"top_secret_value\", \"name\": \"jarvis\"}"),
            "payload: {\"api_key\": \"[REDACTED]\", \"name\": \"jarvis\"}"
        );
    }

    #[test]
    fn preserves_normal_text_urls_unicode_and_avoids_false_positives() {
        let safe_cases = [
            "Jarvis completed 3 tasks in 1.2s.",
            "https://github.com/org/repo/pull/42?tab=files&w=1",
            "Working on task-1234567890 and desk-layout-v2",
            "cupbearer brought tea to the table",
            "max_tokens=4096 token_count=128",
            "Invalid token: please refresh the page",
            "🚀 Build succeeded for café-service on branch main",
        ];

        for text in safe_cases {
            assert_eq!(
                redact_str(text),
                text,
                "unexpected redaction on safe text: {text}"
            );
        }

        assert_eq!(
            redact_str("🚀 Deploy failed for café: Bearer secret_tok_99"),
            "🚀 Deploy failed for café: Bearer [REDACTED]"
        );
    }

    #[test]
    fn dynamic_runtime_secrets_exact_redaction_and_length_filter() {
        set_runtime_secrets(vec![
            "short".to_string(), // < 6 chars, ignored
            "my-custom-webhook-token-xyz".to_string(),
            "https://hooks.internal.example.com/trigger/abc123def456".to_string(),
            "abc123def456".to_string(), // substring of URL above; longest-first ensures whole URL is scrubbed
        ]);

        let raw = "Posting to https://hooks.internal.example.com/trigger/abc123def456 with my-custom-webhook-token-xyz and short word";
        let scrubbed = redact_str(raw);
        assert_eq!(
            scrubbed,
            "Posting to [REDACTED] with [REDACTED] and short word"
        );
        // Idempotent on second pass
        assert_eq!(redact_str(&scrubbed), scrubbed);

        // Also scrubs inside redact_json
        let val = json!({
            "message": "Webhook failed at https://hooks.internal.example.com/trigger/abc123def456",
            "safe": "short"
        });
        let rval = redact_json(&val);
        assert_eq!(rval["message"], "Webhook failed at [REDACTED]");
        assert_eq!(rval["safe"], "short");

        // Clean up thread-local state
        set_runtime_secrets(Vec::new());
    }

    #[test]
    fn scoped_secret_redactor_and_thread_local_test_isolation() {
        let r1 = SecretRedactor::new();
        let r2 = SecretRedactor::new();
        r1.set_secrets(vec!["alpha-scoped-secret-111".to_string()]);
        r2.set_secrets(vec!["beta-scoped-secret-222".to_string()]);

        let sample = "vals: alpha-scoped-secret-111 and beta-scoped-secret-222";
        assert_eq!(
            r1.redact_str(sample),
            "vals: [REDACTED] and beta-scoped-secret-222"
        );
        assert_eq!(
            r2.redact_str(sample),
            "vals: alpha-scoped-secret-111 and [REDACTED]"
        );

        let j = json!({ "note": sample });
        assert_eq!(
            r1.redact_json(&j)["note"],
            "vals: [REDACTED] and beta-scoped-secret-222"
        );
        assert_eq!(
            r2.redact_json(&j)["note"],
            "vals: alpha-scoped-secret-111 and [REDACTED]"
        );

        // Thread-local isolation for set_runtime_secrets under #[cfg(test)]
        set_runtime_secrets(vec!["main-thread-only-secret-999".to_string()]);
        assert_eq!(
            redact_str("saw main-thread-only-secret-999"),
            "saw [REDACTED]"
        );

        let handle = std::thread::spawn(|| {
            // Must NOT see the parent thread's runtime secret
            assert_eq!(
                redact_str("saw main-thread-only-secret-999"),
                "saw main-thread-only-secret-999"
            );
            set_runtime_secrets(vec!["child-thread-only-secret-888".to_string()]);
            assert_eq!(
                redact_str("saw child-thread-only-secret-888"),
                "saw [REDACTED]"
            );
        });
        handle.join().expect("child thread joined");

        // Parent thread still has its own secret and does NOT see child's secret
        assert_eq!(
            redact_str("saw main-thread-only-secret-999 and child-thread-only-secret-888"),
            "saw [REDACTED] and child-thread-only-secret-888"
        );
        set_runtime_secrets(Vec::new());
    }

    #[test]
    fn preserves_llm_token_telemetry_fields_in_json_while_redacting_auth_tokens() {
        let payload = json!({
            "budget": {
                "max_tokens": 500_000,
                "max_tool_calls": 60,
                "token_limit": 128_000
            },
            "usage": {
                "total_tokens": 2_500,
                "input_tokens": 2_100,
                "output_tokens": 400,
                "cache_read_tokens": 120,
                "reasoning_tokens": 42,
                "token_count": 2_500
            },
            "auth_token": "tok_secret_123",
            "api_token": "tok_secret_456",
            "token": "tok_secret_789"
        });

        let scrubbed = redact_json(&payload);
        assert_eq!(scrubbed["budget"]["max_tokens"], 500_000);
        assert_eq!(scrubbed["budget"]["token_limit"], 128_000);
        assert_eq!(scrubbed["usage"]["total_tokens"], 2_500);
        assert_eq!(scrubbed["usage"]["input_tokens"], 2_100);
        assert_eq!(scrubbed["usage"]["output_tokens"], 400);
        assert_eq!(scrubbed["usage"]["cache_read_tokens"], 120);
        assert_eq!(scrubbed["usage"]["reasoning_tokens"], 42);
        assert_eq!(scrubbed["usage"]["token_count"], 2_500);
        assert_eq!(scrubbed["auth_token"], "[REDACTED]");
        assert_eq!(scrubbed["api_token"], "[REDACTED]");
        assert_eq!(scrubbed["token"], "[REDACTED]");
    }

    #[test]
    fn redacts_colon_delimited_sensitive_headers_and_basic_auth() {
        let cases = [
            (
                "x-goog-api-key: my-custom-gemini-secret-999",
                "x-goog-api-key: [REDACTED]",
            ),
            ("X-API-Key: super_secret_header_123", "X-API-Key: [REDACTED]"),
            ("api-key: azure_cognitive_key_456", "api-key: [REDACTED]"),
            ("x-auth-token: tok_header_val_789", "x-auth-token: [REDACTED]"),
            (
                "Authorization: Basic dXNlcjpzdXBlcnNlY3JldA==",
                "Authorization: Basic [REDACTED]",
            ),
            (
                "Proxy-Authorization: Basic YWRtaW46cGFzc3dvcmQ=",
                "Proxy-Authorization: Basic [REDACTED]",
            ),
            (
                "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc.def",
                "Authorization: Bearer [REDACTED]",
            ),
        ];

        for (raw, expected) in cases {
            let once = redact_str(raw);
            assert_eq!(once, expected, "failed header redaction for: {raw}");
            assert_eq!(redact_str(&once), once, "not idempotent for: {raw}");
        }

        // Hyphenated JSON header keys are also scrubbed
        let hdr_json = json!({
            "x-goog-api-key": "raw-gemini-key",
            "x-api-key": "raw-api-key",
            "api-key": "raw-azure-key",
            "content-type": "application/json"
        });
        let scrubbed_json = redact_json(&hdr_json);
        assert_eq!(scrubbed_json["x-goog-api-key"], "[REDACTED]");
        assert_eq!(scrubbed_json["x-api-key"], "[REDACTED]");
        assert_eq!(scrubbed_json["api-key"], "[REDACTED]");
        assert_eq!(scrubbed_json["content-type"], "application/json");
    }

    #[test]
    fn redacts_pem_private_key_blocks_and_preserves_public_certificates() {
        let multiline_rsa = concat!(
            "loaded key:\n-----BEGIN ",
            "RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAtSecretKeyMaterialLine1\n",
            "MIIEowIBAAKCAQEAtSecretKeyMaterialLine2\n-----END ",
            "RSA PRIVATE KEY-----\nready"
        );
        let scrubbed_rsa = redact_str(multiline_rsa);
        assert_eq!(scrubbed_rsa, "loaded key:\n[REDACTED]\nready");
        assert!(!scrubbed_rsa.contains("SecretKeyMaterial"));
        assert_eq!(redact_str(&scrubbed_rsa), scrubbed_rsa);

        let single_line = concat!(
            r#"{"pem": "-----BEGIN "#,
            r#"PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw\n-----END "#,
            r#"PRIVATE KEY-----"}"#
        );
        let scrubbed_single = redact_str(single_line);
        assert_eq!(scrubbed_single, r#"{"pem": "[REDACTED]"}"#);
        assert!(!scrubbed_single.contains("MIIEvQIBADAN"));

        let openssh = concat!(
            "-----BEGIN ",
            "OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA=\n-----END ",
            "OPENSSH PRIVATE KEY-----"
        );
        assert_eq!(redact_str(openssh), "[REDACTED]");

        let truncated = concat!(
            "-----BEGIN ",
            "EC PRIVATE KEY-----\nMHcCAQEEIPartialLeakedKeyData123456"
        );
        let scrubbed_trunc = redact_str(truncated);
        assert_eq!(scrubbed_trunc, "[REDACTED]");
        assert!(!scrubbed_trunc.contains("PartialLeakedKeyData"));

        // Public certificates are not private keys and must be preserved
        let cert = "-----BEGIN CERTIFICATE-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A\n-----END CERTIFICATE-----";
        assert_eq!(redact_str(cert), cert);
    }

    #[test]
    fn redacts_telegram_bot_tokens_and_extended_provider_prefixes() {
        let tg_url = concat!(
            "POST https://api.telegram.org/bot",
            "12345678:",
            "AAH1234567890abcdefghijklmnopqrstuv/sendMessage failed"
        );
        let scrubbed_url = redact_str(tg_url);
        assert_eq!(
            scrubbed_url,
            "POST https://api.telegram.org/[REDACTED]/sendMessage failed"
        );
        assert!(!scrubbed_url.contains("AAH1234567890"));

        let tg_standalone = concat!(
            "bot token 123456789:",
            "AAH_abcdefghijklmnopqrstuvwxyz12345 leaked"
        );
        let scrubbed_standalone = redact_str(tg_standalone);
        assert_eq!(scrubbed_standalone, "bot token [REDACTED] leaked");
        assert!(!scrubbed_standalone.contains("AAH_abcdef"));

        let extended_prefixes = [
            concat!("glpat", "-abcdef1234567890xyz"),
            concat!("xapp", "-1-A0123456789-9876543210-abcdef012345"),
            concat!("xoxe", "-1-MyRotationToken1234567890"),
            concat!("npm", "_1234567890abcdef1234567890abcdef"),
        ];
        for tok in extended_prefixes {
            let line = format!("Detected secret {tok} in stderr");
            let out = redact_str(&line);
            assert_eq!(
                out, "Detected secret [REDACTED] in stderr",
                "failed to redact prefix token: {tok}"
            );
            assert!(!out.contains(tok));
        }
    }
}
