pub mod archetypes;
pub mod builder;
pub mod registry;
pub mod spec;

#[allow(unused_imports)]
pub use archetypes::{
    builtin_archetype, builtin_archetypes, ephemeral_worker_allowed_app_tools, BASELINE_APP_TOOLS,
    READ_AND_MEMORY_APP_TOOLS,
};
#[allow(unused_imports)]
pub use builder::{
    activate_specialist, canonicalize_specialist_id, check_anti_sprawl, draft_specialist,
    record_dry_run_outcome, DraftSpecialistResult, SprawlCheckOutcome,
};
pub use registry::{
    archive_automation_on_disk, build_automation_record, list_agent_summaries, reload_agents_map,
};
#[allow(unused_imports)]
pub use spec::{
    resolve_for_agent, resolve_for_ephemeral_worker, EffectiveCapabilitySpec, ResolvedMemoryScope,
    WorkerOrigin,
};

#[cfg(test)]
mod tests {
    use super::*;
    use jarvis_core::{
        ActivateSpecialistRequest, AgentDefinition, AgentFrontmatter, AgentPermissions,
        ArchetypeId, AutonomyTier, DraftSpecialistRequest, ExecutionMode, FilesystemScope,
        MissionBudget, NetworkScope, TriggerSpec,
    };
    use std::fs;
    use std::path::PathBuf;

    fn make_agent(id: &str, tier: AutonomyTier, fs_scope: FilesystemScope) -> AgentDefinition {
        AgentDefinition {
            meta: AgentFrontmatter {
                id: id.to_string(),
                name: id.to_string(),
                version: "1.0.0".to_string(),
                description: format!("Agent {id}"),
                enabled: true,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: None,
                max_steps: 8,
                triggers: vec![TriggerSpec::Manual],
                mcp_servers: vec!["github".to_string(), "fetch".to_string()],
                tools: vec![],
                permissions: AgentPermissions {
                    filesystem: fs_scope,
                    network: NetworkScope::Restricted,
                    execution: ExecutionMode::SandboxOnly,
                    auto_approve_tools: vec![],
                    require_approval_tools: vec![],
                    denied_tools: vec![],
                },
                archived: false,
                archived_at: None,
                archetype: Some(ArchetypeId::Engineer),
                autonomy_tier: Some(tier),
                default_budget: None,
                memory_scope: None,
                tags: vec![],
                draft: false,
                last_dry_run_at: None,
                last_dry_run_passed: None,
                personality: None,
                voice: None,
            },
            instructions: "Test instructions".to_string(),
            source_path: PathBuf::from(format!("agents/{id}/AGENT.md")),
        }
    }

    #[test]
    fn ephemeral_worker_spec_monotonically_narrows_and_never_falls_back_to_jarvis() {
        let jarvis = make_agent("jarvis", AutonomyTier::Execute, FilesystemScope::FullAccess);
        let workdir = PathBuf::from("C:/workspace");

        // Passing `jarvis` as base_specialist MUST NOT grant jarvis's Execute tier or full app tools
        let spec_from_jarvis = resolve_for_ephemeral_worker(
            "m-1",
            "w-1",
            "scout",
            Some(&jarvis),
            Some(ArchetypeId::Researcher),
            AutonomyTier::Execute,
            None,
            &["github".to_string()],
            &["github".to_string(), "fetch".to_string()],
            workdir.clone(),
            false,
            MissionBudget::quick(),
            true,
            false,
        );
        assert!(spec_from_jarvis.is_ephemeral_worker());
        assert_eq!(spec_from_jarvis.autonomy_tier, AutonomyTier::Observe);
        assert_eq!(spec_from_jarvis.permissions.filesystem, FilesystemScope::ReadOnly);
        assert_eq!(spec_from_jarvis.allowed_mcp_servers, vec!["github".to_string()]);
        assert!(!spec_from_jarvis.allowed_app_tools.contains("*"));
        assert!(!spec_from_jarvis.memory_scope.can_write_wiki_path("wiki/projects/x.md"));
        assert!(!spec_from_jarvis.memory_scope.playbook_writable);
        assert!(spec_from_jarvis.memory_scope.can_write_kv_scope("mission:m-1"));
        assert!(!spec_from_jarvis.memory_scope.can_write_kv_scope("global"));

        // Narrowing against parent_mission_tier clamps specialist down from Execute -> Recommend
        let eng = make_agent("repo-eng", AutonomyTier::Execute, FilesystemScope::IsolatedWrite);
        let narrowed = resolve_for_ephemeral_worker(
            "m-2",
            "w-2",
            "coder",
            Some(&eng),
            None,
            AutonomyTier::Recommend,
            Some(AutonomyTier::Execute), // override tries to escalate -> must be clamped!
            &["github".to_string(), "fetch".to_string()],
            &["fetch".to_string()],
            workdir,
            true,
            MissionBudget::standard(),
            true,
            false,
        );
        assert_eq!(narrowed.autonomy_tier, AutonomyTier::Recommend);
        assert_eq!(narrowed.allowed_mcp_servers, vec!["fetch".to_string()]);
    }

    #[test]
    fn guided_specialist_draft_dry_run_activate_and_anti_sprawl() {
        let dir = std::env::temp_dir().join(format!("jarvis-workforce-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        // 1. Canonical slug strips timestamp/version suffixes
        assert_eq!(
            canonicalize_specialist_id("Brush Teeth Reminder 20261222"),
            "brush-teeth-reminder"
        );
        assert_eq!(
            canonicalize_specialist_id("vuln-triage-2026-12-22-v2"),
            "vuln-triage"
        );

        // 2. Archetype default autonomy tiers: researcher/sentinel -> Observe, engineer -> Recommend
        let sentinel_draft = draft_specialist(
            &dir,
            &DraftSpecialistRequest {
                id: Some("ci-sentinel".to_string()),
                name: "CI Sentinel".to_string(),
                description: "Watches build failures".to_string(),
                instructions: "Inspect failing CI pipelines and report root causes.".to_string(),
                archetype: Some(ArchetypeId::Sentinel),
                autonomy_tier: None,
                default_budget: None,
                triggers: vec![TriggerSpec::Manual],
                mcp_servers: vec![],
                tools: vec![],
                permissions: None,
                memory_scope: None,
                model: None,
                working_directory: None,
                tags: vec!["ci".to_string()],
                overwrite_existing: false,
                allow_one_time_specialist: false,
            },
            &[],
            &[],
        )
        .expect("draft sentinel");
        assert!(sentinel_draft.agent.meta.draft);
        assert!(!sentinel_draft.agent.meta.enabled);
        assert_eq!(
            sentinel_draft.agent.meta.autonomy_tier,
            Some(AutonomyTier::Observe)
        );

        let eng_draft = draft_specialist(
            &dir,
            &DraftSpecialistRequest {
                id: Some("pr-fixer".to_string()),
                name: "PR Fixer".to_string(),
                description: "Fixes lint and tests".to_string(),
                instructions: "Run tests and propose fixes.".to_string(),
                archetype: Some(ArchetypeId::Engineer),
                autonomy_tier: None,
                default_budget: None,
                triggers: vec![TriggerSpec::Manual],
                mcp_servers: vec![],
                tools: vec![],
                permissions: None,
                memory_scope: None,
                model: None,
                working_directory: None,
                tags: vec![],
                overwrite_existing: false,
                allow_one_time_specialist: false,
            },
            &[sentinel_draft.agent.clone()],
            &[],
        )
        .expect("draft engineer");
        assert_eq!(
            eng_draft.agent.meta.autonomy_tier,
            Some(AutonomyTier::Recommend)
        );

        // 3. Dry-run outcome persistence + activation
        let after_dry = record_dry_run_outcome(&dir, "ci-sentinel", true).expect("record dry run");
        assert_eq!(after_dry.meta.last_dry_run_passed, Some(true));
        assert!(after_dry.meta.last_dry_run_at.is_some());

        let activated = activate_specialist(
            &dir,
            "ci-sentinel",
            &ActivateSpecialistRequest {
                enable_triggers: true,
                autonomy_tier_override: Some(AutonomyTier::Recommend),
                note: Some("Verified via dry run".to_string()),
            },
        )
        .expect("activate specialist");
        assert!(!activated.meta.draft);
        assert!(activated.meta.enabled);
        assert_eq!(activated.meta.autonomy_tier, Some(AutonomyTier::Recommend));

        // 4. Anti-sprawl blocks one-time personal reminder specialists
        let reminder_err = draft_specialist(
            &dir,
            &DraftSpecialistRequest {
                id: Some("brush-teeth-reminder-20261222".to_string()),
                name: "Brush Teeth Reminder".to_string(),
                description: "Remind me to brush teeth tonight".to_string(),
                instructions: "Send a reminder to brush teeth.".to_string(),
                archetype: Some(ArchetypeId::Custom),
                autonomy_tier: None,
                default_budget: None,
                triggers: vec![TriggerSpec::Once {
                    run_at: "2026-12-24T22:00:00Z".to_string(),
                }],
                mcp_servers: vec![],
                tools: vec![],
                permissions: None,
                memory_scope: None,
                model: None,
                working_directory: None,
                tags: vec![],
                overwrite_existing: false,
                allow_one_time_specialist: false,
            },
            &[activated.clone()],
            &[],
        );
        assert!(reminder_err.is_err());
        assert!(reminder_err.unwrap_err().to_string().contains("sprawl_guardrail"));

        // 5. Anti-sprawl blocks duplicate timestamped variant of existing specialist
        let dup_err = draft_specialist(
            &dir,
            &DraftSpecialistRequest {
                id: Some("ci-sentinel-20261224".to_string()),
                name: "CI Sentinel 2026".to_string(),
                description: "Another CI sentinel".to_string(),
                instructions: "Watch CI builds.".to_string(),
                archetype: Some(ArchetypeId::Sentinel),
                autonomy_tier: None,
                default_budget: None,
                triggers: vec![TriggerSpec::Manual],
                mcp_servers: vec![],
                tools: vec![],
                permissions: None,
                memory_scope: None,
                model: None,
                working_directory: None,
                tags: vec![],
                overwrite_existing: false,
                allow_one_time_specialist: false,
            },
            &[activated],
            &[],
        );
        assert!(dup_err.is_err());
        assert!(dup_err.unwrap_err().to_string().contains("duplicate_specialist"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn baseline_app_tools_resolved_in_layer1_and_respects_denied_tools() {
        let mut specialist = make_agent("analyst-1", AutonomyTier::Recommend, FilesystemScope::ReadOnly);
        specialist.meta.permissions.denied_tools = vec![
            "jarvis_browser_*".to_string(),
            "jarvis_show_image".to_string(),
        ];

        let spec = resolve_for_agent(
            &specialist,
            None,
            None,
            &[],
            &[],
            PathBuf::from("."),
            &MissionBudget::standard(),
            true,
            false,
        );

        assert!(spec.allowed_app_tools.contains("jarvis_continuity_recall"));
        assert!(spec.allowed_app_tools.contains("jarvis_continuity_state"));
        assert!(spec.allowed_app_tools.contains("jarvis_ask_user_choices"));
        assert!(spec.allowed_app_tools.contains("jarvis_mission_record_deliverable"));
        // Denied tools must be stripped at Layer 1
        assert!(!spec.allowed_app_tools.contains("jarvis_browser_open"));
        assert!(!spec.allowed_app_tools.contains("jarvis_browser_screenshot"));
        assert!(!spec.allowed_app_tools.contains("jarvis_browser_request_handoff"));
        assert!(!spec.allowed_app_tools.contains("jarvis_show_image"));

        // Ephemeral worker inherits all 7 baseline tools unless denied
        let worker_spec = resolve_for_ephemeral_worker(
            "m-base",
            "w-base",
            "researcher",
            None,
            Some(ArchetypeId::Researcher),
            AutonomyTier::Observe,
            None,
            &[],
            &[],
            PathBuf::from("."),
            false,
            MissionBudget::quick(),
            true,
            false,
        );
        for tool in BASELINE_APP_TOOLS {
            assert!(
                worker_spec.allowed_app_tools.contains(*tool),
                "ephemeral worker missing baseline tool {tool}"
            );
        }
        assert!(worker_spec
            .allowed_app_tools
            .contains("jarvis_mission_record_deliverable"));
    }
}
