pub mod agent;
pub mod config;
pub mod events;
pub mod policy;
pub mod protocol;

pub use agent::{
    AgentDefinition, AgentFrontmatter, AgentPermissions, ExecutionMode, FilesystemScope,
    NetworkScope, TriggerSpec, TrustTier,
};
pub use config::JarvisConfig;
pub use events::{BusEvent, CorrelationContext, EventKind};
pub use policy::{PolicyDecision, PolicyEvaluator};
pub use protocol::{
    AgentSummary, ApprovalDecisionRequest, ApprovalRecord, ApprovalStatus, AutomationRecord,
    AutomationRunSummary, ClarificationRecord, CreateMessageRequest, HarnessCapabilities,
    HarnessStatusResponse, HarnessToolSummary, HealthResponse, MessageRecord, RunRecord, RunStatus,
    SubagentRunRecord, SubagentToolCallRecord, ThreadRecord, ToggleAutomationRequest,
    TriggerAgentRequest, UpdateThreadRequest, UpsertAutomationRequest,
};
