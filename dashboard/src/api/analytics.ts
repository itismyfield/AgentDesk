import {
  request, generatedResponse, requestUnchecked,
  readCachedGet,
  type CachedGetEntry,
  type RequestOptions,
} from "./httpClient";

// ── Skill Ranking ──

import type { SkillRankingResponse } from "./generated/dashboardResponses";
import type { ReceiptData } from "../components/dashboard/ReceiptWidget";
export type { SkillRankingByAgentRow, SkillRankingOverallRow, SkillRankingResponse } from "./generated/dashboardResponses";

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
  }, generatedResponse("SkillRankingResponse"));
}

export function getCachedSkillRanking(
  window: "7d" | "30d" | "90d" | "all" = "7d",
  limit = 20,
): CachedGetEntry<SkillRankingResponse> | null {
  return readCachedGet<SkillRankingResponse>(
    `/api/skills/ranking?window=${window}&limit=${limit}`,
  );
}

// ── GitHub Issues ──

export interface GitHubIssue {
  number: number;
  title: string;
  body: string;
  state: string;
  url: string;
  labels: Array<{ name: string; color: string }>;
  assignees: Array<{ login: string }>;
  createdAt: string;
  updatedAt: string;
}

export interface GitHubIssuesResponse {
  issues: GitHubIssue[];
  repo: string;
  error?: string;
}

export function getReceipt(period: string, opts?: RequestOptions): Promise<ReceiptData> {
  return requestUnchecked(`/api/receipt?period=${period}`, opts);
}
