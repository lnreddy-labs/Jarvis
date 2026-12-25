use anyhow::Result;
use async_trait::async_trait;
use jarvis_core::{
    ContextRequest, ContextZone, ContinuityEntity, ContinuityInjectionRecord, ContinuityMemory,
    ContinuityPreviewRequest, ContinuityPreviewResponse, ContinuityQuery, ContinuitySignal,
    ContinuityStateBrief, IngestOutcome, InjectionProfile, MaintenanceReport,
    RenderedContextInjection, ResolvedContext, ScoredMemory, UpdateContinuityMemoryRequest,
    UpsertContinuityMemory,
};

#[async_trait]
pub trait ContinuityPort: Send + Sync {
    async fn resolve_context(&self, req: &ContextRequest) -> Result<ResolvedContext>;
    fn render_injection(
        &self,
        resolved: &ResolvedContext,
        profile: InjectionProfile,
        budget_tokens: usize,
    ) -> RenderedContextInjection;
    async fn prepare_injection(&self, req: &ContextRequest) -> Result<RenderedContextInjection>;
    async fn ingest_signal(&self, signal: ContinuitySignal) -> Result<IngestOutcome>;
    async fn remember(&self, input: UpsertContinuityMemory) -> Result<ContinuityMemory>;
    async fn update_memory(
        &self,
        id: &str,
        patch: UpdateContinuityMemoryRequest,
    ) -> Result<Option<ContinuityMemory>>;
    async fn forget(&self, id: &str) -> Result<bool>;
    async fn recall(&self, query: &ContinuityQuery) -> Result<Vec<ScoredMemory>>;
    async fn list_memories(&self, query: &ContinuityQuery) -> Result<Vec<ContinuityMemory>>;
    async fn list_open_loops(
        &self,
        zone: Option<ContextZone>,
        include_resolved: bool,
    ) -> Result<Vec<ContinuityMemory>>;
    async fn resolve_open_loop(
        &self,
        memory_id: &str,
        resolution_note: Option<&str>,
    ) -> Result<Option<ContinuityMemory>>;
    async fn list_entities(
        &self,
        zone: Option<ContextZone>,
        kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ContinuityEntity>>;
    async fn get_continuity_brief(
        &self,
        zone: Option<ContextZone>,
        scope: Option<&str>,
    ) -> Result<ContinuityStateBrief>;
    async fn preview_resolution(
        &self,
        req: ContinuityPreviewRequest,
    ) -> Result<ContinuityPreviewResponse>;
    async fn list_run_provenance(&self, run_id: &str) -> Result<Vec<ContinuityInjectionRecord>>;
    async fn run_maintenance_tick(&self, sync_wiki: bool) -> Result<MaintenanceReport>;
}
