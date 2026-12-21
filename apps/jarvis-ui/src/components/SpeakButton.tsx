import React, { useEffect, useMemo, useState } from "react";
import {
  isSpeechSynthesisSupported,
  sanitizeMarkdownForSpeech,
  sharedSpeechController,
} from "../lib/voice";
import "./Voice.css";

export interface SpeakButtonProps {
  /** Unique message identifier so only one message speaks at a time. */
  messageId: string;
  /** Raw markdown or plain text content of the message. */
  content: string;
  /** Optional extra CSS class name. */
  className?: string;
  /** Disable interaction when needed. */
  disabled?: boolean;
  /** Compact icon-focused appearance (still shows accessible label/tooltip). */
  compact?: boolean;
  /** Optional custom tooltip text. */
  title?: string;
}

export const SpeakButton: React.FC<SpeakButtonProps> = ({
  messageId,
  content,
  className = "",
  disabled = false,
  compact = false,
  title,
}) => {
  const ownerId = useMemo(() => `speak-btn:${messageId}`, [messageId]);
  const supported = useMemo(() => isSpeechSynthesisSupported(), []);
  const hasSpeakableText = useMemo(
    () => sanitizeMarkdownForSpeech(content).length > 0,
    [content]
  );

  const [isSpeaking, setIsSpeaking] = useState<boolean>(
    () => sharedSpeechController.isSpeaking() && sharedSpeechController.getActiveOwnerId() === ownerId
  );

  useEffect(() => {
    const sync = (speaking: boolean, activeOwner: string | null) => {
      setIsSpeaking(speaking && activeOwner === ownerId);
    };
    sync(sharedSpeechController.isSpeaking(), sharedSpeechController.getActiveOwnerId());
    const unsub = sharedSpeechController.onStateChange(sync);
    return () => {
      unsub();
      if (sharedSpeechController.getActiveOwnerId() === ownerId) {
        sharedSpeechController.stop();
      }
    };
  }, [ownerId]);

  if (!supported) {
    return null;
  }

  const handleToggle = () => {
    if (isSpeaking) {
      sharedSpeechController.stop();
      return;
    }
    if (!hasSpeakableText) return;
    sharedSpeechController.speakFull(content, ownerId);
  };

  const buttonTitle =
    title ??
    (isSpeaking
      ? "Stop reading response aloud"
      : hasSpeakableText
        ? "Listen to response aloud"
        : "Nothing speakable in this message");

  return (
    <button
      type="button"
      className={`voice-speak-btn ${isSpeaking ? "is-speaking" : ""} ${
        compact ? "is-compact" : ""
      } ${className}`.trim()}
      disabled={disabled || (!isSpeaking && !hasSpeakableText)}
      onClick={handleToggle}
      title={buttonTitle}
      aria-label={isSpeaking ? "Stop listening" : "Listen to message"}
      aria-pressed={isSpeaking}
    >
      {isSpeaking ? (
        <span className="voice-speak-eq" aria-hidden="true">
          <span className="voice-speak-eq-bar" />
          <span className="voice-speak-eq-bar" />
          <span className="voice-speak-eq-bar" />
        </span>
      ) : (
        <svg
          width="12"
          height="12"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="2"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" />
          <path d="M15.54 8.46a5 5 0 0 1 0 7.07" />
          <path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
        </svg>
      )}
      {!compact && <span className="voice-speak-label">{isSpeaking ? "Stop" : "Listen"}</span>}
    </button>
  );
};
