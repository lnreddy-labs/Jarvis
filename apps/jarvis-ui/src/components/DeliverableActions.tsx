import React, { useCallback, useEffect, useRef, useState } from "react";
import { emitToast } from "../lib/toast";
import "./Deliverables.css";

/* ------------------------------------------------------------------ */
/* Pure helpers (exported for reuse by MarkdownBody / ThreadChat / …)  */
/* ------------------------------------------------------------------ */

const TABLE_SEPARATOR_RE = /^\s*\|?\s*:?-{3,}:?\s*(\|\s*:?-{3,}:?\s*)+\|?\s*$/;

export function isTableSeparator(line: string | undefined): boolean {
  return line !== undefined && TABLE_SEPARATOR_RE.test(line);
}

/** Split a GFM table row into trimmed cells (honours `\|` escapes). */
export function splitTableRow(rowLine: string): string[] {
  let s = rowLine.trim();
  if (s.startsWith("|")) s = s.slice(1);
  if (s.endsWith("|") && !s.endsWith("\\|")) s = s.slice(0, -1);
  const cells: string[] = [];
  let cur = "";
  for (let k = 0; k < s.length; k++) {
    const ch = s[k];
    if (ch === "\\" && s[k + 1] === "|") {
      cur += "|";
      k++;
    } else if (ch === "|") {
      cells.push(cur.trim());
      cur = "";
    } else {
      cur += ch;
    }
  }
  cells.push(cur.trim());
  return cells;
}

/** Strip inline markdown (bold/italic/code/links/wikilinks) down to plain text. */
export function stripInlineMarkdown(text: string): string {
  return text
    .replace(/\[\[([^\]|]+)\|([^\]]+)\]\]/g, "$2")
    .replace(/\[\[([^\]]+)\]\]/g, "$1")
    .replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, "$1")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/\*([^*\n]+)\*/g, "$1");
}

function csvEscape(value: string): string {
  return /[",\r\n]/.test(value) ? `"${value.replace(/"/g, '""')}"` : value;
}

/** Build an RFC-4180 CSV string (CRLF line endings) from headers + rows. */
export function tableToCsv(headers: string[], rows: string[][]): string {
  const all = [headers, ...rows];
  return all
    .map((r) => r.map((c) => csvEscape(stripInlineMarkdown(c ?? ""))).join(","))
    .join("\r\n");
}

export interface ParsedMarkdownTable {
  headers: string[];
  rows: string[][];
  /** Index of the line after the table. */
  endLine: number;
}

function parseTableAt(lines: string[], start: number): ParsedMarkdownTable | null {
  if (!lines[start]?.includes("|") || !isTableSeparator(lines[start + 1])) return null;
  const headers = splitTableRow(lines[start]);
  let i = start + 2;
  const rows: string[][] = [];
  while (i < lines.length && lines[i].trim() && lines[i].includes("|")) {
    const cells = splitTableRow(lines[i]);
    rows.push(headers.map((_, idx) => cells[idx] ?? ""));
    i++;
  }
  return { headers, rows, endLine: i };
}

/** Extract the first Markdown table in `md` as CSV (RFC-4180), or null if none. */
export function extractFirstMarkdownTableCsv(md: string): string | null {
  const lines = md.replace(/\r\n/g, "\n").split("\n");
  let inFence = false;
  for (let i = 0; i < lines.length; i++) {
    if (/^\s*```/.test(lines[i])) {
      inFence = !inFence;
      continue;
    }
    if (inFence) continue;
    const t = parseTableAt(lines, i);
    if (t) return tableToCsv(t.headers, t.rows);
  }
  return null;
}

function escapeHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

const S = {
  body: "font-family:Calibri,'Segoe UI',Arial,sans-serif;font-size:11pt;line-height:1.5;color:#1f2937;",
  h1: "font-size:20pt;font-weight:700;color:#111827;margin:18px 0 8px;",
  h2: "font-size:16pt;font-weight:700;color:#111827;margin:16px 0 6px;",
  h3: "font-size:13pt;font-weight:700;color:#1f2937;margin:14px 0 4px;",
  h4: "font-size:11pt;font-weight:700;color:#374151;margin:12px 0 4px;",
  p: "margin:0 0 10px;",
  ul: "margin:0 0 10px;padding-left:22px;",
  li: "margin:0 0 3px;",
  quote: "margin:0 0 10px;padding:4px 12px;border-left:3px solid #9ca3af;color:#4b5563;",
  code: "font-family:Consolas,'Courier New',monospace;font-size:10pt;background:#f3f4f6;padding:1px 4px;border-radius:3px;",
  pre: "font-family:Consolas,'Courier New',monospace;font-size:10pt;background:#f3f4f6;border:1px solid #e5e7eb;padding:8px 10px;margin:0 0 10px;white-space:pre-wrap;",
  table: "border-collapse:collapse;margin:0 0 12px;width:100%;",
  th: "border:1px solid #d1d5db;background:#f3f4f6;padding:6px 10px;text-align:left;font-weight:700;",
  td: "border:1px solid #d1d5db;padding:6px 10px;vertical-align:top;",
  hr: "border:none;border-top:1px solid #d1d5db;margin:14px 0;",
  a: "color:#2563eb;text-decoration:underline;",
};

function inlineHtml(text: string): string {
  const pattern =
    /(`[^`]+`|\*\*[^*]+\*\*|\*[^*\n]+\*|\[\[[^\]]+\]\]|\[[^\]]+\]\(https?:\/\/[^\s)]+\))/g;
  let out = "";
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = pattern.exec(text)) !== null) {
    out += escapeHtml(text.slice(last, m.index));
    const tok = m[0];
    if (tok.startsWith("`")) {
      out += `<code style="${S.code}">${escapeHtml(tok.slice(1, -1))}</code>`;
    } else if (tok.startsWith("**")) {
      out += `<strong>${escapeHtml(tok.slice(2, -2))}</strong>`;
    } else if (tok.startsWith("[[")) {
      const inner = tok.slice(2, -2);
      const label = inner.includes("|") ? inner.split("|").slice(1).join("|") : inner;
      out += escapeHtml(label.trim());
    } else if (tok.startsWith("[")) {
      const lm = tok.match(/^\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)$/);
      out += lm
        ? `<a href="${escapeHtml(lm[2])}" style="${S.a}">${escapeHtml(lm[1])}</a>`
        : escapeHtml(tok);
    } else {
      out += `<em>${escapeHtml(tok.slice(1, -1))}</em>`;
    }
    last = pattern.lastIndex;
  }
  out += escapeHtml(text.slice(last));
  return out;
}

/** Convert Markdown to clean, inline-styled HTML safe to paste into Outlook/Teams/Word/Docs. */
export function markdownToRichHtml(md: string, title?: string): string {
  const lines = md.replace(/\r\n/g, "\n").split("\n");
  const out: string[] = [];
  if (title) out.push(`<h1 style="${S.h1}">${escapeHtml(title)}</h1>`);
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const fence = line.match(/^\s*(`{3,})([\w-]*)\s*$/);
    if (fence) {
      const code: string[] = [];
      i++;
      while (i < lines.length && !/^\s*`{3,}\s*$/.test(lines[i])) {
        code.push(lines[i]);
        i++;
      }
      i++;
      out.push(`<pre style="${S.pre}"><code>${escapeHtml(code.join("\n"))}</code></pre>`);
      continue;
    }
    if (!line.trim()) {
      i++;
      continue;
    }
    if (/^[-*_]{3,}\s*$/.test(line.trim())) {
      out.push(`<hr style="${S.hr}"/>`);
      i++;
      continue;
    }
    const h = line.match(/^(#{1,6})\s+(.+?)\s*#*\s*$/);
    if (h) {
      const lvl = Math.min(h[1].length, 4) as 1 | 2 | 3 | 4;
      out.push(`<h${lvl} style="${S[`h${lvl}` as "h1"]}">${inlineHtml(h[2])}</h${lvl}>`);
      i++;
      continue;
    }
    const table = parseTableAt(lines, i);
    if (table) {
      const head = table.headers.map((c) => `<th style="${S.th}">${inlineHtml(c)}</th>`).join("");
      const body = table.rows
        .map(
          (r) =>
            `<tr>${r.map((c) => `<td style="${S.td}">${inlineHtml(c)}</td>`).join("")}</tr>`
        )
        .join("");
      out.push(
        `<table style="${S.table}" border="1" cellspacing="0" cellpadding="6"><thead><tr>${head}</tr></thead><tbody>${body}</tbody></table>`
      );
      i = table.endLine;
      continue;
    }
    if (/^\s*[-*+]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*[-*+]\s+/.test(lines[i])) {
        const txt = lines[i].replace(/^\s*[-*+]\s+/, "").replace(/^\[( |x|X)\]\s+/, (_s, c) =>
          c === " " ? "☐ " : "☑ "
        );
        items.push(`<li style="${S.li}">${inlineHtml(txt)}</li>`);
        i++;
      }
      out.push(`<ul style="${S.ul}">${items.join("")}</ul>`);
      continue;
    }
    if (/^\s*\d+[.)]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*\d+[.)]\s+/.test(lines[i])) {
        items.push(
          `<li style="${S.li}">${inlineHtml(lines[i].replace(/^\s*\d+[.)]\s+/, ""))}</li>`
        );
        i++;
      }
      out.push(`<ol style="${S.ul}">${items.join("")}</ol>`);
      continue;
    }
    if (/^>\s?/.test(line)) {
      const q: string[] = [];
      while (i < lines.length && /^>\s?/.test(lines[i])) {
        q.push(lines[i].replace(/^>\s?/, ""));
        i++;
      }
      out.push(`<blockquote style="${S.quote}">${inlineHtml(q.join(" "))}</blockquote>`);
      continue;
    }
    const para: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !/^\s*`{3,}/.test(lines[i]) &&
      !/^#{1,6}\s+/.test(lines[i]) &&
      !/^\s*[-*+]\s+/.test(lines[i]) &&
      !/^\s*\d+[.)]\s+/.test(lines[i]) &&
      !/^>\s?/.test(lines[i]) &&
      !parseTableAt(lines, i)
    ) {
      para.push(lines[i]);
      i++;
    }
    if (para.length === 0) {
      // Safety: never loop forever on an unmatched line.
      para.push(lines[i]);
      i++;
    }
    out.push(`<p style="${S.p}">${inlineHtml(para.join(" "))}</p>`);
  }
  return `<div style="${S.body}">${out.join("\n")}</div>`;
}

function slugify(s: string): string {
  const slug = s
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 60);
  return slug || "deliverable";
}

/** Trigger a browser download of text content. */
export function downloadTextFile(filename: string, content: string, mime: string): void {
  const blob = new Blob([content], { type: `${mime};charset=utf-8` });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 2000);
}

/** Build a Word-compatible HTML document (opens natively in Microsoft Word). */
export function markdownToWordDoc(md: string, title: string): string {
  const body = markdownToRichHtml(md);
  return `<html xmlns:o="urn:schemas-microsoft-com:office:office" xmlns:w="urn:schemas-microsoft-com:office:word" xmlns="http://www.w3.org/TR/REC-html40">
<head><meta charset="utf-8"><title>${escapeHtml(title)}</title>
<!--[if gte mso 9]><xml><w:WordDocument><w:View>Print</w:View><w:Zoom>100</w:Zoom></w:WordDocument></xml><![endif]-->
<style>@page{size:8.5in 11in;margin:1in;}body{font-family:Calibri,'Segoe UI',Arial,sans-serif;font-size:11pt;}table{border-collapse:collapse;}</style>
</head><body><h1 style="${S.h1}">${escapeHtml(title)}</h1>${body}</body></html>`;
}

/** Copy HTML + plain text to the clipboard (with plain-text fallback). */
export async function copyRichHtml(html: string, plain: string): Promise<void> {
  try {
    if (navigator.clipboard && typeof ClipboardItem !== "undefined" && navigator.clipboard.write) {
      await navigator.clipboard.write([
        new ClipboardItem({
          "text/html": new Blob([html], { type: "text/html" }),
          "text/plain": new Blob([plain], { type: "text/plain" }),
        }),
      ]);
      return;
    }
  } catch {
    // fall through to plain-text fallback
  }
  await navigator.clipboard.writeText(plain);
}

/* ------------------------------------------------------------------ */
/* Component                                                           */
/* ------------------------------------------------------------------ */

export interface DeliverableActionsProps {
  content: string;
  title?: string;
  onSaveToWiki?: (content: string, title: string) => Promise<void> | void;
  className?: string;
}

export const DeliverableActions: React.FC<DeliverableActionsProps> = ({
  content,
  title = "Jarvis Deliverable",
  onSaveToWiki,
  className,
}) => {
  const [open, setOpen] = useState(false);
  const [feedback, setFeedback] = useState<string | null>(null);
  const [saveState, setSaveState] = useState<"idle" | "saving" | "saved" | "error">("idle");
  const rootRef = useRef<HTMLDivElement | null>(null);
  const timerRef = useRef<number | undefined>(undefined);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  useEffect(() => () => window.clearTimeout(timerRef.current), []);

  const flash = useCallback((msg: string) => {
    setFeedback(msg);
    window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => setFeedback(null), 1800);
  }, []);

  const csv = extractFirstMarkdownTableCsv(content);
  const slug = slugify(title);

  const doCopyRich = async () => {
    setOpen(false);
    try {
      await copyRichHtml(markdownToRichHtml(content), stripForPlain(content));
      flash("Copied ✓");
      emitToast({
        kind: "ok",
        title: "Copied formatted HTML",
        detail: "Ready to paste into Outlook, Teams, or Word",
      });
    } catch (err) {
      flash("Copy failed");
      emitToast({ kind: "err", title: "Copy failed", detail: errDetail(err) });
    }
  };
  const runDownload = (filename: string, action: () => void, detail: string) => {
    setOpen(false);
    try {
      action();
      flash("Downloaded ✓");
      emitToast({ kind: "ok", title: `Downloaded ${filename}`, detail });
    } catch (err) {
      flash("Download failed");
      emitToast({ kind: "err", title: `Could not download ${filename}`, detail: errDetail(err) });
    }
  };
  const doMarkdown = () =>
    runDownload(
      `${slug}.md`,
      () => downloadTextFile(`${slug}.md`, content, "text/markdown"),
      "Saved to your Downloads folder"
    );
  const doWord = () =>
    runDownload(
      `${slug}.doc`,
      () =>
        downloadTextFile(
          `${slug}.doc`,
          "\ufeff" + markdownToWordDoc(content, title),
          "application/msword"
        ),
      "Opens directly in Microsoft Word"
    );
  const doCsv = () => {
    if (!csv) {
      setOpen(false);
      return;
    }
    runDownload(
      `${slug}.csv`,
      () => downloadTextFile(`${slug}.csv`, "\ufeff" + csv, "text/csv"),
      "Saved to your Downloads folder"
    );
  };
  const doSave = async () => {
    if (!onSaveToWiki || saveState === "saving") return;
    setOpen(false);
    setSaveState("saving");
    try {
      await onSaveToWiki(content, title);
      setSaveState("saved");
      emitToast({
        kind: "ok",
        title: "Saved to Knowledge Base",
        detail: "Archived in raw/ & compiling into Wiki",
      });
    } catch (err) {
      setSaveState("error");
      emitToast({ kind: "err", title: "Could not save to Knowledge Base", detail: errDetail(err) });
    }
    window.setTimeout(() => setSaveState("idle"), 2000);
  };

  const saveLabel =
    saveState === "saving"
      ? "Saving…"
      : saveState === "saved"
        ? "Saved ✓"
        : saveState === "error"
          ? "Save failed"
          : "Save to Wiki";

  return (
    <div className={`deliv-actions${className ? ` ${className}` : ""}`} ref={rootRef}>
      <div className="deliv-menu-wrap">
        <button
          type="button"
          className="btn-ghost btn-xs deliv-btn"
          aria-haspopup="menu"
          aria-expanded={open}
          onClick={() => setOpen((v) => !v)}
        >
          {feedback ?? "Export ▾"}
        </button>
        {open && (
          <div className="deliv-menu" role="menu">
            <button type="button" role="menuitem" onClick={() => void doCopyRich()}>
              Copy Rich HTML
              <small>Outlook · Teams · Word · Docs</small>
            </button>
            <button type="button" role="menuitem" onClick={doMarkdown}>
              Download Markdown (.md)
            </button>
            <button type="button" role="menuitem" onClick={doWord}>
              Download Word Document (.doc)
            </button>
            {csv && (
              <button type="button" role="menuitem" onClick={doCsv}>
                Download Table as CSV (.csv)
              </button>
            )}
            {onSaveToWiki && (
              <button type="button" role="menuitem" onClick={() => void doSave()}>
                Save to Knowledge Base
              </button>
            )}
          </div>
        )}
      </div>
      {onSaveToWiki && (
        <button
          type="button"
          className="btn-ghost btn-xs deliv-btn"
          disabled={saveState === "saving"}
          onClick={() => void doSave()}
        >
          {saveLabel}
        </button>
      )}
    </div>
  );
};

function errDetail(err: unknown): string {
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === "string" && err) return err;
  return "Something went wrong. Please try again.";
}

function stripForPlain(md: string): string {
  return md;
}

export default DeliverableActions;
