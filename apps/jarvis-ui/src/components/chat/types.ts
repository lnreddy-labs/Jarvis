import type { ApprovalDecisionPayload } from "../../lib/client";
import type { ResolvedTheme, ThemePreference } from "../../lib/theme";
import type {
  A2ATaskRecord,
  AgentSummary,
  ApprovalRecord,
  AttachmentRecord,
  BusEvent,
  ClarificationRecord,
  HarnessStatusResponse,
  McpIntegration,
  MessageRecord,
  ProvidersStatusResponse,
  RunRecord,
  SubagentRunRecord,
  SwarmRecord,
  ThreadRecord,
  ThreadUsageResponse,
  ThreadWorkspacePatch,
} from "../../types/jarvis";

export interface ThreadChatProps {
  thread: ThreadRecord | null;
  messages: MessageRecord[];
  threadUsage?: ThreadUsageResponse | null;
  pendingApprovals: ApprovalRecord[];
  pendingClarifications?: ClarificationRecord[];
  streamingText?: string | null;
  reasoningText?: string | null;
  sending: boolean;
  activeRun?: RunRecord | null;
  liveTasks?: A2ATaskRecord[];
  liveEvents?: BusEvent[];
  subagents?: SubagentRunRecord[];
  onInspectSubagent?: (subagentId: string) => void;
  onOpenSubagentMonitor?: () => void;
  linkedSwarm?: SwarmRecord | null;
  onOpenSwarmBoard?: (swarmId?: string) => void;
  onStopSwarm?: (swarmId: string) => Promise<void>;
  harnessStatus?: HarnessStatusResponse | null;
  integrations?: McpIntegration[];
  agents?: AgentSummary[];
  cancelling?: boolean;
  onCancelRun?: (runId: string, threadId?: string) => Promise<void>;
  onOpenThread?: (threadId: string) => void;
  onSendMessage: (
    threadId: string,
    content: string,
    dryRun?: boolean,
    attachments?: AttachmentRecord[],
    targetAgentId?: string | null
  ) => Promise<void>;
  onTriggerAgent: (agentId: string, dryRun?: boolean) => Promise<void>;
  onDecideApproval: (approvalId: string, payload: ApprovalDecisionPayload) => Promise<void>;
  onAnswerClarification?: (
    clarificationId: string,
    payload: { answer?: string; remember?: boolean; dismissed?: boolean }
  ) => Promise<void>;
  onNewChat?: (agentId: string) => Promise<void>;
  onUpdateThread?: (threadId: string, patch: ThreadWorkspacePatch) => Promise<void>;
  splitMode?: boolean;
  isSecondaryPane?: boolean;
  isFocusedPane?: boolean;
  onFocusPane?: () => void;
  allThreads?: ThreadRecord[];
  onChangeThread?: (threadId: string) => void;
  onToggleSplit?: () => void;
  onCloseSplit?: () => void;
  sidebarOpen?: boolean;
  onToggleSidebar?: () => void;
  inspectorOpen?: boolean;
  onToggleInspector?: () => void;
  resolvedTheme?: ResolvedTheme;
  themePreference?: ThemePreference;
  onToggleTheme?: () => void;
  connected?: boolean;
  providerName?: string;
  providersStatus?: ProvidersStatusResponse | null;
  switchingProvider?: boolean;
  refreshingProviders?: boolean;
  onSelectProvider?: (provider: string, model?: string) => Promise<void>;
  onRefreshProviders?: () => Promise<void>;
  preferredName?: string | null;
  onSavePreferredName?: (name: string) => Promise<void> | void;
  voiceRevision?: number;
  onSaveToWiki?: (content: string, title: string, threadId?: string) => Promise<void> | void;
  onOpenWikiLink?: (target: string) => void;
  onOpenFile?: (filePath: string, line?: number) => void;
  linkedWorkCount?: number;
  linkedWorkActiveCount?: number;
  linkedWorkPendingInputCount?: number;
  linkedWorkOpen?: boolean;
  onToggleLinkedWork?: () => void;
  onPromoteToMission?: () => void;
}

export type StreamSegment =
  | { kind: "message"; message: MessageRecord }
  | { kind: "tool-group"; id: string; tools: MessageRecord[] };

export interface VisualEvidenceItem {
  attachment: AttachmentRecord;
  caption: string;
}

export type ComposerPopover = null | "plus" | "usage";
export type PlusMenuView = "root" | "tools" | "mode" | "permissions";

export interface QueuedDraft {
  id: string;
  content: string;
  attachments: AttachmentRecord[];
  targetAgentId: string | null;
  dryRun: boolean;
  swarm: boolean;
}

export interface BrowserHeaderState {
  threadId: string | null;
  stageOpen: boolean;
  running: boolean;
  isAgentBrowsing: boolean;
  activeDomain: string | null;
  liveActionLabel: string | null;
  needsHumanControl: boolean;
  handoffReason: string | null;
  controlOwner: "agent" | "human";
  threadTabCount: number;
}

export interface LinkedSwarmMeta {
  swarm: SwarmRecord;
  status: "active" | "paused" | "completed" | "failed";
  roleLabel: string;
  statsLabel: string;
  blockedCount: number;
  errorCount: number;
  hasActiveWorkers: boolean;
}
