import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  copyRichHtml,
  downloadTextFile,
  isTableSeparator,
  markdownToRichHtml,
  splitTableRow,
  tableToCsv,
} from "./DeliverableActions";
import { emitToast } from "../lib/toast";
import { resolveAttachmentUrl } from "../lib/attachments";
import { parseWorkspaceFileRef } from "../state/navigationStore";
import "./Deliverables.css";

export { parseWorkspaceFileRef };

const LOCAL_IMAGE_EXT_RE = /\.(?:png|jpe?g|webp|gif|svg|bmp|ico|avif)(?:[?#].*)?$/i;

function resolveMarkdownImageUrl(rawSrc: string): string | null {
  const trimmed = rawSrc.trim().replace(/^<|>$/g, "");
  if (!trimmed) return null;
  const lower = trimmed.toLowerCase();
  if (lower.startsWith("javascript:") || lower.startsWith("vbscript:")) {
    return null;
  }
  if (lower.startsWith("data:image/")) {
    return trimmed;
  }
  if (lower.startsWith("https://") || lower.startsWith("http://")) {
    return trimmed;
  }
  if (trimmed.startsWith("/api/")) {
    return resolveAttachmentUrl({ url: trimmed }) ?? trimmed;
  }
  // Local file:/// URL, Windows absolute path (D:\... / D:/...), or relative image file
  if (
    lower.startsWith("file://") ||
    /^[a-zA-Z]:[\\/]/.test(trimmed) ||
    LOCAL_IMAGE_EXT_RE.test(trimmed)
  ) {
    const apiPath = `/api/workspace/image?path=${encodeURIComponent(trimmed)}`;
    return resolveAttachmentUrl({ url: apiPath }) ?? apiPath;
  }
  return null;
}

const MarkdownImageFigure: React.FC<{
  alt: string;
  rawSrc: string;
  compact?: boolean;
}> = ({ alt, rawSrc, compact = false }) => {
  const [lightboxOpen, setLightboxOpen] = useState(false);
  const [failed, setFailed] = useState(false);
  const resolvedSrc = useMemo(() => resolveMarkdownImageUrl(rawSrc), [rawSrc]);

  useEffect(() => {
    setFailed(false);
  }, [resolvedSrc]);

  useEffect(() => {
    if (!lightboxOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setLightboxOpen(false);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [lightboxOpen]);

  if (!resolvedSrc) {
    return <span className="md-image-fallback">{alt || rawSrc}</span>;
  }

  const label = alt.trim() || "Image";
  const downloadFilename = label
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-|-$/g, "")
    .slice(0, 48) || "jarvis-image";

  if (failed) {
    return (
      <div className={`md-image-broken ${compact ? "is-compact" : ""}`}>
        <span className="md-image-broken-title">{label}</span>
        <span className="md-image-broken-meta">Image unavailable ({rawSrc})</span>
      </div>
    );
  }

  return (
    <>
      <figure className={`md-image-figure ${compact ? "is-compact" : ""}`}>
        <button
          type="button"
          className="md-image-stage"
          onClick={() => setLightboxOpen(true)}
          title="Click to inspect full resolution"
          aria-label={`Inspect ${label} full size`}
        >
          <img
            src={resolvedSrc}
            alt={label}
            className="md-image-img"
            loading="lazy"
            onError={() => setFailed(true)}
          />
        </button>
        <figcaption className="md-image-footer">
          <span className="md-image-caption" title={label}>
            {label}
          </span>
          <div className="md-image-actions">
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => setLightboxOpen(true)}
            >
              Zoom
            </button>
            <a
              href={resolvedSrc}
              download={`${downloadFilename}.png`}
              className="btn-ghost btn-xs md-image-dl"
            >
              Download
            </a>
          </div>
        </figcaption>
      </figure>

      {lightboxOpen &&
        createPortal(
          <div
            className="md-image-lightbox"
            role="dialog"
            aria-modal="true"
            aria-label={label}
            onClick={(e) => {
              if (e.target === e.currentTarget) setLightboxOpen(false);
            }}
          >
            <div className="md-image-lightbox-bar">
              <strong className="md-image-lightbox-title">{label}</strong>
              <span className="spacer" />
              <a
                href={resolvedSrc}
                download={`${downloadFilename}.png`}
                className="btn-ghost btn-xs md-image-dl"
              >
                Download
              </a>
              <button
                type="button"
                className="btn-ghost btn-xs"
                onClick={() => setLightboxOpen(false)}
              >
                Close ✕
              </button>
            </div>
            <div
              className="md-image-lightbox-body"
              onClick={(e) => {
                if (e.target === e.currentTarget) setLightboxOpen(false);
              }}
            >
              <img src={resolvedSrc} alt={label} className="md-image-lightbox-img" />
            </div>
          </div>,
          document.body
        )}
    </>
  );
};

interface MarkdownBodyProps {
  content: string;
  /** Called with the plan's Markdown when the user clicks "Approve & Execute" on a ```plan card. */
  onApprovePlan?: (planText: string) => void;
  /** When provided, [[target]] / [[target|label]] render as clickable wiki-link chips. */
  onOpenWikiLink?: (target: string) => void;
  /** When provided, workspace-relative file paths (e.g. `src/app.ts:42`) open in the Files workbench. */
  onOpenFile?: (filePath: string, line?: number) => void;
}

function renderInline(
  text: string,
  onOpenWikiLink?: (target: string) => void,
  onOpenFile?: (filePath: string, line?: number) => void
): React.ReactNode[] {
  const nodes: React.ReactNode[] = [];
  // Matches `code`, **bold**, *italic*, [[wikilink]], ![alt](src), or [label](href)
  const pattern =
    /(`[^`]+`|\*\*[^*]+\*\*|\*[^*\n]+\*|\[\[[^\]]+\]\]|!\[[^\]]*\]\([^)\n]+\)|\[[^\]]+\]\([^)\s]+\))/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  let keyIdx = 0;

  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(text.slice(lastIndex, match.index));
    }
    const token = match[0];
    if (token.startsWith("`") && token.endsWith("`")) {
      const codeText = token.slice(1, -1);
      const fileRef = onOpenFile ? parseWorkspaceFileRef(codeText) : null;
      if (fileRef && onOpenFile) {
        nodes.push(
          <button
            key={keyIdx++}
            type="button"
            className="md-file-ref"
            title={
              fileRef.line
                ? `Open ${fileRef.path} at line ${fileRef.line} in Files`
                : `Open ${fileRef.path} in Files`
            }
            onClick={() => onOpenFile(fileRef.path, fileRef.line ?? undefined)}
          >
            <code className="md-file-ref-code">{codeText}</code>
            <span className="md-file-ref-icon" aria-hidden="true">
              ↗
            </span>
          </button>
        );
      } else {
        nodes.push(
          <code key={keyIdx++} className="md-inline-code">
            {codeText}
          </code>
        );
      }
    } else if (token.startsWith("**") && token.endsWith("**")) {
      nodes.push(<strong key={keyIdx++}>{token.slice(2, -2)}</strong>);
    } else if (token.startsWith("[[")) {
      const inner = token.slice(2, -2);
      const pipe = inner.indexOf("|");
      const target = (pipe >= 0 ? inner.slice(0, pipe) : inner).trim();
      const label = (pipe >= 0 ? inner.slice(pipe + 1) : inner).trim();
      if (onOpenWikiLink && target) {
        nodes.push(
          <button
            key={keyIdx++}
            type="button"
            className="md-wikilink"
            title={`Open ${target}`}
            onClick={() => onOpenWikiLink(target)}
          >
            {label || target}
          </button>
        );
      } else {
        nodes.push(token);
      }
    } else if (token.startsWith("*") && token.endsWith("*")) {
      nodes.push(<em key={keyIdx++}>{token.slice(1, -1)}</em>);
    } else if (token.startsWith("![")) {
      const imgMatch = token.match(/^!\[([^\]]*)\]\(([^)\n]+)\)$/);
      if (imgMatch) {
        nodes.push(
          <MarkdownImageFigure
            key={keyIdx++}
            alt={imgMatch[1]}
            rawSrc={imgMatch[2]}
            compact
          />
        );
      } else {
        nodes.push(token);
      }
    } else if (token.startsWith("[")) {
      const linkMatch = token.match(/^\[([^\]]+)\]\(([^)\s]+)\)$/);
      if (linkMatch) {
        const label = linkMatch[1];
        const href = linkMatch[2];
        if (/^https?:\/\//i.test(href)) {
          nodes.push(
            <a
              key={keyIdx++}
              href={href}
              target="_blank"
              rel="noopener noreferrer"
              className="md-link"
            >
              {label}
            </a>
          );
        } else {
          const fileRef = onOpenFile ? parseWorkspaceFileRef(href) : null;
          if (fileRef && onOpenFile) {
            nodes.push(
              <button
                key={keyIdx++}
                type="button"
                className="md-file-ref md-file-link"
                title={
                  fileRef.line
                    ? `Open ${fileRef.path} at line ${fileRef.line} in Files`
                    : `Open ${fileRef.path} in Files`
                }
                onClick={() => onOpenFile(fileRef.path, fileRef.line ?? undefined)}
              >
                <span className="md-file-ref-label">{label}</span>
                <span className="md-file-ref-icon" aria-hidden="true">
                  ↗
                </span>
              </button>
            );
          } else {
            nodes.push(token);
          }
        }
      } else {
        nodes.push(token);
      }
    }
    lastIndex = pattern.lastIndex;
  }

  if (lastIndex < text.length) {
    nodes.push(text.slice(lastIndex));
  }
  return nodes;
}

function useCopyFlash(): [string | null, (label: string) => void] {
  const [flash, setFlash] = useState<string | null>(null);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const show = useCallback((label: string) => {
    setFlash(label);
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setFlash(null), 1500);
  }, []);
  return [flash, show];
}

const CodeBlock: React.FC<{ lang: string; code: string }> = ({ lang, code }) => {
  const [copied, setCopied] = useState(false);

  const handleCopy = () => {
    void navigator.clipboard?.writeText(code).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    });
  };

  return (
    <div className="md-code-block">
      <div className="md-code-header">
        <span>{lang || "code"}</span>
        <button type="button" className="btn-ghost btn-xs" onClick={handleCopy}>
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
      <pre>
        <code>{code}</code>
      </pre>
    </div>
  );
};

/* ------------------------------------------------------------------ */
/* Mermaid                                                             */
/* ------------------------------------------------------------------ */

type MermaidApi = (typeof import("mermaid"))["default"];
let mermaidLoader: Promise<MermaidApi> | null = null;
function loadMermaid(): Promise<MermaidApi> {
  if (!mermaidLoader) {
    const p = import("mermaid").then((m) => m.default);
    p.catch(() => {
      mermaidLoader = null;
    });
    mermaidLoader = p;
  }
  return mermaidLoader;
}

// Mermaid keeps global config, so serialize renders.
let renderChain: Promise<unknown> = Promise.resolve();
let mermaidCounter = 0;

function detectDark(): boolean {
  const el = document.documentElement;
  const t = (el.dataset.theme || el.getAttribute("data-theme") || "").toLowerCase();
  if (t === "dark") return true;
  if (t === "light") return false;
  return window.matchMedia?.("(prefers-color-scheme: dark)").matches ?? true;
}

function useIsDark(): boolean {
  const [dark, setDark] = useState(detectDark);
  useEffect(() => {
    const update = () => setDark(detectDark());
    const obs = new MutationObserver(update);
    obs.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme", "class"],
    });
    const mq = window.matchMedia?.("(prefers-color-scheme: dark)");
    mq?.addEventListener?.("change", update);
    return () => {
      obs.disconnect();
      mq?.removeEventListener?.("change", update);
    };
  }, []);
  return dark;
}

async function renderMermaid(code: string, dark: boolean): Promise<string | null> {
  const run = async (): Promise<string | null> => {
    const mermaid = await loadMermaid();
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      theme: dark ? "dark" : "default",
      htmlLabels: false,
      flowchart: { htmlLabels: false },
    } as Parameters<MermaidApi["initialize"]>[0]);
    const ok = await mermaid.parse(code, { suppressErrors: true });
    if (!ok) return null;
    const id = `jarvis-mmd-${++mermaidCounter}`;
    try {
      const { svg } = await mermaid.render(id, code);
      return svg;
    } finally {
      document.getElementById(id)?.remove();
      document.getElementById(`d${id}`)?.remove();
    }
  };
  const next = renderChain.then(run, run);
  renderChain = next.catch(() => null);
  return next;
}

function svgDimensions(svg: string): { w: number; h: number } {
  const vb = svg.match(/viewBox="([\d.\-\s,]+)"/);
  if (vb) {
    const p = vb[1].trim().split(/[\s,]+/).map(Number);
    if (p.length === 4 && p[2] > 0 && p[3] > 0) return { w: p[2], h: p[3] };
  }
  return { w: 1200, h: 800 };
}

const INLINE_SVG_PROPS = [
  "fill",
  "fill-opacity",
  "stroke",
  "stroke-width",
  "stroke-dasharray",
  "stroke-opacity",
  "opacity",
  "font-family",
  "font-size",
  "font-weight",
  "text-anchor",
  "dominant-baseline",
  "color",
] as const;

function utf8ToBase64(str: string): string {
  const bytes = new TextEncoder().encode(str);
  let bin = "";
  for (let i = 0; i < bytes.length; i++) {
    bin += String.fromCharCode(bytes[i]);
  }
  return btoa(bin);
}

function resolveSvgDimensions(
  liveSvg: SVGSVGElement,
  fallbackSvg: string
): { w: number; h: number; viewBox: string } {
  const vbAttr = liveSvg.getAttribute("viewBox");
  if (vbAttr) {
    const p = vbAttr.trim().split(/[\s,]+/).map(Number);
    if (p.length === 4 && p[2] > 0 && p[3] > 0) {
      return { w: p[2], h: p[3], viewBox: vbAttr.trim() };
    }
  }
  const rect = liveSvg.getBoundingClientRect();
  if (rect.width > 0 && rect.height > 0) {
    const w = Math.ceil(rect.width);
    const h = Math.ceil(rect.height);
    return { w, h, viewBox: `0 0 ${w} ${h}` };
  }
  const { w, h } = svgDimensions(fallbackSvg);
  return { w, h, viewBox: `0 0 ${w} ${h}` };
}

function inlineSvgStyles(liveRoot: Element, cloneRoot: Element): void {
  const liveStack: Element[] = [liveRoot];
  const cloneStack: Element[] = [cloneRoot];
  while (liveStack.length > 0) {
    const liveEl = liveStack.pop()!;
    const cloneEl = cloneStack.pop()!;
    const cs = window.getComputedStyle(liveEl);
    if (cloneEl instanceof SVGElement || cloneEl instanceof HTMLElement) {
      for (const prop of INLINE_SVG_PROPS) {
        const val = cs.getPropertyValue(prop);
        if (val) cloneEl.style.setProperty(prop, val);
      }
    }
    const liveChildren = liveEl.children;
    const cloneChildren = cloneEl.children;
    const len = Math.min(liveChildren.length, cloneChildren.length);
    for (let i = 0; i < len; i++) {
      liveStack.push(liveChildren[i]);
      cloneStack.push(cloneChildren[i]);
    }
  }
}

function buildStyledSvgXml(
  svgString: string,
  liveSvg: SVGSVGElement | null
): { xml: string; w: number; h: number } {
  let tempHost: HTMLDivElement | null = null;
  let sourceSvg = liveSvg;
  try {
    if (!sourceSvg) {
      tempHost = document.createElement("div");
      tempHost.style.position = "fixed";
      tempHost.style.left = "-99999px";
      tempHost.style.top = "0";
      tempHost.style.visibility = "hidden";
      tempHost.innerHTML = svgString;
      document.body.appendChild(tempHost);
      sourceSvg = tempHost.querySelector("svg");
    }
    if (!sourceSvg) {
      const { w, h } = svgDimensions(svgString);
      return { xml: svgString, w, h };
    }
    const { w, h, viewBox } = resolveSvgDimensions(sourceSvg, svgString);
    const clone = sourceSvg.cloneNode(true) as SVGSVGElement;
    inlineSvgStyles(sourceSvg, clone);
    clone.setAttribute("xmlns", "http://www.w3.org/2000/svg");
    clone.setAttribute("xmlns:xlink", "http://www.w3.org/1999/xlink");
    clone.setAttribute("width", String(Math.ceil(w)));
    clone.setAttribute("height", String(Math.ceil(h)));
    clone.setAttribute("viewBox", viewBox);
    clone.style.maxWidth = "none";
    const xml = new XMLSerializer().serializeToString(clone);
    return { xml, w: Math.ceil(w), h: Math.ceil(h) };
  } finally {
    tempHost?.remove();
  }
}

async function svgToPngBlob(
  svg: string,
  liveSvg: SVGSVGElement | null,
  dark: boolean
): Promise<Blob> {
  const { xml, w, h } = buildStyledSvgXml(svg, liveSvg);
  const url = `data:image/svg+xml;base64,${utf8ToBase64(xml)}`;
  const img = new Image();
  await new Promise<void>((resolve, reject) => {
    img.onload = () => resolve();
    img.onerror = () => reject(new Error("Could not rasterize diagram"));
    img.src = url;
  });
  const scale = 2;
  const pad = 24;
  const canvas = document.createElement("canvas");
  canvas.width = Math.round((w + pad * 2) * scale);
  canvas.height = Math.round((h + pad * 2) * scale);
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("Canvas unavailable");
  ctx.fillStyle = dark ? "#111318" : "#ffffff";
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  ctx.drawImage(img, pad * scale, pad * scale, w * scale, h * scale);
  return await new Promise<Blob>((resolve, reject) =>
    canvas.toBlob((b) => (b ? resolve(b) : reject(new Error("PNG export failed"))), "image/png")
  );
}

function downloadBlob(filename: string, blob: Blob): void {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 2000);
}

const MermaidModal: React.FC<{ svg: string; onClose: () => void }> = ({ svg, onClose }) => {
  const [zoom, setZoom] = useState(1);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);
  return createPortal(
    <div className="mermaid-modal" role="dialog" aria-label="Diagram preview">
      <div className="mermaid-modal-bar">
        <strong>Mermaid Diagram</strong>
        <span className="spacer" />
        <button
          type="button"
          className="btn-ghost btn-xs"
          onClick={() => setZoom((z) => Math.max(0.25, z - 0.25))}
        >
          −
        </button>
        <span>{Math.round(zoom * 100)}%</span>
        <button
          type="button"
          className="btn-ghost btn-xs"
          onClick={() => setZoom((z) => Math.min(4, z + 0.25))}
        >
          +
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={() => setZoom(1)}>
          Reset
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={onClose}>
          Close ✕
        </button>
      </div>
      <div
        className="mermaid-modal-body"
        onClick={(e) => e.target === e.currentTarget && onClose()}
      >
        <div
          className="mermaid-modal-inner"
          style={{ transform: `scale(${zoom})` }}
          dangerouslySetInnerHTML={{ __html: svg }}
        />
      </div>
    </div>,
    document.body
  );
};

const MermaidBlock: React.FC<{ code: string }> = ({ code }) => {
  const dark = useIsDark();
  const [svg, setSvg] = useState<string | null>(null);
  const [pending, setPending] = useState(true);
  const [view, setView] = useState<"diagram" | "source">("diagram");
  const [zoomOpen, setZoomOpen] = useState(false);
  const [flash, showFlash] = useCopyFlash();
  const [dlFlash, setDlFlash] = useState<"svg" | "png" | null>(null);
  const dlTimer = useRef<number | undefined>(undefined);
  const canvasRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => () => window.clearTimeout(dlTimer.current), []);
  const showDl = (which: "svg" | "png") => {
    setDlFlash(which);
    window.clearTimeout(dlTimer.current);
    dlTimer.current = window.setTimeout(() => setDlFlash(null), 2000);
  };

  useEffect(() => {
    let cancelled = false;
    setPending(true);
    // Debounce so streaming text doesn't trigger a render per token.
    const t = window.setTimeout(() => {
      renderMermaid(code, dark)
        .then((out) => {
          if (cancelled) return;
          setSvg(out);
          setPending(false);
        })
        .catch(() => {
          if (cancelled) return;
          setSvg(null);
          setPending(false);
        });
    }, 350);
    return () => {
      cancelled = true;
      window.clearTimeout(t);
    };
  }, [code, dark]);

  const showSource = view === "source" || (!svg && !pending);

  const copyCode = () => {
    void navigator.clipboard
      ?.writeText(code)
      .then(() => {
        showFlash("Copied ✓");
        emitToast({ kind: "ok", title: "Copied to clipboard" });
      })
      .catch(() => emitToast({ kind: "err", title: "Copy failed" }));
  };
  const dlSvg = () => {
    if (!svg) return;
    try {
      const liveSvg = canvasRef.current?.querySelector("svg") ?? null;
      const { xml } = buildStyledSvgXml(svg, liveSvg);
      downloadBlob("diagram.svg", new Blob([xml], { type: "image/svg+xml;charset=utf-8" }));
      showDl("svg");
      emitToast({
        kind: "ok",
        title: "Downloaded diagram.svg",
        detail: "Saved to your Downloads folder",
      });
    } catch (err) {
      emitToast({
        kind: "err",
        title: "Could not download diagram.svg",
        detail: err instanceof Error ? err.message : undefined,
      });
    }
  };
  const dlPng = () => {
    if (!svg) return;
    const liveSvg = canvasRef.current?.querySelector("svg") ?? null;
    svgToPngBlob(svg, liveSvg, dark)
      .then((b) => {
        downloadBlob("diagram.png", b);
        showDl("png");
        emitToast({
          kind: "ok",
          title: "Downloaded diagram.png",
          detail: "Saved to your Downloads folder",
        });
      })
      .catch((err: unknown) => {
        showFlash("PNG failed");
        emitToast({
          kind: "err",
          title: "Could not export diagram.png",
          detail: err instanceof Error ? err.message : "Diagram rasterization failed",
        });
      });
  };

  return (
    <div className="mermaid-block">
      <div className="mermaid-toolbar">
        <span className="mermaid-label">Mermaid Diagram</span>
        {svg && (
          <div className="mermaid-seg" role="group" aria-label="View">
            <button
              type="button"
              className={view === "source" ? "active" : ""}
              onClick={() => setView("source")}
            >
              Source
            </button>
            <button
              type="button"
              className={view === "diagram" ? "active" : ""}
              onClick={() => setView("diagram")}
            >
              Diagram
            </button>
          </div>
        )}
        {svg && (
          <>
            <button type="button" className="btn-ghost btn-xs" onClick={() => setZoomOpen(true)}>
              Zoom
            </button>
            <button type="button" className="btn-ghost btn-xs" onClick={dlSvg}>
              {dlFlash === "svg" ? "SVG Saved ✓" : "Download SVG"}
            </button>
            <button type="button" className="btn-ghost btn-xs" onClick={dlPng}>
              {dlFlash === "png" ? "PNG Saved ✓" : "Download PNG"}
            </button>
          </>
        )}
        <button type="button" className="btn-ghost btn-xs" onClick={copyCode}>
          {flash ?? "Copy Code"}
        </button>
      </div>
      {showSource ? (
        <pre>
          <code>{code}</code>
        </pre>
      ) : svg ? (
        <div ref={canvasRef} className="mermaid-canvas" dangerouslySetInnerHTML={{ __html: svg }} />
      ) : (
        <div className="mermaid-loading">Rendering diagram…</div>
      )}
      {!svg && <div className="mermaid-note">Diagram preview appears once syntax completes</div>}
      {zoomOpen && svg && <MermaidModal svg={svg} onClose={() => setZoomOpen(false)} />}
    </div>
  );
};

/* ------------------------------------------------------------------ */
/* Plan / Draft deliverable cards                                      */
/* ------------------------------------------------------------------ */

const DeliverableCard: React.FC<{
  kind: "plan" | "draft";
  body: string;
  onApprovePlan?: (planText: string) => void;
  onOpenWikiLink?: (target: string) => void;
  onOpenFile?: (filePath: string, line?: number) => void;
}> = ({ kind, body, onApprovePlan, onOpenWikiLink, onOpenFile }) => {
  const [flash, showFlash] = useCopyFlash();
  const [approved, setApproved] = useState(false);

  const copy = () => {
    void navigator.clipboard
      ?.writeText(body)
      .then(() => {
        showFlash("Copied ✓");
        emitToast({ kind: "ok", title: "Copied to clipboard" });
      })
      .catch(() => emitToast({ kind: "err", title: "Copy failed" }));
  };
  const copyRich = () => {
    copyRichHtml(markdownToRichHtml(body), body)
      .then(() => {
        showFlash("Rich HTML copied ✓");
        emitToast({ kind: "ok", title: "Copied to clipboard" });
      })
      .catch(() => {
        showFlash("Copy failed");
        emitToast({ kind: "err", title: "Copy failed" });
      });
  };

  return (
    <div className={`deliv-card ${kind}`}>
      <div className="deliv-card-header">
        <span className="deliv-badge">{kind === "plan" ? "Action Plan" : "Draft Deliverable"}</span>
        <button type="button" className="btn-ghost btn-xs" onClick={copy}>
          {flash === "Copied ✓" ? flash : "Copy"}
        </button>
        <button type="button" className="btn-ghost btn-xs" onClick={copyRich}>
          {flash === "Rich HTML copied ✓" || flash === "Copy failed" ? flash : "Copy Rich HTML"}
        </button>
        {kind === "plan" && onApprovePlan && (
          <button
            type="button"
            className="deliv-approve"
            disabled={approved}
            onClick={() => {
              setApproved(true);
              onApprovePlan(body);
            }}
          >
            {approved ? "Approved ✓" : "Approve & Execute"}
          </button>
        )}
      </div>
      <div className="deliv-card-body">
        <MarkdownBody
          content={body}
          onOpenWikiLink={onOpenWikiLink}
          onOpenFile={onOpenFile}
        />
      </div>
    </div>
  );
};

/* ------------------------------------------------------------------ */
/* Tables                                                              */
/* ------------------------------------------------------------------ */

const TableExportButton: React.FC<{ headers: string[]; rows: string[][] }> = ({
  headers,
  rows,
}) => {
  const [flash, showFlash] = useCopyFlash();
  return (
    <div className="md-table-toolbar">
      <button
        type="button"
        className="btn-ghost btn-xs"
        onClick={() => {
          try {
            downloadTextFile("table.csv", "\ufeff" + tableToCsv(headers, rows), "text/csv");
            showFlash("CSV Saved ✓");
            emitToast({
              kind: "ok",
              title: "Downloaded table.csv",
              detail: "Saved to your Downloads folder",
            });
          } catch (err) {
            emitToast({
              kind: "err",
              title: "Could not download table.csv",
              detail: err instanceof Error ? err.message : undefined,
            });
          }
        }}
      >
        {flash ?? "Export CSV"}
      </button>
    </div>
  );
};

export const MarkdownBody: React.FC<MarkdownBodyProps> = ({
  content,
  onApprovePlan,
  onOpenWikiLink,
  onOpenFile,
}) => {
  const blocks = useMemo(() => {
    const inline = (t: string) => renderInline(t, onOpenWikiLink, onOpenFile);
    const lines = content.replace(/\r\n/g, "\n").split("\n");
    const out: React.ReactNode[] = [];
    let i = 0;
    let blockKey = 0;

    while (i < lines.length) {
      const line = lines[i];

      // Fenced code block (3+ backticks; nested fences allowed inside plan/draft)
      const fenceMatch = line.match(/^(`{3,})([\w-]*)\s*$/);
      if (fenceMatch) {
        const fenceLen = fenceMatch[1].length;
        const lang = (fenceMatch[2] || "").toLowerCase();
        const nestable = lang === "plan" || lang === "draft";
        const codeLines: string[] = [];
        let depth = 0;
        i++;
        while (i < lines.length) {
          const l = lines[i];
          const closing = /^(`{3,})\s*$/.exec(l);
          if (nestable && fenceLen === 3) {
            if (/^`{3,}[\w-]+\s*$/.test(l)) depth++;
            else if (closing) {
              if (depth > 0) depth--;
              else break;
            }
          } else if (closing && closing[1].length >= fenceLen) {
            break;
          }
          codeLines.push(l);
          i++;
        }
        i++; // skip closing fence
        const code = codeLines.join("\n");
        if (lang === "mermaid") {
          out.push(<MermaidBlock key={blockKey++} code={code} />);
        } else if (nestable) {
          out.push(
            <DeliverableCard
              key={blockKey++}
              kind={lang as "plan" | "draft"}
              body={code}
              onApprovePlan={onApprovePlan}
              onOpenWikiLink={onOpenWikiLink}
              onOpenFile={onOpenFile}
            />
          );
        } else {
          out.push(<CodeBlock key={blockKey++} lang={lang} code={code} />);
        }
        continue;
      }

      // Blank line
      if (!line.trim()) {
        i++;
        continue;
      }

      // Standalone Markdown image block: ![caption](url)
      const imageBlockMatch = line.match(/^\s*!\[([^\]]*)\]\(([^)\n]+)\)\s*$/);
      if (imageBlockMatch) {
        out.push(
          <MarkdownImageFigure
            key={blockKey++}
            alt={imageBlockMatch[1]}
            rawSrc={imageBlockMatch[2]}
          />
        );
        i++;
        continue;
      }

      // Horizontal rule
      if (/^[-*_]{3,}\s*$/.test(line.trim())) {
        out.push(<hr key={blockKey++} className="md-hr" />);
        i++;
        continue;
      }

      // Headings
      const headingMatch = line.match(/^(#{1,4})\s+(.+)$/);
      if (headingMatch) {
        const level = headingMatch[1].length;
        const text = inline(headingMatch[2]);
        if (level === 1) out.push(<h1 key={blockKey++} className="md-h1">{text}</h1>);
        else if (level === 2) out.push(<h2 key={blockKey++} className="md-h2">{text}</h2>);
        else if (level === 3) out.push(<h3 key={blockKey++} className="md-h3">{text}</h3>);
        else out.push(<h4 key={blockKey++} className="md-h4">{text}</h4>);
        i++;
        continue;
      }

      // Unordered list
      if (/^\s*[-*]\s+/.test(line)) {
        const items: React.ReactNode[] = [];
        while (i < lines.length && /^\s*[-*]\s+/.test(lines[i])) {
          const itemText = lines[i].replace(/^\s*[-*]\s+/, "");
          items.push(<li key={i}>{inline(itemText)}</li>);
          i++;
        }
        out.push(<ul key={blockKey++} className="md-list">{items}</ul>);
        continue;
      }

      // Ordered list
      if (/^\s*\d+\.\s+/.test(line)) {
        const items: React.ReactNode[] = [];
        while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
          const itemText = lines[i].replace(/^\s*\d+\.\s+/, "");
          items.push(<li key={i}>{inline(itemText)}</li>);
          i++;
        }
        out.push(<ol key={blockKey++} className="md-list md-ol">{items}</ol>);
        continue;
      }

      // Blockquote
      if (line.startsWith("> ")) {
        const quoteLines: string[] = [];
        while (i < lines.length && lines[i].startsWith("> ")) {
          quoteLines.push(lines[i].slice(2));
          i++;
        }
        out.push(
          <blockquote key={blockKey++} className="md-quote">
            {inline(quoteLines.join(" "))}
          </blockquote>
        );
        continue;
      }

      // GFM Table (header row + separator row like |---|---|)
      if (line.includes("|") && isTableSeparator(lines[i + 1])) {
        const headers = splitTableRow(line);
        i += 2; // skip header + separator
        const rows: string[][] = [];
        while (i < lines.length && lines[i].trim() && lines[i].includes("|")) {
          const cells = splitTableRow(lines[i]);
          rows.push(headers.map((_, c) => cells[c] ?? ""));
          i++;
        }

        out.push(
          <div key={blockKey++} className="md-table-wrap">
            <TableExportButton headers={headers} rows={rows} />
            <table className="md-table">
              <thead>
                <tr>
                  {headers.map((h, idx) => (
                    <th key={idx}>{inline(h)}</th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {rows.map((cells, rIdx) => (
                  <tr key={rIdx}>
                    {cells.map((cell, cIdx) => (
                      <td key={cIdx}>{inline(cell)}</td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        );
        continue;
      }

      // Paragraph
      const paraLines: string[] = [];
      while (
        i < lines.length &&
        lines[i].trim() &&
        !lines[i].startsWith("```") &&
        !/^\s*!\[([^\]]*)\]\(([^)\n]+)\)\s*$/.test(lines[i]) &&
        !/^#{1,4}\s+/.test(lines[i]) &&
        !/^\s*[-*]\s+/.test(lines[i]) &&
        !/^\s*\d+\.\s+/.test(lines[i]) &&
        !lines[i].startsWith("> ") &&
        !(lines[i].includes("|") && isTableSeparator(lines[i + 1]))
      ) {
        paraLines.push(lines[i]);
        i++;
      }
      if (paraLines.length === 0) {
        // Safety net (e.g. an unmatched fence-like line): never loop forever.
        paraLines.push(lines[i]);
        i++;
      }
      out.push(
        <p key={blockKey++} className="md-p">
          {inline(paraLines.join(" "))}
        </p>
      );
    }
    return out;
  }, [content, onApprovePlan, onOpenWikiLink, onOpenFile]);

  return <div className="md-root">{blocks}</div>;
};
