// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { SkillUsageCard, buildAgentSkillCallSlices } from "./StatsAgentCards";
import { msg, type AgentSkillRow, type SkillUsageRow } from "./statsModel";

const koT = (messages: ReturnType<typeof msg>) => messages.ko;
const enT = (messages: ReturnType<typeof msg>) => messages.en;

const SKILL_ROWS: SkillUsageRow[] = [
  { id: "memento", name: "memento", description: "Memory context", windowCalls: 32 },
  { id: "review", name: "review", description: "Cross review", windowCalls: 18 },
];

const AGENT_SKILL_ROWS: AgentSkillRow[] = [
  { id: "1", agentId: "adk-cc", agentName: "adk-cc", skillName: "memento", description: "Memory", calls: 20 },
  { id: "2", agentId: "adk-cc", agentName: "adk-cc", skillName: "review", description: "Review", calls: 10 },
  { id: "3", agentId: "obiseo", agentName: "Obiseo", skillName: "memento", description: "Memory", calls: 10 },
];

describe("SkillUsageCard AgentTimeSplit", () => {
  let container: HTMLDivElement;
  let root: Root;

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

  it("aggregates agent call shares accurately", () => {
    expect(buildAgentSkillCallSlices(AGENT_SKILL_ROWS)).toEqual([
      { id: "adk-cc", label: "adk-cc", ms: 30 },
      { id: "obiseo", label: "Obiseo", ms: 10 },
    ]);
  });

  it("renders compact AgentTimeSplit with explicit call units in ko/en and omits when zero", async () => {
    await act(async () => {
      root.render(
        <SkillUsageCard
          t={koT}
          loading={false}
          rows={SKILL_ROWS}
          byAgentRows={AGENT_SKILL_ROWS}
          windowCalls={50}
        />,
      );
    });

    const split = container.querySelector<HTMLElement>('[data-testid="stats-agent-time-split"]');
    expect(split).not.toBeNull();
    expect(split!.textContent).toContain("에이전트별 호출 비중 (상위 조합 합계)");
    expect(split!.textContent).toContain("40회");
    expect(split!.textContent).toContain("75%");
    expect(split!.textContent).toContain("25%");

    await act(async () => {
      root.render(
        <SkillUsageCard
          t={enT}
          loading={false}
          rows={SKILL_ROWS}
          byAgentRows={AGENT_SKILL_ROWS}
          windowCalls={50}
        />,
      );
    });

    const enSplit = container.querySelector<HTMLElement>('[data-testid="stats-agent-time-split"]')!;
    expect(enSplit.textContent).toContain("Agent call share (top pairs)");
    expect(enSplit.textContent).toContain("40 calls");
    expect(enSplit.textContent).not.toMatch(/[가-힣]/);

    await act(async () => {
      root.render(
        <SkillUsageCard
          t={enT}
          loading={false}
          rows={SKILL_ROWS}
          byAgentRows={[]}
          windowCalls={50}
        />,
      );
    });
    expect(container.querySelector('[data-testid="stats-agent-time-split"]')).toBeNull();
  });
});
