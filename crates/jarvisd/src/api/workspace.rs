use crate::state::AgentRuntime;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub(super) struct WorkspaceTreeQuery {
    #[serde(default)]
    root: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    show_hidden: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct WorkspaceFileQuery {
    #[serde(default)]
    root: Option<String>,
    path: String,
}

#[derive(Debug, Serialize)]
struct WorkspaceChangedFile {
    path: String,
    status: String,
}

#[derive(Debug, Serialize)]
struct WorkspaceEntry {
    name: String,
    rel_path: String,
    is_dir: bool,
    size: u64,
    git_status: Option<String>,
}

fn resolve_workspace_root(rt: &AgentRuntime, requested: Option<&str>) -> Result<PathBuf, String> {
    let fallback_dir = rt.current_default_working_directory();
    let raw = requested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&fallback_dir);
    let path = PathBuf::from(raw);
    let canon = fs::canonicalize(&path)
        .map_err(|err| format!("workspace directory `{raw}` is not accessible: {err}"))?;
    if !canon.is_dir() {
        return Err(format!("workspace path `{raw}` is not a directory"));
    }
    Ok(canon)
}

fn resolve_contained_path(root: &PathBuf, rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim().trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        return Ok(root.clone());
    }
    let joined = root.join(trimmed);
    let canon = fs::canonicalize(&joined)
        .map_err(|err| format!("path `{trimmed}` not found: {err}"))?;
    if !canon.starts_with(root) {
        return Err("path escapes workspace root".to_string());
    }
    Ok(canon)
}

fn strip_windows_verbatim(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().to_string();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn normalize_rel_slashes(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

async fn read_git_info(root: &PathBuf) -> (bool, Option<String>, Vec<WorkspaceChangedFile>) {
    let branch_out = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::process::Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(root)
            .output(),
    )
    .await;

    let (is_git_repo, branch) = match branch_out {
        Ok(Ok(out)) if out.status.success() => {
            let b = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (true, if b.is_empty() { None } else { Some(b) })
        }
        _ => return (false, None, Vec::new()),
    };

    let status_out = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        tokio::process::Command::new("git")
            .args(["status", "--porcelain", "-uall"])
            .current_dir(root)
            .output(),
    )
    .await;

    let mut changed = Vec::new();
    if let Ok(Ok(out)) = status_out {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                if line.len() < 4 {
                    continue;
                }
                let code = line[..2].trim();
                let mut file_part = line[3..].trim();
                if let Some((_, rhs)) = file_part.split_once(" -> ") {
                    file_part = rhs.trim();
                }
                let clean_path = file_part.trim_matches('"').replace('\\', "/");
                if clean_path.is_empty() {
                    continue;
                }
                let status = if code == "??" {
                    "U".to_string()
                } else if code.contains('D') {
                    "D".to_string()
                } else if code.contains('A') {
                    "A".to_string()
                } else if code.contains('R') {
                    "R".to_string()
                } else {
                    "M".to_string()
                };
                changed.push(WorkspaceChangedFile {
                    path: clean_path,
                    status,
                });
                if changed.len() >= 300 {
                    break;
                }
            }
        }
    }

    (is_git_repo, branch, changed)
}

const SKIPPED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".next",
    "__pycache__",
    ".vite",
];

pub(super) async fn workspace_tree(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<WorkspaceTreeQuery>,
) -> impl IntoResponse {
    let root = match resolve_workspace_root(&rt, q.root.as_deref()) {
        Ok(r) => r,
        Err(err) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
        }
    };

    let rel = q.path.as_deref().unwrap_or("").trim();
    let target_dir = match resolve_contained_path(&root, rel) {
        Ok(d) if d.is_dir() => d,
        Ok(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "target path is not a directory" })),
            )
                .into_response();
        }
        Err(err) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
        }
    };

    let (is_git_repo, git_branch, changed_files) = read_git_info(&root).await;
    let mut status_by_path: HashMap<String, String> = HashMap::new();
    for cf in &changed_files {
        status_by_path.insert(cf.path.clone(), cf.status.clone());
    }

    let read_dir = match fs::read_dir(&target_dir) {
        Ok(rd) => rd,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to read directory: {err}") })),
            )
                .into_response();
        }
    };

    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let name = item.file_name().to_string_lossy().to_string();
        let meta = match item.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let is_dir = meta.is_dir();
        if !q.show_hidden && is_dir && SKIPPED_DIRS.contains(&name.as_str()) {
            continue;
        }
        let full = item.path();
        let rel_path = full
            .strip_prefix(&root)
            .map(normalize_rel_slashes)
            .unwrap_or_else(|_| name.clone());

        let git_status = if is_dir {
            let prefix = format!("{rel_path}/");
            changed_files
                .iter()
                .find(|c| c.path.starts_with(&prefix))
                .map(|_| "M".to_string())
        } else {
            status_by_path.get(&rel_path).cloned()
        };

        entries.push(WorkspaceEntry {
            name,
            rel_path,
            is_dir,
            size: if is_dir { 0 } else { meta.len() },
            git_status,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let current_rel = target_dir
        .strip_prefix(&root)
        .map(normalize_rel_slashes)
        .unwrap_or_default();

    (
        StatusCode::OK,
        Json(json!({
            "root": strip_windows_verbatim(&root),
            "path": current_rel,
            "is_git_repo": is_git_repo,
            "git_branch": git_branch,
            "changed_files": changed_files,
            "entries": entries,
        })),
    )
        .into_response()
}

pub(super) async fn workspace_file(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<WorkspaceFileQuery>,
) -> impl IntoResponse {
    let root = match resolve_workspace_root(&rt, q.root.as_deref()) {
        Ok(r) => r,
        Err(err) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
        }
    };
    let target = match resolve_contained_path(&root, &q.path) {
        Ok(p) if p.is_file() => p,
        Ok(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "target path is not a file" })),
            )
                .into_response();
        }
        Err(err) => {
            return (StatusCode::NOT_FOUND, Json(json!({ "error": err }))).into_response();
        }
    };

    const MAX_PREVIEW_BYTES: usize = 256 * 1024;
    let bytes = match fs::read(&target) {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to read file: {err}") })),
            )
                .into_response();
        }
    };

    let size = bytes.len();
    let truncated = size > MAX_PREVIEW_BYTES;
    let slice = if truncated {
        &bytes[..MAX_PREVIEW_BYTES]
    } else {
        &bytes[..]
    };
    let is_binary = slice.iter().take(4096).any(|&b| b == 0);
    let content = if is_binary {
        String::new()
    } else {
        String::from_utf8_lossy(slice).to_string()
    };
    let line_count = if is_binary {
        0
    } else {
        content.lines().count()
    };
    let rel_path = target
        .strip_prefix(&root)
        .map(normalize_rel_slashes)
        .unwrap_or_else(|_| q.path.clone());
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| rel_path.clone());

    (
        StatusCode::OK,
        Json(json!({
            "path": rel_path,
            "name": name,
            "size": size,
            "truncated": truncated,
            "is_binary": is_binary,
            "line_count": line_count,
            "content": content,
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct WorkspaceImageQuery {
    path: String,
    #[serde(default)]
    root: Option<String>,
}

fn image_mime_for_extension(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "svg" => Some("image/svg+xml"),
        "bmp" => Some("image/bmp"),
        "ico" => Some("image/x-icon"),
        "avif" => Some("image/avif"),
        _ => None,
    }
}

fn normalize_local_image_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("file://") {
        // Handle file:///D:/foo.png (Windows) and file:///Users/foo.png (macOS/Linux)
        let without_host = rest.strip_prefix("localhost").unwrap_or(rest);
        let decoded = percent_decode_path(without_host);
        #[cfg(windows)]
        {
            let win_path = decoded.strip_prefix('/').unwrap_or(&decoded);
            if win_path.len() >= 2 && win_path.as_bytes()[1] == b':' {
                return PathBuf::from(win_path.replace('/', "\\"));
            }
        }
        return PathBuf::from(decoded);
    }
    PathBuf::from(trimmed)
}

fn percent_decode_path(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(val) = u8::from_str_radix(hex, 16) {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Serves a local image file (strictly image extensions only, <= 20 MiB) so Markdown
/// image references like `![Render](file:///D:/TestJarvis/screenshot.png)` render inline in Chat.
pub(super) async fn workspace_image(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<WorkspaceImageQuery>,
) -> impl IntoResponse {
    use axum::http::{header, HeaderMap, HeaderValue};

    let candidate = normalize_local_image_path(&q.path);
    let resolved = if candidate.is_absolute() {
        candidate
    } else {
        match resolve_workspace_root(&rt, q.root.as_deref()) {
            Ok(root) => root.join(&candidate),
            Err(err) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
            }
        }
    };

    let canon = match fs::canonicalize(&resolved) {
        Ok(p) if p.is_file() => p,
        Ok(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "target path is not a file" })),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "image file not found" })),
            )
                .into_response();
        }
    };

    let Some(ext) = canon.extension().and_then(|e| e.to_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "only image files may be served by this endpoint" })),
        )
            .into_response();
    };
    let Some(mime) = image_mime_for_extension(ext) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("unsupported image extension `.{ext}`") })),
        )
            .into_response();
    };

    let meta = match fs::metadata(&canon) {
        Ok(m) => m,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to stat image: {err}") })),
            )
                .into_response();
        }
    };
    if meta.len() > crate::attachment_store::MAX_ATTACHMENT_BYTES as u64 {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "image exceeds 20 MB limit" })),
        )
            .into_response();
    }

    let bytes = match fs::read(&canon) {
        Ok(b) => b,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to read image: {err}") })),
            )
                .into_response();
        }
    };

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=300"),
    );
    (StatusCode::OK, headers, bytes).into_response()
}

pub(super) async fn workspace_diff(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<WorkspaceFileQuery>,
) -> impl IntoResponse {
    let root = match resolve_workspace_root(&rt, q.root.as_deref()) {
        Ok(r) => r,
        Err(err) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
        }
    };
    let rel = q.path.trim().trim_start_matches(['/', '\\']).replace('\\', "/");
    if rel.is_empty() || rel.contains("..") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid relative file path" })),
        )
            .into_response();
    }

    // Try unstaged diff first, then staged diff, then synthesize added diff for untracked files
    let unstaged = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::process::Command::new("git")
            .args(["diff", "--no-color", "--", &rel])
            .current_dir(&root)
            .output(),
    )
    .await;

    let mut diff_text = match unstaged {
        Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout).to_string(),
        _ => String::new(),
    };

    if diff_text.trim().is_empty() {
        if let Ok(Ok(out)) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::process::Command::new("git")
                .args(["diff", "--cached", "--no-color", "--", &rel])
                .current_dir(&root)
                .output(),
        )
        .await
        {
            if out.status.success() {
                diff_text = String::from_utf8_lossy(&out.stdout).to_string();
            }
        }
    }

    if diff_text.trim().is_empty() {
        if let Ok(target) = resolve_contained_path(&root, &rel) {
            if target.is_file() {
                if let Ok(bytes) = fs::read(&target) {
                    let slice = &bytes[..bytes.len().min(128 * 1024)];
                    if !slice.iter().take(4096).any(|&b| b == 0) {
                        let text = String::from_utf8_lossy(slice);
                        let lines: Vec<String> = text.lines().map(|l| format!("+{l}")).collect();
                        diff_text = format!(
                            "--- /dev/null\n+++ b/{rel}\n@@ -0,0 +1,{} @@\n{}",
                            lines.len(),
                            lines.join("\n")
                        );
                    }
                }
            }
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "path": rel,
            "diff": diff_text,
        })),
    )
        .into_response()
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PickFolderRequest {
    #[serde(default)]
    initial_dir: Option<String>,
    #[serde(default)]
    title: Option<String>,
}

pub(super) async fn workspace_pick_folder(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<PickFolderRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let initial_dir = req
        .initial_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| Some(rt.current_default_working_directory()));
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Select Working Directory")
        .to_string();

    let result = tokio::task::spawn_blocking(move || pick_folder_native(initial_dir, &title)).await;
    match result {
        Ok(Ok(Some(path))) => (
            StatusCode::OK,
            Json(json!({ "path": path, "canceled": false })),
        )
            .into_response(),
        Ok(Ok(None)) => (
            StatusCode::OK,
            Json(json!({ "path": serde_json::Value::Null, "canceled": true })),
        )
            .into_response(),
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("folder picker task failed: {err}") })),
        )
            .into_response(),
    }
}

#[cfg(target_os = "windows")]
fn pick_folder_native(initial_dir: Option<String>, title: &str) -> Result<Option<String>, String> {
    use std::process::Command;

    let safe_title = title.replace('\'', "''");
    let safe_init = initial_dir
        .as_deref()
        .filter(|p| std::path::Path::new(p).is_dir())
        .map(|p| p.replace('\'', "''"))
        .unwrap_or_default();

    // Use modern Windows Explorer file/folder picker dialog via System.Windows.Forms in STA mode
    let ps_script = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         Add-Type -AssemblyName System.Windows.Forms; \
         [System.Windows.Forms.Application]::EnableVisualStyles(); \
         $owner = New-Object System.Windows.Forms.Form; \
         $owner.TopMost = $true; \
         $owner.StartPosition = 'CenterScreen'; \
         $owner.ShowInTaskbar = $false; \
         $owner.Opacity = 0; \
         $owner.Show(); \
         $owner.Activate(); \
         $dlg = New-Object System.Windows.Forms.OpenFileDialog; \
         $dlg.Title = '{safe_title}'; \
         $dlg.ValidateNames = $false; \
         $dlg.CheckFileExists = $false; \
         $dlg.CheckPathExists = $true; \
         $dlg.FileName = 'Select Folder'; \
         $init = '{safe_init}'; \
         if ($init -and (Test-Path -LiteralPath $init -PathType Container)) {{ $dlg.InitialDirectory = $init }}; \
         $res = $dlg.ShowDialog($owner); \
         $owner.Close(); \
         $owner.Dispose(); \
         if ($res -eq [System.Windows.Forms.DialogResult]::OK) {{ \
           $chosen = [System.IO.Path]::GetDirectoryName($dlg.FileName); \
           if ($chosen) {{ Write-Output $chosen }} \
         }}"
    );

    let output = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", &ps_script])
        .output()
        .map_err(|e| format!("failed to launch native folder picker: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "native folder picker exited with error".to_string()
        } else {
            stderr
        });
    }

    let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if picked.is_empty() {
        Ok(None)
    } else {
        Ok(Some(picked))
    }
}

#[cfg(target_os = "macos")]
fn pick_folder_native(initial_dir: Option<String>, title: &str) -> Result<Option<String>, String> {
    use std::process::Command;
    let safe_title = title.replace('"', "\\\"");
    let script = match initial_dir.filter(|p| std::path::Path::new(p).is_dir()) {
        Some(dir) => format!(
            "POSIX path of (choose folder with prompt \"{}\" default location POSIX file \"{}\")",
            safe_title,
            dir.replace('"', "\\\"")
        ),
        None => format!("POSIX path of (choose folder with prompt \"{}\")", safe_title),
    };
    let output = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map_err(|e| format!("failed to launch folder picker: {e}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!picked.is_empty()).then_some(picked))
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn pick_folder_native(initial_dir: Option<String>, title: &str) -> Result<Option<String>, String> {
    use std::process::Command;
    let mut cmd = Command::new("zenity");
    cmd.args(["--file-selection", "--directory", "--title", title]);
    if let Some(dir) = initial_dir.filter(|p| std::path::Path::new(p).is_dir()) {
        cmd.arg(format!("--filename={dir}/"));
    }
    let output = cmd
        .output()
        .map_err(|e| format!("failed to launch folder picker (zenity): {e}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((!picked.is_empty()).then_some(picked))
}
