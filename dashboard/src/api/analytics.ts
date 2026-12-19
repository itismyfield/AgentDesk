import {
  request,
  readCachedGet,
  type CachedGetEntry,
  type RequestOptions,
} from "./httpClient";

// ── Skill Ranking ──

import type { SkillRankingResponse } from "./generated/dashboardResponses";
export type { SkillRankingOverallRow, SkillRankingByAgentRow, SkillRankingResponse } from "./generated/dashboardResponses";

const SKILL_ANALYTICS_TIMEOUT_MS = 60_000;

export async function getSkillRanking(
  window: "7d" | "30d" | "90d" | "all" = "7d",
  limit = 20,
  opts?: RequestOptions,
): Promise<SkillRankingResponse> {
  return request(`/api/skills/ranking?window=${window}&limit=${limit}`, {
    timeoutMs: SKILL_ANALYTICS_TIMEOUT_MS,
    suppressErrorToast: true,
    ...opts,
  }, "SkillRankingResponse");
}

export function getCachedSkillRanking(
  window: "7d" | "30d" | "90d" | "all" = "7d",
  limit = 20,
): CachedGetEntry<SkillRankingResponse> | null {
  return readCachedGet<SkillRankingResponse>(
    `/api/skills/ranking?window=${window}&limit=${limit}`,
  );
}

