use crate::db::threads::is_main_stream_thread_id;
use crate::db::CreateThreadOptions;
use crate::missions::MissionService;
use crate::state::AgentRuntime;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::{
    CreateMessageRequest, PromoteThreadToMissionRequest, ThreadRecord, UpdateThreadRequest,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

fn thread_to_json(thread: &ThreadRecord) -> Value {
    let mut val = serde_json::to_value(thread).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "is_main_stream".to_string(),
            Value::Bool(is_main_stream_thread_id(&thread.id)),
        );
    }
    val
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateThreadRequest {
    agent_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    working_directory: Option<String>,
    #[serde(default)]
    permission_mode: Option<String>,
    #[serde(default)]
    agent_mode: Option<String>,
    #[serde(default)]
    enabled_mcp_servers: Option<Vec<String>>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CancelThreadRequest {
    #[serde(default)]
    reason: Option<String>,
}

pub(super) async fn list_threads(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.list_threads() {
        Ok(threads) => {
            let payload: Vec<Value> = threads.iter().map(thread_to_json).collect();
            (StatusCode::OK, Json(Value::Array(payload))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn get_or_create_main_stream(
    State(rt): State<Arc<AgentRuntime>>,
) -> impl IntoResponse {
    let default_mcp = rt
        .get_agent("jarvis")
        .ok()
        .filter(|a| !a.meta.mcp_servers.is_empty())
        .map(|a| a.meta.mcp_servers)
        .unwrap_or_else(|| rt.default_chat_mcp_names());
    let default_dir = rt.current_default_working_directory();

    match rt
        .db
        .get_or_create_main_stream_thread(Some(&default_dir), &default_mcp)
    {
        Ok(thread) => (StatusCode::OK, Json(thread_to_json(&thread))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn create_thread(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<CreateThreadRequest>,
) -> impl IntoResponse {
    let agent_id = req.agent_id.trim();
    if agent_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "agent_id is required" })),
        )
            .into_response();
    }

    let title = req
        .title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            if agent_id == "jarvis" {
                "New thread".to_string()
            } else {
                rt.get_agent(agent_id)
                    .map(|a| a.meta.name)
                    .unwrap_or_else(|_| "New thread".to_string())
            }
        });

    let opts = CreateThreadOptions {
        harness: req.harness,
        working_directory: req.working_directory,
        permission_mode: req.permission_mode,
        agent_mode: req.agent_mode,
        enabled_mcp_servers: req.enabled_mcp_servers,
        model: req.model,
    };
    let default_mcp = rt
        .get_agent(agent_id)
        .ok()
        .filter(|a| !a.meta.mcp_servers.is_empty())
        .map(|a| a.meta.mcp_servers)
        .unwrap_or_else(|| rt.default_chat_mcp_names());

    let default_dir = rt.current_default_working_directory();
    match rt.db.create_thread_with_options(
        agent_id,
        &title,
        opts,
        Some(&default_dir),
        &default_mcp,
    ) {
        Ok(thread) => (StatusCode::OK, Json(thread_to_json(&thread))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

fn effective_harness_permission_mode_for_thread(
    rt: &AgentRuntime,
    thread: &ThreadRecord,
) -> &'static str {
    let Ok(agent) = rt.get_agent(&thread.agent_id) else {
        // Fail closed when the owning agent definition cannot be resolved.
        return "manual";
    };
    let mission_tier = thread
        .mission_id
        .as_deref()
        .and_then(|mid| rt.db.get_mission(mid).ok().flatten())
        .filter(|m| {
            !matches!(
                m.status,
                jarvis_core::MissionStatus::Completed
                    | jarvis_core::MissionStatus::Failed
                    | jarvis_core::MissionStatus::Canceled
            )
        })
        .map(|m| m.autonomy_tier);
    let workdir = thread
        .working_directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| rt.current_default_working_directory());
    let (spec, _) =
        rt.resolve_capability_spec_for_thread(&agent, thread, mission_tier, &workdir, false);
    rt.policy.effective_harness_permission_mode(&spec)
}

pub(super) async fn update_thread(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    Json(req): Json<UpdateThreadRequest>,
) -> impl IntoResponse {
    let mode_changed = req.permission_mode.is_some() || req.agent_mode.is_some();
    match rt.db.update_thread(&thread_id, &req) {
        Ok(Some(thread)) => {
            if mode_changed {
                if let Some(session_id) = thread.harness_session_id.as_deref() {
                    let effective_pm = effective_harness_permission_mode_for_thread(&rt, &thread);
                    let _ = rt
                        .harness
                        .configure_session(
                            session_id,
                            Some(effective_pm),
                            Some(&thread.agent_mode),
                        )
                        .await;
                }
            }
            (StatusCode::OK, Json(thread_to_json(&thread))).into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("thread `{thread_id}` not found") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_thread(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
) -> impl IntoResponse {
    if is_main_stream_thread_id(&thread_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "deleted": false,
                "id": thread_id,
                "error": "The Jarvis Main Stream thread is permanent and cannot be deleted.",
            })),
        )
            .into_response();
    }

    match rt.delete_thread(&thread_id).await {
        Ok(Some(_)) => {
            rt.browser.dispose_thread_context(&thread_id).await;
            (
                StatusCode::OK,
                Json(json!({ "deleted": true, "id": thread_id })),
            )
                .into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "deleted": false,
                "id": thread_id,
                "error": format!("thread `{thread_id}` not found"),
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn list_messages(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
) -> impl IntoResponse {
    match rt.db.list_messages(&thread_id, 200) {
        Ok(msgs) => (StatusCode::OK, Json(json!(msgs))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn get_thread_usage(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
) -> impl IntoResponse {
    match rt.db.get_thread_usage(&thread_id) {
        Ok(usage) => (StatusCode::OK, Json(json!(usage))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn post_message(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    Json(req): Json<CreateMessageRequest>,
) -> impl IntoResponse {
    match rt
        .handle_user_reply_with_target(
            &thread_id,
            &req.content,
            req.dry_run,
            req.attachments,
            req.target_agent_id,
        )
        .await
    {
        Ok(run) => (StatusCode::OK, Json(json!(run))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn cancel_thread_runs(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    body: Option<Json<CancelThreadRequest>>,
) -> impl IntoResponse {
    let reason = body.and_then(|Json(r)| r.reason);
    let canceled_run_ids = rt.cancel_thread_runs(&thread_id, reason);
    (
        StatusCode::OK,
        Json(json!({
            "thread_id": thread_id,
            "status": "canceled",
            "canceled_run_ids": canceled_run_ids,
            "canceled_task_ids": [],
        })),
    )
}

pub(super) async fn promote_thread_to_mission(
    State(rt): State<Arc<AgentRuntime>>,
    Path(thread_id): Path<String>,
    body: Option<Json<PromoteThreadToMissionRequest>>,
) -> impl IntoResponse {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let svc = MissionService::new(Arc::clone(&rt));
    match svc.promote_thread(&thread_id, req).await {
        Ok(resp) => (StatusCode::CREATED, Json(json!(resp))).into_response(),
        Err(err) => {
            let msg = err.to_string();
            let status = if msg.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::EventBus;
    use crate::db::Database;
    use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
    use crate::mcp_store::McpStore;
    use crate::wiki::KnowledgeBase;
    use anyhow::Result;
    use async_trait::async_trait;
    use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
    use std::fs;
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    type ConfiguredSessionCall = (String, Option<String>, Option<String>);

    struct RecordingHarness {
        configured: Mutex<Vec<ConfiguredSessionCall>>,
    }

    impl RecordingHarness {
        fn new() -> Self {
            Self {
                configured: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<ConfiguredSessionCall> {
            self.configured
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }
    }

    #[async_trait]
    impl AgentHarness for RecordingHarness {
        fn name(&self) -> &str {
            "copilot"
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                filesystem: false,
                shell: false,
                mcp: false,
                subagents: false,
                streaming: false,
                approvals: false,
                clarifications: false,
                infinite_sessions: false,
            }
        }
        async fn list_builtin_tools(&self) -> Result<Vec<HarnessToolSummary>> {
            Ok(Vec::new())
        }
        async fn send_turn(
            &self,
            req: HarnessTurnRequest,
            _tx: mpsc::UnboundedSender<HarnessEvent>,
        ) -> Result<HarnessTurnResult> {
            Ok(HarnessTurnResult {
                session_id: req.session_id,
                content: "ok".to_string(),
                reasoning_text: None,
                already_committed: false,
                tool_executions: Vec::new(),
            })
        }
        async fn respond_permission(
            &self,
            _: &str,
            _: bool,
            _: &str,
            _: Option<String>,
        ) -> Result<()> {
            Ok(())
        }
        async fn configure_session(
            &self,
            session_id: &str,
            permission_mode: Option<&str>,
            agent_mode: Option<&str>,
        ) -> Result<()> {
            if let Ok(mut g) = self.configured.lock() {
                g.push((
                    session_id.to_string(),
                    permission_mode.map(str::to_string),
                    agent_mode.map(str::to_string),
                ));
            }
            Ok(())
        }
        async fn respond_user_input(&self, _: &str, _: String, _: bool, _: bool) -> Result<()> {
            Ok(())
        }
        async fn respond_tool_invocation(
            &self,
            _: &str,
            _: bool,
            _: String,
            _: Option<String>,
        ) -> Result<()> {
            Ok(())
        }
        async fn cancel_session(&self, _: &str, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        async fn delete_session(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn update_thread_clamps_harness_permission_mode_for_restricted_agents() {
        let dir = std::env::temp_dir().join(format!(
            "jarvis-api-threads-policy-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

        // 1. Read-only Observe sentinel
        let sentinel_dir = dir.join("agents").join("readonly-sentinel");
        fs::create_dir_all(&sentinel_dir).unwrap();
        fs::write(
            sentinel_dir.join("AGENT.md"),
            "---\nid: readonly-sentinel\nname: Readonly Sentinel\nversion: 1.0.0\ndescription: Read only observer\nenabled: true\nautonomy_tier: observe\ntriggers:\n  - type: manual\npermissions:\n  network: none\n  filesystem: read-only\n  execution: sandbox-only\n---\n\n# Readonly Sentinel\n",
        )
        .unwrap();

        // 2. Full-access Execute agent
        let jarvis_dir = dir.join("agents").join("jarvis");
        fs::create_dir_all(&jarvis_dir).unwrap();
        fs::write(
            jarvis_dir.join("AGENT.md"),
            "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary orchestrator\nenabled: true\ntriggers:\n  - type: manual\npermissions:\n  network: open\n  filesystem: full-access\n  execution: host-allowed\n---\n\n# Jarvis\n",
        )
        .unwrap();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store =
            Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
        let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
        let recording = Arc::new(RecordingHarness::new());
        let harness: Arc<dyn AgentHarness> = recording.clone();
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db.clone(),
            bus,
            harness,
            mcp_store,
            kb,
            agents,
        ));

        // Thread owned by ReadOnly/Observe sentinel with active harness session
        let sentinel_thread = db
            .create_thread("readonly-sentinel", "Sentinel Thread")
            .unwrap();
        db.set_thread_harness_session_id(&sentinel_thread.id, Some("sess-sentinel"))
            .unwrap();

        let resp = update_thread(
            State(Arc::clone(&rt)),
            Path(sentinel_thread.id.clone()),
            Json(UpdateThreadRequest {
                title: None,
                working_directory: None,
                permission_mode: Some("allow-all".to_string()),
                agent_mode: None,
                enabled_mcp_servers: None,
                model: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);

        // Thread owned by full-access Jarvis with active harness session
        let jarvis_thread = db.create_thread("jarvis", "Jarvis Thread").unwrap();
        db.set_thread_harness_session_id(&jarvis_thread.id, Some("sess-jarvis"))
            .unwrap();

        let resp2 = update_thread(
            State(Arc::clone(&rt)),
            Path(jarvis_thread.id.clone()),
            Json(UpdateThreadRequest {
                title: None,
                working_directory: None,
                permission_mode: Some("allow-all".to_string()),
                agent_mode: None,
                enabled_mcp_servers: None,
                model: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(resp2.status(), StatusCode::OK);

        // Ephemeral researcher swarm worker thread (backed by agent_id = "jarvis")
        let swarm_coord = db.create_thread("jarvis", "Swarm Coord").unwrap();
        let swarm = db
            .create_swarm(
                "Security Audit Swarm",
                "Audit dependencies",
                Some(swarm_coord.id.as_str()),
                Some(dir.to_string_lossy().as_ref()),
            )
            .unwrap();
        let worker_thread = db
            .create_thread("jarvis", "[Swarm] Researcher Worker")
            .unwrap();
        db.set_thread_harness_session_id(&worker_thread.id, Some("sess-swarm-worker"))
            .unwrap();
        db.add_swarm_worker_with_archetype(
            &swarm.id,
            "researcher-1",
            "jarvis",
            Some(jarvis_core::ArchetypeId::Researcher),
            "Researcher",
            None,
            "shared",
            None,
            &worker_thread.id,
        )
        .unwrap();

        let resp3 = update_thread(
            State(Arc::clone(&rt)),
            Path(worker_thread.id.clone()),
            Json(UpdateThreadRequest {
                title: None,
                working_directory: None,
                permission_mode: Some("allow-all".to_string()),
                agent_mode: None,
                enabled_mcp_servers: None,
                model: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(resp3.status(), StatusCode::OK);

        let calls = recording.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0, "sess-sentinel");
        assert_eq!(
            calls[0].1.as_deref(),
            Some("manual"),
            "ReadOnly/Observe agent MUST remain clamped to manual on live configure_session"
        );
        assert_eq!(calls[1].0, "sess-jarvis");
        assert_eq!(
            calls[1].1.as_deref(),
            Some("allow-all"),
            "Full-access Execute orchestrator may configure allow-all"
        );
        assert_eq!(calls[2].0, "sess-swarm-worker");
        assert_eq!(
            calls[2].1.as_deref(),
            Some("manual"),
            "Ephemeral swarm worker thread (even with agent_id=jarvis) MUST stay clamped to manual on live PATCH"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn browser_isolation_endpoint_and_delete_thread_cleanup() {
        use axum::body::Body;
        use axum::http::{Method, Request};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let dir = std::env::temp_dir().join(format!(
            "jarvis-api-threads-iso-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store =
            Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
        let recording = Arc::new(RecordingHarness::new());
        let harness: Arc<dyn AgentHarness> = recording;
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db.clone(),
            bus,
            harness,
            mcp_store,
            kb,
            Vec::new(),
        ));

        let thread = db.create_thread("jarvis", "Isolated Account Thread").unwrap();
        let router = crate::api::build_router(Arc::clone(&rt));

        // 1. Empty thread_id is rejected with 400
        let bad_resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/browser/isolation")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "thread_id": "   ", "isolated": true }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        // 2. Enabling isolation via POST /api/browser/isolation returns expected JSON contract
        let enable_resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/browser/isolation")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "thread_id": thread.id, "isolated": true }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(enable_resp.status(), StatusCode::OK);
        let enable_bytes = enable_resp.into_body().collect().await.unwrap().to_bytes();
        let enable_json: Value = serde_json::from_slice(&enable_bytes).unwrap();
        assert_eq!(enable_json.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            enable_json.get("thread_id").and_then(|v| v.as_str()),
            Some(thread.id.as_str())
        );
        assert_eq!(
            enable_json.get("isolated").and_then(|v| v.as_bool()),
            Some(true)
        );
        let iso_list = enable_json
            .pointer("/status/isolated_threads")
            .and_then(|v| v.as_array())
            .expect("status.isolated_threads must be an array");
        assert!(iso_list.iter().any(|v| v.as_str() == Some(thread.id.as_str())));
        assert!(rt.browser.is_thread_isolated(&thread.id));

        // 3. Deleting the thread cleans up its isolated session state
        let del_resp = router
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/threads/{}", thread.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_resp.status(), StatusCode::OK);
        assert!(
            !rt.browser.is_thread_isolated(&thread.id),
            "DELETE /api/threads/:id must dispose and clear thread isolation"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
