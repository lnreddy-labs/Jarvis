use super::normalize_opt_string;
use crate::state::AgentRuntime;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::{
    BusEvent, CaptureToWikiRequest, CaptureToWikiResponse, ContextZone, CorrelationContext,
    EventKind, MemoryCategory, MemoryVisibility, RunRecord, UpsertContinuityMemory,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub(super) struct SaveMemoryRequest {
    #[serde(default = "default_memory_scope")]
    scope: String,
    key: String,
    value: String,
}

fn default_memory_scope() -> String {
    "global".to_string()
}

#[derive(Debug, Deserialize)]
pub(super) struct SearchMemoryRequest {
    query: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default = "default_search_limit")]
    limit: usize,
}

fn default_search_limit() -> usize {
    8
}

#[derive(Debug, Deserialize)]
pub(super) struct KbPageQuery {
    path: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct SaveKbPageRequest {
    path: String,
    content: String,
    #[serde(default)]
    log_note: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestoreKbPageRequest {
    #[serde(default)]
    trash_id: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    overwrite: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct IngestKbRawRequest {
    title: String,
    #[serde(default)]
    source: Option<String>,
    content: String,
    #[serde(default)]
    compile_with_jarvis: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct SearchKbRequest {
    query: String,
    #[serde(default = "default_kb_search_limit")]
    limit: usize,
}

fn default_kb_search_limit() -> usize {
    20
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct LintKbRequest {
    #[serde(default)]
    fix_with_jarvis: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct QueryKbRequest {
    question: String,
    #[serde(default)]
    file_back: bool,
}

pub(super) async fn list_memory(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.db.list_all_memories(200) {
        Ok(records) => (StatusCode::OK, Json(json!(records))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

fn infer_continuity_category_from_key(key: &str) -> (MemoryCategory, &'static str) {
    let lower = key.trim().to_ascii_lowercase();
    if lower.starts_with("user.") {
        (MemoryCategory::Identity, "profile")
    } else if lower.starts_with("pref.") {
        (MemoryCategory::Identity, "preference")
    } else if lower.starts_with("workflow.") {
        (MemoryCategory::Procedural, "workflow")
    } else if lower.starts_with("goal.") {
        (MemoryCategory::Goal, "goal")
    } else {
        (MemoryCategory::Semantic, "fact")
    }
}

pub(super) async fn save_memory(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SaveMemoryRequest>,
) -> impl IntoResponse {
    let key = req.key.trim();
    if key.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "memory key is required" })),
        )
            .into_response();
    }
    let scope = if req.scope.trim().is_empty() {
        "global"
    } else {
        req.scope.trim()
    };

    let clean_key_owned = crate::continuity::collector::sanitize_text(key);
    let clean_key = clean_key_owned.trim();
    if clean_key.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "memory key is required" })),
        )
            .into_response();
    }
    let clean_value = crate::continuity::collector::sanitize_text(&req.value);

    let scope_owned = scope.to_string();
    let key_owned = clean_key.to_string();
    let val_owned = clean_value.clone();
    match rt
        .db
        .write_blocking(move |db| db.upsert_memory_record(&scope_owned, &key_owned, &val_owned))
        .await
    {
        Ok(record) => {
            let is_specialist_scoped =
                scope.starts_with("agent:") || scope.starts_with("mission:");
            let mirrored = if is_specialist_scoped {
                None
            } else {
                let _ = rt.kb.upsert_remembered_fact(scope, clean_key, &clean_value);
                Some("wiki/preferences/remembered-facts.md")
            };

            let continuity_cfg = rt.continuity_config();
            if continuity_cfg.enabled {
                let (category, subtype) = infer_continuity_category_from_key(clean_key);
                let zone = if is_specialist_scoped {
                    ContextZone::Global
                } else {
                    ContextZone::from_str_loose(&continuity_cfg.default_zone)
                };
                let visibility = if is_specialist_scoped {
                    Some(MemoryVisibility::SpecialistOnly)
                } else {
                    Some(MemoryVisibility::Orchestrator)
                };
                let _ = rt
                    .continuity
                    .remember(UpsertContinuityMemory {
                        category,
                        subtype: subtype.to_string(),
                        zone,
                        scope: scope.to_string(),
                        visibility,
                        title: clean_key.to_string(),
                        content: clean_value,
                        tags: vec![
                            "legacy_memory_save".to_string(),
                            format!("memory_key:{clean_key}"),
                        ],
                        structured: Some(json!({ "legacy_key": clean_key })),
                        pinned: None,
                        confidence: Some(0.9),
                        salience: None,
                        due_at: None,
                        source_kind: Some("api_memory_save".to_string()),
                        source_thread_id: None,
                        source_run_id: None,
                        source_mission_id: None,
                        wiki_path: mirrored.map(str::to_string),
                        supersedes_id: None,
                    })
                    .await;
            }

            (StatusCode::OK, Json(json!(record))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn search_memory(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SearchMemoryRequest>,
) -> impl IntoResponse {
    let limit = req.limit.clamp(1, 50);
    match rt
        .db
        .search_memories(&req.query, req.scope.as_deref(), limit)
    {
        Ok(entries) => {
            let results: Vec<_> = entries
                .into_iter()
                .map(|entry| {
                    json!({
                        "entry": entry,
                        "score": 1.0,
                        "mode": "lexical",
                    })
                })
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "query": req.query,
                    "model": "lexical",
                    "results": results,
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_memory(
    State(rt): State<Arc<AgentRuntime>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let legacy_meta = rt.db.get_legacy_memory_scope_key(&id).ok().flatten();
    match rt.db.delete_memory(&id) {
        Ok(deleted) => {
            if deleted {
                if let Some((scope, key)) = legacy_meta {
                    if let Ok(cids) = rt
                        .db
                        .find_active_continuity_memory_ids_for_key(Some(&scope), &key)
                    {
                        for cid in cids {
                            let _ = rt.continuity.forget(&cid).await;
                        }
                    }
                }
            }
            (
                StatusCode::OK,
                Json(json!({ "deleted": deleted, "id": id })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn kb_overview(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.kb.overview() {
        Ok(ov) => (StatusCode::OK, Json(json!(ov))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn kb_read_page(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<KbPageQuery>,
) -> impl IntoResponse {
    match rt.kb.read_page(&q.path) {
        Ok(page) => (StatusCode::OK, Json(json!(page))).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn kb_write_page(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SaveKbPageRequest>,
) -> impl IntoResponse {
    match rt
        .kb
        .write_wiki_page(&req.path, &req.content, req.log_note.as_deref())
    {
        Ok(page) => (StatusCode::OK, Json(json!(page))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn kb_delete_page(
    State(rt): State<Arc<AgentRuntime>>,
    Query(q): Query<KbPageQuery>,
) -> impl IntoResponse {
    match rt.kb.delete_page(&q.path) {
        Ok(Some(entry)) => (
            StatusCode::OK,
            Json(json!({
                "deleted": true,
                "recoverable": true,
                "path": entry.original_path,
                "trash_id": entry.trash_id,
                "entry": entry,
            })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::OK,
            Json(json!({
                "deleted": false,
                "recoverable": true,
                "path": q.path,
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn kb_list_trash(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.kb.list_deleted_pages() {
        Ok(entries) => (
            StatusCode::OK,
            Json(json!({
                "count": entries.len(),
                "entries": entries,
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

pub(super) async fn kb_restore_page(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<RestoreKbPageRequest>,
) -> impl IntoResponse {
    let target = req
        .trash_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    let Some(target) = target else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "provide `trash_id` or `path` to restore" })),
        )
            .into_response();
    };
    match rt.kb.restore_page(target, req.overwrite) {
        Ok(page) => (
            StatusCode::OK,
            Json(json!({
                "restored": true,
                "page": page,
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn kb_ingest_raw(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<IngestKbRawRequest>,
) -> impl IntoResponse {
    let page = match rt
        .kb
        .ingest_raw_source(&req.title, req.source.as_deref(), &req.content)
    {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let mut run_info: Option<RunRecord> = None;
    if req.compile_with_jarvis {
        let root_dir = rt.kb.root_dir_display();
        let prompt = kb_compile_prompt(&root_dir, &page.path);
        if let Ok(run) = rt
            .trigger_agent_with_fresh_thread(
                "jarvis",
                Some(prompt),
                None,
                Some(true),
                "kb_ingest",
                CorrelationContext::root(),
                false,
                Vec::new(),
            )
            .await
        {
            let _ = rt.db.update_thread_title_preserve_time(
                &run.thread_id,
                &format!("KB Ingest: {}", page.title),
            );
            run_info = Some(run);
        }
    }

    (
        StatusCode::CREATED,
        Json(json!({
            "page": page,
            "run": run_info,
        })),
    )
        .into_response()
}

pub(super) async fn kb_search(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<SearchKbRequest>,
) -> impl IntoResponse {
    match rt.kb.search(&req.query, req.limit) {
        Ok(results) => (
            StatusCode::OK,
            Json(json!({
                "query": req.query,
                "results": results,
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

pub(super) async fn kb_lint(
    State(rt): State<Arc<AgentRuntime>>,
    body: Option<Json<LintKbRequest>>,
) -> impl IntoResponse {
    let report = match rt.kb.lint() {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let fix_with_jarvis = body.map(|Json(b)| b.fix_with_jarvis).unwrap_or(false);
    let mut run_info: Option<RunRecord> = None;
    if fix_with_jarvis {
        let root_dir = rt.kb.root_dir_display();
        let report_json = serde_json::to_string_pretty(&report).unwrap_or_default();
        let prompt = format!(
            "Run a Knowledge Base health lint & repair pass on `{root_dir}` following `{root_dir}/SCHEMA.md`.\n\
             Here is the automated structural lint report:\n```json\n{report_json}\n```\n\
             1. Fix broken `[[wikilinks]]` (either fix typos or create useful missing concept pages).\n\
             2. Compile any `uncompiled_raw_sources` into `wiki/` pages without modifying `raw/`.\n\
             3. Cross-link orphan pages where relevant and flag any contradictions across pages.\n\
             4. Refresh `{root_dir}/index.md` and append a `lint` entry to `{root_dir}/log.md`.\n\
             5. Summarize what you fixed."
        );
        if let Ok(run) = rt
            .trigger_agent_with_fresh_thread(
                "jarvis",
                Some(prompt),
                None,
                Some(true),
                "kb_lint",
                CorrelationContext::root(),
                false,
                Vec::new(),
            )
            .await
        {
            let _ = rt
                .db
                .update_thread_title_preserve_time(&run.thread_id, "KB Lint & Repair");
            run_info = Some(run);
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "report": report,
            "run": run_info,
        })),
    )
        .into_response()
}

pub(super) async fn kb_query(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<QueryKbRequest>,
) -> impl IntoResponse {
    let q = req.question.trim();
    if q.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "question is required" })),
        )
            .into_response();
    }
    let root_dir = rt.kb.root_dir_display();
    let file_back_instruction = if req.file_back {
        format!(
            "\n4. File the synthesized answer back into `{root_dir}/wiki/syntheses/` as a new linked Markdown page, update `{root_dir}/index.md`, and log it in `{root_dir}/log.md`."
        )
    } else {
        String::new()
    };
    let prompt = format!(
        "Answer this question using my Personal Knowledge Base at `{root_dir}`:\n\n> {q}\n\n\
         Instructions:\n\
         1. Read `{root_dir}/index.md` first to locate relevant pages.\n\
         2. Inspect the relevant `wiki/` (and `raw/` if needed) pages.\n\
         3. Provide a clear, cited synthesis referencing the exact `[[wikilinks]]` you consulted.{file_back_instruction}"
    );
    match rt
        .trigger_agent_with_fresh_thread(
            "jarvis",
            Some(prompt),
            None,
            Some(true),
            "kb_query",
            CorrelationContext::root(),
            false,
            Vec::new(),
        )
        .await
    {
        Ok(run) => {
            let short_q: String = q.chars().take(42).collect();
            let _ = rt
                .db
                .update_thread_title_preserve_time(&run.thread_id, &format!("KB Query: {short_q}"));
            (StatusCode::OK, Json(json!({ "run": run }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn kb_rebuild_index(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.kb.rebuild_index() {
        Ok(index_md) => (StatusCode::OK, Json(json!({ "index_md": index_md }))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

fn kb_compile_prompt(root_dir: &str, page_path: &str) -> String {
    format!(
        "Ingest and compile the newly added raw source `{page_path}` into my Personal Knowledge Base at `{root_dir}`.\n\
         Follow `{root_dir}/SCHEMA.md`:\n\
         1. Read `{root_dir}/{page_path}` (do NOT modify files in `raw/`).\n\
         2. Read `{root_dir}/index.md` to see existing wiki pages.\n\
         3. Create or update relevant concept/entity/project/preference Markdown pages under `{root_dir}/wiki/` with concise frontmatter (`title`, `summary`, `tags`) and Obsidian-style `[[wikilinks]]`.\n\
         4. Note any contradictions with existing knowledge.\n\
         5. Update `{root_dir}/index.md` and append a dated ingest summary entry to `{root_dir}/log.md`.\n\
         6. Reply with a concise summary of the pages created or updated."
    )
}

pub(super) async fn capture_to_wiki(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<CaptureToWikiRequest>,
) -> impl IntoResponse {
    let title = req.title.trim();
    if title.is_empty() || req.content.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "title and content are required" })),
        )
            .into_response();
    }

    let source = normalize_opt_string(req.source.clone())
        .or_else(|| {
            req.thread_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|tid| format!("jarvis-thread:{tid}"))
        })
        .unwrap_or_else(|| "quick-capture".to_string());
    let body = build_capture_body(&req);

    let page = match rt.kb.ingest_raw_source(title, Some(&source), &body) {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    rt.bus.publish_ephemeral(BusEvent::new(
        "control_plane.kb_updated",
        EventKind::CustomTopic,
        None,
        req.thread_id.clone(),
        None,
        CorrelationContext::root(),
        json!({ "path": page.path, "title": page.title, "source": "capture" }),
    ));

    let mut resp = CaptureToWikiResponse {
        saved_path: page.path.clone(),
        compiled: false,
        compile_thread_id: None,
        compile_run_id: None,
    };

    if req.compile {
        let root_dir = rt.kb.root_dir_display();
        let prompt = kb_compile_prompt(&root_dir, &page.path);
        if let Ok(run) = rt
            .trigger_agent_with_fresh_thread(
                "jarvis",
                Some(prompt),
                None,
                Some(true),
                "kb_capture",
                CorrelationContext::root(),
                false,
                Vec::new(),
            )
            .await
        {
            let _ = rt.db.update_thread_title_preserve_time(
                &run.thread_id,
                &format!("KB Capture: {}", page.title),
            );
            resp.compiled = true;
            resp.compile_thread_id = Some(run.thread_id.clone());
            resp.compile_run_id = Some(run.id.clone());
        }
    }

    (StatusCode::CREATED, Json(json!(resp))).into_response()
}

fn build_capture_body(req: &CaptureToWikiRequest) -> String {
    let mut meta_lines: Vec<String> = Vec::new();
    if let Some(cat) = req
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta_lines.push(format!("> **Suggested category:** `{cat}`"));
    }
    if let Some(tid) = req
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta_lines.push(format!("> **Captured from Jarvis thread:** `{tid}`"));
    }
    meta_lines.push(format!(
        "> **Captured at:** {}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M UTC")
    ));
    format!("{}\n\n{}", meta_lines.join("  \n"), req.content.trim())
}

pub(super) async fn kb_run_librarian(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    match rt.trigger_wiki_librarian("manual_librarian").await {
        Ok(resp) => (StatusCode::OK, Json(json!(resp))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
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
    use axum::body::to_bytes;
    use jarvis_core::{
        ContinuityQuery, HarnessCapabilities, HarnessToolSummary, JarvisConfig, MemoryStatus,
    };
    use std::fs;
    use std::path::PathBuf;
    use tokio::sync::mpsc;
    use uuid::Uuid;

    struct NoopHarness;

    #[async_trait]
    impl AgentHarness for NoopHarness {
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
                content: String::new(),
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
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<()> {
            Ok(())
        }
        async fn respond_user_input(
            &self,
            _: &str,
            _: String,
            _: bool,
            _: bool,
        ) -> Result<()> {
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

    fn make_test_runtime() -> (PathBuf, Arc<AgentRuntime>) {
        let dir = std::env::temp_dir().join(format!("jarvis-api-mem-f56-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("agents")).expect("create agents dir");
        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();
        cfg.memory.continuity.enabled = true;
        cfg.memory.continuity.llm_extraction_enabled = false;

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).expect("open db"));
        let bus = Arc::new(EventBus::new(Arc::clone(&db), 3));
        let mcp_store =
            Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).expect("mcp store"));
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).expect("open kb"));
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db,
            bus,
            Arc::new(NoopHarness),
            mcp_store,
            kb,
            Vec::new(),
        ));
        (dir, rt)
    }

    #[tokio::test]
    async fn api_memory_save_redacts_secrets_mirrors_continuity_and_delete_forgets_f5_6() {
        let (dir, rt) = make_test_runtime();

        // 1. POST /api/memory with embedded secret -> must redact across response, DB, KB, and Continuity
        let secret_resp = save_memory(
            State(Arc::clone(&rt)),
            Json(SaveMemoryRequest {
                scope: "global".to_string(),
                key: "deploy.staging_note".to_string(),
                value: "Run staging deploy using api_key=sk-proj-secret1234567890abcdef against east cluster."
                    .to_string(),
            }),
        )
        .await
        .into_response();
        assert_eq!(secret_resp.status(), StatusCode::OK);
        let secret_body = to_bytes(secret_resp.into_body(), 1024 * 64)
            .await
            .expect("read body");
        let secret_json: serde_json::Value =
            serde_json::from_slice(&secret_body).expect("parse json");
        let saved_val = secret_json["value"].as_str().expect("value string");
        assert!(
            !saved_val.contains("sk-proj-secret1234567890abcdef"),
            "POST /api/memory must redact secrets from stored value, got: {saved_val}"
        );
        assert!(saved_val.contains("[REDACTED]"));

        let kb_page = rt
            .kb
            .read_page("wiki/preferences/remembered-facts.md")
            .expect("read remembered-facts");
        assert!(!kb_page.content.contains("sk-proj-secret1234567890abcdef"));
        assert!(kb_page.content.contains("[REDACTED]"));

        let cont_secret_mems = rt
            .continuity
            .list_memories(&ContinuityQuery {
                statuses: vec![MemoryStatus::Active],
                ..Default::default()
            })
            .await
            .expect("list continuity");
        assert!(cont_secret_mems
            .iter()
            .all(|m| !m.content.contains("sk-proj-secret1234567890abcdef")));
        assert!(cont_secret_mems
            .iter()
            .any(|m| m.title == "deploy.staging_note" && m.content.contains("[REDACTED]")));

        // 2. POST /api/memory save "UTC" -> update "PST" -> DELETE /api/memory/:id
        let utc_resp = save_memory(
            State(Arc::clone(&rt)),
            Json(SaveMemoryRequest {
                scope: "global".to_string(),
                key: "user.timezone".to_string(),
                value: "UTC".to_string(),
            }),
        )
        .await
        .into_response();
        assert_eq!(utc_resp.status(), StatusCode::OK);

        let pst_resp = save_memory(
            State(Arc::clone(&rt)),
            Json(SaveMemoryRequest {
                scope: "global".to_string(),
                key: "user.timezone".to_string(),
                value: "PST".to_string(),
            }),
        )
        .await
        .into_response();
        assert_eq!(pst_resp.status(), StatusCode::OK);
        let pst_body = to_bytes(pst_resp.into_body(), 1024 * 64)
            .await
            .expect("read pst body");
        let pst_json: serde_json::Value =
            serde_json::from_slice(&pst_body).expect("parse pst json");
        let legacy_id = pst_json["id"].as_str().expect("legacy memory id").to_string();

        let active_tz: Vec<_> = rt
            .continuity
            .list_memories(&ContinuityQuery {
                statuses: vec![MemoryStatus::Active],
                ..Default::default()
            })
            .await
            .expect("list active tz")
            .into_iter()
            .filter(|m| m.title == "user.timezone")
            .collect();
        assert_eq!(active_tz.len(), 1);
        assert_eq!(active_tz[0].content, "PST");

        let sup_tz: Vec<_> = rt
            .continuity
            .list_memories(&ContinuityQuery {
                statuses: vec![MemoryStatus::Superseded],
                ..Default::default()
            })
            .await
            .expect("list superseded tz")
            .into_iter()
            .filter(|m| m.title == "user.timezone")
            .collect();
        assert_eq!(sup_tz.len(), 1);
        assert_eq!(sup_tz[0].content, "UTC");

        let del_resp = delete_memory(State(Arc::clone(&rt)), Path(legacy_id))
            .await
            .into_response();
        assert_eq!(del_resp.status(), StatusCode::OK);

        let recalled = rt
            .continuity
            .recall(&ContinuityQuery {
                query: Some("user.timezone PST".to_string()),
                statuses: vec![MemoryStatus::Active],
                limit: 10,
                ..Default::default()
            })
            .await
            .expect("recall after api delete");
        assert!(
            recalled.iter().all(|s| s.memory.title != "user.timezone"),
            "deleted memory must be absent from active Continuity recall"
        );

        drop(rt);
        let _ = fs::remove_dir_all(&dir);
    }
}

