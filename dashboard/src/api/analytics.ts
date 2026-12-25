import {
  request,
  readCachedGet,
  type CachedGetEntry,
  type RequestOptions,
} from "./httpClient";

// ── Skill Ranking ──

import type { AgentTimeSplitResponse, LatencyRangeResponse, SkillRankingResponse, ToolActivityResponse } from "./generated/dashboardResponses";
export type { AgentTimeSplitResponse, LatencyRangeResponse, SkillRankingOverallRow, SkillRankingByAgentRow, SkillRankingResponse, ToolActivityResponse } from "./generated/dashboardResponses";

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

export function getAgentLatencyRange(agentId: string): Promise<LatencyRangeResponse> {
  return request(`/api/telemetry/latency-range?window=24h&agent_id=${encodeURIComponent(agentId)}`, { suppressErrorToast: true }, "LatencyRangeResponse");
}

export function getAgentTimeSplit(agentId: string): Promise<AgentTimeSplitResponse> {
  return request(`/api/agents/${encodeURIComponent(agentId)}/time-split?window=24h`, { suppressErrorToast: true }, "AgentTimeSplitResponse");
}

export function getAgentToolActivity(agentId: string): Promise<ToolActivityResponse> {
  return request(`/api/agents/${encodeURIComponent(agentId)}/tool-activity?days=14&kind=tool`, { suppressErrorToast: true }, "ToolActivityResponse");
}
