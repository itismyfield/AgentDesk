import type { SkillRankingResponse } from "../../api";
import type { TokenAnalyticsResponse } from "../../types";
import type { Period } from "./statsModel";

interface StatsData {
  "token-analytics": TokenAnalyticsResponse;
  "skill-ranking": SkillRankingResponse;
}

export function readStats<K extends keyof StatsData>(kind: K, period: Period): StatsData[K] | null {
  if (typeof sessionStorage === "undefined") return null;
  try {
    const raw = sessionStorage.getItem(`stats:${kind}:${period}`);
    return raw ? (JSON.parse(raw) as StatsData[K]) : null;
  } catch {
    return null;
  }
}

export function writeStats<K extends keyof StatsData>(kind: K, period: Period, value: StatsData[K]): void {
  if (typeof sessionStorage === "undefined") return;
  try {
    sessionStorage.setItem(`stats:${kind}:${period}`, JSON.stringify(value));
  } catch {
  }
}
