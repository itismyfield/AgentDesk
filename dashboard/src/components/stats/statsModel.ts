import type { SkillRankingResponse } from "../../api";
import { getProviderMeta } from "../../app/providerTheme";
import type {
CompanySettings, SkillCatalogEntry,
TokenAnalyticsDailyPoint,
TokenAnalyticsResponse
} from "../../types";
import type { TFunction } from "../dashboard/model";

export type Period = "7d" | "30d" | "90d";
export type DailySeriesKey =
  | "cache_read_tokens"
  | "cache_creation_tokens"
  | "input_tokens"
  | "output_tokens";

export interface SkillUsageRow {
  id: string;
  name: string;
  description: string;
  windowCalls: number;
}

export interface AgentSkillRow {
  id: string;
  agentId: string;
  agentName: string;
  skillName: string;
  description: string;
  calls: number;
}

export interface DailySeriesDescriptor {
  key: DailySeriesKey;
  label: string;
  color: string;
}

export type MetricDeltaTone = "up" | "down" | "flat";

export interface MetricDelta {
  value: string;
  tone: MetricDeltaTone;
}

const DATA_SERIES = [
  "light-dark(oklch(0.5 0.17 294), oklch(0.7 0.15 294))",
  "light-dark(oklch(0.62 0.07 172), oklch(0.85 0.09 172))",
  "light-dark(oklch(0.5 0.18 352), oklch(0.66 0.16 352))",
  "light-dark(oklch(0.6 0.13 118), oklch(0.87 0.14 118))",
];

export function msg(ko: string, en = ko, ja = ko, zh = ko) {
  return { ko, en, ja, zh };
}

export function resolveLocaleTag(language: CompanySettings["language"]): string {
  switch (language) {
    case "ja":
      return "ja-JP";
    case "zh":
      return "zh-CN";
    case "en":
      return "en-US";
    default:
      return "ko-KR";
  }
}

export function periodDayCount(period: Period): number {
  switch (period) {
    case "7d":
      return 7;
    case "90d":
      return 90;
    default:
      return 30;
  }
}

export function formatTokens(value: number): string {
  if (value >= 1e9) return `${(value / 1e9).toFixed(1)}B`;
  if (value >= 1e6) return `${(value / 1e6).toFixed(1)}M`;
  if (value >= 1e3) return `${(value / 1e3).toFixed(1)}K`;
  return Math.round(value).toString();
}

export function formatCurrency(value: number): string {
  if (value >= 100) return `$${Math.round(value).toLocaleString("en-US")}`;
  if (value >= 1) return `$${value.toFixed(2)}`;
  if (value >= 0.01) return `$${value.toFixed(3)}`;
  return `$${value.toFixed(4)}`;
}

/** Catalog descriptions are markdown; a stats row needs one plain line. */
export function plainSkillDescription(text: string): string {
  const firstLine = text.split("\n").map((line) => line.trim()).find(Boolean) ?? "";
  return firstLine
    .replace(/^#+\s*/, "")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/(\*\*|__|\*|_|`)/g, "")
    .trim();
}

export function formatPercent(value: number, digits = 1): string {
  return `${value.toFixed(digits)}%`;
}

export function formatCompactDate(value: string): string {
  const date = new Date(`${value}T00:00:00`);
  if (Number.isNaN(date.getTime())) return value;
  return `${String(date.getMonth() + 1).padStart(2, "0")}-${String(date.getDate()).padStart(2, "0")}`;
}

export function computeCacheHitRate(
  inputTokens: number,
  cacheReadTokens: number,
  cacheCreationTokens = 0,
): number {
  const promptTokens = inputTokens + cacheReadTokens + cacheCreationTokens;
  if (promptTokens <= 0) return 0;
  return (cacheReadTokens / promptTokens) * 100;
}

export function buildWindowDelta(
  daily: TokenAnalyticsDailyPoint[],
): MetricDelta | null {
  if (daily.length < 4) return null;

  const midpoint = Math.floor(daily.length / 2);
  const previousWindow = daily.slice(0, midpoint);
  const recentWindow = daily.slice(midpoint);
  if (previousWindow.length === 0 || recentWindow.length === 0) return null;

  const previousAverage =
    previousWindow.reduce((sum, day) => sum + day.total_tokens, 0) /
    previousWindow.length;
  const recentAverage =
    recentWindow.reduce((sum, day) => sum + day.total_tokens, 0) /
    recentWindow.length;

  if (previousAverage <= 0) return null;

  const change = ((recentAverage - previousAverage) / previousAverage) * 100;
  if (!Number.isFinite(change) || Math.abs(change) >= 1000) return null;

  const rounded = Math.round(change * 10) / 10;
  const tone: MetricDeltaTone =
    rounded > 1 ? "up" : rounded < -1 ? "down" : "flat";
  const sign = rounded > 0 ? "+" : "";

  return {
    value: `${sign}${rounded.toFixed(Math.abs(rounded) >= 10 ? 0 : 1)}%`,
    tone,
  };
}

export function buildSavingsDelta(
  summary: TokenAnalyticsResponse["summary"] | null | undefined,
): MetricDelta | null {
  if (!summary) return null;
  const uncachedBaseline = summary.total_cost + summary.cache_discount;
  if (uncachedBaseline <= 0 || summary.cache_discount <= 0) return null;

  const savingsRate = (summary.cache_discount / uncachedBaseline) * 100;
  return {
    value: `-${savingsRate.toFixed(savingsRate >= 10 ? 0 : 1)}%`,
    tone: "up",
  };
}

export function buildSkillRows(
  ranking: SkillRankingResponse | null,
  catalog: SkillCatalogEntry[],
  language: CompanySettings["language"],
): SkillUsageRow[] {
  if (!ranking) return [];
  const catalogMap = new Map(catalog.map((entry) => [entry.name, entry]));

  return ranking.overall.slice(0, 8).map((row) => {
    const catalogEntry = catalogMap.get(row.skill_name);
    const description =
      language === "ko"
        ? catalogEntry?.description_ko ||
          row.skill_desc_ko ||
          catalogEntry?.description ||
          row.skill_name
        : catalogEntry?.description ||
          catalogEntry?.description_ko ||
          row.skill_desc_ko ||
          row.skill_name;

    return {
      id: row.skill_name,
      name: row.skill_name,
      description: plainSkillDescription(description),
      windowCalls: row.calls,
    };
  });
}

export function buildAgentSkillRows(
  ranking: SkillRankingResponse | null,
  catalog: SkillCatalogEntry[],
  language: CompanySettings["language"],
): AgentSkillRow[] {
  if (!ranking) return [];
  const catalogMap = new Map(catalog.map((entry) => [entry.name, entry]));

  return ranking.byAgent.map((row, index) => {
    const catalogEntry = catalogMap.get(row.skill_name);
    const description =
      language === "ko"
        ? catalogEntry?.description_ko ||
          row.skill_desc_ko ||
          catalogEntry?.description ||
          row.skill_name
        : catalogEntry?.description ||
          catalogEntry?.description_ko ||
          row.skill_desc_ko ||
          row.skill_name;

    return {
      id: `${row.agent_role_id}-${row.skill_name}-${index}`,
      agentId: row.agent_role_id,
      agentName: row.agent_name,
      skillName: row.skill_name,
      description: plainSkillDescription(description),
      calls: row.calls,
    };
  });
}

export type BreakdownCategory = "models" | "agents";

export interface TokenComposition {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
}

/** One row of the "where tokens went" list: a model or an agent for the selected period. */
export interface BreakdownItem {
  id: string;
  category: BreakdownCategory;
  label: string;
  sublabel: string;
  tokens: number;
  /** Percent of the category total, 0–100. */
  share: number;
  cost: number | null;
  costWithoutCache: number | null;
  savedCost: number | null;
  composition: TokenComposition | null;
  promptTokens: number | null;
  cacheHitRate: number | null;
}

function savedCost(cost: number | null, withoutCache: number | null): number | null {
  return cost != null && withoutCache != null ? Math.max(0, withoutCache - cost) : null;
}

function withShares(items: Omit<BreakdownItem, "share">[]): BreakdownItem[] {
  const total = items.reduce((sum, item) => sum + Math.max(0, item.tokens), 0);
  return items.map((item) => ({
    ...item,
    share: total > 0 ? (Math.max(0, item.tokens) / total) * 100 : 0,
  }));
}

function claudeName(model: string): string | null {
  const [, family, ...version] = /(?:^|--)claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?(?:-\d{8})?$/.exec(model) ?? [];
  return family ? `${family[0].toUpperCase()}${family.slice(1)} ${version.filter(Boolean).join(".")}` : null;
}

export function buildModelItems(
  data: TokenAnalyticsResponse | null,
): BreakdownItem[] {
  const sorted = [...(data?.receipt.models ?? [])].sort(
    (left, right) => right.total_tokens - left.total_tokens,
  );
  return withShares(
    sorted.map((model, index) => {
      const promptTokens =
        model.input_tokens + model.cache_read_tokens + model.cache_creation_tokens;
      return {
        id: `${model.provider}-${model.model}-${index}`,
        category: "models" as const,
        label: claudeName(model.model) ?? (model.display_name || model.model),
        sublabel: getProviderMeta(model.provider).label,
        tokens: model.total_tokens,
        cost: model.cost,
        costWithoutCache: model.cost_without_cache,
        savedCost: savedCost(model.cost, model.cost_without_cache),
        composition: {
          input: model.input_tokens,
          output: model.output_tokens,
          cacheRead: model.cache_read_tokens,
          cacheWrite: model.cache_creation_tokens,
        },
        promptTokens,
        cacheHitRate: computeCacheHitRate(
          model.input_tokens,
          model.cache_read_tokens,
          model.cache_creation_tokens,
        ),
      };
    }),
  );
}

/** Agents by tokens with their prompt volume, cache hit rate and cache savings. */
export function buildAgentItems(
  data: TokenAnalyticsResponse | null,
): BreakdownItem[] {
  const sorted = [...(data?.receipt.agents ?? [])].sort(
    (left, right) => right.tokens - left.tokens,
  );
  return withShares(
    sorted.map((agent) => {
      const hasPromptDetail =
        agent.input_tokens != null ||
        agent.cache_read_tokens != null ||
        agent.cache_creation_tokens != null;
      const input = agent.input_tokens ?? 0;
      const cacheRead = agent.cache_read_tokens ?? 0;
      const cacheWrite = agent.cache_creation_tokens ?? 0;
      const promptTokens = input + cacheRead + cacheWrite;
      return {
        id: agent.agent,
        category: "agents" as const,
        label: agent.agent,
        sublabel: "",
        tokens: agent.tokens,
        cost: agent.cost,
        costWithoutCache: agent.cost_without_cache ?? null,
        savedCost: savedCost(agent.cost, agent.cost_without_cache),
        composition: hasPromptDetail
          ? {
              input,
              output: Math.max(0, agent.tokens - promptTokens),
              cacheRead,
              cacheWrite,
            }
          : null,
        promptTokens: hasPromptDetail ? promptTokens : null,
        cacheHitRate: hasPromptDetail
          ? computeCacheHitRate(input, cacheRead, cacheWrite)
          : null,
      };
    }),
  );
}

/** Skill pairs recorded for one agent (matched by role id or display name). */
export function skillsForAgent(rows: AgentSkillRow[], agent: string): AgentSkillRow[] {
  return rows.filter((row) => row.agentId === agent || row.agentName === agent);
}

export function dailySeries(t: TFunction): DailySeriesDescriptor[] {
  return [
    {
      key: "cache_read_tokens",
      label: t(msg("캐시 읽기", "Cache read", "キャッシュ読み取り", "缓存读取")),
      color: DATA_SERIES[0],
    },
    {
      key: "cache_creation_tokens",
      label: t(msg("캐시 쓰기", "Cache write", "キャッシュ書き込み", "缓存写入")),
      color: DATA_SERIES[1],
    },
    {
      key: "input_tokens",
      label: t(msg("입력", "Input", "入力", "输入")),
      color: DATA_SERIES[2],
    },
    {
      key: "output_tokens",
      label: t(msg("출력", "Output", "出力", "输出")),
      color: DATA_SERIES[3],
    },
  ];
}
