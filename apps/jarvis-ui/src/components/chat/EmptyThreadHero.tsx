import React, { useEffect, useMemo, useRef, useState } from "react";
import { buildDynamicGreeting } from "../../lib/greetings";
import { QUICK_PROMPTS } from "./utils";

export interface EmptyThreadHeroProps {
  threadId: string;
  preferredName: string | null;
  onSavePreferredName?: (name: string) => Promise<void> | void;
  onSelectQuickPrompt: (prompt: string) => void;
}

export const EmptyThreadHero: React.FC<EmptyThreadHeroProps> = ({
  threadId,
  preferredName,
  onSavePreferredName,
  onSelectQuickPrompt,
}) => {
  const [greetingNow, setGreetingNow] = useState<number>(() => Date.now());
  const [editingPreferredName, setEditingPreferredName] = useState(false);
  const [preferredNameDraft, setPreferredNameDraft] = useState("");
  const preferredNameInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    setGreetingNow(Date.now());
    const id = window.setInterval(() => setGreetingNow(Date.now()), 60_000);
    return () => window.clearInterval(id);
  }, [threadId]);

  useEffect(() => {
    if (editingPreferredName) {
      preferredNameInputRef.current?.focus();
      preferredNameInputRef.current?.select();
    }
  }, [editingPreferredName]);

  const dynamicGreeting = useMemo(
    () =>
      buildDynamicGreeting({
        preferredName,
        now: new Date(greetingNow),
        seedKey: threadId ?? "home",
      }),
    [preferredName, greetingNow, threadId]
  );

  const openPreferredNameEditor = () => {
    setPreferredNameDraft(preferredName ?? "");
    setEditingPreferredName(true);
  };

  const commitPreferredName = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const next = preferredNameDraft.trim();
    setEditingPreferredName(false);
    if (onSavePreferredName) {
      await onSavePreferredName(next);
    }
  };

  return (
    <div className="calm-empty-hero">
      <h1 className="calm-empty-heading" aria-label={dynamicGreeting.fullText}>
        {dynamicGreeting.beforeName}
        {dynamicGreeting.name &&
          (onSavePreferredName ? (
            <button
              type="button"
              className="mc-empty-name"
              onClick={openPreferredNameEditor}
              title="Click to update your preferred name"
            >
              {dynamicGreeting.name}
            </button>
          ) : (
            <span className="mc-empty-name-static">{dynamicGreeting.name}</span>
          ))}
        {dynamicGreeting.afterName}
      </h1>

      {onSavePreferredName && !preferredName && !editingPreferredName && (
        <button
          type="button"
          className="calm-empty-name-trigger"
          onClick={openPreferredNameEditor}
          title="Set your preferred name for personalized greetings"
        >
          Set your name
        </button>
      )}

      {editingPreferredName && (
        <form className="mc-empty-name-form" onSubmit={(e) => void commitPreferredName(e)}>
          <input
            ref={preferredNameInputRef}
            type="text"
            className="mc-empty-name-input"
            value={preferredNameDraft}
            maxLength={32}
            placeholder="What should Jarvis call you?"
            aria-label="Preferred name"
            onChange={(e) => setPreferredNameDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                setEditingPreferredName(false);
              }
            }}
          />
          <button type="submit" className="mc-empty-name-save">
            Save
          </button>
          <button
            type="button"
            className="mc-empty-name-cancel"
            onClick={() => setEditingPreferredName(false)}
          >
            Cancel
          </button>
        </form>
      )}

      <div className="calm-starter-pills">
        {QUICK_PROMPTS.map((item) => (
          <button
            key={item.id}
            type="button"
            className="calm-starter-pill"
            title={item.hint}
            onClick={() => onSelectQuickPrompt(item.prompt)}
          >
            <span className="calm-starter-pill-icon" aria-hidden="true">
              {item.icon === "code" ? (
                <svg
                  width="13"
                  height="13"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.9"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <polyline points="16 18 22 12 16 6" />
                  <polyline points="8 6 2 12 8 18" />
                </svg>
              ) : item.icon === "git" ? (
                <svg
                  width="13"
                  height="13"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.9"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <circle cx="18" cy="18" r="3" />
                  <circle cx="6" cy="6" r="3" />
                  <path d="M6 21V9a9 9 0 0 0 9 9" />
                </svg>
              ) : item.icon === "review" ? (
                <svg
                  width="13"
                  height="13"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.9"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
                  <polyline points="14 2 14 8 20 8" />
                  <line x1="9" y1="15" x2="15" y2="15" />
                </svg>
              ) : (
                <svg
                  width="13"
                  height="13"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.9"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <circle cx="12" cy="12" r="10" />
                  <line x1="2" y1="12" x2="22" y2="12" />
                  <path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z" />
                </svg>
              )}
            </span>
            <span>{item.label}</span>
          </button>
        ))}
      </div>
    </div>
  );
};
