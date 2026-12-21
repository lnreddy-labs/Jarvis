use crate::db::{derive_thread_title_from_prompt, CreateThreadOptions};
use crate::runtime::AgentRuntime;
use anyhow::{anyhow, Result};
use jarvis_core::{
    AddSwarmWorkerRequest, BusEvent, CorrelationContext, CreateSwarmRequest, EventKind, RunStatus,
    SwarmDetailResponse, SwarmMessageRecord, SwarmRecord, SwarmWorkerRecord,
};
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

/// Extracts deduplicated lowercase `@name` mentions from a swarm board message,
/// ignoring email addresses (e.g. `dev@example.com`) and file paths (e.g. `@src/main.rs`, `@Cargo.toml`).
pub fn parse_swarm_mentions(content: &str) -> Vec<String> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    while i < len {
        if bytes[i] == b'@' {
            let preceded_by_ident = i > 0
                && matches!(
                    bytes[i - 1],
                    b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-'
                );
            if !preceded_by_ident && i + 1 < len && bytes[i + 1].is_ascii_alphanumeric() {
                let start = i + 1;
                let mut end = start;
                while end < len
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'-'
                        || bytes[end] == b'_')
                {
                    end += 1;
                }
                let next_is_path_or_ext = if end < len {
                    match bytes[end] {
                        b'/' | b'\\' => true,
                        b'.' => end + 1 < len && bytes[end + 1].is_ascii_alphanumeric(),
                        _ => false,
                    }
                } else {
                    false
                };
                if !next_is_path_or_ext && end > start {
                    let token = content[start..end].to_ascii_lowercase();
                    if seen.insert(token.clone()) {
                        out.push(token);
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }

    out
}

/// Normalizes a requested swarm worker roster name into lowercase `[a-z0-9_-]`,
/// max 24 characters, avoiding reserved names `"all"` and `"user"`.
pub fn sanitize_roster_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;

    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
            prev_sep = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.is_empty() && !prev_sep {
            out.push(if ch == '_' { '_' } else { '-' });
            prev_sep = true;
        }
    }

    let mut trimmed = out
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_string();

    if trimmed.len() > 24 {
        trimmed.truncate(24);
        trimmed = trimmed
            .trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_string();
    }

    match trimmed.as_str() {
        "" => "worker".to_string(),
        "all" => "worker-all".to_string(),
        "user" => "worker-user".to_string(),
        _ => trimmed,
    }
}

pub fn normalize_swarm_status(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "active" => Ok("active"),
        "paused" => Ok("paused"),
        "completed" | "done" => Ok("completed"),
        "failed" | "error" => Ok("failed"),
        other => Err(anyhow!(
            "invalid swarm status `{other}`; expected active, paused, completed, or failed"
        )),
    }
}

pub fn normalize_message_kind(raw: Option<&str>) -> &'static str {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("brief") => "brief",
        Some("done") => "done",
        Some("review") => "review",
        Some("user_steer") | Some("steer") => "user_steer",
        _ => "update",
    }
}

fn create_git_worktree(working_dir: &str, swarm_id: &str, roster_name: &str) -> Option<String> {
    let repo_dir = Path::new(working_dir);
    if !repo_dir.is_dir() {
        warn!(
            working_dir = %working_dir,
            roster_name = %roster_name,
            "Swarm worktree skipped: working directory does not exist; falling back to inherit"
        );
        return None;
    }

    let check = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output();

    let is_git = match check {
        Ok(out) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).trim() == "true"
        }
        _ => false,
    };

    if !is_git {
        warn!(
            working_dir = %working_dir,
            roster_name = %roster_name,
            "Swarm worktree skipped: directory is not a git repository; falling back to inherit"
        );
        return None;
    }

    let swarm_short: String = swarm_id.chars().take(8).collect();
    let worktrees_root = repo_dir.join(".jarvis-worktrees");
    if let Err(err) = std::fs::create_dir_all(&worktrees_root) {
        warn!(
            path = %worktrees_root.display(),
            %err,
            "Failed to create .jarvis-worktrees directory; falling back to inherit"
        );
        return None;
    }

    let target: PathBuf = worktrees_root.join(format!("{swarm_short}-{roster_name}"));
    if target.exists() {
        return Some(target.to_string_lossy().to_string());
    }

    match Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["worktree", "add", "--detach"])
        .arg(&target)
        .arg("HEAD")
        .output()
    {
        Ok(out) if out.status.success() => {
            let path_str = target.to_string_lossy().to_string();
            info!(
                swarm_id = %swarm_id,
                roster_name = %roster_name,
                worktree = %path_str,
                "Created isolated git worktree for swarm worker"
            );
            Some(path_str)
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            warn!(
                swarm_id = %swarm_id,
                roster_name = %roster_name,
                stderr = %stderr.trim(),
                "git worktree add failed; falling back to inherit workspace mode"
            );
            None
        }
        Err(err) => {
            warn!(
                swarm_id = %swarm_id,
                roster_name = %roster_name,
                %err,
                "Failed to spawn git for worktree creation; falling back to inherit"
            );
            None
        }
    }
}

fn remove_git_worktree(working_dir: Option<&str>, worktree_path: &str, force: bool) {
    if !worktree_path.contains(".jarvis-worktrees") {
        return;
    }
    let wt = Path::new(worktree_path);
    if !wt.exists() {
        return;
    }

    let repo_dir = working_dir
        .map(PathBuf::from)
        .or_else(|| wt.parent().and_then(|p| p.parent()).map(PathBuf::from));
    let Some(repo) = repo_dir else {
        return;
    };

    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&repo).args(["worktree", "remove"]);
    if force {
        cmd.arg("--force");
    }
    cmd.arg(wt);

    match cmd.output() {
        Ok(out) if out.status.success() => {
            info!(worktree = %worktree_path, force, "Cleaned up swarm worker git worktree");
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            warn!(
                worktree = %worktree_path,
                force,
                stderr = %stderr.trim(),
                "Skipped swarm worktree cleanup (worktree may have local changes)"
            );
        }
        Err(err) => {
            warn!(worktree = %worktree_path, %err, "Failed invoking git worktree remove");
        }
    }
}

pub fn build_coordinator_prompt(rt: &AgentRuntime, swarm: &SwarmRecord) -> String {
    let specialists: Vec<String> = rt
        .list_agent_summaries()
        .into_iter()
        .filter(|a| a.id != "jarvis" && a.enabled)
        .map(|a| format!("- `{}` ({}): {}", a.id, a.name, a.description))
        .collect();

    let specialist_block = if specialists.is_empty() {
        "- (No custom specialist agents enabled; you can spawn `jarvis` workers with distinct roles.)"
            .to_string()
    } else {
        specialists.join("\n")
    };

    let workdir = swarm
        .working_directory
        .as_deref()
        .unwrap_or("(default workspace)");

    format!(
        "You are the coordinator for Jarvis Swarm `{}` (id: `{}`).\n\
         Working directory: `{}`\n\n\
         ## Swarm Goal\n\
         {}\n\n\
         ## Available Specialist Agents\n\
         {}\n\n\
         ## Orchestration Instructions\n\
         1. Decompose the goal into clear, non-overlapping slices for parallel workers.\n\
         2. Spawn workers with `jarvis_swarm_add_worker` (passing `swarm_id: \"{}\"`), choosing descriptive `roster_name`s (e.g. `backend`, `frontend`, `verifier`), matching `agent_id` (or `jarvis`), `workspace_mode` (`\"inherit\"` for readers/verifiers or `\"worktree\"` for parallel editors), and a self-contained `brief`.\n\
         3. Use `jarvis_swarm_read_board` and `jarvis_swarm_post` (with `sender: \"coordinator\"` and `@<roster_name>` mentions) to steer workers, review outputs, and coordinate handoffs.\n\
         4. Summarize the swarm plan and spawned workers clearly for the user.",
        swarm.title,
        swarm.id,
        workdir,
        swarm.goal,
        specialist_block,
        swarm.id,
    )
}

pub fn get_swarm_detail(rt: &AgentRuntime, swarm_id: &str) -> Result<Option<SwarmDetailResponse>> {
    let Some(swarm) = rt.db.get_swarm(swarm_id)? else {
        return Ok(None);
    };
    let messages = rt.db.list_swarm_messages(swarm_id, None, 200)?;
    Ok(Some(SwarmDetailResponse { swarm, messages }))
}

pub async fn create_swarm(
    rt: &Arc<AgentRuntime>,
    req: CreateSwarmRequest,
) -> Result<SwarmDetailResponse> {
    let goal = req.goal.trim();
    if goal.is_empty() {
        return Err(anyhow!("swarm `goal` must not be empty"));
    }

    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            let derived = derive_thread_title_from_prompt(goal);
            if derived == "New thread" {
                "Agent Swarm".to_string()
            } else {
                derived
            }
        });

    let coordinator_thread_id = req
        .coordinator_thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let working_directory = req
        .working_directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| {
            coordinator_thread_id
                .as_deref()
                .and_then(|tid| rt.db.get_thread(tid).ok().flatten())
                .and_then(|t| t.working_directory)
        })
        .unwrap_or_else(|| rt.current_default_working_directory());

    let swarm = rt.db.create_swarm(
        &title,
        goal,
        coordinator_thread_id.as_deref(),
        Some(&working_directory),
    )?;

    let _ = rt.bus.publish(BusEvent::new(
        format!("swarm.{}.created", swarm.id),
        EventKind::SwarmCreated,
        None,
        swarm.coordinator_thread_id.clone(),
        None,
        CorrelationContext::root(),
        json!({ "swarm": swarm }),
    ));

    // Post initial goal message #1 on the shared board
    let init_msg = rt
        .db
        .post_swarm_message(&swarm.id, "user", &[], goal, "brief")?;
    let _ = rt.bus.publish(BusEvent::new(
        format!("swarm.{}.message", swarm.id),
        EventKind::SwarmMessagePosted,
        None,
        swarm.coordinator_thread_id.clone(),
        None,
        CorrelationContext::root(),
        json!({ "swarm_id": swarm.id, "message": init_msg }),
    ));

    // Spawn any initial workers supplied in the request
    let pre_added_count = req.workers.len();
    for worker_req in req.workers {
        let _ = add_worker(rt, &swarm.id, worker_req).await?;
    }

    // Optionally kick off coordinator planning when no initial workers were pre-added
    if req.auto_start_coordinator && pre_added_count == 0 {
        let coord_tid = match coordinator_thread_id {
            Some(tid) if rt.db.get_thread(&tid)?.is_some() => tid,
            _ => {
                let default_mcp = rt.default_chat_mcp_names();
                let created = rt.db.create_thread_with_options(
                    "jarvis",
                    &format!("Swarm: {}", swarm.title),
                    CreateThreadOptions {
                        harness: None,
                        working_directory: Some(working_directory.clone()),
                        permission_mode: Some("assisted".to_string()),
                        agent_mode: Some("autopilot".to_string()),
                        enabled_mcp_servers: Some(default_mcp.clone()),
                        model: None,
                    },
                    Some(&working_directory),
                    &default_mcp,
                )?;
                let _ = rt.db.set_swarm_coordinator_thread(&swarm.id, &created.id);
                created.id
            }
        };

        let prompt = build_coordinator_prompt(rt, &swarm);
        if let Err(err) = rt
            .trigger_agent(
                "jarvis",
                Some(prompt),
                Some(coord_tid),
                "swarm_coordinator",
                CorrelationContext::root(),
                false,
                Vec::new(),
            )
            .await
        {
            warn!(swarm_id = %swarm.id, %err, "Failed to auto-start swarm coordinator");
        }
    }

    get_swarm_detail(rt, &swarm.id)?
        .ok_or_else(|| anyhow!("swarm `{}` disappeared after creation", swarm.id))
}

pub async fn add_worker(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    req: AddSwarmWorkerRequest,
) -> Result<SwarmWorkerRecord> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;

    let base_name = sanitize_roster_name(&req.roster_name);
    let existing_names: HashSet<String> = swarm
        .workers
        .iter()
        .map(|w| w.roster_name.to_ascii_lowercase())
        .collect();
    if existing_names.contains(&base_name) {
        return Err(anyhow!(
            "worker `@{base_name}` already exists in swarm `{swarm_id}`"
        ));
    }

    let resolved_agent = req
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|id| rt.get_agent(id).ok())
        .or_else(|| rt.get_agent("jarvis").ok());

    let resolved_agent_id = resolved_agent
        .as_ref()
        .map(|a| a.meta.id.clone())
        .unwrap_or_else(|| "jarvis".to_string());

    let role = req
        .role
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| resolved_agent.as_ref().map(|a| a.meta.name.clone()))
        .unwrap_or_else(|| "worker".to_string());

    let base_workdir = swarm
        .working_directory
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| rt.current_default_working_directory());

    let requested_ws = req
        .workspace_mode
        .as_deref()
        .map(str::trim)
        .unwrap_or("inherit")
        .to_ascii_lowercase();

    let (workspace_mode, worktree_path) = if requested_ws == "worktree" {
        match create_git_worktree(&base_workdir, swarm_id, &base_name) {
            Some(wt) => ("worktree".to_string(), Some(wt)),
            None => ("inherit".to_string(), None),
        }
    } else {
        ("inherit".to_string(), None)
    };

    let worker_workdir = worktree_path.clone().unwrap_or(base_workdir);
    let effective_model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| resolved_agent.as_ref().and_then(|a| a.meta.model.clone()));

    let permission_mode = resolved_agent
        .as_ref()
        .and_then(|a| a.meta.permission_mode.clone())
        .or_else(|| {
            swarm
                .coordinator_thread_id
                .as_deref()
                .and_then(|tid| rt.db.get_thread(tid).ok().flatten())
                .map(|t| t.permission_mode)
        })
        .unwrap_or_else(|| "assisted".to_string());

    let default_mcp = resolved_agent
        .as_ref()
        .filter(|a| !a.meta.mcp_servers.is_empty())
        .map(|a| a.meta.mcp_servers.clone())
        .unwrap_or_else(|| rt.default_chat_mcp_names());

    let worker_thread = rt.db.create_thread_with_options(
        &resolved_agent_id,
        &format!("[Swarm] {} · @{base_name}", swarm.title),
        CreateThreadOptions {
            harness: None,
            working_directory: Some(worker_workdir.clone()),
            permission_mode: Some(permission_mode),
            agent_mode: Some("autopilot".to_string()),
            enabled_mcp_servers: Some(default_mcp.clone()),
            model: effective_model.clone(),
        },
        Some(&worker_workdir),
        &default_mcp,
    )?;

    let worker = rt.db.add_swarm_worker(
        swarm_id,
        &base_name,
        &resolved_agent_id,
        &role,
        effective_model.as_deref(),
        &workspace_mode,
        worktree_path.as_deref(),
        &worker_thread.id,
    )?;

    let _ = rt.bus.publish(BusEvent::new(
        format!("swarm.{swarm_id}.worker"),
        EventKind::SwarmWorkerUpdated,
        Some(worker.agent_id.clone()),
        Some(worker.thread_id.clone()),
        None,
        CorrelationContext::root(),
        json!({ "swarm_id": swarm_id, "worker": worker }),
    ));

    if let Some(brief) = req
        .brief
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let existing_mentions = parse_swarm_mentions(brief);
        let brief_content = if existing_mentions
            .iter()
            .any(|m| m == "all" || m.eq_ignore_ascii_case(&base_name))
        {
            brief.to_string()
        } else {
            format!("@{base_name} {brief}")
        };
        let _ = post_board_message(rt, swarm_id, "coordinator", &brief_content, "brief").await?;
        if let Ok(Some(refreshed)) = rt.db.get_swarm_worker(&worker.id) {
            return Ok(refreshed);
        }
    }

    Ok(worker)
}

pub async fn post_board_message(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    sender: &str,
    content: &str,
    kind: &str,
) -> Result<SwarmMessageRecord> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;

    let clean_content = content.trim();
    if clean_content.is_empty() {
        return Err(anyhow!("swarm message `content` must not be empty"));
    }

    let clean_sender = {
        let s = sender.trim();
        if s.is_empty() {
            "user".to_string()
        } else {
            s.to_string()
        }
    };
    let clean_kind = normalize_message_kind(Some(kind));
    let mentions = parse_swarm_mentions(clean_content);

    let msg = rt
        .db
        .post_swarm_message(swarm_id, &clean_sender, &mentions, clean_content, clean_kind)?;

    let _ = rt.bus.publish(BusEvent::new(
        format!("swarm.{swarm_id}.message"),
        EventKind::SwarmMessagePosted,
        None,
        swarm.coordinator_thread_id.clone(),
        None,
        CorrelationContext::root(),
        json!({ "swarm_id": swarm_id, "message": msg }),
    ));

    // Wake mentioned workers (or all non-stopped workers on @all) when swarm is active
    if swarm.status == "active" && !mentions.is_empty() {
        let wake_all = mentions.iter().any(|m| m == "all");
        let workers = rt.db.list_swarm_workers(swarm_id)?;
        for worker in workers {
            if worker.status == "stopped" {
                continue;
            }
            if worker.roster_name.eq_ignore_ascii_case(&clean_sender) {
                continue;
            }
            let targeted = wake_all
                || mentions
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(&worker.roster_name));
            if !targeted {
                continue;
            }
            // Avoid spawning duplicate concurrent turns on a worker that already has an active run
            if worker.status == "working" {
                if let Some(ref rid) = worker.active_run_id {
                    let is_still_live = rt
                        .active_cancels
                        .read()
                        .map(|g| g.contains_key(rid))
                        .unwrap_or(false);
                    if is_still_live {
                        continue;
                    }
                }
            }

            if let Err(err) = trigger_worker_turn(rt, &swarm, &worker, msg.seq).await {
                warn!(
                    swarm_id = %swarm_id,
                    worker = %worker.roster_name,
                    %err,
                    "Failed to wake swarm worker"
                );
            }
        }
    }

    Ok(msg)
}

fn trigger_worker_turn<'a>(
    rt: &'a Arc<AgentRuntime>,
    swarm: &'a SwarmRecord,
    worker: &'a SwarmWorkerRecord,
    latest_seq: i64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
    let unread = rt
        .db
        .list_swarm_messages(&swarm.id, Some(worker.last_seen_seq), 50)?;
    let max_seen_seq = unread
        .last()
        .map(|m| m.seq)
        .unwrap_or(latest_seq)
        .max(worker.last_seen_seq);

    let board_feed = if unread.is_empty() {
        "(No new messages)".to_string()
    } else {
        unread
            .iter()
            .map(|m| format!("#{} [{}] ({}): {}", m.seq, m.sender, m.kind, m.content))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let workspace_note = match worker.worktree_path.as_deref() {
        Some(wt) => format!("Isolated git worktree: `{wt}`"),
        None => format!(
            "Shared workspace: `{}`",
            swarm.working_directory.as_deref().unwrap_or(".")
        ),
    };

    let turn_prompt = format!(
        "You are swarm worker `@{}` (role: {}) in Jarvis Swarm `{}` (swarm_id: `{}`).\n\
         Swarm Goal: {}\n\
         {}\n\n\
         ## New Swarm Board Messages\n\
         {}\n\n\
         ## Collaboration Rules\n\
         - You can read the shared board with `jarvis_swarm_read_board` and post updates with `jarvis_swarm_post` (always pass `swarm_id: \"{}\"` and `sender: \"{}\"`).\n\
         - Mention peers with `@<roster_name>` when handing off or requesting input.\n\
         - When your assigned work is complete, include `[done]` and a concise summary for `@coordinator`.",
        worker.roster_name,
        worker.role,
        swarm.title,
        swarm.id,
        swarm.goal,
        workspace_note,
        board_feed,
        swarm.id,
        worker.roster_name,
    );

    let run = rt
        .trigger_agent(
            &worker.agent_id,
            Some(turn_prompt),
            Some(worker.thread_id.clone()),
            &format!("swarm:{}", swarm.id),
            CorrelationContext::root(),
            false,
            Vec::new(),
        )
        .await?;

    if let Ok(Some(updated)) = rt.db.update_swarm_worker_state(
        &worker.id,
        Some("working"),
        Some(Some(&run.id)),
        Some(max_seen_seq),
        None,
    ) {
        let _ = rt.bus.publish(BusEvent::new(
            format!("swarm.{}.worker", swarm.id),
            EventKind::SwarmWorkerUpdated,
            Some(updated.agent_id.clone()),
            Some(updated.thread_id.clone()),
            Some(run.id.clone()),
            CorrelationContext::root(),
            json!({ "swarm_id": swarm.id, "worker": updated }),
        ));
    }

    // Spawn watcher task to observe run completion, update worker status, and sync board summary
    let rt_watch = Arc::clone(rt);
    let swarm_id = swarm.id.clone();
    let worker_id = worker.id.clone();
    let roster_name = worker.roster_name.clone();
    let thread_id = worker.thread_id.clone();
    let run_id = run.id.clone();
    let seq_before_turn = max_seen_seq;

    tokio::spawn(async move {
        let mut bus_rx = rt_watch.bus.subscribe();
        let mut interval = tokio::time::interval(Duration::from_secs(1));

        let final_run = loop {
            if let Ok(Some(r)) = rt_watch.db.get_run(&run_id) {
                if matches!(
                    r.status,
                    RunStatus::Completed | RunStatus::Failed | RunStatus::Canceled
                ) {
                    break r;
                }
            } else {
                return;
            }

            tokio::select! {
                ev = bus_rx.recv() => {
                    if let Ok(event) = ev {
                        if event.run_id.as_deref() == Some(run_id.as_str())
                            && matches!(
                                event.kind,
                                EventKind::AgentRunCompleted
                                    | EventKind::AgentRunFailed
                                    | EventKind::AgentRunCanceled
                            )
                        {
                            if let Ok(Some(r)) = rt_watch.db.get_run(&run_id) {
                                break r;
                            }
                        }
                    }
                }
                _ = interval.tick() => {}
            }
        };

        let Some(current_worker) = rt_watch.db.get_swarm_worker(&worker_id).ok().flatten() else {
            return;
        };

        // Respect explicit stop_worker calls while the turn was running
        if current_worker.status == "stopped" {
            let _ = rt_watch.db.update_swarm_worker_state(
                &worker_id,
                Some("stopped"),
                Some(None),
                None,
                None,
            );
            return;
        }

        let latest_assistant_reply = rt_watch
            .db
            .list_messages(&thread_id, 200)
            .ok()
            .and_then(|msgs| {
                msgs.into_iter()
                    .rev()
                    .find(|m| m.role == "assistant")
                    .map(|m| m.content)
            })
            .unwrap_or_default();

        let worker_posts = rt_watch
            .db
            .list_swarm_messages_by_sender_since(&swarm_id, &roster_name, seq_before_turn)
            .unwrap_or_default();
        let already_posted = !worker_posts.is_empty();
        let posted_done = worker_posts
            .iter()
            .any(|m| m.kind == "done" || m.content.to_ascii_lowercase().contains("[done]"));

        let reply_has_done = latest_assistant_reply
            .to_ascii_lowercase()
            .contains("[done]");

        let (next_status, summary_text, auto_kind) = match final_run.status {
            RunStatus::Completed => {
                let is_done = reply_has_done || posted_done;
                let summary = if let Some(last_post) = worker_posts.last() {
                    truncate_summary(&last_post.content, 360)
                } else if !latest_assistant_reply.trim().is_empty() {
                    truncate_summary(&latest_assistant_reply, 360)
                } else {
                    "Completed turn.".to_string()
                };
                (
                    if is_done { "done" } else { "waiting" },
                    summary,
                    if is_done { "done" } else { "update" },
                )
            }
            RunStatus::Failed => {
                let err_msg = final_run
                    .error
                    .clone()
                    .unwrap_or_else(|| "Worker turn failed.".to_string());
                ("error", truncate_summary(&err_msg, 360), "update")
            }
            RunStatus::Canceled => ("stopped", "Stopped by user.".to_string(), "update"),
            _ => ("waiting", "Completed turn.".to_string(), "update"),
        };

        if let Ok(Some(updated)) = rt_watch.db.update_swarm_worker_state(
            &worker_id,
            Some(next_status),
            Some(None),
            None,
            Some(Some(&summary_text)),
        ) {
            let _ = rt_watch.bus.publish(BusEvent::new(
                format!("swarm.{swarm_id}.worker"),
                EventKind::SwarmWorkerUpdated,
                Some(updated.agent_id.clone()),
                Some(updated.thread_id.clone()),
                Some(run_id.clone()),
                CorrelationContext::root(),
                json!({ "swarm_id": swarm_id, "worker": updated }),
            ));
        }

        // If the worker did not explicitly post via `jarvis_swarm_post`, post a concise update
        // mentioning `@coordinator` so the shared board stays alive and readable.
        if !already_posted && next_status != "stopped" {
            let board_text = if next_status == "error" {
                format!("@coordinator [error] {summary_text}")
            } else if summary_text.to_ascii_lowercase().contains("@coordinator") {
                summary_text
            } else if next_status == "done" && !summary_text.to_ascii_lowercase().contains("[done]")
            {
                format!("@coordinator [done] {summary_text}")
            } else {
                format!("@coordinator {summary_text}")
            };
            let _ = post_board_message(
                &rt_watch,
                &swarm_id,
                &roster_name,
                &board_text,
                auto_kind,
            )
            .await;
        }
    });

    Ok(())
    })
}

pub async fn stop_worker(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    worker_id_or_roster: &str,
) -> Result<SwarmWorkerRecord> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_id_or_roster)?
        .ok_or_else(|| anyhow!("worker `{worker_id_or_roster}` not found in swarm `{swarm_id}`"))?;

    if let Some(ref rid) = worker.active_run_id {
        let _ = rt.cancel_run(rid, Some("Swarm worker stopped.".to_string()));
    }
    let _ = rt.cancel_thread_runs(&worker.thread_id, Some("Swarm worker stopped.".to_string()));

    // Clean up git worktree on stop when safe (non-forced: preserves uncommitted work)
    if worker.workspace_mode == "worktree" {
        if let Some(ref wt) = worker.worktree_path {
            remove_git_worktree(swarm.working_directory.as_deref(), wt, false);
        }
    }

    let updated = rt
        .db
        .update_swarm_worker_state(&worker.id, Some("stopped"), Some(None), None, None)?
        .ok_or_else(|| anyhow!("worker `{}` disappeared", worker.id))?;

    let _ = rt.bus.publish(BusEvent::new(
        format!("swarm.{swarm_id}.worker"),
        EventKind::SwarmWorkerUpdated,
        Some(updated.agent_id.clone()),
        Some(updated.thread_id.clone()),
        None,
        CorrelationContext::root(),
        json!({ "swarm_id": swarm_id, "worker": updated }),
    ));

    Ok(updated)
}

pub async fn update_swarm_status(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    status: &str,
) -> Result<Option<SwarmRecord>> {
    let normalized = normalize_swarm_status(status)?;
    let updated = rt.db.update_swarm_status(swarm_id, normalized)?;
    if let Some(ref swarm) = updated {
        let _ = rt.bus.publish(BusEvent::new(
            format!("swarm.{swarm_id}.updated"),
            EventKind::SwarmUpdated,
            None,
            swarm.coordinator_thread_id.clone(),
            None,
            CorrelationContext::root(),
            json!({ "swarm": swarm }),
        ));
    }
    Ok(updated)
}

pub async fn delete_swarm(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
) -> Result<Option<SwarmRecord>> {
    let Some(existing) = rt.db.get_swarm(swarm_id)? else {
        return Ok(None);
    };

    for worker in &existing.workers {
        if let Some(ref rid) = worker.active_run_id {
            let _ = rt.cancel_run(rid, Some("Swarm deleted.".to_string()));
        }
        let _ = rt.cancel_thread_runs(&worker.thread_id, Some("Swarm deleted.".to_string()));
        if worker.workspace_mode == "worktree" {
            if let Some(ref wt) = worker.worktree_path {
                remove_git_worktree(existing.working_directory.as_deref(), wt, true);
            }
        }
    }

    let deleted = rt.db.delete_swarm(swarm_id)?;
    if deleted.is_some() {
        let _ = rt.bus.publish(BusEvent::new(
            format!("swarm.{swarm_id}.updated"),
            EventKind::SwarmUpdated,
            None,
            existing.coordinator_thread_id.clone(),
            None,
            CorrelationContext::root(),
            json!({ "swarm_id": swarm_id, "deleted": true }),
        ));
    }
    Ok(deleted)
}

fn truncate_summary(raw: &str, max_chars: usize) -> String {
    let compact = raw.trim();
    if compact.chars().count() <= max_chars {
        return compact.to_string();
    }
    let head: String = compact.chars().take(max_chars).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_swarm_mentions_extracts_valid_tokens_and_ignores_emails_and_paths() {
        assert_eq!(
            parse_swarm_mentions("@backend please review with @verifier and @ALL."),
            vec!["backend", "verifier", "all"]
        );
        // Deduplicates preserving order and normalizes case
        assert_eq!(
            parse_swarm_mentions("@Coder-1 check @coder-1 and @qa_2!"),
            vec!["coder-1", "qa_2"]
        );
        // Ignores email addresses and file/path references
        assert_eq!(
            parse_swarm_mentions(
                "Contact dev@example.com about @crates/jarvisd/src/main.rs and @Cargo.toml, cc @backend"
            ),
            vec!["backend"]
        );
        assert!(parse_swarm_mentions("No mentions here, email a.b@corp.io").is_empty());
    }

    #[test]
    fn sanitize_roster_name_normalizes_length_and_reserved_words() {
        assert_eq!(sanitize_roster_name("Backend Worker!"), "backend-worker");
        assert_eq!(sanitize_roster_name("  QA_Runner_1 "), "qa_runner_1");
        assert_eq!(sanitize_roster_name("all"), "worker-all");
        assert_eq!(sanitize_roster_name("USER"), "worker-user");
        assert_eq!(sanitize_roster_name("!!!"), "worker");
        let long = sanitize_roster_name("super-long-worker-roster-name-exceeding-limit");
        assert!(long.len() <= 24);
        assert!(long.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'));
    }
}
