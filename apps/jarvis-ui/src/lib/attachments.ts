export type AttachmentKind = "image" | "file" | "directory" | "pasted_text";

export interface ComposerAttachment {
  id: string;
  kind: AttachmentKind;
  name: string;
  mime_type: string;
  size_bytes: number;
  path?: string;
  url?: string;
  data_url?: string;
  preview_text?: string;
  line_count?: number;
  source?: string;
  uploading?: boolean;
  error?: string;
}

/**
 * Compatible union-friendly shape for persisted attachments coming from
 * legacy `ImageAttachment` messages as well as Phase 1 `AttachmentRecord`.
 */
export interface AttachmentLike {
  id: string;
  kind?: AttachmentKind;
  name?: string;
  label?: string;
  mime_type?: string;
  size_bytes?: number;
  path?: string;
  url?: string;
  data_url?: string;
  preview_text?: string;
  line_count?: number;
  source?: string;
  uploading?: boolean;
  error?: string;
}

export interface UploadAttachmentPayload {
  name: string;
  mime_type: string;
  data_base64: string;
  kind?: AttachmentKind;
  source?: string;
  preview_text?: string;
  line_count?: number;
}

export const MAX_ATTACHMENT_BYTES = 20 * 1024 * 1024; // 20 MB decoded limit
export const LARGE_PASTE_LINE_THRESHOLD = 50;
export const LARGE_PASTE_CHAR_THRESHOLD = 4000;

export const IMAGE_EXTENSIONS = [
  ".png",
  ".jpg",
  ".jpeg",
  ".webp",
  ".gif",
] as const;

export const DOCUMENT_EXTENSIONS = [
  ".pdf",
  ".docx",
  ".xlsx",
  ".pptx",
] as const;

export const DATA_TEXT_EXTENSIONS = [
  ".csv",
  ".tsv",
  ".json",
  ".jsonl",
  ".yaml",
  ".yml",
  ".toml",
  ".xml",
  ".sql",
  ".md",
  ".markdown",
  ".txt",
  ".log",
  ".ini",
  ".cfg",
  ".conf",
  ".env",
] as const;

export const CODE_EXTENSIONS = [
  ".ts",
  ".tsx",
  ".js",
  ".jsx",
  ".mjs",
  ".cjs",
  ".rs",
  ".py",
  ".go",
  ".java",
  ".kt",
  ".kts",
  ".c",
  ".h",
  ".cpp",
  ".hpp",
  ".cc",
  ".cxx",
  ".cs",
  ".rb",
  ".php",
  ".swift",
  ".scala",
  ".sh",
  ".bash",
  ".zsh",
  ".ps1",
  ".bat",
  ".cmd",
  ".html",
  ".htm",
  ".css",
  ".scss",
  ".less",
  ".vue",
  ".svelte",
  ".graphql",
  ".gql",
  ".proto",
  ".tf",
  ".hcl",
  ".r",
  ".lua",
  ".dart",
  ".zig",
  ".ex",
  ".exs",
  ".dockerfile",
] as const;

export const ACCEPTED_FILE_EXTENSIONS: readonly string[] = [
  ...IMAGE_EXTENSIONS,
  ...DOCUMENT_EXTENSIONS,
  ...DATA_TEXT_EXTENSIONS,
  ...CODE_EXTENSIONS,
];

const ACCEPTED_MIME_TYPES = [
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
  "application/pdf",
  "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
  "application/vnd.openxmlformats-officedocument.presentationml.presentation",
  "text/csv",
  "text/plain",
  "text/markdown",
  "application/json",
  "application/xml",
  "text/xml",
  "application/x-yaml",
  "text/yaml",
] as const;

export const ACCEPT_ATTRIBUTE: string = [
  ...ACCEPTED_MIME_TYPES,
  ...ACCEPTED_FILE_EXTENSIONS,
].join(",");

const IMAGE_EXT_SET = new Set<string>(IMAGE_EXTENSIONS);
const TEXT_EXT_SET = new Set<string>([
  ...DATA_TEXT_EXTENSIONS,
  ...CODE_EXTENSIONS,
]);

const EXT_TO_MIME: Record<string, string> = {
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
  ".pdf": "application/pdf",
  ".docx":
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  ".xlsx":
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
  ".pptx":
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
  ".csv": "text/csv",
  ".tsv": "text/tab-separated-values",
  ".json": "application/json",
  ".jsonl": "application/x-ndjson",
  ".yaml": "text/yaml",
  ".yml": "text/yaml",
  ".toml": "application/toml",
  ".xml": "application/xml",
  ".sql": "application/sql",
  ".md": "text/markdown",
  ".markdown": "text/markdown",
  ".txt": "text/plain",
  ".log": "text/plain",
  ".html": "text/html",
  ".htm": "text/html",
  ".css": "text/css",
  ".js": "text/javascript",
  ".mjs": "text/javascript",
  ".cjs": "text/javascript",
  ".jsx": "text/javascript",
  ".ts": "text/typescript",
  ".tsx": "text/typescript",
  ".py": "text/x-python",
  ".rs": "text/x-rust",
  ".go": "text/x-go",
  ".java": "text/x-java-source",
  ".sh": "text/x-shellscript",
};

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

export function resolveApiBaseUrl(overrideBaseUrl?: string): string {
  if (overrideBaseUrl) {
    return overrideBaseUrl.replace(/\/+$/, "");
  }
  if (typeof window !== "undefined") {
    const isTauri = "__TAURI_INTERNALS__" in window || "__TAURI__" in window;
    if (!isTauri && window.location?.origin) {
      return window.location.origin.replace(/\/+$/, "");
    }
  }
  return "http://127.0.0.1:4789";
}

export function generateAttachmentId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `att-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

export function getFileExtension(name: string): string {
  const clean = name.trim().toLowerCase();
  const lastSlash = Math.max(clean.lastIndexOf("/"), clean.lastIndexOf("\\"));
  const base = lastSlash >= 0 ? clean.slice(lastSlash + 1) : clean;
  if (base === "dockerfile" || base === "makefile") {
    return `.${base}`;
  }
  const dot = base.lastIndexOf(".");
  return dot > 0 ? base.slice(dot) : "";
}

export function isImageAttachment(
  att: Pick<AttachmentLike, "kind" | "mime_type" | "name" | "label" | "data_url">
): boolean {
  if (att.kind === "image") return true;
  if (att.kind) return false;
  if (att.mime_type?.toLowerCase().startsWith("image/")) return true;
  if (att.data_url?.startsWith("data:image/")) return true;
  const ext = getFileExtension(att.name || att.label || "");
  return IMAGE_EXT_SET.has(ext);
}

export function inferMimeType(file: Pick<File, "name" | "type">): string {
  if (file.type && file.type.trim().length > 0) {
    return file.type.trim();
  }
  const ext = getFileExtension(file.name);
  if (ext && EXT_TO_MIME[ext]) {
    return EXT_TO_MIME[ext];
  }
  if (TEXT_EXT_SET.has(ext)) {
    return "text/plain";
  }
  return "application/octet-stream";
}

export function inferAttachmentKind(
  file: Pick<File, "name" | "type">
): AttachmentKind {
  const mime = inferMimeType(file).toLowerCase();
  if (mime.startsWith("image/")) return "image";
  const ext = getFileExtension(file.name);
  if (IMAGE_EXT_SET.has(ext)) return "image";
  return "file";
}

export function isTextPreviewable(name: string, mimeType?: string): boolean {
  const mime = (mimeType || "").toLowerCase();
  if (
    mime.startsWith("text/") ||
    mime === "application/json" ||
    mime === "application/xml" ||
    mime === "application/sql" ||
    mime === "application/toml" ||
    mime === "application/x-yaml" ||
    mime === "application/x-ndjson" ||
    mime === "application/javascript"
  ) {
    return true;
  }
  const ext = getFileExtension(name);
  return TEXT_EXT_SET.has(ext);
}

export function normalizeAttachment(att: AttachmentLike): ComposerAttachment {
  const name = att.name || att.label || "Attachment";
  const isImg = isImageAttachment(att);
  const kind: AttachmentKind = att.kind ?? (isImg ? "image" : "file");
  const mime_type =
    att.mime_type ||
    (isImg ? "image/png" : EXT_TO_MIME[getFileExtension(name)] || "application/octet-stream");
  return {
    id: att.id,
    kind,
    name,
    mime_type,
    size_bytes: typeof att.size_bytes === "number" ? att.size_bytes : 0,
    path: att.path,
    url: att.url,
    data_url: att.data_url,
    preview_text: att.preview_text,
    line_count: att.line_count,
    source: att.source,
    uploading: att.uploading,
    error: att.error,
  };
}

export function resolveAttachmentUrl(
  att: Pick<AttachmentLike, "url" | "data_url">,
  baseUrl?: string
): string | undefined {
  if (att.data_url) return att.data_url;
  if (!att.url) return undefined;
  let resolved = att.url;
  if (resolved.startsWith("/")) {
    resolved = `${resolveApiBaseUrl(baseUrl)}${resolved}`;
  }
  const token = getLocalApiToken();
  if (token && !resolved.includes("token=")) {
    const sep = resolved.includes("?") ? "&" : "?";
    resolved = `${resolved}${sep}token=${encodeURIComponent(token)}`;
  }
  return resolved;
}

export function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unitIdx = 0;
  while (value >= 1024 && unitIdx < units.length - 1) {
    value /= 1024;
    unitIdx += 1;
  }
  const decimals = unitIdx === 0 ? 0 : value >= 100 ? 0 : value >= 10 ? 1 : 1;
  return `${value.toFixed(decimals)} ${units[unitIdx]}`;
}

export function countLines(text: string): number {
  if (!text) return 0;
  return text.split(/\r\n|\r|\n/).length;
}

export function parseDataUrl(
  dataUrl: string
): { mimeType: string; base64: string } | null {
  const match = /^data:([^;,]+)?;base64,([\s\S]*)$/.exec(dataUrl);
  if (!match) return null;
  return {
    mimeType: match[1] || "application/octet-stream",
    base64: match[2],
  };
}

export function textToBase64(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const chunk = bytes.subarray(i, i + chunkSize);
    binary += String.fromCharCode(...chunk);
  }
  return btoa(binary);
}

function estimateBase64Bytes(base64: string): number {
  const clean = base64.replace(/\s+/g, "");
  if (!clean.length) return 0;
  const padding = clean.endsWith("==") ? 2 : clean.endsWith("=") ? 1 : 0;
  return Math.max(0, Math.floor((clean.length * 3) / 4) - padding);
}

function readFileAsDataUrl(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === "string") {
        resolve(reader.result);
      } else {
        reject(new Error("Failed to read file as data URL"));
      }
    };
    reader.onerror = () => {
      reject(reader.error ?? new Error("Failed to read file"));
    };
    reader.readAsDataURL(file);
  });
}

function loadImageElement(file: Blob): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const objectUrl = URL.createObjectURL(file);
    const img = new Image();
    img.onload = () => {
      URL.revokeObjectURL(objectUrl);
      resolve(img);
    };
    img.onerror = () => {
      URL.revokeObjectURL(objectUrl);
      reject(new Error("Could not decode image"));
    };
    img.src = objectUrl;
  });
}

function canvasHasTransparency(
  ctx: CanvasRenderingContext2D,
  width: number,
  height: number
): boolean {
  try {
    const { data } = ctx.getImageData(0, 0, width, height);
    // Stride by 4 pixels (16 bytes) for large images to stay fast while catching alpha edges
    const pixelCount = width * height;
    const step = pixelCount > 250_000 ? 16 : 4;
    for (let i = 3; i < data.length; i += step) {
      if (data[i] < 255) return true;
    }
    return false;
  } catch {
    return false;
  }
}

/**
 * Downscales oversized screenshots/photos via an offscreen `<canvas>` while
 * preserving PNG/GIF transparency when small or transparent.
 */
export async function compressImageToDataUrl(
  file: File,
  maxDim = 2048,
  quality = 0.88
): Promise<string> {
  const mime = inferMimeType(file).toLowerCase();
  const clampedQuality = Math.min(1, Math.max(0.1, quality));

  // Preserve small GIFs directly so animation & transparency remain intact
  if (mime === "image/gif" && file.size <= 4 * 1024 * 1024) {
    return readFileAsDataUrl(file);
  }

  if (typeof document === "undefined") {
    return readFileAsDataUrl(file);
  }

  let img: HTMLImageElement;
  try {
    img = await loadImageElement(file);
  } catch {
    return readFileAsDataUrl(file);
  }

  const origW = img.naturalWidth || img.width;
  const origH = img.naturalHeight || img.height;
  if (!origW || !origH) {
    return readFileAsDataUrl(file);
  }

  const needsResize = origW > maxDim || origH > maxDim;

  // Keep small PNGs / WebPs / GIFs untouched to preserve transparency and crispness
  if (!needsResize && (mime === "image/png" || mime === "image/gif") && file.size <= 1.5 * 1024 * 1024) {
    return readFileAsDataUrl(file);
  }
  if (!needsResize && file.size <= 600 * 1024) {
    return readFileAsDataUrl(file);
  }

  const scale = needsResize ? Math.min(maxDim / origW, maxDim / origH) : 1;
  const targetW = Math.max(1, Math.round(origW * scale));
  const targetH = Math.max(1, Math.round(origH * scale));

  const canvas = document.createElement("canvas");
  canvas.width = targetW;
  canvas.height = targetH;
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    return readFileAsDataUrl(file);
  }

  ctx.imageSmoothingEnabled = true;
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(img, 0, 0, targetW, targetH);

  const mayHaveAlpha =
    mime === "image/png" || mime === "image/gif" || mime === "image/webp";
  const hasAlpha = mayHaveAlpha ? canvasHasTransparency(ctx, targetW, targetH) : false;

  let outputDataUrl: string;
  if (hasAlpha) {
    // Keep PNG transparency when small, otherwise prefer WebP if supported and smaller
    outputDataUrl = canvas.toDataURL("image/png");
    if (outputDataUrl.length > 2.5 * 1024 * 1024) {
      const webpUrl = canvas.toDataURL("image/webp", clampedQuality);
      if (webpUrl.startsWith("data:image/webp") && webpUrl.length < outputDataUrl.length) {
        outputDataUrl = webpUrl;
      }
    }
  } else {
    outputDataUrl = canvas.toDataURL("image/jpeg", clampedQuality);
  }

  // If no resize was needed and re-encoding actually inflated size, keep original
  if (!needsResize) {
    const originalDataUrl = await readFileAsDataUrl(file);
    if (originalDataUrl.length <= outputDataUrl.length) {
      return originalDataUrl;
    }
  }

  return outputDataUrl;
}

/**
 * Encodes any File into a raw base64 string (without `data:...;base64,` prefix).
 */
export async function fileToBase64(file: File): Promise<string> {
  const dataUrl = await readFileAsDataUrl(file);
  const commaIdx = dataUrl.indexOf(",");
  if (commaIdx < 0) {
    throw new Error(`Unable to encode ${file.name} as base64`);
  }
  return dataUrl.slice(commaIdx + 1);
}

/**
 * Reads a fast text preview snippet for text/code/data files.
 * Returns `null` for binary files (images, PDFs, Office docs, NUL-containing blobs).
 */
export async function readTextPreview(
  file: File,
  maxChars = 600
): Promise<string | null> {
  const mime = inferMimeType(file);
  if (!isTextPreviewable(file.name, mime)) {
    return null;
  }
  try {
    const sliceBytes = Math.max(maxChars * 4, 8192);
    const slice = file.slice(0, sliceBytes);
    const text = await slice.text();
    if (!text || text.includes("\u0000")) {
      return null;
    }
    if (text.length <= maxChars) {
      return text;
    }
    return `${text.slice(0, maxChars).trimEnd()}…`;
  } catch {
    return null;
  }
}

/**
 * Reads both a bounded preview snippet and total line count for text files.
 */
export async function readTextPreviewAndLines(
  file: File,
  maxChars = 600
): Promise<{ preview_text: string; line_count: number } | null> {
  const mime = inferMimeType(file);
  if (!isTextPreviewable(file.name, mime)) {
    return null;
  }
  try {
    // Only scan full file for line count when <= 2 MB so huge logs never stall the UI
    if (file.size <= 2 * 1024 * 1024) {
      const fullText = await file.text();
      if (!fullText || fullText.includes("\u0000")) return null;
      return {
        preview_text:
          fullText.length <= maxChars
            ? fullText
            : `${fullText.slice(0, maxChars).trimEnd()}…`,
        line_count: countLines(fullText),
      };
    }
    const preview = await readTextPreview(file, maxChars);
    if (!preview) return null;
    return {
      preview_text: preview,
      line_count: countLines(preview),
    };
  } catch {
    return null;
  }
}

/**
 * Returns true when pasted text is large enough to collapse into an attachment chip
 * (>= 50 lines OR >= 4000 characters).
 */
export function shouldCollapseLargePaste(text: string): boolean {
  if (!text) return false;
  if (text.length >= LARGE_PASTE_CHAR_THRESHOLD) return true;
  return countLines(text) >= LARGE_PASTE_LINE_THRESHOLD;
}

/**
 * Builds a `ComposerAttachment` for a large pasted text block.
 */
export function createPastedTextAttachment(
  text: string,
  name?: string
): ComposerAttachment {
  const lineCount = countLines(text);
  const sizeBytes = new TextEncoder().encode(text).length;
  const previewLimit = 1200;
  const previewText =
    text.length <= previewLimit
      ? text
      : `${text.slice(0, previewLimit).trimEnd()}…`;

  return {
    id: generateAttachmentId(),
    kind: "pasted_text",
    name: name?.trim() || "pasted-text.txt",
    mime_type: "text/plain",
    size_bytes: sizeBytes,
    preview_text: previewText,
    line_count: lineCount,
    source: "paste",
  };
}

/**
 * Builds a `ComposerAttachment` referencing a workspace file or directory
 * selected from `@` mention autocomplete.
 */
export function createWorkspaceAttachment(entry: {
  kind: "file" | "directory";
  path: string;
  name: string;
  size_bytes?: number;
}): ComposerAttachment {
  return {
    id: generateAttachmentId(),
    kind: entry.kind,
    name: entry.name,
    mime_type:
      entry.kind === "directory"
        ? "inode/directory"
        : inferMimeType({ name: entry.name, type: "" }),
    size_bytes: entry.size_bytes ?? 0,
    path: entry.path,
    source: "workspace_mention",
  };
}

function buildLocalFallbackAttachment(
  payload: UploadAttachmentPayload
): ComposerAttachment {
  const kind: AttachmentKind =
    payload.kind ??
    (payload.mime_type.toLowerCase().startsWith("image/") ? "image" : "file");
  const isImg = kind === "image";
  return {
    id: generateAttachmentId(),
    kind,
    name: payload.name,
    mime_type: payload.mime_type,
    size_bytes: estimateBase64Bytes(payload.data_base64),
    data_url: isImg
      ? `data:${payload.mime_type};base64,${payload.data_base64}`
      : undefined,
    preview_text: payload.preview_text,
    line_count: payload.line_count,
    source: payload.source ?? "user_upload",
    uploading: false,
  };
}

/**
 * Uploads an attachment payload to `POST /api/threads/:id/attachments` and returns
 * the persisted `ComposerAttachment`. Falls back to a local in-memory attachment
 * when offline or when the endpoint is unavailable.
 */
export async function uploadAttachment(
  threadId: string,
  payload: UploadAttachmentPayload,
  baseUrl?: string
): Promise<ComposerAttachment> {
  const estimatedBytes = estimateBase64Bytes(payload.data_base64);
  if (estimatedBytes > MAX_ATTACHMENT_BYTES) {
    throw new Error(
      `Attachment "${payload.name}" exceeds the ${formatFileSize(MAX_ATTACHMENT_BYTES)} limit.`
    );
  }

  const root = resolveApiBaseUrl(baseUrl);
  const endpoint = `${root}/api/threads/${encodeURIComponent(threadId)}/attachments`;
  const headers = new Headers({ "Content-Type": "application/json" });
  const token = getLocalApiToken();
  if (token) {
    headers.set("Authorization", `Bearer ${token}`);
  }

  try {
    const resp = await fetch(endpoint, {
      method: "POST",
      headers,
      body: JSON.stringify(payload),
    });

    // Graceful local fallback if backend is restarting, proxy unavailable, or route not yet mounted
    if (resp.status === 404 || resp.status === 502 || resp.status === 503 || resp.status === 504) {
      return buildLocalFallbackAttachment(payload);
    }

    if (!resp.ok) {
      const errText = await resp.text().catch(() => "");
      throw new Error(
        errText.trim() || `Upload failed with HTTP ${resp.status}`
      );
    }

    const record = (await resp.json()) as AttachmentLike;
    const normalized = normalizeAttachment(record);

    // Keep an immediate local data_url preview for images if the server returned only `url`
    if (
      normalized.kind === "image" &&
      !normalized.data_url &&
      !normalized.url &&
      payload.data_base64
    ) {
      normalized.data_url = `data:${normalized.mime_type};base64,${payload.data_base64}`;
    }
    if (!normalized.preview_text && payload.preview_text) {
      normalized.preview_text = payload.preview_text;
    }
    if (normalized.line_count === undefined && payload.line_count !== undefined) {
      normalized.line_count = payload.line_count;
    }
    normalized.uploading = false;
    return normalized;
  } catch (err) {
    // TypeError is thrown by fetch() on offline / network failure
    if (err instanceof TypeError) {
      return buildLocalFallbackAttachment(payload);
    }
    throw err;
  }
}
