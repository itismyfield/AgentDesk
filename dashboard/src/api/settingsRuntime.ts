import type { CompanySettings } from "../types";
import type { ConfigEditValue } from "../components/settings/SettingsModel";
import type { RawUsageProvider } from "../components/home/homeModel";
import type { ServerOnboardingDraftResponse } from "../components/onboardingDraft";
import type { ClaudeAccountsResponse } from "../components/stats/StatsAccountLimits";
import {
  dashboardHealthDetailSchema, type OnboardingStatusResponse,
  type OptionalConnectorsResponse as OperatorConnectorsResponse,
  type SettingsConfigEntriesResponse, type DashboardOkResponse,
} from "./generated/dashboardResponses";
import { healthDetailBlocked, noteHealthDetailError } from "./healthDetailAccess";
import { generatedResponse, request, requestUnchecked, type RequestOptions } from "./httpClient";

export async function getSettings(): Promise<Partial<CompanySettings>> {
  return requestUnchecked("/api/settings");
}

export async function saveSettings(
  settings: Partial<CompanySettings>,
): Promise<DashboardOkResponse> {
  return request("/api/settings", {
    method: "PUT",
    body: JSON.stringify(settings),
  }, generatedResponse("DashboardOkResponse"));
}

export async function getSettingsConfig(): Promise<SettingsConfigEntriesResponse> {
  return request("/api/settings/config", { shareInflight: false }, generatedResponse("SettingsConfigEntriesResponse"));
}

export async function patchSettingsConfig(
  edits: Record<string, ConfigEditValue>,
) {
  return request("/api/settings/config", {
    method: "PATCH",
    body: JSON.stringify(edits),
    suppressErrorToast: true,
  }, generatedResponse("SettingsConfigPatchResponse"));
}

// ── Runtime Config ──

export interface RuntimeConfigResponse {
  current: RuntimeConfigMap;
  defaults: RuntimeConfigMap;
  explicit_keys?: string[];
}

export type RuntimeConfigValue = number | string | boolean;
export type RuntimeConfigMap = Record<string, RuntimeConfigValue>;
export type RuntimeConfigSaveBody = Record<string, RuntimeConfigValue | string[] | undefined>;

export async function getRuntimeConfig(opts?: RequestOptions): Promise<RuntimeConfigResponse> {
  return requestUnchecked("/api/settings/runtime-config", opts);
}

export function getRateLimits(opts?: RequestOptions): Promise<{ providers?: RawUsageProvider[] }> {
  return requestUnchecked("/api/rate-limits", opts);
}

export function getClaudeAccounts(opts?: RequestOptions): Promise<ClaudeAccountsResponse> {
  return requestUnchecked("/api/claude-accounts", opts);
}

export function switchClaudeAccount(account: number, opts?: RequestOptions): Promise<unknown> {
  return requestUnchecked("/api/claude-accounts/switch", {
    ...opts,
    method: "POST",
    body: JSON.stringify({ account: String(account) }),
  });
}

export function getOnboardingDraft(opts?: RequestOptions): Promise<ServerOnboardingDraftResponse> {
  return requestUnchecked("/api/onboarding/draft", opts);
}

export function saveOnboardingDraft(draft: unknown, opts?: RequestOptions): Promise<unknown> {
  return requestUnchecked("/api/onboarding/draft", { ...opts, method: "PUT", body: JSON.stringify(draft) });
}

export function deleteOnboardingDraft(opts?: RequestOptions): Promise<unknown> {
  return requestUnchecked("/api/onboarding/draft", { ...opts, method: "DELETE" });
}

export async function saveRuntimeConfig(
  patch: RuntimeConfigSaveBody,
): Promise<DashboardOkResponse> {
  return request("/api/settings/runtime-config", {
    method: "PUT",
    body: JSON.stringify(patch),
  }, generatedResponse("DashboardOkResponse"));
}

export type {
  OptionalConnectorState as OperatorConnectorState,
  OptionalConnectorStatus as OperatorConnectorStatus,
  OptionalConnectorsResponse as OperatorConnectorsResponse,
} from "./generated/dashboardResponses";

export async function getOperatorConnectors(opts?: RequestOptions): Promise<OperatorConnectorsResponse> {
  return request("/api/settings/operator-connectors", opts, generatedResponse("OptionalConnectorsResponse"));
}

/** The subset of /api/onboarding/status the settings page shows as connection rows. */
export type OnboardingConnectionStatus =
  Partial<Pick<OnboardingStatusResponse, "completed" | "guild_id" | "owner_id">> &
  { bot_providers?: Partial<OnboardingStatusResponse["bot_providers"]> };

export async function getOnboardingConnectionStatus(): Promise<OnboardingConnectionStatus> {
  return request("/api/onboarding/status", { suppressErrorToast: true, maxRetries: 0 }, generatedResponse("OnboardingStatusResponse"));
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
  return {
    ...normalizeHealth(await request("/api/health", undefined, generatedResponse("PublicHealthResponse"))),
    publicOnly,
  };
}

/** Server build version from the public health summary, or null when it is unavailable. */
export async function getServerVersion(): Promise<string | null> {
  const health = await request(
    "/api/health",
    { suppressErrorToast: true },
    generatedResponse("PublicHealthResponse"),
  );
  return health.version || null;
}

export type { PromptManifestStorageStats as PromptManifestRetentionStatus } from "./generated/dashboardResponses";

export async function getPromptManifestRetention() {
  return request("/api/prompt-manifest/retention", undefined, generatedResponse("PromptManifestStorageStats"));
}
// ── Stats ──
