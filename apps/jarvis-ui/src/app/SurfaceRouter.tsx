import React, { useEffect } from "react";
import { hydrateForSurface } from "../state/bootstrap";
import { useNavigationStore } from "../state/navigationStore";
import { ActivitySurface } from "../surfaces/activity/ActivitySurface";
import { ChatSurface } from "../surfaces/chat/ChatSurface";
import { HomeSurface } from "../surfaces/home/HomeSurface";
import { MissionsSurface } from "../surfaces/missions/MissionsSurface";
import { ScheduleSurface } from "../surfaces/schedule/ScheduleSurface";
import { SettingsSurface } from "../surfaces/settings/SettingsSurface";
import { WorkforceSurface } from "../surfaces/workforce/WorkforceSurface";

export const SurfaceRouter: React.FC = () => {
  const activeSurface = useNavigationStore((s) => s.activeSurface);

  useEffect(() => {
    void hydrateForSurface(activeSurface);
  }, [activeSurface]);

  switch (activeSurface) {
    case "home":
      return <HomeSurface />;
    case "chat":
      return <ChatSurface />;
    case "missions":
      return <MissionsSurface />;
    case "schedule":
      return <ScheduleSurface />;
    case "workforce":
      return <WorkforceSurface />;
    case "activity":
      return <ActivitySurface />;
    case "settings":
      return <SettingsSurface />;
    default:
      return <HomeSurface />;
  }
};
