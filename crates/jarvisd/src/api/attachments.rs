use crate::attachment_store::{
    attachments_root_for_db, content_type_for_download, is_safe_id, parse_data_url_or_base64,
    resolve_attachment_file, save_attachment_bytes, AttachmentError, UPLOAD_BODY_LIMIT_BYTES,
};
use crate::state::AgentRuntime;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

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

fn attachment_error_response(err: AttachmentError) -> Response {
    match err {
        AttachmentError::BadRequest(msg) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response()
        }
        AttachmentError::PayloadTooLarge(msg) => (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": msg })),
        )
            .into_response(),
        AttachmentError::NotFound(msg) => {
            (StatusCode::NOT_FOUND, Json(json!({ "error": msg }))).into_response()
        }
        AttachmentError::Internal(msg) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": msg })),
        )
            .into_response(),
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

async fn upload_attachment(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    Json(req): Json<UploadAttachmentRequest>,
) -> impl IntoResponse {
    if !is_safe_id(&thread_id) {
        return attachment_error_response(AttachmentError::BadRequest(
            "invalid thread_id".to_string(),
        ));
    }

    let tid_lookup = thread_id.clone();
    match rt
        .db
        .read_blocking(move |db| db.get_thread(&tid_lookup))
        .await
    {
        Ok(Some(_)) => {}
        Ok(None) => {
            return attachment_error_response(AttachmentError::NotFound(format!(
                "thread `{thread_id}` not found"
            )));
        }
        Err(err) => {
            return attachment_error_response(AttachmentError::Internal(err.to_string()));
        }
    }

    let root = attachments_root_for_db(&rt.cfg.daemon.db_path);
    let save_res = tokio::task::spawn_blocking(move || -> Result<_, AttachmentError> {
        let (parsed_mime, bytes) = if req.data_base64.is_some() || req.data_url.is_some() {
            parse_data_url_or_base64(req.data_base64.as_deref(), req.data_url.as_deref())?
        } else if let Some(text) = req.text.as_deref() {
            (Some("text/plain".to_string()), text.as_bytes().to_vec())
        } else {
            return Err(AttachmentError::BadRequest(
                "attachment upload requires `data_base64` (or `text` for pasted_text)".to_string(),
            ));
        };

        let effective_mime = if !req.mime_type.trim().is_empty() {
            req.mime_type.clone()
        } else {
            parsed_mime.unwrap_or_default()
        };

        save_attachment_bytes(
            &root,
            &thread_id,
            &req.name,
            &effective_mime,
            &bytes,
            req.kind.as_deref(),
            req.source,
            req.preview_text,
            req.line_count,
        )
    })
    .await;

    match save_res {
        Ok(Ok(record)) => (StatusCode::CREATED, Json(record)).into_response(),
        Ok(Err(err)) => attachment_error_response(err),
        Err(err) => attachment_error_response(AttachmentError::Internal(format!(
            "attachment upload worker task failed: {err}"
        ))),
    }
}

async fn download_attachment(
    State(rt): State<Arc<AgentRuntime>>,
    Path((thread_id, attachment_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let root = attachments_root_for_db(&rt.cfg.daemon.db_path);
    let aid_for_err = attachment_id.clone();
    let resolve_res = tokio::task::spawn_blocking(move || {
        resolve_attachment_file(&root, &thread_id, &attachment_id)
    })
    .await;

    let (file_path, file_name) = match resolve_res {
        Ok(Ok(Some(found))) => found,
        Ok(Ok(None)) => {
            return attachment_error_response(AttachmentError::NotFound(format!(
                "attachment `{aid_for_err}` not found"
            )));
        }
        Ok(Err(err)) => return attachment_error_response(err),
        Err(err) => {
            return attachment_error_response(AttachmentError::Internal(format!(
                "attachment resolve worker task failed: {err}"
            )));
        }
    };

    let bytes = match tokio::fs::read(&file_path).await {
        Ok(b) => b,
        Err(err) => {
            return attachment_error_response(AttachmentError::Internal(format!(
                "failed to read attachment: {err}"
            )));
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
    use crate::attachment_store::MAX_ATTACHMENT_BYTES;
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::copilot::CopilotSdkHarness;
    use crate::mcp_store::McpStore;
    use crate::secrets::SecretStore;
    use crate::wiki::KnowledgeBase;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
    use base64::Engine;
    use http_body_util::BodyExt;
    use jarvis_core::{AttachmentRecord, JarvisConfig};
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path as StdPath, PathBuf};
    use std::sync::RwLock as StdRwLock;
    use tower::ServiceExt;
    use uuid::Uuid;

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
        assert!(record
            .path
            .as_deref()
            .map(|p| StdPath::new(p).is_file())
            .unwrap_or(false));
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
        let paste_rec: AttachmentRecord = serde_json::from_slice(
            &paste_resp.into_body().collect().await.unwrap().to_bytes(),
        )
        .unwrap();
        assert_eq!(paste_rec.kind, "pasted_text");
        assert!(paste_rec.path.as_deref().unwrap().ends_with(".txt"));
        assert_eq!(paste_rec.line_count, Some(3));
        assert!(paste_rec
            .preview_text
            .as_deref()
            .unwrap()
            .contains("line 1"));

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
        fs::write(dir.join("secret.txt"), "top-secret").unwrap();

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

    #[tokio::test]
    async fn upload_rejects_when_per_thread_quota_exceeded() {
        let (app, rt, dir) = build_test_app();
        let thread = rt.db.create_thread("jarvis", "Quota Test").unwrap();
        let root = attachments_root_for_db(&rt.cfg.daemon.db_path);
        let thread_dir = root.join(&thread.id);
        fs::create_dir_all(&thread_dir).unwrap();

        // Pre-fill the thread directory to the exact per-thread quota using a sparse file
        let filler = fs::File::create(thread_dir.join("existing-quota-filler.bin")).unwrap();
        filler
            .set_len(crate::attachment_store::MAX_THREAD_ATTACHMENT_BYTES)
            .unwrap();
        drop(filler);

        let upload_req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/threads/{}/attachments", thread.id))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "overflow.txt",
                    "mime_type": "text/plain",
                    "data_base64": BASE64_STANDARD.encode(b"over quota")
                })
                .to_string(),
            ))
            .unwrap();

        let resp = app.clone().oneshot(upload_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

        let _ = fs::remove_dir_all(&dir);
    }
}
