// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionTranscript } from "../../api";
import { buildFlameHierarchy } from "../../kit/pro/agent-flame-graph";
import { computeCallPhases } from "../../kit/pro/tool-calls-network";
import { transcriptEvents } from "./TurnTranscriptModel";
import TurnTranscriptPanel from "./TurnTranscriptPanel";
import {
  EST_TURN_TOKEN_BUDGET_LIMIT,
  MAX_TOKEN_BUDGET_TURNS,
  buildTurnFlameRoot,
  buildTurnNetworkTrace,
  buildTurnTokenBudget,
  estimateTranscriptTokens,
  parsePayloadOrRaw,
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

  it("pairs tool_use/tool_result, preserves proportional duration_ms sum, phases, and JSON/raw payloads", () => {
    expect(parsePayloadOrRaw('{"cmd":"cargo test"}')).toEqual({ cmd: "cargo test" });
    expect(parsePayloadOrRaw("plain shell command")).toBe("plain shell command");
    expect(parsePayloadOrRaw("   ")).toBeUndefined();

    const turn = makeTranscript("turn-net", "2026-11-28T11:00:00Z", 95_000, {
      user_message: "Check build and deploy",
      events: [
        {
          kind: "thinking",
          tool_name: null,
          summary: null,
          content: "Planning verification steps",
          status: null,
          is_error: false,
        },
        {
          kind: "tool_use",
          tool_name: "Bash",
          summary: "cargo check",
          content: '{"command":"cargo check","cwd":"/workspace"}',
          status: "done",
          is_error: false,
        },
        {
          kind: "tool_result",
          tool_name: "Bash",
          summary: null,
          content: '{"exitCode":0,"stdout":"Finished dev profile"}',
          status: "done",
          is_error: false,
        },
        {
          kind: "tool_use",
          tool_name: "Deploy",
          summary: "rollout prod",
          content: "deploy --env prod",
          status: "done",
          is_error: false,
        },
        {
          kind: "tool_result",
          tool_name: "Deploy",
          summary: null,
          content: "permission denied: missing token",
          status: "error",
          is_error: true,
        },
        {
          kind: "task",
          tool_name: "notifier",
          summary: "notify channel",
          content: "posted summary",
          status: "done",
          is_error: false,
        },
        {
          kind: "error",
          tool_name: null,
          summary: null,
          content: "turn aborted after deploy failure",
          status: "failed",
          is_error: true,
        },
      ],
    });

    const events = transcriptEvents(turn);
    const trace = buildTurnNetworkTrace(turn, events, trEn);

    expect(trace.durationMs).toBe(95_000);
    expect(trace.calls).toHaveLength(5);

    const sumMs = trace.calls.reduce(
      (acc, call) => acc + ((call.end ?? call.start) - call.start),
      0,
    );
    expect(sumMs).toBe(95_000);
    expect(trace.calls[0]!.start).toBe(0);
    expect(trace.calls[trace.calls.length - 1]!.end).toBe(95_000);

    for (const call of trace.calls) {
      const timing = computeCallPhases(call, trace.durationMs);
      expect(timing.queued + timing.waiting + timing.exec).toBe(timing.total);
      expect(timing.exec).toBeGreaterThan(0);
    }

    const bashCall = trace.calls[1]!;
    expect(bashCall.kind).toBe("tool");
    expect(bashCall.status).toBe("done");
    expect(bashCall.request).toEqual({ command: "cargo check", cwd: "/workspace" });
    expect(bashCall.response).toEqual({
      exitCode: 0,
      stdout: "Finished dev profile",
    });
    expect(bashCall.error).toBeUndefined();

    const deployCall = trace.calls[2]!;
    expect(deployCall.kind).toBe("tool");
    expect(deployCall.status).toBe("failed");
    expect(deployCall.request).toBe("deploy --env prod");
    expect(deployCall.error).toBe("permission denied: missing token");
  });

  it("builds FlameNode hierarchy with 0..durationMs root, llm/tool spans, failed status, and leaf token rollup", () => {
    const turn = makeTranscript("turn-flame", "2026-11-28T12:00:00Z", 60_000, {
      provider: "codex",
      events: [
        {
          kind: "thinking",
          tool_name: null,
          summary: null,
          content: "t".repeat(120),
          status: null,
          is_error: false,
        },
        {
          kind: "tool_use",
          tool_name: "Read",
          summary: null,
          content: "r".repeat(40),
          status: "done",
          is_error: false,
        },
        {
          kind: "tool_result",
          tool_name: "Read",
          summary: null,
          content: "o".repeat(200),
          status: "done",
          is_error: false,
        },
        {
          kind: "tool_use",
          tool_name: "Bash",
          summary: null,
          content: "b".repeat(32),
          status: "error",
          is_error: true,
        },
        {
          kind: "tool_result",
          tool_name: "Bash",
          summary: null,
          content: "exit status 1",
          status: "error",
          is_error: true,
        },
      ],
    });

    const events = transcriptEvents(turn);
    const { root: flameRoot, durationMs } = buildTurnFlameRoot(
      turn,
      events,
      false,
      trEn,
    );

    expect(durationMs).toBe(60_000);
    expect(flameRoot.kind).toBe("agent");
    expect(flameRoot.start).toBe(0);
    expect(flameRoot.end).toBe(60_000);
    expect(flameRoot.tokens).toBe(0);
    expect(flameRoot.children).toHaveLength(3);

    expect(flameRoot.children![0]!.kind).toBe("llm");
    expect(flameRoot.children![0]!.tokens).toBe(30); // 120 / 4

    expect(flameRoot.children![1]!.kind).toBe("tool");
    expect(flameRoot.children![1]!.status).toBe("done");
    expect(flameRoot.children![1]!.tokens).toBe(60); // (40 + 200) / 4

    expect(flameRoot.children![2]!.kind).toBe("tool");
    expect(flameRoot.children![2]!.status).toBe("failed");
    expect(flameRoot.children![2]!.error).toBe("exit status 1");

    const hierarchy = buildFlameHierarchy(flameRoot, durationMs);
    const rootSpan = hierarchy.byId.get(flameRoot.id)!;
    const expectedLeafSum = flameRoot.children!.reduce(
      (sum, child) => sum + (child.tokens ?? 0),
      0,
    );
    expect(rootSpan.totalTokens).toBe(expectedLeafSum);
  });
});

describe("TurnTranscriptPanel trace views & token budget integration", () => {
  it("switches across timing/calls/network/flame views, inspects payloads/errors, zooms flame spans, and supports ko/en + 44px tabs", async () => {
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

    // 1. TokenBudget renders with honest "est." label and 32k reference limit
    const budgetEl = byTestId("turn-transcript-token-budget")!;
    expect(budgetEl).not.toBeNull();
    expect(budgetEl.textContent).toContain("Per-turn est. token budget");
    expect(budgetEl.textContent).toContain("est. avg / turn");
    expect(budgetEl.textContent).toContain("Ref. limit 32k");

    // 2. All 4 trace tabs exist and guarantee >= 44px touch height via min-h-[44px]
    const tabModes = ["timing", "calls", "network", "flame"] as const;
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

    // 3. Switch to "calls" view
    await act(async () => {
      byTestId("turn-transcript-trace-tab-calls")!.click();
    });
    expect(byTestId("turn-transcript-tool-calls")).not.toBeNull();
    expect(byTestId("turn-transcript-timing")).toBeNull();
    expectPanelOf("calls");
    expect(panel.contains(byTestId("turn-transcript-tool-calls"))).toBe(true);

    // 4. Switch to "network" view and inspect JSON request, response, and error payloads
    await act(async () => {
      byTestId("turn-transcript-trace-tab-network")!.click();
    });
    const networkEl = byTestId("turn-transcript-network")!;
    expect(networkEl).not.toBeNull();
    const rowBtns = [
      ...networkEl.querySelectorAll<HTMLButtonElement>(".aui-tool-calls-network-row-btn"),
    ];
    expect(rowBtns).toHaveLength(3); // Thinking, Read, Bash

    // Open Read call inspector -> formatted JSON request & response text
    await act(async () => {
      rowBtns[1]!.click();
    });
    const inspector = networkEl.querySelector<HTMLElement>(
      ".aui-tool-calls-network-inspector",
    )!;
    expect(inspector).not.toBeNull();
    expect(inspector.textContent).toContain('"path": "src/server.ts"');

    const inspectorTabs = [
      ...inspector.querySelectorAll<HTMLButtonElement>('[role="tab"]'),
    ];
    await act(async () => {
      inspectorTabs[1]!.click(); // Response tab
    });
    expect(inspector.textContent).toContain("export const port = 8791;");

    // Open failed Bash call -> raw string request & error alert in Error tab
    await act(async () => {
      rowBtns[2]!.click();
    });
    await act(async () => {
      const nextTabs = [
        ...networkEl.querySelectorAll<HTMLButtonElement>(
          '.aui-tool-calls-network-inspector [role="tab"]',
        ),
      ];
      nextTabs[0]!.click(); // Request tab
    });
    expect(networkEl.textContent).toContain("npm test -- --bail");

    await act(async () => {
      const nextTabs = [
        ...networkEl.querySelectorAll<HTMLButtonElement>(
          '.aui-tool-calls-network-inspector [role="tab"]',
        ),
      ];
      nextTabs[2]!.click(); // Error & phases tab
    });
    expect(
      networkEl.querySelector('.aui-tool-calls-network-error-box[role="alert"]')
        ?.textContent,
    ).toContain("FAIL src/server.test.ts: timeout exceeded");

    // 5. Switch to "flame" view -> toggle metric to Est. tokens and zoom into a child span
    await act(async () => {
      byTestId("turn-transcript-trace-tab-flame")!.click();
    });
    const flameEl = byTestId("turn-transcript-flame")!;
    expect(flameEl).not.toBeNull();

    const metricRadios = [
      ...flameEl.querySelectorAll<HTMLButtonElement>('[role="radio"]'),
    ];
    expect(metricRadios.map((r) => r.textContent)).toEqual([
      "Time",
      "Est. tokens",
      "Cost",
    ]);
    await act(async () => {
      metricRadios[1]!.click(); // Est. tokens
    });
    expect(metricRadios[1]!.getAttribute("aria-checked")).toBe("true");

    const childSpanBar = flameEl.querySelector<HTMLElement>(
      '[data-flame-span="turn-rich-flame-2"]',
    )!;
    expect(childSpanBar).not.toBeNull();
    await act(async () => {
      childSpanBar.click();
    });
    const crumbs = flameEl.querySelector(".aui-agent-flame-graph-crumbs");
    expect(crumbs?.textContent).toContain("Read");

    // 6. Verify Korean localization across tabs, TokenBudget, and FlameGraph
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
    expect(byTestId("turn-transcript-trace-tab-network")?.textContent).toContain(
      "네트워크 워터폴",
    );
    expect(byTestId("turn-transcript-flame")?.textContent).toContain(
      "에이전트 플레임 그래프 (추정 토큰)",
    );
    expect(byTestId("turn-transcript-steps")).toBeNull();

    expect(
      resolveTranscriptCallStatus(
        { kind: "tool_use", tool_name: "Bash", summary: null, content: "ls", status: "running", is_error: false },
        { kind: "tool_result", tool_name: "Bash", summary: null, content: "ok", status: "success", is_error: false },
      ),
    ).toBe("done");
  });
});
