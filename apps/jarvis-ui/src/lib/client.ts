// Backward-compatible barrel re-exporting the modular domain API client
// and active daemon connection helpers.
export {
  ApiTransport,
  DEFAULT_SPECIALIST_TEMPLATES,
  HttpError,
  createJarvisClient,
  getLocalApiToken,
  jarvisClient,
  resolveDefaultBase,
} from "../api";
export { reconnectDaemonWebSockets } from "../api/http";
export {
  DAEMON_CONNECTION_STORAGE_KEY,
  DEFAULT_LOCAL_DAEMON_URL,
  getDaemonAuthHeaders,
  getDaemonBaseUrl,
  getDaemonConnection,
  getDaemonWsUrl,
  getLocalDaemonBaseUrl,
  normalizeDaemonUrl,
  resetDaemonConnection,
  saveDaemonConnection,
  subscribeDaemonConnection,
  testDaemonConnection,
  validateDaemonUrl,
  withDaemonTokenQuery,
} from "./daemonConnection";
export type {
  DaemonConnectionProfile,
  DaemonConnectionTestResult,
  DaemonConnectionTestStatus,
  DaemonMode,
} from "./daemonConnection";
export type { ApprovalDecisionPayload, JarvisClient } from "../api";
