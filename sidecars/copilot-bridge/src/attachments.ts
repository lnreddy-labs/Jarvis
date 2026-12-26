import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { IncomingMessage } from "./protocol.js";

// ---------------------------------------------------------------------------
// Attachment Materialization (durable disk paths + ephemeral data URL fallback)
// ---------------------------------------------------------------------------

export type SdkMessageAttachment =
  | { type: "file"; path: string; displayName: string }
  | { type: "directory"; path: string; displayName: string };

export interface MaterializedAttachments {
  dir: string | null;
  files: SdkMessageAttachment[];
  cleanup: () => void;
}

export interface IncomingAttachmentObject {
  kind?: unknown;
  type?: unknown;
  path?: unknown;
  display_name?: unknown;
  displayName?: unknown;
  name?: unknown;
  label?: unknown;
  mime_type?: unknown;
  mimeType?: unknown;
  data_url?: unknown;
  dataUrl?: unknown;
}

export function extensionForMime(mime: string): string {
  const lower = mime.toLowerCase();
  if (lower.includes("jpeg") || lower.includes("jpg")) return "jpg";
  if (lower.includes("webp")) return "webp";
  if (lower.includes("gif")) return "gif";
  if (lower.includes("png")) return "png";
  if (lower.includes("pdf")) return "pdf";
  if (lower.includes("json")) return "json";
  if (lower.includes("csv")) return "csv";
  if (lower.includes("markdown")) return "md";
  if (lower.startsWith("text/")) return "txt";
  return "bin";
}

export function sanitizeAttachmentFileName(raw: string, fallback: string): string {
  const base = path.basename(raw.trim()).replace(/[^a-zA-Z0-9._-]/g, "_");
  return base && base !== "." && base !== ".." ? base : fallback;
}

export function materializeAttachments(rawInputs: unknown[]): MaterializedAttachments {
  if (!Array.isArray(rawInputs) || rawInputs.length === 0) {
    return { dir: null, files: [], cleanup: () => {} };
  }

  // Keep prompt attachments bounded
  const selected = rawInputs.slice(-20);
  const files: SdkMessageAttachment[] = [];
  let tempDir: string | null = null;
  let tempCounter = 0;

  const ensureTempDir = (): string => {
    if (!tempDir) {
      tempDir = fs.mkdtempSync(path.join(os.tmpdir(), "jarvis-copilot-attach-"));
    }
    return tempDir;
  };

  const materializeDataUrl = (dataUrl: string, displayNameHint?: string): void => {
    const match = /^data:([a-zA-Z0-9.+/-]+)(?:;[^,]*)?;base64,(.+)$/.exec(dataUrl.trim());
    if (!match) return;
    const mime = match[1].toLowerCase();
    const ext = extensionForMime(mime);
    tempCounter += 1;
    const fallbackName = mime.startsWith("image/")
      ? `screenshot-${tempCounter}.${ext}`
      : `attachment-${tempCounter}.${ext}`;
    const filename = displayNameHint
      ? sanitizeAttachmentFileName(displayNameHint, fallbackName)
      : fallbackName;
    const dir = ensureTempDir();
    const diskName = `${tempCounter}-${filename}`;
    const filePath = path.join(dir, diskName);
    try {
      fs.writeFileSync(filePath, Buffer.from(match[2], "base64"));
      files.push({
        type: "file",
        path: filePath,
        displayName: displayNameHint?.trim() || filename,
      });
    } catch {
      // ignore malformed base64 attachment
    }
  };

  for (const item of selected) {
    if (typeof item === "string") {
      const trimmed = item.trim();
      if (trimmed.startsWith("data:")) {
        materializeDataUrl(trimmed);
      } else if (trimmed && fs.existsSync(trimmed)) {
        try {
          const stat = fs.statSync(trimmed);
          const displayName = path.basename(trimmed) || trimmed;
          files.push({
            type: stat.isDirectory() ? "directory" : "file",
            path: trimmed,
            displayName,
          });
        } catch {
          // ignore unreadable path
        }
      }
      continue;
    }

    if (!item || typeof item !== "object") {
      continue;
    }

    const obj = item as IncomingAttachmentObject;
    const rawKind = String(obj.kind ?? obj.type ?? "")
      .trim()
      .toLowerCase();
    const rawPath = typeof obj.path === "string" ? obj.path.trim() : "";
    const displayNameHint =
      [obj.display_name, obj.displayName, obj.name, obj.label].find(
        (v): v is string => typeof v === "string" && v.trim().length > 0
      )?.trim() ?? undefined;

    if (rawPath && fs.existsSync(rawPath)) {
      try {
        const stat = fs.statSync(rawPath);
        const isDir = rawKind === "directory" || stat.isDirectory();
        files.push({
          type: isDir ? "directory" : "file",
          path: rawPath,
          displayName: displayNameHint || path.basename(rawPath) || rawPath,
        });
        continue;
      } catch {
        // fall through to dataUrl fallback if available
      }
    }

    const dataUrl =
      typeof obj.data_url === "string"
        ? obj.data_url
        : typeof obj.dataUrl === "string"
          ? obj.dataUrl
          : "";
    if (dataUrl.trim().startsWith("data:")) {
      materializeDataUrl(dataUrl, displayNameHint);
    }
  }

  return {
    dir: tempDir,
    files,
    cleanup: () => {
      if (!tempDir) return;
      try {
        fs.rmSync(tempDir, { recursive: true, force: true });
      } catch {
        // best-effort temp cleanup (never deletes durable disk attachments)
      }
    },
  };
}

export function materializeImages(messages: IncomingMessage[]): MaterializedAttachments {
  const rawImages: string[] = [];
  for (const m of messages) {
    if (Array.isArray(m.images)) {
      for (const img of m.images) {
        if (typeof img === "string" && img.startsWith("data:image/")) {
          rawImages.push(img);
        }
      }
    }
  }
  return materializeAttachments(rawImages);
}
