import type {
  BrowserDevToolsDrawerTab,
  BrowserTabScope,
  ImageAttachment,
  ThreadRecord,
} from "../../types/jarvis";

export interface LiveBrowserPanelProps {
  threadId?: string | null;
  threadTitle?: string | null;
  threads?: ThreadRecord[];
  preferredTabId?: string | null;
  onActiveTabChange?: (tabId: string | null) => void;
  drawerTab?: BrowserDevToolsDrawerTab;
  onDrawerTabChange?: (tab: BrowserDevToolsDrawerTab) => void;
  tabScope?: BrowserTabScope;
  onTabScopeChange?: (scope: BrowserTabScope) => void;
  onSelectThread?: (threadId: string) => void;
  embeddedInWorkbench?: boolean;
  capturedScreenshots: ImageAttachment[];
  onSendToChat: (prompt: string) => void;
  onAttachScreenshotToChat?: (attachment: ImageAttachment, prompt?: string) => void;
  onOpenLightbox: (shot: ImageAttachment) => void;
  isMaximized?: boolean;
  onToggleMaximize?: () => void;
  onClose?: () => void;
}

export type BrowserWsState = "idle" | "connecting" | "live" | "error";

export type ViewportPresetId = "fit" | "desktop" | "wide" | "tablet" | "mobile" | "custom";

export interface ViewportPreset {
  id: ViewportPresetId;
  label: string;
  shortLabel: string;
  width: number;
  height: number;
  mobile: boolean;
  dpr: number;
}

export interface InspectedElement {
  tag: string;
  id: string;
  classes: string[];
  selector: string;
  role: string;
  name: string;
  href: string;
  text: string;
  outerHtml: string;
  rect: { x: number; y: number; width: number; height: number };
  styles: {
    color: string;
    background: string;
    fontSize: string;
    display: string;
    padding: string;
  };
}

export interface ConsoleEntry {
  id: string;
  level: "log" | "info" | "warn" | "error" | "debug";
  text: string;
  url?: string;
  line?: number;
  source?: string;
  timestamp: number;
}

export interface NetworkEntry {
  requestId: string;
  method: string;
  url: string;
  resourceType: string;
  status: number | null;
  statusText?: string;
  failed: boolean;
  errorText?: string;
  startTs: number;
  durationMs?: number;
}
