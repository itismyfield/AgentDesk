import type { DashboardStats, TokenAnalyticsResponse } from "../types";
import {
  request,
  requestUnchecked,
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
  // The endpoint now ships with `Cache-Control: max-age=15, swr=300` so a
  // background re-entry to /stats can paint instantly. The Refresh button
  // and any other "user explicitly asked for fresh data" caller passes
  // forceRefresh=true so we bypass:
  //   - the browser cache via fetch's `cache: "reload"` directive
  //   - the new server-side in-process cache via `&fresh=1` query param
  //     (the server short-circuits to its 30s memo without it).
  // Together these restore the explicit-refresh contract Codex flagged on
  // PR #1258 while still letting background traffic skip the ~9s scan.
  const force = opts?.forceRefresh ? "&fresh=1" : "";
  return requestUnchecked(`/api/token-analytics?period=${period}${force}`, {
    ...SLOW_AGGREGATE_GET,
    signal: opts?.signal,
    cache: opts?.forceRefresh ? "reload" : "default",
    suppressErrorToast: opts?.suppressErrorToast,
  });
}

export function getCachedTokenAnalytics(
  period: "7d" | "30d" | "90d" = "30d",
): CachedGetEntry<TokenAnalyticsResponse> | null {
  return readCachedGet<TokenAnalyticsResponse>(
    `/api/token-analytics?period=${period}`,
  );
}

