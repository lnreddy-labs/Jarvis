use super::{opt_bool, opt_str, opt_string_vec, opt_usize, spec, truncate_str};
use crate::harness::HarnessCustomToolSpec;
use crate::state::{AgentRuntime, AppToolCallContext};
use anyhow::{anyhow, Result};
use jarvis_core::{AddSwarmWorkerRequest, CreateSwarmRequest, MergeSwarmWorktreeRequest};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn specs() -> Vec<HarnessCustomToolSpec> {
    vec![
        spec(
            "jarvis_swarm_create",
            "Create Agent Swarm",
            "Create a new multi-agent Jarvis Swarm with a shared message board so you can spawn and coordinate parallel specialist workers.",
            json!({
                "type": "object",
                "required": ["goal"],
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Optional short title for the swarm (auto-derived from goal if omitted)."
                    },
                    "goal": {
                        "type": "string",
                        "description": "Clear overall goal for the swarm."
                    },
                    "working_directory": {
                        "type": "string",
                        "description": "Optional workspace path (defaults to current thread's working directory)."
                    },
                    "workers": {
                        "type": "array",
                        "description": "Optional initial wave of workers to spawn immediately in one call (each matching AddSwarmWorkerRequest).",
                        "items": {
                            "type": "object",
                            "required": ["roster_name"],
                            "properties": {
                                "roster_name": {
                                    "type": "string",
                                    "description": "Short lowercase worker name (max 24 chars)."
                                },
                                "agent_id": {
                                    "type": "string",
                                    "description": "Optional Jarvis persistent specialist agent ID."
                                },
                                "archetype": {
                                    "type": "string",
                                    "enum": ["engineer", "researcher", "sentinel", "analyst", "custom"],
                                    "description": "Optional starter archetype for ephemeral worker capability narrowing."
                                },
                                "role": {
                                    "type": "string",
                                    "description": "Optional human-readable role label."
                                },
                                "model": {
                                    "type": "string",
                                    "description": "Optional model override for this worker."
                                },
                                "workspace_mode": {
                                    "type": "string",
                                    "enum": ["inherit", "worktree"],
                                    "description": "'inherit' shares the swarm workspace; 'worktree' creates an isolated git worktree."
                                },
                                "brief": {
                                    "type": "string",
                                    "description": "Self-contained assignment for this worker."
                                }
                            }
                        }
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_add_worker",
            "Add Swarm Worker",
            "Spawn a worker (or a sharded wave of workers via `tasks`) inside an active Jarvis Swarm under a unique roster_name, backed by dedicated threads (and optional isolated git worktrees), and post their initial briefs on the shared board.",
            json!({
                "type": "object",
                "required": ["swarm_id", "roster_name", "brief"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "roster_name": {
                        "type": "string",
                        "description": "Short lowercase worker name (e.g. 'backend', 'frontend', 'verifier'; max 24 chars). When `tasks` is provided, used as the base prefix for `<roster_name>-1`, `<roster_name>-2`, etc."
                    },
                    "agent_id": {
                        "type": "string",
                        "description": "Optional Jarvis persistent specialist agent ID."
                    },
                    "archetype": {
                        "type": "string",
                        "enum": ["engineer", "researcher", "sentinel", "analyst", "custom"],
                        "description": "Optional starter archetype for least-privilege ephemeral worker capability narrowing."
                    },
                    "role": {
                        "type": "string",
                        "description": "Optional human-readable role label (e.g. 'Backend Engineer')."
                    },
                    "model": {
                        "type": "string",
                        "description": "Optional model override for this worker."
                    },
                    "workspace_mode": {
                        "type": "string",
                        "enum": ["inherit", "worktree"],
                        "description": "'inherit' shares the swarm workspace (good for readers/verifiers); 'worktree' creates an isolated git worktree for parallel code editing."
                    },
                    "brief": {
                        "type": "string",
                        "description": "Self-contained assignment specifying what this worker owns, what not to touch, and what done looks like."
                    },
                    "tasks": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of per-worker slice targets. When non-empty, spawns sharded workers `<roster_name>-1`..`<roster_name>-N`, each combining `brief` with its assigned slice target."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_post",
            "Post to Swarm Board",
            "Post a message to a swarm's shared message board. Mentioning `@<roster_name>` or `@all` automatically wakes those workers with unread board messages.",
            json!({
                "type": "object",
                "required": ["swarm_id", "content"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "sender": {
                        "type": "string",
                        "description": "Optional fallback sender identity. Automatically enforced from the calling worker or coordinator thread when invoked inside a swarm."
                    },
                    "content": {
                        "type": "string",
                        "description": "Message body. Include `@<roster_name>` or `@all` to wake peers, and `[done]` when completing your task."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["brief", "update", "done", "review", "user_steer"],
                        "description": "Message kind (default 'update')."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_read_board",
            "Read Swarm Board",
            "Read a swarm's current roster (worker statuses, summaries, worktrees) and shared message board history (optionally filtered with `since_seq`).",
            json!({
                "type": "object",
                "required": ["swarm_id"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "since_seq": {
                        "type": "integer",
                        "description": "Only return messages with seq greater than this sequence number."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Max messages to return (default 50, max 200)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_swarm_read_worker",
            "Read Swarm Worker Transcript",
            "Read a specific swarm worker's full conversation, reasoning, and tool calls from its dedicated thread (useful for synthesizing detailed results or peer review).",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Max most-recent messages to return (default 40, max 100)."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_swarm_update_status",
            "Update Swarm Status",
            "Transition a Jarvis Swarm's lifecycle status (e.g. mark it 'completed' once all worker outputs are verified, or 'paused'/'active'/'failed').",
            json!({
                "type": "object",
                "required": ["swarm_id", "status"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "status": {
                        "type": "string",
                        "enum": ["active", "paused", "completed", "failed"],
                        "description": "New swarm status."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_stop_worker",
            "Stop Swarm Worker",
            "Cancel any active run on a swarm worker and mark it stopped.",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker_id"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker_id": {
                        "type": "string",
                        "description": "Worker ID or roster_name to stop."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_stop_swarm",
            "Stop Entire Swarm",
            "Atomically stop a Jarvis Swarm: cancel all active/blocked worker runs, deny any pending worker approvals, mark workers stopped, and transition the swarm status (defaults to 'paused').",
            json!({
                "type": "object",
                "required": ["swarm_id"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional short reason for stopping the swarm."
                    },
                    "status": {
                        "type": "string",
                        "enum": ["paused", "completed", "failed"],
                        "description": "Optional target swarm status (defaults to 'paused')."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_retry_worker",
            "Retry Swarm Worker",
            "Immediately revive and retry a failed, stopped, or waiting swarm worker on its existing persistent thread (auto-resuming a paused swarm if needed).",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    },
                    "instruction": {
                        "type": "string",
                        "description": "Optional follow-up or recovery instruction to post when waking the worker."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_worktree_diff",
            "Inspect Swarm Worktree Diff",
            "Inspect changed files, diff stats, commits ahead, and unified diff for a swarm worker running in an isolated git worktree.",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    }
                }
            }),
            true,
            true,
        ),
        spec(
            "jarvis_swarm_merge_worktree",
            "Merge Swarm Worktree",
            "Commit any pending changes in a swarm worker's isolated git worktree and cherry-pick its commits into the main swarm workspace (approval-gated).",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    },
                    "commit_message": {
                        "type": "string",
                        "description": "Optional commit message if the worktree has uncommitted changes."
                    },
                    "cleanup_worktree": {
                        "type": "boolean",
                        "description": "If true, remove the isolated git worktree after a successful merge (default false)."
                    }
                }
            }),
            false,
            false,
        ),
        spec(
            "jarvis_swarm_set_worker_model",
            "Switch Swarm Worker Model",
            "Switch a swarm worker's model live mid-swarm (updates both the worker record and its underlying thread; optionally resumes waiting/stopped/errored workers on the new model when `resume: true`).",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker", "model"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    },
                    "model": {
                        "type": "string",
                        "description": "New model identifier to use for the worker."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional short reason noted on the swarm board (e.g. 'quota fallback')."
                    },
                    "resume": {
                        "type": "boolean",
                        "description": "If true and the worker is waiting, stopped, or errored, immediately resume it on the new model (default false)."
                    }
                }
            }),
            true,
            false,
        ),
        spec(
            "jarvis_swarm_remove_worker",
            "Remove Swarm Worker",
            "Permanently remove a worker from a Jarvis Swarm (cancels active runs, deletes its harness session and thread, cleans up its isolated git worktree, and removes it from the roster).",
            json!({
                "type": "object",
                "required": ["swarm_id", "worker"],
                "properties": {
                    "swarm_id": {
                        "type": "string",
                        "description": "Target swarm ID."
                    },
                    "worker": {
                        "type": "string",
                        "description": "Worker roster_name (with or without leading '@') or worker ID."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "If true, force-remove the worker's git worktree even if it has uncommitted changes (default false)."
                    }
                }
            }),
            true,
            false,
        ),
    ]
}

pub(crate) async fn tool_swarm_create(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let goal = opt_str(args, "goal")
        .ok_or_else(|| anyhow!("`goal` is required"))?
        .to_string();
    let title = opt_str(args, "title").map(|s| s.to_string());
    let working_directory = opt_str(args, "working_directory").map(|s| s.to_string());
    let workers: Vec<AddSwarmWorkerRequest> = match args.get("workers") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
            .map_err(|err| anyhow!("invalid `workers` array: {err}"))?,
        _ => Vec::new(),
    };

    let detail = crate::missions::swarm::create_swarm_with_source(
        rt,
        CreateSwarmRequest {
            title,
            goal,
            working_directory,
            coordinator_thread_id: Some(ctx.thread_id.clone()),
            workers,
            auto_start_coordinator: false,
        },
        jarvis_core::MissionSource::Chat,
    )
    .await?;

    let summary = if detail.swarm.workers.is_empty() {
        format!("Created swarm `{}` ({})", detail.swarm.title, detail.swarm.id)
    } else {
        format!(
            "Created swarm `{}` ({}) with {} worker(s)",
            detail.swarm.title,
            detail.swarm.id,
            detail.swarm.workers.len()
        )
    };

    Ok(json!({
        "swarm": detail.swarm,
        "messages": detail.messages,
        "summary": summary,
    }))
}

pub(crate) async fn tool_swarm_add_worker(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let roster_name = opt_str(args, "roster_name")
        .ok_or_else(|| anyhow!("`roster_name` is required"))?
        .to_string();
    let brief = opt_str(args, "brief")
        .ok_or_else(|| anyhow!("`brief` is required"))?
        .to_string();
    let agent_id = opt_str(args, "agent_id").map(|s| s.to_string());
    let archetype = opt_str(args, "archetype").and_then(jarvis_core::ArchetypeId::from_db);
    let role = opt_str(args, "role").map(|s| s.to_string());
    let model = opt_str(args, "model").map(|s| s.to_string());
    let workspace_mode = opt_str(args, "workspace_mode").map(|s| s.to_string());

    if let Some(tasks) = opt_string_vec(args, "tasks").filter(|t| !t.is_empty()) {
        let base_prefix = crate::missions::swarm::sanitize_roster_name(&roster_name);
        let total = tasks.len();
        let mut spawned = Vec::with_capacity(total);
        for (idx, task) in tasks.into_iter().enumerate() {
            let suffix = format!("-{}", idx + 1);
            let max_prefix_len = 24usize.saturating_sub(suffix.len());
            let mut prefix = base_prefix.clone();
            if prefix.len() > max_prefix_len {
                prefix.truncate(max_prefix_len);
                prefix = prefix
                    .trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
                    .to_string();
                if prefix.is_empty() {
                    prefix = "w".to_string();
                }
            }
            let shard_name = format!("{prefix}{suffix}");
            let shard_brief = format!(
                "{brief}\n\n## Assigned Slice ({}/{})\n{task}",
                idx + 1,
                total
            );
            let worker = crate::missions::swarm::add_worker(
                rt,
                swarm_id,
                AddSwarmWorkerRequest {
                    roster_name: shard_name,
                    agent_id: agent_id.clone(),
                    archetype,
                    role: role.clone(),
                    model: model.clone(),
                    workspace_mode: workspace_mode.clone(),
                    brief: Some(shard_brief),
                },
            )
            .await?;
            spawned.push(worker);
        }
        let names: Vec<String> = spawned
            .iter()
            .map(|w| format!("@{}", w.roster_name))
            .collect();
        return Ok(json!({
            "workers": spawned,
            "summary": format!(
                "Spawned {} sharded worker(s) ({}) in swarm `{}`",
                names.len(),
                names.join(", "),
                swarm_id
            ),
        }));
    }

    let worker = crate::missions::swarm::add_worker(
        rt,
        swarm_id,
        AddSwarmWorkerRequest {
            roster_name,
            agent_id,
            archetype,
            role,
            model,
            workspace_mode,
            brief: Some(brief),
        },
    )
    .await?;

    Ok(json!({
        "worker": worker,
        "summary": format!(
            "Spawned worker `@{}` (agent `{}`, workspace `{}`) in swarm `{}`",
            worker.roster_name, worker.agent_id, worker.workspace_mode, swarm_id
        ),
    }))
}

pub(crate) async fn tool_swarm_post(
    rt: &Arc<AgentRuntime>,
    ctx: &AppToolCallContext,
    args: &Value,
) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let content = opt_str(args, "content").ok_or_else(|| anyhow!("`content` is required"))?;
    let kind = opt_str(args, "kind").unwrap_or("update");

    // Enforce true sender identity from the calling thread so workers cannot spoof
    // other workers or the coordinator on the shared board.
    let mut resolved_sender: Option<String> = None;
    if !ctx.thread_id.trim().is_empty() {
        if let Some((worker_swarm, worker)) =
            rt.db.find_swarm_worker_by_thread_id(&ctx.thread_id)?
        {
            if worker_swarm.id == swarm_id {
                resolved_sender = Some(worker.roster_name);
            }
        }
        if resolved_sender.is_none() {
            if let Some(swarm) = rt.db.get_swarm(swarm_id)? {
                if swarm.coordinator_thread_id.as_deref() == Some(ctx.thread_id.as_str()) {
                    resolved_sender = Some("coordinator".to_string());
                }
            }
        }
    }
    let sender = resolved_sender
        .unwrap_or_else(|| opt_str(args, "sender").unwrap_or("coordinator").to_string());

    let msg =
        crate::missions::swarm::post_board_message(rt, swarm_id, &sender, content, kind).await?;

    Ok(json!({
        "message": msg,
        "summary": format!("Posted message #{} as `{}` to swarm `{}`", msg.seq, msg.sender, swarm_id),
    }))
}

pub(crate) fn tool_swarm_read_board(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let since_seq = args.get("since_seq").and_then(|v| v.as_i64());
    let limit = opt_usize(args, "limit").unwrap_or(50).clamp(1, 200);

    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let messages = rt.db.list_swarm_messages(swarm_id, since_seq, limit)?;

    Ok(json!({
        "swarm": swarm,
        "messages": messages,
    }))
}

pub(crate) fn tool_swarm_read_worker(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker_raw = opt_str(args, "worker").ok_or_else(|| anyhow!("`worker` is required"))?;
    let worker_key = worker_raw.trim().trim_start_matches('@').trim();
    if worker_key.is_empty() {
        return Err(anyhow!("`worker` must not be empty"));
    }
    let limit = opt_usize(args, "limit").unwrap_or(40).clamp(1, 100);

    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_key)?
        .ok_or_else(|| anyhow!("worker `{worker_raw}` not found in swarm `{swarm_id}`"))?;

    let all_msgs = rt.db.list_messages(&worker.thread_id, 500)?;
    let total = all_msgs.len();
    let skip = total.saturating_sub(limit);
    let redact = rt.redact_secrets_enabled();

    let messages: Vec<Value> = all_msgs
        .into_iter()
        .skip(skip)
        .map(|m| {
            let content = if redact {
                crate::redact::redact_str(&m.content)
            } else {
                m.content
            };
            let reasoning_text = m.reasoning_text.map(|r| {
                let cleaned = if redact {
                    crate::redact::redact_str(&r)
                } else {
                    r
                };
                truncate_str(&cleaned, 2000)
            });
            let tool_calls = if let Some(tool_name) = m.tool_name {
                json!([{
                    "tool_name": tool_name,
                    "tool_args": m.tool_args,
                }])
            } else {
                json!([])
            };
            json!({
                "id": m.id,
                "role": m.role,
                "agent_id": m.agent_id,
                "content": truncate_str(&content, 4000),
                "reasoning_text": reasoning_text,
                "tool_calls": tool_calls,
                "created_at": m.created_at,
            })
        })
        .collect();

    Ok(json!({
        "worker": {
            "id": worker.id,
            "roster_name": worker.roster_name,
            "agent_id": worker.agent_id,
            "role": worker.role,
            "status": worker.status,
            "thread_id": worker.thread_id,
            "workspace_mode": worker.workspace_mode,
            "worktree_path": worker.worktree_path,
            "last_summary": worker.last_summary,
        },
        "total_messages": total,
        "messages": messages,
        "summary": format!(
            "Read {} of {} messages for worker `@{}` ({})",
            messages.len(),
            total,
            worker.roster_name,
            worker.status
        ),
    }))
}

pub(crate) async fn tool_swarm_update_status(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let status = opt_str(args, "status").ok_or_else(|| anyhow!("`status` is required"))?;

    let swarm = crate::missions::swarm::update_swarm_status(rt, swarm_id, status)
        .await?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;

    Ok(json!({
        "swarm": swarm,
        "summary": format!(
            "Updated swarm `{}` ({}) status to `{}`",
            swarm.title, swarm.id, swarm.status
        ),
    }))
}

pub(crate) async fn tool_swarm_stop_worker(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker_id = opt_str(args, "worker_id").ok_or_else(|| anyhow!("`worker_id` is required"))?;

    let worker = crate::missions::swarm::stop_worker(rt, swarm_id, worker_id).await?;

    Ok(json!({
        "worker": worker,
        "summary": format!("Stopped worker `@{}` in swarm `{}`", worker.roster_name, swarm_id),
    }))
}

pub(crate) async fn tool_swarm_stop_swarm(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let reason = opt_str(args, "reason");
    let status = opt_str(args, "status");

    let swarm = crate::missions::swarm::stop_swarm(rt, swarm_id, reason, status)
        .await?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;

    Ok(json!({
        "swarm": swarm,
        "summary": format!(
            "Stopped swarm `{}` ({}) -> status `{}`",
            swarm.title, swarm.id, swarm.status
        ),
    }))
}

pub(crate) async fn tool_swarm_retry_worker(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker = opt_str(args, "worker")
        .or_else(|| opt_str(args, "worker_id"))
        .ok_or_else(|| anyhow!("`worker` is required"))?;
    let instruction = opt_str(args, "instruction");

    let updated = crate::missions::swarm::retry_worker(rt, swarm_id, worker, instruction).await?;

    Ok(json!({
        "worker": updated,
        "summary": format!(
            "Retried worker `@{}` in swarm `{}` (status: `{}`)",
            updated.roster_name, swarm_id, updated.status
        ),
    }))
}

pub(crate) fn tool_swarm_worktree_diff(rt: &Arc<AgentRuntime>, args: &Value) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker = opt_str(args, "worker")
        .or_else(|| opt_str(args, "worker_id"))
        .ok_or_else(|| anyhow!("`worker` is required"))?;

    let diff = crate::missions::swarm::get_worker_worktree_diff(rt, swarm_id, worker)?;

    Ok(json!({
        "diff": diff,
        "summary": if diff.has_changes {
            format!(
                "Worktree for `@{}` has {} changed file(s)",
                diff.roster_name,
                diff.changed_files.len()
            )
        } else {
            format!("Worktree for `@{}` has no changes", diff.roster_name)
        },
    }))
}

pub(crate) async fn tool_swarm_merge_worktree(
    rt: &Arc<AgentRuntime>,
    args: &Value,
) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker = opt_str(args, "worker")
        .or_else(|| opt_str(args, "worker_id"))
        .ok_or_else(|| anyhow!("`worker` is required"))?;
    let commit_message = opt_str(args, "commit_message").map(|s| s.to_string());
    let cleanup_worktree = opt_bool(args, "cleanup_worktree").unwrap_or(false);

    let result = crate::missions::swarm::merge_worker_worktree(
        rt,
        swarm_id,
        worker,
        MergeSwarmWorktreeRequest {
            commit_message,
            cleanup_worktree,
        },
    )
    .await?;

    Ok(json!({
        "result": result,
        "summary": result.summary,
    }))
}

pub(crate) async fn tool_swarm_set_worker_model(
    rt: &Arc<AgentRuntime>,
    args: &Value,
) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker = opt_str(args, "worker")
        .or_else(|| opt_str(args, "worker_id"))
        .ok_or_else(|| anyhow!("`worker` is required"))?;
    let model = opt_str(args, "model").ok_or_else(|| anyhow!("`model` is required"))?;
    let reason = opt_str(args, "reason");
    let resume = opt_bool(args, "resume").unwrap_or(false);

    let updated =
        crate::missions::swarm::set_worker_model(rt, swarm_id, worker, model, reason, resume)
            .await?;

    Ok(json!({
        "worker": updated,
        "summary": if resume {
            format!(
                "Switched worker `@{}` model to `{}` and requested resume in swarm `{}`",
                updated.roster_name, model, swarm_id
            )
        } else {
            format!(
                "Switched worker `@{}` model to `{}` in swarm `{}`",
                updated.roster_name, model, swarm_id
            )
        },
    }))
}

pub(crate) async fn tool_swarm_remove_worker(
    rt: &Arc<AgentRuntime>,
    args: &Value,
) -> Result<Value> {
    let swarm_id = opt_str(args, "swarm_id").ok_or_else(|| anyhow!("`swarm_id` is required"))?;
    let worker = opt_str(args, "worker")
        .or_else(|| opt_str(args, "worker_id"))
        .ok_or_else(|| anyhow!("`worker` is required"))?;
    let force = opt_bool(args, "force").unwrap_or(false);

    let removed = crate::missions::swarm::remove_worker(rt, swarm_id, worker, force).await?;

    Ok(json!({
        "deleted": true,
        "removed": true,
        "worker_id": removed.id,
        "worker": removed,
        "summary": format!(
            "Removed worker `@{}` from swarm `{}`",
            removed.roster_name, swarm_id
        ),
    }))
}
