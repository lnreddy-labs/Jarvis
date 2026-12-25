import { createActivityApi } from "./activityApi";
import { createChatApi } from "./chatApi";
import { createContinuityApi } from "./continuityApi";
import { createHomeApi } from "./homeApi";
import { ApiTransport, resolveDefaultBase } from "./http";
import { createKbApi } from "./kbApi";
import { createMissionsApi } from "./missionsApi";
import { createSettingsApi } from "./settingsApi";
import { createWorkforceApi } from "./workforceApi";
import { createWorkspaceApi } from "./workspaceApi";

export { ApiTransport, HttpError, getLocalApiToken, resolveDefaultBase } from "./http";
export type { ApprovalDecisionPayload } from "./activityApi";
export { continuityApi, createContinuityApi } from "./continuityApi";
export type { ContinuityApi } from "./continuityApi";
export { DEFAULT_SPECIALIST_TEMPLATES } from "./workforceApi";

export function createJarvisClient(baseUrl: string = resolveDefaultBase()) {
  const http = new ApiTransport(baseUrl);
  return {
    ...createSettingsApi(http),
    ...createChatApi(http),
    ...createMissionsApi(http),
    ...createWorkforceApi(http),
    ...createActivityApi(http),
    ...createKbApi(http),
    ...createContinuityApi(http),
    ...createHomeApi(http),
    ...createWorkspaceApi(http),
  };
}

export type JarvisClient = ReturnType<typeof createJarvisClient>;

export const jarvisClient = createJarvisClient();
