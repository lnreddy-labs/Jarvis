import React, { useEffect, useMemo, useRef, useState } from "react";
import type { ClarificationRecord } from "../types/jarvis";
import "../surfaces/chat/LinkedWorkRail.css";

interface ClarificationCardProps {
  item: ClarificationRecord;
  variant?: "inline" | "compact";
  onAnswer: (
    clarificationId: string,
    payload: { answer?: string; remember?: boolean; dismissed?: boolean }
  ) => Promise<void>;
  onJumpToThread?: (threadId: string) => void;
}

interface ParsedChoice {
  rawValue: string;
  label: string;
  isRecommended: boolean;
}

interface ResolvedChoices {
  question: string;
  choices: ParsedChoice[];
}

const RECOMMENDED_TAG_RE = /\s*(?:\(|\[)\s*recommended\s*(?:\)|\])/i;

function extractRawOptionStrings(item: ClarificationRecord): string[] {
  if (Array.isArray(item.options)) {
    const cleaned = item.options
      .map((opt) => (typeof opt === "string" ? opt.trim() : ""))
      .filter((opt) => opt.length > 0);
    if (cleaned.length > 0) return cleaned;
  }

  if (typeof item.options_json === "string" && item.options_json.trim()) {
    try {
      const parsed = JSON.parse(item.options_json) as unknown;
      if (Array.isArray(parsed)) {
        const cleaned = parsed
          .map((entry) => {
            if (typeof entry === "string") return entry.trim();
            if (entry && typeof entry === "object") {
              const rec = entry as Record<string, unknown>;
              const candidate = rec.label ?? rec.text ?? rec.title ?? rec.value;
              if (typeof candidate === "string") return candidate.trim();
            }
            return "";
          })
          .filter((opt) => opt.length > 0);
        if (cleaned.length > 0) return cleaned;
      }
    } catch {
      // Ignore malformed options_json and fall through to question parser
    }
  }

  return [];
}

function parseChoicesFromQuestionText(question: string): {
  cleanQuestion: string;
  options: string[];
} {
  const lines = question.split(/\r?\n/);
  const listLineRe = /^\s*(?:(\d{1,2})[.)]|([A-F])[.)]|-\s*\[\s*\])\s+(.+?)\s*$/;

  const matchedIndices: number[] = [];
  const extracted: string[] = [];

  for (let i = 0; i < lines.length; i += 1) {
    const match = lines[i].match(listLineRe);
    if (match && match[3]) {
      matchedIndices.push(i);
      extracted.push(match[3].trim());
    }
  }

  // Only treat as structured choices when 2..6 list items appear
  if (extracted.length < 2 || extracted.length > 6) {
    return { cleanQuestion: question, options: [] };
  }

  const indexSet = new Set(matchedIndices);
  const remainingLines = lines.filter((_, idx) => !indexSet.has(idx));
  const cleanQuestion = remainingLines.join("\n").trim() || question;

  return { cleanQuestion, options: extracted };
}

function resolveClarificationChoices(item: ClarificationRecord): ResolvedChoices {
  const structured = extractRawOptionStrings(item);
  let question = item.question;
  let rawOptions = structured;

  if (rawOptions.length === 0) {
    const parsed = parseChoicesFromQuestionText(item.question);
    if (parsed.options.length >= 2) {
      question = parsed.cleanQuestion;
      rawOptions = parsed.options;
    }
  }

  const explicitRec =
    typeof item.recommended_index === "number" &&
    Number.isInteger(item.recommended_index) &&
    item.recommended_index >= 0 &&
    item.recommended_index < rawOptions.length
      ? item.recommended_index
      : null;

  const detectedRec =
    explicitRec !== null
      ? explicitRec
      : rawOptions.findIndex((opt) => RECOMMENDED_TAG_RE.test(opt));

  const choices: ParsedChoice[] = rawOptions.map((raw, idx) => {
    const hasTag = RECOMMENDED_TAG_RE.test(raw);
    const label = hasTag
      ? raw.replace(RECOMMENDED_TAG_RE, "").replace(/\s{2,}/g, " ").trim() || raw
      : raw;
    return {
      rawValue: raw,
      label,
      isRecommended: detectedRec === idx,
    };
  });

  return { question, choices };
}

export const ClarificationCard: React.FC<ClarificationCardProps> = ({
  item,
  variant = "inline",
  onAnswer,
  onJumpToThread,
}) => {
  const [customReply, setCustomReply] = useState("");
  const [customOpen, setCustomOpen] = useState(false);
  const [remember, setRemember] = useState(Boolean(item.remember_key));
  const [submitting, setSubmitting] = useState(false);
  const [selectedIndex, setSelectedIndex] = useState<number | null>(null);
  const customInputRef = useRef<HTMLInputElement>(null);

  const { question: displayQuestion, choices } = useMemo(
    () => resolveClarificationChoices(item),
    [item]
  );

  const hasChoices = choices.length > 0;
  const showCustomForm = !hasChoices || customOpen;
  const isBubbled = Boolean(item.parent_thread_id && item.parent_thread_id !== item.thread_id);

  useEffect(() => {
    if (customOpen && hasChoices) {
      customInputRef.current?.focus();
    }
  }, [customOpen, hasChoices]);

  const submitValue = async (answerText: string, choiceIndex: number | null = null) => {
    const trimmed = answerText.trim();
    if (!trimmed || submitting) return;
    setSubmitting(true);
    setSelectedIndex(choiceIndex);
    try {
      await onAnswer(item.id, { answer: trimmed, remember });
      setCustomReply("");
      setCustomOpen(false);
    } finally {
      setSubmitting(false);
      setSelectedIndex(null);
    }
  };

  const handleDismiss = async () => {
    if (submitting) return;
    setSubmitting(true);
    try {
      await onAnswer(item.id, { dismissed: true });
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div
      className={`clarification-card ${variant === "compact" ? "is-compact" : ""}`}
      role="region"
      aria-label={`Question from ${item.agent_name}`}
    >
      <div className="clarification-header">
        <div className="clarification-meta">
          <span className="clarification-kicker">Input needed</span>
          <span aria-hidden="true">·</span>
          <span className="muted">
            {isBubbled ? `via ${item.agent_name}` : item.agent_name}
          </span>
        </div>

        <div className="inline-actions">
          {isBubbled && onJumpToThread && (
            <button
              type="button"
              className="btn-ghost btn-xs"
              onClick={() => onJumpToThread(item.thread_id)}
            >
              {item.agent_id} ↗
            </button>
          )}
          <button
            type="button"
            className="btn-ghost btn-xs"
            disabled={submitting}
            onClick={() => void handleDismiss()}
          >
            Skip
          </button>
        </div>
      </div>

      <p className="clarification-question">{displayQuestion}</p>
      {item.context && <p className="clarification-context">{item.context}</p>}

      {hasChoices && (
        <div className="clarification-choice-list" role="group" aria-label="Answer choices">
          {choices.map((choice, idx) => {
            const isPicking = submitting && selectedIndex === idx;
            return (
              <button
                key={`${idx}-${choice.rawValue}`}
                type="button"
                className={`clarification-choice-card ${
                  choice.isRecommended ? "is-recommended" : ""
                }`}
                disabled={submitting}
                onClick={() => void submitValue(choice.rawValue, idx)}
              >
                <span className="clarification-choice-index" aria-hidden="true">
                  {idx + 1}
                </span>
                <span className="clarification-choice-label">
                  {isPicking ? "Submitting…" : choice.label}
                </span>
                {choice.isRecommended && !isPicking && (
                  <span className="clarification-recommended-tag">Recommended</span>
                )}
              </button>
            );
          })}
        </div>
      )}

      {hasChoices && !customOpen && (
        <button
          type="button"
          className="clarification-custom-toggle"
          disabled={submitting}
          onClick={() => setCustomOpen(true)}
        >
          <span>Or type a custom answer…</span>
        </button>
      )}

      {showCustomForm && (
        <form
          className="clarification-reply-row"
          onSubmit={(e) => {
            e.preventDefault();
            void submitValue(customReply);
          }}
        >
          <input
            ref={customInputRef}
            type="text"
            value={customReply}
            onChange={(e) => setCustomReply(e.target.value)}
            placeholder="Type a custom answer..."
            disabled={submitting}
          />
          <button
            type="submit"
            className="btn-primary"
            disabled={submitting || !customReply.trim()}
          >
            {submitting && selectedIndex === null ? "Resuming..." : "Reply"}
          </button>
        </form>
      )}

      {(variant !== "compact" || item.remember_key) && (
        <label className="clarification-remember">
          <input
            type="checkbox"
            checked={remember}
            onChange={(e) => setRemember(e.target.checked)}
            disabled={submitting}
          />
          <span>Remember my preference for future runs</span>
        </label>
      )}
    </div>
  );
};
