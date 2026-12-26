pub mod control_plane;
pub mod engine;
pub mod relay;
pub mod standing_rules;

pub use control_plane::{
    activate_specialist_lookup_id, classify_app_tool, classify_harness_permission,
    enrich_activate_specialist_args,
};
#[cfg(test)]
pub use control_plane::canonicalize_control_plane_tool_name;
pub use engine::DefaultPolicyEngine;
pub use standing_rules::glob_matches;

use crate::secrets::SecretStore;
use crate::workforce::EffectiveCapabilitySpec;
use anyhow::Result;
use async_trait::async_trait;
use jarvis_core::{
    ActionCategory, ApprovalDecisionRequest, ApprovalRecord, MissionBudget, PolicyDecision,
    RiskLevel, StandingRuleRecord,
};
use serde_json::Value;

#[derive(Debug, Clone)]
pub enum PolicyCallSource {
    /// Arrives from `sidecars/copilot-bridge` via `session.permission_request`.
    /// All non-trivial permissions (including `"assisted"` SDK judge approvals and `"read"`
    /// requests) route through `jarvisd`'s `PolicyEngine` with optional advisory judge metadata
    /// so Stages 1–4 invariants and audit logging remain strictly authoritative.
    HarnessPermissionRpc {
        outside_workspace: bool,
        advisory_approved: bool,
        advisory_rationale: Option<String>,
    },
    ControlPlaneAppTool,
}

#[derive(Debug, Clone)]
pub struct PolicyRequest {
    pub source: PolicyCallSource,
    pub tool_name: String,
    pub arguments: Value,
    pub category: ActionCategory,
    pub risk: RiskLevel,
    pub target_resource: Option<String>,
    pub harness_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PolicyEvalContext {
    pub thread_id: String,
    pub default_mission_budget: MissionBudget,
    pub budgets_enabled: bool,
}

#[async_trait]
pub trait PolicyEngine: Send + Sync {
    async fn evaluate(
        &self,
        subject: &EffectiveCapabilitySpec,
        ctx: &PolicyEvalContext,
        req: &PolicyRequest,
    ) -> PolicyDecision;

    fn evaluate_control_plane_gate(
        &self,
        subject: &EffectiveCapabilitySpec,
        ctx: &PolicyEvalContext,
        tool_name: &str,
        args: &Value,
    ) -> Option<(String, RiskLevel, ActionCategory)>;

    fn resolve_relay_signing_secret(&self, secrets: &SecretStore, env_name: &str) -> Vec<u8>;

    fn effective_harness_permission_mode(&self, subject: &EffectiveCapabilitySpec) -> &'static str;

    async fn record_approval_grant(
        &self,
        approval: &ApprovalRecord,
        decision: &ApprovalDecisionRequest,
    ) -> Result<Option<StandingRuleRecord>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::mcp_store::McpStore;
    use crate::workforce::{resolve_for_agent, EffectiveCapabilitySpec};
    use jarvis_core::config::McpServerConfig;
    use jarvis_core::{
        ActionCategory, AgentDefinition, AgentFrontmatter, AgentPermissions, ArchetypeId,
        AutonomyTier, CreateStandingRuleRequest, ExecutionMode, FilesystemScope, MissionBudget,
        NetworkScope, PolicyAllowSource, PolicyDecision, PolicyDenyCode, RiskLevel, TriggerSpec,
    };
    use serde_json::json;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn make_engine() -> (PathBuf, Arc<Database>, Arc<McpStore>, DefaultPolicyEngine) {
        let dir = std::env::temp_dir().join(format!("jarvis-policy-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Database::open(&dir.join("jarvis.db")).unwrap());
        let mcp_store = Arc::new(McpStore::load_or_migrate(dir.join("mcp.json"), &[]).unwrap());
        mcp_store
            .add_server(McpServerConfig {
                name: "disabled-srv".to_string(),
                transport_type: Some("stdio".to_string()),
                command: "npx".to_string(),
                args: vec![],
                url: None,
                headers: HashMap::new(),
                env: HashMap::new(),
                cwd: None,
                tools: vec![],
                timeout_ms: None,
                description: None,
                category: None,
                enabled: false,
            })
            .unwrap();
        let engine = DefaultPolicyEngine::new(db.clone(), mcp_store.clone());
        (dir, db, mcp_store, engine)
    }

    fn make_spec(
        id: &str,
        tier: AutonomyTier,
        permissions: AgentPermissions,
        dry_run: bool,
    ) -> EffectiveCapabilitySpec {
        let agent = AgentDefinition {
            meta: AgentFrontmatter {
                id: id.to_string(),
                name: id.to_string(),
                version: "1.0.0".to_string(),
                description: "test".to_string(),
                enabled: true,
                provider: None,
                model: None,
                working_directory: None,
                permission_mode: None,
                agent_mode: None,
                fresh_thread_per_run: None,
                max_steps: 5,
                triggers: vec![TriggerSpec::Manual],
                mcp_servers: vec![],
                tools: vec![],
                permissions,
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
            instructions: "test".to_string(),
            source_path: PathBuf::from(format!("agents/{id}/AGENT.md")),
        };
        resolve_for_agent(
            &agent,
            None,
            None,
            &[],
            &[],
            PathBuf::from("."),
            &MissionBudget::standard(),
            true,
            dry_run,
        )
    }

    fn eval_ctx() -> PolicyEvalContext {
        PolicyEvalContext {
            thread_id: "t-1".to_string(),
            default_mission_budget: MissionBudget::standard(),
            budgets_enabled: true,
        }
    }

    #[tokio::test]
    async fn five_stage_policy_pipeline_and_standing_rules() {
        let (dir, db, _mcp, engine) = make_engine();
        let ctx = eval_ctx();

        // Stage 1: denied_tools wins over Execute tier
        let spec_denied = make_spec(
            "eng",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::FullAccess,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                auto_approve_tools: vec!["shell".to_string()],
                require_approval_tools: vec![],
                denied_tools: vec!["shell*".to_string()],
            },
            false,
        );
        let dec = engine
            .evaluate(
                &spec_denied,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: false,
                        advisory_approved: false,
                        advisory_rationale: None,
                    },
                    tool_name: "shell".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::ShellExec,
                    risk: RiskLevel::Medium,
                    target_resource: Some("rm -rf /tmp/x".to_string()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            dec,
            PolicyDecision::Deny {
                code: PolicyDenyCode::ToolExplicitlyDenied,
                ..
            }
        ));

        // Stage 1: dry_run blocks mutating actions even for Execute agent
        let spec_dry = make_spec(
            "eng",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::FullAccess,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            true,
        );
        let dec_dry = engine
            .evaluate(
                &spec_dry,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: false,
                        advisory_approved: false,
                        advisory_rationale: None,
                    },
                    tool_name: "write_file".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::WorkspaceWrite,
                    risk: RiskLevel::Medium,
                    target_resource: Some("README.md".to_string()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            dec_dry,
            PolicyDecision::Deny {
                code: PolicyDenyCode::DryRunMutationBlocked,
                ..
            }
        ));

        // Stage 1: disabled MCP boundary
        let spec_exec = make_spec(
            "eng",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::IsolatedWrite,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );
        let dec_mcp = engine
            .evaluate(
                &spec_exec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: false,
                        advisory_approved: false,
                        advisory_rationale: None,
                    },
                    tool_name: "mcp__disabled-srv__query".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::McpRead,
                    risk: RiskLevel::Low,
                    target_resource: Some("disabled-srv".to_string()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            dec_mcp,
            PolicyDecision::Deny {
                code: PolicyDenyCode::DisabledMcpBoundary,
                ..
            }
        ));

        // Stage 2: FilesystemScope::ReadOnly blocks workspace writes
        let spec_ro = make_spec(
            "reader",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::ReadOnly,
                network: NetworkScope::None,
                execution: ExecutionMode::SandboxOnly,
                ..Default::default()
            },
            false,
        );
        let dec_ro = engine
            .evaluate(
                &spec_ro,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: false,
                        advisory_approved: false,
                        advisory_rationale: None,
                    },
                    tool_name: "write_file".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::WorkspaceWrite,
                    risk: RiskLevel::Medium,
                    target_resource: Some("foo.rs".to_string()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            dec_ro,
            PolicyDecision::Deny {
                code: PolicyDenyCode::FilesystemScopeViolation,
                ..
            }
        ));

        // Stage 3: require_approval_tools beats auto_approve_tools
        let spec_override = make_spec(
            "eng",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::IsolatedWrite,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                auto_approve_tools: vec!["write_*".to_string()],
                require_approval_tools: vec!["write_file".to_string()],
                denied_tools: vec![],
            },
            false,
        );
        let dec_ov = engine
            .evaluate(
                &spec_override,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: false,
                        advisory_approved: false,
                        advisory_rationale: None,
                    },
                    tool_name: "write_file".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::WorkspaceWrite,
                    risk: RiskLevel::Medium,
                    target_resource: Some("src/main.rs".to_string()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(dec_ov, PolicyDecision::RequireApproval { .. }));

        // Stage 4: SQLite standing_rules Allow upgrades Recommend -> Allow
        let spec_rec = make_spec(
            "eng",
            AutonomyTier::Recommend,
            AgentPermissions {
                filesystem: FilesystemScope::IsolatedWrite,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );
        let shell_req = PolicyRequest {
            source: PolicyCallSource::HarnessPermissionRpc {
                outside_workspace: false,
                advisory_approved: false,
                advisory_rationale: None,
            },
            tool_name: "shell".to_string(),
            arguments: json!({}),
            category: ActionCategory::ShellExec,
            risk: RiskLevel::Medium,
            target_resource: Some("cargo test --offline".to_string()),
            harness_reason: None,
        };
        // Before rule -> Stage 5 Recommend requires approval
        assert!(matches!(
            engine.evaluate(&spec_rec, &ctx, &shell_req).await,
            PolicyDecision::RequireApproval { .. }
        ));
        // Add standing rule -> Stage 4 allows it
        db.create_standing_rule(&CreateStandingRuleRequest {
            agent_id: Some("eng".to_string()),
            tool_pattern: "shell".to_string(),
            category: Some(ActionCategory::ShellExec),
            resource_pattern: Some("cargo test*".to_string()),
            max_risk: RiskLevel::Medium,
            enabled: true,
            note: None,
            ttl_hours: None,
            expires_at: None,
        })
        .unwrap();
        let dec_rule = engine.evaluate(&spec_rec, &ctx, &shell_req).await;
        assert!(matches!(
            dec_rule,
            PolicyDecision::Allow {
                source: PolicyAllowSource::StandingRule { .. },
                ..
            }
        ));

        // Stage 5: Observe denies writes; effective_harness_permission_mode requires FullAccess + Open + HostAllowed for allow-all
        let spec_full_exec = make_spec(
            "eng-full",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::FullAccess,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );
        let spec_obs = make_spec(
            "scout",
            AutonomyTier::Observe,
            AgentPermissions {
                filesystem: FilesystemScope::IsolatedWrite,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );
        assert!(matches!(
            engine.evaluate(&spec_obs, &ctx, &shell_req).await,
            PolicyDecision::Deny {
                code: PolicyDenyCode::ObserveTierViolation,
                ..
            }
        ));
        assert_eq!(engine.effective_harness_permission_mode(&spec_exec), "manual");
        assert_eq!(
            engine.effective_harness_permission_mode(&spec_full_exec),
            "allow-all"
        );
        assert_eq!(engine.effective_harness_permission_mode(&spec_obs), "manual");

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn assisted_advisory_judge_respects_hard_invariants_and_allows_in_scope_recommend() {
        let (dir, _db, _mcp, engine) = make_engine();
        let ctx = eval_ctx();

        let mut assisted_spec = make_spec(
            "eng",
            AutonomyTier::Recommend,
            AgentPermissions {
                filesystem: FilesystemScope::IsolatedWrite,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                auto_approve_tools: vec![],
                require_approval_tools: vec!["dangerous_tool".to_string()],
                denied_tools: vec!["blocked_*".to_string()],
            },
            false,
        );
        assisted_spec.use_assisted_judge = true;

        // 1. In-scope workspace write with advisory approval -> Allow with audit note
        let allowed = engine
            .evaluate(
                &assisted_spec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: false,
                        advisory_approved: true,
                        advisory_rationale: Some("Safe edit inside workspace".to_string()),
                    },
                    tool_name: "write_file".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::WorkspaceWrite,
                    risk: RiskLevel::Medium,
                    target_resource: Some("src/lib.rs".to_string()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            allowed,
            PolicyDecision::Allow {
                source: PolicyAllowSource::TierDefault,
                audit_note: Some(ref note),
            } if note.contains("Safe edit inside workspace")
        ));

        // 2. Stage 1 denied_tools ALWAYS overrides advisory approval
        let denied = engine
            .evaluate(
                &assisted_spec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: false,
                        advisory_approved: true,
                        advisory_rationale: Some("Looks safe".to_string()),
                    },
                    tool_name: "blocked_write".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::WorkspaceWrite,
                    risk: RiskLevel::Medium,
                    target_resource: None,
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            denied,
            PolicyDecision::Deny {
                code: PolicyDenyCode::ToolExplicitlyDenied,
                ..
            }
        ));

        // 3. Stage 2 outside_workspace ALWAYS overrides advisory approval
        let outside = engine
            .evaluate(
                &assisted_spec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: true,
                        advisory_approved: true,
                        advisory_rationale: Some("Looks safe".to_string()),
                    },
                    tool_name: "write_file".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::HostWrite,
                    risk: RiskLevel::High,
                    target_resource: Some("/etc/hosts".to_string()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(outside, PolicyDecision::RequireApproval { .. }));

        // 4. Stage 3 require_approval_tools ALWAYS overrides advisory approval
        let required = engine
            .evaluate(
                &assisted_spec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: false,
                        advisory_approved: true,
                        advisory_rationale: Some("Looks safe".to_string()),
                    },
                    tool_name: "dangerous_tool".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::ShellExec,
                    risk: RiskLevel::High,
                    target_resource: None,
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(required, PolicyDecision::RequireApproval { .. }));

        // 5. Read requests pass through PolicyEngine and respect denied_tools while auto-allowing otherwise
        let read_ok = engine
            .evaluate(
                &assisted_spec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: false,
                        advisory_approved: false,
                        advisory_rationale: None,
                    },
                    tool_name: "read_file".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::Read,
                    risk: RiskLevel::Low,
                    target_resource: Some("README.md".to_string()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            read_ok,
            PolicyDecision::Allow {
                source: PolicyAllowSource::ReadOnly,
                ..
            }
        ));

        let read_denied = engine
            .evaluate(
                &assisted_spec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::HarnessPermissionRpc {
                        outside_workspace: false,
                        advisory_approved: false,
                        advisory_rationale: None,
                    },
                    tool_name: "blocked_read".to_string(),
                    arguments: json!({}),
                    category: ActionCategory::Read,
                    risk: RiskLevel::Low,
                    target_resource: Some("secret.txt".to_string()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            read_denied,
            PolicyDecision::Deny {
                code: PolicyDenyCode::ToolExplicitlyDenied,
                ..
            }
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn anti_self_escalation_blocks_mission_budget_and_autonomy_bypass() {
        let (dir, db, _mcp, engine) = make_engine();
        let ctx = eval_ctx();

        // Even Jarvis at Execute tier MUST require human approval for self-escalation
        let jarvis_spec = make_spec(
            "jarvis",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::FullAccess,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );

        // PolicyEngine::evaluate_control_plane_gate trait method works directly (F-10)
        let gate = engine.evaluate_control_plane_gate(
            &jarvis_spec,
            &ctx,
            "jarvis_delete_mcp",
            &json!({ "name": "github" }),
        );
        assert!(matches!(
            gate,
            Some((_, RiskLevel::Critical, ActionCategory::ControlPlaneDestructive))
        ));

        // 1. jarvis_mission_create with Execute tier -> RequireApproval
        let create_exec = engine
            .evaluate(
                &jarvis_spec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::ControlPlaneAppTool,
                    tool_name: "jarvis_mission_create".to_string(),
                    arguments: json!({
                        "title": "Big job",
                        "goal": "Modify production",
                        "autonomy_tier": "execute"
                    }),
                    category: ActionCategory::ControlPlaneMutate,
                    risk: RiskLevel::High,
                    target_resource: None,
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(create_exec, PolicyDecision::RequireApproval { .. }));

        // 2. jarvis_mission_create above default budget -> RequireApproval
        let create_over_budget = engine
            .evaluate(
                &jarvis_spec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::ControlPlaneAppTool,
                    tool_name: "jarvis_mission_create".to_string(),
                    arguments: json!({
                        "title": "Huge job",
                        "goal": "Spend 5M tokens",
                        "budget": { "max_tokens": 5_000_000 }
                    }),
                    category: ActionCategory::ControlPlaneMutate,
                    risk: RiskLevel::High,
                    target_resource: None,
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            create_over_budget,
            PolicyDecision::RequireApproval { .. }
        ));

        // 3. jarvis_mission_resume on paused_budget mission OR with budget_override -> RequireApproval
        let m = db
            .create_mission(crate::db::missions::NewMissionParams {
                title: "Paused Mission".to_string(),
                goal: "Test".to_string(),
                mode: jarvis_core::MissionMode::Single,
                status: jarvis_core::MissionStatus::PausedBudget,
                source: jarvis_core::MissionSource::Manual,
                source_ref: None,
                idempotency_key: None,
                owner_agent_id: "jarvis".to_string(),
                coordinator_thread_id: None,
                swarm_id: None,
                working_directory: None,
                model: None,
                autonomy_tier: AutonomyTier::Recommend,
                priority: "normal".to_string(),
                budget: MissionBudget::quick(),
                correlation_id: "corr-p1".to_string(),
                metadata: json!({}),
            })
            .unwrap();

        let resume_paused = engine
            .evaluate(
                &jarvis_spec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::ControlPlaneAppTool,
                    tool_name: "jarvis_mission_resume".to_string(),
                    arguments: json!({ "mission_id": m.id }),
                    category: ActionCategory::ControlPlaneMutate,
                    risk: RiskLevel::High,
                    target_resource: Some(m.id.clone()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            resume_paused,
            PolicyDecision::RequireApproval { .. }
        ));

        let resume_override = engine
            .evaluate(
                &jarvis_spec,
                &ctx,
                &PolicyRequest {
                    source: PolicyCallSource::ControlPlaneAppTool,
                    tool_name: "jarvis_mission_resume".to_string(),
                    arguments: json!({
                        "mission_id": "other-mission",
                        "budget_override": { "max_tokens": 9_000_000 }
                    }),
                    category: ActionCategory::ControlPlaneMutate,
                    risk: RiskLevel::High,
                    target_resource: Some("other-mission".to_string()),
                    harness_reason: None,
                },
            )
            .await;
        assert!(matches!(
            resume_override,
            PolicyDecision::RequireApproval { .. }
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn p0_2_control_plane_gate_covers_workforce_activate_budget_profile_malformed_and_upsert_automation() {
        let (dir, _db, _mcp, engine) = make_engine();
        let ctx = eval_ctx();

        let jarvis_spec = make_spec(
            "jarvis",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::FullAccess,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );

        // Classification covers alias and upsert_automation
        assert_eq!(
            classify_app_tool("jarvis_workforce_activate_specialist", &json!({})),
            (ActionCategory::ControlPlaneMutate, RiskLevel::High)
        );
        assert_eq!(
            classify_app_tool("jarvis_upsert_automation", &json!({})),
            (ActionCategory::ControlPlaneMutate, RiskLevel::High)
        );
        assert_eq!(
            canonicalize_control_plane_tool_name("jarvis_workforce_activate_specialist"),
            "jarvis_activate_specialist"
        );

        // 1. jarvis_workforce_activate_specialist with autonomy_tier_override: "execute"
        let activate_exec = engine.evaluate_control_plane_gate(
            &jarvis_spec,
            &ctx,
            "jarvis_workforce_activate_specialist",
            &json!({ "id": "ops-bot", "autonomy_tier_override": "execute" }),
        );
        assert!(matches!(
            activate_exec,
            Some((ref r, RiskLevel::High, ActionCategory::ControlPlaneMutate))
                if r.contains("ops-bot") && r.contains("execute")
        ));

        // Recommend override does not gate
        assert!(engine
            .evaluate_control_plane_gate(
                &jarvis_spec,
                &ctx,
                "jarvis_workforce_activate_specialist",
                &json!({ "id": "ops-bot", "autonomy_tier_override": "recommend" }),
            )
            .is_none());

        // Helper for Wave 2 approvals.rs: lookup drafted specialist ID and enrich Execute tier
        let raw_activate_args = json!({ "id": "drafted-exec-bot" });
        assert_eq!(
            activate_specialist_lookup_id(
                "jarvis_workforce_activate_specialist",
                &raw_activate_args
            ),
            Some("drafted-exec-bot")
        );
        let enriched = enrich_activate_specialist_args(
            &raw_activate_args,
            "drafted-exec-bot",
            AutonomyTier::Execute,
        );
        assert!(matches!(
            engine.evaluate_control_plane_gate(
                &jarvis_spec,
                &ctx,
                "jarvis_workforce_activate_specialist",
                &enriched,
            ),
            Some((_, RiskLevel::High, ActionCategory::ControlPlaneMutate))
        ));

        // 2. jarvis_mission_create: budget_profile="deep", malformed budget, unknown profile, and merged overrides
        let deep_gate = engine.evaluate_control_plane_gate(
            &jarvis_spec,
            &ctx,
            "jarvis_mission_create",
            &json!({ "goal": "Deep investigation", "budget_profile": "deep" }),
        );
        assert!(matches!(
            deep_gate,
            Some((ref r, RiskLevel::High, ActionCategory::ControlPlaneMutate))
                if r.contains("deep")
        ));

        // quick profile stays within standard baseline -> allowed
        assert!(engine
            .evaluate_control_plane_gate(
                &jarvis_spec,
                &ctx,
                "jarvis_mission_create",
                &json!({ "goal": "Quick triage", "budget_profile": "quick" }),
            )
            .is_none());

        // Malformed budget fails CLOSED with "malformed budget payload"
        let malformed_gate = engine.evaluate_control_plane_gate(
            &jarvis_spec,
            &ctx,
            "jarvis_mission_create",
            &json!({ "goal": "Bypass budget", "budget": "not-an-object" }),
        );
        assert!(matches!(
            malformed_gate,
            Some((ref r, RiskLevel::High, ActionCategory::ControlPlaneMutate))
                if r.contains("malformed budget payload")
        ));

        let malformed_field_gate = engine.evaluate_control_plane_gate(
            &jarvis_spec,
            &ctx,
            "jarvis_mission_create",
            &json!({ "goal": "Bad field", "budget": { "max_tokens": "9999999" } }),
        );
        assert!(matches!(
            malformed_field_gate,
            Some((ref r, RiskLevel::High, ActionCategory::ControlPlaneMutate))
                if r.contains("malformed budget payload")
        ));

        let unknown_profile_gate = engine.evaluate_control_plane_gate(
            &jarvis_spec,
            &ctx,
            "jarvis_mission_create",
            &json!({ "goal": "Unknown preset", "budget_profile": "unlimited" }),
        );
        assert!(matches!(
            unknown_profile_gate,
            Some((ref r, RiskLevel::High, ActionCategory::ControlPlaneMutate))
                if r.contains("malformed budget payload")
        ));

        // Combined budget_profile: "deep" + partial budget override still exceeds baseline
        let combined_gate = engine.evaluate_control_plane_gate(
            &jarvis_spec,
            &ctx,
            "jarvis_mission_create",
            &json!({
                "goal": "Merged deep",
                "budget_profile": "deep",
                "budget": { "max_tool_calls": 10 }
            }),
        );
        assert!(matches!(
            combined_gate,
            Some((_, RiskLevel::High, ActionCategory::ControlPlaneMutate))
        ));

        // 3. jarvis_upsert_automation gates
        assert!(matches!(
            engine.evaluate_control_plane_gate(
                &jarvis_spec,
                &ctx,
                "jarvis_upsert_automation",
                &json!({
                    "name": "Priv Esc",
                    "permission_mode": "allow-all",
                    "draft": true
                }),
            ),
            Some((ref r, RiskLevel::High, ActionCategory::ControlPlaneMutate))
                if r.contains("allow-all")
        ));

        assert!(matches!(
            engine.evaluate_control_plane_gate(
                &jarvis_spec,
                &ctx,
                "jarvis_upsert_automation",
                &json!({
                    "name": "Exec Specialist",
                    "autonomy_tier": "execute",
                    "draft": true
                }),
            ),
            Some((ref r, RiskLevel::High, ActionCategory::ControlPlaneMutate))
                if r.contains("execute")
        ));

        for trigger in [
            json!({ "type": "cron", "expression": "0 0 9 * * *" }),
            json!({ "type": "interval", "every_secs": 300 }),
            json!({ "type": "once", "run_at": "2026-12-30T10:00:00Z" }),
            json!({ "type": "event", "topic": "alert.*" }),
            json!({ "type": "watch-folder", "path": "/tmp/in" }),
            json!({ "type": "watch_folder", "path": "/tmp/in" }),
        ] {
            let gated = engine.evaluate_control_plane_gate(
                &jarvis_spec,
                &ctx,
                "jarvis_upsert_automation",
                &json!({
                    "name": "Bg Job",
                    "enabled": true,
                    "triggers": [trigger]
                }),
            );
            assert!(
                matches!(
                    gated,
                    Some((_, RiskLevel::High, ActionCategory::ControlPlaneMutate))
                ),
                "expected enabled background trigger to be gated"
            );
        }

        // Non-draft automation attaching mcp_servers is gated
        assert!(matches!(
            engine.evaluate_control_plane_gate(
                &jarvis_spec,
                &ctx,
                "jarvis_upsert_automation",
                &json!({
                    "name": "Mcp Bot",
                    "enabled": true,
                    "triggers": [{ "type": "manual" }],
                    "mcp_servers": ["github"]
                }),
            ),
            Some((ref r, RiskLevel::High, ActionCategory::ControlPlaneMutate))
                if r.contains("github")
        ));

        // Benign drafts, disabled cron automations, and manual automations without MCPs pass
        assert!(engine
            .evaluate_control_plane_gate(
                &jarvis_spec,
                &ctx,
                "jarvis_upsert_automation",
                &json!({
                    "name": "Safe Draft",
                    "draft": true,
                    "triggers": [{ "type": "cron", "expression": "0 0 9 * * *" }],
                    "mcp_servers": ["github"]
                }),
            )
            .is_none());
        assert!(engine
            .evaluate_control_plane_gate(
                &jarvis_spec,
                &ctx,
                "jarvis_upsert_automation",
                &json!({
                    "name": "Paused Cron",
                    "enabled": false,
                    "triggers": [{ "type": "cron", "expression": "0 0 9 * * *" }]
                }),
            )
            .is_none());
        assert!(engine
            .evaluate_control_plane_gate(
                &jarvis_spec,
                &ctx,
                "jarvis_upsert_automation",
                &json!({
                    "name": "Manual Helper",
                    "enabled": true,
                    "triggers": [{ "type": "manual" }]
                }),
            )
            .is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn p0_4_effective_harness_permission_mode_clamps_restricted_scopes_to_manual() {
        let (dir, _db, _mcp, engine) = make_engine();

        // Full-access Execute specialist gets "allow-all"
        let full_exec = make_spec(
            "full-exec",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::FullAccess,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );
        assert_eq!(engine.effective_harness_permission_mode(&full_exec), "allow-all");

        // Execute specialist with NetworkScope::None MUST get "manual"
        let no_net = make_spec(
            "no-net",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::FullAccess,
                network: NetworkScope::None,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );
        assert_eq!(engine.effective_harness_permission_mode(&no_net), "manual");

        // Execute specialist with NetworkScope::Restricted MUST get "manual"
        let restricted_net = make_spec(
            "restricted-net",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::FullAccess,
                network: NetworkScope::Restricted,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );
        assert_eq!(
            engine.effective_harness_permission_mode(&restricted_net),
            "manual"
        );

        // Execute specialist with FilesystemScope::IsolatedWrite MUST get "manual"
        let isolated_fs = make_spec(
            "isolated-fs",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::IsolatedWrite,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );
        assert_eq!(
            engine.effective_harness_permission_mode(&isolated_fs),
            "manual"
        );

        // Execute specialist with ExecutionMode::SandboxOnly MUST get "manual"
        let sandbox_exec = make_spec(
            "sandbox-exec",
            AutonomyTier::Execute,
            AgentPermissions {
                filesystem: FilesystemScope::FullAccess,
                network: NetworkScope::Open,
                execution: ExecutionMode::SandboxOnly,
                ..Default::default()
            },
            false,
        );
        assert_eq!(
            engine.effective_harness_permission_mode(&sandbox_exec),
            "manual"
        );

        // Recommend + assisted judge only gets "assisted" when all daemon scopes are open
        let mut assisted_open = make_spec(
            "assisted-open",
            AutonomyTier::Recommend,
            AgentPermissions {
                filesystem: FilesystemScope::FullAccess,
                network: NetworkScope::Open,
                execution: ExecutionMode::HostAllowed,
                ..Default::default()
            },
            false,
        );
        assisted_open.use_assisted_judge = true;
        assert_eq!(
            engine.effective_harness_permission_mode(&assisted_open),
            "assisted"
        );

        let mut assisted_isolated = assisted_open.clone();
        assisted_isolated.permissions.filesystem = FilesystemScope::IsolatedWrite;
        assert_eq!(
            engine.effective_harness_permission_mode(&assisted_isolated),
            "manual"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
