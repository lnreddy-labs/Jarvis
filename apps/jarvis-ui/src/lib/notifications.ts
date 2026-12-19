const DEDUPE_WINDOW_MS = 15_000;

const recentNotificationTimestamps = new Map<string, number>();
let pendingPermissionRequest: Promise<NotificationPermission | "unsupported"> | null = null;

export interface JarvisNotificationOptions {
  key: string;
  title: string;
  body: string;
  onClick?: () => void;
}

function isNotificationApiAvailable(): boolean {
  return typeof window !== "undefined" && typeof Notification !== "undefined";
}

function pruneExpiredKeys(now: number): void {
  for (const [key, timestamp] of recentNotificationTimestamps.entries()) {
    if (now - timestamp >= DEDUPE_WINDOW_MS) {
      recentNotificationTimestamps.delete(key);
    }
  }
}

export async function requestNotificationPermissionIfNeeded(): Promise<
  NotificationPermission | "unsupported"
> {
  if (!isNotificationApiAvailable()) {
    return "unsupported";
  }

  const current = Notification.permission;
  if (current === "granted" || current === "denied") {
    return current;
  }

  if (pendingPermissionRequest) {
    return pendingPermissionRequest;
  }

  pendingPermissionRequest = (async () => {
    try {
      if (typeof Notification.requestPermission !== "function") {
        return Notification.permission;
      }
      const result = await Notification.requestPermission();
      return result;
    } catch {
      try {
        return Notification.permission;
      } catch {
        return "unsupported";
      }
    } finally {
      pendingPermissionRequest = null;
    }
  })();

  return pendingPermissionRequest;
}

export function notifyJarvisEvent(opts: JarvisNotificationOptions): boolean {
  if (!isNotificationApiAvailable()) {
    return false;
  }

  const normalizedKey = opts.key.trim();
  const now = Date.now();
  pruneExpiredKeys(now);

  if (normalizedKey) {
    const lastSent = recentNotificationTimestamps.get(normalizedKey);
    if (lastSent !== undefined && now - lastSent < DEDUPE_WINDOW_MS) {
      return false;
    }
  }

  try {
    if (Notification.permission !== "granted") {
      return false;
    }

    if (normalizedKey) {
      recentNotificationTimestamps.set(normalizedKey, now);
    }

    const notification = new Notification(opts.title, {
      body: opts.body,
      tag: normalizedKey || undefined,
    });

    notification.onclick = () => {
      try {
        window.focus();
      } catch {
        // ignore focus errors in restricted WebViews
      }
      try {
        opts.onClick?.();
      } catch {
        // ignore callback errors
      }
      try {
        notification.close();
      } catch {
        // ignore close errors
      }
    };

    return true;
  } catch {
    return false;
  }
}
