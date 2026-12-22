// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { SkillUsageCard, buildAgentSkillCalls } from "./StatsAgentCards";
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

describe("SkillUsageCard", () => {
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

  const row = (id: string) => container.querySelector<HTMLButtonElement>(`[data-share-row="${id}"]`)!;
  const show = (t: typeof koT, byAgentRows: AgentSkillRow[] = AGENT_SKILL_ROWS) => act(async () =>
    root.render(<SkillUsageCard t={t} loading={false} rows={SKILL_ROWS} byAgentRows={byAgentRows} windowCalls={64} />));

  it("aggregates agent call shares accurately", () => {
    expect(buildAgentSkillCalls(AGENT_SKILL_ROWS)).toEqual([
      { id: "adk-cc", label: "adk-cc", value: 30 },
      { id: "obiseo", label: "Obiseo", value: 10 },
    ]);
    expect(buildAgentSkillCalls([{ ...AGENT_SKILL_ROWS[0], calls: 0 }, { ...AGENT_SKILL_ROWS[1], calls: Number.NaN }])).toEqual([]);
  });

  it("shows skill shares of all calls and agent shares, with details inside the row", async () => {
    await show(koT);
    expect(row("memento").getAttribute("aria-label")).toBe("memento, 32회, 50%");
    expect(row("review").getAttribute("aria-label")).toBe("review, 18회, 28%");
    expect(row("adk-cc").getAttribute("aria-label")).toBe("adk-cc, 30회, 75%");
    expect(row("obiseo").getAttribute("aria-label")).toBe("Obiseo, 10회, 25%");

    expect(container.textContent).not.toContain("Memory context");
    await act(async () => row("memento").click());
    expect(row("memento").getAttribute("aria-expanded")).toBe("true");
    expect(container.textContent).toContain("Memory context");

    await act(async () => row("adk-cc").click());
    const agents = container.querySelector<HTMLElement>('[data-testid="stats-skill-agents"]')!;
    expect(Array.from(agents.querySelectorAll("li li"), (el) => el.textContent)).toEqual(["memento20회", "review10회"]);
    await act(async () => row("adk-cc").click());
    expect(agents.querySelectorAll("li li")).toHaveLength(0);
  });

  it("keeps English copy free of Korean and drops the agent list without agent calls", async () => {
    await show(enT);
    expect(container.textContent).toContain("Calls by agent");
    expect(row("adk-cc").textContent).toContain("30 calls");
    expect(container.textContent).not.toMatch(/[가-힣]/);
    await show(enT, []);
    expect(container.querySelector('[data-testid="stats-skill-agents"]')).toBeNull();
    expect(row("memento")).not.toBeNull();
  });
});
