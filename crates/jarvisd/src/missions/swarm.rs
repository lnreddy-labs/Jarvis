use crate::db::missions::NewMissionStepParams;
use crate::db::{derive_thread_title_from_prompt, CreateThreadOptions};
use crate::missions::budget::{check_preflight_budget, evaluate_worker_cap};
use crate::missions::idempotency::prune_expired_idempotency;
use crate::missions::lifecycle::{emit_mission_step_updated, spawn_mission_run};
use crate::runtime::AgentRuntime;
use crate::workforce::{resolve_for_ephemeral_worker, EffectiveCapabilitySpec};
use anyhow::{anyhow, Result};
use chrono::Utc;
use jarvis_core::{
    AddSwarmWorkerRequest, ArchetypeId, AutonomyTier, BusEvent, ContextRequest, ContextZone,
    CorrelationContext, CreateSwarmRequest, EventKind, InjectionProfile, MemoryCategory,
    MemoryVisibility, MergeSwarmWorktreeRequest, MergeSwarmWorktreeResponse, MissionStatus,
    MissionStepKind, MissionStepStatus, RunStatus, SwarmDetailResponse, SwarmMessageRecord,
    SwarmRecord, SwarmWorkerRecord, SwarmWorktreeDiffResponse,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{info, warn};

static COORDINATOR_WAKE_LOCKS: OnceLock<tokio::sync::Mutex<HashSet<String>>> = OnceLock::new();
static WORKER_AUTO_RETRIES: OnceLock<StdMutex<HashMap<String, u8>>> = OnceLock::new();
static LAST_IDEMPOTENCY_PRUNE: OnceLock<StdMutex<Option<Instant>>> = OnceLock::new();

fn last_idempotency_prune() -> &'static StdMutex<Option<Instant>> {
    LAST_IDEMPOTENCY_PRUNE.get_or_init(|| StdMutex::new(None))
}

fn coordinator_wake_locks() -> &'static tokio::sync::Mutex<HashSet<String>> {
    COORDINATOR_WAKE_LOCKS.get_or_init(|| tokio::sync::Mutex::new(HashSet::new()))
}

fn worker_auto_retries() -> &'static StdMutex<HashMap<String, u8>> {
    WORKER_AUTO_RETRIES.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// Returns `true` when a worker run failure looks transient/recoverable
/// (e.g. approval timeout, rate limit, gateway 5xx, or dropped connection).
pub fn is_recoverable_worker_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "timeout",
        "timed out",
        "approval",
        "rate limit",
        "429",
        "502",
        "503",
        "504",
        "connection",
        "temporarily unavailable",
        "eof",
        "reset by peer",
        "overloaded",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

/// Evaluates whether a newly posted board message should trigger a coordinator wakeup,
/// returning `Some(force_immediate)` when a wakeup should be scheduled, or `None` otherwise.
pub fn board_post_coordinator_wake_mode(
    sender: &str,
    mentions: &[String],
    content: &str,
    kind: &str,
) -> Option<bool> {
    let clean_sender = sender.trim();
    if clean_sender.eq_ignore_ascii_case("coordinator") {
        return None;
    }
    let mentions_coordinator = mentions
        .iter()
        .any(|m| m.eq_ignore_ascii_case("coordinator") || m.eq_ignore_ascii_case("all"));
    if !mentions_coordinator {
        return None;
    }
    if clean_sender.eq_ignore_ascii_case("user") {
        return Some(true);
    }
    let is_done_post = kind.eq_ignore_ascii_case("done")
        || content.to_ascii_lowercase().contains("[done]");
    Some(!is_done_post)
}

/// Pure coalescing gate evaluated before waking the swarm coordinator.
pub fn should_wake_coordinator(
    swarm_status: &str,
    working_count: usize,
    latest_seq: i64,
    coordinator_seen_seq: i64,
    force_immediate: bool,
) -> bool {
    if swarm_status != "active" {
        return false;
    }
    if !force_immediate && working_count > 0 {
        return false;
    }
    if !force_immediate && latest_seq <= coordinator_seen_seq {
        return false;
    }
    true
}

/// Returns `true` if any unread board message from another sender mentions `@all`
/// or this worker's `roster_name` (case-insensitive).
pub fn has_queued_worker_mentions(messages: &[SwarmMessageRecord], roster_name: &str) -> bool {
    messages.iter().any(|m| {
        !m.sender.eq_ignore_ascii_case(roster_name)
            && m.mentions
                .iter()
                .any(|x| x == "all" || x.eq_ignore_ascii_case(roster_name))
    })
}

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
         3. After spawning workers via `jarvis_swarm_add_worker`, briefly tell the user what workers were launched and end your turn — Jarvis will automatically wake you in this main thread once workers finish or need your input (do NOT poll or sleep in a loop!).\n\
         4. Use `jarvis_swarm_read_board`, `jarvis_swarm_read_worker` (to inspect any worker's full transcript, reasoning, and tool calls), and `jarvis_swarm_post` (with `sender: \"coordinator\"` and `@<roster_name>` mentions) to steer workers, review outputs, and coordinate handoffs.\n\
         5. Once all work is verified and complete, call `jarvis_swarm_update_status` (with `status: \"completed\"`) and deliver a clear synthesized answer directly to the user.",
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
    let _ = rt.db.set_swarm_coordinator_seen_seq(&swarm.id, init_msg.seq);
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

/// Resolves the narrowed `EffectiveCapabilitySpec` for an ephemeral swarm worker.
/// Security invariant: NEVER falls back to `jarvis` when `requested_agent_id` is omitted or `"jarvis"`;
/// instead narrows against the worker's `ArchetypeId` (defaulting to `Analyst`) and parent Mission tier.
pub fn resolve_worker_capability_spec(
    rt: &AgentRuntime,
    swarm: &SwarmRecord,
    roster_name: &str,
    requested_agent_id: Option<&str>,
    requested_archetype: Option<ArchetypeId>,
    worker_workdir: &str,
    workspace_is_worktree: bool,
) -> (Option<ArchetypeId>, EffectiveCapabilitySpec) {
    let base_specialist = requested_agent_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("jarvis"))
        .and_then(|id| rt.get_agent(id).ok());

    let parent_mission = swarm
        .mission_id
        .as_deref()
        .and_then(|mid| rt.db.get_mission(mid).ok().flatten());

    let guardrails = rt.guardrails_config();
    let parent_tier = parent_mission
        .as_ref()
        .map(|m| m.autonomy_tier)
        .or_else(|| {
            swarm
                .coordinator_thread_id
                .as_deref()
                .and_then(|tid| rt.db.get_thread(tid).ok().flatten())
                .map(|t| AutonomyTier::from_legacy_permission_mode(&t.permission_mode))
        })
        .unwrap_or(AutonomyTier::Recommend);

    let parent_allowed_mcps: Vec<String> = swarm
        .coordinator_thread_id
        .as_deref()
        .and_then(|tid| rt.db.get_thread(tid).ok().flatten())
        .map(|t| t.enabled_mcp_servers)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| rt.default_chat_mcp_names());

    let globally_enabled = rt.default_chat_mcp_names();
    let effective_archetype = requested_archetype
        .or_else(|| base_specialist.as_ref().and_then(|a| a.meta.archetype))
        .unwrap_or(ArchetypeId::Analyst);

    let mission_key = swarm
        .mission_id
        .as_deref()
        .unwrap_or(swarm.id.as_str());
    let budget = parent_mission
        .as_ref()
        .map(|m| m.budget.clone())
        .unwrap_or_else(|| guardrails.default_mission_budget.clone());

    let spec = resolve_for_ephemeral_worker(
        mission_key,
        roster_name,
        roster_name,
        base_specialist.as_ref(),
        Some(effective_archetype),
        parent_tier,
        None,
        &parent_allowed_mcps,
        &globally_enabled,
        PathBuf::from(worker_workdir),
        workspace_is_worktree,
        budget,
        rt.live_memory
            .read()
            .map(|m| m.proactive_wiki_recall)
            .unwrap_or(true),
        false,
    );

    (Some(effective_archetype), spec)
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

    // Stage 1 Pre-Flight Budget Gate when linked to a parent Mission
    if let Some(ref mid) = swarm.mission_id {
        check_preflight_budget(rt, mid).await?;
    }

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

    let (effective_archetype, capability_spec) = resolve_worker_capability_spec(
        rt,
        &swarm,
        &base_name,
        req.agent_id.as_deref(),
        req.archetype,
        &worker_workdir,
        workspace_mode == "worktree",
    );

    let permission_mode = if swarm.mission_id.is_some() || req.archetype.is_some() {
        capability_spec.legacy_permission_mode.clone()
    } else {
        swarm
            .coordinator_thread_id
            .as_deref()
            .and_then(|tid| rt.db.get_thread(tid).ok().flatten())
            .map(|t| t.permission_mode)
            .filter(|m| !m.trim().is_empty())
            .or_else(|| {
                resolved_agent
                    .as_ref()
                    .and_then(|a| a.meta.permission_mode.clone())
            })
            .unwrap_or_else(|| capability_spec.legacy_permission_mode.clone())
    };

    let default_mcp = if swarm.mission_id.is_some() || req.archetype.is_some() {
        capability_spec.allowed_mcp_servers.clone()
    } else {
        resolved_agent
            .as_ref()
            .filter(|a| !a.meta.mcp_servers.is_empty())
            .map(|a| a.meta.mcp_servers.clone())
            .unwrap_or_else(|| rt.default_chat_mcp_names())
    };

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

    let worker = rt.db.add_swarm_worker_with_archetype(
        swarm_id,
        &base_name,
        &resolved_agent_id,
        effective_archetype,
        &role,
        effective_model.as_deref(),
        &workspace_mode,
        worktree_path.as_deref(),
        &worker_thread.id,
    )?;

    // Record corresponding MissionStep when linked to a Mission
    if let Some(ref mid) = swarm.mission_id {
        let next_idx = rt
            .db
            .list_mission_steps(mid)
            .map(|list| list.iter().map(|s| s.step_index).max().unwrap_or(0) + 1)
            .unwrap_or(1);
        if let Ok(step) = rt.db.create_mission_step(NewMissionStepParams {
            mission_id: mid.clone(),
            step_index: next_idx,
            step_kind: MissionStepKind::Worker,
            title: format!("Worker @{} ({})", worker.roster_name, worker.role),
            agent_id: worker.agent_id.clone(),
            archetype: worker.archetype,
            roster_name: Some(worker.roster_name.clone()),
            status: MissionStepStatus::Pending,
            thread_id: Some(worker.thread_id.clone()),
            run_id: None,
            swarm_worker_id: Some(worker.id.clone()),
            model: worker.model.clone(),
        }) {
            let corr = rt
                .db
                .get_mission(mid)
                .ok()
                .flatten()
                .map(|m| m.correlation_id)
                .unwrap_or_else(|| CorrelationContext::root().correlation_id);
            emit_mission_step_updated(rt, mid, &step, &corr);
        }
    }

    let _ = rt.bus.publish(
        BusEvent::new(
            format!("swarm.{swarm_id}.worker"),
            EventKind::SwarmWorkerUpdated,
            Some(worker.agent_id.clone()),
            Some(worker.thread_id.clone()),
            None,
            CorrelationContext::root(),
            json!({ "swarm_id": swarm_id, "worker": worker }),
        )
        .with_mission_id(swarm.mission_id.clone()),
    );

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
    post_board_message_internal(rt, swarm_id, sender, content, kind, true, true).await
}

async fn post_board_message_internal(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    sender: &str,
    content: &str,
    kind: &str,
    trigger_worker_wakes: bool,
    trigger_coordinator_wakeup: bool,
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

    // Keep coordinator's seen cursor ahead of its own posts/briefs so it never wakes itself.
    if clean_sender.eq_ignore_ascii_case("coordinator") {
        let prev_seen = rt.db.get_swarm_coordinator_seen_seq(swarm_id).unwrap_or(0);
        if msg.seq > prev_seen {
            let _ = rt.db.set_swarm_coordinator_seen_seq(swarm_id, msg.seq);
        }
    }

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
    if trigger_worker_wakes && swarm.status == "active" && !mentions.is_empty() {
        let wake_all = mentions.iter().any(|m| m == "all");
        let sender_can_revive = clean_sender.eq_ignore_ascii_case("user")
            || clean_sender.eq_ignore_ascii_case("coordinator");
        let workers = rt.db.list_swarm_workers(swarm_id)?;
        for mut worker in workers {
            if worker.roster_name.eq_ignore_ascii_case(&clean_sender) {
                continue;
            }
            let explicitly_mentioned = mentions
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&worker.roster_name));
            if worker.status == "stopped" {
                // Skip stopped workers for @all or peer mentions; allow explicit revival by user/coordinator
                if !(sender_can_revive && explicitly_mentioned) {
                    continue;
                }
                if let Ok(Some(revived)) = rt.db.update_swarm_worker_state(
                    &worker.id,
                    Some("waiting"),
                    Some(None),
                    None,
                    None,
                ) {
                    let _ = rt.bus.publish(BusEvent::new(
                        format!("swarm.{swarm_id}.worker"),
                        EventKind::SwarmWorkerUpdated,
                        Some(revived.agent_id.clone()),
                        Some(revived.thread_id.clone()),
                        None,
                        CorrelationContext::root(),
                        json!({ "swarm_id": swarm_id, "worker": revived }),
                    ));
                    worker = revived;
                }
            }
            let targeted = wake_all || explicitly_mentioned;
            if !targeted {
                continue;
            }
            // Avoid spawning duplicate concurrent turns on a worker that already has an active run
            if worker.status == "working" || worker.status == "blocked" {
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

    // Reactive coordinator wakeup when a user or worker mentions @coordinator or @all
    if trigger_coordinator_wakeup && swarm.status == "active" {
        if let Some(force_immediate) =
            board_post_coordinator_wake_mode(&clean_sender, &mentions, clean_content, clean_kind)
        {
            schedule_coordinator_wakeup(Arc::clone(rt), swarm_id.to_string(), force_immediate);
        }
    }

    Ok(msg)
}

/// Schedules a non-blocking, single-flight reactive wakeup of the swarm coordinator on its
/// linked main thread. Coalesces concurrent worker completions into one clean synthesis reply.
pub fn schedule_coordinator_wakeup(
    rt: Arc<AgentRuntime>,
    swarm_id: String,
    force_immediate: bool,
) {
    tokio::spawn(async move {
        {
            let mut locks = coordinator_wake_locks().lock().await;
            if !locks.insert(swarm_id.clone()) {
                return;
            }
        }

        run_coordinator_wakeup(&rt, &swarm_id, force_immediate).await;

        let mut locks = coordinator_wake_locks().lock().await;
        locks.remove(&swarm_id);
    });
}

async fn run_coordinator_wakeup(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    force_immediate: bool,
) {
    let Some(mut swarm) = rt.db.get_swarm(swarm_id).ok().flatten() else {
        return;
    };
    if swarm.status != "active" {
        return;
    }
    let Some(coord_tid) = swarm
        .coordinator_thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
    else {
        return;
    };

    let mut working_count = swarm
        .workers
        .iter()
        .filter(|w| w.status == "working")
        .count();
    let mut latest_seq = rt.db.get_swarm_latest_seq(swarm_id).unwrap_or(0);
    let mut coord_seen = rt.db.get_swarm_coordinator_seen_seq(swarm_id).unwrap_or(0);

    if !should_wake_coordinator(
        &swarm.status,
        working_count,
        latest_seq,
        coord_seen,
        force_immediate,
    ) {
        return;
    }

    // If the coordinator thread currently has an active run (e.g. still finishing its initial
    // planning turn while a fast worker completed), wait cleanly for it to reach a terminal
    // status before waking so no wakeup is dropped and no overlapping runs are spawned.
    let mut bus_rx = rt.bus.subscribe();
    if rt.db.has_active_run_for_thread(&coord_tid).unwrap_or(false) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            if !rt.db.has_active_run_for_thread(&coord_tid).unwrap_or(false) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                warn!(
                    swarm_id = %swarm_id,
                    coordinator_thread_id = %coord_tid,
                    "Timed out waiting for active coordinator run to finish before swarm wakeup"
                );
                return;
            }
            tokio::select! {
                ev = bus_rx.recv() => {
                    if let Ok(event) = ev {
                        if event.thread_id.as_deref() == Some(coord_tid.as_str())
                            && matches!(
                                event.kind,
                                EventKind::AgentRunCompleted
                                    | EventKind::AgentRunFailed
                                    | EventKind::AgentRunCanceled
                            )
                        {
                            continue;
                        }
                    }
                }
                _ = interval.tick() => {}
            }
        }

        // Re-load fresh swarm state & re-check coalescing conditions after waiting
        let Some(refreshed) = rt.db.get_swarm(swarm_id).ok().flatten() else {
            return;
        };
        swarm = refreshed;
        working_count = swarm
            .workers
            .iter()
            .filter(|w| w.status == "working")
            .count();
        latest_seq = rt.db.get_swarm_latest_seq(swarm_id).unwrap_or(0);
        coord_seen = rt.db.get_swarm_coordinator_seen_seq(swarm_id).unwrap_or(0);

        if swarm.status != "active"
            || (!force_immediate && working_count > 0)
            || latest_seq <= coord_seen
        {
            return;
        }
    }

    let total_workers = swarm.workers.len();
    let unread = rt
        .db
        .list_swarm_messages(swarm_id, Some(coord_seen), 100)
        .unwrap_or_default();

    let new_seen = latest_seq.max(coord_seen);
    if new_seen > coord_seen {
        let _ = rt.db.set_swarm_coordinator_seen_seq(swarm_id, new_seen);
    }

    let unread_block = if unread.is_empty() {
        "(No new board messages)".to_string()
    } else {
        unread
            .iter()
            .map(|m| format!("#{} [{}] ({}): {}", m.seq, m.sender, m.kind, m.content))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let roster_block = if swarm.workers.is_empty() {
        "- (No workers)".to_string()
    } else {
        swarm
            .workers
            .iter()
            .map(|w| {
                let summary = w
                    .last_summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("(no summary yet)");
                format!(
                    "- `@{}` | status: `{}` | role: {} | summary: {}",
                    w.roster_name, w.status, w.role, summary
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let mut worker_outputs = Vec::new();
    for w in &swarm.workers {
        if w.status == "working" {
            continue;
        }
        let latest_reply = rt
            .db
            .list_messages(&w.thread_id, 200)
            .ok()
            .and_then(|msgs| {
                msgs.into_iter()
                    .rev()
                    .find(|m| m.role == "assistant" && !m.content.trim().is_empty())
                    .map(|m| m.content)
            });
        if let Some(reply) = latest_reply {
            worker_outputs.push(format!(
                "### @{} ({}, status: {})\n{}",
                w.roster_name,
                w.role,
                w.status,
                truncate_summary(&reply, 2000)
            ));
        }
    }
    let outputs_block = if worker_outputs.is_empty() {
        "(No completed worker outputs yet)".to_string()
    } else {
        worker_outputs.join("\n\n")
    };

    let wakeup_prompt = format!(
        "[Internal Swarm Coordinator Wakeup — Swarm `{}` (id: `{}`)]\n\
         Swarm Goal: {}\n\
         Active working workers: {} / {}\n\n\
         ## Current Roster Status\n\
         {}\n\n\
         ## Unread Swarm Board Messages\n\
         {}\n\n\
         ## Worker Latest Responses\n\
         {}\n\n\
         ## Coordinator Next Steps\n\
         - Synthesize all workers' outputs clearly and report the complete answer directly to the user in this main thread.\n\
         - Call `jarvis_swarm_read_worker` first if any worker summary is truncated or needs deeper inspection.\n\
         - If all work is verified and complete, call `jarvis_swarm_update_status` with `swarm_id: \"{}\"` and `status: \"completed\"`, and post a brief `[done]` summary to the board (without `@` mentions).\n\
         - If any worker errored or needs follow-up, steer it via `jarvis_swarm_post` or explain the blocker clearly to the user.",
        swarm.title,
        swarm.id,
        swarm.goal,
        working_count,
        total_workers,
        roster_block,
        unread_block,
        outputs_block,
        swarm.id,
    );

    info!(
        swarm_id = %swarm.id,
        coordinator_thread_id = %coord_tid,
        working_count,
        total_workers,
        latest_seq,
        force_immediate,
        "Waking swarm coordinator on main thread"
    );

    if let Err(err) = rt
        .trigger_internal_continuation(
            "jarvis",
            &coord_tid,
            wakeup_prompt,
            "swarm_wakeup",
            CorrelationContext::root(),
        )
        .await
    {
        warn!(
            swarm_id = %swarm.id,
            coordinator_thread_id = %coord_tid,
            %err,
            "Failed to trigger swarm coordinator wakeup"
        );
    }
}

const MAX_QUEUED_CONTINUATIONS: u8 = 5;

fn trigger_worker_turn<'a>(
    rt: &'a Arc<AgentRuntime>,
    swarm: &'a SwarmRecord,
    worker: &'a SwarmWorkerRecord,
    latest_seq: i64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    trigger_worker_turn_with_depth(rt, swarm, worker, latest_seq, 0)
}

fn trigger_worker_turn_with_depth<'a>(
    rt: &'a Arc<AgentRuntime>,
    swarm: &'a SwarmRecord,
    worker: &'a SwarmWorkerRecord,
    latest_seq: i64,
    queued_depth: u8,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
    // Stage 1 Pre-Flight Budget Gate & Per-Mission Worker Concurrency Cap
    let linked_mission_step_id: Option<String> = if let Some(ref mid) = swarm.mission_id {
        check_preflight_budget(rt, mid).await?;
        if let Some(mission) = rt.db.get_mission(mid)? {
            if !mission.status.is_active() {
                return Ok(());
            }
            let guardrails = rt.guardrails_config();
            let active_working = rt
                .db
                .list_swarm_workers(&swarm.id)
                .unwrap_or_default()
                .iter()
                .filter(|w| w.id != worker.id && w.status == "working")
                .count() as u32;
            let (cap, at_cap) = evaluate_worker_cap(&mission.budget, &guardrails, active_working);
            if at_cap {
                info!(
                    mission_id = %mid,
                    swarm_id = %swarm.id,
                    worker = %worker.roster_name,
                    active_working,
                    cap,
                    "Worker kept in waiting queue due to per-mission max_workers cap"
                );
                return Ok(());
            }
        }
        rt.db
            .list_mission_steps(mid)
            .ok()
            .and_then(|steps| {
                steps
                    .into_iter()
                    .find(|s| s.swarm_worker_id.as_deref() == Some(worker.id.as_str()))
                    .map(|s| s.id)
            })
    } else {
        None
    };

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

    let continuity_section = {
        let continuity_cfg = rt.continuity_config();
        if worker.last_seen_seq == 0 && continuity_cfg.enabled {
            let worker_workdir = worker
                .worktree_path
                .clone()
                .or_else(|| swarm.working_directory.clone());
            let scope_meta = json!({
                "swarm_id": swarm.id,
                "mission_id": swarm.mission_id,
                "roster_name": worker.roster_name,
            });
            let inferred_scope = crate::continuity::infer_scope_from_context(
                worker_workdir.as_deref(),
                &scope_meta,
            );
            let inferred_zone = crate::continuity::infer_zone_from_context(
                worker_workdir.as_deref(),
                Some(&inferred_scope),
                &continuity_cfg.default_zone,
            );
            // Swarm workers NEVER receive Personal zone memories.
            let effective_zone = match inferred_zone {
                ContextZone::Enterprise => ContextZone::Enterprise,
                _ => ContextZone::Global,
            };
            let mut allowed_scopes = vec!["global".to_string(), "workspace".to_string()];
            if !inferred_scope.is_empty() && !allowed_scopes.contains(&inferred_scope) {
                allowed_scopes.push(inferred_scope);
            }
            if let Some(ref mid) = swarm.mission_id {
                allowed_scopes.push(format!("mission:{mid}"));
            }
            let ctx_req = ContextRequest {
                agent_id: worker.agent_id.clone(),
                thread_id: Some(worker.thread_id.clone()),
                run_id: None,
                mission_id: swarm.mission_id.clone(),
                user_prompt: format!("{}\n{}", swarm.goal, board_feed),
                working_directory: worker_workdir,
                zone: effective_zone,
                allowed_zones: vec![ContextZone::Global, ContextZone::Enterprise],
                allowed_scopes,
                allowed_categories: vec![MemoryCategory::Semantic, MemoryCategory::Procedural],
                allowed_visibilities: vec![MemoryVisibility::Workforce],
                profile: InjectionProfile::SwarmWorkerMinimal,
                budget_tokens: Some(continuity_cfg.swarm_budget_tokens),
                since_ts: None,
                dry_run: false,
            };
            match rt.continuity.prepare_injection(&ctx_req).await {
                Ok(rendered) if !rendered.prompt_block.trim().is_empty() => {
                    format!("\n\n{}", rendered.prompt_block.trim())
                }
                Ok(_) => String::new(),
                Err(err) => {
                    warn!(
                        swarm_id = %swarm.id,
                        worker = %worker.roster_name,
                        %err,
                        "Failed to prepare SwarmWorkerMinimal continuity context"
                    );
                    String::new()
                }
            }
        } else {
            String::new()
        }
    };

    let turn_prompt = format!(
        "You are swarm worker `@{}` (role: {}) in Jarvis Swarm `{}` (swarm_id: `{}`).\n\
         Swarm Goal: {}\n\
         {}{}\n\n\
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
        continuity_section,
        board_feed,
        swarm.id,
        worker.roster_name,
    );

    let run = if let Some(ref mid) = swarm.mission_id {
        let agent = rt
            .get_agent(&worker.agent_id)
            .or_else(|_| rt.get_agent("jarvis"))?;
        let thread = rt
            .db
            .get_thread(&worker.thread_id)?
            .ok_or_else(|| anyhow!("worker thread `{}` not found", worker.thread_id))?;
        spawn_mission_run(
            rt,
            agent,
            thread,
            mid,
            linked_mission_step_id.as_deref(),
            turn_prompt,
            false,
            format!("swarm:{}", swarm.id),
            CorrelationContext::root(),
            true,
        )?
    } else {
        rt.trigger_agent(
            &worker.agent_id,
            Some(turn_prompt),
            Some(worker.thread_id.clone()),
            &format!("swarm:{}", swarm.id),
            CorrelationContext::root(),
            false,
            Vec::new(),
        )
        .await?
    };

    if let Some(ref sid_step) = linked_mission_step_id {
        let _ = rt.db.update_mission_step(
            sid_step,
            Some(MissionStepStatus::Running),
            Some(&run.id),
            0,
            None,
            None,
        );
    }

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
    let mission_id_opt = swarm.mission_id.clone();
    let step_id_opt = linked_mission_step_id.clone();
    let worker_id = worker.id.clone();
    let roster_name = worker.roster_name.clone();
    let thread_id = worker.thread_id.clone();
    let run_id = run.id.clone();
    let seq_before_turn = max_seen_seq;

    tokio::spawn(async move {
        let mut bus_rx = rt_watch.bus.subscribe();
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        let mut is_blocked = false;

        let final_run = loop {
            if let Ok(Some(r)) = rt_watch.db.get_run(&run_id) {
                if matches!(
                    r.status,
                    RunStatus::Completed | RunStatus::Failed | RunStatus::Canceled
                ) {
                    break r;
                }
                if matches!(r.status, RunStatus::WaitingApproval | RunStatus::WaitingInput) {
                    if !is_blocked {
                        let is_stopped = rt_watch
                            .db
                            .get_swarm_worker(&worker_id)
                            .ok()
                            .flatten()
                            .map(|w| w.status == "stopped")
                            .unwrap_or(false);
                        if !is_stopped {
                            is_blocked = true;
                            let is_approval = matches!(r.status, RunStatus::WaitingApproval);
                            let blocked_summary = if is_approval {
                                "Waiting for approval — approve in Swarm Board or Approvals"
                            } else {
                                "Waiting for user input"
                            };
                            if let Ok(Some(updated)) = rt_watch.db.update_swarm_worker_state(
                                &worker_id,
                                Some("blocked"),
                                None,
                                None,
                                Some(Some(blocked_summary)),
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
                            let notice = if is_approval {
                                format!("[approval] @{roster_name} is paused waiting for approval")
                            } else {
                                format!("[input] @{roster_name} is paused waiting for user input")
                            };
                            let _ = post_board_message_internal(
                                &rt_watch,
                                &swarm_id,
                                &roster_name,
                                &notice,
                                "update",
                                false,
                                false,
                            )
                            .await;
                        }
                    }
                } else if matches!(r.status, RunStatus::Running) && is_blocked {
                    is_blocked = false;
                    let is_stopped = rt_watch
                        .db
                        .get_swarm_worker(&worker_id)
                        .ok()
                        .flatten()
                        .map(|w| w.status == "stopped")
                        .unwrap_or(false);
                    if !is_stopped {
                        if let Ok(Some(updated)) = rt_watch.db.update_swarm_worker_state(
                            &worker_id,
                            Some("working"),
                            None,
                            None,
                            None,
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
                    }
                }
            } else {
                return;
            }

            tokio::select! {
                ev = bus_rx.recv() => {
                    if let Ok(event) = ev {
                        if event.run_id.as_deref() == Some(run_id.as_str()) {
                            match event.kind {
                                EventKind::AgentRunCompleted
                                | EventKind::AgentRunFailed
                                | EventKind::AgentRunCanceled => {
                                    if let Ok(Some(r)) = rt_watch.db.get_run(&run_id) {
                                        break r;
                                    }
                                }
                                EventKind::ApprovalRequested
                                | EventKind::ApprovalDecided
                                | EventKind::ClarificationRequested
                                | EventKind::ClarificationAnswered => {
                                    // Re-check run status immediately on the next loop iteration
                                    continue;
                                }
                                _ => {}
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

        // Respect explicit stop_worker / stop_swarm calls while the turn was running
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

        // Auto-recovery for transient / approval-timeout failures (at most 1 automatic retry per brief).
        // NEVER auto-retry when the parent mission was paused for budget or is no longer active.
        let mission_paused_or_inactive = mission_id_opt
            .as_deref()
            .and_then(|mid| rt_watch.db.get_mission(mid).ok().flatten())
            .is_some_and(|m| !m.status.is_active());
        if final_run.status == RunStatus::Failed && !mission_paused_or_inactive {
            let err_msg = final_run
                .error
                .clone()
                .unwrap_or_else(|| "Worker turn failed.".to_string());
            if !err_msg.to_ascii_lowercase().contains("budget exceeded")
                && is_recoverable_worker_error(&err_msg)
            {
                if let Some(latest_swarm) = rt_watch.db.get_swarm(&swarm_id).ok().flatten() {
                    if latest_swarm.status == "active" {
                        let retry_key = format!("{worker_id}:{seq_before_turn}");
                        let allow_auto_retry = {
                            let mut guard = worker_auto_retries()
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            let count = guard.entry(retry_key).or_insert(0);
                            if *count < 1 {
                                *count = 1;
                                true
                            } else {
                                false
                            }
                        };
                        if allow_auto_retry {
                            let short_err = truncate_summary(&err_msg, 160);
                            let recovery_note = format!(
                                "[recovery] @{roster_name} failed ({short_err}) — automatically restarting worker (attempt 2/2)..."
                            );
                            let _ = post_board_message_internal(
                                &rt_watch,
                                &swarm_id,
                                "coordinator",
                                &recovery_note,
                                "update",
                                false,
                                false,
                            )
                            .await;
                            let latest_seq = rt_watch
                                .db
                                .get_swarm_latest_seq(&swarm_id)
                                .unwrap_or(seq_before_turn);
                            if let Some(refreshed_worker) =
                                rt_watch.db.get_swarm_worker(&worker_id).ok().flatten()
                            {
                                if refreshed_worker.status != "stopped" {
                                    match trigger_worker_turn(
                                        &rt_watch,
                                        &latest_swarm,
                                        &refreshed_worker,
                                        latest_seq,
                                    )
                                    .await
                                    {
                                        Ok(()) => return,
                                        Err(err) => {
                                            warn!(
                                                swarm_id = %swarm_id,
                                                worker = %roster_name,
                                                %err,
                                                "Auto-recovery restart failed for swarm worker"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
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
            let _ = rt_watch.bus.publish(
                BusEvent::new(
                    format!("swarm.{swarm_id}.worker"),
                    EventKind::SwarmWorkerUpdated,
                    Some(updated.agent_id.clone()),
                    Some(updated.thread_id.clone()),
                    Some(run_id.clone()),
                    CorrelationContext::root(),
                    json!({ "swarm_id": swarm_id, "worker": updated }),
                )
                .with_mission_id(mission_id_opt.clone()),
            );
        }

        // Sync linked MissionStep status & drain any queued worker waiting on per-mission max_workers cap
        if let (Some(ref mid), Some(ref sid_step)) = (&mission_id_opt, &step_id_opt) {
            let mission_is_budget_paused = rt_watch
                .db
                .get_mission(mid)
                .ok()
                .flatten()
                .is_some_and(|m| m.status == MissionStatus::PausedBudget);
            let next_step_status = if mission_is_budget_paused {
                MissionStepStatus::PausedBudget
            } else {
                match next_status {
                    "done" => MissionStepStatus::Completed,
                    "error" => MissionStepStatus::Failed,
                    "stopped" => MissionStepStatus::Canceled,
                    _ => MissionStepStatus::Pending,
                }
            };
            if let Ok(Some(updated_step)) = rt_watch.db.update_mission_step(
                sid_step,
                Some(next_step_status),
                None,
                0,
                Some(&summary_text),
                if next_status == "error" {
                    Some(&summary_text)
                } else {
                    None
                },
            ) {
                emit_mission_step_updated(
                    &rt_watch,
                    mid,
                    &updated_step,
                    &CorrelationContext::root().correlation_id,
                );
            }
            let _ = rt_watch.db.recompute_mission_usage(mid);
            dispatch_next_waiting_worker(&rt_watch, &swarm_id).await;
        }

        // If the worker did not explicitly post via `jarvis_swarm_post` (or hit an error),
        // post a concise update mentioning `@coordinator` so the shared board stays alive
        // and readable, then schedule reactive coordinator wakeup.
        if (!already_posted || next_status == "error") && next_status != "stopped" {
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
            let _ = post_board_message_internal(
                &rt_watch,
                &swarm_id,
                &roster_name,
                &board_text,
                auto_kind,
                true,
                false,
            )
            .await;
        }

        // Gap 1: Queued mid-flight steer — if another agent/coordinator/user mentioned this
        // worker (or @all) while its turn was executing, immediately launch a follow-up turn
        // and defer coordinator wakeup until the queued steer also finishes.
        if next_status != "stopped"
            && next_status != "error"
            && queued_depth < MAX_QUEUED_CONTINUATIONS
        {
            if let Some(latest_swarm) = rt_watch.db.get_swarm(&swarm_id).ok().flatten() {
                if latest_swarm.status == "active" {
                    let queued_msgs = rt_watch
                        .db
                        .list_swarm_messages(&swarm_id, Some(seq_before_turn), 50)
                        .unwrap_or_default();
                    let latest_queued_seq = queued_msgs
                        .last()
                        .map(|m| m.seq)
                        .unwrap_or(seq_before_turn);
                    if latest_queued_seq > seq_before_turn
                        && has_queued_worker_mentions(&queued_msgs, &roster_name)
                    {
                        if let Some(refreshed_worker) =
                            rt_watch.db.get_swarm_worker(&worker_id).ok().flatten()
                        {
                            if refreshed_worker.status != "stopped" {
                                info!(
                                    swarm_id = %swarm_id,
                                    worker = %roster_name,
                                    seq_before_turn,
                                    latest_queued_seq,
                                    queued_depth = queued_depth + 1,
                                    "Launching queued mid-flight steer turn for swarm worker"
                                );
                                match trigger_worker_turn_with_depth(
                                    &rt_watch,
                                    &latest_swarm,
                                    &refreshed_worker,
                                    latest_queued_seq,
                                    queued_depth + 1,
                                )
                                .await
                                {
                                    Ok(()) => return,
                                    Err(err) => {
                                        warn!(
                                            swarm_id = %swarm_id,
                                            worker = %roster_name,
                                            %err,
                                            "Failed to trigger queued steer turn for swarm worker"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if next_status != "stopped" {
            schedule_coordinator_wakeup(
                Arc::clone(&rt_watch),
                swarm_id.clone(),
                next_status == "error",
            );
        }
    });

    Ok(())
    })
}

/// Fairly dispatches the next `waiting` swarm worker with unread mentions whenever a peer
/// finishes a turn and frees a per-mission `max_workers` slot (`01-mission-schema.md` §4.2).
async fn dispatch_next_waiting_worker(rt: &Arc<AgentRuntime>, swarm_id: &str) {
    let Some(swarm) = rt.db.get_swarm(swarm_id).ok().flatten() else {
        return;
    };
    if swarm.status != "active" {
        return;
    }
    let Some(ref mid) = swarm.mission_id else {
        return;
    };
    let Some(mission) = rt.db.get_mission(mid).ok().flatten() else {
        return;
    };
    if !mission.status.is_active() {
        return;
    }

    let guardrails = rt.guardrails_config();
    let workers = rt.db.list_swarm_workers(swarm_id).unwrap_or_default();
    let active_working = workers.iter().filter(|w| w.status == "working").count() as u32;
    let (_cap, at_cap) = evaluate_worker_cap(&mission.budget, &guardrails, active_working);
    if at_cap {
        return;
    }

    let latest_seq = rt.db.get_swarm_latest_seq(swarm_id).unwrap_or(0);
    for worker in workers {
        if worker.status != "waiting" || worker.last_seen_seq >= latest_seq {
            continue;
        }
        let unread = rt
            .db
            .list_swarm_messages(swarm_id, Some(worker.last_seen_seq), 50)
            .unwrap_or_default();
        if has_queued_worker_mentions(&unread, &worker.roster_name) {
            let _ = trigger_worker_turn(rt, &swarm, &worker, latest_seq).await;
            break;
        }
    }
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

pub async fn stop_swarm(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    reason: Option<&str>,
    next_status: Option<&str>,
) -> Result<Option<SwarmRecord>> {
    let Some(swarm) = rt.db.get_swarm(swarm_id)? else {
        return Ok(None);
    };

    let target_status = match next_status.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let norm = normalize_swarm_status(raw)?;
            if !matches!(norm, "paused" | "completed" | "failed") {
                return Err(anyhow!(
                    "invalid stop target status `{raw}`; expected paused, completed, or failed"
                ));
            }
            norm
        }
        None => "paused",
    };

    let previous_status = swarm.status.clone();
    let stop_reason = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Swarm stopped.");

    let pending_approvals = rt.db.list_approvals(true).unwrap_or_default();

    for w in &swarm.workers {
        if let Some(ref rid) = w.active_run_id {
            let _ = rt.cancel_run(rid, Some(stop_reason.to_string()));
        }
        let _ = rt.cancel_thread_runs(&w.thread_id, Some(stop_reason.to_string()));

        for approval in pending_approvals
            .iter()
            .filter(|a| a.thread_id == w.thread_id)
        {
            let _ = rt
                .resolve_approval(&approval.id, false, "once", Some(stop_reason.to_string()))
                .await;
        }

        if matches!(w.status.as_str(), "working" | "blocked" | "waiting") {
            if let Ok(Some(updated_worker)) = rt.db.update_swarm_worker_state(
                &w.id,
                Some("stopped"),
                Some(None),
                None,
                None,
            ) {
                let _ = rt.bus.publish(BusEvent::new(
                    format!("swarm.{swarm_id}.worker"),
                    EventKind::SwarmWorkerUpdated,
                    Some(updated_worker.agent_id.clone()),
                    Some(updated_worker.thread_id.clone()),
                    None,
                    CorrelationContext::root(),
                    json!({ "swarm_id": swarm_id, "worker": updated_worker }),
                ));
            }
        }
    }

    let _ = rt.db.update_swarm_status(swarm_id, target_status)?;

    let board_note = format!("[stopped] Swarm set to `{target_status}`: {stop_reason}");
    let _ = post_board_message_internal(
        rt,
        swarm_id,
        "coordinator",
        &board_note,
        "update",
        false,
        false,
    )
    .await;

    let refreshed = rt.db.get_swarm(swarm_id)?;
    if let Some(ref updated_swarm) = refreshed {
        let _ = rt.bus.publish(BusEvent::new(
            format!("swarm.{swarm_id}.updated"),
            EventKind::SwarmUpdated,
            None,
            updated_swarm.coordinator_thread_id.clone(),
            None,
            CorrelationContext::root(),
            json!({ "swarm": updated_swarm }),
        ));
        if target_status == "completed" && previous_status != "completed" {
            let _ = archive_completed_swarm(rt, updated_swarm);
        }
    }

    Ok(refreshed)
}

pub async fn retry_worker(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    worker_id_or_roster: &str,
    extra_instruction: Option<&str>,
) -> Result<SwarmWorkerRecord> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let worker_key = normalize_worker_lookup(worker_id_or_roster);
    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_key)?
        .ok_or_else(|| {
            anyhow!("worker `{worker_id_or_roster}` not found in swarm `{swarm_id}`")
        })?;

    if swarm.status == "paused" || swarm.status == "failed" {
        if let Ok(Some(resumed)) = rt.db.update_swarm_status(swarm_id, "active") {
            let _ = rt.bus.publish(BusEvent::new(
                format!("swarm.{swarm_id}.updated"),
                EventKind::SwarmUpdated,
                None,
                resumed.coordinator_thread_id.clone(),
                None,
                CorrelationContext::root(),
                json!({ "swarm": resumed }),
            ));
        }
    }

    if let Some(ref rid) = worker.active_run_id {
        let _ = rt.cancel_run(rid, Some("Retrying swarm worker.".to_string()));
    }
    let _ = rt.cancel_thread_runs(&worker.thread_id, Some("Retrying swarm worker.".to_string()));

    if let Ok(Some(reset)) = rt.db.update_swarm_worker_state(
        &worker.id,
        Some("waiting"),
        Some(None),
        None,
        None,
    ) {
        let _ = rt.bus.publish(BusEvent::new(
            format!("swarm.{swarm_id}.worker"),
            EventKind::SwarmWorkerUpdated,
            Some(reset.agent_id.clone()),
            Some(reset.thread_id.clone()),
            None,
            CorrelationContext::root(),
            json!({ "swarm_id": swarm_id, "worker": reset }),
        ));
    }

    let content = match extra_instruction.map(str::trim).filter(|s| !s.is_empty()) {
        Some(instr) => {
            let existing = parse_swarm_mentions(instr);
            if existing
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&worker.roster_name))
            {
                instr.to_string()
            } else {
                format!("@{} {instr}", worker.roster_name)
            }
        }
        None => format!(
            "@{} Please resume and complete your assigned task.",
            worker.roster_name
        ),
    };

    let _ = post_board_message(rt, swarm_id, "coordinator", &content, "user_steer").await?;

    rt.db
        .get_swarm_worker(&worker.id)?
        .ok_or_else(|| anyhow!("worker `{}` disappeared after retry", worker.id))
}

pub async fn update_swarm_status(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    status: &str,
) -> Result<Option<SwarmRecord>> {
    let normalized = normalize_swarm_status(status)?;
    let existing = rt.db.get_swarm(swarm_id)?;
    let previous_status = existing.as_ref().map(|s| s.status.clone());

    if let Some(ref current_swarm) = existing {
        if matches!(normalized, "paused" | "completed" | "failed") {
            let cancel_reason = format!("Swarm status changed to `{normalized}`.");
            let pending_approvals = rt.db.list_approvals(true).unwrap_or_default();
            for w in &current_swarm.workers {
                if !matches!(w.status.as_str(), "working" | "blocked") {
                    continue;
                }
                if let Some(ref rid) = w.active_run_id {
                    let _ = rt.cancel_run(rid, Some(cancel_reason.clone()));
                }
                let _ = rt.cancel_thread_runs(&w.thread_id, Some(cancel_reason.clone()));
                for approval in pending_approvals
                    .iter()
                    .filter(|a| a.thread_id == w.thread_id)
                {
                    let _ = rt
                        .resolve_approval(&approval.id, false, "once", Some(cancel_reason.clone()))
                        .await;
                }
                if let Ok(Some(updated_worker)) = rt.db.update_swarm_worker_state(
                    &w.id,
                    Some("stopped"),
                    Some(None),
                    None,
                    None,
                ) {
                    let _ = rt.bus.publish(BusEvent::new(
                        format!("swarm.{swarm_id}.worker"),
                        EventKind::SwarmWorkerUpdated,
                        Some(updated_worker.agent_id.clone()),
                        Some(updated_worker.thread_id.clone()),
                        None,
                        CorrelationContext::root(),
                        json!({ "swarm_id": swarm_id, "worker": updated_worker }),
                    ));
                }
            }
        }
    }

    let _ = rt.db.update_swarm_status(swarm_id, normalized)?;
    let updated = rt.db.get_swarm(swarm_id)?;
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
        if normalized == "completed" && previous_status.as_deref() != Some("completed") {
            // Best-effort compounding memory: never fail the status update.
            let _ = archive_completed_swarm(rt, swarm);
        }
    }
    Ok(updated)
}

/// Build a concise Markdown digest of a swarm's goal, workers, and final board summaries.
pub fn build_swarm_digest_markdown(swarm: &SwarmRecord, messages: &[SwarmMessageRecord]) -> String {
    fn clip(s: &str, max: usize) -> String {
        let t = s.trim();
        if t.chars().count() <= max {
            t.to_string()
        } else {
            let mut out: String = t.chars().take(max).collect();
            out.push('…');
            out
        }
    }

    let mut md = String::new();
    md.push_str(&format!("**Swarm ID:** `{}`  \n", swarm.id));
    md.push_str(&format!("**Status:** {}  \n", swarm.status));
    if let Some(ref wd) = swarm.working_directory {
        md.push_str(&format!("**Working directory:** `{wd}`  \n"));
    }
    md.push_str(&format!(
        "**Started:** {} · **Finished:** {}\n\n",
        swarm.created_at.format("%Y-%m-%d %H:%M UTC"),
        swarm.updated_at.format("%Y-%m-%d %H:%M UTC")
    ));

    md.push_str("## Goal\n\n");
    md.push_str(&clip(&swarm.goal, 2000));
    md.push_str("\n\n");

    md.push_str("## Workers\n\n");
    if swarm.workers.is_empty() {
        md.push_str("_No workers were added._\n");
    }
    for w in &swarm.workers {
        let model = w
            .model
            .as_deref()
            .map(|m| format!(", model `{m}`"))
            .unwrap_or_default();
        md.push_str(&format!(
            "- **{}** (`{}`, {}{}) — {}",
            w.roster_name, w.agent_id, w.role, model, w.status
        ));
        if let Some(ref summary) = w.last_summary {
            if !summary.trim().is_empty() {
                md.push_str(&format!(": {}", clip(summary, 300).replace('\n', " ")));
            }
        }
        md.push('\n');
    }
    md.push('\n');

    let done: Vec<&SwarmMessageRecord> = messages
        .iter()
        .filter(|m| m.kind == "done" || m.content.contains("[done]"))
        .collect();
    let selected: Vec<&SwarmMessageRecord> = if done.is_empty() {
        let skip = messages.len().saturating_sub(5);
        messages.iter().skip(skip).collect()
    } else {
        let skip = done.len().saturating_sub(10);
        done.into_iter().skip(skip).collect()
    };
    md.push_str("## Final Board Summaries\n\n");
    if selected.is_empty() {
        md.push_str("_No board messages were posted._\n");
    }
    for m in selected {
        md.push_str(&format!(
            "- **#{} {}** ({}): {}\n",
            m.seq,
            m.sender,
            m.kind,
            clip(&m.content, 600).replace('\n', " ")
        ));
    }
    md
}

fn archive_completed_swarm(rt: &Arc<AgentRuntime>, swarm: &SwarmRecord) -> Result<String> {
    let messages = rt
        .db
        .list_swarm_messages(&swarm.id, None, 500)
        .unwrap_or_default();
    let digest = build_swarm_digest_markdown(swarm, &messages);
    let short_id: String = swarm.id.chars().take(8).collect();
    let title_part = if swarm.title.trim().is_empty() {
        "swarm".to_string()
    } else {
        swarm.title.trim().to_string()
    };
    let title_slug: String = title_part.chars().take(32).collect();
    let slug_prefix = format!("swarm-{title_slug}-{short_id}");
    let title = format!("Swarm Outcome: {title_part}");
    let source = format!("swarm:{}", swarm.id);
    match rt.kb.archive_digest_to_raw(&slug_prefix, &title, &source, &digest) {
        Ok(path) => {
            rt.bus.publish_ephemeral(BusEvent::new(
                "control_plane.kb_updated",
                EventKind::CustomTopic,
                None,
                swarm.coordinator_thread_id.clone(),
                None,
                CorrelationContext::root(),
                json!({ "path": path, "title": title, "source": "swarm_archive" }),
            ));
            Ok(path)
        }
        Err(err) => {
            warn!(swarm_id = %swarm.id, %err, "Failed to archive completed swarm digest");
            Err(err)
        }
    }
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
        for worker in &existing.workers {
            if existing.coordinator_thread_id.as_deref() == Some(worker.thread_id.as_str()) {
                continue;
            }
            if let Ok(Some(thread)) = rt.db.get_thread(&worker.thread_id) {
                if let Some(ref sid) = thread.harness_session_id {
                    if let Err(err) = rt.harness.delete_session(sid).await {
                        warn!(
                            swarm_id = %swarm_id,
                            thread_id = %worker.thread_id,
                            session_id = %sid,
                            %err,
                            "Failed to delete harness session for deleted swarm worker thread"
                        );
                    }
                }
            }
            let _ = rt.db.delete_thread(&worker.thread_id);
            crate::attachments::delete_thread_attachments(
                &rt.cfg.daemon.db_path,
                &worker.thread_id,
            );
        }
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

// ---------------------------------------------------------------------------
// Automatic Stall Watchdog (Gap 2)
// ---------------------------------------------------------------------------

const WORKER_STALL_THRESHOLD_SECS: i64 = 300;
const MISSED_COORDINATOR_WAKE_THRESHOLD_SECS: i64 = 45;

/// Recovers any swarm workers left in `"working"` or `"blocked"` across a daemon restart
/// so they are never stuck indefinitely with dead run IDs.
pub fn recover_orphaned_swarms_on_startup(rt: &AgentRuntime) {
    let swarms = match rt.db.list_swarms() {
        Ok(list) => list,
        Err(err) => {
            warn!(%err, "Failed to list swarms during startup orphan recovery");
            return;
        }
    };

    let mut recovered = 0usize;
    for swarm in swarms {
        for worker in swarm.workers {
            if matches!(worker.status.as_str(), "working" | "blocked") {
                let summary = format!(
                    "Interrupted by daemon restart — click Retry or mention @{} to resume.",
                    worker.roster_name
                );
                if rt
                    .db
                    .update_swarm_worker_state(
                        &worker.id,
                        Some("error"),
                        Some(None),
                        None,
                        Some(Some(&summary)),
                    )
                    .is_ok()
                {
                    recovered += 1;
                }
            }
        }
    }

    if recovered > 0 {
        info!(
            recovered,
            "Recovered orphaned swarm workers from previous daemon session"
        );
    }
}

/// Spawns the background Swarm stall & orphan-recovery watchdog (ticks every 30s).
/// Performs zero work when no swarms are `"active"`.
pub fn spawn_swarm_watchdog(rt: Arc<AgentRuntime>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut alerted: HashSet<String> = HashSet::new();

        loop {
            interval.tick().await;
            run_swarm_watchdog_tick(&rt, &mut alerted).await;
        }
    });
}

pub(crate) async fn run_swarm_watchdog_tick(
    rt: &Arc<AgentRuntime>,
    alerted: &mut HashSet<String>,
) {
    // Periodic expired idempotency cleanup (rate-limited to once every 10 minutes)
    let should_prune = {
        let mut guard = last_idempotency_prune()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match *guard {
            Some(last) if last.elapsed() < Duration::from_secs(600) => false,
            _ => {
                *guard = Some(Instant::now());
                true
            }
        }
    };
    if should_prune {
        let _ = prune_expired_idempotency(&rt.db);
    }

    let swarms = match rt.db.list_swarms() {
        Ok(list) => list,
        Err(err) => {
            warn!(%err, "Swarm watchdog failed to list swarms");
            return;
        }
    };

    let active_swarms: Vec<SwarmRecord> = swarms
        .into_iter()
        .filter(|s| s.status == "active")
        .collect();

    if active_swarms.is_empty() {
        alerted.clear();
        return;
    }

    let active_ids: HashSet<&str> = active_swarms.iter().map(|s| s.id.as_str()).collect();
    alerted.retain(|key| {
        key.split(':')
            .nth(1)
            .map(|sid| active_ids.contains(sid))
            .unwrap_or(false)
    });

    let now = Utc::now();

    for swarm in active_swarms {
        let mut live_working_count = 0usize;

        // 1. Orphaned / Stalled Worker check
        for worker in &swarm.workers {
            if !matches!(worker.status.as_str(), "working" | "blocked") {
                continue;
            }

            let is_live = match worker.active_run_id.as_deref() {
                Some(rid) => {
                    let in_cancels = rt
                        .active_cancels
                        .read()
                        .map(|g| g.contains_key(rid))
                        .unwrap_or(false);
                    if in_cancels {
                        true
                    } else {
                        matches!(
                            rt.db.get_run(rid).ok().flatten().map(|r| r.status),
                            Some(
                                RunStatus::Running
                                    | RunStatus::WaitingApproval
                                    | RunStatus::WaitingInput
                                    | RunStatus::WaitingAuth
                            )
                        )
                    }
                }
                None => false,
            };

            if !is_live {
                warn!(
                    swarm_id = %swarm.id,
                    worker = %worker.roster_name,
                    active_run_id = ?worker.active_run_id,
                    "Watchdog recovering orphaned swarm worker run"
                );
                if let Ok(Some(updated)) = rt.db.update_swarm_worker_state(
                    &worker.id,
                    Some("error"),
                    Some(None),
                    None,
                    Some(Some(
                        "Worker run ended unexpectedly (recovered by watchdog).",
                    )),
                ) {
                    let _ = rt.bus.publish(BusEvent::new(
                        format!("swarm.{}.worker", swarm.id),
                        EventKind::SwarmWorkerUpdated,
                        Some(updated.agent_id.clone()),
                        Some(updated.thread_id.clone()),
                        None,
                        CorrelationContext::root(),
                        json!({ "swarm_id": swarm.id, "worker": updated }),
                    ));
                }
                let msg = format!(
                    "[watchdog] @coordinator Worker @{} run ended unexpectedly.",
                    worker.roster_name
                );
                let _ = post_board_message_internal(
                    rt, &swarm.id, "watchdog", &msg, "update", false, false,
                )
                .await;
                schedule_coordinator_wakeup(Arc::clone(rt), swarm.id.clone(), true);
                continue;
            }

            live_working_count += 1;

            if worker.status == "working"
                && (now - worker.updated_at).num_seconds() >= WORKER_STALL_THRESHOLD_SECS
            {
                let run_key = worker.active_run_id.as_deref().unwrap_or("none");
                let alert_key = format!("stall:{}:{}:{}", swarm.id, worker.id, run_key);
                if alerted.insert(alert_key) {
                    warn!(
                        swarm_id = %swarm.id,
                        worker = %worker.roster_name,
                        run_id = %run_key,
                        "Watchdog detected stalled swarm worker (>5m without update)"
                    );
                    let msg = format!(
                        "[watchdog] @coordinator Worker @{} has been running for over 5 minutes without posting an update — check its thread via jarvis_swarm_read_worker or stop/redirect it.",
                        worker.roster_name
                    );
                    let _ = post_board_message_internal(
                        rt, &swarm.id, "watchdog", &msg, "update", false, false,
                    )
                    .await;
                    schedule_coordinator_wakeup(Arc::clone(rt), swarm.id.clone(), true);
                }
            }
        }

        // 2. Missed Coordinator Wakeup safety net
        if live_working_count == 0 && !swarm.workers.is_empty() {
            if let Some(coord_tid) = swarm
                .coordinator_thread_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let latest_seq = rt.db.get_swarm_latest_seq(&swarm.id).unwrap_or(0);
                let coord_seen = rt.db.get_swarm_coordinator_seen_seq(&swarm.id).unwrap_or(0);
                if latest_seq > coord_seen
                    && !rt.db.has_active_run_for_thread(coord_tid).unwrap_or(false)
                {
                    let unread = rt
                        .db
                        .list_swarm_messages(&swarm.id, Some(coord_seen), 200)
                        .unwrap_or_default();
                    if let Some(latest_msg) = unread.last() {
                        if (now - latest_msg.created_at).num_seconds()
                            >= MISSED_COORDINATOR_WAKE_THRESHOLD_SECS
                        {
                            let alert_key = format!("missed_coord:{}:{}", swarm.id, latest_seq);
                            if alerted.insert(alert_key) {
                                info!(
                                    swarm_id = %swarm.id,
                                    latest_seq,
                                    coord_seen,
                                    "Watchdog firing missed coordinator wakeup safety net"
                                );
                                schedule_coordinator_wakeup(
                                    Arc::clone(rt),
                                    swarm.id.clone(),
                                    false,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Worktree Diff / Merge & Live Worker Model Switching (Gap 3)
// ---------------------------------------------------------------------------

const MAX_WORKTREE_DIFF_CHARS: usize = 48_000;

fn normalize_worker_lookup(raw: &str) -> &str {
    raw.trim().trim_start_matches('@').trim()
}

fn resolve_validated_worktree(
    rt: &AgentRuntime,
    swarm_id: &str,
    worker_id_or_roster: &str,
) -> Result<(SwarmRecord, SwarmWorkerRecord, PathBuf)> {
    let swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let worker_key = normalize_worker_lookup(worker_id_or_roster);
    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_key)?
        .ok_or_else(|| {
            anyhow!("worker `{worker_id_or_roster}` not found in swarm `{swarm_id}`")
        })?;

    if worker.workspace_mode != "worktree" {
        return Err(anyhow!(
            "worker `@{}` is running in `{}` mode (no isolated git worktree)",
            worker.roster_name,
            worker.workspace_mode
        ));
    }

    let wt_str = worker
        .worktree_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow!("worker `@{}` does not have a worktree path", worker.roster_name)
        })?;

    if !wt_str.contains(".jarvis-worktrees") {
        return Err(anyhow!(
            "refusing to operate on worktree path outside `.jarvis-worktrees`"
        ));
    }

    let wt_path = PathBuf::from(wt_str);
    if !wt_path.is_dir() {
        return Err(anyhow!(
            "worktree directory `{wt_str}` does not exist on disk"
        ));
    }

    Ok((swarm, worker, wt_path))
}

fn parse_porcelain_changed_files(porcelain: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in porcelain.lines() {
        let stripped = line.trim_end_matches('\r');
        if stripped.len() < 3 {
            continue;
        }
        let path_part = stripped[3..].trim();
        if !path_part.is_empty() {
            files.push(path_part.trim_matches('"').to_string());
        }
    }
    files
}

fn truncate_diff_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    let head: String = raw.chars().take(max_chars).collect();
    format!("{head}\n\n... [diff truncated at {max_chars} characters]")
}

fn is_git_identity_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("author identity unknown")
        || lower.contains("please tell me who you are")
        || lower.contains("unable to auto-detect email address")
        || lower.contains("user.name")
        || lower.contains("user.email")
}

pub fn get_worker_worktree_diff(
    rt: &AgentRuntime,
    swarm_id: &str,
    worker_id_or_roster: &str,
) -> Result<SwarmWorktreeDiffResponse> {
    let (swarm, worker, wt_path) = resolve_validated_worktree(rt, swarm_id, worker_id_or_roster)?;

    let status_out = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|e| anyhow!("failed to run `git status --porcelain`: {e}"))?;
    if !status_out.status.success() {
        return Err(anyhow!(
            "git status failed in worktree: {}",
            String::from_utf8_lossy(&status_out.stderr).trim()
        ));
    }
    let porcelain = String::from_utf8_lossy(&status_out.stdout).to_string();
    let changed_files = parse_porcelain_changed_files(&porcelain);

    let stat_out = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["diff", "--stat", "HEAD"])
        .output()
        .map_err(|e| anyhow!("failed to run `git diff --stat HEAD`: {e}"))?;
    let mut stat = String::from_utf8_lossy(&stat_out.stdout).trim().to_string();

    let diff_out = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["diff", "HEAD"])
        .output()
        .map_err(|e| anyhow!("failed to run `git diff HEAD`: {e}"))?;
    let uncommitted_diff = String::from_utf8_lossy(&diff_out.stdout).to_string();

    let mut has_commits_ahead = false;
    let mut diff_sections: Vec<String> = Vec::new();

    if let Some(repo_dir) = swarm
        .working_directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(head_out) = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["rev-parse", "HEAD"])
            .output()
        {
            if head_out.status.success() {
                let main_head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
                if !main_head.is_empty() {
                    let range = format!("{main_head}..HEAD");
                    if let Ok(log_out) = Command::new("git")
                        .arg("-C")
                        .arg(&wt_path)
                        .args(["log", "--oneline", &range])
                        .output()
                    {
                        if log_out.status.success() {
                            let log_txt =
                                String::from_utf8_lossy(&log_out.stdout).trim().to_string();
                            if !log_txt.is_empty() {
                                has_commits_ahead = true;
                                diff_sections
                                    .push(format!("Commits ahead of main HEAD:\n{log_txt}"));

                                if let Ok(commit_stat_out) = Command::new("git")
                                    .arg("-C")
                                    .arg(&wt_path)
                                    .args(["diff", "--stat", &main_head])
                                    .output()
                                {
                                    if commit_stat_out.status.success() {
                                        let combined_stat =
                                            String::from_utf8_lossy(&commit_stat_out.stdout)
                                                .trim()
                                                .to_string();
                                        if !combined_stat.is_empty() {
                                            stat = combined_stat;
                                        }
                                    }
                                }

                                if let Ok(commit_diff_out) = Command::new("git")
                                    .arg("-C")
                                    .arg(&wt_path)
                                    .args(["diff", &main_head])
                                    .output()
                                {
                                    if commit_diff_out.status.success() {
                                        let combined =
                                            String::from_utf8_lossy(&commit_diff_out.stdout)
                                                .to_string();
                                        if !combined.trim().is_empty() {
                                            diff_sections.push(combined);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if !has_commits_ahead && !uncommitted_diff.trim().is_empty() {
        diff_sections.push(uncommitted_diff);
    }

    let untracked: Vec<String> = porcelain
        .lines()
        .filter_map(|line| {
            let s = line.trim_end_matches('\r');
            s.strip_prefix("?? ")
                .map(|p| p.trim().trim_matches('"').to_string())
        })
        .collect();
    if !untracked.is_empty() {
        diff_sections.push(format!("Untracked files:\n{}", untracked.join("\n")));
    }

    let combined_diff = truncate_diff_chars(&diff_sections.join("\n\n"), MAX_WORKTREE_DIFF_CHARS);
    let has_changes =
        !changed_files.is_empty() || !combined_diff.trim().is_empty() || has_commits_ahead;

    Ok(SwarmWorktreeDiffResponse {
        swarm_id: swarm.id,
        worker_id: worker.id,
        roster_name: worker.roster_name,
        worktree_path: wt_path.to_string_lossy().to_string(),
        changed_files,
        stat,
        diff: combined_diff,
        has_changes,
    })
}

pub async fn merge_worker_worktree(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    worker_id_or_roster: &str,
    req: MergeSwarmWorktreeRequest,
) -> Result<MergeSwarmWorktreeResponse> {
    let (swarm, worker, wt_path) = resolve_validated_worktree(rt, swarm_id, worker_id_or_roster)?;

    let repo_dir_str = swarm
        .working_directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` does not have a working directory"))?;
    let repo_dir = PathBuf::from(repo_dir_str);

    let git_check = Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map_err(|e| anyhow!("failed to invoke git on main workspace: {e}"))?;
    if !git_check.status.success()
        || String::from_utf8_lossy(&git_check.stdout).trim() != "true"
    {
        return Err(anyhow!(
            "swarm working directory `{repo_dir_str}` is not a git repository"
        ));
    }

    let main_head_out = Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| anyhow!("failed to resolve main HEAD: {e}"))?;
    if !main_head_out.status.success() {
        return Err(anyhow!(
            "failed to resolve main repo HEAD: {}",
            String::from_utf8_lossy(&main_head_out.stderr).trim()
        ));
    }
    let main_head = String::from_utf8_lossy(&main_head_out.stdout)
        .trim()
        .to_string();

    // Auto-stage and commit any uncommitted changes inside the worker's worktree
    let wt_status = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|e| anyhow!("failed to check worktree status: {e}"))?;
    if !wt_status.status.success() {
        return Err(anyhow!(
            "git status failed in worktree: {}",
            String::from_utf8_lossy(&wt_status.stderr).trim()
        ));
    }
    if !String::from_utf8_lossy(&wt_status.stdout).trim().is_empty() {
        let add_out = Command::new("git")
            .arg("-C")
            .arg(&wt_path)
            .args(["add", "-A"])
            .output()
            .map_err(|e| anyhow!("failed to stage worktree changes: {e}"))?;
        if !add_out.status.success() {
            return Err(anyhow!(
                "git add -A failed in worktree: {}",
                String::from_utf8_lossy(&add_out.stderr).trim()
            ));
        }

        let commit_msg = req
            .commit_message
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("Swarm @{}: {}", worker.roster_name, swarm.title));

        let commit_out = Command::new("git")
            .arg("-C")
            .arg(&wt_path)
            .args(["commit", "-m", &commit_msg])
            .output()
            .map_err(|e| anyhow!("failed to commit worktree changes: {e}"))?;

        if !commit_out.status.success() {
            let stderr = String::from_utf8_lossy(&commit_out.stderr).to_string();
            if is_git_identity_error(&stderr) {
                let fallback_out = Command::new("git")
                    .arg("-C")
                    .arg(&wt_path)
                    .args([
                        "-c",
                        "user.name=Jarvis",
                        "-c",
                        "user.email=jarvis@local",
                        "commit",
                        "-m",
                        &commit_msg,
                    ])
                    .output()
                    .map_err(|e| anyhow!("failed to commit worktree changes (fallback): {e}"))?;
                if !fallback_out.status.success() {
                    return Err(anyhow!(
                        "git commit failed in worktree: {}",
                        String::from_utf8_lossy(&fallback_out.stderr).trim()
                    ));
                }
            } else {
                return Err(anyhow!("git commit failed in worktree: {}", stderr.trim()));
            }
        }
    }

    // Collect commits to cherry-pick onto main workspace
    let rev_range = format!("{main_head}..HEAD");
    let rev_list_out = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["rev-list", "--reverse", &rev_range])
        .output()
        .map_err(|e| anyhow!("failed to list worktree commits: {e}"))?;
    if !rev_list_out.status.success() {
        return Err(anyhow!(
            "git rev-list failed in worktree: {}",
            String::from_utf8_lossy(&rev_list_out.stderr).trim()
        ));
    }

    let commits: Vec<String> = String::from_utf8_lossy(&rev_list_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    if commits.is_empty() {
        return Ok(MergeSwarmWorktreeResponse {
            merged: false,
            commit_sha: None,
            summary: "No new changes or commits to merge from this worktree.".to_string(),
            conflicts: Vec::new(),
        });
    }

    let mut cp_cmd = Command::new("git");
    cp_cmd.arg("-C").arg(&repo_dir).arg("cherry-pick");
    for sha in &commits {
        cp_cmd.arg(sha);
    }
    let mut cp_out = cp_cmd
        .output()
        .map_err(|e| anyhow!("failed to run git cherry-pick: {e}"))?;

    if !cp_out.status.success() {
        let stderr = String::from_utf8_lossy(&cp_out.stderr).to_string();
        let conflict_out = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(["diff", "--name-only", "--diff-filter=U"])
            .output();
        let conflicts: Vec<String> = conflict_out
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        if conflicts.is_empty() && is_git_identity_error(&stderr) {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&repo_dir)
                .args(["cherry-pick", "--abort"])
                .output();
            let mut retry_cmd = Command::new("git");
            retry_cmd.arg("-C").arg(&repo_dir).args([
                "-c",
                "user.name=Jarvis",
                "-c",
                "user.email=jarvis@local",
                "cherry-pick",
            ]);
            for sha in &commits {
                retry_cmd.arg(sha);
            }
            cp_out = retry_cmd
                .output()
                .map_err(|e| anyhow!("failed to retry git cherry-pick: {e}"))?;
        } else {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&repo_dir)
                .args(["cherry-pick", "--abort"])
                .output();
            let summary = if conflicts.is_empty() {
                format!("Merge aborted: {}", stderr.trim())
            } else {
                format!(
                    "Merge aborted due to {} conflicting file(s): {}",
                    conflicts.len(),
                    conflicts.join(", ")
                )
            };
            return Ok(MergeSwarmWorktreeResponse {
                merged: false,
                commit_sha: None,
                summary,
                conflicts,
            });
        }
    }

    if !cp_out.status.success() {
        let stderr = String::from_utf8_lossy(&cp_out.stderr).to_string();
        let conflicts: Vec<String> = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(["diff", "--name-only", "--diff-filter=U"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let _ = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(["cherry-pick", "--abort"])
            .output();
        let summary = if conflicts.is_empty() {
            format!("Merge aborted: {}", stderr.trim())
        } else {
            format!(
                "Merge aborted due to {} conflicting file(s): {}",
                conflicts.len(),
                conflicts.join(", ")
            )
        };
        return Ok(MergeSwarmWorktreeResponse {
            merged: false,
            commit_sha: None,
            summary,
            conflicts,
        });
    }

    let new_head_out = Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| anyhow!("failed to read new main HEAD: {e}"))?;
    let new_sha = String::from_utf8_lossy(&new_head_out.stdout)
        .trim()
        .to_string();
    let short_sha: String = new_sha.chars().take(7).collect();

    if req.cleanup_worktree {
        let wt_str = wt_path.to_string_lossy().to_string();
        remove_git_worktree(swarm.working_directory.as_deref(), &wt_str, true);
    }

    let board_note = format!(
        "[merge] Merged @{} worktree ({}) into main workspace.",
        worker.roster_name, short_sha
    );
    let _ = post_board_message_internal(
        rt,
        swarm_id,
        "coordinator",
        &board_note,
        "update",
        false,
        false,
    )
    .await;

    Ok(MergeSwarmWorktreeResponse {
        merged: true,
        commit_sha: Some(new_sha),
        summary: format!(
            "Merged {} commit(s) from @{} ({}) into main workspace.",
            commits.len(),
            worker.roster_name,
            short_sha
        ),
        conflicts: Vec::new(),
    })
}

pub async fn set_worker_model(
    rt: &Arc<AgentRuntime>,
    swarm_id: &str,
    worker_id_or_roster: &str,
    model: &str,
    reason: Option<&str>,
) -> Result<SwarmWorkerRecord> {
    let clean_model = model.trim();
    if clean_model.is_empty() {
        return Err(anyhow!("`model` must not be empty"));
    }

    let _swarm = rt
        .db
        .get_swarm(swarm_id)?
        .ok_or_else(|| anyhow!("swarm `{swarm_id}` not found"))?;
    let worker_key = normalize_worker_lookup(worker_id_or_roster);
    let worker = rt
        .db
        .find_swarm_worker(swarm_id, worker_key)?
        .ok_or_else(|| {
            anyhow!("worker `{worker_id_or_roster}` not found in swarm `{swarm_id}`")
        })?;

    let updated = rt
        .db
        .update_swarm_worker_model(&worker.id, clean_model)?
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

    let note = match reason.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => format!(
            "Switched @{} model to `{}` ({})",
            updated.roster_name, clean_model, r
        ),
        None => format!("Switched @{} model to `{}`", updated.roster_name, clean_model),
    };
    let _ = post_board_message_internal(
        rt,
        swarm_id,
        "coordinator",
        &note,
        "update",
        false,
        false,
    )
    .await;

    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swarm_digest_markdown_prefers_done_posts_and_falls_back_to_recent() {
        let now = Utc::now();
        let mk_msg = |seq: i64, kind: &str, content: &str| SwarmMessageRecord {
            id: format!("m{seq}"),
            swarm_id: "sw".into(),
            seq,
            sender: "backend".into(),
            mentions: vec![],
            content: content.into(),
            kind: kind.into(),
            created_at: now,
        };
        let swarm = SwarmRecord {
            id: "sw".into(),
            title: "Digest".into(),
            goal: "Ship digest".into(),
            status: "completed".into(),
            coordinator_thread_id: None,
            mission_id: None,
            working_directory: Some("/repo".into()),
            workers: vec![SwarmWorkerRecord {
                id: "w1".into(),
                swarm_id: "sw".into(),
                roster_name: "backend".into(),
                agent_id: "jarvis".into(),
                archetype: None,
                role: "Backend".into(),
                model: Some("gpt-5".into()),
                workspace_mode: "inherit".into(),
                worktree_path: None,
                status: "done".into(),
                thread_id: "t1".into(),
                active_run_id: None,
                last_seen_seq: 0,
                last_summary: Some("Landed API\nwith tests".into()),
                created_at: now,
                updated_at: now,
            }],
            message_count: 3,
            created_at: now,
            updated_at: now,
        };
        let msgs = vec![
            mk_msg(1, "brief", "@backend build it"),
            mk_msg(2, "update", "working"),
            mk_msg(3, "done", "@coordinator [done] shipped"),
        ];
        let md = build_swarm_digest_markdown(&swarm, &msgs);
        assert!(md.contains("## Goal\n\nShip digest"));
        assert!(md.contains("- **backend** (`jarvis`, Backend, model `gpt-5`) — done: Landed API with tests"));
        assert!(md.contains("**#3 backend** (done): @coordinator [done] shipped"));
        assert!(!md.contains("build it"));

        let fallback = build_swarm_digest_markdown(&swarm, &msgs[..2]);
        assert!(fallback.contains("**#1 backend** (brief): @backend build it"));
        assert!(fallback.contains("**#2 backend** (update): working"));

        let empty = build_swarm_digest_markdown(&swarm, &[]);
        assert!(empty.contains("_No board messages were posted._"));
    }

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

    #[test]
    fn coordinator_wakeup_coalescing_and_post_rules() {
        // 1 of 2 workers done -> do not wake yet (coalesce)
        assert!(!should_wake_coordinator("active", 1, 4, 2, false));

        // 2 of 2 workers done -> wake coordinator
        assert!(should_wake_coordinator("active", 0, 5, 2, false));

        // Nothing new since last coordinator wakeup -> do not re-wake
        assert!(!should_wake_coordinator("active", 0, 5, 5, false));

        // Worker error while sibling is still working -> wake immediately
        assert!(should_wake_coordinator("active", 1, 5, 2, true));

        // Non-active swarm never wakes
        assert!(!should_wake_coordinator("completed", 0, 6, 2, true));
        assert!(!should_wake_coordinator("paused", 0, 6, 2, false));

        // User mentioning @coordinator -> wake immediately (even if workers are active)
        let user_mentions = parse_swarm_mentions("@coordinator give me an update");
        assert_eq!(
            board_post_coordinator_wake_mode("user", &user_mentions, "@coordinator give me an update", "user_steer"),
            Some(true)
        );
        assert!(should_wake_coordinator("active", 2, 6, 2, true));

        // Coordinator's own post -> never wakes itself
        let coord_mentions = parse_swarm_mentions("@coordinator note to self and @all");
        assert_eq!(
            board_post_coordinator_wake_mode("coordinator", &coord_mentions, "@coordinator note to self and @all", "update"),
            None
        );

        // Worker posting [done] -> coalesced (force_immediate = false)
        let done_mentions = parse_swarm_mentions("@coordinator [done] API landed");
        assert_eq!(
            board_post_coordinator_wake_mode("backend", &done_mentions, "@coordinator [done] API landed", "done"),
            Some(false)
        );

        // Worker asking @coordinator a mid-turn question (not done) -> wake immediately
        let question_mentions = parse_swarm_mentions("@coordinator should we use Postgres or SQLite?");
        assert_eq!(
            board_post_coordinator_wake_mode("backend", &question_mentions, "@coordinator should we use Postgres or SQLite?", "update"),
            Some(true)
        );
    }

    #[tokio::test]
    async fn delete_swarm_cleans_up_worker_threads_and_preserves_coordinator_thread() {
        use crate::bus::EventBus;
        use crate::db::Database;
        use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
        use crate::mcp_store::McpStore;
        use crate::wiki::KnowledgeBase;
        use async_trait::async_trait;
        use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
        use std::sync::Mutex;
        use tokio::sync::mpsc;

        struct RecordingHarness {
            deleted_sessions: Arc<Mutex<Vec<String>>>,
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
            async fn delete_session(&self, session_id: &str) -> Result<()> {
                self.deleted_sessions
                    .lock()
                    .unwrap()
                    .push(session_id.to_string());
                Ok(())
            }
        }

        let dir = std::env::temp_dir().join(format!("jarvis-swarm-del-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

        let jarvis_dir = dir.join("agents").join("jarvis");
        std::fs::create_dir_all(&jarvis_dir).unwrap();
        std::fs::write(
            jarvis_dir.join("AGENT.md"),
            "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
        )
        .unwrap();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
        let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
        let deleted_sessions = Arc::new(Mutex::new(Vec::<String>::new()));
        let harness: Arc<dyn AgentHarness> = Arc::new(RecordingHarness {
            deleted_sessions: Arc::clone(&deleted_sessions),
        });
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db.clone(),
            bus,
            harness,
            mcp_store,
            kb,
            agents,
        ));

        let coord_thread = db.create_thread("jarvis", "Main Coordinator Chat").unwrap();
        db.set_thread_harness_session_id(&coord_thread.id, Some("sess-coordinator"))
            .unwrap();

        let detail = create_swarm(
            &rt,
            CreateSwarmRequest {
                title: Some("Cleanup Test Swarm".to_string()),
                goal: "Test deleting worker threads".to_string(),
                coordinator_thread_id: Some(coord_thread.id.clone()),
                working_directory: Some(dir.to_string_lossy().to_string()),
                workers: Vec::new(),
                auto_start_coordinator: false,
            },
        )
        .await
        .unwrap();

        let w1 = add_worker(
            &rt,
            &detail.swarm.id,
            AddSwarmWorkerRequest {
                roster_name: "backend".to_string(),
                agent_id: Some("jarvis".to_string()),
                archetype: None,
                role: Some("Backend".to_string()),
                model: None,
                workspace_mode: Some("inherit".to_string()),
                brief: None,
            },
        )
        .await
        .unwrap();
        let w2 = add_worker(
            &rt,
            &detail.swarm.id,
            AddSwarmWorkerRequest {
                roster_name: "frontend".to_string(),
                agent_id: Some("jarvis".to_string()),
                archetype: None,
                role: Some("Frontend".to_string()),
                model: None,
                workspace_mode: Some("inherit".to_string()),
                brief: None,
            },
        )
        .await
        .unwrap();

        // Also add a worker row pointing at coordinator_thread_id to verify the preservation guard.
        let _coord_worker = db
            .add_swarm_worker(
                &detail.swarm.id,
                "coord-guard",
                "jarvis",
                "Coordinator",
                None,
                "inherit",
                None,
                &coord_thread.id,
            )
            .unwrap();

        db.set_thread_harness_session_id(&w1.thread_id, Some("sess-worker-1"))
            .unwrap();
        let w1_attachments_dir = dir.join("attachments").join(&w1.thread_id);
        std::fs::create_dir_all(&w1_attachments_dir).unwrap();
        std::fs::write(w1_attachments_dir.join("note.txt"), b"temp").unwrap();

        assert!(db.get_thread(&w1.thread_id).unwrap().is_some());
        assert!(db.get_thread(&w2.thread_id).unwrap().is_some());
        assert!(db.get_thread(&coord_thread.id).unwrap().is_some());

        let deleted = delete_swarm(&rt, &detail.swarm.id).await.unwrap();
        assert!(deleted.is_some());
        assert!(db.get_swarm(&detail.swarm.id).unwrap().is_none());

        // Worker threads must be deleted along with their harness sessions & attachments
        assert!(db.get_thread(&w1.thread_id).unwrap().is_none());
        assert!(db.get_thread(&w2.thread_id).unwrap().is_none());
        assert!(!w1_attachments_dir.exists());

        // Coordinator thread and its harness session must be preserved
        assert!(db.get_thread(&coord_thread.id).unwrap().is_some());
        let recorded = deleted_sessions.lock().unwrap().clone();
        assert_eq!(recorded, vec!["sess-worker-1".to_string()]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queued_worker_mentions_detects_peer_coordinator_and_all_but_ignores_self() {
        let now = Utc::now();
        let make_msg = |seq: i64, sender: &str, mentions: &[&str]| SwarmMessageRecord {
            id: format!("m-{seq}"),
            swarm_id: "sw-1".into(),
            seq,
            sender: sender.into(),
            mentions: mentions.iter().map(|s| s.to_string()).collect(),
            content: String::new(),
            kind: "update".into(),
            created_at: now,
        };

        // Worker's own post mentioning itself or @all must NOT re-trigger itself
        assert!(!has_queued_worker_mentions(
            &[
                make_msg(2, "backend", &["backend"]),
                make_msg(3, "BACKEND", &["all"]),
            ],
            "backend"
        ));

        // Unrelated peer mention must NOT trigger this worker
        assert!(!has_queued_worker_mentions(
            &[make_msg(2, "coordinator", &["frontend"])],
            "backend"
        ));

        // Direct mention from coordinator or peer triggers queued steer
        assert!(has_queued_worker_mentions(
            &[make_msg(2, "coordinator", &["backend"])],
            "backend"
        ));
        assert!(has_queued_worker_mentions(
            &[make_msg(2, "verifier", &["BACKEND"])],
            "backend"
        ));

        // @all broadcast from another sender triggers queued steer
        assert!(has_queued_worker_mentions(
            &[make_msg(2, "user", &["all"])],
            "backend"
        ));
    }

    #[tokio::test]
    async fn worktree_diff_merge_and_live_model_switch_end_to_end() {
        use crate::bus::EventBus;
        use crate::db::Database;
        use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
        use crate::mcp_store::McpStore;
        use crate::wiki::KnowledgeBase;
        use async_trait::async_trait;
        use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
        use tokio::sync::mpsc;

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

        let dir = std::env::temp_dir().join(format!("jarvis-swarm-wt-{}", uuid::Uuid::new_v4()));
        let repo_dir = dir.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();

        let git_ok = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo_dir)
                .args(args)
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git_ok(&["init"]);
        git_ok(&["config", "user.name", "Test User"]);
        git_ok(&["config", "user.email", "test@example.com"]);
        std::fs::write(repo_dir.join("README.md"), "hello\n").unwrap();
        git_ok(&["add", "-A"]);
        git_ok(&["commit", "-m", "Initial commit"]);

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

        let jarvis_dir = dir.join("agents").join("jarvis");
        std::fs::create_dir_all(&jarvis_dir).unwrap();
        std::fs::write(
            jarvis_dir.join("AGENT.md"),
            "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
        )
        .unwrap();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
        let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
        let harness: Arc<dyn AgentHarness> = Arc::new(NoopHarness);
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db.clone(),
            bus,
            harness,
            mcp_store,
            kb,
            agents,
        ));

        let detail = create_swarm(
            &rt,
            CreateSwarmRequest {
                title: Some("Worktree Merge Test".to_string()),
                goal: "Write a file in worktree and merge it".to_string(),
                coordinator_thread_id: None,
                working_directory: Some(repo_dir.to_string_lossy().to_string()),
                workers: Vec::new(),
                auto_start_coordinator: false,
            },
        )
        .await
        .unwrap();

        let worker = add_worker(
            &rt,
            &detail.swarm.id,
            AddSwarmWorkerRequest {
                roster_name: "coder".to_string(),
                agent_id: Some("jarvis".to_string()),
                archetype: None,
                role: Some("Coder".to_string()),
                model: Some("gpt-4.1".to_string()),
                workspace_mode: Some("worktree".to_string()),
                brief: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(worker.workspace_mode, "worktree");
        let wt_path = PathBuf::from(worker.worktree_path.as_ref().expect("worktree created"));
        assert!(wt_path.is_dir());

        // Write a new file and modify README.md inside the isolated worktree
        std::fs::write(wt_path.join("feature.txt"), "shipped by @coder\n").unwrap();
        std::fs::write(wt_path.join("README.md"), "hello\nfrom worktree\n").unwrap();

        // 1. Inspect diff before merge
        let diff = get_worker_worktree_diff(&rt, &detail.swarm.id, "coder").unwrap();
        assert!(diff.has_changes);
        assert!(diff.changed_files.iter().any(|f| f == "feature.txt"));
        assert!(diff.changed_files.iter().any(|f| f == "README.md"));
        assert!(diff.diff.contains("from worktree"));

        // Main repo should not have the worktree file yet
        assert!(!repo_dir.join("feature.txt").exists());

        // 2. Merge worktree into main repo and clean up worktree
        let merged = merge_worker_worktree(
            &rt,
            &detail.swarm.id,
            "@coder",
            MergeSwarmWorktreeRequest {
                commit_message: Some("Add feature from coder worktree".to_string()),
                cleanup_worktree: true,
            },
        )
        .await
        .unwrap();
        assert!(merged.merged, "expected merge to succeed: {:?}", merged);
        assert!(merged.commit_sha.is_some());
        assert!(merged.conflicts.is_empty());

        // File must now exist in main repo and README.md must have the new line
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("feature.txt"))
                .unwrap()
                .trim(),
            "shipped by @coder"
        );
        assert!(std::fs::read_to_string(repo_dir.join("README.md"))
            .unwrap()
            .contains("from worktree"));
        assert!(!wt_path.exists(), "worktree should be cleaned up");

        // 3. Live mid-swarm worker model switch
        let switched = set_worker_model(
            &rt,
            &detail.swarm.id,
            "coder",
            "claude-sonnet-4.5",
            Some("quota fallback"),
        )
        .await
        .unwrap();
        assert_eq!(switched.model.as_deref(), Some("claude-sonnet-4.5"));
        let worker_thread = db.get_thread(&worker.thread_id).unwrap().unwrap();
        assert_eq!(worker_thread.model.as_deref(), Some("claude-sonnet-4.5"));
        // Switching model must NOT wake the worker
        assert_eq!(switched.status, "waiting");

        let board = db.list_swarm_messages(&detail.swarm.id, None, 50).unwrap();
        assert!(board.iter().any(|m| m.content.contains("[merge] Merged @coder")));
        assert!(board
            .iter()
            .any(|m| m.content.contains("Switched @coder model to `claude-sonnet-4.5` (quota fallback)")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recoverable_worker_error_classifier_matches_transient_and_rejects_permanent() {
        // Recoverable / transient errors
        assert!(is_recoverable_worker_error("Approval request timed out after 300s"));
        assert!(is_recoverable_worker_error("HTTP 429 Too Many Requests: rate limit exceeded"));
        assert!(is_recoverable_worker_error("Connection reset by peer"));
        assert!(is_recoverable_worker_error("Upstream returned 503 Service Temporarily Unavailable"));
        assert!(is_recoverable_worker_error("unexpected EOF while reading stream"));
        assert!(is_recoverable_worker_error("Model is currently overloaded"));
        assert!(is_recoverable_worker_error("Gateway timeout (504)"));

        // Non-recoverable errors
        assert!(!is_recoverable_worker_error("Invalid JSON schema in tool call"));
        assert!(!is_recoverable_worker_error("Permission denied: /etc/shadow"));
        assert!(!is_recoverable_worker_error("Compilation failed: missing semicolon"));
        assert!(!is_recoverable_worker_error(""));
    }

    #[tokio::test]
    async fn stop_swarm_retry_worker_explicit_revival_and_startup_orphan_recovery() {
        use crate::bus::EventBus;
        use crate::db::Database;
        use crate::harness::{AgentHarness, HarnessEvent, HarnessTurnRequest, HarnessTurnResult};
        use crate::mcp_store::McpStore;
        use crate::wiki::KnowledgeBase;
        use async_trait::async_trait;
        use jarvis_core::{HarnessCapabilities, HarnessToolSummary, JarvisConfig};
        use tokio::sync::mpsc;

        struct QuickHarness;

        #[async_trait]
        impl AgentHarness for QuickHarness {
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
                    content: "[done] Resumed and completed.".to_string(),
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

        let dir = std::env::temp_dir().join(format!("jarvis-swarm-harden-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let mut cfg = JarvisConfig::default();
        cfg.daemon.db_path = dir.join("jarvis.db").to_string_lossy().to_string();
        cfg.daemon.agents_dir = dir.join("agents").to_string_lossy().to_string();
        cfg.daemon.mcp_config_path = dir.join("mcp.json").to_string_lossy().to_string();
        cfg.daemon.knowledge_dir = dir.join("knowledge").to_string_lossy().to_string();

        let jarvis_dir = dir.join("agents").join("jarvis");
        std::fs::create_dir_all(&jarvis_dir).unwrap();
        std::fs::write(
            jarvis_dir.join("AGENT.md"),
            "---\nid: jarvis\nname: Jarvis\nversion: 1.0.0\ndescription: Primary assistant\nenabled: true\ntriggers:\n  - type: manual\n---\n\n# Jarvis\n",
        )
        .unwrap();

        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let bus = Arc::new(EventBus::new(db.clone(), 3));
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        let kb = Arc::new(KnowledgeBase::open(dir.join("knowledge")).unwrap());
        let agents = jarvis_core::agent::load_agents_from_dir(&dir.join("agents")).unwrap();
        let harness: Arc<dyn AgentHarness> = Arc::new(QuickHarness);
        let rt = Arc::new(AgentRuntime::new(
            cfg,
            db.clone(),
            bus,
            harness,
            mcp_store,
            kb,
            agents,
        ));

        // Verify coordinator permission_mode inheritance
        let coord_thread = db
            .create_thread_with_options(
                "jarvis",
                "Coordinator Main",
                CreateThreadOptions {
                    harness: None,
                    working_directory: Some(dir.to_string_lossy().to_string()),
                    permission_mode: Some("allow-all".to_string()),
                    agent_mode: Some("autopilot".to_string()),
                    enabled_mcp_servers: None,
                    model: None,
                },
                None,
                &[],
            )
            .unwrap();

        let detail = create_swarm(
            &rt,
            CreateSwarmRequest {
                title: Some("Hardening Test".to_string()),
                goal: "Test stop, retry, revival, and orphan recovery".to_string(),
                coordinator_thread_id: Some(coord_thread.id.clone()),
                working_directory: Some(dir.to_string_lossy().to_string()),
                workers: Vec::new(),
                auto_start_coordinator: false,
            },
        )
        .await
        .unwrap();

        let w1 = add_worker(
            &rt,
            &detail.swarm.id,
            AddSwarmWorkerRequest {
                roster_name: "backend".to_string(),
                agent_id: Some("jarvis".to_string()),
                archetype: None,
                role: Some("Backend".to_string()),
                model: None,
                workspace_mode: Some("inherit".to_string()),
                brief: None,
            },
        )
        .await
        .unwrap();
        let w2 = add_worker(
            &rt,
            &detail.swarm.id,
            AddSwarmWorkerRequest {
                roster_name: "frontend".to_string(),
                agent_id: Some("jarvis".to_string()),
                archetype: None,
                role: Some("Frontend".to_string()),
                model: None,
                workspace_mode: Some("inherit".to_string()),
                brief: None,
            },
        )
        .await
        .unwrap();

        // Worker thread should inherit coordinator's allow-all permission mode
        let w1_thread = db.get_thread(&w1.thread_id).unwrap().unwrap();
        assert_eq!(w1_thread.permission_mode, "allow-all");

        // Simulate w1 working and w2 blocked with a pending approval
        let run1 = db
            .create_run("jarvis", &w1.thread_id, "corr-1", "swarm")
            .unwrap();
        let run2 = db
            .create_run("jarvis", &w2.thread_id, "corr-2", "swarm")
            .unwrap();
        let pending_approval = db
            .create_approval_with_id(
                "appr-test-1",
                &run2.id,
                &w2.thread_id,
                "jarvis",
                "shell",
                json!({ "cmd": "cargo test" }),
                "Run tests",
            )
            .unwrap();
        db.update_swarm_worker_state(&w1.id, Some("working"), Some(Some(&run1.id)), None, None)
            .unwrap();
        db.update_swarm_worker_state(&w2.id, Some("blocked"), Some(Some(&run2.id)), None, None)
            .unwrap();

        // 1. Atomic stop_swarm cancels workers, denies pending approvals, marks stopped, posts [stopped]
        let stopped_swarm = stop_swarm(
            &rt,
            &detail.swarm.id,
            Some("User requested abort"),
            Some("paused"),
        )
        .await
        .unwrap()
        .expect("swarm should exist");
        assert_eq!(stopped_swarm.status, "paused");
        for w in &stopped_swarm.workers {
            assert_eq!(w.status, "stopped");
            assert_eq!(w.active_run_id, None);
        }
        let approvals_after_stop = db.list_approvals(true).unwrap();
        assert!(
            approvals_after_stop.iter().all(|a| a.id != pending_approval.id),
            "pending approval on stopped worker must be denied"
        );
        let board_after_stop = db.list_swarm_messages(&detail.swarm.id, None, 50).unwrap();
        assert!(board_after_stop
            .iter()
            .any(|m| m.content.contains("[stopped]") && m.content.contains("User requested abort")));

        // 2. retry_worker resumes paused swarm back to active and wakes the worker
        let retried = retry_worker(
            &rt,
            &detail.swarm.id,
            "backend",
            Some("Pick up where you left off"),
        )
        .await
        .unwrap();
        let swarm_after_retry = db.get_swarm(&detail.swarm.id).unwrap().unwrap();
        assert_eq!(swarm_after_retry.status, "active");
        assert_ne!(retried.status, "stopped");
        assert_ne!(retried.status, "error");

        // Wait briefly for QuickHarness turn on w1 to settle
        tokio::time::sleep(Duration::from_millis(150)).await;

        // 3. @all skips stopped worker (@frontend), while explicit @frontend from user revives it
        let _ = post_board_message(&rt, &detail.swarm.id, "user", "@all status check", "user_steer")
            .await
            .unwrap();
        let w2_after_all = db.get_swarm_worker(&w2.id).unwrap().unwrap();
        assert_eq!(
            w2_after_all.status, "stopped",
            "@all must skip stopped workers"
        );

        let _ = post_board_message(
            &rt,
            &detail.swarm.id,
            "user",
            "@frontend please resume your UI task",
            "user_steer",
        )
        .await
        .unwrap();
        let w2_after_explicit = db.get_swarm_worker(&w2.id).unwrap().unwrap();
        assert_ne!(
            w2_after_explicit.status, "stopped",
            "explicit @<stopped-worker> from user must revive it"
        );

        // Wait briefly for QuickHarness turn on w2 to settle
        tokio::time::sleep(Duration::from_millis(150)).await;

        // 4. recover_orphaned_swarms_on_startup marks stale working/blocked workers as error
        db.update_swarm_worker_state(&w1.id, Some("working"), Some(Some("dead-run-1")), None, None)
            .unwrap();
        db.update_swarm_worker_state(&w2.id, Some("blocked"), Some(Some("dead-run-2")), None, None)
            .unwrap();

        recover_orphaned_swarms_on_startup(&rt);

        let w1_recovered = db.get_swarm_worker(&w1.id).unwrap().unwrap();
        let w2_recovered = db.get_swarm_worker(&w2.id).unwrap().unwrap();
        assert_eq!(w1_recovered.status, "error");
        assert_eq!(w1_recovered.active_run_id, None);
        assert!(w1_recovered
            .last_summary
            .as_deref()
            .unwrap_or("")
            .contains("Interrupted by daemon restart"));
        assert_eq!(w2_recovered.status, "error");
        assert_eq!(w2_recovered.active_run_id, None);
        assert!(w2_recovered
            .last_summary
            .as_deref()
            .unwrap_or("")
            .contains("@frontend"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
