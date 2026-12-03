// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SkillRankingResponse, SkillTrendPoint } from "../api/analytics";
import type { SkillCatalogEntry } from "../types";

const clientMocks = vi.hoisted(() => ({
  getSkillCatalog: vi.fn<() => Promise<SkillCatalogEntry[]>>(),
  getSkillRanking: vi.fn<() => Promise<SkillRankingResponse>>(),
  getSkillTrend: undefined as unknown as ReturnType<typeof vi.fn> | undefined,
}));

vi.mock("../api/client", () => clientMocks);

import SkillCatalogView, { buildSkillToolActivity } from "./SkillCatalogView";

const koTr = (ko: string, _en: string) => ko;
const enTr = (_ko: string, en: string) => en;

const flush = () =>
  act(async () => {
    for (let i = 0; i < 6; i += 1) await Promise.resolve();
  });

describe("SkillCatalogView & buildSkillToolActivity", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
    clientMocks.getSkillCatalog.mockReset().mockResolvedValue([
      {
        name: "adk-cc-supervisor",
        description: "Supervisor loop",
        description_ko: "외부 감독 감사 루프",
        total_calls: 30,
        last_used_at: Date.now() - 3_600_000,
      },
      {
        name: "memento-recall",
        description: "Memory recall",
        description_ko: "기억 회수",
        total_calls: 15,
        last_used_at: Date.now() - 7_200_000,
      },
    ]);
    clientMocks.getSkillRanking.mockReset().mockResolvedValue({
      window: "30d",
      overall: [
        { skill_name: "adk-cc-supervisor", skill_desc_ko: "외부 감독", calls: 20, last_used_at: Date.now() },
        { skill_name: "memento-recall", skill_desc_ko: "기억 회수", calls: 10, last_used_at: Date.now() },
      ],
      byAgent: [],
    });
    clientMocks.getSkillTrend = vi.fn().mockResolvedValue([]);
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  it("allocates daily totals across top skills with exact largest-remainder integer rounding", () => {
    const trend: SkillTrendPoint[] = Array.from({ length: 14 }, (_, idx) => ({
      day: `2026-11-${String(idx + 15).padStart(2, "0")}`,
      count: idx === 13 ? 7 : idx % 2 === 0 ? 5 : 0,
    }));
    const model = buildSkillToolActivity(
      [
        { skill_name: "alpha", skill_desc_ko: "", calls: 1, last_used_at: 0 },
        { skill_name: "beta", skill_desc_ko: "", calls: 1, last_used_at: 0 },
        { skill_name: "gamma", skill_desc_ko: "", calls: 1, last_used_at: 0 },
      ],
      trend,
      true,
    );
    expect(model).not.toBeNull();
    expect(model!.tools.map((t) => t.id)).toEqual(["alpha", "beta", "gamma"]);
    expect(model!.days).toHaveLength(14);
    for (let i = 0; i < 14; i += 1) {
      const sum = Object.values(model!.days[i].counts).reduce((a, b) => a + b, 0);
      expect(sum).toBe(trend[i].count);
    }
    expect(model!.days[13].counts).toEqual({ alpha: 3, beta: 2, gamma: 2 });
  });

  it("omits synthetic outer-product ToolActivity matrix and renders clean 30d KPI & ranking in ko/en", async () => {
    const todayKey = new Date(Date.now() + 9 * 3_600_000).toISOString().slice(0, 10);
    clientMocks.getSkillTrend = vi.fn().mockResolvedValue([{ day: todayKey, count: 9 }]);

    await act(async () => {
      root.render(<SkillCatalogView tr={koTr} locale="ko-KR" roster={[]} onOpenAgent={() => {}} />);
    });
    await flush();

    expect(container.querySelector('[data-testid="skills-tool-activity"]')).toBeNull();
    expect(container.querySelector('[data-testid="skills-trend"]')?.textContent).toContain("9회");
    expect(container.querySelector('[data-testid="skills-top"]')?.textContent).toContain("상위 2개 합계");

    await act(async () => {
      root.render(<SkillCatalogView tr={enTr} locale="en-US" roster={[]} onOpenAgent={() => {}} />);
    });
    await flush();

    expect(container.querySelector('[data-testid="skills-tool-activity"]')).toBeNull();
    expect(container.querySelector('[data-testid="skills-top"]')?.textContent).toContain("Top 2 sum");
  });

  it("shows the load error, not zero calls, when the trend read fails", async () => {
    clientMocks.getSkillTrend = vi.fn().mockRejectedValue(new Error("network down"));
    await act(async () => {
      root.render(<SkillCatalogView tr={enTr} locale="en-US" roster={[]} onOpenAgent={() => {}} />);
    });
    await flush();

    const trend = container.querySelector('[data-testid="skills-trend"]')!;
    expect(trend.textContent).toContain("Could not load the calls");
    expect(trend.textContent).not.toContain("No calls in this range");
    expect(container.querySelector('[data-testid="skills-tool-activity"]')).toBeNull();
    expect(container.querySelector('[data-testid="skills-list"]')).not.toBeNull();
  });
});
