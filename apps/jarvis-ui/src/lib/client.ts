import type {
  A2ATaskRecord,
  AccountQuotaResponse,
  AddSwarmWorkerRequest,
  AgentRawResponse,
  AgentSummary,
  ApprovalRecord,
  AttachmentRecord,
  AutomationRecord,
  CaptureToWikiRequest,
  CaptureToWikiResponse,
  TodayBriefingResponse,
  BrowserStatus,
  BrowserTabInfo,
  BusEvent,
  ClarificationRecord,
  CopilotAuthStatus,
  CorrelationTrace,
  CreateSwarmRequest,
  EvaluatorMetrics,
  EventRecipesResponse,
  GlobalUsageResponse,
  HarnessStatusResponse,
  HealthResponse,
  ImportDotenvResponse,
  McpConfigResponse,
  McpIntegration,
  MemoryRecord,
  MergeSwarmWorktreeRequest,
  MergeSwarmWorktreeResponse,
  MessageRecord,
  PostSwarmMessageRequest,
  ProvidersStatusResponse,
  RunAuditBundle,
  RunRecord,
  SecretsListResponse,
  SecretSummary,
  SettingsResponse,
  StandingRule,
  SubagentRunRecord,
  SwarmDetailResponse,
  SwarmMessageRecord,
  SwarmRecord,
  SwarmWorkerRecord,
  SwarmWorktreeDiffResponse,
  TaskListSummary,
  TaskRecord,
  TestEventRequest,
  TestEventResponse,
  ThreadRecord,
  ThreadUsageResponse,
  ThreadWorkspacePatch,
  UpdateSettingsRequest,
  UpdateSwarmStatusRequest,
  UpdateSwarmWorkerModelRequest,
  UpdateTaskRequest,
  UpsertAutomationRequest,
  UpsertMcpServerRequest,
  UpsertSecretRequest,
  UsageRange,
  WikiLibrarianRunResponse,
  WikiLintReport,
  WikiOverview,
  WikiPageDetail,
  WikiSearchHit,
  WorkspaceDiffResponse,
  WorkspaceFileResponse,
  WorkspaceTreeResponse,
} from "../types/jarvis";

function getLocalApiToken(): string | null {
  try {
    if (typeof window === "undefined") return null;
    const raw = window.localStorage?.getItem("jarvis_api_token");
    const trimmed = raw?.trim();
    return trimmed ? trimmed : null;
  } catch {
    return null;
  }
}

function resolveDefaultBase(): string {
  if (typeof window !== "undefined") {
    const isTauri = "__TAURI_INTERNALS__" in window || "__TAURI__" in window;
    if (!isTauri) {
      return window.location.origin;
    }
  }
  return "http://127.0.0.1:4789";
}

const DEFAULT_BASE = resolveDefaultBase();

export interface ApprovalDecisionPayload {
  approved: boolean;
  note?: string;
  scope?: "once" | "session";
  edited_args?: Record<string, unknown>;
  grant_rule?: { scope: "once" | "session" | "agent_tool"; ttl_hours?: number };
}

export class JarvisClient {
  constructor(private readonly baseUrl: string = DEFAULT_BASE) {}

  private appendWsToken(url: string): string {
    const token = getLocalApiToken();
    if (!token) return url;
    const sep = url.includes("?") ? "&" : "?";
    return `${url}${sep}token=${encodeURIComponent(token)}`;
  }

  private async request<T>(path: string, init?: RequestInit): Promise<T> {
    const headers = new Headers(init?.headers);
    if (!headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }
    const token = getLocalApiToken();
    if (token && !headers.has("Authorization")) {
      headers.set("Authorization", `Bearer ${token}`);
    }
    const resp = await fetch(`${this.baseUrl}${path}`, {
      ...init,
      headers,
    });
    if (!resp.ok) {
      const text = await resp.text();
      throw new Error(`HTTP ${resp.status}: ${text}`);
    }
    return (await resp.json()) as T;
  }

  health(): Promise<HealthResponse> {
    return this.request("/api/health");
  }

  getSettings(): Promise<SettingsResponse> {
    return this.request("/api/settings");
  }

  updateSettings(patch: UpdateSettingsRequest): Promise<SettingsResponse> {
    return this.request("/api/settings", {
      method: "PATCH",
      body: JSON.stringify(patch),
    });
  }

  listSecrets(): Promise<SecretsListResponse> {
    return this.request("/api/secrets");
  }

  upsertSecret(name: string, payload: UpsertSecretRequest): Promise<SecretSummary> {
    return this.request(`/api/secrets/${encodeURIComponent(name)}`, {
      method: "PUT",
      body: JSON.stringify(payload),
    });
  }

  deleteSecret(name: string): Promise<{ deleted: boolean; name: string }> {
    return this.request(`/api/secrets/${encodeURIComponent(name)}`, {
      method: "DELETE",
    });
  }

  importDotenvSecrets(scrubDotenv = true): Promise<ImportDotenvResponse> {
    return this.request("/api/secrets/import-dotenv", {
      method: "POST",
      body: JSON.stringify({ scrub_dotenv: scrubDotenv }),
    });
  }

  checkCopilotAuthStatus(): Promise<CopilotAuthStatus> {
    return this.request("/api/copilot/auth-status", {
      method: "POST",
    });
  }

  getHarnessStatus(): Promise<HarnessStatusResponse> {
    return this.request("/api/harness/status");
  }

  listProviders(refresh = false): Promise<ProvidersStatusResponse> {
    return this.request(`/api/providers${refresh ? "?refresh=true" : ""}`);
  }

  selectProvider(provider: string, model?: string): Promise<ProvidersStatusResponse> {
    return this.request("/api/providers/select", {
      method: "POST",
      body: JSON.stringify({ provider, model }),
    });
  }

  listAgents(): Promise<AgentSummary[]> {
    return this.request("/api/agents");
  }

  getAgentRaw(agentId: string): Promise<AgentRawResponse> {
    return this.request(`/api/agents/${encodeURIComponent(agentId)}/raw`);
  }

  generateAgent(description: string): Promise<AgentRawResponse> {
    return this.request("/api/agents/generate", {
      method: "POST",
      body: JSON.stringify({ description }),
    });
  }

  saveAgent(agentId: string, raw: string): Promise<{ saved: boolean; id: string; agent: AgentSummary | null }> {
    return this.request(`/api/agents/${encodeURIComponent(agentId)}`, {
      method: "PUT",
      body: JSON.stringify({ raw }),
    });
  }

  deleteAgent(agentId: string): Promise<{ deleted: boolean; id: string }> {
    return this.request(`/api/agents/${encodeURIComponent(agentId)}`, {
      method: "DELETE",
    });
  }

  listAutomations(): Promise<AutomationRecord[]> {
    return this.request("/api/automations");
  }

  createAutomation(payload: UpsertAutomationRequest): Promise<AutomationRecord> {
    return this.request("/api/automations", {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  updateAutomation(
    automationId: string,
    payload: UpsertAutomationRequest
  ): Promise<AutomationRecord> {
    return this.request(`/api/automations/${encodeURIComponent(automationId)}`, {
      method: "PUT",
      body: JSON.stringify(payload),
    });
  }

  toggleAutomation(automationId: string, enabled: boolean): Promise<AutomationRecord> {
    return this.request(`/api/automations/${encodeURIComponent(automationId)}/toggle`, {
      method: "PATCH",
      body: JSON.stringify({ enabled }),
    });
  }

  archiveAutomation(agentId: string, archived: boolean): Promise<AutomationRecord> {
    return this.request(`/api/automations/${encodeURIComponent(agentId)}/archive`, {
      method: "POST",
      body: JSON.stringify({ archived }),
    });
  }

  deleteAutomation(automationId: string): Promise<{ deleted: boolean; id: string }> {
    return this.request(`/api/automations/${encodeURIComponent(automationId)}`, {
      method: "DELETE",
    });
  }

  listAutomationEvents(agentId: string): Promise<{ events: BusEvent[] }> {
    return this.request(`/api/automations/${encodeURIComponent(agentId)}/events`);
  }

  triggerAgent(
    agentId: string,
    prompt?: string,
    threadId?: string,
    dryRun = false,
    attachments?: AttachmentRecord[],
    freshThread?: boolean
  ): Promise<RunRecord> {
    return this.request(`/api/agents/${encodeURIComponent(agentId)}/trigger`, {
      method: "POST",
      body: JSON.stringify({
        prompt,
        thread_id: threadId,
        dry_run: dryRun,
        fresh_thread: freshThread,
        attachments,
      }),
    });
  }

  replayRun(runId: string, dryRun = true): Promise<RunRecord> {
    return this.request(`/api/runs/${encodeURIComponent(runId)}/replay`, {
      method: "POST",
      body: JSON.stringify({ dry_run: dryRun }),
    });
  }

  cancelRun(
    runId: string,
    reason?: string
  ): Promise<{
    run_id: string;
    status: string;
    canceled_run_ids: string[];
    canceled_task_ids: string[];
  }> {
    return this.request(`/api/runs/${encodeURIComponent(runId)}/cancel`, {
      method: "POST",
      body: JSON.stringify({ reason }),
    });
  }

  cancelThreadRuns(
    threadId: string,
    reason?: string
  ): Promise<{
    thread_id: string;
    status: string;
    canceled_run_ids: string[];
    canceled_task_ids: string[];
  }> {
    return this.request(`/api/threads/${encodeURIComponent(threadId)}/cancel`, {
      method: "POST",
      body: JSON.stringify({ reason }),
    });
  }

  listA2ATasks(correlationId?: string): Promise<A2ATaskRecord[]> {
    const qs = correlationId ? `?correlation_id=${encodeURIComponent(correlationId)}` : "";
    return this.request(`/api/a2a/tasks${qs}`);
  }

  listThreads(): Promise<ThreadRecord[]> {
    return this.request("/api/threads");
  }

  createThread(
    agentId: string,
    options?: string | ThreadWorkspacePatch
  ): Promise<ThreadRecord> {
    const payload =
      typeof options === "string"
        ? { agent_id: agentId, title: options }
        : { agent_id: agentId, ...(options ?? {}) };
    return this.request("/api/threads", {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  updateThread(threadId: string, patch: ThreadWorkspacePatch): Promise<ThreadRecord> {
    return this.request(`/api/threads/${encodeURIComponent(threadId)}`, {
      method: "PATCH",
      body: JSON.stringify(patch),
    });
  }

  deleteThread(threadId: string): Promise<{ deleted: boolean; id: string }> {
    return this.request(`/api/threads/${encodeURIComponent(threadId)}`, {
      method: "DELETE",
    });
  }

  listMessages(threadId: string): Promise<MessageRecord[]> {
    return this.request(`/api/threads/${encodeURIComponent(threadId)}/messages`);
  }

  getThreadUsage(threadId: string): Promise<ThreadUsageResponse> {
    return this.request(`/api/threads/${encodeURIComponent(threadId)}/usage`);
  }

  getGlobalUsage(range: UsageRange = "7d"): Promise<GlobalUsageResponse> {
    return this.request(`/api/usage/summary?range=${encodeURIComponent(range)}`);
  }

  getAccountQuota(refresh = false): Promise<AccountQuotaResponse> {
    return this.request(`/api/usage/quota${refresh ? "?refresh=true" : ""}`);
  }

  postMessage(
    threadId: string,
    content: string,
    dryRun = false,
    attachments?: AttachmentRecord[],
    targetAgentId?: string | null
  ): Promise<RunRecord> {
    const trimmedTarget = targetAgentId?.trim() || undefined;
    return this.request(`/api/threads/${encodeURIComponent(threadId)}/messages`, {
      method: "POST",
      body: JSON.stringify({
        content,
        dry_run: dryRun,
        attachments,
        ...(trimmedTarget ? { target_agent_id: trimmedTarget } : {}),
      }),
    });
  }

  getTodayBriefing(): Promise<TodayBriefingResponse> {
    return this.request("/api/today");
  }

  generateTodayBriefing(): Promise<{ run: RunRecord; thread_id: string }> {
    return this.request("/api/today/briefing", { method: "POST", body: JSON.stringify({}) });
  }

  listTasks(params?: {
    status?: string;
    overdue_only?: boolean;
    no_due_date?: boolean;
    limit?: number;
  }): Promise<{ summary: TaskListSummary; tasks: TaskRecord[] }> {
    const qs = new URLSearchParams();
    if (params?.status) qs.set("status", params.status);
    if (params?.overdue_only !== undefined) qs.set("overdue_only", String(params.overdue_only));
    if (params?.no_due_date !== undefined) qs.set("no_due_date", String(params.no_due_date));
    if (params?.limit !== undefined) qs.set("limit", String(params.limit));
    const query = qs.toString();
    return this.request(`/api/tasks${query ? `?${query}` : ""}`);
  }

  updateTask(taskId: string, patch: UpdateTaskRequest): Promise<TaskRecord> {
    return this.request(`/api/tasks/${encodeURIComponent(taskId)}`, {
      method: "PATCH",
      body: JSON.stringify(patch),
    });
  }

  deleteTask(taskId: string): Promise<{ deleted: boolean; id: string }> {
    return this.request(`/api/tasks/${encodeURIComponent(taskId)}`, {
      method: "DELETE",
    });
  }

  captureToWiki(payload: CaptureToWikiRequest): Promise<CaptureToWikiResponse> {
    return this.request("/api/kb/capture", {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  listApprovals(pendingOnly = false): Promise<ApprovalRecord[]> {
    return this.request(`/api/approvals?pending_only=${pendingOnly}`);
  }

  decideApproval(
    approvalId: string,
    payload: ApprovalDecisionPayload
  ): Promise<ApprovalRecord> {
    return this.request(`/api/approvals/${encodeURIComponent(approvalId)}/decide`, {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  listClarifications(pendingOnly = false): Promise<ClarificationRecord[]> {
    return this.request(`/api/clarifications?pending_only=${pendingOnly}`);
  }

  answerClarification(
    clarificationId: string,
    payload: { answer?: string; remember?: boolean; dismissed?: boolean }
  ): Promise<{
    clarification: ClarificationRecord;
    memory_key: string | null;
    resumed_run: RunRecord | null;
  }> {
    return this.request(`/api/clarifications/${encodeURIComponent(clarificationId)}/answer`, {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  listStandingRules(): Promise<StandingRule[]> {
    return this.request("/api/rules");
  }

  revokeStandingRule(ruleId: string): Promise<{ deleted: boolean; id: string }> {
    return this.request(`/api/rules/${encodeURIComponent(ruleId)}`, {
      method: "DELETE",
    });
  }

  listTraces(): Promise<CorrelationTrace[]> {
    return this.request("/api/traces");
  }

  cleanupOrphanedTraces(): Promise<{ deleted_events: number }> {
    return this.request("/api/traces/cleanup", {
      method: "POST",
    });
  }

  getKbOverview(): Promise<WikiOverview> {
    return this.request("/api/kb/overview");
  }

  getKbPage(path: string): Promise<WikiPageDetail> {
    return this.request(`/api/kb/page?path=${encodeURIComponent(path)}`);
  }

  saveKbPage(path: string, content: string, logNote?: string): Promise<WikiPageDetail> {
    return this.request("/api/kb/page", {
      method: "PUT",
      body: JSON.stringify({ path, content, log_note: logNote }),
    });
  }

  deleteKbPage(path: string): Promise<{ deleted: boolean; path: string }> {
    return this.request(`/api/kb/page?path=${encodeURIComponent(path)}`, {
      method: "DELETE",
    });
  }

  ingestKbRaw(payload: {
    title: string;
    source?: string;
    content: string;
    compile_with_jarvis?: boolean;
  }): Promise<{ page: WikiPageDetail; run: RunRecord | null }> {
    return this.request("/api/kb/raw", {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  searchKb(query: string, limit = 20): Promise<{ query: string; results: WikiSearchHit[] }> {
    return this.request("/api/kb/search", {
      method: "POST",
      body: JSON.stringify({ query, limit }),
    });
  }

  lintKb(fixWithJarvis = false): Promise<{ report: WikiLintReport; run: RunRecord | null }> {
    return this.request("/api/kb/lint", {
      method: "POST",
      body: JSON.stringify({ fix_with_jarvis: fixWithJarvis }),
    });
  }

  queryKb(question: string, fileBack = false): Promise<{ run: RunRecord }> {
    return this.request("/api/kb/query", {
      method: "POST",
      body: JSON.stringify({ question, file_back: fileBack }),
    });
  }

  rebuildKbIndex(): Promise<{ index_md: string }> {
    return this.request("/api/kb/rebuild-index", {
      method: "POST",
    });
  }

  runWikiLibrarian(): Promise<WikiLibrarianRunResponse> {
    return this.request("/api/kb/librarian/run", {
      method: "POST",
    });
  }

  listMemory(): Promise<MemoryRecord[]> {
    return this.request("/api/memory");
  }

  saveMemory(scope: string, key: string, value: string): Promise<MemoryRecord> {
    return this.request("/api/memory", {
      method: "POST",
      body: JSON.stringify({ scope, key, value }),
    });
  }

  deleteMemory(id: string): Promise<{ deleted: boolean; id: string }> {
    return this.request(`/api/memory/${encodeURIComponent(id)}`, {
      method: "DELETE",
    });
  }

  listMcpIntegrations(): Promise<McpIntegration[]> {
    return this.request("/api/mcp");
  }

  getMcpConfig(): Promise<McpConfigResponse> {
    return this.request("/api/mcp/config");
  }

  saveMcpConfig(raw: string): Promise<{ path: string; servers: McpIntegration[] }> {
    return this.request("/api/mcp/config", {
      method: "PUT",
      body: JSON.stringify({ raw }),
    });
  }

  createMcpIntegration(payload: UpsertMcpServerRequest): Promise<McpIntegration> {
    return this.request("/api/mcp", {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  updateMcpIntegration(id: string, payload: UpsertMcpServerRequest): Promise<McpIntegration> {
    return this.request(`/api/mcp/${encodeURIComponent(id)}`, {
      method: "PUT",
      body: JSON.stringify(payload),
    });
  }

  toggleMcpIntegration(id: string, enabled: boolean): Promise<McpIntegration> {
    return this.request(`/api/mcp/${encodeURIComponent(id)}`, {
      method: "PATCH",
      body: JSON.stringify({ enabled }),
    });
  }

  deleteMcpIntegration(id: string): Promise<{ deleted: boolean; id: string }> {
    return this.request(`/api/mcp/${encodeURIComponent(id)}`, {
      method: "DELETE",
    });
  }

  checkMcpIntegration(id: string): Promise<McpIntegration> {
    return this.request(`/api/mcp/${encodeURIComponent(id)}/check`, {
      method: "POST",
    });
  }

  getMetrics(): Promise<EvaluatorMetrics> {
    return this.request("/api/metrics");
  }

  listEvents(): Promise<BusEvent[]> {
    return this.request("/api/events");
  }

  getEventRecipes(): Promise<EventRecipesResponse> {
    return this.request("/api/events/recipes");
  }

  sendTestEvent(payload: TestEventRequest): Promise<TestEventResponse> {
    return this.request("/api/events/test", {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  listRuns(): Promise<RunRecord[]> {
    return this.request("/api/runs");
  }

  getRunAuditBundle(runId: string): Promise<RunAuditBundle> {
    return this.request(`/api/runs/${encodeURIComponent(runId)}/audit-bundle`);
  }

  listSubagents(threadId?: string, limit = 120): Promise<SubagentRunRecord[]> {
    const params = new URLSearchParams();
    if (threadId) params.set("thread_id", threadId);
    params.set("limit", String(limit));
    return this.request(`/api/subagents?${params.toString()}`);
  }

  listSwarms(): Promise<SwarmRecord[]> {
    return this.request("/api/swarms");
  }

  getSwarm(swarmId: string): Promise<SwarmDetailResponse> {
    return this.request(`/api/swarms/${encodeURIComponent(swarmId)}`);
  }

  createSwarm(payload: CreateSwarmRequest): Promise<SwarmDetailResponse> {
    return this.request("/api/swarms", {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  addSwarmWorker(
    swarmId: string,
    payload: AddSwarmWorkerRequest
  ): Promise<SwarmWorkerRecord> {
    return this.request(`/api/swarms/${encodeURIComponent(swarmId)}/workers`, {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  postSwarmMessage(
    swarmId: string,
    payload: PostSwarmMessageRequest
  ): Promise<SwarmMessageRecord> {
    return this.request(`/api/swarms/${encodeURIComponent(swarmId)}/messages`, {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  stopSwarm(
    swarmId: string,
    payload?: { reason?: string; status?: string }
  ): Promise<SwarmRecord> {
    return this.request(`/api/swarms/${encodeURIComponent(swarmId)}/stop`, {
      method: "POST",
      body: JSON.stringify(payload ?? {}),
    });
  }

  stopSwarmWorker(
    swarmId: string,
    workerId: string
  ): Promise<SwarmWorkerRecord> {
    return this.request(
      `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}/stop`,
      {
        method: "POST",
      }
    );
  }

  retrySwarmWorker(
    swarmId: string,
    workerId: string,
    instruction?: string
  ): Promise<SwarmWorkerRecord> {
    return this.request(
      `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}/retry`,
      {
        method: "POST",
        body: JSON.stringify({ instruction }),
      }
    );
  }

  getSwarmWorkerDiff(
    swarmId: string,
    workerId: string
  ): Promise<SwarmWorktreeDiffResponse> {
    return this.request(
      `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}/diff`
    );
  }

  mergeSwarmWorkerWorktree(
    swarmId: string,
    workerId: string,
    payload?: MergeSwarmWorktreeRequest
  ): Promise<MergeSwarmWorktreeResponse> {
    return this.request(
      `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}/merge`,
      {
        method: "POST",
        body: JSON.stringify(payload ?? {}),
      }
    );
  }

  updateSwarmWorkerModel(
    swarmId: string,
    workerId: string,
    payload: UpdateSwarmWorkerModelRequest
  ): Promise<SwarmWorkerRecord> {
    return this.request(
      `/api/swarms/${encodeURIComponent(swarmId)}/workers/${encodeURIComponent(workerId)}/model`,
      {
        method: "PATCH",
        body: JSON.stringify(payload),
      }
    );
  }

  updateSwarmStatus(
    swarmId: string,
    status: UpdateSwarmStatusRequest["status"]
  ): Promise<SwarmRecord> {
    const body: UpdateSwarmStatusRequest = { status };
    return this.request(`/api/swarms/${encodeURIComponent(swarmId)}`, {
      method: "PATCH",
      body: JSON.stringify(body),
    });
  }

  deleteSwarm(swarmId: string): Promise<{ deleted: boolean; id?: string }> {
    return this.request(`/api/swarms/${encodeURIComponent(swarmId)}`, {
      method: "DELETE",
    });
  }

  pickWorkspaceFolder(
    initialDir?: string | null,
    title?: string
  ): Promise<{ path: string | null; canceled: boolean }> {
    return this.request("/api/workspace/pick-folder", {
      method: "POST",
      body: JSON.stringify({
        initial_dir: initialDir || undefined,
        title: title || undefined,
      }),
    });
  }

  getWorkspaceTree(
    root?: string | null,
    path?: string,
    showHidden = false
  ): Promise<WorkspaceTreeResponse> {
    const params = new URLSearchParams();
    if (root) params.set("root", root);
    if (path) params.set("path", path);
    if (showHidden) params.set("show_hidden", "true");
    return this.request(`/api/workspace/tree?${params.toString()}`);
  }

  getWorkspaceFile(root: string | null | undefined, path: string): Promise<WorkspaceFileResponse> {
    const params = new URLSearchParams();
    if (root) params.set("root", root);
    params.set("path", path);
    return this.request(`/api/workspace/file?${params.toString()}`);
  }

  getWorkspaceDiff(root: string | null | undefined, path: string): Promise<WorkspaceDiffResponse> {
    const params = new URLSearchParams();
    if (root) params.set("root", root);
    params.set("path", path);
    return this.request(`/api/workspace/diff?${params.toString()}`);
  }

  getBrowserStatus(): Promise<BrowserStatus> {
    return this.request("/api/browser/status");
  }

  startSharedBrowser(): Promise<BrowserStatus> {
    return this.request("/api/browser/start", { method: "POST" });
  }

  stopSharedBrowser(): Promise<BrowserStatus> {
    return this.request("/api/browser/stop", { method: "POST" });
  }

  newBrowserTab(url?: string): Promise<BrowserTabInfo> {
    return this.request("/api/browser/tabs", {
      method: "POST",
      body: JSON.stringify({ url }),
    });
  }

  activateBrowserTab(id: string): Promise<BrowserStatus> {
    return this.request(`/api/browser/tabs/${encodeURIComponent(id)}/activate`, {
      method: "POST",
    });
  }

  closeBrowserTab(id: string): Promise<BrowserStatus> {
    return this.request(`/api/browser/tabs/${encodeURIComponent(id)}`, {
      method: "DELETE",
    });
  }

  getBrowserWebSocketUrl(targetId: string): string {
    const url = this.baseUrl.replace(/^http/, "ws") + `/ws/browser/${encodeURIComponent(targetId)}`;
    return this.appendWsToken(url);
  }

  connectEventStream(
    onEvent: (event: BusEvent) => void,
    onStateChange?: (connected: boolean) => void
  ): () => void {
    const baseWsUrl = this.baseUrl.replace(/^http/, "ws") + "/ws";
    let closed = false;
    let ws: WebSocket | null = null;
    let retryTimer: number | undefined;

    const connect = () => {
      if (closed) return;
      ws = new WebSocket(this.appendWsToken(baseWsUrl));
      ws.onopen = () => onStateChange?.(true);
      ws.onclose = () => {
        onStateChange?.(false);
        if (!closed) {
          retryTimer = window.setTimeout(connect, 2500);
        }
      };
      ws.onerror = () => ws?.close();
      ws.onmessage = (msg) => {
        try {
          const parsed = JSON.parse(String(msg.data)) as BusEvent;
          onEvent(parsed);
        } catch {
          // ignore malformed frames
        }
      };
    };

    connect();

    return () => {
      closed = true;
      if (retryTimer !== undefined) window.clearTimeout(retryTimer);
      ws?.close();
    };
  }
}

export const jarvisClient = new JarvisClient();
