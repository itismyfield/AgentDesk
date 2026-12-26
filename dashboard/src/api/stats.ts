import type { DashboardStats, TokenAnalyticsResponse } from "../types";
import {
  request,
  readCachedGet,
  SLOW_AGGREGATE_GET,
  type CachedGetEntry,
  type RequestOptions,
} from "./httpClient";

export async function getStats(): Promise<DashboardStats> {
  return request("/api/stats", undefined, "DashboardStats");
}

export async function getTokenAnalytics(
  period: "7d" | "30d" | "90d" = "30d",
  opts?: Pick<RequestOptions, "signal" | "suppressErrorToast"> & {
    forceRefresh?: boolean;
  },
): Promise<TokenAnalyticsResponse> {
  const force = opts?.forceRefresh ? "&fresh=1" : "";
  return request(`/api/token-analytics?period=${period}${force}`, {
    ...SLOW_AGGREGATE_GET,
    signal: opts?.signal,
    cache: opts?.forceRefresh ? "reload" : "default",
    suppressErrorToast: opts?.suppressErrorToast,
  }, "TokenAnalyticsData");
}

export function getCachedTokenAnalytics(
  period: "7d" | "30d" | "90d" = "30d",
): CachedGetEntry<TokenAnalyticsResponse> | null {
  return readCachedGet<TokenAnalyticsResponse>(
    `/api/token-analytics?period=${period}`,
  );
}

