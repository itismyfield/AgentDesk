// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionTranscript } from "../../api";
import TurnTranscriptPanel, { buildTurnToolCalls } from "./TurnTranscriptPanel";
import { transcriptEvents } from "./TurnTranscriptModel";
import { pairTranscriptToolEvents } from "./TurnTranscriptTraceViews";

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

it("pairs parallel calls of one tool by span in either result order", () => {
  const event = (kind: "tool_use" | "tool_result", span_id: string) => ({ kind, tool_name: "Read", content: "", is_error: false, span_id });
  const pairs = (first: string, second: string) => Array.from(pairTranscriptToolEvents(
    [event("tool_use", "a"), event("tool_use", "b"), event("tool_result", first), event("tool_result", second)],
  ).pairedResultForUse);
  expect(pairs("a", "b")).toEqual([2, 3, -1, -1]);
  expect(pairs("b", "a")).toEqual([3, 2, -1, -1]);
});

it.each([false, true])("keeps one tool card across a live result and the saved turn (failed=%s)", (failed) => {
  const call = { kind: "tool_use" as const, span_id: "edit-1", tool_name: "Edit", content: "src/a.rs", is_error: false, status: "running" };
  const outcome = { status: failed ? "error" : "success", is_error: failed };
  const turn = makeTranscript("edit", "2026-11-28T13:10:00Z", null, { assistant_message: "Editing", events: [call] });
  const live = { ...turn, status: "running" };
  const cards = (record: SessionTranscript) => buildTurnToolCalls(record, transcriptEvents(record), trEn);
  expect(cards(live)[0].status).toBe("running");
  const result = { ...call, ...outcome, kind: "tool_result" as const, content: "" };
  const updated = cards({ ...live, events: [...live.events, result] });
  expect(updated).toHaveLength(1);
  expect(updated[0].status).toBe(failed ? "failed" : "done");
  expect(updated).toEqual(cards({ ...turn, events: [{ ...call, ...outcome }] }));
});

describe("TurnTranscriptPanel trace views & token budget integration", () => {
  it("aligns the reference line with the top of a turn at the token limit", async () => {
    getAgentTranscripts.mockResolvedValue([
      makeTranscript("at-limit", "2026-11-28T13:10:00Z", 100, { user_message: "a".repeat(128_000) }),
    ]);
    await act(async () => root.render(<TurnTranscriptPanel source={{ type: "agent", id: "agent-1" }} tr={trEn} isKo={false} />));
    const bars = byTestId("turn-transcript-token-budget")!.querySelector(".aui-token-budget-bars")!;
    const line = bars.querySelector<HTMLElement>(".aui-token-budget-limit-line");
    expect(line).not.toBeNull();
    expect(line!.style.bottom).toBe(bars.querySelector<HTMLElement>(".aui-token-budget-bar")!.style.height);
  });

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
