function normalizeKey(text: string): string {
  return text.replace(/\r\n/g, "\n").replace(/\s+/g, " ").trim();
}

function splitGluedBoldHeadings(text: string): string {
  return text.replace(
    /([^\s*\n])(\*\*[^*\n]{3,120}\*\*)(?=\s*\n|\s*$)/g,
    "$1\n\n$2"
  );
}

function isBoldHeadingParagraph(para: string): boolean {
  return /^\*\*[^*\n]{2,140}\*\*$/.test(para.trim());
}

/**
 * Normalizes and deduplicates model reasoning text for clean display,
 * handling both live snapshots and any legacy persisted messages.
 */
export function cleanReasoningForDisplay(raw: string): string {
  let current = splitGluedBoldHeadings(raw.replace(/\r\n/g, "\n")).trim();
  if (!current) return "";

  for (let pass = 0; pass < 4; pass++) {
    if (current.length < 24) break;
    if (current.length % 2 === 0) {
      const half = current.length / 2;
      if (current.slice(0, half) === current.slice(half)) {
        current = current.slice(0, half).trim();
        continue;
      }
    }
    const mid = Math.floor(current.length / 2);
    if (/\s/.test(current[mid])) {
      let wsStart = mid;
      while (wsStart > 0 && /\s/.test(current[wsStart - 1])) wsStart--;
      let wsEnd = mid + 1;
      while (wsEnd < current.length && /\s/.test(current[wsEnd])) wsEnd++;
      if (
        wsStart >= 12 &&
        normalizeKey(current.slice(0, wsStart)) === normalizeKey(current.slice(wsEnd))
      ) {
        current = current.slice(0, wsStart).trim();
        continue;
      }
    }
    break;
  }

  const rawParagraphs = current
    .split(/\n\n+/)
    .map((p) => p.trim())
    .filter((p) => p.length > 0);
  if (rawParagraphs.length <= 1) return rawParagraphs[0] ?? "";

  let paras = rawParagraphs;
  let changed = true;
  let guard = 0;
  while (changed && guard < 8) {
    changed = false;
    guard++;
    for (let period = 1; period <= Math.min(6, Math.floor(paras.length / 2)); period++) {
      const next: string[] = [];
      let i = 0;
      while (i < paras.length) {
        if (next.length >= period && i + period <= paras.length) {
          let matches = true;
          for (let k = 0; k < period; k++) {
            if (
              normalizeKey(next[next.length - period + k]) !== normalizeKey(paras[i + k])
            ) {
              matches = false;
              break;
            }
          }
          if (matches) {
            i += period;
            changed = true;
            continue;
          }
        }
        next.push(paras[i]);
        i++;
      }
      paras = next;
    }
  }

  const sections: string[] = [];
  let buf: string[] = [];
  for (const para of paras) {
    if (isBoldHeadingParagraph(para) && buf.length > 0) {
      sections.push(buf.join("\n\n"));
      buf = [para];
    } else {
      buf.push(para);
    }
  }
  if (buf.length > 0) sections.push(buf.join("\n\n"));

  const seen = new Set<string>();
  const unique: string[] = [];
  for (const sec of sections) {
    const key = normalizeKey(sec);
    if (!key || seen.has(key)) continue;
    seen.add(key);
    unique.push(sec);
  }
  return unique.join("\n\n").trim();
}

export function splitReasoningSections(raw: string): string[] {
  const cleaned = cleanReasoningForDisplay(raw);
  if (!cleaned) return [];
  const paras = cleaned
    .split(/\n\n+/)
    .map((p) => p.trim())
    .filter((p) => p.length > 0);
  const sections: string[] = [];
  let buf: string[] = [];
  for (const para of paras) {
    if (isBoldHeadingParagraph(para) && buf.length > 0) {
      sections.push(buf.join("\n\n"));
      buf = [para];
    } else {
      buf.push(para);
    }
  }
  if (buf.length > 0) sections.push(buf.join("\n\n"));
  return sections;
}

/**
 * Strips any thought sections that were already displayed on an earlier
 * assistant message within the same user turn (cleans up both live turns
 * and any legacy threads persisted before cross-step deduplication).
 */
export function stripSeenThoughtSections(
  raw: string,
  seenInTurn: Set<string>
): string {
  const sections = splitReasoningSections(raw);
  if (sections.length === 0) return "";
  const kept: string[] = [];
  for (const sec of sections) {
    const key = normalizeKey(sec);
    if (!key || seenInTurn.has(key)) continue;
    seenInTurn.add(key);
    kept.push(sec);
  }
  return kept.join("\n\n").trim();
}
