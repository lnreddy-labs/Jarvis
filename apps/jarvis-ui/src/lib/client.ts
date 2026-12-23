// Backward-compatible barrel re-exporting the modular domain API client.
export {
  ApiTransport,
  DEFAULT_SPECIALIST_TEMPLATES,
  HttpError,
  createJarvisClient,
  getLocalApiToken,
  jarvisClient,
  resolveDefaultBase,
} from "../api";
export type { ApprovalDecisionPayload, JarvisClient } from "../api";
