// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionTranscript } from "../../api";
import TurnTranscriptPanel from "./TurnTranscriptPanel";
import {
  EST_TURN_TOKEN_BUDGET_LIMIT,
  MAX_TOKEN_BUDGET_TURNS,
  buildTurnTokenBudget,
  estimateTranscriptTokens,
  resolveTranscriptCallStatus,
} from "./TurnTranscriptTraceViews";

const getAgentTranscripts = vi.fn();
vi.mock("../../api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../api")>()),
  getAgentTranscripts: (...args: unknown[]) => getAgentTranscripts(...args),
}));

vi.mock("@tanstack/react-virtual", () => ({
  useVirtualizer: ({ count }: { count: number }) => ({
    getTotalSize: () => count * 44,
    getVirtualItems: () =>
      Array.from({ length: count }, (_, index) => ({
        index,
        key: index,
        start: index * 44,
        size: 44,
      })),
    measureElement: () => {},
  }),
}));

const trEn = (_ko: string, en: string) => en;
const trKo = (ko: string, _en: string) => ko;

function makeTranscript(
  turnId: string,
  createdAt: string,
  durationMs: number | null,
  patch: Partial<SessionTranscript> = {},
): SessionTranscript {
  return {
    id: 1,
    turn_id: turnId,
    session_key: null,
    channel_id: null,
    agent_id: "adk-cc",
    provider: "claude",
    dispatch_id: null,
    kanban_card_id: "card-1",
    dispatch_title: `[impl] ${turnId}`,
    card_title: null,
    github_issue_number: null,
    user_message: "Run verification",
    assistant_message: "",
    duration_ms: durationMs,
    created_at: createdAt,
    events: [],
    ...patch,
  };
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  getAgentTranscripts.mockReset();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const byTestId = (id: string) =>
  container.querySelector<HTMLElement>(`[data-testid="${id}"]`);

describe("TurnTranscriptTraceViews pure mappers", () => {
  it("estimates per-turn tokens from chars/4, maps provider colors, and caps at 16 chronological turns", () => {
    const newestFirst = Array.from({ length: 20 }, (_, i) => {
      const turnNo = 20 - i;
      const providers = ["claude", "codex", "gemini", "agy"] as const;
      const minute = String(turnNo).padStart(2, "0");
      return makeTranscript(`turn-${turnNo}`, `2026-11-28T10:${minute}:00Z`, 30_000, {
        provider: providers[turnNo % providers.length],
        user_message: "a".repeat(40),
        assistant_message: "b".repeat(80),
        events: [
          {
            kind: "tool_use",
            tool_name: "Bash",
            summary: null,
            content: "c".repeat(20 * turnNo),
            status: "done",
            is_error: false,
          },
        ],
      });
    });

    const budget = buildTurnTokenBudget(newestFirst, false);
    expect(budget.limit).toBe(EST_TURN_TOKEN_BUDGET_LIMIT);
    expect(budget.runs).toHaveLength(MAX_TOKEN_BUDGET_TURNS);
    // Chronological oldest -> newest among the 16 most recent turns (turn-5 .. turn-20)
    expect(budget.runs[0]!.id).toBe("turn-5");
    expect(budget.runs[budget.runs.length - 1]!.id).toBe("turn-20");

    // turn-5 chars = 40 + 80 + 100 = 220 -> 220 / 4 = 55
    expect(estimateTranscriptTokens(newestFirst[15]!)).toBe(55);
    expect(budget.runs[0]!.tokens).toBe(55);

    const modelColors = new Map(budget.models.map((m) => [m.id, m.color]));
    expect(modelColors.get("claude")).toBe("var(--claude)");
    expect(modelColors.get("codex")).toBe("var(--codex)");
    expect(modelColors.get("gemini")).toBe("var(--gemini)");
    expect(modelColors.get("agy")).toBe("var(--antigravity, var(--gemini))");
  });

  it("reads a call's status from its result", () => {
    const use = { kind: "tool_use", tool_name: "Bash", summary: null, content: "ls", status: "running", is_error: false } as const;
    const result = { kind: "tool_result", tool_name: "Bash", summary: null, content: "ok", status: "success", is_error: false } as const;
    expect(resolveTranscriptCallStatus(use, result)).toBe("done");
    expect(resolveTranscriptCallStatus(use, { ...result, status: "error", is_error: true })).toBe("failed");
  });
});

describe("TurnTranscriptPanel trace views & token budget integration", () => {
  it("offers timing and calls only, keeps payloads and errors in the step list, and supports ko/en + 44px tabs", async () => {
    const sampleTranscripts: SessionTranscript[] = [
      makeTranscript("turn-rich", "2026-11-28T13:10:00Z", 80_000, {
        provider: "claude",
        user_message: "Inspect API handler and run tests",
        assistant_message: "Completed investigation.",
        events: [
          {
            kind: "thinking",
            tool_name: null,
            summary: null,
            content: "Checking route handler",
            status: null,
            is_error: false,
          },
          {
            kind: "tool_use",
            tool_name: "Read",
            summary: "src/server.ts",
            content: '{"path":"src/server.ts","limit":50}',
            status: "done",
            is_error: false,
          },
          {
            kind: "tool_result",
            tool_name: "Read",
            summary: null,
            content: "export const port = 8791;",
            status: "done",
            is_error: false,
          },
          {
            kind: "tool_use",
            tool_name: "Bash",
            summary: "npm test",
            content: "npm test -- --bail",
            status: "done",
            is_error: false,
          },
          {
            kind: "tool_result",
            tool_name: "Bash",
            summary: null,
            content: "FAIL src/server.test.ts: timeout exceeded",
            status: "failed",
            is_error: true,
          },
        ],
      }),
      makeTranscript("turn-older", "2026-11-28T13:00:00Z", 25_000, {
        provider: "agy",
        user_message: "Check health",
        assistant_message: "Healthy",
        events: [],
      }),
    ];

    getAgentTranscripts.mockResolvedValue(sampleTranscripts);
    await act(async () => {
      root.render(
        <TurnTranscriptPanel
          source={{ type: "agent", id: "agent-1" }}
          tr={trEn}
          isKo={false}
        />,
      );
    });

    const budgetEl = byTestId("turn-transcript-token-budget")!;
    expect(budgetEl).not.toBeNull();
    expect(budgetEl.textContent).toContain("Per-turn est. token budget");
    expect(budgetEl.textContent).toContain("est. avg / turn");
    expect(budgetEl.textContent).toContain("Ref. limit 32k");

    const tabModes = ["timing", "calls"] as const;
    expect(byTestId("turn-transcript-trace-tabs")!.querySelectorAll('[role="tab"]')).toHaveLength(tabModes.length);
    for (const mode of tabModes) {
      const tab = byTestId(`turn-transcript-trace-tab-${mode}`) as HTMLButtonElement;
      expect(tab).not.toBeNull();
      expect(tab.className).toContain("min-h-[44px]");
    }
    const panel = byTestId("turn-transcript-trace-views")!.querySelector('[role="tabpanel"]')!;
    const expectPanelOf = (mode: (typeof tabModes)[number]) => {
      const tab = byTestId(`turn-transcript-trace-tab-${mode}`)!;
      expect(tab.getAttribute("aria-controls")).toBe(panel.id);
      expect(panel.getAttribute("aria-labelledby")).toBe(tab.id);
    };
    expectPanelOf("timing");
    expect(
      byTestId("turn-transcript-trace-tab-timing")?.getAttribute("aria-selected"),
    ).toBe("true");
    expect(byTestId("turn-transcript-timing")).not.toBeNull();

    const steps = [...byTestId("turn-transcript-steps")!.querySelectorAll<HTMLButtonElement>("[data-step]")];
    const read = steps.find((step) => step.textContent?.includes("Read"))!;
    await act(async () => read.click());
    expect(byTestId("turn-transcript-step-body")!.textContent).toContain("src/server.ts");
    await act(async () => steps.at(-1)!.click());
    expect(byTestId("turn-transcript-step-body")!.textContent).toContain("FAIL src/server.test.ts: timeout exceeded");

    await act(async () => {
      byTestId("turn-transcript-trace-tab-calls")!.click();
    });
    expect(byTestId("turn-transcript-tool-calls")).not.toBeNull();
    expect(byTestId("turn-transcript-timing")).toBeNull();
    expectPanelOf("calls");
    expect(panel.contains(byTestId("turn-transcript-tool-calls"))).toBe(true);

    await act(async () => {
      root.render(
        <TurnTranscriptPanel
          source={{ type: "agent", id: "agent-1" }}
          tr={trKo}
          isKo={true}
        />,
      );
    });
    expect(byTestId("turn-transcript-token-budget")?.textContent).toContain(
      "턴별 추정 토큰 예산",
    );
    expect(byTestId("turn-transcript-trace-tab-timing")?.textContent).toBe("진행 순서");
    expect(byTestId("turn-transcript-trace-tab-calls")?.textContent).toBe("도구 호출2");
    expect(byTestId("turn-transcript-steps")).toBeNull();
  });
});
