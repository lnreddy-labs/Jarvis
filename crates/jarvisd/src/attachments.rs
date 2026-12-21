use crate::harness::HarnessAttachment;
use crate::runtime::AgentRuntime;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use jarvis_core::AttachmentRecord;
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path as StdPath, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

/// Maximum decoded attachment payload size (20 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;
/// HTTP body limit for base64 JSON upload payloads (~26.7 MiB base64 + JSON overhead).
const UPLOAD_BODY_LIMIT_BYTES: usize = 32 * 1024 * 1024;
const PREVIEW_MAX_CHARS: usize = 600;

#[derive(Debug, Deserialize)]
pub struct UploadAttachmentRequest {
    #[serde(default, alias = "label")]
    pub name: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub data_base64: Option<String>,
    #[serde(default)]
    pub data_url: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub preview_text: Option<String>,
    #[serde(default)]
    pub line_count: Option<usize>,
}

#[derive(Debug)]
pub enum AttachmentError {
    BadRequest(String),
    PayloadTooLarge(String),
    NotFound(String),
    Internal(String),
}

impl AttachmentError {
    fn into_response(self) -> axum::response::Response {
        match self {
            Self::BadRequest(msg) => {
                (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response()
            }
            Self::PayloadTooLarge(msg) => (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": msg })),
            )
                .into_response(),
            Self::NotFound(msg) => {
                (StatusCode::NOT_FOUND, Json(json!({ "error": msg }))).into_response()
            }
            Self::Internal(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": msg })),
            )
                .into_response(),
        }
    }
}

pub fn router() -> Router<Arc<AgentRuntime>> {
    Router::new()
        .route(
            "/api/threads/:id/attachments",
            post(upload_attachment).layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT_BYTES)),
        )
        .route(
            "/api/attachments/:thread_id/:attachment_id",
            get(download_attachment),
        )
}

/// Returns `<db_parent>/attachments` (defaulting to `./data/attachments`).
pub fn attachments_root_for_db(db_path: &str) -> PathBuf {
    let parent = StdPath::new(db_path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| StdPath::new("./data"));
    parent.join("attachments")
}

/// Returns `<db_parent>/attachments/<thread_id>` if `thread_id` is safe.
pub fn thread_attachments_dir_for_db(db_path: &str, thread_id: &str) -> Option<PathBuf> {
    if !is_safe_id(thread_id) {
        return None;
    }
    Some(attachments_root_for_db(db_path).join(thread_id))
}

/// Best-effort cleanup of a deleted thread's attachments directory.
pub fn delete_thread_attachments(db_path: &str, thread_id: &str) {
    if let Some(dir) = thread_attachments_dir_for_db(db_path, thread_id) {
        if dir.exists() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Strictly validates thread IDs and attachment IDs to prevent any path traversal.
pub fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Strips Windows extended-length UNC prefix (`\\?\`) so Node/Copilot SDK paths stay portable.
fn clean_abs_path_string(path: &StdPath) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let canonical = fs::canonicalize(&abs).unwrap_or(abs);
    let raw = canonical.to_string_lossy().to_string();
    #[cfg(target_os = "windows")]
    {
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    raw
}

fn sanitize_filename(raw: &str, force_ext: Option<&str>) -> String {
    let base_component = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();

    let mut cleaned = String::with_capacity(base_component.len());
    for ch in base_component.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            cleaned.push(ch);
        } else if ch.is_whitespace() {
            cleaned.push('-');
        } else {
            cleaned.push('_');
        }
    }

    // Collapse repeated dots so `..` can never appear in the filename.
    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", ".");
    }
    let cleaned = cleaned.trim_matches(|c: char| matches!(c, '.' | '-' | '_'));

    let mut name = if cleaned.is_empty() {
        match force_ext {
            Some("txt") => "pasted-text.txt".to_string(),
            Some(ext) => format!("attachment.{ext}"),
            None => "attachment".to_string(),
        }
    } else {
        cleaned.to_string()
    };

    if let Some(ext) = force_ext {
        let suffix = format!(".{ext}");
        if !name.to_ascii_lowercase().ends_with(&suffix) {
            name.push_str(&suffix);
        }
    }

    // Cap length to 80 chars while preserving the extension.
    if name.len() > 80 {
        if let Some((stem, ext)) = name.rsplit_once('.') {
            if !ext.is_empty() && ext.len() <= 12 {
                let max_stem = 80usize.saturating_sub(ext.len() + 1).max(1);
                let truncated_stem: String = stem.chars().take(max_stem).collect();
                return format!("{truncated_stem}.{ext}");
            }
        }
        name = name.chars().take(80).collect();
    }

    name
}

fn extension_lower(name: &str) -> Option<String> {
    StdPath::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn is_disallowed_extension(ext: &str) -> bool {
    matches!(
        ext,
        "exe"
            | "dll"
            | "msi"
            | "com"
            | "scr"
            | "pif"
            | "sys"
            | "drv"
            | "so"
            | "dylib"
            | "dmg"
            | "iso"
            | "cpl"
            | "vbs"
            | "vbe"
            | "wsf"
            | "wsh"
            | "hta"
            | "reg"
    )
}

fn is_allowed_extension(ext: &str) -> bool {
    matches!(
        ext,
        // Images
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            // PDF & Office
            | "pdf"
            | "docx"
            | "xlsx"
            | "pptx"
            // Data / Docs / Logs
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "ndjson"
            | "yaml"
            | "yml"
            | "xml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "env"
            | "sql"
            | "md"
            | "markdown"
            | "txt"
            | "log"
            | "rtf"
            // Web & Source Code
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "svg"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "mts"
            | "cts"
            | "rs"
            | "py"
            | "pyi"
            | "go"
            | "java"
            | "kt"
            | "kts"
            | "cs"
            | "fs"
            | "cpp"
            | "cc"
            | "cxx"
            | "c"
            | "h"
            | "hpp"
            | "hh"
            | "rb"
            | "php"
            | "swift"
            | "m"
            | "mm"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ps1"
            | "psm1"
            | "psd1"
            | "bat"
            | "cmd"
            | "dockerfile"
            | "makefile"
            | "cmake"
            | "diff"
            | "patch"
            | "graphql"
            | "gql"
            | "proto"
            | "tf"
            | "tfvars"
            | "hcl"
            | "vue"
            | "svelte"
            | "astro"
            | "r"
            | "lua"
            | "zig"
            | "ex"
            | "exs"
            | "erl"
            | "scala"
            | "dart"
            | "sol"
            | "gradle"
            | "properties"
            | "lock"
            | "gitignore"
            | "dockerignore"
            | "editorconfig"
    )
}

fn is_image_mime_or_ext(mime: &str, ext: Option<&str>) -> bool {
    let m = mime.trim().to_ascii_lowercase();
    if matches!(
        m.as_str(),
        "image/png" | "image/jpeg" | "image/jpg" | "image/webp" | "image/gif"
    ) {
        return true;
    }
    matches!(ext, Some("png" | "jpg" | "jpeg" | "webp" | "gif"))
}

fn ext_for_mime(mime: &str) -> Option<&'static str> {
    let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match base.as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "application/pdf" => Some("pdf"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => Some("pptx"),
        "text/csv" | "application/csv" => Some("csv"),
        "application/json" => Some("json"),
        "application/yaml" | "text/yaml" | "application/x-yaml" => Some("yaml"),
        "application/xml" | "text/xml" => Some("xml"),
        "application/sql" | "text/x-sql" => Some("sql"),
        "text/markdown" => Some("md"),
        "text/plain" => Some("txt"),
        _ => None,
    }
}

fn infer_mime_from_ext(ext: Option<&str>) -> &'static str {
    match ext {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("pdf") => "application/pdf",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("csv") => "text/csv",
        Some("tsv") => "text/tab-separated-values",
        Some("json" | "jsonl" | "ndjson") => "application/json",
        Some("yaml" | "yml") => "application/yaml",
        Some("xml") => "application/xml",
        Some("sql") => "application/sql",
        Some("md" | "markdown") => "text/markdown",
        Some("txt" | "log") => "text/plain",
        Some("html" | "htm") => "text/html",
        Some("css" | "scss" | "sass" | "less") => "text/css",
        Some("js" | "jsx" | "mjs" | "cjs") => "text/javascript",
        Some("ts" | "tsx" | "mts" | "cts") => "text/typescript",
        Some("svg") => "image/svg+xml",
        Some(e) if is_allowed_extension(e) => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Safe HTTP `Content-Type` header when serving stored attachments back to the browser.
/// Active web formats (`html`, `svg`, `xml`) are served as `text/plain` with `nosniff` to prevent stored XSS.
pub fn content_type_for_download(filename: &str) -> &'static str {
    match extension_lower(filename).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("pdf") => "application/pdf",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("csv") => "text/csv; charset=utf-8",
        Some("json" | "jsonl" | "ndjson") => "application/json; charset=utf-8",
        Some("yaml" | "yml") => "application/yaml; charset=utf-8",
        Some("md" | "markdown") => "text/markdown; charset=utf-8",
        Some(e) if is_allowed_extension(e) => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn is_text_like(kind: &str, mime: &str, ext: Option<&str>) -> bool {
    if kind == "pasted_text" {
        return true;
    }
    let m = mime.trim().to_ascii_lowercase();
    if m.starts_with("text/")
        || matches!(
            m.as_str(),
            "application/json"
                | "application/yaml"
                | "application/x-yaml"
                | "application/xml"
                | "application/sql"
                | "application/javascript"
                | "application/typescript"
                | "application/csv"
        )
    {
        return true;
    }
    matches!(
        ext,
        Some(
            "txt"
                | "log"
                | "md"
                | "markdown"
                | "csv"
                | "tsv"
                | "json"
                | "jsonl"
                | "ndjson"
                | "yaml"
                | "yml"
                | "xml"
                | "toml"
                | "ini"
                | "cfg"
                | "conf"
                | "env"
                | "sql"
                | "html"
                | "htm"
                | "css"
                | "scss"
                | "js"
                | "jsx"
                | "ts"
                | "tsx"
                | "rs"
                | "py"
                | "go"
                | "java"
                | "kt"
                | "cs"
                | "cpp"
                | "c"
                | "h"
                | "hpp"
                | "rb"
                | "php"
                | "swift"
                | "sh"
                | "bash"
                | "ps1"
                | "bat"
                | "cmd"
                | "diff"
                | "patch"
                | "graphql"
                | "proto"
                | "tf"
                | "hcl"
                | "vue"
                | "svelte"
        )
    )
}

fn validate_supported_type(kind: &str, name: &str, mime: &str, bytes: &[u8]) -> Result<(), AttachmentError> {
    if kind == "pasted_text" {
        return Ok(());
    }
    let ext = extension_lower(name);
    if let Some(ref e) = ext {
        if is_disallowed_extension(e) {
            return Err(AttachmentError::BadRequest(format!(
                "unsupported executable/binary attachment type `.{e}`"
            )));
        }
        if is_allowed_extension(e) {
            return Ok(());
        }
    }

    let base_mime = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if is_image_mime_or_ext(&base_mime, ext.as_deref())
        || base_mime.starts_with("text/")
        || matches!(
            base_mime.as_str(),
            "application/pdf"
                | "application/json"
                | "application/yaml"
                | "application/x-yaml"
                | "application/xml"
                | "application/sql"
                | "application/csv"
                | "application/javascript"
                | "application/typescript"
                | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        )
    {
        return Ok(());
    }

    // Extensionless plain-text files (e.g. Dockerfile, Makefile, README, LICENSE)
    if ext.is_none() && std::str::from_utf8(bytes).is_ok() {
        return Ok(());
    }

    Err(AttachmentError::BadRequest(format!(
        "unsupported attachment type for `{name}` (mime `{mime}`)"
    )))
}

fn parse_data_url_or_base64(
    raw_b64: Option<&str>,
    raw_data_url: Option<&str>,
) -> Result<(Option<String>, Vec<u8>), AttachmentError> {
    let candidate = raw_b64
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| raw_data_url.map(str::trim).filter(|s| !s.is_empty()))
        .ok_or_else(|| {
            AttachmentError::BadRequest("attachment payload (`data_base64`) is required".to_string())
        })?;

    let (parsed_mime, b64_body) = if let Some(rest) = candidate.strip_prefix("data:") {
        let Some((meta, data)) = rest.split_once(',') else {
            return Err(AttachmentError::BadRequest(
                "malformed data URL in attachment payload".to_string(),
            ));
        };
        if !meta.to_ascii_lowercase().ends_with(";base64") {
            return Err(AttachmentError::BadRequest(
                "data URL attachment must be base64-encoded".to_string(),
            ));
        }
        let mime_part = meta
            .split(';')
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        (mime_part, data)
    } else {
        (None, candidate)
    };

    // Fast pre-check before allocating the decoded buffer
    let max_b64_len = (MAX_ATTACHMENT_BYTES / 3 + 2) * 4 + 4096;
    if b64_body.len() > max_b64_len {
        return Err(AttachmentError::PayloadTooLarge(format!(
            "attachment exceeds maximum allowed size of {} MB",
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        )));
    }

    let cleaned_b64: String = if b64_body.bytes().any(|b| b.is_ascii_whitespace()) {
        b64_body
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect()
    } else {
        b64_body.to_string()
    };

    let decoded = BASE64_STANDARD
        .decode(cleaned_b64.as_bytes())
        .map_err(|err| AttachmentError::BadRequest(format!("invalid base64 payload: {err}")))?;

    if decoded.len() > MAX_ATTACHMENT_BYTES {
        return Err(AttachmentError::PayloadTooLarge(format!(
            "attachment size ({} bytes) exceeds maximum allowed {} MB",
            decoded.len(),
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        )));
    }

    Ok((parsed_mime, decoded))
}

fn cap_preview(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= PREVIEW_MAX_CHARS {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(PREVIEW_MAX_CHARS).collect();
        format!("{head}…")
    }
}

/// Persists decoded attachment bytes under `<root>/<thread_id>/<id>-<sanitized_name>`
/// and returns a fully populated `AttachmentRecord`.
#[allow(clippy::too_many_arguments)]
pub fn save_attachment_bytes(
    root: &StdPath,
    thread_id: &str,
    raw_name: &str,
    raw_mime: &str,
    bytes: &[u8],
    requested_kind: Option<&str>,
    source: Option<String>,
    preview_text: Option<String>,
    line_count: Option<usize>,
) -> Result<AttachmentRecord, AttachmentError> {
    if !is_safe_id(thread_id) {
        return Err(AttachmentError::BadRequest(
            "invalid thread_id for attachment storage".to_string(),
        ));
    }
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err(AttachmentError::PayloadTooLarge(format!(
            "attachment size ({} bytes) exceeds maximum allowed {} MB",
            bytes.len(),
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        )));
    }

    let requested_kind_norm = requested_kind
        .map(|k| k.trim().to_ascii_lowercase())
        .filter(|k| !k.is_empty());

    let prelim_ext = extension_lower(raw_name).or_else(|| ext_for_mime(raw_mime).map(str::to_string));
    let resolved_kind = match requested_kind_norm.as_deref() {
        Some("pasted_text") => "pasted_text".to_string(),
        Some("image") => "image".to_string(),
        Some("file") => {
            if is_image_mime_or_ext(raw_mime, prelim_ext.as_deref()) {
                "image".to_string()
            } else {
                "file".to_string()
            }
        }
        _ => {
            if is_image_mime_or_ext(raw_mime, prelim_ext.as_deref()) {
                "image".to_string()
            } else {
                "file".to_string()
            }
        }
    };

    let force_ext = if resolved_kind == "pasted_text" {
        Some("txt")
    } else if extension_lower(raw_name).is_none() {
        ext_for_mime(raw_mime)
    } else {
        None
    };

    let sanitized_name = sanitize_filename(raw_name, force_ext);
    let final_ext = extension_lower(&sanitized_name);
    let resolved_mime = {
        let trimmed = raw_mime.trim();
        if resolved_kind == "pasted_text" {
            if trimmed.is_empty() {
                "text/plain".to_string()
            } else {
                trimmed.to_string()
            }
        } else if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("application/octet-stream") {
            trimmed.to_string()
        } else {
            infer_mime_from_ext(final_ext.as_deref()).to_string()
        }
    };

    validate_supported_type(&resolved_kind, &sanitized_name, &resolved_mime, bytes)?;

    let display_name = {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            sanitized_name.clone()
        } else {
            trimmed
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&sanitized_name)
                .to_string()
        }
    };

    let id = Uuid::new_v4().to_string();
    let thread_dir = root.join(thread_id);
    fs::create_dir_all(&thread_dir).map_err(|err| {
        AttachmentError::Internal(format!("failed to create attachments directory: {err}"))
    })?;

    let disk_filename = format!("{id}-{sanitized_name}");
    let disk_path = thread_dir.join(&disk_filename);
    fs::write(&disk_path, bytes).map_err(|err| {
        AttachmentError::Internal(format!("failed to write attachment to disk: {err}"))
    })?;

    // Compute preview_text and line_count for text-like payloads if omitted
    let mut final_preview = preview_text
        .map(|s| cap_preview(&s))
        .filter(|s| !s.is_empty());
    let mut final_line_count = line_count;
    if is_text_like(&resolved_kind, &resolved_mime, final_ext.as_deref()) {
        if let Ok(text_str) = std::str::from_utf8(bytes) {
            if final_line_count.is_none() {
                final_line_count = Some(text_str.lines().count().max(1));
            }
            if final_preview.is_none() && !text_str.trim().is_empty() {
                final_preview = Some(cap_preview(text_str));
            }
        }
    }

    let abs_path = clean_abs_path_string(&disk_path);

    Ok(AttachmentRecord {
        id: id.clone(),
        kind: resolved_kind,
        name: display_name,
        mime_type: resolved_mime,
        size_bytes: bytes.len() as u64,
        path: Some(abs_path),
        url: Some(format!("/api/attachments/{thread_id}/{id}")),
        data_url: None,
        preview_text: final_preview,
        line_count: final_line_count,
        source: source
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| Some("upload".to_string())),
    })
}

/// Materializes a `data:...;base64,...` string onto durable disk storage for a thread.
pub fn save_data_url_attachment(
    root: &StdPath,
    thread_id: &str,
    data_url: &str,
    name_hint: Option<&str>,
    source: Option<String>,
) -> Result<AttachmentRecord, AttachmentError> {
    let (parsed_mime, bytes) = parse_data_url_or_base64(None, Some(data_url))?;
    let mime = parsed_mime.unwrap_or_else(|| "image/png".to_string());
    let ext = ext_for_mime(&mime).unwrap_or("png");
    let raw_name = name_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("attachment.{ext}"));
    save_attachment_bytes(
        root,
        thread_id,
        &raw_name,
        &mime,
        &bytes,
        None,
        source,
        None,
        None,
    )
}

/// Resolves a stored attachment file on disk with strict path traversal protection.
pub fn resolve_attachment_file(
    root: &StdPath,
    thread_id: &str,
    attachment_id: &str,
) -> Result<Option<(PathBuf, String)>, AttachmentError> {
    if !is_safe_id(thread_id) || !is_safe_id(attachment_id) {
        return Err(AttachmentError::BadRequest(
            "invalid thread_id or attachment_id".to_string(),
        ));
    }

    if !root.exists() {
        return Ok(None);
    }
    let canon_root = fs::canonicalize(root).map_err(|err| {
        AttachmentError::Internal(format!("failed to resolve attachments root: {err}"))
    })?;

    let thread_dir = root.join(thread_id);
    if !thread_dir.exists() || !thread_dir.is_dir() {
        return Ok(None);
    }
    let canon_thread_dir = fs::canonicalize(&thread_dir).map_err(|err| {
        AttachmentError::Internal(format!("failed to resolve thread attachments dir: {err}"))
    })?;
    if !canon_thread_dir.starts_with(&canon_root) {
        return Err(AttachmentError::BadRequest(
            "path traversal attempt rejected".to_string(),
        ));
    }

    let prefix = format!("{attachment_id}-");
    let entries = fs::read_dir(&canon_thread_dir).map_err(|err| {
        AttachmentError::Internal(format!("failed to read thread attachments dir: {err}"))
    })?;

    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().to_string();
        if file_name == attachment_id || file_name.starts_with(&prefix) {
            let candidate = entry.path();
            let meta = match fs::symlink_metadata(&candidate) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(AttachmentError::BadRequest(
                    "unsafe attachment entry rejected".to_string(),
                ));
            }
            let canon_file = fs::canonicalize(&candidate).map_err(|err| {
                AttachmentError::Internal(format!("failed to canonicalize attachment: {err}"))
            })?;
            if !canon_file.starts_with(&canon_thread_dir) || !canon_file.is_file() {
                return Err(AttachmentError::BadRequest(
                    "path traversal attempt rejected".to_string(),
                ));
            }
            return Ok(Some((canon_file, file_name)));
        }
    }

    Ok(None)
}

/// Normalizes incoming `attachments: Vec<Value>` on user messages / agent triggers into:
/// 1. Durable `AttachmentRecord`s to persist in `messages.attachments_json` (materializing legacy
///    `data_url`-only uploads to disk so they survive reload without bloating SQLite), and
/// 2. Structured `HarnessAttachment`s to send to the Copilot SDK sidecar.
pub fn normalize_and_persist_incoming_attachments(
    db_path: &str,
    thread_id: &str,
    raw_items: &[Value],
) -> (Vec<AttachmentRecord>, Vec<HarnessAttachment>) {
    let root = attachments_root_for_db(db_path);
    let mut persisted: Vec<AttachmentRecord> = Vec::new();
    let mut harness_list: Vec<HarnessAttachment> = Vec::new();

    for (idx, item) in raw_items.iter().enumerate() {
        // Case 1: Legacy bare string `"data:image/..."`
        if let Some(raw_str) = item.as_str() {
            let trimmed = raw_str.trim();
            if trimmed.starts_with("data:") {
                let hint = format!("image-{}.png", idx + 1);
                match save_data_url_attachment(
                    &root,
                    thread_id,
                    trimmed,
                    Some(&hint),
                    Some("paste".to_string()),
                ) {
                    Ok(rec) => {
                        harness_list.push(HarnessAttachment {
                            kind: "file".to_string(),
                            path: rec.path.clone(),
                            display_name: Some(rec.name.clone()),
                            mime_type: Some(rec.mime_type.clone()),
                            data_url: None,
                        });
                        persisted.push(rec);
                    }
                    Err(_) => {
                        harness_list.push(HarnessAttachment {
                            kind: "image".to_string(),
                            path: None,
                            display_name: Some(hint),
                            mime_type: None,
                            data_url: Some(trimmed.to_string()),
                        });
                    }
                }
            }
            continue;
        }

        let Some(obj) = item.as_object() else {
            continue;
        };

        let mut rec: AttachmentRecord = match serde_json::from_value(item.clone()) {
            Ok(r) => r,
            Err(_) => continue,
        };

        // Also check camelCase `dataUrl` fallback
        if rec.data_url.is_none() {
            rec.data_url = obj
                .get("dataUrl")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
        let raw_b64 = obj
            .get("data_base64")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw_text = obj
            .get("text")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());

        // If `path` is missing but `url` points to `/api/attachments/<tid>/<aid>`, resolve disk path
        if rec.path.as_deref().map(str::trim).unwrap_or("").is_empty() {
            if let Some(url) = rec.url.as_deref() {
                if let Some(rest) = url.strip_prefix("/api/attachments/") {
                    if let Some((u_tid, u_aid)) = rest.split_once('/') {
                        if let Ok(Some((resolved_path, _))) =
                            resolve_attachment_file(&root, u_tid, u_aid)
                        {
                            rec.path = Some(clean_abs_path_string(&resolved_path));
                            if rec.id.trim().is_empty() {
                                rec.id = u_aid.to_string();
                            }
                        }
                    }
                }
            }
        }

        let has_disk_path = rec
            .path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .is_some();

        // Case 2: Already has a disk path (pre-uploaded attachment or workspace @mention file/dir)
        if has_disk_path {
            let disk_path = rec.path.as_deref().unwrap().trim().to_string();
            let path_obj = StdPath::new(&disk_path);
            let is_dir = rec.kind.eq_ignore_ascii_case("directory") || path_obj.is_dir();

            if rec.id.trim().is_empty() {
                rec.id = Uuid::new_v4().to_string();
            }
            if rec.kind.trim().is_empty() {
                rec.kind = if is_dir {
                    "directory".to_string()
                } else if is_image_mime_or_ext(
                    &rec.mime_type,
                    extension_lower(&disk_path).as_deref(),
                ) {
                    "image".to_string()
                } else {
                    "file".to_string()
                };
            }
            if rec.name.trim().is_empty() {
                rec.name = path_obj
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("attachment")
                    .to_string();
            }
            if rec.mime_type.trim().is_empty() {
                rec.mime_type = if is_dir {
                    "inode/directory".to_string()
                } else {
                    infer_mime_from_ext(extension_lower(&rec.name).as_deref()).to_string()
                };
            }
            if rec.size_bytes == 0 && !is_dir {
                if let Ok(meta) = fs::metadata(path_obj) {
                    rec.size_bytes = meta.len();
                }
            }
            // Strip bulky inline `data_url` before persisting to SQLite since durable `path` exists
            rec.data_url = None;

            harness_list.push(HarnessAttachment {
                kind: if is_dir {
                    "directory".to_string()
                } else {
                    "file".to_string()
                },
                path: Some(disk_path),
                display_name: Some(rec.name.clone()),
                mime_type: if is_dir {
                    None
                } else {
                    Some(rec.mime_type.clone())
                },
                data_url: None,
            });
            persisted.push(rec);
            continue;
        }

        // Case 3: Legacy `data_url` or `data_base64` without disk path -> materialize to durable storage
        if let Some(data_url) = rec
            .data_url
            .as_deref()
            .map(str::trim)
            .filter(|s| s.starts_with("data:"))
        {
            let name_hint = if rec.name.trim().is_empty() {
                format!("attachment-{}", idx + 1)
            } else {
                rec.name.clone()
            };
            match save_data_url_attachment(
                &root,
                thread_id,
                data_url,
                Some(&name_hint),
                rec.source.clone().or_else(|| Some("paste".to_string())),
            ) {
                Ok(mut saved) => {
                    if rec.preview_text.is_some() {
                        saved.preview_text = rec.preview_text.clone();
                    }
                    if rec.line_count.is_some() {
                        saved.line_count = rec.line_count;
                    }
                    harness_list.push(HarnessAttachment {
                        kind: "file".to_string(),
                        path: saved.path.clone(),
                        display_name: Some(saved.name.clone()),
                        mime_type: Some(saved.mime_type.clone()),
                        data_url: None,
                    });
                    persisted.push(saved);
                }
                Err(_) => {
                    if rec.id.trim().is_empty() {
                        rec.id = Uuid::new_v4().to_string();
                    }
                    if rec.kind.trim().is_empty() {
                        rec.kind = "image".to_string();
                    }
                    harness_list.push(HarnessAttachment {
                        kind: rec.kind.clone(),
                        path: None,
                        display_name: if rec.name.trim().is_empty() {
                            None
                        } else {
                            Some(rec.name.clone())
                        },
                        mime_type: if rec.mime_type.trim().is_empty() {
                            None
                        } else {
                            Some(rec.mime_type.clone())
                        },
                        data_url: Some(data_url.to_string()),
                    });
                    persisted.push(rec);
                }
            }
            continue;
        }

        // Case 4: Inline `data_base64` or `text` (e.g., offline fallback `pasted_text`)
        if raw_b64.is_some() || raw_text.is_some() {
            let decoded_res = if let Some(b64) = raw_b64 {
                parse_data_url_or_base64(Some(b64), None)
            } else {
                Ok((Some("text/plain".to_string()), raw_text.unwrap().as_bytes().to_vec()))
            };
            if let Ok((parsed_mime, bytes)) = decoded_res {
                let mime = if !rec.mime_type.trim().is_empty() {
                    rec.mime_type.clone()
                } else {
                    parsed_mime.unwrap_or_else(|| "text/plain".to_string())
                };
                let kind_opt = if rec.kind.trim().is_empty() {
                    if raw_text.is_some() {
                        Some("pasted_text")
                    } else {
                        None
                    }
                } else {
                    Some(rec.kind.as_str())
                };
                let name = if rec.name.trim().is_empty() {
                    format!("pasted-{}.txt", idx + 1)
                } else {
                    rec.name.clone()
                };
                if let Ok(saved) = save_attachment_bytes(
                    &root,
                    thread_id,
                    &name,
                    &mime,
                    &bytes,
                    kind_opt,
                    rec.source.clone().or_else(|| Some("paste".to_string())),
                    rec.preview_text.clone(),
                    rec.line_count,
                ) {
                    harness_list.push(HarnessAttachment {
                        kind: "file".to_string(),
                        path: saved.path.clone(),
                        display_name: Some(saved.name.clone()),
                        mime_type: Some(saved.mime_type.clone()),
                        data_url: None,
                    });
                    persisted.push(saved);
                }
            }
        }
    }

    (persisted, harness_list)
}

async fn upload_attachment(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    Json(req): Json<UploadAttachmentRequest>,
) -> impl IntoResponse {
    if !is_safe_id(&thread_id) {
        return AttachmentError::BadRequest("invalid thread_id".to_string()).into_response();
    }

    match rt.db.get_thread(&thread_id) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return AttachmentError::NotFound(format!("thread `{thread_id}` not found"))
                .into_response();
        }
        Err(err) => {
            return AttachmentError::Internal(err.to_string()).into_response();
        }
    }

    let (parsed_mime, bytes) = if req.data_base64.is_some() || req.data_url.is_some() {
        match parse_data_url_or_base64(req.data_base64.as_deref(), req.data_url.as_deref()) {
            Ok(v) => v,
            Err(err) => return err.into_response(),
        }
    } else if let Some(text) = req.text.as_deref() {
        (Some("text/plain".to_string()), text.as_bytes().to_vec())
    } else {
        return AttachmentError::BadRequest(
            "attachment upload requires `data_base64` (or `text` for pasted_text)".to_string(),
        )
        .into_response();
    };

    let effective_mime = if !req.mime_type.trim().is_empty() {
        req.mime_type.clone()
    } else {
        parsed_mime.unwrap_or_default()
    };

    let root = attachments_root_for_db(&rt.cfg.daemon.db_path);
    match save_attachment_bytes(
        &root,
        &thread_id,
        &req.name,
        &effective_mime,
        &bytes,
        req.kind.as_deref(),
        req.source,
        req.preview_text,
        req.line_count,
    ) {
        Ok(record) => (StatusCode::CREATED, Json(record)).into_response(),
        Err(err) => err.into_response(),
    }
}

async fn download_attachment(
    State(rt): State<Arc<AgentRuntime>>,
    Path((thread_id, attachment_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let root = attachments_root_for_db(&rt.cfg.daemon.db_path);
    let (file_path, file_name) = match resolve_attachment_file(&root, &thread_id, &attachment_id) {
        Ok(Some(found)) => found,
        Ok(None) => {
            return AttachmentError::NotFound(format!("attachment `{attachment_id}` not found"))
                .into_response();
        }
        Err(err) => return err.into_response(),
    };

    let bytes = match tokio::fs::read(&file_path).await {
        Ok(b) => b,
        Err(err) => {
            return AttachmentError::Internal(format!("failed to read attachment: {err}"))
                .into_response();
        }
    };

    let content_type = content_type_for_download(&file_name);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    (StatusCode::OK, headers, bytes).into_response()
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
    use std::sync::RwLock as StdRwLock;
    use tower::ServiceExt;

    fn build_test_app() -> (Router, Arc<AgentRuntime>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-attachments-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.providers.copilot.mock_mode = true;

        let db = Arc::new(Database::open(StdPath::new(&cfg.daemon.db_path)).unwrap());
        let secrets = Arc::new(SecretStore::new_with_key(
            Arc::clone(&db),
            [0x33u8; 32],
            true,
            dir.join(".env"),
            HashMap::new(),
        ));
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
        let rt = Arc::new(AgentRuntime::new_with_copilot_cfg(
            cfg,
            db,
            bus,
            harness,
            live_copilot,
            mcp_store,
            secrets,
            kb,
            Vec::new(),
        ));
        let router = build_router(Arc::clone(&rt));
        (router, rt, dir)
    }

    #[tokio::test]
    async fn upload_and_download_roundtrip_image_and_pasted_text() {
        let (app, rt, dir) = build_test_app();
        let thread = rt.db.create_thread("jarvis", "Attach Test").unwrap();

        // 1. Upload PNG image
        let png_bytes: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00];
        let b64_png = BASE64_STANDARD.encode(png_bytes);
        let upload_req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/threads/{}/attachments", thread.id))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "diagram (v1).png",
                    "mime_type": "image/png",
                    "data_base64": b64_png,
                    "source": "upload"
                })
                .to_string(),
            ))
            .unwrap();

        let resp = app.clone().oneshot(upload_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let record: AttachmentRecord = serde_json::from_slice(&body).unwrap();
        assert_eq!(record.kind, "image");
        assert_eq!(record.mime_type, "image/png");
        assert_eq!(record.size_bytes, png_bytes.len() as u64);
        assert!(record.path.as_deref().map(|p| StdPath::new(p).is_file()).unwrap_or(false));
        let url = record.url.clone().expect("url populated");
        assert_eq!(url, format!("/api/attachments/{}/{}", thread.id, record.id));

        // 2. Round-trip download
        let dl_req = Request::builder()
            .method(Method::GET)
            .uri(&url)
            .body(Body::empty())
            .unwrap();
        let dl_resp = app.clone().oneshot(dl_req).await.unwrap();
        assert_eq!(dl_resp.status(), StatusCode::OK);
        assert_eq!(
            dl_resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            dl_resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
        let dl_bytes = dl_resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(dl_bytes.as_ref(), png_bytes);

        // 3. Upload pasted_text (saved as .txt on disk with preview_text & line_count)
        let pasted = "line 1\nline 2\nline 3\n";
        let paste_req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/threads/{}/attachments", thread.id))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "stacktrace",
                    "mime_type": "text/plain",
                    "data_base64": BASE64_STANDARD.encode(pasted.as_bytes()),
                    "kind": "pasted_text",
                    "source": "paste"
                })
                .to_string(),
            ))
            .unwrap();
        let paste_resp = app.clone().oneshot(paste_req).await.unwrap();
        assert_eq!(paste_resp.status(), StatusCode::CREATED);
        let paste_rec: AttachmentRecord =
            serde_json::from_slice(&paste_resp.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(paste_rec.kind, "pasted_text");
        assert!(paste_rec.path.as_deref().unwrap().ends_with(".txt"));
        assert_eq!(paste_rec.line_count, Some(3));
        assert!(paste_rec.preview_text.as_deref().unwrap().contains("line 1"));

        // 4. Reject disallowed executable extension
        let exe_req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/threads/{}/attachments", thread.id))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "malware.exe",
                    "mime_type": "application/octet-stream",
                    "data_base64": BASE64_STANDARD.encode(b"MZ")
                })
                .to_string(),
            ))
            .unwrap();
        let exe_resp = app.clone().oneshot(exe_req).await.unwrap();
        assert_eq!(exe_resp.status(), StatusCode::BAD_REQUEST);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn path_traversal_and_oversize_attachments_are_rejected() {
        let (app, rt, dir) = build_test_app();
        let root = attachments_root_for_db(&rt.cfg.daemon.db_path);
        fs::create_dir_all(&root).unwrap();
        // Put a secret file outside thread dir to ensure it can never be read
        fs::write(dir.join("secret.txt"), "top-secret").unwrap();

        // Direct resolver checks for traversal attempts
        assert!(resolve_attachment_file(&root, "..", "secret").is_err());
        assert!(resolve_attachment_file(&root, "../data", "abc").is_err());
        assert!(resolve_attachment_file(&root, "thread-1", "../secret.txt").is_err());
        assert!(resolve_attachment_file(&root, "thread-1", "..\\secret.txt").is_err());
        assert!(resolve_attachment_file(&root, "thread.1", "abc").is_err());
        assert!(resolve_attachment_file(&root, "thread-1", "id.with.dot").is_err());

        // HTTP endpoint path traversal attempts
        for bad_uri in [
            "/api/attachments/..%2F/secret",
            "/api/attachments/thread-1/..%2Fsecret",
            "/api/attachments/thread.dot/att-1",
            "/api/attachments/thread-1/att.dot",
        ] {
            let req = Request::builder()
                .method(Method::GET)
                .uri(bad_uri)
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::BAD_REQUEST,
                "expected 400 for traversal URI `{bad_uri}`"
            );
        }

        // Oversize (> 20 MB) rejected
        let oversized = vec![b'A'; MAX_ATTACHMENT_BYTES + 1];
        let err = save_attachment_bytes(
            &root,
            "thread-1",
            "huge.txt",
            "text/plain",
            &oversized,
            None,
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, AttachmentError::PayloadTooLarge(_)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_data_url_is_materialized_to_durable_storage() {
        let dir = std::env::temp_dir().join(format!("jarvis-legacy-attach-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        let thread_id = Uuid::new_v4().to_string();
        let data_url = format!(
            "data:image/png;base64,{}",
            BASE64_STANDARD.encode([0x89, b'P', b'N', b'G'])
        );

        let raw = vec![json!({
            "label": "Screenshot 1.png",
            "data_url": data_url,
        })];
        let (persisted, harness_atts) =
            normalize_and_persist_incoming_attachments(&db_path, &thread_id, &raw);
        assert_eq!(persisted.len(), 1);
        assert_eq!(harness_atts.len(), 1);
        assert_eq!(persisted[0].name, "Screenshot 1.png");
        assert!(persisted[0].data_url.is_none());
        assert!(persisted[0]
            .url
            .as_deref()
            .unwrap()
            .starts_with(&format!("/api/attachments/{thread_id}/")));
        let disk_path = persisted[0].path.as_deref().unwrap();
        assert!(StdPath::new(disk_path).is_file());
        assert_eq!(harness_atts[0].kind, "file");
        assert_eq!(harness_atts[0].path.as_deref(), Some(disk_path));

        let _ = fs::remove_dir_all(&dir);
    }
}
