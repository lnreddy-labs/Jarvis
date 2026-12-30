import type React from "react";
import { jarvisClient } from "../../lib/client";
import type {
  ConsoleEntry,
  InspectedElement,
  NetworkEntry,
  ViewportPreset,
} from "./types";

export const VIEWPORT_PRESETS: ViewportPreset[] = [
  { id: "fit", label: "Fit Panel (Responsive)", shortLabel: "Fit", width: 0, height: 0, mobile: false, dpr: 1 },
  { id: "desktop", label: "Desktop 1280×800", shortLabel: "1280×800", width: 1280, height: 800, mobile: false, dpr: 1 },
  { id: "wide", label: "Wide 1440×900", shortLabel: "1440×900", width: 1440, height: 900, mobile: false, dpr: 1 },
  { id: "tablet", label: "Tablet 768×1024", shortLabel: "Tablet", width: 768, height: 1024, mobile: true, dpr: 2 },
  { id: "mobile", label: "Mobile 390×844", shortLabel: "Mobile", width: 390, height: 844, mobile: true, dpr: 2 },
  { id: "custom", label: "Custom", shortLabel: "Custom", width: 1024, height: 768, mobile: false, dpr: 1 },
];

export const SPECIAL_KEY_CODES: Record<string, number> = {
  Backspace: 8,
  Tab: 9,
  Enter: 13,
  Escape: 27,
  PageUp: 33,
  PageDown: 34,
  End: 35,
  Home: 36,
  ArrowLeft: 37,
  ArrowUp: 38,
  ArrowRight: 39,
  ArrowDown: 40,
  Delete: 46,
};

export function normalizeUrl(input: string): string {
  const trimmed = input.trim();
  if (!trimmed) return "";
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(trimmed) || trimmed === "about:blank") {
    return trimmed;
  }
  if (/^(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\])(:\d+)?(\/|$)/i.test(trimmed)) {
    return `http://${trimmed}`;
  }
  return `https://${trimmed}`;
}

export function computeModifiers(e: {
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}): number {
  let m = 0;
  if (e.altKey) m |= 1;
  if (e.ctrlKey) m |= 2;
  if (e.metaKey) m |= 4;
  if (e.shiftKey) m |= 8;
  return m;
}

export function shortUrlPath(raw: string): string {
  try {
    const u = new URL(raw);
    const p = `${u.pathname}${u.search}`;
    return p === "/" ? u.host : `${u.host}${p}`;
  } catch {
    return raw;
  }
}

export function formatAgentName(raw?: string | null): string {
  const trimmed = (raw ?? "").trim();
  if (!trimmed || trimmed.toLowerCase() === "jarvis") return "Jarvis";
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
}

export function getFitDeviceScaleFactor(): number {
  const dpr = typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1;
  return Math.min(Math.max(dpr, 1), 2);
}

export function buttonName(b: number): "left" | "middle" | "right" {
  return b === 2 ? "right" : b === 1 ? "middle" : "left";
}

export function getBrowserCdpWsUrl(targetId: string): string {
  return jarvisClient.getBrowserWebSocketUrl(targetId);
}

export function formatPickedElementPrompt(
  pickedElement: InspectedElement,
  elementNote: string,
  currentUrl: string,
  viewportDims: { width: number; height: number },
  isMobileEmulated: boolean
): string {
  const instruction =
    elementNote.trim() || "Inspect this element in our shared browser and help me work with it.";
  const lines = [
    instruction,
    "",
    `Page: ${currentUrl || "about:blank"} (${viewportDims.width}×${viewportDims.height}${isMobileEmulated ? " mobile" : ""})`,
    `Selector: \`${pickedElement.selector}\``,
    `Element: \`<${pickedElement.tag}${pickedElement.id ? `#${pickedElement.id}` : ""}${pickedElement.classes.length ? `.${pickedElement.classes.slice(0, 3).join(".")}` : ""}>\` (${pickedElement.rect.width}×${pickedElement.rect.height}px)`,
    pickedElement.text ? `Text: "${pickedElement.text}"` : "",
    pickedElement.styles.fontSize
      ? `Styles: font-size ${pickedElement.styles.fontSize}, color ${pickedElement.styles.color}, bg ${pickedElement.styles.background}`
      : "",
    pickedElement.outerHtml ? `HTML: \`${pickedElement.outerHtml}\`` : "",
  ].filter(Boolean);
  return lines.join("\n");
}

export function formatConsoleErrorsPrompt(
  consoleLogs: ConsoleEntry[],
  currentUrl: string
): string | null {
  const issues = consoleLogs
    .filter((l) => l.level === "error" || l.level === "warn")
    .slice(-15);
  const list = issues.length > 0 ? issues : consoleLogs.slice(-15);
  if (list.length === 0) return null;
  const summary = list
    .map(
      (item) =>
        `- [${item.level.toUpperCase()}] ${item.text}${item.url ? ` (${shortUrlPath(item.url)}${item.line != null ? `:${item.line}` : ""})` : ""}`
    )
    .join("\n");
  return `Debug these browser console logs from ${currentUrl || "our shared browser"}:\n\n${summary}`;
}

export function formatFailedNetworkPrompt(
  networkEntries: NetworkEntry[],
  currentUrl: string
): string | null {
  const bad = networkEntries.filter((n) => n.failed).slice(-15);
  if (bad.length === 0) return null;
  const summary = bad
    .map(
      (n) =>
        `- ${n.method} ${n.url} → ${n.status ? `HTTP ${n.status} ${n.statusText || ""}`.trim() : n.errorText || "FAILED"} (${n.resourceType})`
    )
    .join("\n");
  return `Investigate these failed network requests on ${currentUrl || "our shared browser"}:\n\n${summary}`;
}

export function computeRenderedImageRect(
  img: HTMLImageElement | null,
  viewportDims: { width: number; height: number }
): { left: number; top: number; width: number; height: number } | null {
  if (!img) return null;
  const box = img.getBoundingClientRect();
  if (box.width <= 0 || box.height <= 0) return null;
  const natW = img.naturalWidth || viewportDims.width;
  const natH = img.naturalHeight || viewportDims.height;
  if (natW <= 0 || natH <= 0) {
    return { left: box.left, top: box.top, width: box.width, height: box.height };
  }
  const boxAspect = box.width / box.height;
  const natAspect = natW / natH;
  let renderW = box.width;
  let renderH = box.height;
  let offsetX = 0;
  let offsetY = 0;
  if (Math.abs(boxAspect - natAspect) > 0.002) {
    if (boxAspect > natAspect) {
      renderH = box.height;
      renderW = box.height * natAspect;
      offsetX = (box.width - renderW) / 2;
    } else {
      renderW = box.width;
      renderH = box.width / natAspect;
      offsetY = (box.height - renderH) / 2;
    }
  }
  return {
    left: box.left + offsetX,
    top: box.top + offsetY,
    width: renderW,
    height: renderH,
  };
}

export function computeHighlightOverlayStyle(
  elem: InspectedElement | null,
  viewportEl: HTMLDivElement | null,
  imgEl: HTMLImageElement | null,
  viewportDims: { width: number; height: number }
): React.CSSProperties | null {
  if (!elem || !viewportEl) return null;
  if (elem.rect.width <= 0 || elem.rect.height <= 0) return null;
  const imgRect = computeRenderedImageRect(imgEl, viewportDims);
  const stageRect = viewportEl.getBoundingClientRect();
  if (!imgRect || imgRect.width <= 0 || imgRect.height <= 0) return null;

  const scaleX = imgRect.width / viewportDims.width;
  const scaleY = imgRect.height / viewportDims.height;
  const left = imgRect.left - stageRect.left + elem.rect.x * scaleX;
  const top = imgRect.top - stageRect.top + elem.rect.y * scaleY;
  const width = Math.max(4, elem.rect.width * scaleX);
  const height = Math.max(4, elem.rect.height * scaleY);
  return { left, top, width, height };
}
