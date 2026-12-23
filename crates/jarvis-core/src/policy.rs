use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Canonical autonomy tier governing how much independent action an agent or Mission may take.
///
/// Phase 1/2 stores & round-trips this tier on specialists and Missions; Phase 3 activates
/// standing trust rules and remote approval relays on top of this same contract.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyTier {
    /// Read-only inspection, search, recall, and reporting.
    /// All mutations, shell execution, and external notifications are hard-denied.
    Observe = 0,
    /// Default tier: reads + own-scope memory/worktree drafts allowed;
    /// host writes, shell exec, external mutations, and notifications require approval.
    Recommend = 1,
    /// Autonomous execution within declared AgentPermissions + allowed MCPs + budget.
    /// Destructive control-plane ops, disabled MCPs, and `require_approval_tools` still pause.
    Execute = 2,
}

impl Default for AutonomyTier {
    fn default() -> Self {
        Self::Recommend
    }
}

impl AutonomyTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Recommend => "recommend",
            Self::Execute => "execute",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "observe" => Self::Observe,
            "execute" => Self::Execute,
            _ => Self::Recommend,
        }
    }

    /// Maps legacy `permission_mode` strings (`"manual" | "assisted" | "allow-all"`)
    /// to an `AutonomyTier` while preserving existing UX.
    pub fn from_legacy_permission_mode(mode: &str) -> Self {
        match mode.trim().to_ascii_lowercase().as_str() {
            "allow-all" | "allow_all" | "autopilot" | "auto" => Self::Execute,
            "observe" | "read-only" | "read_only" => Self::Observe,
            _ => Self::Recommend,
        }
    }

    /// Returns the narrower (safer) of two autonomy tiers.
    pub fn narrow(self, bound: Self) -> Self {
        self.min(bound)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ActionCategory {
    Read,
    MemoryWrite,
    WikiWrite,
    PlaybookWrite,
    WorkspaceWrite,
    HostWrite,
    ShellExec,
    NetworkFetch,
    McpRead,
    McpWrite,
    ExternalNotify,
    ControlPlaneRead,
    ControlPlaneMutate,
    ControlPlaneDestructive,
    WorktreeMerge,
}

impl ActionCategory {
    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::Read | Self::ControlPlaneRead | Self::McpRead
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Low = 0,
    Medium = 1,
    High = 2,
    Critical = 3,
}

impl Default for RiskLevel {
    fn default() -> Self {
        Self::Medium
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalScopeKind {
    Once,
    Session,
    /// Phase 3: persisted standing rule in SQLite `standing_rules`.
    Standing,
}

/// Serializable description of an action being evaluated by `PolicyEngine`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PolicyAction {
    pub tool_name: String,
    pub category: ActionCategory,
    #[serde(default)]
    pub risk: RiskLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_resource: Option<String>,
    #[serde(default)]
    pub outside_workspace: bool,
    #[serde(default)]
    pub is_control_plane: bool,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PolicyAllowSource {
    ReadOnly,
    TierDefault,
    AgentAutoApprove,
    SessionGrant,
    StandingRule { rule_id: String },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PolicyDenyCode {
    ObserveTierViolation,
    DryRunMutationBlocked,
    ToolExplicitlyDenied,
    FilesystemScopeViolation,
    ExecutionScopeViolation,
    NetworkScopeViolation,
    DisabledMcpBoundary,
    MemoryScopeViolation,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PolicyDecision {
    Allow {
        source: PolicyAllowSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audit_note: Option<String>,
    },
    RequireApproval {
        reason: String,
        risk: RiskLevel,
        category: ActionCategory,
        #[serde(default)]
        suggested_scopes: Vec<ApprovalScopeKind>,
    },
    Deny {
        reason: String,
        code: PolicyDenyCode,
    },
}

/// Phase 3 standing trust rule record (`GET /api/rules` returns `[]` in Phase 1/2, live records in Phase 3).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StandingRuleRecord {
    pub id: String,
    /// `None` applies to any specialist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Exact tool name or glob (e.g. `"mcp:jira:add_comment"`).
    pub tool_pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<ActionCategory>,
    /// Optional path, domain, or channel glob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_pattern: Option<String>,
    #[serde(default)]
    pub max_risk: RiskLevel,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_matched_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub match_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateStandingRuleRequest {
    #[serde(default)]
    pub agent_id: Option<String>,
    pub tool_pattern: String,
    #[serde(default)]
    pub category: Option<ActionCategory>,
    #[serde(default)]
    pub resource_pattern: Option<String>,
    #[serde(default)]
    pub max_risk: RiskLevel,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub ttl_hours: Option<u64>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateStandingRuleRequest {
    #[serde(default)]
    pub tool_pattern: Option<String>,
    #[serde(default)]
    pub category: Option<ActionCategory>,
    #[serde(default)]
    pub resource_pattern: Option<String>,
    #[serde(default)]
    pub max_risk: Option<RiskLevel>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

/// Audit record emitted when `PolicyEngine` evaluates an action (carried on `PolicyDecisionRecorded`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutonomyDecisionAuditRecord {
    pub id: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    pub autonomy_tier: AutonomyTier,
    pub tool_name: String,
    pub category: ActionCategory,
    pub risk: RiskLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_resource: Option<String>,
    pub decision: PolicyDecision,
    pub created_at: DateTime<Utc>,
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn autonomy_tier_serde_and_ordering() {
        assert_eq!(
            serde_json::to_value(AutonomyTier::Observe).unwrap(),
            json!("observe")
        );
        assert_eq!(
            serde_json::to_value(AutonomyTier::Recommend).unwrap(),
            json!("recommend")
        );
        assert_eq!(
            serde_json::to_value(AutonomyTier::Execute).unwrap(),
            json!("execute")
        );

        let parsed: AutonomyTier = serde_json::from_value(json!("observe")).unwrap();
        assert_eq!(parsed, AutonomyTier::Observe);
        assert_eq!(AutonomyTier::default(), AutonomyTier::Recommend);

        assert!(AutonomyTier::Observe < AutonomyTier::Recommend);
        assert!(AutonomyTier::Recommend < AutonomyTier::Execute);
        assert_eq!(
            AutonomyTier::Execute.narrow(AutonomyTier::Recommend),
            AutonomyTier::Recommend
        );
        assert_eq!(
            AutonomyTier::Observe.narrow(AutonomyTier::Execute),
            AutonomyTier::Observe
        );
        assert_eq!(
            AutonomyTier::from_legacy_permission_mode("allow-all"),
            AutonomyTier::Execute
        );
        assert_eq!(
            AutonomyTier::from_legacy_permission_mode("assisted"),
            AutonomyTier::Recommend
        );
        assert_eq!(
            AutonomyTier::from_legacy_permission_mode("manual"),
            AutonomyTier::Recommend
        );
    }

    #[test]
    fn policy_decision_round_trip() {
        let decision = PolicyDecision::Allow {
            source: PolicyAllowSource::StandingRule {
                rule_id: "rule-42".into(),
            },
            audit_note: Some("matched standing rule".into()),
        };
        let v = serde_json::to_value(&decision).unwrap();
        assert_eq!(v["outcome"], "allow");
        let back: PolicyDecision = serde_json::from_value(v).unwrap();
        assert_eq!(back, decision);

        let deny = PolicyDecision::Deny {
            reason: "observe tier cannot execute shell".into(),
            code: PolicyDenyCode::ObserveTierViolation,
        };
        let dv = serde_json::to_value(&deny).unwrap();
        assert_eq!(dv["outcome"], "deny");
        assert_eq!(dv["code"], "observe_tier_violation");
        let back_deny: PolicyDecision = serde_json::from_value(dv).unwrap();
        assert_eq!(back_deny, deny);
    }
}
