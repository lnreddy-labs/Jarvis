use super::normalize_opt_string;
use crate::providers::ChatMessage;
use crate::state::AgentRuntime;
use crate::scheduler::validate_triggers;
use crate::workforce::{self, SprawlCheckOutcome};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use jarvis_core::{
    ActivateSpecialistRequest, AgentDefinition, AgentFrontmatter, AgentPermissions, AgentSummary,
    ArchiveAutomationRequest, AutonomyTier, BusEvent, CorrelationContext, DraftSpecialistRequest,
    DryRunReport, DryRunSpecialistRequest, EventKind, ToggleAutomationRequest, TriggerAgentRequest,
    TriggerSpec, UpsertAutomationRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::path::{Path as StdPath, PathBuf};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Deserialize)]
pub(super) struct SaveAgentRequest {
    raw: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GenerateAgentRequest {
    description: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct UpdateAgentAutonomyRequest {
    autonomy_tier: AutonomyTier,
}

#[derive(Debug, Serialize)]
struct ActivateSpecialistResponse {
    activated: bool,
    agent: AgentSummary,
    #[serde(flatten)]
    summary: AgentSummary,
}

pub(super) async fn list_agents(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.list_agent_summaries())
}

pub(super) async fn get_agent_raw(
    State(rt): State<Arc<AgentRuntime>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&agent_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid agent id" })),
        )
            .into_response();
    }

    let path = PathBuf::from(&rt.cfg.daemon.agents_dir)
        .join(&sanitized)
        .join("AGENT.md");

    let raw = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("AGENT.md not found for `{sanitized}`") })),
            )
                .into_response();
        }
    };

    match AgentDefinition::from_markdown_str(&raw, path) {
        Ok(def) => (StatusCode::OK, Json(agent_raw_payload(&rt, &def, raw))).into_response(),
        Err(err) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn save_agent(
    State(rt): State<Arc<AgentRuntime>>,
    Path(agent_id): Path<String>,
    Json(req): Json<SaveAgentRequest>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&agent_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "agent id must contain [a-z0-9_-]" })),
        )
            .into_response();
    }

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&sanitized);
    let path = dir.join("AGENT.md");

    let parsed = match AgentDefinition::from_markdown_str(&req.raw, path.clone()) {
        Ok(def) => def,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(err) = fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to create agent dir: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = fs::write(&path, &req.raw) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to write AGENT.md: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("saved file but failed to reload agents: {err}") })),
        )
            .into_response();
    }

    let agent_summary = rt
        .list_agent_summaries()
        .into_iter()
        .find(|a| a.id == sanitized || a.id == parsed.meta.id);

    emit_specialist_updated(&rt, &sanitized, "saved", agent_summary.as_ref());

    (
        StatusCode::OK,
        Json(json!({
            "saved": true,
            "id": sanitized,
            "agent": agent_summary,
        })),
    )
        .into_response()
}

pub(super) async fn delete_agent(
    State(rt): State<Arc<AgentRuntime>>,
    Path(agent_id): Path<String>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&agent_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid agent id" })),
        )
            .into_response();
    }
    if sanitized == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "`jarvis` is the primary assistant and cannot be deleted" })),
        )
            .into_response();
    }

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&sanitized);
    if dir.exists() {
        if let Err(err) = fs::remove_dir_all(&dir) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to delete agent directory: {err}") })),
            )
                .into_response();
        }
    }

    let _ = rt.reload_agents();
    emit_specialist_updated(&rt, &sanitized, "deleted", None);
    (
        StatusCode::OK,
        Json(json!({ "deleted": true, "id": sanitized })),
    )
        .into_response()
}

pub(super) async fn generate_agent(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<GenerateAgentRequest>,
) -> impl IntoResponse {
    let desc = req.description.trim();
    if desc.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "description is required" })),
        )
            .into_response();
    }

    let (provider, model_override) = match rt.providers.resolve(None) {
        Ok(resolved) => resolved,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let configured_mcps: Vec<String> = rt
        .mcp_servers_snapshot()
        .into_iter()
        .filter(|s| s.enabled)
        .map(|s| s.name)
        .collect();
    let mcp_hint = if configured_mcps.is_empty() {
        "none currently configured (use `[]`)".to_string()
    } else {
        format!("[{}]", configured_mcps.join(", "))
    };
    let kb_dir = rt.kb.root_dir_display();

    let system_prompt = format!(
        r#"You are the Jarvis Agent Studio generator.
Given a user's plain-English description, output ONLY a valid Jarvis AGENT.md file starting with YAML frontmatter delimited by `---` and followed by a concise, actionable Markdown runbook.
Do NOT wrap the response in markdown code fences.
Do NOT invoke any tools, shell commands, or file operations — reply directly with the raw AGENT.md text only.

Jarvis executes agents through its full agent harness with native workspace tools (`view`, `create`, `edit`, `glob`, `grep`, `powershell`, `web_fetch`, `task`, `ask_user`), connected MCP servers ({mcp_hint}), and the user's Personal Knowledge Base (LLM Wiki at `{kb_dir}` with `index.md`, `wiki/`, `raw/`, `log.md`).

Required YAML frontmatter fields:
- id: lowercase kebab-case identifier (letters, digits, hyphens only)
- name: human-readable agent title
- version: "1.0.0"
- description: one-sentence summary
- enabled: true
- permission_mode: manual | assisted | allow-all
- agent_mode: interactive | plan | autopilot
- fresh_thread_per_run: true
- max_steps: 10
- triggers: list of trigger objects, e.g. `[{{ type: manual }}]`, `[{{ type: cron, expression: "0 0 9 * * *" }}]`, or `[{{ type: interval, every_secs: 3600 }}]`
- mcp_servers: subset of configured MCP servers ({mcp_hint}) or `[]`
- tools: optional list of legacy tool names if needed, otherwise `[]` (harness tools are automatically available)
- permissions:
    network: none | restricted | open
    filesystem: read-only | isolated-write | full-access
    execution: sandbox-only | host-allowed
    auto_approve_tools: []
    require_approval_tools: []
"#
    );

    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: system_prompt,
            images: Vec::new(),
            tool_call_id: None,
            name: None,
        },
        ChatMessage {
            role: "user".to_string(),
            content: format!("Create a Jarvis AGENT.md for this agent:\n{desc}"),
            images: Vec::new(),
            tool_call_id: None,
            name: None,
        },
    ];

    let response = match provider
        .complete(model_override.as_deref(), &messages, &[])
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("provider generation failed: {err}") })),
            )
                .into_response();
        }
    };

    let raw_candidate = strip_code_fences(response.content.as_deref().unwrap_or_default());
    if raw_candidate.trim().is_empty() {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": "provider returned an empty response while generating AGENT.md" })),
        )
            .into_response();
    }
    let virtual_path = PathBuf::from("generated/AGENT.md");

    match AgentDefinition::from_markdown_str(&raw_candidate, virtual_path.clone()) {
        Ok(def) => {
            (StatusCode::OK, Json(agent_raw_payload(&rt, &def, raw_candidate))).into_response()
        }
        Err(_) => {
            let fallback_id = derive_agent_id(desc);
            let escaped_desc = desc.replace('"', "'");
            let fallback_raw = format!(
                "---\nid: {fallback_id}\nname: \"Generated Agent\"\nversion: \"1.0.0\"\ndescription: \"{escaped_desc}\"\nenabled: true\npermission_mode: assisted\nagent_mode: autopilot\nfresh_thread_per_run: true\nmax_steps: 10\ntriggers:\n  - type: manual\nmcp_servers: []\ntools: []\npermissions:\n  network: restricted\n  filesystem: read-only\n  execution: sandbox-only\n  auto_approve_tools: []\n  require_approval_tools: []\n---\n\n# Runbook\n\n{raw_candidate}\n"
            );
            match AgentDefinition::from_markdown_str(&fallback_raw, virtual_path) {
                Ok(def) => (
                    StatusCode::OK,
                    Json(agent_raw_payload(&rt, &def, fallback_raw)),
                )
                    .into_response(),
                Err(err) => (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "error": format!("generated AGENT.md was invalid: {err}") })),
                )
                    .into_response(),
            }
        }
    }
}

pub(super) async fn trigger_agent(
    State(rt): State<Arc<AgentRuntime>>,
    Path(agent_id): Path<String>,
    Json(req): Json<TriggerAgentRequest>,
) -> impl IntoResponse {
    match rt
        .trigger_agent_with_fresh_thread(
            &agent_id,
            req.prompt,
            req.thread_id,
            req.fresh_thread,
            "manual",
            CorrelationContext::root(),
            req.dry_run,
            req.attachments,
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

// ---------------------------------------------------------------------------
// Guided Workforce Studio Endpoints (Templates, Draft, Dry-Run, Activate, Autonomy)
// ---------------------------------------------------------------------------

pub(super) async fn list_workforce_templates() -> impl IntoResponse {
    Json(jarvis_core::builtin_archetypes())
}

pub(super) async fn draft_specialist(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<DraftSpecialistRequest>,
) -> impl IntoResponse {
    let existing: Vec<AgentDefinition> = rt
        .agents
        .read()
        .map(|g| g.values().cloned().collect())
        .unwrap_or_default();

    // Return structured anti-sprawl / duplicate guidance so the Guided Specialist Drawer can act on it.
    match workforce::check_anti_sprawl(&req, &existing) {
        SprawlCheckOutcome::DuplicateCandidate {
            existing_id,
            archived,
            recommendation,
            ..
        } => {
            let existing_summary = rt
                .list_agent_summaries()
                .into_iter()
                .find(|a| a.id == existing_id);
            return (
                StatusCode::OK,
                Json(json!({
                    "status": "duplicate_detected",
                    "existing_id": existing_id,
                    "archived": archived,
                    "recommendation": recommendation,
                    "agent": existing_summary,
                })),
            )
                .into_response();
        }
        SprawlCheckOutcome::ReminderSprawlWarning { message } => {
            return (
                StatusCode::OK,
                Json(json!({
                    "status": "sprawl_warning",
                    "sprawl_warning": message,
                    "recommendation": "use_tasks_for_reminders",
                })),
            )
                .into_response();
        }
        SprawlCheckOutcome::Clean => {}
    }

    let available_mcps = rt.mcp_servers_snapshot();
    let agents_dir = PathBuf::from(&rt.cfg.daemon.agents_dir);
    let result = match workforce::draft_specialist(&agents_dir, &req, &existing, &available_mcps) {
        Ok(res) => res,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("draft saved but failed to reload agents: {err}") })),
        )
            .into_response();
    }

    let summary = rt
        .list_agent_summaries()
        .into_iter()
        .find(|a| a.id == result.specialist_id);
    let raw = fs::read_to_string(&result.agent.source_path).ok();

    emit_specialist_updated(&rt, &result.specialist_id, &result.action, summary.as_ref());

    (
        StatusCode::CREATED,
        Json(json!({
            "status": result.action,
            "id": result.specialist_id,
            "agent": summary,
            "warnings": result.warnings,
            "missing_or_disabled_mcps": result.missing_or_disabled_mcps,
            "raw": raw,
        })),
    )
        .into_response()
}

pub(super) async fn dry_run_specialist(
    State(rt): State<Arc<AgentRuntime>>,
    Path(specialist_id): Path<String>,
    body: Option<Json<DryRunSpecialistRequest>>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&specialist_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid specialist id" })),
        )
            .into_response();
    }

    let agent = match rt.get_agent(&sanitized) {
        Ok(def) => def,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("specialist `{sanitized}` not found") })),
            )
                .into_response();
        }
    };

    let req = body.map(|Json(r)| r).unwrap_or_default();
    let started = Instant::now();

    // Verify referenced MCP servers without auto-enabling any disabled server.
    let available_mcps = rt.mcp_servers_snapshot();
    let mut missing_or_disabled_mcps = Vec::new();
    let mut warnings = Vec::new();
    for mcp_name in &agent.meta.mcp_servers {
        match available_mcps.iter().find(|s| s.name == *mcp_name) {
            None => {
                missing_or_disabled_mcps.push(mcp_name.clone());
                warnings.push(format!("MCP server `{mcp_name}` is not configured."));
            }
            Some(srv) if !srv.enabled => {
                missing_or_disabled_mcps.push(mcp_name.clone());
                warnings.push(format!(
                    "MCP server `{mcp_name}` is disabled and will not be auto-enabled."
                ));
            }
            Some(_) => {}
        }
    }

    let prompt = req
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "Perform a read-only dry-run validation for specialist `{}` ({}). Summarize the exact tools and steps you would take without mutating any external state.",
                agent.meta.name, agent.meta.id
            )
        });

    let run = match rt
        .trigger_agent_with_fresh_thread(
            &sanitized,
            Some(prompt),
            None,
            Some(true),
            "specialist_dry_run",
            CorrelationContext::root(),
            true,
            Vec::new(),
        )
        .await
    {
        Ok(run) => run,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let events = rt.db.list_events_for_run(&run.id, 200).unwrap_or_default();
    let mut observed_tools = Vec::new();
    let mut would_require_approval = Vec::new();
    let mut would_be_denied = Vec::new();

    for ev in &events {
        match ev.kind {
            EventKind::ToolCallStarted => {
                if let Some(tool) = ev.payload.get("tool_name").and_then(|v| v.as_str()) {
                    if !observed_tools.iter().any(|t| t == tool) {
                        observed_tools.push(tool.to_string());
                    }
                }
            }
            EventKind::PolicyDecisionRecorded => {
                let tool = ev
                    .payload
                    .get("tool_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                let outcome = ev
                    .payload
                    .get("decision")
                    .and_then(|d| d.get("outcome"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if outcome == "deny" && !would_be_denied.iter().any(|t| t == tool) {
                    would_be_denied.push(tool.to_string());
                } else if outcome == "require_approval"
                    && !would_require_approval.iter().any(|t| t == tool)
                {
                    would_require_approval.push(tool.to_string());
                }
            }
            _ => {}
        }
    }

    let tokens_used = rt
        .db
        .get_run_usage(&run.id)
        .ok()
        .flatten()
        .map(|u| u.total_tokens)
        .unwrap_or(0);
    let passed = missing_or_disabled_mcps.is_empty();
    let summary = if passed {
        format!(
            "Dry-run started cleanly in Observe mode for `{}` (run `{}`).",
            agent.meta.name, run.id
        )
    } else {
        format!(
            "Dry-run completed with {} missing/disabled MCP server(s): {}.",
            missing_or_disabled_mcps.len(),
            missing_or_disabled_mcps.join(", ")
        )
    };

    let agents_dir = StdPath::new(&rt.cfg.daemon.agents_dir);
    if let Err(err) = workforce::record_dry_run_outcome(agents_dir, &sanitized, passed) {
        warnings.push(format!("Could not stamp AGENT.md dry-run metadata: {err}"));
    } else {
        let _ = rt.reload_agents();
    }

    let updated_summary = rt
        .list_agent_summaries()
        .into_iter()
        .find(|a| a.id == sanitized);
    emit_specialist_updated(&rt, &sanitized, "dry_run", updated_summary.as_ref());

    let report = DryRunReport {
        specialist_id: sanitized,
        run_id: run.id,
        thread_id: run.thread_id,
        passed,
        summary,
        observed_tools,
        would_require_approval,
        would_be_denied,
        missing_or_disabled_mcps,
        tokens_used,
        duration_ms: started.elapsed().as_millis() as u64,
        warnings,
    };

    (StatusCode::OK, Json(json!(report))).into_response()
}

pub(super) async fn activate_specialist(
    State(rt): State<Arc<AgentRuntime>>,
    Path(specialist_id): Path<String>,
    body: Option<Json<ActivateSpecialistRequest>>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&specialist_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid specialist id" })),
        )
            .into_response();
    }

    if rt.get_agent(&sanitized).is_err() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("specialist `{sanitized}` not found") })),
        )
            .into_response();
    }

    let req = body.map(|Json(r)| r).unwrap_or_default();
    let agents_dir = PathBuf::from(&rt.cfg.daemon.agents_dir);
    if let Err(err) = workforce::activate_specialist(&agents_dir, &sanitized, &req) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("activated specialist but failed to reload: {err}") })),
        )
            .into_response();
    }

    let Some(summary) = rt
        .list_agent_summaries()
        .into_iter()
        .find(|a| a.id == sanitized)
    else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("specialist `{sanitized}` missing after reload") })),
        )
            .into_response();
    };

    emit_specialist_updated(&rt, &sanitized, "activated", Some(&summary));

    (
        StatusCode::OK,
        Json(ActivateSpecialistResponse {
            activated: true,
            agent: summary.clone(),
            summary,
        }),
    )
        .into_response()
}

pub(super) async fn update_agent_autonomy(
    State(rt): State<Arc<AgentRuntime>>,
    Path(agent_id): Path<String>,
    Json(req): Json<UpdateAgentAutonomyRequest>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&agent_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid agent id" })),
        )
            .into_response();
    }

    let path = PathBuf::from(&rt.cfg.daemon.agents_dir)
        .join(&sanitized)
        .join("AGENT.md");
    let mut def = match AgentDefinition::from_markdown_file(&path) {
        Ok(d) => d,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("agent `{sanitized}` not found") })),
            )
                .into_response();
        }
    };

    def.meta.autonomy_tier = Some(req.autonomy_tier);
    def.meta.permission_mode = Some(match req.autonomy_tier {
        AutonomyTier::Execute => "allow-all".to_string(),
        AutonomyTier::Observe => "manual".to_string(),
        AutonomyTier::Recommend => {
            if def.meta.permission_mode.as_deref() == Some("assisted") {
                "assisted".to_string()
            } else {
                "manual".to_string()
            }
        }
    });

    let markdown = match def.to_markdown_string() {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(err) = fs::write(&path, markdown) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to write AGENT.md: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("saved autonomy tier but failed to reload agents: {err}") })),
        )
            .into_response();
    }

    let Some(summary) = rt
        .list_agent_summaries()
        .into_iter()
        .find(|a| a.id == sanitized)
    else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("agent `{sanitized}` missing after reload") })),
        )
            .into_response();
    };

    emit_specialist_updated(&rt, &sanitized, "autonomy_updated", Some(&summary));
    (StatusCode::OK, Json(json!(summary))).into_response()
}

fn emit_specialist_updated(
    rt: &AgentRuntime,
    agent_id: &str,
    action: &str,
    summary: Option<&AgentSummary>,
) {
    let _ = rt.bus.publish(BusEvent::new(
        format!("specialist.{agent_id}.{action}"),
        EventKind::SpecialistUpdated,
        Some(agent_id.to_string()),
        None,
        None,
        CorrelationContext::root(),
        json!({
            "agent_id": agent_id,
            "action": action,
            "agent": summary,
        }),
    ));
}

// ---------------------------------------------------------------------------
// Automations CRUD (Preserved 1:1)
// ---------------------------------------------------------------------------

fn slugify_automation_id(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn normalize_automation_permission_mode(mode: Option<String>) -> Option<String> {
    let raw = normalize_opt_string(mode)?;
    let normalized = match raw.to_lowercase().as_str() {
        "allow-all" | "allow_all" | "autopilot" => "allow-all",
        "assisted" => "assisted",
        _ => "manual",
    };
    Some(normalized.to_string())
}

fn normalize_automation_agent_mode(mode: Option<String>) -> Option<String> {
    let raw = normalize_opt_string(mode)?;
    let normalized = match raw.to_lowercase().as_str() {
        "plan" => "plan",
        "interactive" => "interactive",
        _ => "autopilot",
    };
    Some(normalized.to_string())
}

pub(super) async fn list_automations(State(rt): State<Arc<AgentRuntime>>) -> impl IntoResponse {
    Json(rt.list_automations())
}

pub(super) async fn get_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(automation_id): Path<String>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&automation_id);
    if sanitized.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid automation id" })),
        )
            .into_response();
    }
    match rt.get_automation(&sanitized) {
        Ok(record) => (StatusCode::OK, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn create_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Json(req): Json<UpsertAutomationRequest>,
) -> impl IntoResponse {
    let name = req.name.trim();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "automation name is required" })),
        )
            .into_response();
    }
    if req.instructions.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "automation instructions/prompt are required" })),
        )
            .into_response();
    }

    let candidate_id = req
        .id
        .as_deref()
        .map(sanitize_agent_id)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| slugify_automation_id(name));

    if candidate_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "could not derive a valid id (use letters, digits, hyphens)" })),
        )
            .into_response();
    }
    if candidate_id == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "`jarvis` is reserved for the primary assistant" })),
        )
            .into_response();
    }

    let triggers = if req.triggers.is_empty() {
        vec![TriggerSpec::Manual]
    } else {
        req.triggers
    };
    if let Err(err) = validate_triggers(&triggers) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
    }

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&candidate_id);
    let path = dir.join("AGENT.md");
    if path.exists() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": format!("automation `{candidate_id}` already exists") })),
        )
            .into_response();
    }

    let archived = req.archived.unwrap_or(false);
    let enabled = if archived { false } else { req.enabled };
    let archived_at = if archived {
        Some(chrono::Utc::now().to_rfc3339())
    } else {
        None
    };

    let def = AgentDefinition {
        meta: AgentFrontmatter {
            id: candidate_id.clone(),
            name: name.to_string(),
            version: "1.0.0".to_string(),
            description: req.description.trim().to_string(),
            enabled,
            provider: None,
            model: normalize_opt_string(req.model),
            working_directory: normalize_opt_string(req.working_directory),
            permission_mode: normalize_automation_permission_mode(req.permission_mode),
            agent_mode: normalize_automation_agent_mode(req.agent_mode)
                .or_else(|| Some("autopilot".to_string())),
            fresh_thread_per_run: Some(req.fresh_thread_per_run.unwrap_or(true)),
            max_steps: req.max_steps.unwrap_or(10).clamp(1, 50),
            triggers,
            mcp_servers: req
                .mcp_servers
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            tools: Vec::new(),
            skills: Vec::new(),
            disabled_skills: Vec::new(),
            permissions: AgentPermissions::default(),
            archived,
            archived_at,
            archetype: None,
            autonomy_tier: None,
            default_budget: None,
            memory_scope: None,
            tags: Vec::new(),
            draft: false,
            last_dry_run_at: None,
            last_dry_run_passed: None,
            personality: None,
            voice: None,
        },
        instructions: req.instructions.trim().to_string(),
        source_path: path.clone(),
    };

    let markdown = match def.to_markdown_string() {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(err) = fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to create automation dir: {err}") })),
        )
            .into_response();
    }
    if let Err(err) = fs::write(&path, markdown) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to write AGENT.md: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("saved automation but failed to reload: {err}") })),
        )
            .into_response();
    }

    match rt.get_automation(&candidate_id) {
        Ok(record) => (StatusCode::CREATED, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn update_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(automation_id): Path<String>,
    Json(req): Json<UpsertAutomationRequest>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&automation_id);
    if sanitized.is_empty() || sanitized == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid automation id" })),
        )
            .into_response();
    }

    let name = req.name.trim();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "automation name is required" })),
        )
            .into_response();
    }
    if req.instructions.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "automation instructions/prompt are required" })),
        )
            .into_response();
    }

    let triggers = if req.triggers.is_empty() {
        vec![TriggerSpec::Manual]
    } else {
        req.triggers
    };
    if let Err(err) = validate_triggers(&triggers) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response();
    }

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&sanitized);
    let path = dir.join("AGENT.md");
    let existing = rt.get_agent(&sanitized).ok();
    let now_utc = chrono::Utc::now();
    let has_future_once = triggers.iter().any(|t| match t {
        TriggerSpec::Once { run_at } => chrono::DateTime::parse_from_rfc3339(run_at.trim())
            .map(|dt| dt.with_timezone(&chrono::Utc) > now_utc)
            .unwrap_or(false),
        _ => false,
    });
    let (archived, archived_at, enabled) = match req.archived {
        Some(true) => (
            true,
            existing
                .as_ref()
                .and_then(|a| a.meta.archived_at.clone())
                .or_else(|| Some(now_utc.to_rfc3339())),
            false,
        ),
        Some(false) => (false, None, req.enabled),
        None => {
            let was_archived = existing.as_ref().map(|a| a.meta.archived).unwrap_or(false);
            if was_archived && req.enabled && has_future_once {
                (false, None, true)
            } else {
                (
                    was_archived,
                    existing.as_ref().and_then(|a| a.meta.archived_at.clone()),
                    if was_archived { false } else { req.enabled },
                )
            }
        }
    };

    let def = AgentDefinition {
        meta: AgentFrontmatter {
            id: sanitized.clone(),
            name: name.to_string(),
            version: existing
                .as_ref()
                .map(|a| a.meta.version.clone())
                .unwrap_or_else(|| "1.0.0".to_string()),
            description: req.description.trim().to_string(),
            enabled,
            provider: existing.as_ref().and_then(|a| a.meta.provider.clone()),
            model: normalize_opt_string(req.model),
            working_directory: normalize_opt_string(req.working_directory),
            permission_mode: normalize_automation_permission_mode(req.permission_mode),
            agent_mode: normalize_automation_agent_mode(req.agent_mode)
                .or_else(|| Some("autopilot".to_string())),
            fresh_thread_per_run: Some(req.fresh_thread_per_run.unwrap_or(true)),
            max_steps: req
                .max_steps
                .or_else(|| existing.as_ref().map(|a| a.meta.max_steps))
                .unwrap_or(10)
                .clamp(1, 50),
            triggers,
            mcp_servers: req
                .mcp_servers
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            tools: existing
                .as_ref()
                .map(|a| a.meta.tools.clone())
                .unwrap_or_default(),
            skills: existing
                .as_ref()
                .map(|a| a.meta.skills.clone())
                .unwrap_or_default(),
            disabled_skills: existing
                .as_ref()
                .map(|a| a.meta.disabled_skills.clone())
                .unwrap_or_default(),
            permissions: existing
                .as_ref()
                .map(|a| a.meta.permissions.clone())
                .unwrap_or_default(),
            archived,
            archived_at,
            archetype: existing.as_ref().and_then(|a| a.meta.archetype),
            autonomy_tier: existing.as_ref().and_then(|a| a.meta.autonomy_tier),
            default_budget: existing.as_ref().and_then(|a| a.meta.default_budget.clone()),
            memory_scope: existing.as_ref().and_then(|a| a.meta.memory_scope.clone()),
            tags: existing
                .as_ref()
                .map(|a| a.meta.tags.clone())
                .unwrap_or_default(),
            draft: existing.as_ref().map(|a| a.meta.draft).unwrap_or(false),
            last_dry_run_at: existing
                .as_ref()
                .and_then(|a| a.meta.last_dry_run_at.clone()),
            last_dry_run_passed: existing.as_ref().and_then(|a| a.meta.last_dry_run_passed),
            personality: existing.as_ref().and_then(|a| a.meta.personality.clone()),
            voice: existing.as_ref().and_then(|a| a.meta.voice.clone()),
        },
        instructions: req.instructions.trim().to_string(),
        source_path: path.clone(),
    };

    let markdown = match def.to_markdown_string() {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    if let Err(err) = fs::create_dir_all(&dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to create automation dir: {err}") })),
        )
            .into_response();
    }
    if let Err(err) = fs::write(&path, markdown) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to write AGENT.md: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("saved automation but failed to reload: {err}") })),
        )
            .into_response();
    }

    match rt.get_automation(&sanitized) {
        Ok(record) => (StatusCode::OK, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn toggle_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(automation_id): Path<String>,
    Json(req): Json<ToggleAutomationRequest>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&automation_id);
    if sanitized.is_empty() || sanitized == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid automation id" })),
        )
            .into_response();
    }

    let mut def = match rt.get_agent(&sanitized) {
        Ok(agent) => agent,
        Err(err) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    def.meta.enabled = req.enabled;
    if req.enabled {
        def.meta.archived = false;
        def.meta.archived_at = None;
    }
    let markdown = match def.to_markdown_string() {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let path = PathBuf::from(&rt.cfg.daemon.agents_dir)
        .join(&sanitized)
        .join("AGENT.md");
    if let Err(err) = fs::write(&path, markdown) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to write AGENT.md: {err}") })),
        )
            .into_response();
    }

    if let Err(err) = rt.reload_agents() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to reload agents: {err}") })),
        )
            .into_response();
    }

    match rt.get_automation(&sanitized) {
        Ok(record) => (StatusCode::OK, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn archive_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(automation_id): Path<String>,
    Json(req): Json<ArchiveAutomationRequest>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&automation_id);
    if sanitized.is_empty() || sanitized == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid automation id" })),
        )
            .into_response();
    }

    if rt.get_agent(&sanitized).is_err() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("agent `{sanitized}` not found") })),
        )
            .into_response();
    }

    if let Err(err) = rt.archive_automation_on_disk(&sanitized, req.archived) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }

    match rt.get_automation(&sanitized) {
        Ok(record) => (StatusCode::OK, Json(json!(record))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub(super) async fn delete_automation(
    State(rt): State<Arc<AgentRuntime>>,
    Path(automation_id): Path<String>,
) -> impl IntoResponse {
    let sanitized = sanitize_agent_id(&automation_id);
    if sanitized.is_empty() || sanitized == "jarvis" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid automation id" })),
        )
            .into_response();
    }

    let dir = PathBuf::from(&rt.cfg.daemon.agents_dir).join(&sanitized);
    if dir.exists() {
        if let Err(err) = fs::remove_dir_all(&dir) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to delete automation dir: {err}") })),
            )
                .into_response();
        }
    }

    let _ = rt.reload_agents();
    (
        StatusCode::OK,
        Json(json!({ "deleted": true, "id": sanitized })),
    )
        .into_response()
}

fn sanitize_agent_id(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-')
        .collect()
}

fn derive_agent_id(description: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in description.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 28 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "custom-agent".to_string()
    } else {
        trimmed
    }
}

fn strip_code_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    let unfenced = if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = match rest.find('\n') {
            Some(idx) => &rest[idx + 1..],
            None => rest,
        };
        let without_end = after_lang.strip_suffix("```").unwrap_or(after_lang);
        without_end.trim()
    } else if let Some(fence_start) = trimmed.find("```") {
        let after_open = &trimmed[fence_start + 3..];
        let body_start = match after_open.find('\n') {
            Some(idx) => &after_open[idx + 1..],
            None => after_open,
        };
        let body = match body_start.rfind("```") {
            Some(end_idx) => &body_start[..end_idx],
            None => body_start,
        };
        if body.trim_start().starts_with("---") {
            body.trim()
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    if unfenced.starts_with("---") {
        return unfenced.to_string();
    }
    if let Some(pos) = unfenced.find("\n---\n") {
        return unfenced[pos + 1..].trim().to_string();
    }
    if let Some(pos) = unfenced.find("\r\n---\r\n") {
        return unfenced[pos + 2..].trim().to_string();
    }
    unfenced.to_string()
}

fn agent_raw_payload(rt: &AgentRuntime, def: &AgentDefinition, raw: String) -> serde_json::Value {
    let provider = def
        .meta
        .provider
        .clone()
        .unwrap_or_else(|| rt.providers.default_name());
    json!({
        "id": def.meta.id,
        "raw": raw,
        "meta": {
            "id": def.meta.id,
            "name": def.meta.name,
            "version": def.meta.version,
            "description": def.meta.description,
            "enabled": def.meta.enabled,
            "provider": provider,
            "triggers": def.meta.triggers,
            "tools": def.meta.tools,
            "mcp_servers": def.meta.mcp_servers,
            "max_steps": def.meta.max_steps,
            "archetype": def.meta.archetype,
            "autonomy_tier": def.resolved_autonomy_tier(),
            "default_budget": def.meta.default_budget,
            "memory_scope": def.meta.memory_scope,
            "tags": def.meta.tags,
            "draft": def.meta.draft,
            "last_dry_run_at": def.meta.last_dry_run_at,
            "last_dry_run_passed": def.meta.last_dry_run_passed,
        },
        "runbook": def.instructions,
    })
}
