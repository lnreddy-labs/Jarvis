use super::normalize_opt_string;
use crate::runtime::AgentRuntime;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::{
    BusEvent, CaptureToWikiRequest, CaptureToWikiResponse, CorrelationContext, EventKind, RunRecord,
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
    match rt.db.upsert_memory_record(scope, key, &req.value) {
        Ok(record) => {
            let _ = rt.kb.upsert_remembered_fact(scope, key, &req.value);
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
    match rt.db.delete_memory(&id) {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "deleted": deleted, "id": id })),
        )
            .into_response(),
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
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "deleted": deleted, "path": q.path })),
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
