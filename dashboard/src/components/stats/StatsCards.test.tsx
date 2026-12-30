// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { TokenAnalyticsDailyPoint, TokenAnalyticsResponse } from "../../types";
import { DailyTokenCompositionCard } from "./StatsTokenCards";
import { StatsSummaryGrid } from "./StatsSummaryCards";
import { buildSkillRows, dailySeries, msg } from "./statsModel";

let container: HTMLDivElement;
let root: Root;
const t = (messages: ReturnType<typeof msg>) => messages.ko;
const formatter = new Intl.NumberFormat("ko-KR");

const DAILY: TokenAnalyticsDailyPoint[] = [
  {
    date: "2026-11-23",
    input_tokens: 400,
    output_tokens: 200,
    cache_read_tokens: 300,
    cache_creation_tokens: 100,
    total_tokens: 1000,
    cost: 1.25,
  },
  {
    date: "2026-11-24",
    input_tokens: 800,
    output_tokens: 500,
    cache_read_tokens: 900,
    cache_creation_tokens: 300,
    total_tokens: 2500,
    cost: 2.25,
  },
];

const SUMMARY: TokenAnalyticsResponse["summary"] = {
  total_tokens: 3500,
  total_cost: 3.5,
  cache_discount: 0.8,
  total_messages: 12,
  total_sessions: 3,
  active_days: 2,
  average_daily_tokens: 1750,
  peak_day: DAILY[1],
};

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

it("keeps underscores inside names when it strips markdown from a skill description", () => {
  const row = { skill_name: "s", skill_desc_ko: "__중요__ `AGENT_ID`와 _agent_id_ 값", calls: 1, last_used_at: 0, disk_present: true };
  expect(buildSkillRows({ window: "7d", include_stale: false, overall: [row], byAgent: [] }, [], "ko")[0].description).toBe("중요 AGENT_ID와 agent_id 값");
});

describe("DailyTokenCompositionCard", () => {
  it("starts a long range at its first day with tokens", async () => {
    const quiet = { ...DAILY[0], total_tokens: 0, input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_creation_tokens: 0, cost: 0 };
    await act(async () => {
      root.render(
        <DailyTokenCompositionCard t={t} loading={false} failed={false} series={dailySeries(t)}
          daily={[{ ...quiet, date: "2026-11-21" }, { ...quiet, date: "2026-11-22" }, DAILY[0], { ...quiet, date: "2026-11-24" }]} />,
      );
    });
    await act(async () => { await import("./DailyTokenCompositionChart"); });
    expect(Array.from(container.querySelectorAll(".aui-breakdown-chart tbody th"), (cell) => cell.textContent)).toEqual(["11-23", "11-24"]);
  });

  it("shows daily cost totals without token columns even after hiding a token type", async () => {
    await act(async () => root.render(
      <DailyTokenCompositionCard t={t} loading={false} failed={false} series={dailySeries(t)} daily={DAILY} />,
    ));
    await act(async () => { await import("./DailyTokenCompositionChart"); });
    const click = (selector: string) => act(async () => document.querySelector<HTMLButtonElement>(selector)!.click());
    await click(".aui-breakdown-chart-legend button");
    await click(".aui-breakdown-chart-picker-button");
    await click('[role="option"][title="비용"]');
    const texts = (selector: string) => Array.from(container.querySelectorAll(selector), (el) => el.textContent);
    expect(texts("thead th")).toEqual(["날짜", "비용"]);
    expect(texts("tbody td")).toEqual(["$1.25", "$2.25"]);
    expect(texts(".aui-breakdown-chart-mobile-row strong")).toEqual(["$1.25", "$2.25"]);
    expect(container.querySelector(".aui-breakdown-chart-legend")).toBeNull();
  });

  it("preserves empty and all-zero daily token states", async () => {
    await act(async () => {
      root.render(
        <DailyTokenCompositionCard
          t={t}
          loading={false}
          failed={false}
          daily={[]}
          series={dailySeries(t)}
        />,
      );
    });
    expect(container.querySelector('[data-testid="stats-daily-empty"]')).not.toBeNull();

    await act(async () => {
      root.render(
        <DailyTokenCompositionCard
          t={t}
          loading={false}
          failed={false}
          daily={[{ ...DAILY[0], total_tokens: 0, input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_creation_tokens: 0 }]}
          series={dailySeries(t)}
        />,
      );
    });
    expect(container.querySelector('[data-testid="stats-daily-zero"]')?.textContent).toContain("0");
  });
});

describe("StatsSummaryGrid", () => {
  const show = (overrides: Partial<Parameters<typeof StatsSummaryGrid>[0]> = {}) => act(async () =>
    root.render(
      <StatsSummaryGrid
        t={t} numberFormatter={formatter} rangeDays={7} summary={SUMMARY} loading={false} failed={false}
        tokenMomentumDelta={{ value: "+12%", tone: "up" }} cacheSavingsDelta={{ value: "-19%", tone: "up" }} {...overrides}
      />,
    ));
  const facts = () => Array.from(container.querySelectorAll<HTMLElement>('[data-testid="stats-summary-grid"] > div'), (fact) => fact.textContent);

  it("keeps loading, failed and empty ranges distinct", async () => {
    await show({ summary: null, loading: true });
    expect(facts()[0]).toBe("토큰—불러오는 중");
    await show({ summary: null, failed: true });
    expect(facts()[0]).toBe("토큰—확인할 수 없어요");
    await show({ summary: null });
    expect(facts()[0]).toBe("토큰—기록이 없어요");
  });
});
