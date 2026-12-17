// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SkillRankingResponse } from "../api/analytics";
import type { SkillCatalogEntry } from "../types";

const clientMocks = vi.hoisted(() => ({
  getSkillCatalog: vi.fn<() => Promise<SkillCatalogEntry[]>>(),
  getSkillRanking: vi.fn<() => Promise<SkillRankingResponse>>(),
}));

vi.mock("../api/client", () => clientMocks);

import SkillCatalogView from "./SkillCatalogView";

const koTr = (ko: string, _en: string) => ko;
const enTr = (_ko: string, en: string) => en;

const flush = () =>
  act(async () => {
    for (let i = 0; i < 6; i += 1) await Promise.resolve();
  });

describe("SkillCatalogView", () => {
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
        disk_present: true,
        last_used_at: Date.now() - 3_600_000,
      },
      {
        name: "memento-recall",
        description: "Memory recall",
        description_ko: "기억 회수",
        total_calls: 15,
        disk_present: true,
        last_used_at: Date.now() - 7_200_000,
      },
    ]);
    clientMocks.getSkillRanking.mockReset().mockResolvedValue({
      window: "30d", include_stale: false,
      overall: [
        { skill_name: "adk-cc-supervisor", skill_desc_ko: "외부 감독", calls: 20, disk_present: true, last_used_at: Date.now() },
        { skill_name: "memento-recall", skill_desc_ko: "기억 회수", calls: 10, disk_present: true, last_used_at: Date.now() },
      ],
      byAgent: [],
    });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  it("renders the 30-day ranking in ko/en", async () => {
    await act(async () => {
      root.render(<SkillCatalogView tr={koTr} locale="ko-KR" roster={[]} onOpenAgent={() => {}} />);
    });
    await flush();

    expect(container.querySelector('[data-testid="skills-top"]')?.textContent).toContain("상위 2개 합계");
    expect(container.querySelector('[data-testid="skills-list"]')).not.toBeNull();

    await act(async () => {
      root.render(<SkillCatalogView tr={enTr} locale="en-US" roster={[]} onOpenAgent={() => {}} />);
    });
    await flush();

    expect(container.querySelector('[data-testid="skills-top"]')?.textContent).toContain("Top 2 sum");
  });
});
