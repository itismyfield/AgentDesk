import type { CompanySettings } from "../types";
import type { ConfigEditValue, ConfigEntry } from "../components/settings/SettingsModel";
import { dashboardHealthDetailSchema } from "./healthDetail";
import type { RuntimeConfigResponse, OptionalConnectorsResponse as OperatorConnectorsResponse, OnboardingConnectionStatus, PromptManifestStorageStats as PromptManifestRetentionStatus } from "./generated/dashboardResponses";
export type { RuntimeConfigResponse, OperatorConnectorsResponse, OnboardingConnectionStatus, PromptManifestRetentionStatus };
export type { OptionalConnectorState as OperatorConnectorState, OptionalConnectorStatus as OperatorConnectorStatus } from "./generated/dashboardResponses";
import { healthDetailBlocked, noteHealthDetailError } from "./healthDetailAccess";
import { request, requestUnchecked } from "./httpClient";

export async function getSettings(): Promise<Partial<CompanySettings>> {
  return await request("/api/settings", undefined, "SettingsDocument") as Partial<CompanySettings>;
}

export async function saveSettings(
  settings: Partial<CompanySettings>,
): Promise<{ ok: boolean }> {
  return request("/api/settings", {
    method: "PUT",
    body: JSON.stringify(settings),
  }, "SettingsOkResponse");
}

export async function getSettingsConfig(): Promise<{ entries?: ConfigEntry[] }> {
  return request("/api/settings/config", { shareInflight: false }, "SettingsConfigEntriesResponse");
}

export async function patchSettingsConfig(
  edits: Record<string, ConfigEditValue>,
): Promise<unknown> {
  return request("/api/settings/config", {
    method: "PATCH",
    body: JSON.stringify(edits),
    suppressErrorToast: true,
  }, "SettingsConfigPatchResponse");
}

// ── Runtime Config ──

export type RuntimeConfigValue = number | string | boolean;
export type RuntimeConfigMap = Record<string, RuntimeConfigValue>;
export type RuntimeConfigSaveBody = Record<string, RuntimeConfigValue | string[] | undefined>;

function editableValues(values: RuntimeConfigResponse["current"]): RuntimeConfigMap {
  return Object.fromEntries(Object.entries(values).filter((entry): entry is [string, RuntimeConfigValue] =>
    typeof entry[1] === "number" || typeof entry[1] === "string" || typeof entry[1] === "boolean"
  ));
}

export async function getRuntimeConfig() {
  const data = await request("/api/settings/runtime-config", undefined, "RuntimeConfigResponse");
  return { ...data, current: editableValues(data.current), defaults: editableValues(data.defaults) };
}

export async function saveRuntimeConfig(
  patch: RuntimeConfigSaveBody,
): Promise<{ ok: boolean }> {
  return request("/api/settings/runtime-config", {
    method: "PUT",
    body: JSON.stringify(patch),
  }, "SettingsOkResponse");
}

export async function getOperatorConnectors(): Promise<OperatorConnectorsResponse> {
  return request("/api/settings/operator-connectors", undefined, "OptionalConnectorsResponse");
}

export async function getOnboardingConnectionStatus(): Promise<OnboardingConnectionStatus> {
  return request("/api/onboarding/status", { suppressErrorToast: true, maxRetries: 0 }, "OnboardingConnectionStatus");
}

/** Resolves a Discord channel ID to its name; a miss is shown inline, not as a toast. */
export async function getSettingsChannelName(channelId: string): Promise<string | null> {
  const info = await requestUnchecked<{ name?: string | null }>(`/api/discord/channels/${encodeURIComponent(channelId)}`, {
    suppressErrorToast: true,
    maxRetries: 0,
  });
  return info.name ?? null;
}

// ── Runtime Health ──

export interface HealthProviderStatus {
  name: string;
  connected: boolean;
  active_turns: number;
  queue_depth: number;
  sessions: number;
  restart_pending: boolean;
  last_turn_at: string | null;
}

export interface HealthResponse {
  status: "healthy" | "degraded" | "unhealthy" | string;
  version?: string;
  uptime_secs?: number;
  global_active?: number;
  global_finalizing?: number;
  deferred_hooks?: number;
  queue_depth?: number;
  watcher_count?: number;
  recovery_duration?: number;
  degraded_reasons?: string[];
  providers?: HealthProviderStatus[];
  db?: boolean;
  dashboard?: boolean;
  /** Set when only the public summary came back, so detail-only fields are absent, not zero. */
  publicOnly?: "forbidden" | "failed";
}

function normalizeHealth(raw: unknown): HealthResponse {
  const source = (raw ?? {}) as Partial<HealthResponse>;
  return {
    status: source.status ?? "unhealthy",
    version: source.version,
    uptime_secs: source.uptime_secs,
    global_active: source.global_active,
    global_finalizing: source.global_finalizing,
    deferred_hooks: source.deferred_hooks,
    queue_depth: source.queue_depth,
    watcher_count: source.watcher_count,
    recovery_duration: source.recovery_duration,
    degraded_reasons: Array.isArray(source.degraded_reasons)
      ? source.degraded_reasons.filter((reason) => typeof reason === "string")
      : [],
    providers: Array.isArray(source.providers) ? source.providers : [],
    db: source.db,
    dashboard: source.dashboard,
  };
}

/** Detail health (providers, uptime, queues) where the server allows it, otherwise the public summary marked `publicOnly`. */
export async function getHealthDetail(): Promise<HealthResponse> {
  let publicOnly: HealthResponse["publicOnly"] = "forbidden";
  if (!healthDetailBlocked()) {
    try {
      return normalizeHealth(await request(
        "/api/health/detail", { suppressErrorToast: true }, dashboardHealthDetailSchema,
      ));
    } catch (error) {
      if (noteHealthDetailError(error) === "failed") publicOnly = "failed";
    }
  }
  const summary = await request("/api/health", undefined, "PublicHealthResponse");
  if (typeof summary.fully_recovered !== "boolean") throw new Error("Unknown recovery state");
  return {
    ...normalizeHealth(summary),
    publicOnly,
  };
}

/** Server build version from the public health summary, or null when it is unavailable. */
export async function getServerVersion(): Promise<string | null> {
  const health = await request(
    "/api/health",
    { suppressErrorToast: true },
    "PublicHealthResponse",
  );
  return health.version || null;
}

export async function getPromptManifestRetention(): Promise<PromptManifestRetentionStatus> {
  return request("/api/prompt-manifest/retention", undefined, "PromptManifestStorageStats");
}
// ── Stats ──
