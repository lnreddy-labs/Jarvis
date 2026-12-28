import React, { Suspense, lazy, useEffect } from "react";
import { hydrateForSurface } from "../state/bootstrap";
import { useNavigationStore } from "../state/navigationStore";
import { ChatSurface } from "../surfaces/chat/ChatSurface";

const HomeSurface = lazy(() =>
  import("../surfaces/home/HomeSurface").then((m) => ({ default: m.HomeSurface }))
);
const MissionsSurface = lazy(() =>
  import("../surfaces/missions/MissionsSurface").then((m) => ({ default: m.MissionsSurface }))
);
const ScheduleSurface = lazy(() =>
  import("../surfaces/schedule/ScheduleSurface").then((m) => ({ default: m.ScheduleSurface }))
);
const WorkforceSurface = lazy(() =>
  import("../surfaces/workforce/WorkforceSurface").then((m) => ({ default: m.WorkforceSurface }))
);
const ActivitySurface = lazy(() =>
  import("../surfaces/activity/ActivitySurface").then((m) => ({ default: m.ActivitySurface }))
);
const SettingsSurface = lazy(() =>
  import("../surfaces/settings/SettingsSurface").then((m) => ({ default: m.SettingsSurface }))
);

const surfaceFallback = (
  <div
    className="surface-loading"
    role="status"
    aria-live="polite"
    style={{ padding: "24px", color: "var(--text-2)" }}
  >
    Loading…
  </div>
);

export const SurfaceRouter: React.FC = () => {
  const activeSurface = useNavigationStore((s) => s.activeSurface);

  useEffect(() => {
    void hydrateForSurface(activeSurface);
  }, [activeSurface]);

  if (activeSurface === "chat") {
    return <ChatSurface />;
  }

  let content: React.ReactNode;
  switch (activeSurface) {
    case "home":
      content = <HomeSurface />;
      break;
    case "missions":
      content = <MissionsSurface />;
      break;
    case "schedule":
      content = <ScheduleSurface />;
      break;
    case "workforce":
      content = <WorkforceSurface />;
      break;
    case "activity":
      content = <ActivitySurface />;
      break;
    case "settings":
      content = <SettingsSurface />;
      break;
    default:
      content = <HomeSurface />;
      break;
  }

  return <Suspense fallback={surfaceFallback}>{content}</Suspense>;
};
