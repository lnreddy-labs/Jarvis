// Backward-compatible barrel re-exporting all domain type modules.
export * from "./navigation";
export * from "./policy";
export * from "./missions";
export * from "./workforce";
export * from "./chat";
export * from "./activity";
export * from "./kb";
export * from "./home";
export * from "./settings";
export * from "./continuity";
export type { BusEvent } from "./events";
import type { EventKind as BaseEventKind } from "./events";

export type EventKind =
  | BaseEventKind
  | "continuity_signal_ingested"
  | "continuity_memory_updated"
  | "continuity_snapshot_refreshed";
