use crate::db::Database;
use crate::mcp_store::McpStore;
use crate::policy::PolicyEvalContext;
use crate::workforce::EffectiveCapabilitySpec;
use jarvis_core::{ActionCategory, AutonomyTier, MissionBudget, MissionStatus, RiskLevel};
use serde_json::Value;
use std::collections::BTreeSet;

/// Canonicalizes known control-plane tool aliases to their authoritative policy gate name.
pub fn canonicalize_control_plane_tool_name(tool_name: &str) -> &str {
    match tool_name {
        "jarvis_workforce_activate_specialist" => "jarvis_activate_specialist",
        other => other,
    }
}

/// Returns the target specialist ID when a specialist activation call omits an explicit
/// `autonomy_tier_override` / `autonomy_tier`, allowing L4 callers (such as
/// `execution/approvals.rs`) to look up the drafted `AgentDefinition` via `rt.get_agent(...)`
/// and pass its resolved tier into `enrich_activate_specialist_args`.
pub fn activate_specialist_lookup_id<'a>(tool_name: &str, args: &'a Value) -> Option<&'a str> {
    if canonicalize_control_plane_tool_name(tool_name) != "jarvis_activate_specialist" {
        return None;
    }
    let has_explicit_tier = opt_str(args, "autonomy_tier_override")
        .or_else(|| opt_str(args, "autonomy_tier"))
        .is_some();
    if has_explicit_tier {
        return None;
    }
    opt_str(args, "id").or_else(|| opt_str(args, "specialist_id"))
}

/// Returns `args` enriched with the drafted specialist's resolved `AutonomyTier` so
/// `evaluate_control_plane_gate` enforces human approval when activating a drafted `Execute`
/// specialist even if `autonomy_tier_override` was omitted.
pub fn enrich_activate_specialist_args(
    args: &Value,
    resolved_id: &str,
    resolved_tier: AutonomyTier,
) -> Value {
    let mut enriched = args.clone();
    if resolved_tier == AutonomyTier::Execute {
        if let Some(obj) = enriched.as_object_mut() {
            obj.insert(
                "autonomy_tier".to_string(),
                Value::String("execute".to_string()),
            );
            obj.entry("id".to_string())
                .or_insert_with(|| Value::String(resolved_id.to_string()));
        }
    }
    enriched
}

/// Classification of a `jarvis_*` control-plane tool into `(ActionCategory, RiskLevel)`.
pub fn classify_app_tool(tool_name: &str, args: &Value) -> (ActionCategory, RiskLevel) {
    match canonicalize_control_plane_tool_name(tool_name) {
        // Pure read-only control-plane queries
        "jarvis_system_status"
        | "jarvis_list_threads"
        | "jarvis_get_thread_messages"
        | "jarvis_list_agents"
        | "jarvis_get_automation"
        | "jarvis_list_subagents"
        | "jarvis_review_traces"
        | "jarvis_list_pending_gates"
        | "jarvis_list_mcps"
        | "jarvis_memory_search"
        | "jarvis_continuity_recall"
        | "jarvis_continuity_state"
        | "jarvis_kb_overview"
        | "jarvis_kb_read"
        | "jarvis_kb_lint"
        | "jarvis_swarm_read_board"
        | "jarvis_swarm_read_worker"
        | "jarvis_swarm_worktree_diff"
        | "jarvis_list_tasks"
        | "jarvis_mission_list"
        | "jarvis_mission_get" => (ActionCategory::ControlPlaneRead, RiskLevel::Low),

        // Browser read/UI-only tools
        "jarvis_browser_request_handoff" | "jarvis_show_image" => {
            (ActionCategory::ControlPlaneRead, RiskLevel::Low)
        }

        // Browser navigation fetches external/local URLs -> NetworkFetch so NetworkScope::None,
        // Observe tier, and dry_run block it.
        "jarvis_browser_open" => (ActionCategory::NetworkFetch, RiskLevel::Medium),

        // Browser screenshot: read-only when save_path is absent, WorkspaceWrite when saving locally
        // (callers with a working_directory should prefer `classify_app_tool_with_workspace` so
        // out-of-workspace `save_path` escalates to `HostWrite` / `RiskLevel::High`).
        "jarvis_browser_screenshot" => {
            if opt_str(args, "save_path").is_none() {
                (ActionCategory::ControlPlaneRead, RiskLevel::Low)
            } else {
                (ActionCategory::WorkspaceWrite, RiskLevel::Low)
            }
        }

        // Destructive deletions
        "jarvis_delete_mcp" | "jarvis_delete_thread" | "jarvis_delete_automation" => {
            (ActionCategory::ControlPlaneDestructive, RiskLevel::Critical)
        }
        "jarvis_kb_delete" => {
            let path = opt_str(args, "path").unwrap_or("");
            if crate::workforce::is_personal_wiki_path(path)
                || crate::workforce::is_raw_kb_path(path)
            {
                (ActionCategory::ControlPlaneDestructive, RiskLevel::Critical)
            } else {
                // Shared Wiki deletion moves pages to `.trash/` (recoverable)
                (ActionCategory::WikiWrite, RiskLevel::Medium)
            }
        }
        "jarvis_kb_restore" => {
            if opt_str(args, "trash_id").is_none() && opt_str(args, "path").is_none() {
                (ActionCategory::ControlPlaneRead, RiskLevel::Low)
            } else {
                (ActionCategory::WikiWrite, RiskLevel::Low)
            }
        }

        // Memory / Wiki / Playbook writes
        "jarvis_memory_save"
        | "jarvis_memory_delete"
        | "jarvis_continuity_remember"
        | "jarvis_continuity_close_loop" => (ActionCategory::MemoryWrite, RiskLevel::Low),
        "jarvis_kb_write" => {
            let path = opt_str(args, "path").unwrap_or("");
            if crate::workforce::normalize_wiki_path(path)
                .is_some_and(|p| p.to_ascii_lowercase().starts_with("wiki/playbooks/"))
            {
                (ActionCategory::PlaybookWrite, RiskLevel::Low)
            } else {
                (ActionCategory::WikiWrite, RiskLevel::Low)
            }
        }
        "jarvis_kb_ingest" => (ActionCategory::WikiWrite, RiskLevel::Low),

        // External notifications
        "jarvis_send_teams_notification" | "teams_post_message" => {
            (ActionCategory::ExternalNotify, RiskLevel::Medium)
        }

        // Worktree merges
        "jarvis_swarm_merge_worktree" => (ActionCategory::WorktreeMerge, RiskLevel::High),

        // Control-plane mutations
        "jarvis_manage_mcp"
        | "jarvis_manage_thread"
        | "jarvis_activate_specialist"
        | "jarvis_upsert_automation"
        | "jarvis_mission_resume"
        | "jarvis_mission_create" => (ActionCategory::ControlPlaneMutate, RiskLevel::High),

        _ => (ActionCategory::ControlPlaneMutate, RiskLevel::Medium),
    }
}

/// Returns `true` when `raw_path` resolves outside `working_directory` (or is malformed / escapes
/// via `..` or symlinks). Fails closed (`true`) when safety cannot be proven.
pub fn is_path_outside_workspace(raw_path: &str, working_directory: &std::path::Path) -> bool {
    use std::path::{Component, PathBuf};

    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return true;
    }

    let root = normalize_workspace_root(working_directory);
    let target = PathBuf::from(trimmed);
    let mut cur = if target.is_absolute() {
        PathBuf::new()
    } else {
        root.clone()
    };

    for comp in target.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        match std::fs::canonicalize(&cur) {
                            Ok(c) => cur = c,
                            Err(_) => return true,
                        }
                    } else if let Ok(c) = std::fs::canonicalize(&cur) {
                        cur = c;
                    }
                }
                cur.pop();
            }
            Component::Normal(part) => {
                cur.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        match std::fs::canonicalize(&cur) {
                            Ok(c) => cur = c,
                            Err(_) => return true,
                        }
                    } else if let Ok(c) = std::fs::canonicalize(&cur) {
                        cur = c;
                    }
                }
            }
        }
    }

    !cur.starts_with(&root)
}

fn normalize_workspace_root(working_directory: &std::path::Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};

    if let Ok(canon) = std::fs::canonicalize(working_directory) {
        return canon;
    }
    let mut out = PathBuf::new();
    for comp in working_directory.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// Returns `true` when `raw_path` (resolved relative to `base_dir` if non-absolute) resolves
/// to `target_dir` or any path beneath `target_dir`, following symlinks and collapsing `..`.
pub fn is_path_inside_dir(
    raw_path: &str,
    target_dir: &std::path::Path,
    base_dir: Option<&std::path::Path>,
) -> bool {
    use std::path::{Component, PathBuf};

    let trimmed = raw_path.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() || trimmed.contains('\0') {
        return false;
    }

    let root = normalize_workspace_root(target_dir);
    let normalized_input = trimmed.replace('\\', "/");
    let candidate = PathBuf::from(&normalized_input);
    let mut cur = if candidate.is_absolute()
        || (normalized_input.len() >= 2
            && normalized_input.as_bytes()[0].is_ascii_alphabetic()
            && normalized_input.as_bytes()[1] == b':')
    {
        PathBuf::new()
    } else if let Some(base) = base_dir {
        normalize_workspace_root(base)
    } else if let Ok(cwd) = std::env::current_dir() {
        normalize_workspace_root(&cwd)
    } else {
        PathBuf::new()
    };

    for comp in candidate.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if let Ok(c) = std::fs::canonicalize(&cur) {
                    cur = c;
                }
                cur.pop();
            }
            Component::Normal(part) => {
                cur.push(part);
                if let Ok(c) = std::fs::canonicalize(&cur) {
                    cur = c;
                }
            }
        }
    }

    if cur.starts_with(&root) {
        return true;
    }

    let norm_cur = cur
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let norm_root = root
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    !norm_root.is_empty()
        && (norm_cur == norm_root || norm_cur.starts_with(&format!("{norm_root}/")))
}

fn contains_path_token(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    let bytes = haystack_lower.as_bytes();
    let mut search_from = 0;
    while let Some(rel_idx) = haystack_lower[search_from..].find(needle_lower) {
        let start = search_from + rel_idx;
        let end = start + needle_lower.len();
        let before_ok = start == 0
            || matches!(
                bytes[start - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'/' | b'=' | b':' | b'(' | b';' | b'>'
            );
        let after_ok = end == bytes.len()
            || matches!(
                bytes[end],
                b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'/' | b')' | b';' | b'&' | b'|'
            );
        if before_ok && after_ok {
            return true;
        }
        search_from = start + 1;
    }
    false
}

/// Returns `true` when a shell command appears to target `target_dir` directly (either because
/// `base_dir` itself is inside `target_dir`, or because the command text references the canonical
/// or relative path to `target_dir`).
pub fn shell_command_targets_dir(
    command: &str,
    target_dir: &std::path::Path,
    base_dir: Option<&std::path::Path>,
) -> bool {
    let root = normalize_workspace_root(target_dir);
    if let Some(base) = base_dir {
        let norm_base = normalize_workspace_root(base);
        if norm_base.starts_with(&root) {
            return true;
        }
    }

    let cmd_norm = command.replace('\\', "/").to_ascii_lowercase();
    let root_norm = root
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let root_clean = root_norm.strip_prefix("//?/").unwrap_or(&root_norm);
    if !root_clean.is_empty() && cmd_norm.contains(root_clean) {
        return true;
    }

    let raw_norm = target_dir
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if !raw_norm.is_empty() && raw_norm != root_clean && contains_path_token(&cmd_norm, &raw_norm) {
        return true;
    }

    if let Some(base) = base_dir {
        let norm_base = normalize_workspace_root(base);
        if let Ok(rel) = root.strip_prefix(&norm_base) {
            let rel_norm = rel
                .to_string_lossy()
                .replace('\\', "/")
                .trim_matches('/')
                .to_ascii_lowercase();
            if !rel_norm.is_empty() && contains_path_token(&cmd_norm, &rel_norm) {
                return true;
            }
        }
    }

    false
}

/// Workspace-aware classification of a `jarvis_*` control-plane tool into
/// `(ActionCategory, RiskLevel, outside_workspace)`.
pub fn classify_app_tool_with_workspace(
    tool_name: &str,
    args: &Value,
    working_directory: &std::path::Path,
) -> (ActionCategory, RiskLevel, bool) {
    if canonicalize_control_plane_tool_name(tool_name) == "jarvis_browser_screenshot" {
        if let Some(save_path) = opt_str(args, "save_path") {
            if is_path_outside_workspace(save_path, working_directory) {
                return (ActionCategory::HostWrite, RiskLevel::High, true);
            }
            return (ActionCategory::WorkspaceWrite, RiskLevel::Low, false);
        }
        return (ActionCategory::ControlPlaneRead, RiskLevel::Low, false);
    }
    let (cat, risk) = classify_app_tool(tool_name, args);
    (cat, risk, false)
}

/// Classification of a Copilot SDK `HarnessEvent::PermissionRequest` into `(ActionCategory, RiskLevel)`.
pub fn classify_harness_permission(
    kind: &str,
    tool_name: &str,
    outside_workspace: bool,
) -> (ActionCategory, RiskLevel) {
    match kind.trim().to_ascii_lowercase().as_str() {
        "read" => (ActionCategory::Read, RiskLevel::Low),
        "write" => {
            if outside_workspace {
                (ActionCategory::HostWrite, RiskLevel::High)
            } else {
                (ActionCategory::WorkspaceWrite, RiskLevel::Medium)
            }
        }
        "shell" => (ActionCategory::ShellExec, RiskLevel::High),
        "url" => (ActionCategory::NetworkFetch, RiskLevel::Medium),
        "mcp" => {
            let lower = tool_name.to_ascii_lowercase();
            let looks_read = lower.contains("list")
                || lower.contains("get")
                || lower.contains("read")
                || lower.contains("search")
                || lower.contains("fetch")
                || lower.contains("query")
                || lower.contains("screenshot")
                || lower.contains("check_page");
            if looks_read {
                (ActionCategory::McpRead, RiskLevel::Low)
            } else {
                (ActionCategory::McpWrite, RiskLevel::High)
            }
        }
        _ => (ActionCategory::ControlPlaneMutate, RiskLevel::Medium),
    }
}

/// Hard-gated control-plane invariants migrated from `app_tools.rs::app_tool_approval_reason`
/// PLUS Phase 2 Mission anti-self-escalation checks (`jarvis_mission_create` / `jarvis_mission_resume`)
/// and Phase 1 specialist activation / worktree merge checks.
///
/// Returns `Some((reason, risk, category))` when explicit human approval is required regardless of
/// `manual` / `assisted` / `allow-all` or `Execute` tier.
pub(super) fn evaluate_control_plane_gate(
    db: &Database,
    mcp_store: &McpStore,
    subject: &EffectiveCapabilitySpec,
    ctx: &PolicyEvalContext,
    tool_name: &str,
    args: &Value,
) -> Option<(String, RiskLevel, ActionCategory)> {
    match tool_name {
        "jarvis_delete_mcp" => {
            let name = opt_str(args, "name").unwrap_or("<unknown>");
            Some((
                format!("Permanently delete MCP server `{name}` from mcp.json"),
                RiskLevel::Critical,
                ActionCategory::ControlPlaneDestructive,
            ))
        }
        "jarvis_delete_thread" => {
            let tid = opt_str(args, "thread_id").unwrap_or("<unknown>");
            Some((
                format!("Permanently delete thread `{tid}`"),
                RiskLevel::Critical,
                ActionCategory::ControlPlaneDestructive,
            ))
        }
        "jarvis_delete_automation" => {
            let id = opt_str(args, "id").unwrap_or("<unknown>");
            Some((
                format!("Permanently delete automation `{id}`"),
                RiskLevel::Critical,
                ActionCategory::ControlPlaneDestructive,
            ))
        }
        "jarvis_kb_delete" => {
            let path = opt_str(args, "path").unwrap_or("<unknown>");
            if crate::workforce::is_personal_wiki_path(path)
                || crate::workforce::is_raw_kb_path(path)
            {
                Some((
                    format!("Move protected Knowledge Base page `{path}` to trash"),
                    RiskLevel::Critical,
                    ActionCategory::ControlPlaneDestructive,
                ))
            } else {
                // Shared Wiki deletions move pages to `.trash/` and are recoverable via restore
                None
            }
        }
        "jarvis_send_teams_notification" | "teams_post_message" => {
            let auto_approved = subject.permissions.auto_approve_tools.iter().any(|t| {
                t == "jarvis_send_teams_notification" || t == "teams_post_message"
            });
            let force_require = subject.permissions.require_approval_tools.iter().any(|t| {
                t == "jarvis_send_teams_notification" || t == "teams_post_message"
            });
            if auto_approved && !force_require {
                None
            } else {
                let title = opt_str(args, "title").unwrap_or("Jarvis Notification");
                let preview = opt_str(args, "summary")
                    .map(|s| truncate_str(s, 90))
                    .unwrap_or_default();
                let reason = if preview.is_empty() {
                    format!("Send Microsoft Teams notification `{title}`")
                } else {
                    format!("Send Microsoft Teams notification `{title}`: {preview}")
                };
                Some((reason, RiskLevel::Medium, ActionCategory::ExternalNotify))
            }
        }
        "jarvis_manage_mcp" => {
            let action = opt_str(args, "action").unwrap_or("");
            let name = opt_str(args, "name").unwrap_or("<unknown>");
            let apply_thread = opt_bool(args, "apply_to_current_thread").unwrap_or(false);
            let thread_suffix = if apply_thread {
                " and update current thread"
            } else {
                ""
            };
            match action {
                "toggle" => {
                    let verb = match opt_bool(args, "enabled") {
                        Some(true) => "Enable",
                        Some(false) => "Disable",
                        None => "Toggle",
                    };
                    Some((
                        format!("{verb} MCP server `{name}`{thread_suffix}"),
                        RiskLevel::High,
                        ActionCategory::ControlPlaneMutate,
                    ))
                }
                "add" => Some((
                    format!("Add MCP server `{name}` to mcp.json{thread_suffix}"),
                    RiskLevel::High,
                    ActionCategory::ControlPlaneMutate,
                )),
                "update" => Some((
                    format!("Update MCP server `{name}` configuration{thread_suffix}"),
                    RiskLevel::High,
                    ActionCategory::ControlPlaneMutate,
                )),
                "check" => {
                    let srv = mcp_store.get(name)?;
                    let attached_to_thread = db
                        .get_thread(&ctx.thread_id)
                        .ok()
                        .flatten()
                        .map(|t| t.enabled_mcp_servers.iter().any(|m| m == name))
                        .unwrap_or(false);
                    if !srv.enabled || !attached_to_thread {
                        Some((
                            format!("Live-probe disabled or unattached MCP server `{name}`"),
                            RiskLevel::High,
                            ActionCategory::ControlPlaneMutate,
                        ))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        "jarvis_manage_thread" => {
            let action = opt_str(args, "action").unwrap_or("");
            let mut reasons: Vec<String> = Vec::new();
            match action {
                "update" => {
                    let thread_id = opt_str(args, "thread_id").unwrap_or(&ctx.thread_id);
                    let existing = db.get_thread(thread_id).ok().flatten();
                    if let Some(requested_mcps) = opt_string_vec(args, "enabled_mcp_servers") {
                        let requested_set: BTreeSet<String> = requested_mcps.into_iter().collect();
                        let current_set: BTreeSet<String> = existing
                            .as_ref()
                            .map(|t| t.enabled_mcp_servers.iter().cloned().collect())
                            .unwrap_or_default();
                        if requested_set != current_set {
                            let added: Vec<String> =
                                requested_set.difference(&current_set).cloned().collect();
                            let removed: Vec<String> =
                                current_set.difference(&requested_set).cloned().collect();
                            if !added.is_empty() && !removed.is_empty() {
                                reasons.push(format!(
                                    "change MCP servers on thread `{thread_id}` (+[{}], -[{}])",
                                    added.join(", "),
                                    removed.join(", ")
                                ));
                            } else if !added.is_empty() {
                                reasons.push(format!(
                                    "attach MCP server(s) [{}] to thread `{thread_id}`",
                                    added.join(", ")
                                ));
                            } else if !removed.is_empty() {
                                reasons.push(format!(
                                    "detach MCP server(s) [{}] from thread `{thread_id}`",
                                    removed.join(", ")
                                ));
                            }
                        }
                    }
                    if let Some(raw_pm) = opt_str(args, "permission_mode") {
                        let new_pm = normalize_pm(raw_pm);
                        let old_pm = existing
                            .as_ref()
                            .map(|t| t.permission_mode.as_str())
                            .unwrap_or("unknown");
                        if new_pm != old_pm {
                            reasons.push(format!(
                                "change thread `{thread_id}` permission mode from `{old_pm}` to `{new_pm}`"
                            ));
                        }
                    }
                    if !reasons.is_empty() {
                        Some((
                            format!("Modify thread settings: {}", reasons.join("; ")),
                            RiskLevel::High,
                            ActionCategory::ControlPlaneMutate,
                        ))
                    } else {
                        None
                    }
                }
                "create" => {
                    if opt_str(args, "permission_mode").map(normalize_pm).as_deref()
                        == Some("allow-all")
                    {
                        reasons.push("permission mode `allow-all`".to_string());
                    }
                    if let Some(requested_mcps) = opt_string_vec(args, "enabled_mcp_servers") {
                        let disabled_req: Vec<String> = requested_mcps
                            .into_iter()
                            .filter(|name| mcp_store.get(name).map(|s| !s.enabled).unwrap_or(false))
                            .collect();
                        if !disabled_req.is_empty() {
                            reasons.push(format!(
                                "disabled MCP server(s) [{}]",
                                disabled_req.join(", ")
                            ));
                        }
                    }
                    if !reasons.is_empty() {
                        Some((
                            format!(
                                "Create thread with elevated settings: {}",
                                reasons.join("; ")
                            ),
                            RiskLevel::High,
                            ActionCategory::ControlPlaneMutate,
                        ))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        "jarvis_swarm_merge_worktree" => {
            let auto_approved = subject
                .permissions
                .auto_approve_tools
                .iter()
                .any(|t| t == "jarvis_swarm_merge_worktree");
            if subject.autonomy_tier == AutonomyTier::Execute && auto_approved {
                None
            } else {
                let worker = opt_str(args, "worker_id")
                    .or_else(|| opt_str(args, "roster_name"))
                    .unwrap_or("<worker>");
                Some((
                    format!("Merge git worktree changes from worker `{worker}` into main workspace"),
                    RiskLevel::High,
                    ActionCategory::WorktreeMerge,
                ))
            }
        }
        "jarvis_activate_specialist" | "jarvis_workforce_activate_specialist" => {
            let tier_str = opt_str(args, "autonomy_tier_override")
                .or_else(|| opt_str(args, "autonomy_tier"))
                .unwrap_or("");
            if tier_str.eq_ignore_ascii_case("execute") {
                let id = opt_str(args, "id")
                    .or_else(|| opt_str(args, "specialist_id"))
                    .unwrap_or("<specialist>");
                Some((
                    format!("Activate specialist `{id}` with autonomous `execute` tier"),
                    RiskLevel::High,
                    ActionCategory::ControlPlaneMutate,
                ))
            } else {
                None
            }
        }
        "jarvis_upsert_automation" => {
            let mut reasons = Vec::new();
            if let Some(raw_pm) = opt_str(args, "permission_mode") {
                if normalize_pm(raw_pm) == "allow-all" {
                    reasons.push("permission mode `allow-all`".to_string());
                }
            }
            if let Some(raw_tier) = opt_str(args, "autonomy_tier") {
                if AutonomyTier::from_db(raw_tier) == AutonomyTier::Execute {
                    reasons.push("elevated autonomy tier `execute`".to_string());
                }
            }
            let is_draft = opt_bool(args, "draft").unwrap_or(false);
            let is_archived = opt_bool(args, "archived").unwrap_or(false);
            let enabled = opt_bool(args, "enabled").unwrap_or(true) && !is_archived && !is_draft;
            if enabled {
                if let Some(triggers_val) = args.get("triggers").filter(|v| !v.is_null()) {
                    match triggers_val.as_array() {
                        Some(arr) => {
                            let mut bg_types: Vec<String> = Vec::new();
                            let mut malformed = false;
                            for item in arr {
                                match item
                                    .get("type")
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    Some(t) if t.eq_ignore_ascii_case("manual") => {}
                                    Some(t) => {
                                        let norm = t.to_ascii_lowercase();
                                        if !bg_types.contains(&norm) {
                                            bg_types.push(norm);
                                        }
                                    }
                                    None => {
                                        malformed = true;
                                    }
                                }
                            }
                            if malformed {
                                reasons.push("malformed triggers payload".to_string());
                            } else if !bg_types.is_empty() {
                                reasons.push(format!(
                                    "enabled background trigger(s) [{}]",
                                    bg_types.join(", ")
                                ));
                            }
                        }
                        None => {
                            reasons.push("malformed triggers payload".to_string());
                        }
                    }
                }
            }
            if !is_draft {
                if let Some(mcps) = opt_string_vec(args, "mcp_servers") {
                    if !mcps.is_empty() {
                        reasons.push(format!("attach MCP server(s) [{}]", mcps.join(", ")));
                    }
                }
            }
            if reasons.is_empty() {
                None
            } else {
                let label = opt_str(args, "id")
                    .or_else(|| opt_str(args, "name"))
                    .unwrap_or("<automation>");
                Some((
                    format!(
                        "Upsert automation `{label}` with elevated settings: {}",
                        reasons.join("; ")
                    ),
                    RiskLevel::High,
                    ActionCategory::ControlPlaneMutate,
                ))
            }
        }
        // Phase 2 Anti-Self-Escalation: block agents from silently creating a Mission with a
        // budget exceeding `guardrails.default_mission_budget` or elevating autonomy to `execute`.
        "jarvis_mission_create" => {
            let mut reasons = Vec::new();
            if ctx.budgets_enabled {
                let explicit_budget_val = args.get("budget").filter(|v| !v.is_null());
                let profile_val = args.get("budget_profile").filter(|v| !v.is_null());

                if let Some(budget_val) = explicit_budget_val {
                    match serde_json::from_value::<MissionBudget>(budget_val.clone()) {
                        Ok(mut req_budget) => {
                            let mut profile_valid = true;
                            if let Some(p_val) = profile_val {
                                match p_val
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    Some(profile) => match MissionBudget::preset(profile) {
                                        Some(preset) => {
                                            req_budget = preset.merge_overrides(&req_budget);
                                        }
                                        None => {
                                            profile_valid = false;
                                            reasons.push(format!(
                                                "malformed budget payload (unknown budget_profile `{profile}`)"
                                            ));
                                        }
                                    },
                                    None => {
                                        profile_valid = false;
                                        reasons.push("malformed budget payload".to_string());
                                    }
                                }
                            } else if let Some(ref profile) = req_budget.profile {
                                match MissionBudget::preset(profile) {
                                    Some(preset) => {
                                        req_budget = preset.merge_overrides(&req_budget);
                                    }
                                    None => {
                                        profile_valid = false;
                                        reasons.push(format!(
                                            "malformed budget payload (unknown budget profile `{profile}`)"
                                        ));
                                    }
                                }
                            }
                            if profile_valid {
                                let exceeded = budget_exceeds_baseline(
                                    &req_budget,
                                    &ctx.default_mission_budget,
                                );
                                if !exceeded.is_empty() {
                                    reasons.push(format!(
                                        "requested budget exceeds default limits ({})",
                                        exceeded.join(", ")
                                    ));
                                }
                            }
                        }
                        Err(_) => {
                            reasons.push("malformed budget payload".to_string());
                        }
                    }
                } else if let Some(p_val) = profile_val {
                    match p_val
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(profile) => match MissionBudget::preset(profile) {
                            Some(preset) => {
                                let exceeded = budget_exceeds_baseline(
                                    &preset,
                                    &ctx.default_mission_budget,
                                );
                                if !exceeded.is_empty() {
                                    reasons.push(format!(
                                        "requested budget profile `{profile}` exceeds default limits ({})",
                                        exceeded.join(", ")
                                    ));
                                }
                            }
                            None => {
                                reasons.push(format!(
                                    "malformed budget payload (unknown budget_profile `{profile}`)"
                                ));
                            }
                        },
                        None => {
                            reasons.push("malformed budget payload".to_string());
                        }
                    }
                }
            }
            if let Some(tier_raw) = opt_str(args, "autonomy_tier") {
                if AutonomyTier::from_db(tier_raw) == AutonomyTier::Execute {
                    reasons.push("elevated autonomy tier `execute`".to_string());
                }
            }
            if reasons.is_empty() {
                None
            } else {
                let goal_preview = opt_str(args, "goal")
                    .map(|g| truncate_str(g, 80))
                    .unwrap_or_default();
                Some((
                    format!(
                        "Create Mission `{goal_preview}` with elevated bounds: {}",
                        reasons.join("; ")
                    ),
                    RiskLevel::High,
                    ActionCategory::ControlPlaneMutate,
                ))
            }
        }
        // Phase 2 Anti-Self-Escalation: agents may NEVER silently unpause `paused_budget` or raise
        // any budget cap via `jarvis_mission_resume`.
        "jarvis_mission_resume" => {
            if !ctx.budgets_enabled {
                return None;
            }
            let mission_id = opt_str(args, "mission_id")
                .or_else(|| opt_str(args, "id"))
                .unwrap_or("<mission>");
            let existing = db.get_mission(mission_id).ok().flatten();
            let is_paused_budget = existing
                .as_ref()
                .is_some_and(|m| m.status == MissionStatus::PausedBudget);
            let has_budget_override = args.get("budget_override").is_some_and(|v| !v.is_null());

            let raises_budget = if let (Some(m), Some(ov_val)) =
                (existing.as_ref(), args.get("budget_override"))
            {
                serde_json::from_value::<MissionBudget>(ov_val.clone())
                    .map(|ov| !budget_exceeds_baseline(&ov, &m.budget).is_empty())
                    .unwrap_or(true)
            } else {
                has_budget_override
            };

            if is_paused_budget || raises_budget {
                Some((
                    format!(
                        "Resume budget-paused mission `{mission_id}` / raise mission budget override"
                    ),
                    RiskLevel::High,
                    ActionCategory::ControlPlaneMutate,
                ))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Returns a list of dimension labels where `requested` is strictly more permissive than `baseline`
/// (either numerically higher, or `None` [unbounded] when `baseline` had a finite cap).
pub fn budget_exceeds_baseline(
    requested: &MissionBudget,
    baseline: &MissionBudget,
) -> Vec<String> {
    let mut exceeded = Vec::new();
    if let Some(base) = baseline.max_tokens {
        match requested.max_tokens {
            None => exceeded.push(format!("max_tokens: unlimited > {base}")),
            Some(v) if v > base => exceeded.push(format!("max_tokens: {v} > {base}")),
            _ => {}
        }
    }
    if let Some(base) = baseline.max_tool_calls {
        match requested.max_tool_calls {
            None => exceeded.push(format!("max_tool_calls: unlimited > {base}")),
            Some(v) if v > base => exceeded.push(format!("max_tool_calls: {v} > {base}")),
            _ => {}
        }
    }
    if let Some(base) = baseline.max_wall_clock_secs {
        match requested.max_wall_clock_secs {
            None => exceeded.push(format!("max_wall_clock_secs: unlimited > {base}s")),
            Some(v) if v > base => exceeded.push(format!("max_wall_clock_secs: {v}s > {base}s")),
            _ => {}
        }
    }
    if let Some(base) = baseline.max_workers {
        match requested.max_workers {
            None => exceeded.push(format!("max_workers: unlimited > {base}")),
            Some(v) if v > base => exceeded.push(format!("max_workers: {v} > {base}")),
            _ => {}
        }
    }
    if let Some(base) = baseline.max_ai_credits {
        match requested.max_ai_credits {
            None => exceeded.push(format!("max_ai_credits: unlimited > {base:.2}")),
            Some(v) if v > base => exceeded.push(format!("max_ai_credits: {v:.2} > {base:.2}")),
            _ => {}
        }
    }
    if let Some(base) = baseline.max_premium_requests {
        match requested.max_premium_requests {
            None => exceeded.push(format!("max_premium_requests: unlimited > {base:.2}")),
            Some(v) if v > base => {
                exceeded.push(format!("max_premium_requests: {v:.2} > {base:.2}"))
            }
            _ => {}
        }
    }
    exceeded
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(|v| v.as_bool())
}

fn opt_string_vec(args: &Value, key: &str) -> Option<Vec<String>> {
    let arr = args.get(key)?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

fn normalize_pm(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "allow-all" | "allow_all" | "autopilot" | "auto" => "allow-all".to_string(),
        "assisted" => "assisted".to_string(),
        _ => "manual".to_string(),
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}
