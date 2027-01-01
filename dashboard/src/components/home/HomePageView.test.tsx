// @vitest-environment happy-dom

import { act, Suspense, useState } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import CommandPalette from "../CommandPalette";
import { createRoot } from "react-dom/client";
import { MemoryRouter, useLocation, useNavigate } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { getOnboardingConnectionStatus } from "../../api/settingsRuntime";
import { DEFAULT_SETTINGS, type Agent, type DispatchedSession } from "../../types";
import AppShellRoutes from "../../app/AppShellRoutes";
import { SettingsProvider } from "../../contexts/SettingsContext";
import { ToastProvider } from "../common/overlay/ToastProvider";
import * as wizardActions from "../onboarding/OnboardingWizardActions";
import { clearOnboardingDraft, onboardingDismissed } from "../onboardingDraft";
import { HomeVisitBoundary } from "../../contexts/HomeVisit";
import { SESSION_KEY, useDeviceSession } from "../common/personalData";
import HomePageView from "./HomePageView";
import type { HomeHealth } from "./homeModel";
import { loadHomeHealth, loadHomeRoutines, loadHomeUsage, stopAgentTurn } from "./useHomeData";

let mockSessions: DispatchedSession[] = [];
let mockWorkspaceAgents: Agent[] = [];
let mockAgentsRetry: (() => void) | null = null;
const useLiveReadMock = vi.hoisted(() => vi.fn((_load?: unknown) => ({ data: null as unknown, failed: false, at: 1 })));

vi.mock("../../contexts/WorkspaceContext", () => ({
  useWorkspaceAgents: () => mockWorkspaceAgents,
  useWorkspaceAgentsRetry: () => mockAgentsRetry,
  useWorkspace: () => ({
    agents: mockWorkspaceAgents,
    agentsFailed: false,
    sessions: mockSessions,
    setSessions: vi.fn(),
    sessionsFailed: false,
    refreshAgents: vi.fn(),
  }),
}));
vi.mock("../decisions/decisionModel", async (importOriginal) => ({
  ...await importOriginal<typeof import("../decisions/decisionModel")>(),
  useOpenDecisions: () => ({ data: { open_count: 0, decisions: [], next_cursor: null }, isError: false }),
}));
vi.mock("../projects/projectQueries", async (importOriginal) => ({
  ...await importOriginal<typeof import("../projects/projectQueries")>(),
  useProjects: () => ({ data: [], isError: false }),
  useWaitingItems: () => ({ items: [], state: "ok" }),
}));
vi.mock("./useHomeData", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./useHomeData")>();
  return {
    ...actual,
    useStartCardVisit: () => true,
    useLiveRead: (load: unknown) => useLiveReadMock(load),
    useAgentTurns: () => new Map(),
    stopAgentTurn: vi.fn(async () => ({ ok: true, session_key: "s1" })),
  };
});
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const TEN_DAYS_AGO = new Date(Date.now() - 10 * 86_400_000).toISOString();
const noBots = { status: "unhealthy", db: true, providers: [], degraded_reasons: ["no_providers_registered"], queue_depth: 0 };
const freshSetup = { completed: false, setup_mode: "fresh", resume_state: "none" };
const mockWizard = () => vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
  if (String(url).endsWith("/complete")) return Response.json({ ok: true, checklist: [] });
  if (String(url).endsWith("/startup/latest")) return Response.json({ artifact: { checks: [] } });
  if (String(url).endsWith("/memory")) {
    return Response.json({ connected: false, error: null, first_message: init?.method === "POST" ? "설치해 줘" : null });
  }
  return Response.json(String(url).endsWith("/status") ? freshSetup : { draft: null });
});

const dialog = () => document.querySelector('[role="dialog"][aria-label="초기 설정"]');
const setupAction = (by: string) => act(async () => {
  if (by === "Escape") window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
  else [...dialog()!.querySelectorAll("button")].find((button) => button.textContent === by)!.click();
});

function setupHome() {
  const container = document.createElement("div");
  const root = createRoot(container);
  const fetchSpy = mockWizard();
  const show = (completed: boolean, failed = false) => act(async () => {
    useLiveReadMock.mockImplementation((load) => ({
      data: load === getOnboardingConnectionStatus ? { ...freshSetup, completed } : null,
      failed: load === getOnboardingConnectionStatus && failed, at: 1,
    }));
    root.render(<MemoryRouter><HomePageView isKo agents={[]} onOpenAgent={vi.fn()} /></MemoryRouter>);
  });
  const dispose = async () => {
    await act(async () => root.unmount());
    fetchSpy.mockRestore();
    clearOnboardingDraft();
  };
  return { container, show, dispose };
}

describe("HomePageView", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.clearAllMocks();
    useLiveReadMock.mockImplementation(() => ({ data: null, failed: false, at: 1 }));
    mockSessions = [];
    mockWorkspaceAgents = [];
    mockAgentsRetry = null;
    document.body.innerHTML = "";
  });

  it("opens unfinished setup, remembers closing an empty draft and resumes from home", async () => {
    const container = document.createElement("div");
    document.body.append(container);
    const root = createRoot(container);
    const resume = () => [...container.querySelectorAll("button")].find((button) => button.textContent === "이어서 하기");
    const render = (key: string) => act(async () => {
      root.render(<MemoryRouter key={key}><HomePageView isKo agents={[]} onOpenAgent={vi.fn()} /></MemoryRouter>);
    });
    const fetchSpy = mockWizard();
    let reading = true;
    useLiveReadMock.mockImplementation((load) => ({
      data: load === loadHomeHealth ? noBots : load === getOnboardingConnectionStatus && !reading ? freshSetup : null,
      failed: false, at: 1,
    }));
    try {
      await render("first");
      expect(dialog()).toBeNull();
      expect(container.textContent).not.toContain("서버가 장애 상태예요");
      reading = false;
      await render("first");
      await act(vi.dynamicImportSettled);
      expect(dialog()?.textContent).toContain("config/agentdesk.yaml");
      await setupAction("닫기");
      expect(dialog()).toBeNull();
      await render("reloaded");
      expect(dialog()).toBeNull();
      expect(container.textContent).toContain("처음 설정이 남았어요");
      expect(container.textContent).not.toMatch(/장애|모두 정상|오류 · 연결된 봇 없음/);
      await act(async () => resume()!.click());
      expect(dialog()?.textContent).toContain("Discord 봇 연결");
      await setupAction("Escape");
      expect(dialog()).toBeNull();
      expect(resume()).toBeTruthy();
    } finally {
      await act(async () => root.unmount());
      fetchSpy.mockRestore();
      clearOnboardingDraft();
    }
  });

  it("keeps the open wizard and unsaved input across failed and completed status reads", async () => {
    const { container, show, dispose } = setupHome();
    const token = () => dialog()?.querySelector<HTMLInputElement>('input[type="password"]');
    try {
      await show(false);
      await act(vi.dynamicImportSettled);
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(token(), "unsaved");
        token()!.dispatchEvent(new Event("input", { bubbles: true }));
      });
      expect(token()?.value).toBe("unsaved");
      await show(false, true);
      expect.soft(token()?.value).toBe("unsaved");
      await show(true);
      expect(token()?.value).toBe("unsaved");
      await setupAction("Escape");
      expect(dialog()).toBeNull();
      expect(container.textContent).not.toContain("이어서 하기");
      expect(onboardingDismissed()).toBe(false);
    } finally {
      await dispose();
    }
  });

  it.each([
    { by: "닫기", completed: false },
    { by: "Escape", completed: false },
    { by: "대시보드로 돌아가기", completed: true },
  ])("keeps the install request until $by, then refreshes home (completed=$completed)", async ({ by, completed }) => {
    const { show, dispose } = setupHome();
    const reload = vi.spyOn(window.location, "reload").mockImplementation(() => {});
    const useActions = wizardActions.useOnboardingWizardActions;
    let submit!: () => Promise<void>;
    const actions = vi.spyOn(wizardActions, "useOnboardingWizardActions").mockImplementation((args) => {
      const result = useActions({ ...args, completionReady: true });
      submit = result.handleComplete;
      return result;
    });
    try {
      await show(false);
      await act(vi.dynamicImportSettled);
      await act(() => submit());
      expect(dialog()?.textContent).toContain("대시보드로 돌아가기");
      await setupAction("에이전트에게 보낼 설치 요청 준비");
      expect(dialog()?.textContent).toContain("설치해 줘");
      await show(completed);
      expect(dialog()?.textContent).toContain("설치해 줘");
      expect(reload).not.toHaveBeenCalled();
      await setupAction(by);
      expect(dialog()).toBeNull();
      expect.soft(onboardingDismissed()).toBe(false);
      expect(reload).toHaveBeenCalledTimes(1);
    } finally {
      actions.mockRestore();
      reload.mockRestore();
      await dispose();
    }
  });

  it("keeps outage warnings on failed status reads, after setup and during unrelated failures", async () => {
    const container = document.createElement("div");
    const root = createRoot(container);
    const fetchSpy = mockWizard();
    const show = async (completed: boolean, failed: boolean, health: HomeHealth) => {
      useLiveReadMock.mockImplementation((load) => ({
        data: load === loadHomeHealth ? health : load === getOnboardingConnectionStatus ? { completed } : null,
        failed: load === getOnboardingConnectionStatus && failed, at: 1,
      }));
      await act(async () => root.render(<MemoryRouter><HomePageView isKo agents={[]} onOpenAgent={vi.fn()} /></MemoryRouter>));
      expect(container.textContent).toContain("서버가 장애 상태예요");
      expect(container.querySelector('[data-testid="home-system-server"]')?.textContent).toContain("장애");
    };
    try {
      await show(false, true, noBots);
      expect(document.querySelector('[role="dialog"]')).toBeNull();
      expect(container.textContent).not.toContain("이어서 하기");
      await show(true, false, noBots);
      expect(document.querySelector('[role="dialog"]')).toBeNull();
      expect(container.textContent).not.toContain("이어서 하기");
      await show(true, false, {
        ...noBots, degraded_reasons: [],
        providers: [{ name: "claude", connected: false, active_turns: 0, queue_depth: 0, sessions: 0, restart_pending: false, last_turn_at: null }],
      });
      expect(container.textContent).toContain("Discord 봇 연결 끊김");
      await show(false, false, { ...noBots, db: false, degraded_reasons: [...noBots.degraded_reasons, "db_unavailable"] });
    } finally {
      await act(async () => root.unmount());
      fetchSpy.mockRestore();
    }
  });

  it.each([
    ["매일 아침", "루틴 만들기", "/routines?start=daily", "routine", false],
    ["다른 컴퓨터", "컴퓨터 연결", "/settings?category=system&start=machine", "machine", false],
    ["답변이 안 와", "대화 진단", "/agents/diagnosis", "diagnosis", false],
    ["매일 아침", "루틴 만들기", "/routines?start=daily", "routine", true],
    ["다른 컴퓨터", "컴퓨터 연결", "/settings?category=system&start=machine", "machine", true],
  ] as const)("opens %s only after selection (%s, %s, %s, denied=%s)", async (phrase, label, path, kind, denied) => {
    const container = document.createElement("div");
    document.body.append(container);
    const root = createRoot(container);
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const currentRoute = () => container.querySelector('[data-testid="current-route"]')?.textContent;
    const destination = { routine: "/routines", machine: "/settings?category=system", diagnosis: "/agents/diagnosis" }[kind];
    const machineNotice = () => container.querySelector(`[aria-label="컴퓨터 추가 안내"] [role="${denied ? "alert" : "status"}"]`)
      ?.textContent?.includes(denied ? "연결 안내를 볼 권한이 없어요." : "허브에서 공유 PostgreSQL과 클러스터를 켠 뒤 다시 열어 주세요.");
    const reads: string[] = [];
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
      const address = String(url);
      reads.push(address);
      if (init?.method && init.method !== "GET") throw new Error("Unexpected mutation");
      if (address.endsWith("/api/routines")) return Response.json(denied ? { error: "forbidden" } : { routines: [] }, { status: denied ? 403 : 200 });
      if (address.endsWith("/api/cluster/nodes")) return Response.json({ cluster: { enabled: false }, nodes: [] });
      if (address.endsWith("/api/cluster/join-instructions")) return Response.json(denied ? { error: "forbidden" } : { status: "cluster_disabled" }, { status: denied ? 403 : 200 });
      if (address.startsWith("/api/transcripts?")) {
        return Response.json({ results: [{
          agent_id: "two", agent_name: "둘", channel_id: null, turn_id: "found", created_at: "2026-12-30T03:00:00Z",
          sentence: "하나 예약했어요", match_start: 0, match_length: 2, open_before: "cursor", discord_url: null,
        }], next_before: null, searched_to: "2026-10-01T00:00:00Z" });
      }
      if (address.includes("/transcripts?")) return Response.json({ transcripts: [] });
      return Response.json({}, { status: 403 });
    });
    const settings = { ...DEFAULT_SETTINGS, language: "ko" as const };
    if (kind === "diagnosis") mockWorkspaceAgents = [
      { id: "one", name: "One", name_ko: "하나" } as Agent,
      { id: "two", name: "Two", name_ko: "둘" } as Agent,
    ];
    function Harness({ initialPalette = true }: { initialPalette?: boolean }) {
      const go = useNavigate();
      const [palette, setPalette] = useState(initialPalette);
      const location = useLocation();
      const open = (next: string) => { void go(next); };
      return <>
        <output data-testid="current-route">{location.pathname + location.search}</output>
        <Suspense fallback={null}><AppShellRoutes ctx={{
          agents: [], agentsWithDispatched: [], handleSettingsSave: async () => {},
          isKo: true, isMobileViewport: false, navigateToRoute: open, openDefaultAgentInfo: vi.fn(),
          pushNotification: () => "", settings, visibleDispatchedSessions: [],
          wsConnected: false, refreshAgents: vi.fn(),
        }} /></Suspense>
        {palette && <CommandPalette agents={kind === "diagnosis" ? mockWorkspaceAgents : []} sessions={kind === "diagnosis" ? [{ id: "session", name: "fixture session", session_key: "fixture session", status: "idle", provider: "claude" } as DispatchedSession] : []} routines={[]} configEntries={[]} routes={[]} isKo onSelectAgent={vi.fn()} onNavigate={open} onClose={() => setPalette(false)} />}
      </>;
    }
    const until = async (check: () => unknown) => {
      for (let i = 0; i < 80 && !check(); i++) await act(async () => { await new Promise((resolve) => setTimeout(resolve, 5)); });
      expect(check()).toBeTruthy();
    };
    try {
      await act(async () => root.render(<QueryClientProvider client={client}><SettingsProvider initialSettings={settings}><ToastProvider><MemoryRouter><Harness /></MemoryRouter></ToastProvider></SettingsProvider></QueryClientProvider>));
      const homeActions = [...container.querySelectorAll<HTMLAnchorElement>('[data-testid="home-start-actions"] a')];
      const options = () => [...container.querySelectorAll<HTMLElement>('[role="option"]')];
      expect(homeActions).toHaveLength(5);
      for (const action of homeActions) {
        expect(options().some((row) => row.querySelector(".aui-command-menu-name")?.textContent === action.querySelector("strong")?.textContent &&
          row.querySelector(".aui-command-menu-hint")?.textContent === action.querySelector("span")?.textContent)).toBe(true);
      }
      const homeAction = homeActions.find((action) => action.querySelector("strong")?.textContent === label);
      expect(homeAction?.getAttribute("href")).toBe(path);
      const input = container.querySelector<HTMLInputElement>('[role="combobox"]')!;
      const type = (value: string) => act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
      if (kind === "diagnosis") {
        for (const [query, expected] of [["하나", "하나"], ["fixture session", "fixture session"], ["rateLimitWarningPct", "rateLimitWarningPct"]]) {
          await type(query);
          expect(options().some((row) => row.textContent?.includes(expected))).toBe(true);
        }
      }
      const agentReads = () => reads.filter((url) => /\/agents\/[^/]+\/transcripts\?/.test(url));
      if (kind === "diagnosis") {
        await type("하나");
        await until(() => options().some((row) => row.textContent?.includes("예약했어요")));
        expect(options()[0].textContent).toContain("하나");
        expect(options().at(-1)?.textContent).toContain("예약했어요");
        expect(input.getAttribute("aria-activedescendant")).toBe(options()[0].id);
      }
      await type(phrase);
      expect(currentRoute()).toBe("/");
      expect(reads.some((url) => url.endsWith("/cluster/join-instructions"))).toBe(false);
      expect(agentReads()).toEqual([]);
      const action = options().find((row) => row.querySelector(".aui-command-menu-name")?.textContent === label);
      expect(action).toBeTruthy();
      if (kind === "diagnosis") {
        const key = (value: string) => act(async () => input.dispatchEvent(new KeyboardEvent("keydown", { key: value, bubbles: true })));
        for (let step = 0; step < options().length && input.getAttribute("aria-activedescendant") !== action!.id; step++) await key("ArrowDown");
        expect(input.getAttribute("aria-activedescendant")).toBe(action!.id);
        await key("Enter");
      } else {
        await act(async () => action!.click());
      }
      await act(vi.dynamicImportSettled);
      if (kind === "routine") {
        if (denied) {
          await until(() => container.textContent?.includes("루틴을 읽을 권한이 없어요."));
          expect(document.querySelector('input[name="script_ref"]')).toBeNull();
        } else {
          await until(() => document.querySelector('input[name="script_ref"]'));
          expect(document.querySelector<HTMLInputElement>('input[name="script_ref"]')?.value).toBe("");
          await act(async () => [...document.querySelectorAll("button")].find((button) => button.textContent?.trim() === "취소")!.click());
          expect(document.querySelector('input[name="script_ref"]')).toBeNull();
        }
      } else if (kind === "machine") {
        await until(machineNotice);
      } else {
        await until(() => container.querySelector('[data-testid="reply-diagnosis-page"] select'));
        expect(agentReads()).toEqual([]);
        const chooser = container.querySelector<HTMLSelectElement>('[data-testid="reply-diagnosis-page"] select')!;
        await act(async () => { chooser.value = "two"; chooser.dispatchEvent(new Event("change", { bubbles: true })); });
        await until(() => container.textContent?.includes("아직 볼 수 있는 턴 기록이 없어요."));
        expect(agentReads()).toEqual(["/api/agents/two/transcripts?limit=8"]);
      }
      expect(currentRoute()).toBe(destination);
      if (denied) {
        await act(async () => root.render(<QueryClientProvider client={client}><SettingsProvider initialSettings={settings}><ToastProvider><MemoryRouter key="direct" initialEntries={[path]}><Harness initialPalette={false} /></MemoryRouter></ToastProvider></SettingsProvider></QueryClientProvider>));
        await until(kind === "machine" ? machineNotice : () => container.textContent?.includes("루틴을 읽을 권한이 없어요."));
        expect(document.querySelector('input[name="script_ref"]')).toBeNull();
        expect(currentRoute()).toBe(destination);
      }
      expect(fetchSpy.mock.calls.filter(([, init]) => init?.method && init.method !== "GET")).toEqual([]);
    } finally {
      await act(async () => root.unmount());
      client.clear();
      fetchSpy.mockRestore();
    }
  });

  it("leaves an unlinked session that has rested for 10 days out of the home page", async () => {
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
          <HomePageView isKo agents={[]} onOpenAgent={vi.fn()} />
        </MemoryRouter>,
      );
    });

    expect(container.querySelector('[data-testid="home-todo"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="home-triage-stale-session"]')).toBeNull();
    expect(container.textContent).not.toContain("게임-ag");
    await act(async () => root.unmount());
  });

  it("shows what a working agent is doing and confirms before stopping its turn", async () => {
    const confirmSpy = vi.fn(() => true);
    Object.defineProperty(window, "confirm", { value: confirmSpy, configurable: true, writable: true });
    const workingAgent = {
      id: "ada",
      name: "Ada",
      name_ko: "아다",
      status: "working",
      session_info: "받은 요청 원문",
      cli_provider: "codex",
    } as Agent;

    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    await act(async () => {
      root.render(
        <MemoryRouter>
          <HomePageView isKo agents={[workingAgent]} onOpenAgent={vi.fn()} />
        </MemoryRouter>,
      );
    });

    const monitorItem = container.querySelector('[data-testid="home-agent-monitor-ada"]');
    expect(monitorItem).toBeTruthy();
    expect(monitorItem?.textContent).toContain("작업 중");
    expect(container.textContent).not.toContain("받은 요청 원문");

    const cancelBtn = Array.from(container.querySelectorAll("button")).find((el) => el.textContent?.trim() === "중단");
    expect(cancelBtn).toBeTruthy();
    await act(async () => { cancelBtn!.click(); });

    expect(confirmSpy).not.toHaveBeenCalled();
    expect(stopAgentTurn).not.toHaveBeenCalled();

    const confirmBtn = Array.from(document.querySelectorAll("button")).find((el) => el.textContent?.trim() === "응답 중단");
    expect(confirmBtn).toBeTruthy();
    await act(async () => { confirmBtn!.click(); });

    expect(stopAgentTurn).toHaveBeenCalledWith("ada");
    await act(async () => root.unmount());
  });

  it("folds the system card to one line while everything is fine and shows its rows when something is wrong", async () => {
    let queueDepth = 0;
    useLiveReadMock.mockImplementation((load: unknown) => ({
      data: load === loadHomeHealth ? { status: "healthy", providers: [{ name: "claude", connected: true }], queue_depth: queueDepth } : null,
      failed: false,
      at: 1,
    }));
    const container = document.createElement("div");
    const root = createRoot(container);
    const render = () => act(async () => root.render(<MemoryRouter><HomePageView isKo agents={[]} onOpenAgent={vi.fn()} /></MemoryRouter>));
    const rows = () => container.querySelectorAll('[data-testid="home-system"] dt').length;
    await render();
    expect(rows()).toBe(0);
    await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="home-system"] button')!.click());
    expect(rows()).toBe(4);
    await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="home-system"] button')!.click());
    queueDepth = 4;
    await render();
    expect(rows()).toBe(4);
    await act(async () => root.unmount());
  });

  it("folds limits nobody used but keeps a line per account and every limit it could not read", async () => {
    const limit = (name: string, used: number | null) => ({ name, limit: 100, used, remaining: used === null ? null : 100 - used, reset: 0 });
    const usage = [
      { provider: "claude", profile_id: "default", buckets: [limit("5h", 40), limit("7d", 0), limit("7d Opus", null)], stale: false },
      { provider: "claude", profile_id: "acct2", buckets: [limit("5h", 0), { ...limit("7d", 0), reset: Math.floor(Date.now() / 1000) + 3600 }], stale: false },
    ];
    useLiveReadMock.mockImplementation((load: unknown) => ({ data: load === loadHomeUsage ? usage : null, failed: false, at: 1 }));
    const container = document.createElement("div");
    const root = createRoot(container);
    await act(async () => root.render(<MemoryRouter><HomePageView isKo agents={[]} onOpenAgent={vi.fn()} /></MemoryRouter>));
    const shown = () => [...container.querySelectorAll('[data-testid="home-usage"] li [aria-label]')].map((row) => row.getAttribute("aria-label"));
    await vi.waitFor(() => expect(shown()).toEqual(["Claude 2번 5시간", "Claude 기본 계정 5시간", "Claude 기본 계정 7일 Opus: 측정 안 됨"]));
    await act(async () => [...container.querySelectorAll("button")].find((button) => button.textContent === "안 쓴 한도 2개 보기")!.click());
    expect(shown()).toEqual(["Claude 2번 5시간", "Claude 2번 7일", "Claude 기본 계정 5시간", "Claude 기본 계정 7일", "Claude 기본 계정 7일 Opus: 측정 안 됨"]);
    await act(async () => root.unmount());
  });

  it("keeps other home cards and unlinked sessions visible when the agent roster is unavailable", async () => {
    mockAgentsRetry = vi.fn();
    const container = document.createElement("div");
    const root = createRoot(container);
    try {
      const page = () => (
        <MemoryRouter>
          <HomePageView isKo agents={[]} onOpenAgent={vi.fn()} />
        </MemoryRouter>
      );
      await act(async () => root.render(page()));
      const card = container.querySelector('[data-testid="home-agents"]')!;
      expect(card.textContent).toContain("에이전트 목록을 불러오지 못했어요");
      expect(card.textContent).not.toContain("등록된 에이전트가 없어요");
      expect(card.querySelector("header")?.textContent).toBe("에이전트");
      mockSessions = [{
        id: "fixture-unlinked", session_key: "claude/x/mac:fixture-lane", name: "fixture-lane",
        provider: "claude", status: "turn_active", linked_agent_id: null, last_seen_at: new Date().toISOString(), connected_at: null,
      } as unknown as DispatchedSession];
      await act(async () => root.render(page()));
      expect(card.textContent).toContain("fixture-lane");
      for (const id of ["home-todo", "home-projects", "home-routines", "home-usage"]) {
        expect(container.querySelector(`[data-testid="${id}"]`)).not.toBeNull();
      }
      await act(async () => [...card.querySelectorAll("button")].find(button => button.textContent?.includes("다시 시도"))!.click());
      expect(mockAgentsRetry).toHaveBeenCalledTimes(1);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it("keeps the other cards when one card breaks and shows it again after a retry", async () => {
    vi.useFakeTimers();
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => undefined);
    let broken = true;
    useLiveReadMock.mockImplementation((load) => ({ data: load === loadHomeRoutines && broken ? { unexpected: true } : null, failed: false, at: 1 }));
    const ada = { id: "ada", name: "Ada", name_ko: "아다", status: "working" } as Agent;
    const container = document.createElement("div");
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <MemoryRouter>
            <HomePageView isKo agents={[ada]} onOpenAgent={vi.fn()} />
          </MemoryRouter>,
        );
      });
      const failed = container.querySelectorAll<HTMLElement>('[data-testid="card-boundary"]');
      expect(failed).toHaveLength(1);
      expect(failed[0].textContent).toContain("오늘 루틴");
      for (const id of ["home-agents", "home-projects", "home-usage"]) expect(container.querySelector(`[data-testid="${id}"]`)).not.toBeNull();
      broken = false;
      await act(async () => failed[0].querySelector("button")!.click());
      expect(container.querySelector('[data-testid="card-boundary"]')).toBeNull();
      expect(container.querySelector('[data-testid="home-routines"]')).not.toBeNull();
    } finally {
      errorSpy.mockRestore();
      await act(async () => root.unmount());
    }
  });

  it("keeps keyboard focus on a routine through a reread and recovers a broken card when good data arrives", async () => {
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => undefined);
    const routine = { id: "brief", name: "brief", status: "enabled", in_flight_run_id: "run" };
    const container = document.body.appendChild(document.createElement("div"));
    const root = createRoot(container);
    const read = (data: unknown, at: number) => act(async () => {
      useLiveReadMock.mockImplementation((load) => ({ data: load === loadHomeRoutines ? data : null, failed: false, at }));
      root.render(<MemoryRouter><HomePageView isKo agents={[]} onOpenAgent={vi.fn()} /></MemoryRouter>);
    });
    const link = () => container.querySelector<HTMLAnchorElement>('[data-testid="home-routine-brief:run"]');
    const broken = () => container.querySelector('[data-testid="card-boundary"]');
    try {
      await read([routine], 1);
      const focused = link()!;
      focused.focus();
      expect(document.activeElement).toBe(focused);
      await read([routine], 2);
      expect(document.activeElement).toBe(focused);
      await read({ unexpected: true }, 3);
      expect(broken()).not.toBeNull();
      await act(async () => broken()!.querySelector("button")!.click());
      expect(broken()).not.toBeNull();
      await read([routine], 4);
      expect(broken()).toBeNull();
      expect(link()).not.toBeNull();
    } finally {
      errorSpy.mockRestore();
      await act(async () => root.unmount());
    }
  });

  it("shows the start card until a device is connected, then for two visits", async () => {
    let connected = false;
    let views = 0;
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async (url) => {
      const session = { authenticated: connected, user: connected ? { id: "ada", home_start_views: views } : null, expires_at: null };
      if (!String(url).endsWith("/home-start") || !connected) return Response.json(session);
      const show_start = views < 2;
      if (show_start) views += 1;
      return Response.json({ ...session, show_start });
    });
    const client = new QueryClient();
    const container = document.createElement("div");
    const root = createRoot(container);
    function Card() {
      const { data, showStart } = useDeviceSession();
      return <p>{data ? (showStart ? "shown" : "hidden") : "reading"}</p>;
    }
    const visit = async (key: string, expected: string) => {
      await act(async () => root.render(
        <QueryClientProvider client={client}><MemoryRouter key={key} initialEntries={["/home"]}><HomeVisitBoundary><Card /></HomeVisitBoundary></MemoryRouter></QueryClientProvider>,
      ));
      await act(() => vi.waitFor(() => expect(container.textContent).toBe(expected)));
    };
    try {
      for (const key of ["new-1", "new-2", "new-3"]) await visit(key, "shown");
      expect(views).toBe(0);
      connected = true;
      await act(() => client.invalidateQueries({ queryKey: SESSION_KEY }));
      await visit("new-3", "shown");
      expect(views).toBe(1);
      await act(() => client.invalidateQueries({ queryKey: SESSION_KEY }));
      await visit("new-3", "shown");
      expect(views).toBe(1);
      await visit("connected-2", "shown");
      expect(views).toBe(2);
      await visit("connected-3", "hidden");
    } finally {
      fetchSpy.mockRestore();
      await act(async () => root.unmount());
    }
  });
});
