import { routineDefaults } from "../../../tests/routineDefaults";
// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { RoutineRecord } from "../../api";
import type { Agent } from "../../types";
import { ToastProvider } from "../common/overlay/ToastProvider";
import type { TFunction } from "./model";

const api = vi.hoisted(() => ({
  getRoutines: vi.fn(),
  getRoutineRuns: vi.fn(),
  getDiscordChannelInfo: vi.fn(),
  pauseRoutine: vi.fn(),
  resumeRoutine: vi.fn(),
}));
vi.mock("../../api", () => api);
const roster = vi.hoisted(() => ({ agents: null as Agent[] | null }));
vi.mock("../../contexts/WorkspaceContext", () => ({ useWorkspaceAgents: () => roster.agents }));
vi.mock("../../contexts/SettingsContext", () => ({ useSettings: () => ({ settings: { language: "ko" } }) }));

import RoutinesPageView from "../RoutinesPageView";

import { RoutinesTimelineWidget } from "./RoutinesTimelineWidget";

const koT: TFunction = (translations) => translations.ko;

function routine(id: string, status: string): RoutineRecord {
  return {
    id,
    agent_id: null,
    ...routineDefaults, script_ref: `${id}.js`,
    name: id,
    status,
    schedule: "0 9 * * *",
    next_due_at: null,
    last_run_at: null,
    last_result: null,
    checkpoint: null,
    discord_thread_id: null,
    in_flight_run_id: null,
    created_at: "2026-11-01T00:00:00Z",
    updated_at: "2026-11-01T00:00:00Z",
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const flush = () =>
  act(async () => {
    for (let index = 0; index < 5; index += 1) await Promise.resolve();
  });

describe("RoutinesTimelineWidget pause and resume", () => {
  let container: HTMLDivElement;
  let root: Root;
  const switchOf = (id: string) => container.querySelector<HTMLInputElement>(`[data-testid='routine-switch-${id}']`)!;

  beforeEach(async () => {
    roster.agents = null;
    api.getRoutines.mockReset();
    api.getRoutineRuns.mockReset().mockResolvedValue([]);
    api.getDiscordChannelInfo.mockReset().mockResolvedValue({});
    api.pauseRoutine.mockReset();
    api.resumeRoutine.mockReset();
    if (!("ResizeObserver" in window)) {
      vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} unobserve() {} });
    }
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    document.body.innerHTML = "";
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  async function mount() {
    await act(async () => {
      root.render(
        <ToastProvider>
          <RoutinesTimelineWidget t={koT} localeTag="ko-KR" language="ko" />
        </ToastProvider>,
      );
    });
    await flush();
  }

  async function mountPage() {
    await act(async () => root.render(<QueryClientProvider client={new QueryClient()}><ToastProvider><RoutinesPageView /></ToastProvider></QueryClientProvider>));
    await flush();
  }

  it("stops everything only after a confirmation and resumes it from the same place", async () => {
    api.getRoutines.mockResolvedValue([]);
    const sent: unknown[] = [];
    let global_stop: { stopped_at: string; reason: string | null } | null = null;
    vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
      if (init?.method === "POST") {
        const body = JSON.parse(String(init.body));
        sent.push([path, body]);
        global_stop = body.action === "stop" ? { stopped_at: "2026-12-25T07:00:00Z", reason: null } : null;
      }
      return Response.json({ global_stop });
    });
    await mountPage();
    const labelled = (label: string) => Array.from(document.querySelectorAll("button")).filter((el) => el.textContent === label);
    const press = async (label: string) => {
      await act(async () => labelled(label).at(-1)!.click());
      await flush();
    };
    await press("전체 멈춤");
    expect(sent).toEqual([]);
    await press("전체 멈춤");
    await vi.waitFor(() => expect(labelled("전체 재개")).toHaveLength(1));
    await press("전체 재개");
    await vi.waitFor(() => expect(labelled("전체 멈춤")).toHaveLength(1));
    const control = "/api/automations/control";
    expect(sent).toEqual([[control, { action: "stop", scope: "all" }], [control, { action: "resume", scope: "all" }]]);
  });

  it("drills into KST archive days across a month boundary without stale runs or lost focus", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date("2026-12-31T15:05:30Z"));
    const routines = [routine("late", "enabled"), routine("early", "paused")];
    api.getRoutines.mockImplementation(async (filter) => routines.filter((row) => !filter || row.status === filter.status));
    const late = "2026-12-31", early = "2027-01-01";
    const runs = [
      { id: "a", routine_id: "late", name: "late", started_at: "2026-12-31T14:55:00Z", status: "succeeded", result_json: { outcome_summary: "월말 보고 완료" }, error: null },
      { id: "b", routine_id: "early", name: "early", started_at: "2026-12-31T14:54:00Z", status: "paused", result_json: null, error: null },
      { id: "c", routine_id: "early", name: "early", started_at: "2026-12-31T15:05:00Z", status: "error", result_json: null, error: "수집 실패" },
    ];
    const pending = deferred<Response>();
    const fetchArchive = vi.fn(async (path: string) => {
      const params = new URL(path, "https://localhost").searchParams;
      const from = params.get("from")!, to = params.get("to")!, date = params.get("date");
      if (date === "2027-01-02") return pending.promise;
      const days = [];
      for (let ms = Date.parse(from); ms <= Date.parse(to); ms += 86_400_000) {
        const key = new Date(ms).toISOString().slice(0, 10);
        days.push({ date: key, total: key === late || key === early ? 2 : 0, succeeded: +(key === late),
          failed: key === early ? 2 : 0, interrupted: 0, paused: +(key === late) });
      }
      return Response.json({ timezone: "Asia/Seoul", from, to, date, days, limit: date === early ? 1 : 20,
        runs: date === late ? runs.slice(0, 2) : date === early ? runs.slice(2) : [] });
    });
    vi.stubGlobal("fetch", async (path: string) => path === "/api/automations" ? Response.json({ global_stop: null }) : fetchArchive(path));
    const button = (label: string) => Array.from(container.querySelectorAll("button"))
      .find((el) => el.textContent === label || el.getAttribute("aria-label") === label);
    const archiveRun = (name: string) => Array.from(container.querySelectorAll<HTMLButtonElement>("li button"))
      .find((el) => el.querySelector("time") && el.textContent?.includes(name));
    const day = (key: string) => container.querySelector<HTMLButtonElement>(`button[aria-label^="${key}"]`)!;
    const click = async (el: HTMLButtonElement) => { await act(async () => el.click()); await flush(); };
    await mountPage();
    expect(container.querySelector("[data-testid='routines-run-window']")).toBeTruthy();
    expect(button("실행 기록")).toBeDefined();
    await click(button("활성")!);
    expect(api.getRoutines).toHaveBeenLastCalledWith({ status: "enabled" });
    await click(button("실행 기록")!);
    expect(api.getRoutines).toHaveBeenLastCalledWith(undefined);
    expect(fetchArchive.mock.calls[0][0]).toBe("/api/routines/runs/archive?from=2027-01-01&to=2027-01-31");
    expect(day(early).getAttribute("aria-current")).toBe("date");
    expect(day(early).getAttribute("aria-label")).toContain("오류 2");
    expect(container.textContent).toContain("활동 일수 1");
    await click(day("2027-01-02"));
    expect(container.textContent).toContain("불러오는 중");
    await click(day(early));
    await act(async () => pending.resolve(Response.json({}, { status: 400 })));
    expect(container.querySelector("[role='alert']")).toBeNull();
    expect(container.textContent).toContain("전체 2건 중 1건 표시");
    expect(container.textContent).toContain("00:05");
    expect(container.textContent).toContain("수집 실패");
    const trigger = archiveRun("early")!;
    trigger.focus();
    await click(trigger);
    expect(api.getRoutineRuns).toHaveBeenCalledWith("early", 8);
    const dialog = document.querySelector("[role='dialog']")!;
    expect(dialog.textContent).toContain("일시정지");
    expect(dialog.querySelector("[role='combobox'][aria-label='실행 방식']")).toBeNull();
    await click(dialog.querySelector<HTMLButtonElement>("button[aria-label='상세 닫기']")!);
    await vi.waitFor(() => expect(document.activeElement).toBe(trigger));
    expect(day(early).getAttribute("aria-pressed")).toBe("true");
    await click(button("주간")!);
    expect(container.textContent).toContain("활동 일수 2");
    expect(container.textContent).toContain("완료 1");
    await click(day(late));
    expect(container.textContent).toContain("23:55");
    expect(container.textContent).toContain("월말 보고 완료");
    expect(container.textContent).not.toContain("수집 실패");
    expect(archiveRun("late")).toBeDefined();
    expect(archiveRun("early")).toBeDefined();
    await click(button("월간")!);
    expect(fetchArchive.mock.calls.at(-1)?.[0]).toBe("/api/routines/runs/archive?from=2026-12-01&to=2026-12-31&date=2026-12-31");
    await click(button("다음 기간")!);
    await click(button("다음 기간")!);
    expect(fetchArchive.mock.calls.at(-1)?.[0]).toBe("/api/routines/runs/archive?from=2027-02-01&to=2027-02-28");
    expect(container.textContent).toContain("이 기간에는 실행 기록이 없어요.");
    expect(container.textContent).not.toContain("월말 보고 완료");
    fetchArchive.mockResolvedValueOnce(Response.json({}, { status: 400 }));
    await click(day("2027-02-01"));
    expect(container.querySelector("[role='alert']")?.textContent).toContain("실행 기록을 불러오지 못했어요.");
    await click(button("새로고침")!);
    expect(container.textContent).toContain("이날은 실행 기록이 없어요.");
    await click(button("시간표")!);
    expect(api.getRoutines).toHaveBeenLastCalledWith({ status: "enabled" });
    expect(container.querySelector("[data-testid='routines-run-window']")).toBeTruthy();
  });

  it("pauses at once, locks only that switch, then reloads the list and the detail follows", async () => {
    api.getRoutines
      .mockResolvedValueOnce([routine("rt-a", "enabled"), routine("rt-b", "enabled"), routine("rt-c", "detached")])
      .mockResolvedValue([routine("rt-a", "paused"), routine("rt-b", "enabled"), routine("rt-c", "detached")]);
    const request = deferred<{ ok: boolean; routine_id: string }>();
    api.pauseRoutine.mockReturnValue(request.promise);
    await mount();

    expect(switchOf("rt-c").disabled).toBe(true);
    expect(switchOf("rt-c").getAttribute("aria-label")).toContain("분리된 루틴이라 켜고 끌 수 없어요");
    await act(async () => container.querySelector<HTMLButtonElement>("[data-row='rt-a']")!.click());
    const pane = () => document.querySelector("[role='dialog'] [data-testid='routine-detail']")!;
    expect(pane().textContent).toContain("활성");

    await act(async () => switchOf("rt-a").click());
    expect(api.pauseRoutine).toHaveBeenCalledWith("rt-a");
    expect(switchOf("rt-a").checked).toBe(false);
    expect(switchOf("rt-a").disabled).toBe(true);
    expect(switchOf("rt-b").disabled).toBe(false);
    expect(pane().textContent).toContain("일시정지");

    await act(async () => request.resolve({ ok: true, routine_id: "rt-a" }));
    await flush();
    expect(api.getRoutines).toHaveBeenCalledTimes(2);
    expect(switchOf("rt-a").checked).toBe(false);
    expect(switchOf("rt-a").disabled).toBe(false);
    expect(document.body.textContent).not.toContain("하지 못했어요");
  });

  it("puts the switch back and shows a toast when the server refuses", async () => {
    api.getRoutines.mockResolvedValue([routine("rt-b", "paused")]);
    api.resumeRoutine.mockRejectedValue(new Error("paused routine rt-b not found"));
    await mount();

    expect(switchOf("rt-b").checked).toBe(false);
    await act(async () => switchOf("rt-b").click());
    await flush();
    expect(api.resumeRoutine).toHaveBeenCalledWith("rt-b");
    expect(switchOf("rt-b").checked).toBe(false);
    expect(switchOf("rt-b").disabled).toBe(false);
    expect(document.body.textContent).toContain("rt-b 다시 켜지 못했어요: paused routine rt-b not found");
    expect(api.getRoutines).toHaveBeenCalledTimes(1);
  });

  it("keeps the newer list when an older read answers last and keeps the list when a refresh fails", async () => {
    vi.useFakeTimers();
    const first = deferred<RoutineRecord[]>();
    api.getRoutines.mockReturnValueOnce(first.promise).mockResolvedValueOnce([routine("fresh", "enabled")]).mockRejectedValue(new Error("down"));
    await act(async () => {
      root.render(<ToastProvider><RoutinesTimelineWidget t={koT} localeTag="ko-KR" language="ko" /></ToastProvider>);
    });
    await act(async () => { vi.advanceTimersByTime(60_000); });
    await act(async () => first.resolve([routine("stale", "enabled")]));
    await flush();
    expect(container.textContent).toContain("fresh");
    expect(container.textContent).not.toContain("stale");

    await act(async () => { vi.advanceTimersByTime(60_000); });
    await flush();
    expect(container.querySelector("[data-testid='routines-refresh-error']")).toBeTruthy();
    expect(container.textContent).toContain("fresh");
    vi.useRealTimers();
  });

  it("updates execution mode optimistically and rolls back a rejected PATCH", async () => {
    const row = { ...routine("mode", "enabled"), execution_mode: "thread", effective_execution_mode: "thread" };
    api.getRoutines.mockResolvedValue([row]);
    const pending = deferred<Response>();
    const fetchPatch = vi.fn().mockReturnValueOnce(pending.promise).mockResolvedValueOnce(Response.json({ error: "mode unavailable" }, { status: 409 }));
    vi.stubGlobal("fetch", fetchPatch);
    await mount();
    await act(async () => container.querySelector<HTMLButtonElement>("[data-row='mode']")!.click());
    const mode = () => document.querySelector<HTMLButtonElement>("[role='combobox'][aria-label='실행 방식']")!;
    const choose = async (label: string) => {
      await act(async () => mode().click());
      const option = [...document.querySelectorAll<HTMLElement>("[role='option']")].find((el) => el.textContent?.trim() === label)!;
      await act(async () => option.click());
      await flush();
    };
    expect(mode()).not.toBeNull();
    expect(mode().textContent).toContain("새 스레드");
    await choose("채널");
    expect(fetchPatch).toHaveBeenCalledTimes(1);
    expect(fetchPatch.mock.calls[0][0]).toBe("/api/routines/mode");
    expect(fetchPatch.mock.calls[0][1]).toMatchObject({ method: "PATCH", body: '{"execution_mode":"channel"}' });
    expect(mode().textContent).toContain("채널");
    expect(mode().disabled).toBe(true);
    expect(switchOf("mode").disabled).toBe(true);
    const updated = { ...row, execution_mode: "channel", effective_execution_mode: "channel", execution_compatibility: "explicit" };
    api.getRoutines.mockResolvedValue([updated]);
    await act(async () => pending.resolve(Response.json({ routine: updated })));
    await flush();
    expect(mode().textContent).toContain("채널");
    expect(mode().disabled).toBe(false);
    await choose("새 스레드");
    expect(fetchPatch).toHaveBeenCalledTimes(2);
    expect(mode().textContent).toContain("채널");
    expect(document.body.textContent).toContain("mode unavailable");
  });

  it("restricts script mode for wake and one-shot, and keeps detached and ended routines read-only", async () => {
    const rows = [
      { ...routine("once", "enabled"), one_shot: true },
      { ...routine("wake", "enabled"), wake_on_check: true },
      routine("detached", "detached"),
      { ...routine("ended", "paused"), pause_reason: "completed" },
    ].map((row) => ({ ...row, effective_execution_mode: "thread" }));
    api.getRoutines.mockResolvedValue(rows);
    await mount();
    const mode = () => document.querySelector<HTMLButtonElement>("[role='combobox'][aria-label='실행 방식']");
    for (const row of rows) {
      await act(async () => container.querySelector<HTMLButtonElement>(`[data-row='${row.id}']`)!.click());
      if (row.status === "enabled") {
        expect(mode()).not.toBeNull();
        await act(async () => mode()!.click());
        const labels = [...document.querySelectorAll<HTMLElement>("[role='option']")].map((el) => el.textContent?.trim());
        expect(labels).toEqual(["채널", "새 스레드"]);
        await act(async () => mode()!.click());
      } else {
        expect(mode()).toBeNull();
      }
      await act(async () => document.querySelector<HTMLButtonElement>("[role='dialog'] button[aria-label='상세 닫기']")!.click());
    }
  });

  it("edits the actual agent's shared execution node through the existing selector", async () => {
    roster.agents = [{
      id: "agent-fixture", role_id: "agent-role", name: "Fixture Agent", name_ko: "시험 에이전트",
      cli_provider: "codex", avatar_emoji: "", personality: null, status: "idle",
      stats_tasks_done: 0, stats_tokens: 0, created_at: 0,
    }];
    api.getRoutines.mockResolvedValue([{ ...routine("node", "enabled"), agent_id: "agent-role", effective_execution_mode: "thread" }]);
    const fetchNode = vi.fn(async (url: string, init?: RequestInit) => {
      if (url === "/api/cluster/nodes") return Response.json({ cluster: { enabled: true }, nodes: [
        { instance_id: "fixture-node", hostname: "Fixture device", status: "online", effective_role: "worker", capabilities: {},
          execution_readiness: { providers: { codex: { eligible: true, reasons: [] } } } },
      ] });
      if (url === "/api/agents/agent-fixture/execution-node") return init?.method === "PUT"
        ? Response.json({ default_node_id: "fixture-node" })
        : Response.json({ default_node_id: null, routing_enforced: true });
      throw new Error(`Unexpected fixture request: ${url}`);
    });
    vi.stubGlobal("fetch", fetchNode);
    await mount();
    await act(async () => container.querySelector<HTMLButtonElement>("[data-row='node']")!.click());
    await flush();
    const combo = document.querySelector<HTMLButtonElement>("[role='combobox'][aria-label='우선 실행 장비']")!;
    expect(combo).not.toBeNull();
    expect(document.querySelector("[data-testid='routine-detail']")!.textContent).toContain("이 에이전트의 모든 입력에 적용됩니다.");
    await act(async () => combo.click());
    const option = [...document.querySelectorAll<HTMLElement>("[role='option']")].find((el) => el.textContent?.includes("Fixture device"))!;
    await act(async () => option.click());
    const save = [...document.querySelectorAll<HTMLButtonElement>("[role='dialog'] button")].find((button) => button.textContent === "저장")!;
    await act(async () => save.click());
    await flush();
    const writes = fetchNode.mock.calls.filter(([, init]) => init?.method === "PUT");
    expect(writes).toHaveLength(1);
    expect(writes[0][0]).toBe("/api/agents/agent-fixture/execution-node");
    expect(writes[0][1]?.body).toBe('{"default_node_id":"fixture-node"}');
  });

  it("shows historical results without exposing retired run placement", async () => {
    const row = routine("history", "enabled");
    api.getRoutines.mockResolvedValue([row]);
    api.getRoutineRuns.mockResolvedValue([
      { id: "legacy", routine_id: row.id, status: "succeeded", started_at: row.created_at,
        finished_at: null, error: null, result_json: { outcome_summary: "이전 실행 성공" },
        run_spec: { placement: { execution_instance_id: "historical-instance", fallback_reason: "placement_inactive" } } },
      { id: "current", routine_id: row.id, status: "failed", started_at: row.created_at,
        finished_at: null, error: "현재 실행 실패", result_json: null,
        discord_log_sections: { outcome: "diagnostic 4", js_action: "diagnostic 3", started: "diagnostic 1", js_inputs: "diagnostic 2", unexpected: "do not display" } },
    ]);
    await mount();
    await act(async () => container.querySelector<HTMLButtonElement>('[data-row="history"]')!.click());
    await flush();

    const history = document.querySelector("[data-testid='routine-run-history']")?.textContent;
    expect(history).toContain("이전 실행 성공");
    expect(history).toContain("현재 실행 실패");
    expect(history).not.toContain("historical-instance");
    expect(history).not.toContain("실행 위치 미확인");
    expect(document.querySelector("[data-testid='routine-execution-node']")).toBeNull();
    const diagnostics = [...document.querySelectorAll<HTMLDetailsElement>("[data-testid='routine-run-history'] details")].find((element) => element.querySelector("summary")?.textContent?.trim() === "진단")!;
    expect(diagnostics?.open).toBe(false);
    await act(async () => diagnostics.querySelector("summary")!.click());
    expect([...diagnostics.querySelectorAll("pre")].map((entry) => entry.textContent)).toEqual(["diagnostic 1", "diagnostic 2", "diagnostic 3", "diagnostic 4"]);
    expect(diagnostics.textContent).not.toContain("do not display");
  });

  it("shows the bounded stderr of an unmet wake check in the existing raw result", async () => {
    const row = { ...routine("wake-output", "enabled"), wake_on_check: true };
    const stderr = "x".repeat(900) + " end-of-stderr";
    api.getRoutines.mockResolvedValue([row]);
    api.getRoutineRuns.mockResolvedValue([{
      id: "wake-run", routine_id: row.id, status: "skipped", started_at: row.created_at,
      finished_at: null, error: null, result_json: { reason: "check_not_met", exitCode: 1, stderr },
    }]);
    await mount();
    await act(async () => container.querySelector<HTMLButtonElement>('[data-row="wake-output"]')!.click());
    await flush();
    const raw = document.querySelector<HTMLDetailsElement>("[data-testid='routine-run-history'] details")!;
    expect(raw.open).toBe(false);
    await act(async () => raw.querySelector("summary")!.click());
    expect(JSON.parse(raw.querySelector("pre")!.textContent!)).toEqual({ reason: "check_not_met", exitCode: 1, stderr });
  });

  const enT: TFunction = (translations) => translations.en;
  const timeline = () => container.querySelector<HTMLElement>("[data-testid='routines-run-window'], [data-testid='routines-scheduled-runs']")!;
  const scale = (label: string) => act(async () =>
    Array.from(timeline().querySelectorAll<HTMLButtonElement>("[role='radio']")).find((el) => el.textContent?.trim() === label)!.click());
  async function mountEnglish(rows: RoutineRecord[]) {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date("2026-12-01T01:00:00Z"));
    api.getRoutines.mockResolvedValue(rows);
    await act(async () => {
      root.render(<ToastProvider><RoutinesTimelineWidget t={enT} localeTag="en-US" language="en" /></ToastProvider>);
    });
    await flush();
  }

  it("draws the 24-hour window and the seven-day board with one now line each and no Korean in English", async () => {
    const threadUrl = "https://discord.com/channels/123456789012345/123456789012346";
    const sourceUrl = "https://discord.com/channels/1/2/18446744073709551615";
    api.getDiscordChannelInfo.mockResolvedValue({ guild_id: "123456789012345" });
    await mountEnglish([
      { ...routine("rt-en", "enabled"), agent_id: "personal-alpha", discord_thread_id: "123456789012346", source_message_url: sourceUrl },
      { ...routine("rt-off", "paused"), discord_thread_id: "123456789012349" },
      ...[
        "https://evil.example/channels/1/2/3",
        "https://discord.com/channels/0/2/3",
        "https://discord.com/channels/1/02/3",
        "https://discord.com/channels/1/2/18446744073709551616",
        "https://discord.com/channels/1/2/3\n",
      ].map((source_message_url, index) => ({ ...routine(`rt-invalid-${index}`, "paused"), source_message_url })),
    ]);
    const threadLink = container.querySelector<HTMLAnchorElement>("[data-testid='routine-thread-rt-en']");
    const sourceLink = container.querySelector<HTMLAnchorElement>("[data-testid='routine-source-rt-en']");
    expect(threadLink?.href).toBe(threadUrl);
    expect(threadLink?.getAttribute("aria-label")).toBe("Open rt-en Discord thread");
    expect(sourceLink?.href).toBe(sourceUrl);
    expect(sourceLink?.getAttribute("aria-label")).toBe("Open rt-en original Discord message");
    expect(sourceLink?.rel).toBe("noopener noreferrer");
    expect(container.querySelector("[data-testid='routine-source-rt-off']")).toBeNull();
    expect(container.querySelector("[data-testid='routine-thread-rt-off']")?.getAttribute("aria-label")).toBe("Open rt-off Discord thread");
    expect(container.querySelectorAll("[data-testid^='routine-source-rt-invalid-']")).toHaveLength(0);

    expect(timeline().dataset.testid).toBe("routines-run-window");
    expect(timeline().querySelectorAll("[data-timeline-row]")).toHaveLength(1);
    expect(timeline().querySelectorAll("[data-bar]")).toHaveLength(1);
    expect(timeline().textContent).toContain("09:00");
    expect(timeline().textContent).toContain("Now 10:00");
    const line = () => timeline().querySelectorAll<HTMLElement>("[data-testid='routine-now-line']");
    expect(line()).toHaveLength(1);
    expect(line()[0].style.left).toBe("41.667%");
    expect(timeline().textContent).not.toMatch(/[가-힣]/);

    await scale("7 days");
    expect(timeline().dataset.testid).toBe("routines-scheduled-runs");
    expect(Array.from(timeline().querySelectorAll<HTMLElement>("[data-bar]"), (bar) => bar.dataset.day)).toEqual(["0", "1", "2", "3", "4", "5", "6"]);
    expect(line()).toHaveLength(1);
    expect(line()[0].style.left).toBe("5.952%");
    expect(timeline().textContent).not.toMatch(/[가-힣]/);

    await act(async () => container.querySelector<HTMLButtonElement>("[data-row='rt-en']")!.click());
    await flush();
    expect(document.querySelector<HTMLAnchorElement>("[data-testid='routine-thread-link']")?.href).toBe(threadUrl);
    expect(document.querySelector("[data-testid='routine-thread-link']")?.textContent).toBe("Open Discord thread");
    expect(document.querySelector<HTMLAnchorElement>("[data-testid='routine-source-link']")?.href).toBe(sourceUrl);
  });

  it("shows a run that is due on a later day on that day only", async () => {
    await mountEnglish([{ ...routine("rt-later", "enabled"), schedule: null, next_due_at: "2026-12-02T14:55:00Z" }]);
    expect(timeline().querySelectorAll("[data-timeline-row]")).toHaveLength(0);
    expect(timeline().textContent).toContain("Nothing is scheduled today.");

    await scale("7 days");
    const bars = timeline().querySelectorAll<HTMLElement>("[data-bar]");
    expect(Array.from(bars, (bar) => [bar.dataset.day, bar.lastElementChild?.textContent])).toEqual([["1", "23:55"]]);
  });

  it("opens the same detail from a timeline row and moves the now line no more than once a minute", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-12-01T01:00:00Z"));
    api.getRoutines.mockResolvedValue([routine("rt-a", "enabled")]);
    await act(async () => {
      root.render(<ToastProvider><RoutinesTimelineWidget t={koT} localeTag="ko-KR" language="ko" /></ToastProvider>);
    });
    await flush();
    const line = () => timeline().querySelector<HTMLElement>("[data-testid='routine-now-line']")!.style.left;
    const start = line();
    await act(async () => { vi.advanceTimersByTime(59_000); });
    expect(line()).toBe(start);
    await act(async () => { vi.advanceTimersByTime(1_000); });
    expect(line()).not.toBe(start);

    await act(async () => timeline().querySelector<HTMLButtonElement>("[data-timeline-row='rt-a']")!.click());
    await flush();
    expect(document.querySelector("[role='dialog'] [data-testid='routine-detail']")!.textContent).toContain("rt-a");
    expect(api.getRoutineRuns).toHaveBeenCalledWith("rt-a", 8);
  });
});
