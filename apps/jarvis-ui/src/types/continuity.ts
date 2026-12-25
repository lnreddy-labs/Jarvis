export type MemoryCategory =
  | "identity"
  | "episodic"
  | "semantic"
  | "goal"
  | "procedural";

export type MemoryStatus =
  | "active"
  | "superseded"
  | "resolved"
  | "archived"
  | "contested";

export type MemoryVisibility = "orchestrator" | "workforce" | "specialist_only";

export type ContextZone = "global" | "enterprise" | "personal";

export type InjectionProfile =
  | "orchestrator_full"
  | "orchestrator_delta"
  | "specialist_scoped"
  | "swarm_worker_minimal"
  | "spoken_executive";

export interface ContinuityMemory {
  id: string;
  category: MemoryCategory;
  subtype: string;
  zone: ContextZone;
  scope: string;
  visibility: MemoryVisibility;
  title: string;
  content: string;
  tags: string[];
  structured: Record<string, unknown>;
  status: MemoryStatus;
  superseded_by_id?: string | null;
  pinned: boolean;
  confidence: number;
  salience: number;
  evidence_count: number;
  access_count: number;
  observed_at: string;
  valid_from: string;
  valid_to?: string | null;
  due_at?: string | null;
  last_accessed_at?: string | null;
  source_kind: string;
  source_thread_id?: string | null;
  source_run_id?: string | null;
  source_mission_id?: string | null;
  wiki_path?: string | null;
  created_at: string;
  updated_at: string;
}

export interface ScoredMemory {
  memory: ContinuityMemory;
  score: number;
  fts_score: number;
  entity_score: number;
  recency_score: number;
  salience_score: number;
  urgency_score: number;
  matched_entities: string[];
}

export interface ContinuityEntity {
  id: string;
  slug: string;
  kind: string;
  name: string;
  aliases: string[];
  zone: ContextZone;
  scope: string;
  summary: string;
  last_seen_at: string;
  updated_at: string;
}

export interface ContinuityEdge {
  id: string;
  from_kind: string;
  from_id: string;
  relation: string;
  to_kind: string;
  to_id: string;
  weight: number;
  created_at: string;
}

export interface ContinuitySnapshot {
  snapshot_key: string;
  zone: ContextZone;
  scope: string;
  content_md: string;
  token_estimate: number;
  source_cursor_ts?: string | null;
  stale: boolean;
  updated_at: string;
}

export interface ContinuitySignalRecord {
  id: string;
  event_id: string;
  source_kind: string;
  thread_id?: string | null;
  run_id?: string | null;
  agent_id?: string | null;
  status: string;
  extracted_count: number;
  error?: string | null;
  created_at: string;
  processed_at?: string | null;
}

export interface ContinuityInjectionRecord {
  id: string;
  run_id?: string | null;
  thread_id?: string | null;
  agent_id: string;
  profile: InjectionProfile;
  memory_ids: string[];
  snapshot_keys: string[];
  token_estimate: number;
  latency_ms: number;
  created_at: string;
}

export interface UpsertContinuityMemory {
  category: MemoryCategory;
  subtype: string;
  zone: ContextZone;
  scope: string;
  visibility?: MemoryVisibility | null;
  title: string;
  content: string;
  tags?: string[];
  structured?: Record<string, unknown> | null;
  pinned?: boolean | null;
  confidence?: number | null;
  salience?: number | null;
  due_at?: string | null;
  source_kind?: string | null;
  source_thread_id?: string | null;
  source_run_id?: string | null;
  source_mission_id?: string | null;
  wiki_path?: string | null;
  supersedes_id?: string | null;
}

export interface UpdateContinuityMemoryRequest {
  title?: string | null;
  content?: string | null;
  category?: MemoryCategory | null;
  subtype?: string | null;
  zone?: ContextZone | null;
  scope?: string | null;
  visibility?: MemoryVisibility | null;
  tags?: string[] | null;
  status?: MemoryStatus | null;
  pinned?: boolean | null;
  salience?: number | null;
  due_at?: string | null;
  wiki_path?: string | null;
}

export interface LiveOperationalSummary {
  open_tasks_count: number;
  overdue_tasks: string[];
  due_soon_tasks: string[];
  active_missions: string[];
  pending_approvals_count: number;
  pending_clarifications_count: number;
}

export interface TemporalCue {
  local_time_label: string;
  hours_since_last_interaction?: number | null;
  stale_open_loops_count: number;
  upcoming_deadlines_count: number;
}

export interface ResolvedContext {
  profile: InjectionProfile;
  zone: ContextZone;
  temporal: TemporalCue;
  snapshots: ContinuitySnapshot[];
  memories: ScoredMemory[];
  open_loops: ScoredMemory[];
  entities: ContinuityEntity[];
  live_overlay: LiveOperationalSummary;
  resolution_ms: number;
}

export interface RenderedContextInjection {
  prompt_block: string;
  token_estimate: number;
  memory_ids: string[];
  snapshot_keys: string[];
  profile: InjectionProfile;
  latency_ms: number;
  provenance_id?: string | null;
}

export interface ContinuityStateBrief {
  zone?: ContextZone | null;
  counts_by_category: Record<string, number>;
  active_open_loops_count: number;
  entities_count: number;
  snapshots_count: number;
  identity_summary?: string | null;
  active_work_summary?: string | null;
  top_open_loops: ContinuityMemory[];
  recent_decisions: ContinuityMemory[];
  last_maintenance_at?: string | null;
}

export interface ContinuityPreviewRequest {
  prompt: string;
  agent_id?: string;
  thread_id?: string;
  zone?: ContextZone;
  profile?: InjectionProfile;
  budget_tokens?: number;
}

export interface ContinuityPreviewResponse {
  resolved: ResolvedContext;
  rendered: RenderedContextInjection;
}

export interface MaintenanceReport {
  decayed_count: number;
  stale_loops_bumped: number;
  snapshots_refreshed: number;
  wiki_pages_synced: number;
  ran_at: string;
}

export interface ContinuityStateQueryParams {
  zone?: ContextZone;
  scope?: string;
}

export interface ContinuityMemoriesQueryParams {
  category?: MemoryCategory;
  zone?: ContextZone;
  scope?: string;
  status?: MemoryStatus;
  q?: string;
  limit?: number;
}

export interface ContinuityOpenLoopsQueryParams {
  zone?: ContextZone;
  include_resolved?: boolean;
}

export interface ContinuityEntitiesQueryParams {
  zone?: ContextZone;
  kind?: string;
  limit?: number;
}

export interface ContinuityMaintenanceRequest {
  sync_wiki?: boolean;
}
