/**
 * Lightweight SDK-protocol `reasoningId`-keyed block assembly for Copilot SDK turns.
 *
 * Text-level markdown heading/paragraph/section reasoning deduplication and cross-step
 * committed-section stripping are owned authoritatively by Rust in
 * `crates/jarvisd/src/execution/mod.rs` + `harness_loop.rs` so all harnesses share one
 * implementation. This module only tracks SDK-local `reasoningId` streams before emitting
 * snapshots over JSON-RPC.
 */

export interface ReasoningBlockState {
  streamed: string;
  finalized?: string;
}

export function normalizeReasoningKey(text: string): string {
  return text.replace(/\r\n/g, "\n").replace(/\s+/g, " ").trim();
}

export function applyReasoningDelta(
  blocks: Map<string, ReasoningBlockState>,
  reasoningId: string,
  delta: string
): boolean {
  let block = blocks.get(reasoningId);
  if (!block) {
    block = { streamed: "" };
    blocks.set(reasoningId, block);
  }
  // Once a reasoning block is finalized via `assistant.reasoning`, ignore late/replayed deltas.
  if (block.finalized !== undefined) {
    return false;
  }
  const cur = block.streamed;
  const curTrim = cur.trim();
  const deltaTrim = delta.trim();
  if (
    deltaTrim.length >= 16 &&
    (curTrim === deltaTrim || curTrim.endsWith(deltaTrim))
  ) {
    return false;
  }
  if (curTrim.length >= 16 && delta.startsWith(cur)) {
    if (delta.length === cur.length) return false;
    block.streamed = delta;
    return true;
  }
  block.streamed += delta;
  return true;
}

export function applyReasoningFinal(
  blocks: Map<string, ReasoningBlockState>,
  reasoningId: string,
  content: string
): boolean {
  const cleaned = content.replace(/\r\n/g, "\n").trim();
  if (!cleaned) return false;
  let block = blocks.get(reasoningId);
  if (!block) {
    block = { streamed: cleaned, finalized: cleaned };
    blocks.set(reasoningId, block);
    return true;
  }
  if (block.finalized === cleaned) return false;
  block.finalized = cleaned;
  return true;
}

export function renderReasoningBlocks(
  blocks: Map<string, ReasoningBlockState>
): string {
  const seen = new Set<string>();
  const parts: string[] = [];
  for (const block of blocks.values()) {
    const raw = (block.finalized !== undefined ? block.finalized : block.streamed)
      .replace(/\r\n/g, "\n")
      .trim();
    const key = normalizeReasoningKey(raw);
    if (!key || seen.has(key)) continue;
    seen.add(key);
    parts.push(raw);
  }
  return parts.join("\n\n").trim();
}

export function renderPendingReasoning(
  completedStepReasonings: readonly string[],
  currentStepReasoning: string,
  fallbackStepReasoning?: string | null
): string {
  const seen = new Set<string>();
  const parts: string[] = [];
  for (const prev of completedStepReasonings) {
    const cleaned = prev.replace(/\r\n/g, "\n").trim();
    const key = normalizeReasoningKey(cleaned);
    if (!key || seen.has(key)) continue;
    seen.add(key);
    parts.push(cleaned);
  }
  const step = (currentStepReasoning || fallbackStepReasoning || "")
    .replace(/\r\n/g, "\n")
    .trim();
  if (step) {
    const key = normalizeReasoningKey(step);
    if (key && !seen.has(key)) {
      seen.add(key);
      parts.push(step);
    }
  }
  return parts.join("\n\n").trim();
}
