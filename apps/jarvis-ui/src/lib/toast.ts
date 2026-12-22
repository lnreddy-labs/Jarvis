export type ToastKind = "ok" | "err" | "info";

export interface ToastItem {
  id: number;
  kind: ToastKind;
  title: string;
  detail?: string;
  durationMs: number;
}

export interface ToastPayload {
  kind?: ToastKind;
  title: string;
  detail?: string;
  durationMs?: number;
}

export const TOAST_EVENT = "jarvis:toast";

let nextToastId = 1;

/** Emit a toast from anywhere (no prop-drilling). Rendered by <ToastHost />. */
export function emitToast(payload: ToastPayload): void {
  if (typeof window === "undefined") return;
  const kind = payload.kind ?? "ok";
  const item: ToastItem = {
    id: nextToastId++,
    kind,
    title: payload.title,
    detail: payload.detail,
    durationMs: payload.durationMs ?? (kind === "err" ? 5000 : 3200),
  };
  window.dispatchEvent(new CustomEvent<ToastItem>(TOAST_EVENT, { detail: item }));
}

/** Subscribe to toasts; returns an unsubscribe function. */
export function subscribeToasts(listener: (toast: ToastItem) => void): () => void {
  const handler = (e: Event) => {
    const item = (e as CustomEvent<ToastItem>).detail;
    if (item) listener(item);
  };
  window.addEventListener(TOAST_EVENT, handler);
  return () => window.removeEventListener(TOAST_EVENT, handler);
}
