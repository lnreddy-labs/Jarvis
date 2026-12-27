pub use jarvis_core::{builtin_archetypes, ArchetypeId};
use std::collections::BTreeSet;

/// Baseline user-interaction, continuity recall, and browser observation tools
/// included in `EffectiveCapabilitySpec.allowed_app_tools` for specialists and
/// ephemeral workers unless excluded by `permissions.denied_tools`.
pub const BASELINE_APP_TOOLS: &[&str] = &[
    "jarvis_continuity_recall",
    "jarvis_continuity_state",
    "jarvis_ask_user_choices",
    "jarvis_browser_open",
    "jarvis_browser_screenshot",
    "jarvis_show_image",
    "jarvis_browser_request_handoff",
];

/// Control-plane read & memory tools available to persistent specialists by default.
pub const READ_AND_MEMORY_APP_TOOLS: &[&str] = &[
    "jarvis_system_status",
    "jarvis_list_threads",
    "jarvis_get_thread_messages",
    "jarvis_list_agents",
    "jarvis_get_automation",
    "jarvis_list_subagents",
    "jarvis_review_traces",
    "jarvis_list_pending_gates",
    "jarvis_list_mcps",
    "jarvis_memory_search",
    "jarvis_memory_save",
    "jarvis_memory_delete",
    "jarvis_kb_overview",
    "jarvis_kb_read",
    "jarvis_kb_write",
    "jarvis_kb_ingest",
    "jarvis_kb_lint",
    "jarvis_kb_delete",
    "jarvis_kb_restore",
    "jarvis_swarm_read_board",
    "jarvis_swarm_read_worker",
    "jarvis_swarm_worktree_diff",
    "jarvis_swarm_post",
    "jarvis_list_tasks",
    "jarvis_emit_event",
    "jarvis_mission_list",
    "jarvis_mission_get",
    "jarvis_mission_add_deliverable",
    "jarvis_mission_record_deliverable",
    "jarvis_mission_link_task",
    "jarvis_workforce_list_templates",
];

/// Least-privilege app tool allowlist for ephemeral mission/swarm workers.
/// Grants shared Wiki KB maintenance tools while never granting destructive control-plane
/// mutations (`jarvis_delete_*`, `jarvis_manage_mcp`, `jarvis_manage_thread`,
/// `jarvis_upsert_automation`). Personal memory remains read-only via `ResolvedMemoryScope`.
pub fn ephemeral_worker_allowed_app_tools(archetype: ArchetypeId) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = [
        "jarvis_system_status",
        "jarvis_list_agents",
        "jarvis_list_mcps",
        "jarvis_memory_search",
        "jarvis_memory_save",
        "jarvis_kb_overview",
        "jarvis_kb_read",
        "jarvis_kb_write",
        "jarvis_kb_ingest",
        "jarvis_kb_lint",
        "jarvis_kb_delete",
        "jarvis_kb_restore",
        "jarvis_swarm_read_board",
        "jarvis_swarm_read_worker",
        "jarvis_swarm_post",
        "jarvis_mission_list",
        "jarvis_mission_get",
        "jarvis_mission_add_deliverable",
        "jarvis_mission_record_deliverable",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();

    match archetype {
        ArchetypeId::Engineer => {
            set.insert("jarvis_swarm_worktree_diff".to_string());
        }
        ArchetypeId::Sentinel => {
            set.insert("jarvis_emit_event".to_string());
        }
        ArchetypeId::Analyst => {
            set.insert("jarvis_list_tasks".to_string());
        }
        ArchetypeId::Researcher | ArchetypeId::Custom => {}
    }
    set
}
