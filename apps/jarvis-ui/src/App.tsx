import React, { useEffect } from "react";
import { AppShell } from "./app/AppShell";
import { DesktopBridge } from "./app/DesktopBridge";
import { GlobalShortcuts } from "./app/GlobalShortcuts";
import { startEventDispatcher } from "./state/eventDispatcher";
import "./surfaces/Surfaces.css";

const EventStreamHost: React.FC = () => {
  useEffect(() => startEventDispatcher(), []);
  return null;
};

export const App: React.FC = () => (
  <>
    <EventStreamHost />
    <DesktopBridge />
    <GlobalShortcuts />
    <AppShell />
  </>
);
