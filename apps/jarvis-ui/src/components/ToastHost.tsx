import React, { useCallback, useEffect, useRef, useState } from "react";
import { subscribeToasts, type ToastItem } from "../lib/toast";
import "./ToastHost.css";

const MAX_VISIBLE = 4;

export const ToastHost: React.FC = () => {
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const timers = useRef<Map<number, number>>(new Map());

  const dismiss = useCallback((id: number) => {
    const t = timers.current.get(id);
    if (t !== undefined) window.clearTimeout(t);
    timers.current.delete(id);
    setToasts((prev) => prev.filter((x) => x.id !== id));
  }, []);

  useEffect(() => {
    const unsub = subscribeToasts((item) => {
      setToasts((prev) => [...prev, item].slice(-MAX_VISIBLE));
      const handle = window.setTimeout(() => dismiss(item.id), item.durationMs);
      timers.current.set(item.id, handle);
    });
    const map = timers.current;
    return () => {
      unsub();
      map.forEach((h) => window.clearTimeout(h));
      map.clear();
    };
  }, [dismiss]);

  if (toasts.length === 0) return null;

  return (
    <div className="toast-host" role="region" aria-label="Notifications">
      {toasts.map((t) => (
        <div
          key={t.id}
          className={`toast-card toast-${t.kind}`}
          role={t.kind === "err" ? "alert" : "status"}
          aria-live={t.kind === "err" ? "assertive" : "polite"}
        >
          <span className="toast-icon" aria-hidden="true">
            {t.kind === "ok" ? "✓" : t.kind === "err" ? "!" : "i"}
          </span>
          <div className="toast-text">
            <div className="toast-title">{t.title}</div>
            {t.detail && <div className="toast-detail">{t.detail}</div>}
          </div>
          <button
            type="button"
            className="toast-close"
            aria-label="Dismiss notification"
            onClick={() => dismiss(t.id)}
          >
            ×
          </button>
        </div>
      ))}
    </div>
  );
};

export default ToastHost;
