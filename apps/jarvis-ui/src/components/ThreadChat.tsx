import React, { useEffect, useRef, useState } from "react";
import type { ApprovalDecisionPayload } from "../lib/client";
import type {
  A2ATaskRecord,
  ApprovalRecord,
  BusEvent,
  ClarificationRecord,
  HarnessStatusResponse,
  ImageAttachment,
  McpIntegration,
  MessageRecord,
  ProvidersStatusResponse,
  RunRecord,
  SubagentRunRecord,
  ThreadAgentMode,
  ThreadPermissionMode,
  ThreadRecord,
  ThreadWorkspacePatch,
} from "../types/jarvis";
import { ApprovalCard } from "./ApprovalCard";
import { ClarificationCard } from "./ClarificationCard";
import { LiveActivityCard } from "./LiveActivityCard";
import { MarkdownBody } from "./MarkdownBody";
import { ProviderSwitcher } from "./ProviderSwitcher";
import { InlineSubagentStrip } from "./SubagentMonitor";
import { ToolStepCard } from "./ToolStepCard";

interface SpeechRecognitionAlternativeLike {
  transcript: string;
}

interface SpeechRecognitionResultLike {
  isFinal: boolean;
  length: number;
  [index: number]: SpeechRecognitionAlternativeLike;
}

interface SpeechRecognitionEventLike {
  resultIndex: number;
  results: {
    length: number;
    [index: number]: SpeechRecognitionResultLike;
  };
}

interface SpeechRecognitionLike {
  lang: string;
  interimResults: boolean;
  continuous: boolean;
  onresult: ((event: SpeechRecognitionEventLike) => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
  onend: (() => void) | null;
  start: () => void;
  stop: () => void;
}

type SpeechRecognitionCtor = new () => SpeechRecognitionLike;

function getSpeechRecognitionCtor(): SpeechRecognitionCtor | null {
  if (typeof window === "undefined") return null;
  const w = window as unknown as {
    SpeechRecognition?: SpeechRecognitionCtor;
    webkitSpeechRecognition?: SpeechRecognitionCtor;
  };
  return w.SpeechRecognition ?? w.webkitSpeechRecognition ?? null;
}

interface ThreadChatProps {
  thread: ThreadRecord | null;
  messages: MessageRecord[];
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
  harnessStatus?: HarnessStatusResponse | null;
  integrations?: McpIntegration[];
  cancelling?: boolean;
  onCancelRun?: (runId: string, threadId?: string) => Promise<void>;
  onOpenThread?: (threadId: string) => void;
  onSendMessage: (
    threadId: string,
    content: string,
    dryRun?: boolean,
    attachments?: ImageAttachment[]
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
  allThreads?: ThreadRecord[];
  onChangeThread?: (threadId: string) => void;
  onToggleSplit?: () => void;
  onCloseSplit?: () => void;
  sidebarOpen?: boolean;
  onToggleSidebar?: () => void;
  inspectorOpen?: boolean;
  onToggleInspector?: () => void;
  connected?: boolean;
  providerName?: string;
  providersStatus?: ProvidersStatusResponse | null;
  switchingProvider?: boolean;
  refreshingProviders?: boolean;
  onSelectProvider?: (provider: string, model?: string) => Promise<void>;
  onRefreshProviders?: () => Promise<void>;
}

const MAX_ATTACHMENTS = 4;
const MAX_FILE_BYTES = 8 * 1024 * 1024;
const SUPPORTED_IMAGE_TYPES = new Set([
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
]);

const DEFAULT_HARNESS_TOOLS = [
  "powershell",
  "view",
  "create",
  "edit",
  "glob",
  "grep",
  "web_fetch",
  "task",
  "skill",
];

function formatHarnessLabel(harness?: string | null): string {
  if (!harness) return "Copilot SDK";
  const normalized = harness.toLowerCase();
  if (normalized.includes("copilot")) return "Copilot SDK";
  return harness;
}

function getPathBasename(fullPath?: string | null): string {
  if (!fullPath) return "Default";
  const trimmed = fullPath.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return fullPath.trim() || "Default";
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  if (parts.length === 0) return trimmed;
  return parts[parts.length - 1];
}

const QUICK_PROMPTS = [
  {
    label: "Inspect this codebase",
    prompt:
      "Inspect the project structure in this working directory and summarize the architecture and key entry points.",
  },
  {
    label: "Run a command & summarize",
    prompt:
      "Run git status and recent commits in this working directory and summarize the current state.",
  },
  {
    label: "Open browser for timesheet",
    prompt:
      "Use Playwright to open the browser and help me review and complete my timesheet.",
  },
  {
    label: "Review recent git changes",
    prompt:
      "Review recent git commits and uncommitted diffs in this workspace and flag any issues or follow-ups.",
  },
];

function readFileAsAttachment(file: File): Promise<ImageAttachment | null> {
  return new Promise((resolve) => {
    if (!SUPPORTED_IMAGE_TYPES.has(file.type) || file.size > MAX_FILE_BYTES) {
      resolve(null);
      return;
    }
    const reader = new FileReader();
    reader.onload = () => {
      const dataUrl = typeof reader.result === "string" ? reader.result : "";
      if (!dataUrl.startsWith("data:image/")) {
        resolve(null);
        return;
      }
      resolve({
        id:
          typeof crypto !== "undefined" && "randomUUID" in crypto
            ? crypto.randomUUID()
            : `${Date.now()}-${Math.random().toString(36).slice(2)}`,
        mime_type: file.type,
        data_url: dataUrl,
        label: file.name || "Pasted screenshot",
        source: "user_upload",
      });
    };
    reader.onerror = () => resolve(null);
    reader.readAsDataURL(file);
  });
}

export const ThreadChat: React.FC<ThreadChatProps> = ({
  thread,
  messages,
  pendingApprovals,
  pendingClarifications = [],
  streamingText = null,
  reasoningText = null,
  sending,
  activeRun = null,
  liveTasks = [],
  liveEvents = [],
  subagents = [],
  onInspectSubagent,
  onOpenSubagentMonitor,
  harnessStatus = null,
  integrations = [],
  cancelling = false,
  onCancelRun,
  onOpenThread,
  onSendMessage,
  onTriggerAgent,
  onDecideApproval,
  onAnswerClarification,
  onNewChat,
  onUpdateThread,
  splitMode = false,
  isSecondaryPane = false,
  allThreads = [],
  onChangeThread,
  onToggleSplit,
  onCloseSplit,
  sidebarOpen = true,
  onToggleSidebar,
  inspectorOpen = false,
  onToggleInspector,
  connected = true,
  providerName = "...",
  providersStatus = null,
  switchingProvider = false,
  refreshingProviders = false,
  onSelectProvider,
  onRefreshProviders,
}) => {
  const [draft, setDraft] = useState("");
  const [dryRunMode, setDryRunMode] = useState(false);
  const [pendingImages, setPendingImages] = useState<ImageAttachment[]>([]);
  const [attachmentError, setAttachmentError] = useState<string | null>(null);
  const [isDragging, setIsDragging] = useState(false);
  const [lightboxImage, setLightboxImage] = useState<ImageAttachment | null>(null);
  const [stopArmed, setStopArmed] = useState(false);
  const [isListening, setIsListening] = useState(false);
  const [editingDir, setEditingDir] = useState(false);
  const [dirDraft, setDirDraft] = useState("");
  const [savingWorkspace, setSavingWorkspace] = useState(false);

  const bottomRef = useRef<HTMLDivElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const dirInputRef = useRef<HTMLInputElement>(null);
  const recognitionRef = useRef<SpeechRecognitionLike | null>(null);
  const voiceBaseDraftRef = useRef<string>("");
  const speechSupported = Boolean(getSpeechRecognitionCtor());
  const isBusy = sending || Boolean(activeRun);

  // Auto-size textarea smoothly up to max-height
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 180)}px`;
  }, [draft]);

  // Brief tap-guard prevents a fast double-tap on Send from immediately canceling the run
  useEffect(() => {
    if (!activeRun?.id && !sending) {
      setStopArmed(false);
      return;
    }
    setStopArmed(false);
    const timer = window.setTimeout(() => setStopArmed(true), 200);
    return () => window.clearTimeout(timer);
  }, [activeRun?.id, sending]);

  // Stop voice recognition & reset inline directory edit on unmount or thread switch
  useEffect(() => {
    setEditingDir(false);
    return () => {
      recognitionRef.current?.stop();
      recognitionRef.current = null;
      setIsListening(false);
    };
  }, [thread?.id]);

  useEffect(() => {
    if (editingDir) {
      dirInputRef.current?.focus();
      dirInputRef.current?.select();
    }
  }, [editingDir]);

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [
    messages.length,
    pendingApprovals.length,
    pendingClarifications.length,
    activeRun?.id,
    liveTasks.length,
    streamingText,
  ]);

  const toggleVoiceInput = () => {
    const Ctor = getSpeechRecognitionCtor();
    if (!Ctor) return;

    if (isListening && recognitionRef.current) {
      recognitionRef.current.stop();
      recognitionRef.current = null;
      setIsListening(false);
      return;
    }

    try {
      const rec = new Ctor();
      rec.lang = typeof navigator !== "undefined" ? navigator.language || "en-US" : "en-US";
      rec.interimResults = true;
      rec.continuous = false;
      voiceBaseDraftRef.current = draft.trim();

      rec.onresult = (event) => {
        let spoken = "";
        for (let i = 0; i < event.results.length; i++) {
          const piece = event.results[i]?.[0]?.transcript ?? "";
          if (piece) spoken += piece;
        }
        const prefix = voiceBaseDraftRef.current;
        setDraft(prefix ? `${prefix} ${spoken.trim()}` : spoken.trim());
      };

      rec.onerror = () => {
        recognitionRef.current = null;
        setIsListening(false);
      };

      rec.onend = () => {
        recognitionRef.current = null;
        setIsListening(false);
      };

      recognitionRef.current = rec;
      setIsListening(true);
      rec.start();
    } catch {
      recognitionRef.current = null;
      setIsListening(false);
    }
  };

  useEffect(() => {
    if (!lightboxImage) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setLightboxImage(null);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [lightboxImage]);

  const addImageFiles = async (files: FileList | File[]) => {
    setAttachmentError(null);
    const list = Array.from(files);
    const imageFiles = list.filter((f) => f.type.startsWith("image/"));
    if (imageFiles.length === 0) return;

    const results = await Promise.all(imageFiles.map(readFileAsAttachment));
    const accepted = results.filter((a): a is ImageAttachment => a !== null);

    if (accepted.length < imageFiles.length) {
      setAttachmentError("Only PNG, JPEG, WEBP, or GIF images under 8 MB are supported.");
    }

    if (accepted.length > 0) {
      setPendingImages((prev) => [...prev, ...accepted].slice(0, MAX_ATTACHMENTS));
    }
  };

  const handleFileChange = async (e: React.ChangeEvent<HTMLInputElement>) => {
    if (e.target.files && e.target.files.length > 0) {
      await addImageFiles(e.target.files);
      e.target.value = "";
    }
  };

  const handlePaste = async (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const items = Array.from(e.clipboardData?.items ?? []);
    const files: File[] = [];
    for (const item of items) {
      if (item.type.startsWith("image/")) {
        const f = item.getAsFile();
        if (f) files.push(f);
      }
    }
    if (files.length > 0) {
      e.preventDefault();
      await addImageFiles(files);
    }
  };

  const handleDragOver = (e: React.DragEvent<HTMLDivElement>) => {
    if (Array.from(e.dataTransfer.types).includes("Files")) {
      e.preventDefault();
      setIsDragging(true);
    }
  };

  const handleDragLeave = (e: React.DragEvent<HTMLDivElement>) => {
    if (e.currentTarget === e.target) {
      setIsDragging(false);
    }
  };

  const handleDrop = async (e: React.DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    setIsDragging(false);
    if (e.dataTransfer.files && e.dataTransfer.files.length > 0) {
      await addImageFiles(e.dataTransfer.files);
    }
  };

  const removePendingImage = (id: string) => {
    setPendingImages((prev) => prev.filter((img) => img.id !== id));
  };

  const submitCurrentDraft = async () => {
    if (!thread || isBusy) return;
    const text = draft.trim();
    if (!text && pendingImages.length === 0) return;

    if (isListening && recognitionRef.current) {
      recognitionRef.current.stop();
      recognitionRef.current = null;
      setIsListening(false);
    }

    const outgoingImages = pendingImages;
    setDraft("");
    setPendingImages([]);
    setAttachmentError(null);
    await onSendMessage(
      thread.id,
      text || "Please inspect this screenshot.",
      dryRunMode,
      outgoingImages.length > 0 ? outgoingImages : undefined
    );
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    await submitCurrentDraft();
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      void submitCurrentDraft();
    }
  };

  const activeModelSummary = providersStatus
    ? providersStatus.active_model
      ? `${providersStatus.active_label || providersStatus.active_provider} · ${providersStatus.active_model}`
      : providersStatus.active_label || providersStatus.active_provider
    : providerName;

  const effectiveWorkingDir =
    thread?.working_directory || harnessStatus?.default_working_directory || "";
  const workingDirBasename = getPathBasename(effectiveWorkingDir);
  const rawPerm = thread?.permission_mode;
  const permissionMode: ThreadPermissionMode =
    rawPerm === "allow-all" || rawPerm === "autopilot"
      ? "allow-all"
      : rawPerm === "assisted"
        ? "assisted"
        : "manual";
  const agentMode: ThreadAgentMode = thread?.agent_mode ?? "interactive";
  const enabledMcpSet = new Set(thread?.enabled_mcp_servers ?? []);
  const harnessLabel = formatHarnessLabel(thread?.harness ?? harnessStatus?.active_harness);
  const harnessToolsTooltip = (() => {
    const tools =
      harnessStatus?.builtin_tools && harnessStatus.builtin_tools.length > 0
        ? harnessStatus.builtin_tools.map((t) => t.name)
        : DEFAULT_HARNESS_TOOLS;
    return `${harnessLabel} native tools: ${tools.join(", ")}`;
  })();

  const startEditingDir = () => {
    if (!onUpdateThread || !thread) return;
    setDirDraft(effectiveWorkingDir);
    setEditingDir(true);
  };

  const commitWorkingDir = async () => {
    setEditingDir(false);
    if (!onUpdateThread || !thread) return;
    const nextDir = dirDraft.trim();
    const currentDir = (thread.working_directory ?? "").trim();
    if (!nextDir || nextDir === currentDir) return;
    setSavingWorkspace(true);
    try {
      await onUpdateThread(thread.id, { working_directory: nextDir });
    } finally {
      setSavingWorkspace(false);
    }
  };

  const handlePermissionChange = async (mode: ThreadPermissionMode) => {
    if (!onUpdateThread || !thread || permissionMode === mode) return;
    setSavingWorkspace(true);
    try {
      await onUpdateThread(thread.id, { permission_mode: mode });
    } finally {
      setSavingWorkspace(false);
    }
  };

  const handleAgentModeChange = async (mode: ThreadAgentMode) => {
    if (!onUpdateThread || !thread || agentMode === mode) return;
    setSavingWorkspace(true);
    try {
      await onUpdateThread(thread.id, { agent_mode: mode });
    } finally {
      setSavingWorkspace(false);
    }
  };

  const handleToggleMcpServer = async (serverId: string) => {
    if (!onUpdateThread || !thread) return;
    const current = thread.enabled_mcp_servers ?? [];
    const next = current.includes(serverId)
      ? current.filter((id) => id !== serverId)
      : [...current, serverId];
    setSavingWorkspace(true);
    try {
      await onUpdateThread(thread.id, { enabled_mcp_servers: next });
    } finally {
      setSavingWorkspace(false);
    }
  };

  const isEmptyThread =
    messages.length === 0 &&
    pendingApprovals.length === 0 &&
    pendingClarifications.length === 0 &&
    !streamingText &&
    !activeRun;

  if (!thread) {
    return (
      <div className="chat-pane-inner">
        <header className="chat-header">
          <div className="chat-header-left">
            {!isSecondaryPane && !sidebarOpen && onToggleSidebar && (
              <button
                type="button"
                className="header-icon-btn"
                title="Show sidebar (Cmd/Ctrl + B)"
                aria-label="Show sidebar"
                onClick={onToggleSidebar}
              >
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
                  <rect x="3" y="3" width="18" height="18" rx="2" />
                  <line x1="9" y1="3" x2="9" y2="21" />
                </svg>
              </button>
            )}
            <span className="chat-header-title-text">Sessions</span>
          </div>
          <div className="chat-header-right">
            {!isSecondaryPane && onToggleInspector && (
              <button
                type="button"
                className={`header-ghost-btn ${inspectorOpen ? "active" : ""}`}
                title="Toggle Inspector (Cmd/Ctrl + \)"
                onClick={onToggleInspector}
              >
                Inspector
              </button>
            )}
          </div>
        </header>
        <div className="empty-center">
          <p>Select an agent session in the sidebar to open its canvas.</p>
        </div>
      </div>
    );
  }

  return (
    <div
      className={`chat-pane-inner ${isSecondaryPane ? "secondary-pane" : ""} ${
        isDragging ? "chat-drop-active" : ""
      }`}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      <header className="chat-header">
        <div className="chat-header-left">
          {!isSecondaryPane && !sidebarOpen && onToggleSidebar && (
            <button
              type="button"
              className="header-icon-btn"
              title="Show sidebar (Cmd/Ctrl + B)"
              aria-label="Show sidebar"
              onClick={onToggleSidebar}
            >
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
                <rect x="3" y="3" width="18" height="18" rx="2" />
                <line x1="9" y1="3" x2="9" y2="21" />
              </svg>
            </button>
          )}

          {isSecondaryPane && allThreads.length > 0 && onChangeThread ? (
            <select
              className="thread-title-select"
              value={thread.id}
              onChange={(e) => onChangeThread(e.target.value)}
              aria-label="Select secondary split session"
            >
              {allThreads.map((t) => (
                <option key={t.id} value={t.id}>
                  {t.title} ({t.agent_id})
                </option>
              ))}
            </select>
          ) : (() => {
              const agentThreads = allThreads.filter((t) => t.agent_id === thread.agent_id);
              if (agentThreads.length > 1 && onChangeThread) {
                return (
                  <select
                    className="thread-title-select"
                    value={thread.id}
                    onChange={(e) => onChangeThread(e.target.value)}
                    aria-label="Switch chat window for this agent"
                  >
                    {agentThreads.map((t) => (
                      <option key={t.id} value={t.id}>
                        {t.title}
                      </option>
                    ))}
                  </select>
                );
              }
              return <h2 className="chat-header-title-text">{thread.title}</h2>;
            })()}

          <span className="agent-id-pill">{thread.agent_id}</span>

          {pendingApprovals.length > 0 && (
            <span className="header-warn-pill">
              {pendingApprovals.length} approval{pendingApprovals.length > 1 ? "s" : ""}
            </span>
          )}
        </div>

        <div className="chat-header-right">
          {!isSecondaryPane && onNewChat && (
            <button
              type="button"
              className="header-ghost-btn"
              title="Open a fresh chat session for this agent"
              disabled={sending}
              onClick={() => void onNewChat(thread.agent_id)}
            >
              + New
            </button>
          )}
          {!isSecondaryPane && onToggleSplit && (
            <button
              type="button"
              className={`header-ghost-btn ${splitMode ? "active" : ""}`}
              title="Compare two agent sessions side-by-side"
              onClick={onToggleSplit}
            >
              {splitMode ? "Unsplit" : "Split"}
            </button>
          )}
          {isSecondaryPane && onCloseSplit && (
            <button type="button" className="header-ghost-btn" onClick={onCloseSplit}>
              Close
            </button>
          )}

          {(activeRun || sending) && onCancelRun ? (
            <button
              key="header-stop-btn"
              type="button"
              className="header-stop-btn"
              disabled={cancelling || !stopArmed}
              onClick={() => void onCancelRun(activeRun?.id ?? "", thread.id)}
              title="Stop active run and all sub-agents"
            >
              {cancelling ? "Stopping…" : "■ Stop"}
            </button>
          ) : (
            <button
              key="header-run-btn"
              type="button"
              className="header-ghost-btn"
              disabled={isBusy}
              onClick={() => void onTriggerAgent(thread.agent_id, dryRunMode)}
              title={dryRunMode ? "Run agent in dry-run mode" : "Run agent now"}
            >
              {isBusy ? "Running…" : "Run"}
            </button>
          )}

          {!isSecondaryPane && onToggleInspector && (
            <button
              type="button"
              className={`header-ghost-btn ${inspectorOpen ? "active" : ""}`}
              title="Toggle Telemetry Inspector (Cmd/Ctrl + \)"
              aria-label="Toggle Telemetry Inspector"
              onClick={onToggleInspector}
            >
              <svg
                width="14"
                height="14"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.8"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <rect x="3" y="3" width="18" height="18" rx="2" />
                <line x1="15" y1="3" x2="15" y2="21" />
              </svg>
              <span>Inspector</span>
            </button>
          )}
        </div>
      </header>

      <div className="session-workspace-bar" aria-label="Session workspace settings">
        <span
          className="workspace-pill workspace-harness-pill"
          title={harnessToolsTooltip}
        >
          <span className="workspace-harness-dot" aria-hidden="true" />
          <span>{harnessLabel}</span>
        </span>

        {editingDir ? (
          <div className="workspace-dir-editor">
            <svg
              width="12"
              height="12"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.9"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
            </svg>
            <input
              ref={dirInputRef}
              type="text"
              className="workspace-dir-input"
              value={dirDraft}
              placeholder="D:\Path\To\Workspace"
              aria-label="Working directory path"
              onChange={(e) => setDirDraft(e.target.value)}
              onBlur={() => void commitWorkingDir()}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  void commitWorkingDir();
                } else if (e.key === "Escape") {
                  e.preventDefault();
                  setEditingDir(false);
                }
              }}
            />
          </div>
        ) : (
          <button
            type="button"
            className="workspace-pill workspace-dir-pill"
            title={
              effectiveWorkingDir
                ? `Working directory: ${effectiveWorkingDir} (click to edit)`
                : "Click to set working directory"
            }
            disabled={!onUpdateThread || savingWorkspace}
            onClick={startEditingDir}
          >
            <svg
              width="12"
              height="12"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.9"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
            </svg>
            <span className="truncate">{workingDirBasename}</span>
          </button>
        )}

        <div
          className={`workspace-perm-seg ${permissionMode === "allow-all" ? "is-autopilot" : ""}`}
          role="group"
          aria-label="Copilot SDK permission mode"
        >
          <button
            type="button"
            className={`workspace-seg-btn ${permissionMode === "manual" ? "active" : ""}`}
            title="Manual (native SDK permissionMode): show Approval Cards for shell, file writes, and MCP"
            disabled={!onUpdateThread || savingWorkspace}
            onClick={() => void handlePermissionChange("manual")}
          >
            Manual
          </button>
          <button
            type="button"
            className={`workspace-seg-btn ${permissionMode === "assisted" ? "active" : ""}`}
            title="Assisted (native SDK permissionMode): LLM safety judge auto-approves safe actions and prompts on risky ones"
            disabled={!onUpdateThread || savingWorkspace}
            onClick={() => void handlePermissionChange("assisted")}
          >
            Assisted
          </button>
          <button
            type="button"
            className={`workspace-seg-btn ${permissionMode === "allow-all" ? "active autopilot-active" : ""}`}
            title="Allow All (native SDK permissionMode): runtime auto-approves all tools, paths, and URLs"
            disabled={!onUpdateThread || savingWorkspace}
            onClick={() => void handlePermissionChange("allow-all")}
          >
            Allow All
          </button>
        </div>

        <div
          className={`workspace-perm-seg ${agentMode === "autopilot" ? "is-autopilot" : ""}`}
          role="group"
          aria-label="Copilot SDK agent mode"
        >
          <button
            type="button"
            className={`workspace-seg-btn ${agentMode === "interactive" ? "active" : ""}`}
            title="Interactive (native SDK mode): standard single-turn conversational control"
            disabled={!onUpdateThread || savingWorkspace}
            onClick={() => void handleAgentModeChange("interactive")}
          >
            Interactive
          </button>
          <button
            type="button"
            className={`workspace-seg-btn ${agentMode === "plan" ? "active" : ""}`}
            title="Plan (native SDK mode): analyze and propose a plan before making edits"
            disabled={!onUpdateThread || savingWorkspace}
            onClick={() => void handleAgentModeChange("plan")}
          >
            Plan
          </button>
          <button
            type="button"
            className={`workspace-seg-btn ${agentMode === "autopilot" ? "active autopilot-active" : ""}`}
            title="Autopilot (native SDK mode): multi-step automatic continuation until the task completes"
            disabled={!onUpdateThread || savingWorkspace}
            onClick={() => void handleAgentModeChange("autopilot")}
          >
            Autopilot
          </button>
        </div>

        {integrations.length > 0 && (
          <div className="workspace-mcp-group" role="group" aria-label="Session MCP servers">
            {integrations.map((server) => {
              const isEnabled = enabledMcpSet.has(server.id);
              const isBrowser =
                server.id.toLowerCase().includes("playwright") ||
                server.name.toLowerCase().includes("playwright") ||
                server.category.toLowerCase().includes("browser");
              return (
                <button
                  key={server.id}
                  type="button"
                  role="switch"
                  aria-checked={isEnabled}
                  className={`workspace-pill workspace-mcp-pill ${isEnabled ? "active" : ""}`}
                  disabled={!onUpdateThread || savingWorkspace}
                  title={`${server.name}${server.description ? ` — ${server.description}` : ""} (${
                    isEnabled ? "Enabled in this session" : "Click to enable in this session"
                  })`}
                  onClick={() => void handleToggleMcpServer(server.id)}
                >
                  {isBrowser ? (
                    <svg
                      width="12"
                      height="12"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.9"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      aria-hidden="true"
                    >
                      <circle cx="12" cy="12" r="10" />
                      <line x1="2" y1="12" x2="22" y2="12" />
                      <path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
                    </svg>
                  ) : (
                    <svg
                      width="12"
                      height="12"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.9"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      aria-hidden="true"
                    >
                      <rect x="3" y="3" width="7" height="7" rx="1" />
                      <rect x="14" y="3" width="7" height="7" rx="1" />
                      <rect x="14" y="14" width="7" height="7" rx="1" />
                      <rect x="3" y="14" width="7" height="7" rx="1" />
                    </svg>
                  )}
                  <span className="truncate">{server.name}</span>
                  <span className={`workspace-mcp-dot ${isEnabled ? "on" : ""}`} aria-hidden="true" />
                </button>
              );
            })}
          </div>
        )}
      </div>

      {isDragging && (
        <div className="drop-overlay-banner">
          Drop image to attach for multimodal inspection
        </div>
      )}

      <div className={`message-list ${isEmptyThread ? "is-empty" : ""}`}>
        <div className="message-column">
          {isEmptyThread ? (
            <div className="canvas-empty-hero">
              <div className="canvas-empty-emblem" aria-hidden="true">
                <svg width="24" height="24" viewBox="0 0 24 24" fill="none">
                  <path
                    d="M12 2.5L20.5 7.4V16.6L12 21.5L3.5 16.6V7.4L12 2.5Z"
                    stroke="currentColor"
                    strokeWidth="1.6"
                    strokeLinejoin="round"
                  />
                  <circle cx="12" cy="12" r="3" fill="currentColor" />
                </svg>
              </div>
              <h1 className="canvas-empty-heading">What should Jarvis work on?</h1>
              <p className="canvas-empty-subtitle">
                <span>{thread.title}</span>
                <span className="canvas-empty-sep">·</span>
                <span className="canvas-empty-model">{activeModelSummary}</span>
              </p>

              <div className="quick-prompt-grid">
                {QUICK_PROMPTS.map((item) => (
                  <button
                    key={item.label}
                    type="button"
                    className="quick-prompt-chip"
                    onClick={() => {
                      setDraft(item.prompt);
                      textareaRef.current?.focus();
                    }}
                  >
                    <span className="quick-prompt-label">{item.label}</span>
                    <span className="quick-prompt-text">{item.prompt}</span>
                  </button>
                ))}
              </div>
            </div>
          ) : (
            <>
              {messages.map((m) => {
                if (m.role === "tool") {
                  return (
                    <ToolStepCard
                      key={m.id}
                      message={m}
                      onPreviewImage={setLightboxImage}
                    />
                  );
                }

                if (m.role === "user") {
                  return (
                    <div key={m.id} className="msg-user-wrap">
                      <div className="msg-user-pill">
                        {m.attachments && m.attachments.length > 0 && (
                          <div className="msg-attachments">
                            {m.attachments.map((att) => (
                              <button
                                key={att.id}
                                type="button"
                                className="attachment-thumb-btn"
                                title="Click to zoom screenshot"
                                onClick={() => setLightboxImage(att)}
                              >
                                <img
                                  src={att.data_url}
                                  alt={att.label || "Attached screenshot"}
                                  className="attachment-thumb-img"
                                />
                                {att.label && (
                                  <span className="attachment-thumb-caption">{att.label}</span>
                                )}
                              </button>
                            ))}
                          </div>
                        )}
                        <div className="msg-user-text">{m.content}</div>
                      </div>
                      <span className="msg-user-time">
                        {new Date(m.created_at).toLocaleTimeString([], {
                          hour: "2-digit",
                          minute: "2-digit",
                        })}
                      </span>
                    </div>
                  );
                }

                return (
                  <article key={m.id} className="msg-assistant-editorial">
                    <div className="msg-assistant-header">
                      <span className="assistant-badge" aria-hidden="true">
                        <svg width="11" height="11" viewBox="0 0 24 24" fill="none">
                          <path
                            d="M12 2.5L20.5 7.4V16.6L12 21.5L3.5 16.6V7.4L12 2.5Z"
                            stroke="currentColor"
                            strokeWidth="2"
                          />
                          <circle cx="12" cy="12" r="3" fill="currentColor" />
                        </svg>
                      </span>
                      <span className="msg-assistant-name">{thread.title}</span>
                      <span className="msg-assistant-time">
                        {new Date(m.created_at).toLocaleTimeString([], {
                          hour: "2-digit",
                          minute: "2-digit",
                        })}
                      </span>
                    </div>

                    {m.attachments && m.attachments.length > 0 && (
                      <div className="msg-attachments">
                        {m.attachments.map((att) => (
                          <button
                            key={att.id}
                            type="button"
                            className="attachment-thumb-btn"
                            title="Click to zoom screenshot"
                            onClick={() => setLightboxImage(att)}
                          >
                            <img
                              src={att.data_url}
                              alt={att.label || "Attached screenshot"}
                              className="attachment-thumb-img"
                            />
                            {att.label && (
                              <span className="attachment-thumb-caption">{att.label}</span>
                            )}
                          </button>
                        ))}
                      </div>
                    )}

                    <div className="msg-assistant-body">
                      <MarkdownBody content={m.content} />
                    </div>
                  </article>
                );
              })}

              {pendingApprovals.map((approval) => (
                <ApprovalCard
                  key={approval.id}
                  item={approval}
                  variant="inline"
                  onDecide={onDecideApproval}
                  onJumpToThread={
                    approval.parent_thread_id && approval.parent_thread_id !== approval.thread_id
                      ? onOpenThread
                      : undefined
                  }
                />
              ))}

              {pendingClarifications.map((clarification) => (
                <ClarificationCard
                  key={clarification.id}
                  item={clarification}
                  onAnswer={
                    onAnswerClarification ??
                    (async () => {
                      /* noop */
                    })
                  }
                  onJumpToThread={onOpenThread}
                />
              ))}

              {streamingText && (
                <article className="msg-assistant-editorial msg-streaming" aria-live="polite">
                  <div className="msg-assistant-header">
                    <span className="assistant-badge streaming" aria-hidden="true">
                      <svg width="11" height="11" viewBox="0 0 24 24" fill="none">
                        <path
                          d="M12 2.5L20.5 7.4V16.6L12 21.5L3.5 16.6V7.4L12 2.5Z"
                          stroke="currentColor"
                          strokeWidth="2"
                        />
                        <circle cx="12" cy="12" r="3" fill="currentColor" />
                      </svg>
                    </span>
                    <span className="msg-assistant-name">{thread.title}</span>
                    <span className="streaming-label">Streaming</span>
                  </div>
                  <div className="msg-assistant-body">
                    <MarkdownBody content={streamingText} />
                    <span className="stream-cursor" aria-hidden="true" />
                  </div>
                </article>
              )}

              {subagents.length > 0 && onInspectSubagent && onOpenSubagentMonitor && (
                <InlineSubagentStrip
                  subagents={subagents}
                  onInspectSubagent={onInspectSubagent}
                  onOpenFullMonitor={onOpenSubagentMonitor}
                />
              )}

              {activeRun && (
                <LiveActivityCard
                  activeRun={activeRun}
                  agentTitle={thread.title}
                  tasks={liveTasks}
                  threadEvents={liveEvents}
                  reasoningText={reasoningText}
                  cancelling={cancelling}
                  onCancel={(runId) => {
                    if (onCancelRun) void onCancelRun(runId);
                  }}
                  onOpenThread={onOpenThread}
                />
              )}
            </>
          )}
          <div ref={bottomRef} />
        </div>
      </div>

      <div className="composer-dock">
        <form className="composer-card" onSubmit={handleSubmit}>
          {(pendingImages.length > 0 || attachmentError) && (
            <div className="pending-attachments-bar">
              {pendingImages.map((img) => (
                <div key={img.id} className="pending-attachment-chip">
                  <img
                    src={img.data_url}
                    alt={img.label || "Pending screenshot"}
                    onClick={() => setLightboxImage(img)}
                  />
                  <span className="pending-attachment-label">{img.label || "Screenshot"}</span>
                  <button
                    type="button"
                    className="pending-attachment-remove"
                    aria-label="Remove attached image"
                    onClick={() => removePendingImage(img.id)}
                  >
                    ×
                  </button>
                </div>
              ))}
              {attachmentError && <span className="attachment-error">{attachmentError}</span>}
            </div>
          )}

          <textarea
            ref={textareaRef}
            rows={1}
            className="composer-textarea"
            placeholder={
              isListening
                ? "Listening… speak your command"
                : activeRun?.status === "waiting_approval"
                  ? "Waiting for your approval above — or press Stop to cancel…"
                  : activeRun?.status === "waiting_input"
                    ? "Waiting for your answer above — or press Stop to cancel…"
                    : activeRun
                      ? `${thread.title} is running — press Stop to cancel…`
                      : `Message ${thread.title}… (Enter to send, Shift+Enter for newline)`
            }
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            onKeyDown={handleKeyDown}
            onPaste={handlePaste}
            disabled={isBusy}
          />

          <div className="composer-footer">
            <div className="composer-tools-left">
              {onSelectProvider && (
                <ProviderSwitcher
                  connected={connected}
                  fallbackProviderName={providerName}
                  providersStatus={providersStatus}
                  switching={switchingProvider}
                  refreshing={refreshingProviders}
                  placement="up"
                  onSelectProvider={onSelectProvider}
                  onRefreshProviders={onRefreshProviders}
                />
              )}

              <input
                ref={fileInputRef}
                type="file"
                accept="image/png,image/jpeg,image/webp,image/gif"
                multiple
                className="sr-only-input"
                onChange={handleFileChange}
              />

              <button
                type="button"
                className="composer-icon-btn"
                title="Attach image or screenshot (or paste with Ctrl/Cmd+V)"
                aria-label="Attach screenshot or image"
                disabled={isBusy || pendingImages.length >= MAX_ATTACHMENTS}
                onClick={() => fileInputRef.current?.click()}
              >
                <svg
                  width="15"
                  height="15"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.9"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <rect x="3" y="3" width="18" height="18" rx="2" ry="2" />
                  <circle cx="8.5" cy="8.5" r="1.5" />
                  <polyline points="21 15 16 10 5 21" />
                </svg>
              </button>

              {speechSupported && (
                <button
                  type="button"
                  className={`composer-icon-btn mic-btn ${isListening ? "listening" : ""}`}
                  title={isListening ? "Stop voice input" : "Speak command to Jarvis"}
                  aria-label={isListening ? "Stop voice input" : "Start voice input"}
                  disabled={isBusy}
                  onClick={toggleVoiceInput}
                >
                  <svg
                    width="15"
                    height="15"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.9"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  >
                    <path d="M12 1a3 3 0 0 0-3 3v8a3 3 0 0 0 6 0V4a3 3 0 0 0-3-3z" />
                    <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
                    <line x1="12" y1="19" x2="12" y2="23" />
                    <line x1="8" y1="23" x2="16" y2="23" />
                  </svg>
                </button>
              )}

              <button
                type="button"
                role="switch"
                aria-checked={dryRunMode}
                className={`dry-run-pill ${dryRunMode ? "active" : ""}`}
                title="Simulate mutating tools without side effects"
                onClick={() => setDryRunMode((prev) => !prev)}
              >
                <span className="dry-run-dot" />
                <span>Dry run</span>
              </button>
            </div>

            <div className="composer-tools-right">
              {(activeRun || sending) && onCancelRun ? (
                <button
                  key="composer-stop-btn"
                  type="button"
                  className="composer-circle-btn composer-stop-btn"
                  disabled={cancelling || !stopArmed}
                  onClick={() => void onCancelRun(activeRun?.id ?? "", thread.id)}
                  title={cancelling ? "Stopping..." : "Stop active run"}
                  aria-label="Stop active run"
                >
                  <svg width="12" height="12" viewBox="0 0 24 24" fill="currentColor">
                    <rect x="5" y="5" width="14" height="14" rx="2" />
                  </svg>
                </button>
              ) : (
                <button
                  key="composer-send-btn"
                  type="submit"
                  className="composer-circle-btn composer-send-btn"
                  disabled={isBusy || (!draft.trim() && pendingImages.length === 0)}
                  title="Send message (Enter)"
                  aria-label="Send message"
                >
                  <svg
                    width="15"
                    height="15"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="2.4"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  >
                    <line x1="12" y1="19" x2="12" y2="5" />
                    <polyline points="5 12 12 5 19 12" />
                  </svg>
                </button>
              )}
            </div>
          </div>
        </form>
      </div>

      {lightboxImage && (
        <div
          className="lightbox-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="Screenshot preview"
          onClick={() => setLightboxImage(null)}
        >
          <div className="lightbox-content" onClick={(e) => e.stopPropagation()}>
            <div className="lightbox-header">
              <span>{lightboxImage.label || "Screenshot"}</span>
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => setLightboxImage(null)}
              >
                Close (Esc)
              </button>
            </div>
            <img
              src={lightboxImage.data_url}
              alt={lightboxImage.label || "Full screenshot"}
              className="lightbox-img"
            />
          </div>
        </div>
      )}
    </div>
  );
};
