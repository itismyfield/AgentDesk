// @vitest-environment happy-dom

import { act } from "react";
import { createRoot } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { getDispatchedSessions } from "../../api/agentActivity";
import type { Agent, DispatchedSession } from "../../types";
import { buildHomeActiveWorkModel, HomeActiveWorkCard } from "./HomeActivityCards";
import HomePageView from "./HomePageView";
import { cleanupStaleIdleSession, loadHomeCampaigns, loadHomeHealth, reconcileStaleSessionTurn, stopAgentTurn } from "./useHomeData";

const setSessionsMock = vi.fn();
let mockSessions: DispatchedSession[] = [];
let mockWorkspaceAgents: Agent[] = [];
const usePolledMock = vi.hoisted(() => vi.fn((_load?: unknown) => ({ data: null as unknown, failed: false, at: 1 })));

vi.mock("../../api/agentActivity", () => ({
  getDispatchedSessions: vi.fn(async () => mockSessions),
}));
vi.mock("../../contexts/WorkspaceContext", () => ({
  useWorkspaceAgents: () => mockWorkspaceAgents,
  useWorkspace: () => ({
    sessions: mockSessions,
    setSessions: setSessionsMock,
    sessionsFailed: false,
    refreshAgents: vi.fn(),
  }),
}));
vi.mock("./useHomeData", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./useHomeData")>();
  return {
    ...actual,
    usePolled: (load: unknown) => usePolledMock(load),
    useAgentTurns: () => new Map(),
    cleanupStaleIdleSession: vi.fn(async () => ({ disconnected: true })),
    reconcileStaleSessionTurn: vi.fn(async () => ({ ok: true, reconciled: false, reason: "still live" })),
    stopAgentTurn: vi.fn(async () => ({ ok: true, session_key: "s1" })),
  };
});
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const TEN_DAYS_AGO = new Date(Date.now() - 10 * 86_400_000).toISOString();

describe("HomePageView stale session cleanup", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.clearAllMocks();
    setSessionsMock.mockReset();
    usePolledMock.mockImplementation(() => ({ data: null, failed: false, at: 1 }));
    mockSessions = [];
    mockWorkspaceAgents = [];
    document.body.innerHTML = "";
  });

  it("cleans up a 7+ day idle unlinked session via kill-tmux and refreshes live sessions", async () => {
    const agKey = "antigravity/discord_fb5/MacBook-Pro-14:AgentDesk-antigravity-게임-ag";
    mockSessions = [{
      id: "144925",
      session_key: agKey,
      name: agKey,
      provider: "antigravity",
      status: "idle",
      linked_agent_id: null,
      last_seen_at: TEN_DAYS_AGO,
      connected_at: null,
    } as unknown as DispatchedSession];

    const container = document.createElement("div");
    const root = createRoot(container);
    await act(async () => {
      root.render(
        <MemoryRouter>
          <HomePageView isKo isMobileViewport={false} agents={[]} onOpenAgent={vi.fn()} />
        </MemoryRouter>,
      );
    });

    const btn = Array.from(container.querySelectorAll("button")).find((el) => el.textContent?.trim() === "정리");
    expect(btn).toBeTruthy();
    await act(async () => { btn!.click(); });

    expect(cleanupStaleIdleSession).toHaveBeenCalledWith(agKey);
    expect(reconcileStaleSessionTurn).not.toHaveBeenCalled();
    expect(getDispatchedSessions).toHaveBeenCalledWith("live", { suppressErrorToast: true, maxRetries: 0, shareInflight: false });
    await act(async () => root.unmount());
  });

  it("keeps the alert visible when reconcileStaleSessionTurn reports reconciled=false", async () => {
    const busyKey = "claude/discord_c2/MacBook-Pro-14:AgentDesk-claude-lane-1";
    mockSessions = [{
      id: "99",
      session_key: busyKey,
      name: busyKey,
      provider: "claude",
      status: "turn_active",
      linked_agent_id: null,
      last_seen_at: TEN_DAYS_AGO,
      connected_at: null,
    } as unknown as DispatchedSession];

    const container = document.createElement("div");
    const root = createRoot(container);
    await act(async () => {
      root.render(
        <MemoryRouter>
          <HomePageView isKo isMobileViewport={false} agents={[]} onOpenAgent={vi.fn()} />
        </MemoryRouter>,
      );
    });

    const btn = Array.from(container.querySelectorAll("button")).find((el) => el.textContent?.trim() === "정리");
    await act(async () => { btn!.click(); });

    expect(reconcileStaleSessionTurn).toHaveBeenCalledWith(busyKey);
    expect(container.querySelector('[data-testid="home-triage-stale-session"]')).toBeTruthy();
    await act(async () => root.unmount());
  });

  describe("after a stalled turn is reconciled", () => {
    const row = (over: Partial<Record<keyof DispatchedSession, unknown>> = {}) => ({
      id: "99", session_key: "claude/x/mac:lane", name: "lane", provider: "claude", status: "turn_active",
      linked_agent_id: null, last_seen_at: TEN_DAYS_AGO, connected_at: null, ...over,
    }) as unknown as DispatchedSession;
    const ONE_DAY_AGO = new Date(Date.now() - 86_400_000).toISOString();

    it.each([
      ["hides the row that was reconciled", {}, 0],
      ["warns about the same session left idle for 7+ days", { refetched: row({ status: "idle" }) }, 1],
      ["warns about a new stalled session with the same key", { refetched: row({ id: "100" }) }, 1],
      ["keeps a signal that arrived before the response", { during: row({ last_seen_at: ONE_DAY_AGO }) }, 1],
    ] as Array<[string, { refetched?: DispatchedSession; during?: DispatchedSession }, number]>)("%s", async (_name, { refetched, during }, alerts) => {
      mockSessions = [row()];
      setSessionsMock.mockImplementation((next) => { mockSessions = typeof next === "function" ? next(mockSessions) : next; });
      vi.mocked(reconcileStaleSessionTurn).mockImplementationOnce(async () => {
        if (during) mockSessions = [during];
        return { ok: true, reconciled: true };
      });
      vi.mocked(getDispatchedSessions).mockImplementationOnce(() => refetched ? Promise.resolve([refetched]) : new Promise(() => {}));
      const container = document.createElement("div");
      const root = createRoot(container);
      const page = () => (
        <MemoryRouter>
          <HomePageView isKo isMobileViewport={false} agents={[]} onOpenAgent={() => undefined} />
        </MemoryRouter>
      );
      const stale = () => container.querySelectorAll('[data-testid="home-triage-stale-session"]').length;
      await act(async () => root.render(page()));
      expect(stale()).toBe(1);
      await act(async () => [...container.querySelectorAll("button")].find((el) => el.textContent?.trim() === "정리")!.click());
      await act(async () => root.render(page()));
      expect(stale()).toBe(alerts);
      await act(async () => root.unmount());
    });
  });

  it("rereads sessions with a new request while an earlier cleanup's reread is still in flight", async () => {
    const actual = await vi.importActual<typeof import("../../api/agentActivity")>("../../api/agentActivity");
    vi.mocked(getDispatchedSessions).mockImplementationOnce(actual.getDispatchedSessions).mockImplementationOnce(actual.getDispatchedSessions);
    vi.mocked(reconcileStaleSessionTurn).mockResolvedValueOnce({ ok: true, reconciled: true }).mockResolvedValueOnce({ ok: true, reconciled: true });
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(() => new Promise(() => {}));
    mockSessions = ["1", "2"].map((id) => ({
      id, session_key: `claude/x/mac:lane-${id}`, name: `lane-${id}`, provider: "claude", status: "turn_active",
      linked_agent_id: null, last_seen_at: TEN_DAYS_AGO, connected_at: null,
    }) as unknown as DispatchedSession);
    const container = document.createElement("div");
    const root = createRoot(container);
    await act(async () => root.render(
      <MemoryRouter>
        <HomePageView isKo isMobileViewport={false} agents={[]} onOpenAgent={() => undefined} />
      </MemoryRouter>,
    ));
    const rereads = () => fetchSpy.mock.calls.filter(([url]) => String(url).endsWith("/api/dispatched-sessions?view=live")).length;
    const cleanups = [...container.querySelectorAll("button")].filter((el) => el.textContent?.trim() === "정리");
    expect(cleanups).toHaveLength(2);
    await act(async () => cleanups[0].click());
    expect(rereads()).toBe(1);
    await act(async () => cleanups[1].click());
    expect(rereads()).toBe(2);
    await act(async () => root.unmount());
    fetchSpy.mockRestore();
  });

  it("renders a single working agent monitor in 1-col grid and confirms turn stop via AlertDialog", async () => {
    const confirmSpy = vi.fn(() => true);
    Object.defineProperty(window, "confirm", { value: confirmSpy, configurable: true, writable: true });
    const workingAgent = {
      id: "ada",
      name: "Ada",
      name_ko: "아다",
      status: "working",
      session_info: "검증 실행 중",
      cli_provider: "codex",
    } as Agent;

    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    await act(async () => {
      root.render(
        <MemoryRouter>
          <HomePageView isKo isMobileViewport={false} agents={[workingAgent]} onOpenAgent={vi.fn()} />
        </MemoryRouter>,
      );
    });

    const monitorItem = container.querySelector('[data-testid="home-agent-monitor-ada"]');
    expect(monitorItem).toBeTruthy();
    expect(monitorItem?.parentElement?.className).toContain("grid-cols-1");
    expect(monitorItem?.parentElement?.className).not.toContain("sm:grid-cols-2");

    const cancelBtn = Array.from(container.querySelectorAll("button")).find((el) => el.textContent?.trim() === "중단");
    expect(cancelBtn).toBeTruthy();
    await act(async () => { cancelBtn!.click(); });

    expect(confirmSpy).not.toHaveBeenCalled();
    expect(stopAgentTurn).not.toHaveBeenCalled();

    const confirmBtn = Array.from(document.querySelectorAll("button")).find((el) => el.textContent?.trim() === "턴 중단");
    expect(confirmBtn).toBeTruthy();
    await act(async () => { confirmBtn!.click(); });

    expect(stopAgentTurn).toHaveBeenCalledWith("ada");
    await act(async () => root.unmount());
  });

  it("hides duplicate HomeSystemCard on mobile when health is degraded and other system rows are healthy, while rendering both on desktop", async () => {
    let queueDepth = 0;
    usePolledMock.mockImplementation((load: unknown) => {
      if (load === loadHomeHealth) {
        return {
          data: {
            status: "degraded",
            degraded_reasons: ["turn_presence_unknown:claude:123:none:1:60"],
            providers: [{ name: "claude", connected: true }],
            queue_depth: queueDepth,
          },
          failed: false,
          at: 1,
        };
      }
      if (load === loadHomeCampaigns) {
        return {
          data: {
            legacy: [],
            summaries: [],
            documents: [],
            detailFailed: 0,
            detailsCut: 0,
          },
          failed: false,
          at: 1,
        };
      }
      return { data: null, failed: false, at: 1 };
    });

    const container = document.createElement("div");
    const root = createRoot(container);
    await act(async () => {
      root.render(
        <MemoryRouter>
          <HomePageView isKo isMobileViewport={true} agents={[]} onOpenAgent={vi.fn()} />
        </MemoryRouter>,
      );
    });

    expect(container.querySelector('[data-testid="home-triage-health"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="home-system"]')).toBeNull();

    queueDepth = 4;
    await act(async () => {
      root.render(
        <MemoryRouter>
          <HomePageView isKo isMobileViewport={true} agents={[]} onOpenAgent={vi.fn()} />
        </MemoryRouter>,
      );
    });
    expect(container.querySelector('[data-testid="home-triage-health"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="home-system"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="home-system-reasons-toggle"]')).toBeNull();

    queueDepth = 0;
    await act(async () => {
      root.render(
        <MemoryRouter>
          <HomePageView isKo isMobileViewport={false} agents={[]} onOpenAgent={vi.fn()} />
        </MemoryRouter>,
      );
    });
    expect(container.querySelector('[data-testid="home-triage-health"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="home-system"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="home-system-reasons-toggle"]')).toBeTruthy();

    await act(async () => root.unmount());
  });

  it("hides AgentIssueStack and RunTransit when no active work exists", async () => {
    vi.useFakeTimers();
    const container = document.createElement("div");
    const root = createRoot(container);

    const ada = { id: "ada", name: "Ada", name_ko: "아다", status: "working" } as Agent;
    mockWorkspaceAgents = [ada];

    await act(async () => {
      root.render(
        <MemoryRouter>
          <HomePageView isKo={false} isMobileViewport={false} agents={[ada]} onOpenAgent={vi.fn()} />
        </MemoryRouter>,
      );
    });
    expect(container.querySelector('[data-testid="home-active-work"]')).toBeNull();
    expect(container.querySelector('[data-testid="home-issue-stack"]')).toBeNull();
    expect(container.querySelector('[data-testid="home-run-transit"]')).toBeNull();
    await act(async () => root.unmount());
  });

  it("caps the issue stack at twelve and sends the first running digest node to transit", () => {
    const running_nodes = Array.from({ length: 13 }, (_, i) => ({
      id: String(13 - i), title: "Task " + i, stage: "review", assignee: "ada",
      issue_url: "https://github.com/o/r/issues/" + (6082 + i),
    }));
    const work = buildHomeActiveWorkModel({
      campaigns: {
        summaries: [], documents: [], detailFailed: 0, detailsCut: 0,
        legacy: [{
          id: "wave", title: "Release wave", status: "active", updated_at: "2026-12-03T00:00:00Z", auto_queue: false,
          node_total: 13, node_counts: { pending: 0, running: 13, blocked: 0, completed: 0, failed: 0, skipped: 0 },
          pending_approvals: [], running_nodes, running_ledger: { "13": { phase: "review", attempts: 2 } },
        }],
      },
      tr: (ko) => ko, isKo: true,
    });
    expect(work.issues).toHaveLength(12);
    expect(work.issues.at(-1)).toMatchObject({ title: "Task 11", owner: { id: "ada" } });
    expect(work.transit).toMatchObject({ title: "Task 0", progress: 3 / 8, from: { code: "#6082" }, agent: { id: "ada" } });
  });

  it("uses Campaign task defaultAgent for campaign transit", async () => {
    const host = document.createElement("div");
    const hostRoot = createRoot(host);
    await act(async () => {
      hostRoot.render(
        <MemoryRouter>
          <HomeActiveWorkCard
            campaigns={{
              summaries: [],
              documents: [],
              detailFailed: 0,
              detailsCut: 0,
              legacy: [
                {
                  id: "camp-1",
                  title: "Release wave",
                  status: "active",
                  updated_at: "2026-12-03T00:00:00Z",
                  auto_queue: false,
                  node_total: 1,
                  node_counts: { pending: 0, running: 1, blocked: 0, completed: 0, failed: 0, skipped: 0 },
                  pending_approvals: [],
                  running_nodes: [{ id: "i6082", title: "Fix transit", stage: "build", assignee: null, issue_url: null }],
                },
              ],
            }}
            agents={[]}
            tr={(ko) => ko}
          />
        </MemoryRouter>,
      );
    });
    const campaignText = host.querySelector('[data-testid="home-run-transit"]')?.textContent ?? "";
    const stackText = host.querySelector('[data-testid="home-issue-stack"]')?.textContent ?? "";
    expect(stackText).toContain("Fix transit");
    expect(stackText).toContain("build");
    expect(campaignText).toContain("#6082");
    expect(campaignText).toContain("Fix transit");
    expect(campaignText).toContain("build");
    expect(campaignText).toContain("캠페인 작업");
    await act(async () => hostRoot.unmount());
  });
});
