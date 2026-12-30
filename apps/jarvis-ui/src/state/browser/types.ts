import type {
  BrowserControlOwner,
  BrowserHandoffState,
  BrowserStatus,
  BrowserTabInfo,
  ImageAttachment,
} from "../../types/jarvis";

export interface PendingChatScreenshot {
  id: string;
  threadId: string | null;
  attachment: ImageAttachment;
  prompt?: string;
}

export interface ThreadBrowserActivity {
  threadId: string;
  isAgentBrowsing: boolean;
  activeDomain: string | null;
  liveActionLabel: string | null;
  liveActionAgent: string | null;
  liveActionUpdatedAt: number;
  lastTabId: string | null;
  localSnapshots: ImageAttachment[];
}

export interface BrowserState {
  /** Mirror of whether the currently active thread has the Browser tab open */
  stageOpen: boolean;
  /** Mirror of saved browser width */
  stageWidth: number;
  /** Mirror of whether the currently active thread has the Browser tab maximized */
  stageMaximized: boolean;
  autoOpenOnAgentBrowse: boolean;
  pipDismissed: boolean;
  pipDismissedKey: string | null;
  status: BrowserStatus | null;
  /** Global convenience flags (kept for backward compatibility) */
  isAgentBrowsing: boolean;
  activeDomain: string | null;
  liveActionLabel: string | null;
  liveActionAgent: string | null;
  liveActionUpdatedAt: number;
  controlOwner: BrowserControlOwner;
  needsHumanControl: boolean;
  handoffReason: string | null;
  handoffUrl: string | null;
  handoffAgentId: string | null;
  handoffThreadId: string | null;
  handoffTabId: string | null;
  /** Structured per-tab / per-thread active human handoffs */
  handoffs: BrowserHandoffState[];
  /** Per-tab control owner map (`tab_id -> "human"`) */
  tabControlOwners: Record<string, BrowserControlOwner>;
  /** Sorted thread IDs currently set to isolated CDP BrowserContext mode */
  isolatedThreads: string[];
  lastActiveThreadId: string | null;
  byThread: Record<string, ThreadBrowserActivity>;
  controlBusy: boolean;
  popoutBusy: boolean;
  isolationBusy: boolean;
  pendingChatScreenshot: PendingChatScreenshot | null;
}

export interface ThreadBrowserView {
  threadId: string | null;
  stageOpen: boolean;
  running: boolean;
  isAgentBrowsing: boolean;
  activeDomain: string | null;
  liveActionLabel: string | null;
  liveActionAgent: string | null;
  needsHumanControl: boolean;
  handoffReason: string | null;
  handoffUrl: string | null;
  handoffAgentId: string | null;
  handoffTabId: string | null;
  controlOwner: BrowserControlOwner;
  threadTabs: BrowserTabInfo[];
  threadTabCount: number;
  localSnapshots: ImageAttachment[];
  isThreadIsolated: boolean;
}

export interface BrowserViewControlState {
  controlOwner: BrowserControlOwner;
  handoff: BrowserHandoffState | null;
  allHandoffs: BrowserHandoffState[];
}

export interface BackgroundBrowserPiPState {
  visible: boolean;
  targetThreadId: string | null;
  targetTabId: string | null;
  isHandoff: boolean;
  activeDomain: string | null;
  caption: string;
  agentId: string | null;
  pipKey: string;
}
