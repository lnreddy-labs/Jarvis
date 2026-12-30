use super::{
    emit_ui_refresh, is_active_run_status, normalize_agent_mode, normalize_permission_mode,
    opt_bool, opt_str, opt_string_vec, opt_usize, spec, truncate_str,
};
use crate::browser::ControlWaitOutcome;
use crate::db::CreateThreadOptions;
use crate::harness::HarnessCustomToolSpec;
use crate::state::{AgentRuntime, AppToolCallContext};
use anyhow::{anyhow, Result};
use chrono::Utc;
use jarvis_core::{
    BusEvent, ClarificationRecord, EventKind, RunRecord, RunStatus, UpdateThreadRequest,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub(crate) fn thread_specs() -> Vec<HarnessCustomToolSpec> {
    vec![
        spec(
            "jarvis_list_threads",
            "List Jarvis Threads",
            "List Jarvis conversation threads with live activity status (which threads currently have active/running/waiting runs, last run status, message count, working directory, permission_mode, agent_mode, enabled MCP servers, and model). Use this to answer what other threads are active.",
            json!({
                "type": "object",
                "properties": {
                    "active_only": {
                        "type": "boolean",
                        "description": "If true, only return threads that currently have an active or waiting run."
                    },
                    "agent_id": {
                        "type": "string",
                        "description": "Optional agent id filter (e.g. 'jarvis', 'daily-briefing')."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of threads to return (default 30, max 100)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_get_thread_messages",
            "Read Thread Messages",
            "Read recent messages and tool steps from a specific Jarvis thread so you can review or summarize activity in another thread.",
            json!({
                "type": "object",
                "required": ["thread_id"],
                "properties": {
                    "thread_id": {
                        "type": "string",
                        "description": "Target thread ID."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Number of most recent messages to return (default 25, max 100)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_manage_thread",
            "Manage Jarvis Thread",
            "Create a new thread, update thread settings (title, working_directory, permission_mode, agent_mode, enabled_mcp_servers, model), send a message to wake/instruct another thread, or cancel active runs on a thread. Changing `enabled_mcp_servers` or `permission_mode` requires explicit user approval — never attach disabled/unattached MCP servers or escalate permission modes proactively without the user asking.",
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["create", "update", "send_message", "cancel"],
                        "description": "Operation to perform."
                    },
                    "thread_id": {
                        "type": "string",
                        "description": "Target thread ID. Required for send_message and cancel; defaults to the current thread for update."
                    },
                    "agent_id": {
                        "type": "string",
                        "description": "Owner agent ID for action='create' (default 'jarvis')."
                    },
                    "title": { "type": "string" },
                    "working_directory": { "type": "string" },
                    "permission_mode": {
                        "type": "string",
                        "enum": ["manual", "assisted", "allow-all"]
                    },
                    "agent_mode": {
                        "type": "string",
                        "enum": ["interactive", "plan", "autopilot"]
                    },
                    "enabled_mcp_servers": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "List of MCP server names enabled for this thread."
                    },
                    "model": { "type": "string" },
                    "message": {
                        "type": "string",
                        "description": "Message prompt to post for action='send_message'."
                    },
                    "dry_run": {
                        "type": "boolean",
                        "description": "Dry-run flag for action='send_message'."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional reason for action='cancel'."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_delete_thread",
            "Delete Jarvis Thread",
            "Permanently delete a Jarvis thread (canceling any active runs and deleting its harness session). Cannot delete the currently executing thread. Always requires explicit user approval.",
            json!({
                "type": "object",
                "required": ["thread_id"],
                "properties": {
                    "thread_id": { "type": "string", "description": "Thread ID to delete." }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_ask_user_choices",
            "Ask User Structured Choices",
            "Present a concise question with 2 to 6 crisp, selectable options to the user (with an optional recommended option index, default 0). Renders 1-tap choice buttons in Jarvis Chat and Telegram (when configured) so the user can pick an option with one click instead of reading long prose questions.",
            json!({
                "type": "object",
                "required": ["question", "options"],
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "Concise question for the user to decide."
                    },
                    "options": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 2,
                        "maxItems": 6,
                        "description": "2 to 6 crisp, actionable choices (place the recommended choice first or set recommended_index)."
                    },
                    "context": {
                        "type": "string",
                        "description": "Optional 1-2 sentence trade-off context explaining why this choice matters."
                    },
                    "recommended_index": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Optional 0-based index of the recommended option (default 0)."
                    },
                    "mission_id": {
                        "type": "string",
                        "description": "Optional Mission ID this decision belongs to (auto-inferred from the current run/thread when omitted)."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_browser_open",
            "Open URL or Local HTML in Integrated Browser",
            "Instantly launch or focus the shared integrated Chromium browser, open or switch to `url` (supports web URLs like 'https://x.com', 'http://localhost:3000', or local HTML files like 'D:/TestJarvis/demo.html' / 'file:///D:/TestJarvis/demo.html'), and slide open the Live Browser Stage beside Chat. Returns immediately without blocking — use this whenever the user asks to open a website, preview an HTML file, or show the integrated browser (do NOT use `jarvis_browser_request_handoff` for simple open requests).",
            json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "URL or local HTML file path to open in the shared integrated browser (e.g. 'https://x.com', 'http://localhost:3000', or 'D:/TestJarvis/threejs.html')."
                    },
                    "show_stage": {
                        "type": "boolean",
                        "description": "Whether to slide open the Live Browser Stage in the UI immediately (default true)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_browser_screenshot",
            "Capture Screenshot from Integrated Browser",
            "Capture a PNG screenshot directly from the shared integrated Chromium browser via CDP (fast, native — NEVER use PowerShell/Python to take browser screenshots!). Automatically saves the PNG as a durable thread attachment and returns a ready-to-embed `markdown` image (`![caption](/api/attachments/...)`). Always include the returned `markdown` string in your reply so the screenshot renders inline in Chat with full lightbox zoom.",
            json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "Optional URL or local HTML file path to open/focus before taking the screenshot."
                    },
                    "tab_id": {
                        "type": "string",
                        "description": "Optional specific CDP tab ID to capture (defaults to active tab)."
                    },
                    "wait_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 10000,
                        "description": "Optional milliseconds to wait before snapping so WebGL/Canvas/SPA animations finish rendering (default 600ms)."
                    },
                    "full_page": {
                        "type": "boolean",
                        "description": "Capture beyond the viewport for tall scrollable pages (default false)."
                    },
                    "save_path": {
                        "type": "string",
                        "description": "Optional local file path to ALSO save a copy of the PNG on disk (e.g. 'D:/TestJarvis/screenshot.png')."
                    },
                    "caption": {
                        "type": "string",
                        "description": "Optional human-readable caption for the inline Markdown image."
                    },
                    "show_stage": {
                        "type": "boolean",
                        "description": "If `url` is opened, whether to also slide open the Live Browser Stage (default true)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_show_image",
            "Show Local Image Inline in Chat",
            "Attach an existing local image file (PNG, JPG, WebP, GIF, SVG) to the current thread and return a ready-to-embed `markdown` image (`![caption](/api/attachments/...)`) so it renders inline in Chat with click-to-zoom lightbox. Use this whenever you generate a chart, diagram, render, or screenshot on disk and want to display it directly in Chat.",
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Absolute or workspace-relative path (or file:/// URL) to a local image file."
                    },
                    "caption": {
                        "type": "string",
                        "description": "Optional caption / alt text shown under the image in Chat."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_browser_request_handoff",
            "Request Human Browser Handoff",
            "Pause an in-progress browser automation workflow and hand control of the shared Chromium browser to the human user ONLY when blocked on SSO login, MFA, CAPTCHA, or OS passkey prompts where you need to resume afterward. Blocks waiting until the user clicks Hand Back. For simply opening a website for the user, use `jarvis_browser_open` instead.",
            json!({
                "type": "object",
                "required": ["reason"],
                "properties": {
                    "reason": {
                        "type": "string",
                        "description": "Concise explanation of why human browser input is needed (e.g. 'Complete SSO login and MFA verification')."
                    },
                    "url": {
                        "type": "string",
                        "description": "Optional URL to open or focus in the shared browser before handing control to the user."
                    },
                    "tab_id": {
                        "type": "string",
                        "description": "Optional specific CDP tab ID to scope the handoff lock to (defaults to this thread's active/owned tab)."
                    },
                    "wait_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 900,
                        "description": "Maximum seconds to wait for the user to click Hand Back (default 300, max 900)."
                    }
                }
            }),
            true,
            false,
        ),
    ]
}

pub(crate) fn observability_specs() -> Vec<HarnessCustomToolSpec> {
    vec![
        spec(
            "jarvis_list_subagents",
            "Inspect Subagents & Active Runs",
            "List running or historical subagents (with status, model, tool calls, duration, tokens) plus currently active top-level agent runs across all threads. Pass `subagent_id` to inspect a specific subagent's full prompt, tool calls, and output.",
            json!({
                "type": "object",
                "properties": {
                    "subagent_id": {
                        "type": "string",
                        "description": "Optional subagent record ID to inspect in full detail."
                    },
                    "status": {
                        "type": "string",
                        "enum": ["running", "completed", "failed", "canceled"],
                        "description": "Optional status filter."
                    },
                    "thread_id": { "type": "string", "description": "Optional thread ID filter." },
                    "run_id": { "type": "string", "description": "Optional parent run ID filter." },
                    "limit": { "type": "integer", "description": "Max subagent records to return (default 30, max 100)." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_review_traces",
            "Review Workflow Traces & Run Audits",
            "Review recent Jarvis workflow traces (correlated runs, statuses, durations, errors, tool-call summaries) OR pass `run_id` to inspect the full secret-redacted audit bundle for a single run (messages, tool steps, approvals, clarifications, subagents, events).",
            json!({
                "type": "object",
                "properties": {
                    "run_id": {
                        "type": "string",
                        "description": "If provided, returns the full redacted audit bundle for this specific run ID."
                    },
                    "status": {
                        "type": "string",
                        "description": "Optional trace status filter (e.g. 'failed', 'running', 'completed', 'waiting_approval', 'canceled')."
                    },
                    "agent_id": { "type": "string", "description": "Optional agent ID filter." },
                    "thread_id": { "type": "string", "description": "Optional thread ID filter." },
                    "limit": { "type": "integer", "description": "Max traces to return when run_id is omitted (default 15, max 50)." }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_manage_run",
            "Manage Run / Traces",
            "Cancel an active run, replay a historical run (defaults to dry_run=true), or clean up orphaned trace events.",
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["cancel", "replay", "cleanup_orphaned_traces"]
                    },
                    "run_id": {
                        "type": "string",
                        "description": "Target run ID (required for cancel and replay)."
                    },
                    "dry_run": {
                        "type": "boolean",
                        "description": "For replay: whether to replay in safe dry-run mode (default true)."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional cancellation reason for action='cancel'."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_list_pending_gates",
            "List Pending Approvals & Clarifications",
            "Inspect human-in-the-loop permission approvals and clarification questions across all Jarvis threads.",
            json!({
                "type": "object",
                "properties": {
                    "pending_only": {
                        "type": "boolean",
                        "description": "If true (default), return only pending items; if false, include recent history."
                    },
                    "limit": { "type": "integer", "description": "Max items per category (default 30)." }
                }
            }),
            true,
            true,
        ),
    ]
}

pub(crate) fn tool_list_threads(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let active_only = opt_bool(args, "active_only").unwrap_or(false);
    let agent_filter = opt_str(args, "agent_id");
    let limit = opt_usize(args, "limit").unwrap_or(30).clamp(1, 100);

    let threads = rt.db.list_threads()?;
    let runs = rt.db.list_runs(300).unwrap_or_default();
    let msg_counts = rt.db.count_messages_by_thread().unwrap_or_default();

    let mut active_run_by_thread: HashMap<String, &RunRecord> = HashMap::new();
    let mut last_run_by_thread: HashMap<String, &RunRecord> = HashMap::new();
    for run in &runs {
        last_run_by_thread.entry(run.thread_id.clone()).or_insert(run);
        if is_active_run_status(&run.status) {
            active_run_by_thread
                .entry(run.thread_id.clone())
                .or_insert(run);
        }
    }

    let mut items = Vec::new();
    let mut active_other_count = 0usize;

    for t in threads {
        if let Some(af) = agent_filter {
            if t.agent_id != af {
                continue;
            }
        }
        let is_current = t.id == ctx.thread_id;
        let active_run = active_run_by_thread.get(&t.id).copied();
        let is_active = active_run.is_some();
        if is_active && !is_current {
            active_other_count += 1;
        }
        if active_only && !is_active {
            continue;
        }
        let last_run = last_run_by_thread.get(&t.id).copied();
        items.push(json!({
            "id": t.id,
            "title": t.title,
            "agent_id": t.agent_id,
            "mission_id": t.mission_id,
            "is_current_thread": is_current,
            "is_active": is_active,
            "message_count": msg_counts.get(&t.id).copied().unwrap_or(0),
            "working_directory": t.working_directory,
            "permission_mode": t.permission_mode,
            "agent_mode": t.agent_mode,
            "enabled_mcp_servers": t.enabled_mcp_servers,
            "model": t.model,
            "updated_at": t.updated_at,
            "active_run": active_run.map(|r| json!({
                "id": r.id,
                "status": r.status.as_str(),
                "steps_taken": r.steps_taken,
                "trigger_source": r.trigger_source,
                "started_at": r.started_at,
            })),
            "last_run": last_run.map(|r| json!({
                "id": r.id,
                "status": r.status.as_str(),
                "steps_taken": r.steps_taken,
                "error": r.error,
                "started_at": r.started_at,
                "finished_at": r.finished_at,
            })),
        }));
        if items.len() >= limit {
            break;
        }
    }

    Ok(json!({
        "current_thread_id": ctx.thread_id,
        "returned_count": items.len(),
        "other_active_threads_count": active_other_count,
        "threads": items,
        "summary": format!(
            "{} threads ({} other active)",
            items.len(),
            active_other_count
        ),
    }))
}

pub(crate) fn tool_get_thread_messages(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let thread_id = opt_str(args, "thread_id").ok_or_else(|| anyhow!("`thread_id` is required"))?;
    let limit = opt_usize(args, "limit").unwrap_or(25).clamp(1, 100);
    let thread = rt
        .db
        .get_thread(thread_id)?
        .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;
    let all_msgs = rt.db.list_messages(thread_id, 200)?;
    let total = all_msgs.len();
    let skip = total.saturating_sub(limit);
    let redact = rt.cfg.security.redact_secrets_in_logs;
    let messages: Vec<Value> = all_msgs
        .into_iter()
        .skip(skip)
        .map(|m| {
            let content = if redact {
                crate::redact::redact_str(&m.content)
            } else {
                m.content
            };
            json!({
                "id": m.id,
                "role": m.role,
                "tool_name": m.tool_name,
                "content": truncate_str(&content, 2000),
                "created_at": m.created_at,
            })
        })
        .collect();

    Ok(json!({
        "thread": {
            "id": thread.id,
            "title": thread.title,
            "agent_id": thread.agent_id,
            "working_directory": thread.working_directory,
            "permission_mode": thread.permission_mode,
            "agent_mode": thread.agent_mode,
            "enabled_mcp_servers": thread.enabled_mcp_servers,
            "model": thread.model,
        },
        "total_messages": total,
        "messages": messages,
        "summary": format!("Read {} of {} messages from `{}`", messages.len(), total, thread.title),
    }))
}

fn effective_harness_permission_mode_for_thread(
    rt: &AgentRuntime,
    thread: &jarvis_core::ThreadRecord,
    dry_run: bool,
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
        rt.resolve_capability_spec_for_thread(&agent, thread, mission_tier, &workdir, dry_run);
    rt.policy.effective_harness_permission_mode(&spec)
}

pub(crate) async fn tool_manage_thread(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let action = opt_str(args, "action").ok_or_else(|| anyhow!("`action` is required"))?;

    match action {
        "create" => {
            let agent_id = opt_str(args, "agent_id").unwrap_or("jarvis");
            let _ = rt.get_agent(agent_id)?;
            let title = opt_str(args, "title")
                .map(|s| s.to_string())
                .unwrap_or_else(|| "New thread".to_string());
            let opts = CreateThreadOptions {
                harness: None,
                working_directory: opt_str(args, "working_directory").map(|s| s.to_string()),
                permission_mode: opt_str(args, "permission_mode").map(normalize_permission_mode),
                agent_mode: opt_str(args, "agent_mode").map(normalize_agent_mode),
                enabled_mcp_servers: opt_string_vec(args, "enabled_mcp_servers"),
                model: opt_str(args, "model").map(|s| s.to_string()),
            };
            let default_mcp = rt.default_enabled_mcp_names();
            let thread = rt.db.create_thread_with_options(
                agent_id,
                &title,
                opts,
                Some(&rt.default_working_directory),
                &default_mcp,
            )?;
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.thread_created",
                json!({ "thread_id": thread.id, "title": thread.title }),
            );
            Ok(json!({
                "action": "create",
                "thread": thread,
                "summary": format!("Created thread `{}`", title),
            }))
        }
        "update" => {
            let thread_id = opt_str(args, "thread_id").unwrap_or(&ctx.thread_id);
            let patch = UpdateThreadRequest {
                title: opt_str(args, "title").map(|s| s.to_string()),
                working_directory: opt_str(args, "working_directory").map(|s| s.to_string()),
                permission_mode: opt_str(args, "permission_mode").map(normalize_permission_mode),
                agent_mode: opt_str(args, "agent_mode").map(normalize_agent_mode),
                enabled_mcp_servers: opt_string_vec(args, "enabled_mcp_servers"),
                model: opt_str(args, "model").map(|s| s.to_string()),
            };
            let mode_changed = patch.permission_mode.is_some() || patch.agent_mode.is_some();
            let updated = rt
                .db
                .update_thread(thread_id, &patch)?
                .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;
            if mode_changed {
                if let Some(sid) = updated.harness_session_id.as_deref() {
                    let dry_run = if updated.id == ctx.thread_id {
                        rt.db
                            .get_run(&ctx.run_id)
                            .ok()
                            .flatten()
                            .map(|r| r.dry_run)
                            .unwrap_or(false)
                    } else {
                        false
                    };
                    let effective_pm =
                        effective_harness_permission_mode_for_thread(rt, &updated, dry_run);
                    let _ = rt
                        .harness
                        .configure_session(sid, Some(effective_pm), Some(&updated.agent_mode))
                        .await;
                }
            }
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.thread_updated",
                json!({ "thread_id": updated.id }),
            );
            Ok(json!({
                "action": "update",
                "thread": updated,
                "summary": format!("Updated thread `{}`", updated.title),
            }))
        }
        "send_message" => {
            let thread_id = opt_str(args, "thread_id")
                .ok_or_else(|| anyhow!("`thread_id` is required for action='send_message'"))?;
            if thread_id == ctx.thread_id {
                return Err(anyhow!(
                    "cannot recursively send_message to the currently executing thread"
                ));
            }
            let message = opt_str(args, "message")
                .ok_or_else(|| anyhow!("`message` is required for action='send_message'"))?;
            let dry_run = opt_bool(args, "dry_run").unwrap_or(false);
            let run = rt
                .handle_user_reply_with_correlation(
                    thread_id,
                    message,
                    dry_run,
                    Vec::new(),
                    ctx.correlation.next_hop(&ctx.run_id),
                )
                .await?;
            Ok(json!({
                "action": "send_message",
                "thread_id": thread_id,
                "run": run,
                "summary": format!("Posted message to thread `{thread_id}` (run `{}`)", run.id),
            }))
        }
        "cancel" => {
            let thread_id = opt_str(args, "thread_id")
                .ok_or_else(|| anyhow!("`thread_id` is required for action='cancel'"))?;
            let reason = opt_str(args, "reason").map(|s| s.to_string());
            let canceled = rt.cancel_thread_runs(thread_id, reason);
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.thread_canceled",
                json!({ "thread_id": thread_id, "canceled_run_ids": canceled }),
            );
            Ok(json!({
                "action": "cancel",
                "thread_id": thread_id,
                "canceled_run_ids": canceled,
                "summary": format!("Canceled {} active run(s) on thread `{thread_id}`", canceled.len()),
            }))
        }
        other => Err(anyhow!("unsupported thread action `{other}`")),
    }
}

pub(crate) async fn tool_delete_thread(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let thread_id = opt_str(args, "thread_id").ok_or_else(|| anyhow!("`thread_id` is required"))?;
    if thread_id == ctx.thread_id {
        return Err(anyhow!("cannot delete the currently active thread"));
    }
    let deleted = rt
        .delete_thread(thread_id)
        .await?
        .ok_or_else(|| anyhow!("thread `{thread_id}` not found"))?;
    rt.browser.dispose_thread_context(&deleted.id).await;
    emit_ui_refresh(
        rt,
        ctx,
        "control_plane.thread_deleted",
        json!({ "thread_id": deleted.id }),
    );
    Ok(json!({
        "deleted": true,
        "id": deleted.id,
        "title": deleted.title,
        "summary": format!("Deleted thread `{}`", deleted.title),
    }))
}

pub(crate) async fn tool_ask_user_choices(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let question = opt_str(args, "question")
        .ok_or_else(|| anyhow!("`question` is required and cannot be empty"))?
        .to_string();

    let raw_options = args
        .get("options")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("`options` must be an array of 2 to 6 non-empty choices"))?;
    let mut options: Vec<String> = Vec::with_capacity(raw_options.len());
    for item in raw_options {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| anyhow!("every entry in `options` must be a non-empty string"))?;
        options.push(s.to_string());
    }
    if options.len() < 2 || options.len() > 6 {
        return Err(anyhow!(
            "`options` must contain between 2 and 6 choices (got {})",
            options.len()
        ));
    }

    let recommended_index: usize = match args.get("recommended_index") {
        None | Some(Value::Null) => 0,
        Some(v) => {
            let idx = v
                .as_u64()
                .ok_or_else(|| anyhow!("`recommended_index` must be a non-negative integer"))?
                as usize;
            if idx >= options.len() {
                return Err(anyhow!(
                    "`recommended_index` ({idx}) is out of range for {} options (expected 0..{})",
                    options.len(),
                    options.len() - 1
                ));
            }
            idx
        }
    };

    let context = opt_str(args, "context").map(str::to_string);

    let mission_id: Option<String> = opt_str(args, "mission_id")
        .map(str::to_string)
        .or_else(|| ctx.mission_id.clone())
        .or_else(|| {
            rt.db
                .get_run(&ctx.run_id)
                .ok()
                .flatten()
                .and_then(|r| r.mission_id)
        })
        .or_else(|| {
            rt.db
                .get_thread(&ctx.thread_id)
                .ok()
                .flatten()
                .and_then(|t| t.mission_id)
        });

    // Resolve parent_thread_id when invoked inside a Mission/worker thread so the choice
    // bubbles naturally into the user's Main Stream / Chat thread.
    let parent_thread_id: Option<String> = mission_id.as_deref().and_then(|mid| {
        let mission = rt.db.get_mission(mid).ok().flatten()?;
        let candidate = crate::missions::lifecycle::resolve_parent_thread_id(&mission)?;
        if candidate == ctx.thread_id {
            None
        } else {
            Some(candidate)
        }
    });

    let agent_name = rt
        .get_agent(&ctx.agent_id)
        .map(|a| a.meta.name)
        .unwrap_or_else(|_| {
            if ctx.agent_id == "jarvis" {
                "Jarvis".to_string()
            } else {
                ctx.agent_id.clone()
            }
        });

    let clarification_id = uuid::Uuid::new_v4().to_string();
    let record = ClarificationRecord {
        id: clarification_id.clone(),
        run_id: ctx.run_id.clone(),
        thread_id: ctx.thread_id.clone(),
        mission_id: mission_id.clone(),
        parent_thread_id: parent_thread_id.clone(),
        parent_run_id: None,
        correlation_id: ctx.correlation.correlation_id.clone(),
        agent_id: ctx.agent_id.clone(),
        agent_name: agent_name.clone(),
        question: question.clone(),
        context: context.clone(),
        options: options.clone(),
        remember_key: None,
        status: "pending".to_string(),
        answer: None,
        remembered: false,
        created_at: Utc::now(),
        answered_at: None,
    };

    let saved = rt.db.create_clarification(record)?;
    rt.db.set_clarification_meta(
        &saved.id,
        Some(recommended_index),
        saved.mission_id.as_deref(),
    )?;

    let mut clarification_json = serde_json::to_value(&saved).unwrap_or_else(|_| json!({}));
    if let Some(obj) = clarification_json.as_object_mut() {
        obj.insert("recommended_index".to_string(), json!(recommended_index));
    }

    // Durable EventBus publish; Layer 6 NotificationRouter enforces quiet hours, dedup,
    // and dispatches UI/Teams/Slack/Telegram 1-tap choice alerts.
    let _ = rt.bus.publish(
        BusEvent::new(
            format!("clarification.requested.{}", ctx.agent_id),
            EventKind::ClarificationRequested,
            Some(ctx.agent_id.clone()),
            Some(ctx.thread_id.clone()),
            Some(ctx.run_id.clone()),
            ctx.correlation.clone(),
            json!({
                "clarification": clarification_json,
                "recommended_index": recommended_index,
                "allow_freeform": true,
            }),
        )
        .with_mission_id(saved.mission_id.clone()),
    );

    Ok(json!({
        "clarification_id": saved.id,
        "status": "waiting_input",
        "question": saved.question,
        "options": saved.options,
        "recommended_index": recommended_index,
        "context": saved.context,
        "mission_id": saved.mission_id,
        "parent_thread_id": saved.parent_thread_id,
        "notification_routed": true,
        "summary": format!(
            "Asked user `{}` ({} choices, recommended #{})",
            truncate_str(&saved.question, 80),
            saved.options.len(),
            recommended_index + 1,
        ),
    }))
}

fn resolve_thread_workdir_and_fs_scope(
    rt: &AgentRuntime,
    ctx: &AppToolCallContext,
) -> (std::path::PathBuf, jarvis_core::FilesystemScope) {
    let thread_opt = rt.db.get_thread(&ctx.thread_id).ok().flatten();
    let workdir_str = thread_opt
        .as_ref()
        .and_then(|t| t.working_directory.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| rt.current_default_working_directory());

    let fs_scope = match (rt.get_agent(&ctx.agent_id), thread_opt.as_ref()) {
        (Ok(agent), Some(thread)) => {
            let mission_tier = thread
                .mission_id
                .as_deref()
                .or(ctx.mission_id.as_deref())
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
            let dry_run = rt
                .db
                .get_run(&ctx.run_id)
                .ok()
                .flatten()
                .map(|r| r.dry_run)
                .unwrap_or(false);
            let (spec, _) = rt.resolve_capability_spec_for_thread(
                &agent,
                thread,
                mission_tier,
                &workdir_str,
                dry_run,
            );
            spec.permissions.filesystem
        }
        // Fail closed when agent or thread cannot be resolved.
        _ => jarvis_core::FilesystemScope::ReadOnly,
    };

    (std::path::PathBuf::from(workdir_str), fs_scope)
}

fn resolve_path_within_workspace(
    target: &std::path::Path,
    workdir: &std::path::Path,
) -> Result<std::path::PathBuf> {
    use std::path::{Component, PathBuf};

    let canon_root = std::fs::canonicalize(workdir).map_err(|err| {
        anyhow!(
            "workspace directory `{}` is not accessible: {err}",
            workdir.display()
        )
    })?;

    let mut cur = if target.is_absolute() {
        PathBuf::new()
    } else {
        canon_root.clone()
    };

    for comp in target.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        cur = std::fs::canonicalize(&cur).map_err(|err| {
                            anyhow!(
                                "cannot resolve symlink `{}` inside workspace: {err}",
                                cur.display()
                            )
                        })?;
                    } else if cur.exists() {
                        if let Ok(c) = std::fs::canonicalize(&cur) {
                            cur = c;
                        }
                    }
                }
                cur.pop();
            }
            Component::Normal(part) => {
                cur.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        cur = std::fs::canonicalize(&cur).map_err(|err| {
                            anyhow!(
                                "unsafe dangling symlink `{}` rejected for workspace write: {err}",
                                cur.display()
                            )
                        })?;
                    } else if let Ok(c) = std::fs::canonicalize(&cur) {
                        cur = c;
                    }
                }
            }
        }
    }

    if !cur.starts_with(&canon_root) {
        return Err(anyhow!(
            "path `{}` escapes workspace `{}`",
            target.display(),
            canon_root.display()
        ));
    }

    Ok(cur)
}

fn validate_screenshot_save_path(
    raw_save: &str,
    workdir: &std::path::Path,
    fs_scope: jarvis_core::FilesystemScope,
) -> Result<std::path::PathBuf> {
    let trimmed = raw_save.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(anyhow!("invalid `save_path`"));
    }
    let target = std::path::PathBuf::from(trimmed);
    match fs_scope {
        jarvis_core::FilesystemScope::ReadOnly => Err(anyhow!(
            "saving screenshot to disk (`save_path`) is blocked when filesystem scope is read-only"
        )),
        jarvis_core::FilesystemScope::IsolatedWrite => {
            resolve_path_within_workspace(&target, workdir)
        }
        jarvis_core::FilesystemScope::FullAccess => {
            if target.is_absolute() {
                Ok(target)
            } else {
                Ok(workdir.join(target))
            }
        }
    }
}

fn validate_image_path_within_allowed_roots(
    canon: &std::path::Path,
    workdir: &std::path::Path,
    thread_attachments_dir: Option<&std::path::Path>,
) -> Result<()> {
    let in_workdir = std::fs::canonicalize(workdir)
        .map(|canon_wd| canon.starts_with(&canon_wd))
        .unwrap_or(false);
    let in_thread_attachments = thread_attachments_dir
        .and_then(|dir| std::fs::canonicalize(dir).ok())
        .map(|canon_att| canon.starts_with(&canon_att))
        .unwrap_or(false);
    if !in_workdir && !in_thread_attachments {
        return Err(anyhow!(
            "image path `{}` is outside the thread workspace and thread attachment store",
            canon.display()
        ));
    }
    Ok(())
}

fn normalize_browser_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("://") || trimmed.eq_ignore_ascii_case("about:blank") {
        return trimmed.to_string();
    }
    // Windows absolute path like `D:\TestJarvis\demo.html` or `D:/TestJarvis/demo.html`
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return format!("file:///{}", trimmed.replace('\\', "/"));
    }
    // POSIX absolute file path like `/tmp/demo.html`
    if trimmed.starts_with('/') {
        return format!("file://{trimmed}");
    }
    if trimmed.starts_with("localhost")
        || trimmed.starts_with("127.0.0.1")
        || trimmed.starts_with("0.0.0.0")
    {
        format!("http://{trimmed}")
    } else {
        format!("https://{trimmed}")
    }
}

pub(crate) async fn tool_browser_open(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let raw_url = opt_str(args, "url").map(str::to_string);
    let show_stage = opt_bool(args, "show_stage").unwrap_or(true);
    let requested_isolated = opt_bool(args, "isolated");
    let effective_isolated =
        requested_isolated.unwrap_or_else(|| rt.browser.is_thread_isolated(&ctx.thread_id));
    let normalized_url = match raw_url {
        Some(u) => Some(crate::browser::validate_browser_url(&normalize_browser_url(&u))?),
        None => None,
    };

    let initial_status = rt.browser.ensure_running().await?;
    let tab_matches_isolation = |t: &crate::browser::BrowserTabInfo| -> bool {
        if effective_isolated {
            t.isolated && t.owner_thread_id.as_deref() == Some(ctx.thread_id.as_str())
        } else {
            !t.isolated
                && (t.owner_thread_id.as_deref() == Some(ctx.thread_id.as_str())
                    || t.owner_thread_id.is_none())
        }
    };
    let mut tab_id = initial_status
        .active_target_id
        .as_deref()
        .and_then(|aid| initial_status.tabs.iter().find(|t| t.id == aid))
        .filter(|t| tab_matches_isolation(t))
        .map(|t| t.id.clone())
        .or_else(|| {
            initial_status
                .tabs
                .iter()
                .find(|t| {
                    t.owner_thread_id.as_deref() == Some(ctx.thread_id.as_str())
                        && t.isolated == effective_isolated
                })
                .map(|t| t.id.clone())
        });

    if let Some(ref target_url) = normalized_url {
        let target_trimmed = target_url.trim_end_matches('/');
        if let Some(existing) = initial_status.tabs.iter().find(|t| {
            t.url.trim().trim_end_matches('/') == target_trimmed && tab_matches_isolation(t)
        }) {
            let _ = rt.browser.activate_tab(&existing.id).await;
            tab_id = Some(existing.id.clone());
        } else {
            let created = rt
                .browser
                .new_tab_with_options(
                    Some(target_url),
                    crate::browser::NewTabOptions {
                        thread_id: Some(ctx.thread_id.clone()),
                        agent_id: Some(ctx.agent_id.clone()),
                        label: None,
                        mission_id: ctx.mission_id.clone(),
                        is_agent_tab: true,
                        isolated: Some(effective_isolated),
                    },
                )
                .await?;
            tab_id = Some(created.id);
        }
    } else if tab_id.is_none() && effective_isolated {
        let created = rt
            .browser
            .new_tab_with_options(
                Some("about:blank"),
                crate::browser::NewTabOptions {
                    thread_id: Some(ctx.thread_id.clone()),
                    agent_id: Some(ctx.agent_id.clone()),
                    label: None,
                    mission_id: ctx.mission_id.clone(),
                    is_agent_tab: true,
                    isolated: Some(true),
                },
            )
            .await?;
        tab_id = Some(created.id);
    }

    if let Some(ref tid) = tab_id {
        let owned_by_other = initial_status
            .tabs
            .iter()
            .find(|t| t.id == *tid)
            .and_then(|t| t.owner_thread_id.as_deref())
            .is_some_and(|owner| owner != ctx.thread_id.as_str());
        if !owned_by_other {
            rt.browser.claim_tab_for_thread(
                tid,
                ctx.thread_id.clone(),
                Some(ctx.agent_id.clone()),
                None,
                ctx.mission_id.clone(),
                true,
            );
        }
    }

    let status = rt.browser.status().await;
    let active_url = normalized_url.clone().or_else(|| {
        tab_id
            .as_deref()
            .and_then(|tid| status.tabs.iter().find(|t| t.id == tid))
            .or_else(|| {
                status
                    .active_target_id
                    .as_deref()
                    .and_then(|aid| status.tabs.iter().find(|t| t.id == aid))
            })
            .or_else(|| status.tabs.first())
            .map(|t| t.url.clone())
    });

    let _ = rt.bus.publish(BusEvent::new(
        "browser.open_requested",
        EventKind::CustomTopic,
        Some(ctx.agent_id.clone()),
        Some(ctx.thread_id.clone()),
        Some(ctx.run_id.clone()),
        ctx.correlation.clone(),
        json!({
            "url": active_url,
            "tab_id": tab_id,
            "thread_id": ctx.thread_id,
            "show_stage": show_stage,
            "isolated": effective_isolated,
            "status": status,
        }),
    ));

    Ok(json!({
        "status": "opened",
        "url": active_url,
        "tab_id": tab_id,
        "show_stage": show_stage,
        "isolated": effective_isolated,
        "running": status.running,
        "summary": match active_url.as_deref() {
            Some(u) if !u.is_empty() && u != "about:blank" => {
                format!("Opened {u} in the integrated Live Browser")
            }
            _ => "Opened the integrated Live Browser".to_string(),
        },
    }))
}

pub(crate) async fn tool_browser_screenshot(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let requested_url = match opt_str(args, "url") {
        Some(u) => Some(crate::browser::validate_browser_url(&normalize_browser_url(u))?),
        None => None,
    };
    let mut tab_id = opt_str(args, "tab_id").map(str::to_string);
    let wait_ms = args
        .get("wait_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(600)
        .min(10_000);
    let full_page = opt_bool(args, "full_page").unwrap_or(false);
    let save_path = opt_str(args, "save_path").map(str::to_string);
    let show_stage = opt_bool(args, "show_stage").unwrap_or(true);

    // Enforce workspace containment on `save_path` up front before touching the browser.
    let validated_save_path = if let Some(ref raw_save) = save_path {
        let (workdir, fs_scope) = resolve_thread_workdir_and_fs_scope(rt, ctx);
        Some(validate_screenshot_save_path(raw_save, &workdir, fs_scope)?)
    } else {
        None
    };

    // If a URL was provided, open or focus it first so we capture the right page cleanly.
    if let Some(ref target_url) = requested_url {
        let initial_status = rt.browser.ensure_running().await?;
        let thread_isolated = rt.browser.is_thread_isolated(&ctx.thread_id);
        let target_trimmed = target_url.trim_end_matches('/');
        if let Some(existing) = initial_status.tabs.iter().find(|t| {
            t.url.trim().trim_end_matches('/') == target_trimmed
                && if thread_isolated {
                    t.isolated && t.owner_thread_id.as_deref() == Some(ctx.thread_id.as_str())
                } else {
                    !t.isolated
                        && (t.owner_thread_id.as_deref() == Some(ctx.thread_id.as_str())
                            || t.owner_thread_id.is_none())
                }
        }) {
            let _ = rt.browser.activate_tab(&existing.id).await;
            tab_id = Some(existing.id.clone());
        } else {
            let created = rt
                .browser
                .new_tab_with_options(
                    Some(target_url),
                    crate::browser::NewTabOptions {
                        thread_id: Some(ctx.thread_id.clone()),
                        agent_id: Some(ctx.agent_id.clone()),
                        label: None,
                        mission_id: ctx.mission_id.clone(),
                        is_agent_tab: true,
                        isolated: Some(thread_isolated),
                    },
                )
                .await?;
            tab_id = Some(created.id);
        }
        if let Some(ref tid) = tab_id {
            rt.browser.claim_tab_for_thread(
                tid,
                ctx.thread_id.clone(),
                Some(ctx.agent_id.clone()),
                None,
                ctx.mission_id.clone(),
                true,
            );
        }
        let post_open = rt.browser.status().await;
        let _ = rt.bus.publish(BusEvent::new(
            "browser.open_requested",
            EventKind::CustomTopic,
            Some(ctx.agent_id.clone()),
            Some(ctx.thread_id.clone()),
            Some(ctx.run_id.clone()),
            ctx.correlation.clone(),
            json!({
                "url": target_url,
                "tab_id": tab_id,
                "thread_id": ctx.thread_id,
                "show_stage": show_stage,
                "status": post_open,
            }),
        ));
    }

    if tab_id.is_none() {
        let cur_status = rt.browser.status().await;
        if let Some(owned) = cur_status
            .tabs
            .iter()
            .find(|t| t.owner_thread_id.as_deref() == Some(ctx.thread_id.as_str()))
        {
            tab_id = Some(owned.id.clone());
        }
    }

    if wait_ms > 0 {
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    }

    let (png_bytes, tab) = rt
        .browser
        .capture_screenshot(tab_id.as_deref(), full_page)
        .await?;

    // Optionally save a copy to disk when the caller requested a specific path
    let mut saved_path_str: Option<String> = None;
    if let Some(resolved) = validated_save_path {
        if let Some(parent) = resolved.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&resolved, &png_bytes)
            .map_err(|err| anyhow!("failed to save screenshot to `{}`: {err}", resolved.display()))?;
        saved_path_str = Some(resolved.to_string_lossy().to_string());
    }

    // Persist into thread attachments store so Chat renders it natively via `/api/attachments/...`
    let caption = opt_str(args, "caption")
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if !tab.title.trim().is_empty() && tab.title != "about:blank" {
                tab.title.clone()
            } else {
                "Browser screenshot".to_string()
            }
        });
    let safe_caption = caption.replace(['[', ']', '\r', '\n'], " ");
    let filename = format!("browser-screenshot-{}.png", Utc::now().format("%Y%m%d-%H%M%S"));
    let root = crate::attachment_store::attachments_root_for_db(&rt.cfg.daemon.db_path);
    let record = crate::attachment_store::save_attachment_bytes(
        &root,
        &ctx.thread_id,
        &filename,
        "image/png",
        &png_bytes,
        Some("image"),
        Some("browser_screenshot".to_string()),
        None,
        None,
    )
    .map_err(|err| anyhow!("failed to persist screenshot attachment: {err:?}"))?;

    let url = record
        .url
        .clone()
        .unwrap_or_else(|| format!("/api/attachments/{}/{}", ctx.thread_id, record.id));
    let markdown = format!("![{safe_caption}]({url})");

    let _ = rt.bus.publish(BusEvent::new(
        "browser.screenshot_captured",
        EventKind::CustomTopic,
        Some(ctx.agent_id.clone()),
        Some(ctx.thread_id.clone()),
        Some(ctx.run_id.clone()),
        ctx.correlation.clone(),
        json!({
            "attachment": record,
            "url": url,
            "tab_id": tab.id,
            "tab_url": tab.url,
            "tab_title": tab.title,
            "saved_path": saved_path_str,
        }),
    ));

    Ok(json!({
        "status": "captured",
        "attachment_id": record.id,
        "url": url,
        "markdown": markdown,
        "caption": safe_caption,
        "size_bytes": png_bytes.len(),
        "saved_path": saved_path_str,
        "tab_id": tab.id,
        "tab_url": tab.url,
        "tab_title": tab.title,
        "hint": "Embed the exact `markdown` string in your response so the screenshot renders inline in Chat.",
        "summary": format!(
            "Captured screenshot of {} ({} KB) — embed `{}` in your reply",
            if tab.title.trim().is_empty() { tab.url.as_str() } else { tab.title.as_str() },
            (png_bytes.len() + 1023) / 1024,
            markdown
        ),
    }))
}

pub(crate) fn tool_show_image(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let raw_path = opt_str(args, "path")
        .ok_or_else(|| anyhow!("`path` is required and must point to a local image file"))?;
    let trimmed = raw_path.trim();
    let parsed_path = if let Some(rest) = trimmed.strip_prefix("file://") {
        let without_host = rest.strip_prefix("localhost").unwrap_or(rest);
        #[cfg(windows)]
        {
            let p = without_host.strip_prefix('/').unwrap_or(without_host);
            std::path::PathBuf::from(p.replace('/', "\\"))
        }
        #[cfg(not(windows))]
        {
            std::path::PathBuf::from(without_host)
        }
    } else {
        std::path::PathBuf::from(trimmed)
    };

    let workdir = rt
        .db
        .get_thread(&ctx.thread_id)
        .ok()
        .flatten()
        .and_then(|t| t.working_directory)
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| rt.current_default_working_directory());
    let workdir_path = std::path::PathBuf::from(&workdir);

    let resolved = if parsed_path.is_absolute() {
        parsed_path
    } else {
        workdir_path.join(parsed_path)
    };

    let canon = std::fs::canonicalize(&resolved)
        .map_err(|err| anyhow!("image file `{}` not found: {err}", resolved.display()))?;
    if !canon.is_file() {
        return Err(anyhow!("`{}` is not a file", canon.display()));
    }

    let thread_attachments_dir = crate::attachment_store::thread_attachments_dir_for_db(
        &rt.cfg.daemon.db_path,
        &ctx.thread_id,
    );
    validate_image_path_within_allowed_roots(
        &canon,
        &workdir_path,
        thread_attachments_dir.as_deref(),
    )?;

    let ext = canon
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        _ => {
            return Err(anyhow!(
                "unsupported image type `.{ext}` (expected png, jpg, jpeg, webp, gif, or svg)"
            ));
        }
    };

    let bytes = std::fs::read(&canon)
        .map_err(|err| anyhow!("failed to read `{}`: {err}", canon.display()))?;
    if bytes.len() > crate::attachment_store::MAX_ATTACHMENT_BYTES {
        return Err(anyhow!("image exceeds 20 MB maximum size"));
    }

    let filename = canon
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image.png")
        .to_string();
    let caption = opt_str(args, "caption")
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| filename.clone())
        .replace(['[', ']', '\r', '\n'], " ");

    let root = crate::attachment_store::attachments_root_for_db(&rt.cfg.daemon.db_path);
    let record = crate::attachment_store::save_attachment_bytes(
        &root,
        &ctx.thread_id,
        &filename,
        mime,
        &bytes,
        Some("image"),
        Some("agent_image".to_string()),
        None,
        None,
    )
    .map_err(|err| anyhow!("failed to attach image: {err:?}"))?;

    let url = record
        .url
        .clone()
        .unwrap_or_else(|| format!("/api/attachments/{}/{}", ctx.thread_id, record.id));
    let markdown = format!("![{caption}]({url})");

    Ok(json!({
        "status": "attached",
        "attachment_id": record.id,
        "url": url,
        "markdown": markdown,
        "caption": caption,
        "size_bytes": bytes.len(),
        "path": canon.to_string_lossy().to_string(),
        "hint": "Embed the exact `markdown` string in your response so the image renders inline in Chat.",
        "summary": format!("Attached `{filename}` for inline Chat display — embed `{markdown}`"),
    }))
}

pub(crate) async fn tool_browser_request_handoff(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let reason = opt_str(args, "reason")
        .ok_or_else(|| anyhow!("`reason` is required and cannot be empty"))?
        .to_string();
    let requested_url = match opt_str(args, "url") {
        Some(u) => Some(crate::browser::validate_browser_url(&normalize_browser_url(u))?),
        None => None,
    };
    let requested_tab_id = opt_str(args, "tab_id").map(str::to_string);
    let wait_secs = args
        .get("wait_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(300)
        .clamp(1, 900);

    // Ensure shared CDP Chromium is running and open/focus requested URL when supplied.
    let initial_status = rt.browser.ensure_running().await?;
    let thread_isolated = rt.browser.is_thread_isolated(&ctx.thread_id);
    let tab_matches_isolation = |t: &crate::browser::BrowserTabInfo| -> bool {
        if thread_isolated {
            t.isolated && t.owner_thread_id.as_deref() == Some(ctx.thread_id.as_str())
        } else {
            !t.isolated
                && (t.owner_thread_id.as_deref() == Some(ctx.thread_id.as_str())
                    || t.owner_thread_id.is_none())
        }
    };
    let mut handoff_tab_id = requested_tab_id.or_else(|| {
        // Prefer an active or existing tab owned by this thread; only fall back to the
        // global active tab if it is unowned so we never hijack another thread's tab.
        let active_owned = initial_status
            .active_target_id
            .as_deref()
            .and_then(|aid| initial_status.tabs.iter().find(|t| t.id == aid))
            .filter(|t| tab_matches_isolation(t))
            .map(|t| t.id.clone());
        active_owned.or_else(|| {
            initial_status
                .tabs
                .iter()
                .find(|t| {
                    t.owner_thread_id.as_deref() == Some(ctx.thread_id.as_str())
                        && t.isolated == thread_isolated
                })
                .map(|t| t.id.clone())
        })
    });
    if let Some(ref target_url) = requested_url {
        if let Some(existing) = initial_status
            .tabs
            .iter()
            .find(|t| t.url.trim() == target_url.trim() && tab_matches_isolation(t))
        {
            let _ = rt.browser.activate_tab(&existing.id).await;
            handoff_tab_id = Some(existing.id.clone());
        } else {
            let created = rt
                .browser
                .new_tab_with_options(
                    Some(target_url),
                    crate::browser::NewTabOptions {
                        thread_id: Some(ctx.thread_id.clone()),
                        agent_id: Some(ctx.agent_id.clone()),
                        label: None,
                        mission_id: ctx.mission_id.clone(),
                        is_agent_tab: true,
                        isolated: Some(thread_isolated),
                    },
                )
                .await?;
            handoff_tab_id = Some(created.id);
        }
    }

    if let Some(ref tid) = handoff_tab_id {
        let owned_by_other = initial_status
            .tabs
            .iter()
            .find(|t| t.id == *tid)
            .and_then(|t| t.owner_thread_id.as_deref())
            .is_some_and(|owner| owner != ctx.thread_id.as_str());
        if !owned_by_other {
            rt.browser.claim_tab_for_thread(
                tid,
                ctx.thread_id.clone(),
                Some(ctx.agent_id.clone()),
                None,
                ctx.mission_id.clone(),
                true,
            );
        }
    }

    let pre_status = rt.browser.status().await;
    let handoff_url = requested_url.clone().or_else(|| {
        handoff_tab_id
            .as_deref()
            .and_then(|tid| pre_status.tabs.iter().find(|t| t.id == tid))
            .or_else(|| {
                pre_status
                    .active_target_id
                    .as_deref()
                    .and_then(|aid| pre_status.tabs.iter().find(|t| t.id == aid))
            })
            .or_else(|| pre_status.tabs.first())
            .map(|t| t.url.clone())
            .filter(|u| !u.trim().is_empty())
    });

    let _handoff = rt.browser.take_over_for(
        Some(reason.clone()),
        handoff_url.clone(),
        Some(ctx.thread_id.clone()),
        Some(ctx.agent_id.clone()),
        handoff_tab_id.clone(),
    );

    let agent_name = rt
        .get_agent(&ctx.agent_id)
        .map(|a| a.meta.name)
        .unwrap_or_else(|_| {
            if ctx.agent_id == "jarvis" {
                "Jarvis".to_string()
            } else {
                ctx.agent_id.clone()
            }
        });

    let status = rt.browser.status().await;
    // Durable EventBus publish; Layer 6 NotificationRouter enforces quiet hours, dedup,
    // and dispatches UI/Teams/Slack/Telegram handoff alerts. Topic remains
    // `browser.handoff_requested` for UI `browserStore.ts` compatibility.
    let _ = rt.bus.publish(
        BusEvent::new(
            "browser.handoff_requested",
            EventKind::BrowserHandoffRequested,
            Some(ctx.agent_id.clone()),
            Some(ctx.thread_id.clone()),
            Some(ctx.run_id.clone()),
            ctx.correlation.clone(),
            json!({
                "reason": reason,
                "url": handoff_url,
                "tab_id": handoff_tab_id,
                "agent_id": ctx.agent_id,
                "agent_name": agent_name,
                "thread_id": ctx.thread_id,
                "run_id": ctx.run_id,
                "control_owner": status.control_owner,
                "headed": status.headed,
                "status": status,
            }),
        )
        .with_mission_id(ctx.mission_id.clone()),
    );

    let wait_outcome = rt
        .browser
        .wait_for_agent_control_for(
            Some(&ctx.thread_id),
            handoff_tab_id.as_deref(),
            Duration::from_secs(wait_secs),
        )
        .await;

    let post_status = rt.browser.status().await;
    let active_url = handoff_tab_id
        .as_deref()
        .and_then(|tid| post_status.tabs.iter().find(|t| t.id == tid))
        .or_else(|| {
            post_status
                .active_target_id
                .as_deref()
                .and_then(|aid| post_status.tabs.iter().find(|t| t.id == aid))
        })
        .or_else(|| post_status.tabs.first())
        .map(|t| t.url.clone())
        .filter(|u| !u.trim().is_empty())
        .or(handoff_url);

    let (handoff_status, note) = match wait_outcome {
        ControlWaitOutcome::HandedBack(note) => ("handed_back", note),
        ControlWaitOutcome::TimedOut => ("timeout", None),
    };

    Ok(json!({
        "status": handoff_status,
        "note": note,
        "tab_id": handoff_tab_id,
        "active_url": active_url,
        "notification_routed": true,
        "summary": if handoff_status == "handed_back" {
            format!("User handed browser control back after `{}`", truncate_str(&reason, 80))
        } else {
            format!("Timed out after {}s waiting for browser hand back (`{}`)", wait_secs, truncate_str(&reason, 80))
        },
    }))
}

pub(crate) fn tool_list_subagents(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    if let Some(sub_id) = opt_str(args, "subagent_id") {
        let rec = rt
            .db
            .get_subagent_run(sub_id)?
            .ok_or_else(|| anyhow!("subagent `{sub_id}` not found"))?;
        let tool_calls: Vec<Value> = rec
            .tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "tool_call_id": tc.tool_call_id,
                    "tool_name": tc.tool_name,
                    "status": tc.status,
                    "result_preview": tc.result_preview.as_deref().map(|s| truncate_str(s, 500)),
                    "error": tc.error,
                    "started_at": tc.started_at,
                    "finished_at": tc.finished_at,
                })
            })
            .collect();
        return Ok(json!({
            "subagent": {
                "id": rec.id,
                "subagent_id": rec.subagent_id,
                "run_id": rec.run_id,
                "thread_id": rec.thread_id,
                "name": rec.name,
                "display_name": rec.display_name,
                "agent_type": rec.agent_type,
                "execution_mode": rec.execution_mode,
                "model": rec.model,
                "description": rec.description,
                "prompt": rec.prompt.as_deref().map(|s| truncate_str(s, 2000)),
                "status": rec.status,
                "total_tool_calls": rec.total_tool_calls,
                "total_tokens": rec.total_tokens,
                "duration_ms": rec.duration_ms,
                "error": rec.error,
                "output_text": rec.output_text.as_deref().map(|s| truncate_str(s, 3000)),
                "tool_calls": tool_calls,
                "started_at": rec.started_at,
                "finished_at": rec.finished_at,
            },
            "summary": format!("Subagent `{}` ({})", rec.display_name, rec.status),
        }));
    }

    let status_filter = opt_str(args, "status");
    let thread_filter = opt_str(args, "thread_id");
    let run_filter = opt_str(args, "run_id");
    let limit = opt_usize(args, "limit").unwrap_or(30).clamp(1, 100);

    let all = rt.db.list_subagent_runs(thread_filter, 120)?;
    let thread_titles = rt.db.list_thread_titles_map().unwrap_or_default();
    let mut running_count = 0usize;
    let mut items = Vec::new();
    for s in all {
        if s.status == "running" {
            running_count += 1;
        }
        if let Some(st) = status_filter {
            if !s.status.eq_ignore_ascii_case(st) {
                continue;
            }
        }
        if let Some(rid) = run_filter {
            if s.run_id != rid {
                continue;
            }
        }
        items.push(json!({
            "id": s.id,
            "subagent_id": s.subagent_id,
            "display_name": s.display_name,
            "name": s.name,
            "agent_type": s.agent_type,
            "status": s.status,
            "model": s.model,
            "thread_id": s.thread_id,
            "thread_title": thread_titles.get(&s.thread_id),
            "run_id": s.run_id,
            "description": s.description,
            "total_tool_calls": s.total_tool_calls,
            "total_tokens": s.total_tokens,
            "duration_ms": s.duration_ms,
            "error": s.error,
            "started_at": s.started_at,
            "finished_at": s.finished_at,
        }));
        if items.len() >= limit {
            break;
        }
    }

    let active_agent_runs: Vec<Value> = rt
        .db
        .list_runs(100)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| is_active_run_status(&r.status))
        .map(|r| {
            json!({
                "run_id": r.id,
                "agent_id": r.agent_id,
                "thread_id": r.thread_id,
                "thread_title": thread_titles.get(&r.thread_id),
                "status": r.status.as_str(),
                "trigger_source": r.trigger_source,
                "steps_taken": r.steps_taken,
                "started_at": r.started_at,
            })
        })
        .collect();

    Ok(json!({
        "running_subagents_count": running_count,
        "returned_subagents": items.len(),
        "subagents": items,
        "active_agent_runs_count": active_agent_runs.len(),
        "active_agent_runs": active_agent_runs,
        "summary": format!(
            "{} running subagent(s), {} active agent run(s)",
            running_count,
            active_agent_runs.len()
        ),
    }))
}

pub(crate) fn tool_review_traces(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    if let Some(run_id) = opt_str(args, "run_id") {
        let bundle = rt
            .build_run_audit_bundle(run_id)?
            .ok_or_else(|| anyhow!("run `{run_id}` not found"))?;
        let messages: Vec<Value> = bundle
            .messages
            .into_iter()
            .rev()
            .take(40)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|m| {
                json!({
                    "role": m.role,
                    "tool_name": m.tool_name,
                    "content": truncate_str(&m.content, 1200),
                    "created_at": m.created_at,
                })
            })
            .collect();
        let events: Vec<Value> = bundle
            .events
            .into_iter()
            .take(80)
            .map(|e| {
                json!({
                    "topic": e.topic,
                    "kind": e.kind,
                    "created_at": e.created_at,
                    "payload": truncate_str(&e.payload.to_string(), 400),
                })
            })
            .collect();
        return Ok(json!({
            "run": bundle.run,
            "thread": bundle.thread.map(|t| json!({
                "id": t.id,
                "title": t.title,
                "agent_id": t.agent_id,
                "working_directory": t.working_directory,
                "permission_mode": t.permission_mode,
                "agent_mode": t.agent_mode,
            })),
            "approvals": bundle.approvals,
            "clarifications": bundle.clarifications,
            "subagents": bundle.subagents.into_iter().map(|s| json!({
                "id": s.id,
                "display_name": s.display_name,
                "status": s.status,
                "total_tool_calls": s.total_tool_calls,
                "duration_ms": s.duration_ms,
                "error": s.error,
            })).collect::<Vec<_>>(),
            "messages": messages,
            "events": events,
            "summary": format!("Audited run `{run_id}` ({})", bundle.run.status.as_str()),
        }));
    }

    let status_filter = opt_str(args, "status");
    let agent_filter = opt_str(args, "agent_id");
    let thread_filter = opt_str(args, "thread_id");
    let limit = opt_usize(args, "limit").unwrap_or(15).clamp(1, 50);

    let runs = rt.db.list_runs(150).unwrap_or_default();
    let events = rt.db.list_events(300).unwrap_or_default();
    let thread_titles = rt.db.list_thread_titles_map().unwrap_or_default();
    let agent_names: HashMap<String, String> = rt
        .list_agent_summaries()
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();

    let mut run_to_corr: HashMap<String, String> = HashMap::new();
    let mut grouped: HashMap<String, (Vec<RunRecord>, Vec<BusEvent>)> = HashMap::new();
    for run in runs {
        run_to_corr.insert(run.id.clone(), run.correlation_id.clone());
        grouped
            .entry(run.correlation_id.clone())
            .or_insert_with(|| (Vec::new(), Vec::new()))
            .0
            .push(run);
    }
    for ev in events {
        let target_corr = ev
            .run_id
            .as_deref()
            .and_then(|rid| run_to_corr.get(rid))
            .cloned()
            .unwrap_or_else(|| ev.correlation.correlation_id.clone());
        grouped
            .entry(target_corr)
            .or_insert_with(|| (Vec::new(), Vec::new()))
            .1
            .push(ev);
    }

    let mut traces: Vec<(String, Value)> = Vec::new();
    for (corr_id, (mut c_runs, mut c_events)) in grouped {
        c_runs.sort_by_key(|r| r.started_at);
        c_events.sort_by_key(|e| e.created_at);

        let agent_id = c_runs
            .first()
            .map(|r| r.agent_id.clone())
            .or_else(|| c_events.iter().find_map(|e| e.agent_id.clone()))
            .unwrap_or_else(|| "system".to_string());
        let thread_id = c_runs
            .first()
            .map(|r| r.thread_id.clone())
            .or_else(|| c_events.iter().find_map(|e| e.thread_id.clone()));

        if let Some(af) = agent_filter {
            if agent_id != af {
                continue;
            }
        }
        if let Some(tf) = thread_filter {
            if thread_id.as_deref() != Some(tf) {
                continue;
            }
        }

        let status = if c_runs.iter().any(|r| r.status == RunStatus::Failed) {
            "failed"
        } else if c_runs.iter().any(|r| r.status == RunStatus::Running) {
            "running"
        } else if c_runs.iter().any(|r| r.status == RunStatus::WaitingApproval) {
            "waiting_approval"
        } else if c_runs.iter().any(|r| r.status == RunStatus::WaitingInput) {
            "waiting_input"
        } else if c_runs.iter().any(|r| r.status == RunStatus::WaitingAuth) {
            "waiting_auth"
        } else if c_runs.iter().any(|r| r.status == RunStatus::Canceled) {
            "canceled"
        } else {
            "completed"
        };

        if let Some(sf) = status_filter {
            if !status.eq_ignore_ascii_case(sf) {
                continue;
            }
        }

        let started_at = c_runs
            .first()
            .map(|r| r.started_at)
            .into_iter()
            .chain(c_events.first().map(|e| e.created_at))
            .min()
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_default();

        let duration_ms = if !c_runs.is_empty() {
            let start = c_runs.iter().map(|r| r.started_at).min();
            let end = c_runs.iter().filter_map(|r| r.finished_at).max();
            match (start, end) {
                (Some(s), Some(e)) => Some((e - s).num_milliseconds().max(0) as u64),
                _ => None,
            }
        } else {
            None
        };

        let agent_name = agent_names
            .get(&agent_id)
            .cloned()
            .unwrap_or_else(|| agent_id.clone());
        let title = thread_id
            .as_deref()
            .and_then(|tid| thread_titles.get(tid).cloned())
            .unwrap_or_else(|| format!("{agent_name} trace"));

        let tool_calls: Vec<String> = c_events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::ToolCallStarted))
            .filter_map(|e| {
                e.payload
                    .get("tool_name")
                    .or_else(|| e.payload.get("tool"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .take(25)
            .collect();

        let run_summaries: Vec<Value> = c_runs
            .iter()
            .map(|r| {
                json!({
                    "run_id": r.id,
                    "agent_id": r.agent_id,
                    "status": r.status.as_str(),
                    "trigger_source": r.trigger_source,
                    "steps_taken": r.steps_taken,
                    "dry_run": r.dry_run,
                    "error": r.error,
                    "started_at": r.started_at,
                    "finished_at": r.finished_at,
                })
            })
            .collect();

        traces.push((
            started_at.clone(),
            json!({
                "correlation_id": corr_id,
                "title": title,
                "agent_id": agent_id,
                "agent_name": agent_name,
                "thread_id": thread_id,
                "status": status,
                "started_at": started_at,
                "duration_ms": duration_ms,
                "run_count": run_summaries.len(),
                "event_count": c_events.len(),
                "tools_used": tool_calls,
                "runs": run_summaries,
            }),
        ));
    }

    traces.sort_by(|a, b| b.0.cmp(&a.0));
    let out: Vec<Value> = traces.into_iter().take(limit).map(|(_, v)| v).collect();

    Ok(json!({
        "returned_count": out.len(),
        "traces": out,
        "summary": format!("Reviewed {} workflow trace(s)", out.len()),
    }))
}

pub(crate) async fn tool_manage_run(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let action = opt_str(args, "action").ok_or_else(|| anyhow!("`action` is required"))?;
    match action {
        "cancel" => {
            let run_id = opt_str(args, "run_id")
                .ok_or_else(|| anyhow!("`run_id` is required for cancel"))?;
            let reason = opt_str(args, "reason").map(|s| s.to_string());
            let canceled = rt.cancel_run(run_id, reason);
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.run_canceled",
                json!({ "run_id": run_id, "canceled_run_ids": canceled }),
            );
            Ok(json!({
                "action": "cancel",
                "run_id": run_id,
                "canceled_run_ids": canceled,
                "summary": format!("Canceled run `{run_id}`"),
            }))
        }
        "replay" => {
            let run_id = opt_str(args, "run_id")
                .ok_or_else(|| anyhow!("`run_id` is required for replay"))?;
            let dry_run = opt_bool(args, "dry_run").unwrap_or(true);
            let replayed = rt.replay_run(run_id, dry_run).await?;
            Ok(json!({
                "action": "replay",
                "source_run_id": run_id,
                "dry_run": dry_run,
                "replayed_run": replayed,
                "summary": format!("Replayed run `{run_id}` (new run `{}`)", replayed.id),
            }))
        }
        "cleanup_orphaned_traces" => {
            let deleted = rt.db.cleanup_orphaned_events()?;
            emit_ui_refresh(
                rt,
                ctx,
                "control_plane.traces_cleaned",
                json!({ "deleted_events": deleted }),
            );
            Ok(json!({
                "action": "cleanup_orphaned_traces",
                "deleted_events": deleted,
                "summary": format!("Cleaned up {deleted} orphaned trace event(s)"),
            }))
        }
        other => Err(anyhow!("unsupported run action `{other}`")),
    }
}

pub(crate) fn tool_list_pending_gates(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let pending_only = opt_bool(args, "pending_only").unwrap_or(true);
    let limit = opt_usize(args, "limit").unwrap_or(30).clamp(1, 100);
    let thread_titles = rt.db.list_thread_titles_map().unwrap_or_default();

    let approvals: Vec<Value> = rt
        .db
        .list_approvals(pending_only)?
        .into_iter()
        .take(limit)
        .map(|a| {
            json!({
                "id": a.id,
                "run_id": a.run_id,
                "thread_id": a.thread_id,
                "thread_title": thread_titles.get(&a.thread_id),
                "agent_id": a.agent_id,
                "tool_name": a.tool_name,
                "reason": a.reason,
                "risk": a.risk,
                "category": a.category,
                "status": a.status.as_str(),
                "created_at": a.created_at,
                "decided_at": a.decided_at,
            })
        })
        .collect();

    let rec_indices = rt
        .db
        .list_clarification_recommended_indices()
        .unwrap_or_default();
    let clarifications: Vec<Value> = rt
        .db
        .list_clarifications(pending_only)?
        .into_iter()
        .take(limit)
        .map(|c| {
            let rec_idx = rec_indices.get(&c.id).copied();
            json!({
                "id": c.id,
                "run_id": c.run_id,
                "thread_id": c.thread_id,
                "thread_title": thread_titles.get(&c.thread_id),
                "agent_id": c.agent_id,
                "agent_name": c.agent_name,
                "question": c.question,
                "context": c.context,
                "options": c.options,
                "recommended_index": rec_idx,
                "status": c.status,
                "answer": c.answer,
                "created_at": c.created_at,
            })
        })
        .collect();

    Ok(json!({
        "pending_only": pending_only,
        "approvals_count": approvals.len(),
        "clarifications_count": clarifications.len(),
        "approvals": approvals,
        "clarifications": clarifications,
        "summary": format!(
            "{} approval(s), {} clarification(s)",
            approvals.len(),
            clarifications.len()
        ),
    }))
}

#[cfg(test)]
mod browser_containment_tests {
    use super::*;
    use jarvis_core::FilesystemScope;
    use std::fs;

    #[test]
    fn screenshot_save_path_enforces_workspace_containment_by_fs_scope() {
        let base = std::env::temp_dir().join(format!(
            "jarvis-screenshot-contain-{}",
            uuid::Uuid::new_v4()
        ));
        let workdir = base.join("workspace");
        let outside = base.join("outside");
        fs::create_dir_all(&workdir).unwrap();
        fs::create_dir_all(&outside).unwrap();

        // ReadOnly rejects ALL disk save_paths, even inside workspace
        assert!(
            validate_screenshot_save_path("shot.png", &workdir, FilesystemScope::ReadOnly)
                .is_err()
        );

        // IsolatedWrite permits relative and absolute paths strictly inside workspace
        let in_ws = validate_screenshot_save_path(
            "nested/dir/shot.png",
            &workdir,
            FilesystemScope::IsolatedWrite,
        )
        .expect("in-workspace nested save_path allowed");
        assert!(in_ws.starts_with(fs::canonicalize(&workdir).unwrap()));

        let abs_in_ws = validate_screenshot_save_path(
            &workdir.join("abs.png").to_string_lossy(),
            &workdir,
            FilesystemScope::IsolatedWrite,
        )
        .expect("absolute in-workspace save_path allowed");
        assert!(abs_in_ws.starts_with(fs::canonicalize(&workdir).unwrap()));

        // IsolatedWrite rejects traversal and outside absolute paths
        assert!(validate_screenshot_save_path(
            "../outside/escape.png",
            &workdir,
            FilesystemScope::IsolatedWrite,
        )
        .is_err());
        assert!(validate_screenshot_save_path(
            &outside.join("escape.png").to_string_lossy(),
            &workdir,
            FilesystemScope::IsolatedWrite,
        )
        .is_err());

        // IsolatedWrite rejects symlink escape & dangling symlinks
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link_out = workdir.join("link_out");
            symlink(&outside, &link_out).unwrap();
            assert!(validate_screenshot_save_path(
                "link_out/evil.png",
                &workdir,
                FilesystemScope::IsolatedWrite,
            )
            .is_err());

            let dangling = workdir.join("dangling.png");
            symlink(outside.join("nonexistent.png"), &dangling).unwrap();
            assert!(validate_screenshot_save_path(
                "dangling.png",
                &workdir,
                FilesystemScope::IsolatedWrite,
            )
            .is_err());
        }

        // FullAccess allows explicit external path
        let full = validate_screenshot_save_path(
            &outside.join("ok.png").to_string_lossy(),
            &workdir,
            FilesystemScope::FullAccess,
        )
        .expect("FullAccess permits external save_path");
        assert_eq!(full, outside.join("ok.png"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn show_image_enforces_workspace_or_thread_attachment_store_containment() {
        let base = std::env::temp_dir().join(format!(
            "jarvis-show-image-contain-{}",
            uuid::Uuid::new_v4()
        ));
        let workdir = base.join("workspace");
        let thread_att = base.join("attachments").join("thread-1");
        let other_thread_att = base.join("attachments").join("thread-2");
        let outside = base.join("outside");
        fs::create_dir_all(&workdir).unwrap();
        fs::create_dir_all(&thread_att).unwrap();
        fs::create_dir_all(&other_thread_att).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let ws_img = workdir.join("chart.png");
        let att_img = thread_att.join("shot.png");
        let other_att_img = other_thread_att.join("secret.png");
        let outside_img = outside.join("leak.png");
        for p in [&ws_img, &att_img, &other_att_img, &outside_img] {
            fs::write(p, [0x89, b'P', b'N', b'G']).unwrap();
        }

        // Allowed: inside workspace
        validate_image_path_within_allowed_roots(
            &fs::canonicalize(&ws_img).unwrap(),
            &workdir,
            Some(&thread_att),
        )
        .expect("workspace image allowed");

        // Allowed: inside current thread's attachment store
        validate_image_path_within_allowed_roots(
            &fs::canonicalize(&att_img).unwrap(),
            &workdir,
            Some(&thread_att),
        )
        .expect("thread attachment image allowed");

        // Rejected: outside workspace & attachment store
        assert!(validate_image_path_within_allowed_roots(
            &fs::canonicalize(&outside_img).unwrap(),
            &workdir,
            Some(&thread_att),
        )
        .is_err());

        // Rejected: another thread's attachment store
        assert!(validate_image_path_within_allowed_roots(
            &fs::canonicalize(&other_att_img).unwrap(),
            &workdir,
            Some(&thread_att),
        )
        .is_err());

        // Rejected: symlink inside workspace pointing outside
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let evil_link = workdir.join("evil.png");
            symlink(&outside_img, &evil_link).unwrap();
            assert!(validate_image_path_within_allowed_roots(
                &fs::canonicalize(&evil_link).unwrap(),
                &workdir,
                Some(&thread_att),
            )
            .is_err());
        }

        let _ = fs::remove_dir_all(&base);
    }
}
