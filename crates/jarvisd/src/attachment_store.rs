//! Layer 0 durable thread attachment storage, validation, and path-safe resolution.
//!
//! Pure filesystem and payload normalization helpers with zero HTTP/Axum or higher-layer
//! dependencies. HTTP upload/download routes live in Layer 6 (`crate::api::attachments`).

use crate::harness::HarnessAttachment;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use jarvis_core::AttachmentRecord;
use serde_json::Value;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Maximum decoded attachment payload size (20 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;
/// Maximum cumulative attachment bytes stored per thread (100 MiB).
pub const MAX_THREAD_ATTACHMENT_BYTES: u64 = 100 * 1024 * 1024;
/// Maximum cumulative attachment bytes stored globally across all threads (500 MiB).
pub const MAX_GLOBAL_ATTACHMENT_BYTES: u64 = 500 * 1024 * 1024;
/// HTTP body limit for base64 JSON upload payloads (~26.7 MiB base64 + JSON overhead).
pub const UPLOAD_BODY_LIMIT_BYTES: usize = 32 * 1024 * 1024;
const PREVIEW_MAX_CHARS: usize = 600;

#[derive(Debug)]
pub enum AttachmentError {
    BadRequest(String),
    PayloadTooLarge(String),
    #[allow(dead_code)]
    NotFound(String),
    Internal(String),
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(msg)
            | Self::PayloadTooLarge(msg)
            | Self::NotFound(msg)
            | Self::Internal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for AttachmentError {}

/// Returns `<db_parent>/attachments` (defaulting to `./data/attachments`).
pub fn attachments_root_for_db(db_path: &str) -> PathBuf {
    let parent = Path::new(db_path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("./data"));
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
fn clean_abs_path_string(path: &Path) -> String {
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
    let base_component = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();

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
    Path::new(name)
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

fn validate_supported_type(
    kind: &str,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<(), AttachmentError> {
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

/// Decodes a raw base64 string or `data:<mime>;base64,...` payload, enforcing `MAX_ATTACHMENT_BYTES`.
pub fn parse_data_url_or_base64(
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

fn dir_file_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            total = total.saturating_add(dir_file_bytes(&path));
        }
    }
    total
}

/// Persists decoded attachment bytes under `<root>/<thread_id>/<id>-<sanitized_name>`
/// and returns a fully populated `AttachmentRecord`, enforcing default per-thread and global quotas.
#[allow(clippy::too_many_arguments)]
pub fn save_attachment_bytes(
    root: &Path,
    thread_id: &str,
    raw_name: &str,
    raw_mime: &str,
    bytes: &[u8],
    requested_kind: Option<&str>,
    source: Option<String>,
    preview_text: Option<String>,
    line_count: Option<usize>,
) -> Result<AttachmentRecord, AttachmentError> {
    save_attachment_bytes_with_quotas(
        root,
        thread_id,
        raw_name,
        raw_mime,
        bytes,
        requested_kind,
        source,
        preview_text,
        line_count,
        MAX_THREAD_ATTACHMENT_BYTES,
        MAX_GLOBAL_ATTACHMENT_BYTES,
    )
}

/// Persists decoded attachment bytes while enforcing explicit per-thread and global disk byte caps.
#[allow(clippy::too_many_arguments)]
pub fn save_attachment_bytes_with_quotas(
    root: &Path,
    thread_id: &str,
    raw_name: &str,
    raw_mime: &str,
    bytes: &[u8],
    requested_kind: Option<&str>,
    source: Option<String>,
    preview_text: Option<String>,
    line_count: Option<usize>,
    max_thread_bytes: u64,
    max_global_bytes: u64,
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

    let prelim_ext =
        extension_lower(raw_name).or_else(|| ext_for_mime(raw_mime).map(str::to_string));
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

    let incoming_len = bytes.len() as u64;
    let thread_dir = root.join(thread_id);
    let current_thread_bytes = dir_file_bytes(&thread_dir);
    if current_thread_bytes.saturating_add(incoming_len) > max_thread_bytes {
        return Err(AttachmentError::PayloadTooLarge(format!(
            "thread attachment storage quota exceeded ({} + {} bytes > {} byte limit)",
            current_thread_bytes, incoming_len, max_thread_bytes
        )));
    }
    let current_global_bytes = dir_file_bytes(root);
    if current_global_bytes.saturating_add(incoming_len) > max_global_bytes {
        return Err(AttachmentError::PayloadTooLarge(format!(
            "global attachment storage quota exceeded ({} + {} bytes > {} byte limit)",
            current_global_bytes, incoming_len, max_global_bytes
        )));
    }

    let id = Uuid::new_v4().to_string();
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
    root: &Path,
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
    root: &Path,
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

        // Case 2: Already has a disk path (pre-uploaded attachment or workspace @mention file/dir)
        if let Some(disk_path) = rec
            .path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
        {
            let path_obj = Path::new(&disk_path);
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
        let decoded_res = if let Some(b64) = raw_b64 {
            Some(parse_data_url_or_base64(Some(b64), None))
        } else if let Some(text) = raw_text {
            Some(Ok((
                Some("text/plain".to_string()),
                text.as_bytes().to_vec(),
            )))
        } else {
            None
        };
        if let Some(Ok((parsed_mime, bytes))) = decoded_res {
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

    (persisted, harness_list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn path_traversal_and_oversize_storage_are_rejected() {
        let dir =
            std::env::temp_dir().join(format!("jarvis-attachment-store-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        let root = attachments_root_for_db(&db_path);
        fs::create_dir_all(&root).unwrap();
        fs::write(dir.join("secret.txt"), "top-secret").unwrap();

        assert!(resolve_attachment_file(&root, "..", "secret").is_err());
        assert!(resolve_attachment_file(&root, "../data", "abc").is_err());
        assert!(resolve_attachment_file(&root, "thread-1", "../secret.txt").is_err());
        assert!(resolve_attachment_file(&root, "thread-1", "..\\secret.txt").is_err());
        assert!(resolve_attachment_file(&root, "thread.1", "abc").is_err());
        assert!(resolve_attachment_file(&root, "thread-1", "id.with.dot").is_err());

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
        assert!(Path::new(disk_path).is_file());
        assert_eq!(harness_atts[0].kind, "file");
        assert_eq!(harness_atts[0].path.as_deref(), Some(disk_path));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_thread_and_global_quotas_reject_excess_writes() {
        let dir =
            std::env::temp_dir().join(format!("jarvis-attachment-quota-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let root = dir.join("attachments");

        // Per-thread cap = 100 bytes, global cap = 150 bytes
        let first = save_attachment_bytes_with_quotas(
            &root,
            "thread-a",
            "part1.txt",
            "text/plain",
            &[b'a'; 60],
            None,
            None,
            None,
            None,
            100,
            150,
        )
        .expect("first 60B attachment within quota");
        assert!(Path::new(first.path.as_deref().unwrap()).is_file());

        // Second write of 50B into thread-a exceeds 100B per-thread quota (60 + 50 > 100)
        let thread_err = save_attachment_bytes_with_quotas(
            &root,
            "thread-a",
            "part2.txt",
            "text/plain",
            &[b'b'; 50],
            None,
            None,
            None,
            None,
            100,
            150,
        )
        .unwrap_err();
        assert!(
            matches!(thread_err, AttachmentError::PayloadTooLarge(ref m) if m.contains("thread attachment")),
            "expected per-thread PayloadTooLarge error, got {thread_err:?}"
        );
        // Ensure rejected write did not create a second file
        let count_a = fs::read_dir(root.join("thread-a")).unwrap().count();
        assert_eq!(count_a, 1);

        // Writing 60B into thread-b succeeds (thread-b = 60 <= 100, global = 120 <= 150)
        save_attachment_bytes_with_quotas(
            &root,
            "thread-b",
            "other1.txt",
            "text/plain",
            &[b'c'; 60],
            None,
            None,
            None,
            None,
            100,
            150,
        )
        .expect("thread-b 60B within both thread and global quotas");

        // Writing 40B into thread-b fits per-thread (100 <= 100) but exceeds global (160 > 150)
        let global_err = save_attachment_bytes_with_quotas(
            &root,
            "thread-b",
            "other2.txt",
            "text/plain",
            &[b'd'; 40],
            None,
            None,
            None,
            None,
            100,
            150,
        )
        .unwrap_err();
        assert!(
            matches!(global_err, AttachmentError::PayloadTooLarge(ref m) if m.contains("global attachment")),
            "expected global PayloadTooLarge error, got {global_err:?}"
        );
        let count_b = fs::read_dir(root.join("thread-b")).unwrap().count();
        assert_eq!(count_b, 1);

        let _ = fs::remove_dir_all(&dir);
    }
}
