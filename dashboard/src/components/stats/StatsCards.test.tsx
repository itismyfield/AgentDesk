// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { TokenAnalyticsDailyPoint, TokenAnalyticsResponse } from "../../types";
import { DailyTokenCompositionCard } from "./StatsTokenCards";
import { StatsSummaryGrid } from "./StatsSummaryCards";
import { dailySeries, msg } from "./statsModel";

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

describe("DailyTokenCompositionCard", () => {
  it("renders the daily breakdown chart without a metering switch", async () => {
    await act(async () => {
      root.render(
        <DailyTokenCompositionCard
          t={t}
          loading={false}
          failed={false}
          daily={DAILY}
          series={dailySeries(t)}
        />,
      );
    });
    await act(async () => {
      await import("./DailyTokenCompositionChart");
    });

    expect(container.querySelector('[data-testid="stats-daily-token-chart"]')).not.toBeNull();
    const scrollWrap = container.querySelector<HTMLElement>('[data-testid="stats-daily-token-scroll"]')!;
    expect(scrollWrap.querySelector(".aui-breakdown-chart")).not.toBeNull();
    expect(scrollWrap.className).toContain("min-[560px]:[&_.aui-breakdown-chart-picker>span]:shrink-0!");
    expect(scrollWrap.className).toContain("min-[560px]:[&_.aui-breakdown-chart-picker-button]:w-auto!");
    expect(scrollWrap.className).toContain("min-[560px]:[&_.aui-breakdown-chart-picker-button]:min-w-0!");
    expect(scrollWrap.className).toContain("min-[560px]:[&_.aui-breakdown-chart-picker-button]:flex-1!");
    expect(
      Array.from(scrollWrap.querySelectorAll(".aui-breakdown-chart-picker > span"), (el) => el.textContent),
    ).toEqual(["집계 방식", "가로축 분류", "누적 구분"]);
    expect(container.querySelector('[role="tablist"]')).toBeNull();
    expect(container.textContent).not.toContain("미터링");
    expect(Array.from(scrollWrap.querySelectorAll("tbody th"), (cell) => cell.textContent)).toEqual(["11-23", "11-24"]);
  });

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

  it("renders English BreakdownChart picker labels and scopes compact picker sizing to min-[900px]", async () => {
    const enT = (messages: ReturnType<typeof msg>) => messages.en;
    await act(async () => {
      root.render(
        <DailyTokenCompositionCard
          t={enT}
          loading={false}
          failed={false}
          daily={DAILY}
          series={dailySeries(enT)}
        />,
      );
    });
    const scrollWrap = container.querySelector<HTMLElement>('[data-testid="stats-daily-token-scroll"]')!;
    expect(scrollWrap.className).toContain("min-[900px]:[&_.aui-breakdown-chart-picker-button]:h-7!");
    expect(
      Array.from(scrollWrap.querySelectorAll(".aui-breakdown-chart-picker > span"), (el) => el.textContent),
    ).toEqual(["Measure", "X-axis", "Stack by"]);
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

  it("sums the range up in one row of four facts", async () => {
    await show();
    expect(facts()).toEqual([
      "토큰3.5K앞 절반보다 +12%",
      "비용$3.50캐시로 $0.800 (19%) 절감",
      "하루 평균1.8K7일 중 2일 사용",
      "가장 많이 쓴 날11-242.5K · 평균의 1.4배",
    ]);
    await show({ tokenMomentumDelta: null, cacheSavingsDelta: null, summary: { ...SUMMARY, peak_day: null } });
    expect(facts()[0]).toBe("토큰3.5K7일 합계");
    expect(facts()[3]).toBe("가장 많이 쓴 날—기록이 없어요");
  });

  it("keeps loading, failed and empty ranges distinct", async () => {
    await show({ summary: null, loading: true });
    expect(facts()[0]).toBe("토큰—불러오는 중");
    await show({ summary: null, failed: true });
    expect(facts()[0]).toBe("토큰—확인할 수 없어요");
    await show({ summary: null });
    expect(facts()[0]).toBe("토큰—기록이 없어요");
  });
});
