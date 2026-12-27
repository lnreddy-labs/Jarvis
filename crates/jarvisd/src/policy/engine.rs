use crate::db::Database;
use crate::mcp_store::McpStore;
use crate::policy::control_plane::{
    evaluate_control_plane_gate, is_path_inside_dir, shell_command_targets_dir,
};
use crate::policy::relay::{generate_ephemeral_relay_secret, resolve_relay_signing_secret};
use crate::policy::standing_rules::{find_matching_standing_rule, glob_matches};
use crate::policy::{PolicyCallSource, PolicyEngine, PolicyEvalContext, PolicyRequest};
use crate::secrets::SecretStore;
use crate::workforce::EffectiveCapabilitySpec;
use anyhow::Result;
use async_trait::async_trait;
use jarvis_core::{
    ActionCategory, ApprovalDecisionRequest, ApprovalRecord, ApprovalScopeKind, AutonomyTier,
    CreateStandingRuleRequest, ExecutionMode, FilesystemScope, NetworkScope, PolicyAllowSource,
    PolicyDecision, PolicyDenyCode, RiskLevel, StandingRuleRecord,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct DefaultPolicyEngine {
    db: Arc<Database>,
    mcp_store: Arc<McpStore>,
    ephemeral_relay_secret: Vec<u8>,
    kb_root_dir: Option<PathBuf>,
}

impl DefaultPolicyEngine {
    pub fn new(db: Arc<Database>, mcp_store: Arc<McpStore>) -> Self {
        Self {
            db,
            mcp_store,
            ephemeral_relay_secret: generate_ephemeral_relay_secret(),
            kb_root_dir: None,
        }
    }

    /// Attach the Knowledge Base root directory so Stage 1 blocks direct filesystem writes
    /// and shell mutations targeting the KB, forcing all edits through `jarvis_kb_*` tools.
    pub fn with_kb_root_dir(mut self, kb_root_dir: PathBuf) -> Self {
        self.kb_root_dir = Some(kb_root_dir);
        self
    }

    fn thread_working_directory(&self, thread_id: &str) -> Option<PathBuf> {
        self.db
            .get_thread(thread_id)
            .ok()
            .flatten()
            .and_then(|t| t.working_directory)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }
}

#[async_trait]
impl PolicyEngine for DefaultPolicyEngine {
    /// 5-stage deterministic policy evaluation pipeline (`02-workforce-modules.md` §2.4):
    /// 1. Hard Invariants (denied_tools, disabled MCPs, dry-run mutation block, KB direct-write guard, memory scope, control-plane gates)
    /// 2. Capability Scope Clamps (`AgentPermissions`: filesystem, execution, network)
    /// 3. Explicit Per-Agent Tool Overrides (`require_approval_tools` > `auto_approve_tools`)
    /// 4. Standing Trust Rules (`standing_rules` SQLite table)
    /// 5. `AutonomyTier` Default Matrix (`Observe` -> Deny, `Recommend` -> RequireApproval, `Execute` -> Allow)
    async fn evaluate(
        &self,
        subject: &EffectiveCapabilitySpec,
        ctx: &PolicyEvalContext,
        req: &PolicyRequest,
    ) -> PolicyDecision {
        // =====================================================================
        // Stage 1: Hard Invariants (never bypassable by allow-all or standing rules)
        // =====================================================================
        if subject
            .permissions
            .denied_tools
            .iter()
            .any(|pat| glob_matches(pat, &req.tool_name))
        {
            return PolicyDecision::Deny {
                reason: format!(
                    "Tool `{}` is explicitly blocked by `permissions.denied_tools`",
                    req.tool_name
                ),
                code: PolicyDenyCode::ToolExplicitlyDenied,
            };
        }

        // Disabled MCP boundary for direct MCP calls
        if matches!(req.category, ActionCategory::McpRead | ActionCategory::McpWrite) {
            if let Some(server_name) = extract_mcp_server_name(&req.tool_name, req.target_resource.as_deref()) {
                if let Some(srv) = self.mcp_store.get(&server_name) {
                    if !srv.enabled {
                        return PolicyDecision::Deny {
                            reason: format!(
                                "MCP server `{server_name}` is disabled globally; ask the user before enabling it."
                            ),
                            code: PolicyDenyCode::DisabledMcpBoundary,
                        };
                    }
                }
            }
        }

        // Hard dry-run guarantee: never allow mutating actions in dry_run mode
        if subject.dry_run && !req.category.is_read_only() {
            return PolicyDecision::Deny {
                reason: format!(
                    "Dry-run mode enforces read-only Observe tier; mutating tool `{}` is blocked.",
                    req.tool_name
                ),
                code: PolicyDenyCode::DryRunMutationBlocked,
            };
        }

        // Direct Knowledge Base filesystem/shell write bypass guard:
        // All KB modifications MUST go through `jarvis_kb_*` tools to preserve indexing,
        // backlinks, validation, revision history, and recoverable soft-deletion.
        if let Some(ref kb_root) = self.kb_root_dir {
            if matches!(
                req.category,
                ActionCategory::WorkspaceWrite | ActionCategory::HostWrite | ActionCategory::ShellExec
            ) {
                let base_dir = self.thread_working_directory(&ctx.thread_id);
                if let Some(reason) = detect_direct_kb_bypass(req, kb_root, base_dir.as_deref()) {
                    return PolicyDecision::Deny {
                        reason,
                        code: PolicyDenyCode::MemoryScopeViolation,
                    };
                }
            }
        }

        // 3-layer memory scope enforcement on memory/KB write & delete tools
        if req.tool_name == "jarvis_memory_save" {
            let target_scope = req
                .arguments
                .get("scope")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&subject.memory_scope.default_write_scope);
            if !subject.memory_scope.can_write_kv_scope(target_scope) {
                return PolicyDecision::Deny {
                    reason: format!(
                        "Agent `{}` is not permitted to modify personal/restricted memory scope `{target_scope}` (allowed: [{}])",
                        subject.agent_id,
                        subject.memory_scope.allowed_write_scopes.join(", ")
                    ),
                    code: PolicyDenyCode::MemoryScopeViolation,
                };
            }
        } else if req.tool_name == "jarvis_memory_delete" {
            if let Some(id) = req
                .arguments
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Ok(Some((record_scope, _))) = self.db.get_legacy_memory_scope_key(id) {
                    if !subject.memory_scope.can_write_kv_scope(&record_scope) {
                        return PolicyDecision::Deny {
                            reason: format!(
                                "Agent `{}` cannot delete memory `{id}` in protected scope `{record_scope}`",
                                subject.agent_id
                            ),
                            code: PolicyDenyCode::MemoryScopeViolation,
                        };
                    }
                }
            }
            let target_scope = req
                .arguments
                .get("scope")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&subject.memory_scope.default_write_scope);
            if !subject.memory_scope.can_write_kv_scope(target_scope) {
                return PolicyDecision::Deny {
                    reason: format!(
                        "Agent `{}` is not permitted to delete from memory scope `{target_scope}` (allowed: [{}])",
                        subject.agent_id,
                        subject.memory_scope.allowed_write_scopes.join(", ")
                    ),
                    code: PolicyDenyCode::MemoryScopeViolation,
                };
            }
        } else if req.tool_name == "jarvis_continuity_remember" {
            let target_scope = req
                .arguments
                .get("scope")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(if subject.memory_scope.can_write_personal_memory() {
                    "global"
                } else {
                    &subject.memory_scope.default_write_scope
                });
            if !subject.memory_scope.can_write_kv_scope(target_scope) {
                return PolicyDecision::Deny {
                    reason: format!(
                        "Agent `{}` is not permitted to write personal Continuity memory in scope `{target_scope}`",
                        subject.agent_id
                    ),
                    code: PolicyDenyCode::MemoryScopeViolation,
                };
            }
            if let Some(sid) = req
                .arguments
                .get("supersedes_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Ok(Some(existing)) = self.db.get_continuity_memory(sid) {
                    if !subject.memory_scope.can_write_kv_scope(&existing.scope) {
                        return PolicyDecision::Deny {
                            reason: format!(
                                "Agent `{}` cannot supersede personal Continuity memory `{sid}` in scope `{}`",
                                subject.agent_id, existing.scope
                            ),
                            code: PolicyDenyCode::MemoryScopeViolation,
                        };
                    }
                }
            }
        } else if req.tool_name == "jarvis_continuity_close_loop" {
            if let Some(mid) = req
                .arguments
                .get("memory_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Ok(Some(existing)) = self.db.get_continuity_memory(mid) {
                    if !subject.memory_scope.can_write_kv_scope(&existing.scope) {
                        return PolicyDecision::Deny {
                            reason: format!(
                                "Agent `{}` cannot resolve personal Continuity loop `{mid}` in scope `{}`",
                                subject.agent_id, existing.scope
                            ),
                            code: PolicyDenyCode::MemoryScopeViolation,
                        };
                    }
                }
            }
        } else if req.tool_name == "jarvis_kb_write" {
            if let Some(rel_path) = req.arguments.get("path").and_then(|v| v.as_str()) {
                if !subject.memory_scope.can_write_wiki_path(rel_path) {
                    return PolicyDecision::Deny {
                        reason: format!(
                            "Agent `{}` is not permitted to modify protected Knowledge Base page `{rel_path}` (personal `wiki/preferences/`, `SCHEMA.md`, `raw/`, and other agents' playbooks are read-only for specialists)",
                            subject.agent_id
                        ),
                        code: PolicyDenyCode::MemoryScopeViolation,
                    };
                }
            }
        } else if req.tool_name == "jarvis_kb_delete" {
            if let Some(rel_path) = req.arguments.get("path").and_then(|v| v.as_str()) {
                if !subject.memory_scope.can_delete_wiki_path(rel_path) {
                    return PolicyDecision::Deny {
                        reason: format!(
                            "Agent `{}` is not permitted to delete protected Knowledge Base page `{rel_path}`",
                            subject.agent_id
                        ),
                        code: PolicyDenyCode::MemoryScopeViolation,
                    };
                }
            }
        } else if req.tool_name == "jarvis_kb_restore" {
            if let Some(rel_path) = req
                .arguments
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !subject.memory_scope.can_write_wiki_path(rel_path) {
                    return PolicyDecision::Deny {
                        reason: format!(
                            "Agent `{}` is not permitted to restore protected Knowledge Base page `{rel_path}`",
                            subject.agent_id
                        ),
                        code: PolicyDenyCode::MemoryScopeViolation,
                    };
                }
            }
        } else if req.tool_name == "jarvis_kb_ingest" && !subject.memory_scope.can_ingest_kb() {
            return PolicyDecision::Deny {
                reason: format!(
                    "Agent `{}` is not permitted to ingest into the Knowledge Base (`wiki_write_prefixes` is empty)",
                    subject.agent_id
                ),
                code: PolicyDenyCode::MemoryScopeViolation,
            };
        }

        // Control-plane destructive & privilege-escalation invariants
        if matches!(req.source, PolicyCallSource::ControlPlaneAppTool) {
            if let Some((reason, risk, category)) = evaluate_control_plane_gate(
                &self.db,
                &self.mcp_store,
                subject,
                ctx,
                &req.tool_name,
                &req.arguments,
            ) {
                // In Observe tier, ALL gated control-plane mutations (including jarvis_manage_mcp
                // and jarvis_manage_thread) are hard-denied rather than queued for approval.
                if subject.autonomy_tier == AutonomyTier::Observe {
                    return PolicyDecision::Deny {
                        reason: format!("Observe tier blocks `{}`: {reason}", req.tool_name),
                        code: PolicyDenyCode::ObserveTierViolation,
                    };
                }
                return PolicyDecision::RequireApproval {
                    reason,
                    risk,
                    category,
                    suggested_scopes: vec![ApprovalScopeKind::Once],
                };
            }
        }

        // =====================================================================
        // Stage 2: Capability Scope Clamps (`AgentPermissions`)
        // =====================================================================
        let (outside_workspace, advisory_approved, advisory_rationale) = match &req.source {
            PolicyCallSource::HarnessPermissionRpc {
                outside_workspace,
                advisory_approved,
                advisory_rationale,
            } => (
                *outside_workspace,
                *advisory_approved,
                advisory_rationale.as_deref(),
            ),
            PolicyCallSource::ControlPlaneAppTool => {
                (req.category == ActionCategory::HostWrite, false, None)
            }
        };
        match req.category {
            ActionCategory::WorkspaceWrite | ActionCategory::HostWrite => {
                if subject.permissions.filesystem == FilesystemScope::ReadOnly {
                    return PolicyDecision::Deny {
                        reason: format!(
                            "Agent `{}` has `filesystem: read-only` and cannot write files via `{}`",
                            subject.agent_id, req.tool_name
                        ),
                        code: PolicyDenyCode::FilesystemScopeViolation,
                    };
                }
                if subject.permissions.filesystem == FilesystemScope::IsolatedWrite
                    && (req.category == ActionCategory::HostWrite || outside_workspace)
                {
                    if subject.autonomy_tier == AutonomyTier::Observe {
                        return PolicyDecision::Deny {
                            reason: format!(
                                "Observe tier + isolated-write blocks host write `{}`",
                                req.tool_name
                            ),
                            code: PolicyDenyCode::FilesystemScopeViolation,
                        };
                    }
                    return PolicyDecision::RequireApproval {
                        reason: req.harness_reason.clone().unwrap_or_else(|| {
                            format!("Write outside isolated workspace via `{}`", req.tool_name)
                        }),
                        risk: RiskLevel::High,
                        category: ActionCategory::HostWrite,
                        suggested_scopes: vec![ApprovalScopeKind::Once, ApprovalScopeKind::Session],
                    };
                }
            }
            ActionCategory::ShellExec => {
                if subject.permissions.execution == ExecutionMode::SandboxOnly {
                    if subject.autonomy_tier == AutonomyTier::Observe {
                        return PolicyDecision::Deny {
                            reason: format!(
                                "Observe tier + sandbox-only blocks shell execution `{}`",
                                req.tool_name
                            ),
                            code: PolicyDenyCode::ExecutionScopeViolation,
                        };
                    }
                    // Continue to Stage 3/4/5 if explicitly auto-approved, or honor an active
                    // user-granted standing rule (unless overridden by `require_approval_tools`);
                    // otherwise require human approval even for `Execute` tier.
                    let explicitly_auto =
                        matches_tool_list(&subject.permissions.auto_approve_tools, &req.tool_name);
                    let explicitly_required = matches_tool_list(
                        &subject.permissions.require_approval_tools,
                        &req.tool_name,
                    );
                    if !explicitly_auto {
                        if !explicitly_required {
                            if let Some(rule) = find_matching_standing_rule(
                                &self.db,
                                &subject.agent_id,
                                &req.tool_name,
                                req.category,
                                req.risk,
                                req.target_resource.as_deref(),
                            ) {
                                return PolicyDecision::Allow {
                                    source: PolicyAllowSource::StandingRule {
                                        rule_id: rule.id.clone(),
                                    },
                                    audit_note: Some(format!(
                                        "Matched standing rule `{}`",
                                        rule.tool_pattern
                                    )),
                                };
                            }
                        }
                        return PolicyDecision::RequireApproval {
                            reason: req.harness_reason.clone().unwrap_or_else(|| {
                                format!("Execute shell command via `{}` (sandbox-only agent)", req.tool_name)
                            }),
                            risk: RiskLevel::High,
                            category: ActionCategory::ShellExec,
                            suggested_scopes: vec![
                                ApprovalScopeKind::Once,
                                ApprovalScopeKind::Session,
                                ApprovalScopeKind::Standing,
                            ],
                        };
                    }
                }
            }
            ActionCategory::NetworkFetch => {
                if subject.permissions.network == NetworkScope::None {
                    return PolicyDecision::Deny {
                        reason: format!(
                            "Agent `{}` has `network: none` and cannot fetch `{}`",
                            subject.agent_id, req.tool_name
                        ),
                        code: PolicyDenyCode::NetworkScopeViolation,
                    };
                }
            }
            _ => {}
        }

        // =====================================================================
        // Stage 3: Explicit Per-Agent Tool Overrides (require > auto)
        // =====================================================================
        if matches_tool_list(&subject.permissions.require_approval_tools, &req.tool_name) {
            return PolicyDecision::RequireApproval {
                reason: req.harness_reason.clone().unwrap_or_else(|| {
                    format!(
                        "Tool `{}` is listed in `permissions.require_approval_tools` for `{}`",
                        req.tool_name, subject.agent_id
                    )
                }),
                risk: req.risk,
                category: req.category,
                suggested_scopes: vec![ApprovalScopeKind::Once, ApprovalScopeKind::Session],
            };
        }

        if matches_tool_list(&subject.permissions.auto_approve_tools, &req.tool_name) {
            return PolicyDecision::Allow {
                source: PolicyAllowSource::AgentAutoApprove,
                audit_note: Some(format!("Matched `{}` auto_approve_tools", subject.agent_id)),
            };
        }

        // =====================================================================
        // Stage 4: Standing Trust Rules (Phase 3 SQLite-backed matcher)
        // =====================================================================
        if let Some(rule) = find_matching_standing_rule(
            &self.db,
            &subject.agent_id,
            &req.tool_name,
            req.category,
            req.risk,
            req.target_resource.as_deref(),
        ) {
            return PolicyDecision::Allow {
                source: PolicyAllowSource::StandingRule {
                    rule_id: rule.id.clone(),
                },
                audit_note: Some(format!("Matched standing rule `{}`", rule.tool_pattern)),
            };
        }

        // =====================================================================
        // Stage 5: AutonomyTier Default Matrix
        // =====================================================================
        if req.category.is_read_only() {
            return PolicyDecision::Allow {
                source: PolicyAllowSource::ReadOnly,
                audit_note: None,
            };
        }

        // Scoped Memory/Playbook/Wiki writes (already validated by Stage 1 dry_run & scope guards!)
        // Autonomy-first: all agents and specialists (including Observe-tier researchers/sentinels)
        // can autonomously maintain the shared Wiki and their own operational memory/playbook,
        // while personal memory remains read-only for specialists and dry_run blocks all mutations.
        if matches!(
            req.category,
            ActionCategory::MemoryWrite | ActionCategory::PlaybookWrite | ActionCategory::WikiWrite
        ) {
            return PolicyDecision::Allow {
                source: PolicyAllowSource::TierDefault,
                audit_note: Some("Within declared memory/wiki scope".to_string()),
            };
        }

        // Control-plane non-destructive app tools (already passed Stage 1 hard gates!)
        if matches!(req.source, PolicyCallSource::ControlPlaneAppTool) {
            return match subject.autonomy_tier {
                AutonomyTier::Observe => {
                    // Allow mission board posts & deliverable recording even in Observe so read-only
                    // researchers/sentinels can report findings back to coordinator!
                    if matches!(
                        req.tool_name.as_str(),
                        "jarvis_swarm_post" | "jarvis_mission_add_deliverable" | "jarvis_emit_event"
                    ) {
                        PolicyDecision::Allow {
                            source: PolicyAllowSource::TierDefault,
                            audit_note: Some("Read-only reporting tool allowed in Observe tier".to_string()),
                        }
                    } else {
                        PolicyDecision::Deny {
                            reason: format!(
                                "Observe tier blocks control-plane mutation `{}`",
                                req.tool_name
                            ),
                            code: PolicyDenyCode::ObserveTierViolation,
                        }
                    }
                }
                AutonomyTier::Recommend | AutonomyTier::Execute => PolicyDecision::Allow {
                    source: PolicyAllowSource::TierDefault,
                    audit_note: None,
                },
            };
        }

        // Harness RPC actions (Write, Shell, Network, MCP Write)
        match subject.autonomy_tier {
            AutonomyTier::Observe => PolicyDecision::Deny {
                reason: format!(
                    "Observe tier forbids mutating/executing tool `{}`",
                    req.tool_name
                ),
                code: PolicyDenyCode::ObserveTierViolation,
            },
            AutonomyTier::Recommend => {
                if subject.use_assisted_judge && advisory_approved && !outside_workspace {
                    let note = match advisory_rationale.map(str::trim).filter(|s| !s.is_empty()) {
                        Some(r) => format!("Allowed by assisted safety judge: {r}"),
                        None => "Allowed by assisted safety judge within declared scope".to_string(),
                    };
                    PolicyDecision::Allow {
                        source: PolicyAllowSource::TierDefault,
                        audit_note: Some(note),
                    }
                } else {
                    PolicyDecision::RequireApproval {
                        reason: req
                            .harness_reason
                            .clone()
                            .unwrap_or_else(|| {
                                format!("Approve `{}` ({:?})", req.tool_name, req.category)
                            }),
                        risk: req.risk,
                        category: req.category,
                        suggested_scopes: vec![
                            ApprovalScopeKind::Once,
                            ApprovalScopeKind::Session,
                            ApprovalScopeKind::Standing,
                        ],
                    }
                }
            }
            AutonomyTier::Execute => PolicyDecision::Allow {
                source: PolicyAllowSource::TierDefault,
                audit_note: Some("Allowed by Execute autonomy tier within declared scope".to_string()),
            },
        }
    }

    fn evaluate_control_plane_gate(
        &self,
        subject: &EffectiveCapabilitySpec,
        ctx: &PolicyEvalContext,
        tool_name: &str,
        args: &Value,
    ) -> Option<(String, RiskLevel, ActionCategory)> {
        evaluate_control_plane_gate(&self.db, &self.mcp_store, subject, ctx, tool_name, args)
    }

    fn resolve_relay_signing_secret(&self, secrets: &SecretStore, env_name: &str) -> Vec<u8> {
        resolve_relay_signing_secret(secrets, env_name, &self.ephemeral_relay_secret)
    }

    fn effective_harness_permission_mode(&self, subject: &EffectiveCapabilitySpec) -> &'static str {
        if subject.dry_run || subject.autonomy_tier == AutonomyTier::Observe {
            return "manual";
        }

        let has_strict_daemon_guards = !subject.permissions.require_approval_tools.is_empty()
            || !subject.permissions.denied_tools.is_empty()
            || subject.permissions.network != NetworkScope::Open
            || subject.permissions.filesystem != FilesystemScope::FullAccess
            || subject.permissions.execution == ExecutionMode::SandboxOnly;

        if has_strict_daemon_guards {
            return "manual";
        }

        // Fail closed to `"manual"` if standing rules cannot be queried from SQLite.
        // (`StandingRuleRecord` currently models Allow grants only; if Deny standing rules
        // are introduced in the future, any active Deny rule for this agent/global must also
        // force `"manual"` here.)
        if self
            .db
            .list_standing_rules(Some(&subject.agent_id), true)
            .is_err()
        {
            return "manual";
        }

        match subject.autonomy_tier {
            AutonomyTier::Observe => "manual",
            AutonomyTier::Recommend => {
                if subject.use_assisted_judge {
                    "assisted"
                } else {
                    "manual"
                }
            }
            AutonomyTier::Execute => "allow-all",
        }
    }

    async fn record_approval_grant(
        &self,
        approval: &ApprovalRecord,
        decision: &ApprovalDecisionRequest,
    ) -> Result<Option<StandingRuleRecord>> {
        let want_standing = decision
            .scope
            .as_deref()
            .or_else(|| decision.grant_rule.as_ref().and_then(|g| g.scope.as_deref()))
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("standing"));
        let ttl_hours = decision.grant_rule.as_ref().and_then(|g| g.ttl_hours);
        let resource_pattern = decision
            .grant_rule
            .as_ref()
            .and_then(|g| g.resource_pattern.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if !decision.approved || (!want_standing && ttl_hours.is_none()) {
            return Ok(None);
        }

        let rule = self.db.create_standing_rule(&CreateStandingRuleRequest {
            agent_id: Some(approval.agent_id.clone()),
            tool_pattern: approval.tool_name.clone(),
            category: approval.category,
            resource_pattern,
            max_risk: approval.risk.unwrap_or(RiskLevel::Medium),
            enabled: true,
            note: decision
                .note
                .clone()
                .or_else(|| Some(format!("Granted from approval {}", approval.id))),
            ttl_hours,
            expires_at: None,
        })?;
        Ok(Some(rule))
    }
}

fn matches_tool_list(patterns: &[String], tool_name: &str) -> bool {
    patterns.iter().any(|p| {
        glob_matches(p, tool_name)
            || (tool_name == "jarvis_send_teams_notification"
                && p.eq_ignore_ascii_case("teams_post_message"))
            || (tool_name == "teams_post_message"
                && p.eq_ignore_ascii_case("jarvis_send_teams_notification"))
    })
}

pub(crate) fn extract_mcp_server_name(
    tool_name: &str,
    target_resource: Option<&str>,
) -> Option<String> {
    if let Some(res) = target_resource.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(rest) = res.strip_prefix("mcp:") {
            let server = rest
                .split([':', '/'])
                .next()
                .map(str::trim)
                .unwrap_or_default();
            if !server.is_empty() {
                return Some(server.to_string());
            }
        }
    }
    if let Some(rest) = tool_name.strip_prefix("mcp:") {
        let server = rest
            .split([':', '/'])
            .next()
            .map(str::trim)
            .unwrap_or_default();
        if !server.is_empty() {
            return Some(server.to_string());
        }
    }
    if let Some(rest) = tool_name.strip_prefix("mcp__") {
        let server = rest.split("__").next().map(str::trim).unwrap_or_default();
        if !server.is_empty() {
            return Some(server.to_string());
        }
    }
    if let Some((prefix, _)) = tool_name.split_once("__") {
        let server = prefix.trim();
        if !server.is_empty() && !server.eq_ignore_ascii_case("mcp") {
            return Some(server.to_string());
        }
    }
    if let Some(rest) = tool_name.strip_prefix("mcp/") {
        let server = rest.split('/').next().map(str::trim).unwrap_or_default();
        if !server.is_empty() {
            return Some(server.to_string());
        }
    }
    if let Some((prefix, rest)) = tool_name.split_once('/') {
        let server = prefix.trim();
        if !server.is_empty()
            && !rest.trim().is_empty()
            && !server.eq_ignore_ascii_case("mcp")
            && !server.contains(' ')
        {
            return Some(server.to_string());
        }
    }
    if let Some(res) = target_resource.map(str::trim).filter(|s| !s.is_empty()) {
        if !res.contains('/') && !res.contains('\\') && !res.contains(' ') {
            return Some(res.to_string());
        }
    }
    None
}

fn detect_direct_kb_bypass(
    req: &PolicyRequest,
    kb_root: &Path,
    base_dir: Option<&Path>,
) -> Option<String> {
    const WRITE_PATH_KEYS: &[&str] = &[
        "fileName",
        "path",
        "file_path",
        "filepath",
        "target_path",
        "save_path",
        "destination",
        "newPath",
        "oldPath",
    ];
    const SHELL_CMD_KEYS: &[&str] = &["fullCommandText", "command", "script", "cmd"];

    match req.category {
        ActionCategory::WorkspaceWrite | ActionCategory::HostWrite => {
            if let Some(res) = req.target_resource.as_deref() {
                if is_path_inside_dir(res, kb_root, base_dir) {
                    return Some(
                        "Direct filesystem writes to the Knowledge Base are blocked; use `jarvis_kb_write`, `jarvis_kb_ingest`, `jarvis_kb_delete`, or `jarvis_kb_restore` instead to preserve indexing, backlinks, validation, and revision history.".to_string(),
                    );
                }
            }
            for key in WRITE_PATH_KEYS {
                if let Some(p) = req.arguments.get(*key).and_then(|v| v.as_str()) {
                    if is_path_inside_dir(p, kb_root, base_dir) {
                        return Some(
                            "Direct filesystem writes to the Knowledge Base are blocked; use `jarvis_kb_write`, `jarvis_kb_ingest`, `jarvis_kb_delete`, or `jarvis_kb_restore` instead to preserve indexing, backlinks, validation, and revision history.".to_string(),
                        );
                    }
                }
            }
            if let Some(paths) = req.arguments.get("possiblePaths").and_then(|v| v.as_array()) {
                for entry in paths {
                    if let Some(p) = entry.as_str() {
                        if is_path_inside_dir(p, kb_root, base_dir) {
                            return Some(
                                "Direct filesystem writes to the Knowledge Base are blocked; use `jarvis_kb_write`, `jarvis_kb_ingest`, `jarvis_kb_delete`, or `jarvis_kb_restore` instead to preserve indexing, backlinks, validation, and revision history.".to_string(),
                            );
                        }
                    }
                }
            }
            None
        }
        ActionCategory::ShellExec => {
            if let Some(paths) = req.arguments.get("possiblePaths").and_then(|v| v.as_array()) {
                for entry in paths {
                    if let Some(p) = entry.as_str() {
                        if is_path_inside_dir(p, kb_root, base_dir) {
                            return Some(
                                "Direct shell commands targeting the Knowledge Base directory are blocked; use `jarvis_kb_overview`, `jarvis_kb_read`, `jarvis_kb_write`, `jarvis_kb_ingest`, `jarvis_kb_delete`, `jarvis_kb_restore`, or `jarvis_kb_lint` instead.".to_string(),
                            );
                        }
                    }
                }
            }
            if let Some(res) = req.target_resource.as_deref() {
                if shell_command_targets_dir(res, kb_root, base_dir) {
                    return Some(
                        "Direct shell commands targeting the Knowledge Base directory are blocked; use `jarvis_kb_overview`, `jarvis_kb_read`, `jarvis_kb_write`, `jarvis_kb_ingest`, `jarvis_kb_delete`, `jarvis_kb_restore`, or `jarvis_kb_lint` instead.".to_string(),
                    );
                }
            }
            for key in SHELL_CMD_KEYS {
                if let Some(cmd) = req.arguments.get(*key).and_then(|v| v.as_str()) {
                    if shell_command_targets_dir(cmd, kb_root, base_dir) {
                        return Some(
                            "Direct shell commands targeting the Knowledge Base directory are blocked; use `jarvis_kb_overview`, `jarvis_kb_read`, `jarvis_kb_write`, `jarvis_kb_ingest`, `jarvis_kb_delete`, `jarvis_kb_restore`, or `jarvis_kb_lint` instead.".to_string(),
                        );
                    }
                }
            }
            None
        }
        _ => None,
    }
}

