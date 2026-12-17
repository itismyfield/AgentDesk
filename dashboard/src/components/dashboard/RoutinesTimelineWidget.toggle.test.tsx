// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { RoutineRecord } from "../../api";
import { getRoutines as requestRoutines } from "../../api/routines";
import { ToastProvider } from "../common/overlay/ToastProvider";
import type { TFunction } from "./model";

const getClusterNodes = vi.hoisted(() => vi.fn());
vi.mock("../../api/clusterNodes", () => ({ getClusterNodes }));

const api = vi.hoisted(() => ({
  getRoutines: vi.fn(),
  getRoutineRuns: vi.fn(),
  getDiscordChannelInfo: vi.fn(),
  pauseRoutine: vi.fn(),
  resumeRoutine: vi.fn(),
}));
vi.mock("../../api", () => api);
vi.mock("../../contexts/SettingsContext", () => ({ useSettings: () => ({ settings: { language: "ko" } }) }));

import RoutinesPageView from "../RoutinesPageView";

import { RoutinesTimelineWidget } from "./RoutinesTimelineWidget";

const koT: TFunction = (translations) => translations.ko;

function routine(id: string, status: string): RoutineRecord {
  return {
    id,
    agent_id: null,
    fallback_agent_id: null,
    max_retries: 0,
    pause_reason: null,
    provider: null,
    model: null,
    effective_provider: null,
    provider_source: "inherited",
    model_source: "inherited",
    last_run: null,
    script_ref: `${id}.js`,
    name: id,
    status,
    execution_strategy: "fresh",
    schedule: "0 9 * * *",
    next_due_at: null,
    last_run_at: null,
    last_result: null,
    checkpoint: null,
    discord_thread_id: null,
    timeout_secs: null,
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
    api.getRoutines.mockReset();
    api.getRoutineRuns.mockReset().mockResolvedValue([]);
    api.getDiscordChannelInfo.mockReset().mockResolvedValue({});
    api.pauseRoutine.mockReset();
    api.resumeRoutine.mockReset();
    getClusterNodes.mockReset().mockResolvedValue({ nodes: [] });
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
    vi.stubGlobal("fetch", fetchArchive);
    const button = (label: string) => Array.from(container.querySelectorAll("button"))
      .find((el) => el.textContent === label || el.getAttribute("aria-label") === label);
    const day = (key: string) => container.querySelector<HTMLButtonElement>(`button[aria-label^="${key}"]`)!;
    const click = async (el: HTMLButtonElement) => { await act(async () => el.click()); await flush(); };
    await act(async () => root.render(<ToastProvider><RoutinesPageView /></ToastProvider>));
    expect(container.querySelector("[data-testid='routines-scheduled-runs']")).toBeTruthy();
    expect(button("실행 아카이브")).toBeDefined();
    await click(button("활성")!);
    expect(api.getRoutines).toHaveBeenLastCalledWith({ status: "enabled" });
    await click(button("실행 아카이브")!);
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
    const trigger = button("early 상세 열기")!;
    trigger.focus();
    await click(trigger);
    expect(api.getRoutineRuns).toHaveBeenCalledWith("early", 8);
    const dialog = document.querySelector("[role='dialog']")!;
    expect(dialog.textContent).toContain("일시정지");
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
    expect(button("late 상세 열기")).toBeDefined();
    expect(button("early 상세 열기")).toBeDefined();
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
    await click(button("배치표")!);
    expect(api.getRoutines).toHaveBeenLastCalledWith({ status: "enabled" });
    expect(container.querySelector("[data-testid='routines-scheduled-runs']")).toBeTruthy();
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
    const pane = () => container.querySelector("[data-testid='routine-detail-pane']")!;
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

  it("sets and clears the execution node without replacing saved history or accepting a stale list", async () => {
    const id = "routine/path";
    const original = { ...routine(id, "enabled"), execution_node: "retired-A" };
    const worker = { instance_id: "node-B", labels: ["worker"] };
    getClusterNodes
      .mockResolvedValueOnce({ nodes: [worker] })
      .mockRejectedValueOnce(new Error("registry unavailable"))
      .mockResolvedValue({ nodes: [worker] });

    const oldRun = { id: "old-run", routine_id: id, status: "succeeded", started_at: original.created_at,
      finished_at: null, error: null, result_json: null };
    api.getRoutineRuns.mockResolvedValue([
      { ...oldRun, run_spec: { placement: {
        requested_node: "historical-label", execution_instance_id: "historical-instance", fallback_reason: "placement_inactive",
      } } },
      { ...oldRun, id: "pre-placement-run" },
    ]);

    const stale = deferred<Response>();
    const fresh = deferred<Response>();
    const firstPatch = deferred<Response>();
    const reads = vi.fn()
      .mockResolvedValueOnce(Response.json({ routines: [original] }))
      .mockReturnValueOnce(stale.promise)
      .mockReturnValueOnce(fresh.promise)
      .mockResolvedValue(Response.json({ routines: [{ ...original, execution_node: null }] }));
    const patches = vi.fn<(url: string, options?: RequestInit) => Promise<Response>>()
      .mockReturnValueOnce(firstPatch.promise)
      .mockResolvedValueOnce(Response.json({ routine: { id, execution_node: null } }))
      .mockResolvedValueOnce(Response.json({ error: "refused" }, { status: 422 }));
    vi.stubGlobal("fetch", (url: string, options?: RequestInit) =>
      options?.method === "PATCH" ? patches(url, options) : reads(url, options));
    api.getRoutines.mockImplementation(requestRoutines);

    const click = async (element: HTMLElement) => { await act(async () => element.click()); await flush(); };
    const open = () => click(container.querySelector<HTMLButtonElement>(`[data-row="${id}"]`)!);
    const close = () => click(container.querySelector<HTMLButtonElement>("button[aria-label='상세 닫기']")!);
    const selector = () => document.querySelector<HTMLSelectElement>("[data-testid='routine-execution-node']")!;
    const form = () => selector().closest("form")!;
    const save = () => form().querySelector<HTMLButtonElement>("button[type='submit']")!;
    const pick = (value: string) => act(async () => {
      selector().value = value;
      selector().dispatchEvent(new Event("change", { bubbles: true }));
    });
    const history = () => document.querySelector("[data-testid='routine-run-history']")!.textContent;
    const payloads = () => patches.mock.calls.map(([url, options]) => [url, options?.method, options?.body]);

    await mount();
    await open();
    expect(selector()).not.toBeNull();
    expect(selector().value).toBe("retired-A");
    expect(selector().selectedOptions[0].textContent).toContain("retired-A");
    expect(Array.from(selector().options).find((option) => option.value === "node-B")?.textContent).toContain("worker");
    const initialHistory = history();
    expect(initialHistory).toContain("historical-label");
    expect(initialHistory).toContain("historical-instance");
    expect(initialHistory).toContain("지정 배치가 활성화되지 않았어요");
    expect(initialHistory).toContain("실행 위치 미확인");
    expect(initialHistory).not.toContain("retired-A");

    await act(async () => document.dispatchEvent(new Event("visibilitychange")));
    expect(reads).toHaveBeenCalledTimes(2);
    await pick("node-B");
    await act(async () => { const submit = save(); submit.click(); submit.click(); });
    expect(save().disabled).toBe(true);
    expect(selector().value).toBe("retired-A");
    expect(payloads()).toEqual([["/api/routines/routine%2Fpath", "PATCH", '{"execution_node":"node-B"}']]);

    await act(async () => firstPatch.resolve(Response.json({ routine: { id, execution_node: "node-B" } })));
    await flush();
    expect(reads).toHaveBeenCalledTimes(3);
    expect(selector().value).toBe("node-B");
    await act(async () => stale.resolve(Response.json({ routines: [original] })));
    await flush();
    expect(selector().value).toBe("node-B");
    await act(async () => fresh.resolve(Response.json({ routines: [{ ...original, execution_node: "node-B" }] })));
    await flush();
    await close();
    await open();
    expect(selector().value).toBe("node-B");
    expect(form().textContent).toContain("노드 목록을 불러오지 못했어요");
    expect(patches).toHaveBeenCalledTimes(1);

    await pick("");
    expect(save().textContent).toBe("지정 해제");
    await click(save());
    expect(selector().value).toBe("");
    expect(payloads()[1]).toEqual(["/api/routines/routine%2Fpath", "PATCH", '{"execution_node":null}']);
    await close();
    const { happyDOM } = window as typeof window & { happyDOM: { setViewport: (options: { width: number }) => void } };
    const width = window.innerWidth;
    try {
      await act(async () => happyDOM.setViewport({ width: 390 }));
      await open();
      expect(selector().closest("[role='dialog']")).not.toBeNull();
      expect(selector().value).toBe("");
      await pick("node-B");
      await click(save());
      expect(patches).toHaveBeenCalledTimes(3);
      expect(selector().value).toBe("");
      expect(document.body.textContent).toContain("실행 노드를 저장하지 못했어요");
      expect(history()).toBe(initialHistory);
    } finally {
      await act(async () => happyDOM.setViewport({ width }));
    }
    expect(api.pauseRoutine).not.toHaveBeenCalled();
    expect(api.resumeRoutine).not.toHaveBeenCalled();
  });

  it("renders English ScheduledRuns labels without Korean leaks when language='en'", async () => {
    const enT: TFunction = (translations) => translations.en;
    api.getRoutines.mockResolvedValue([{ ...routine("rt-en", "enabled"), agent_id: "personal-obiseo" }]);
    await act(async () => {
      root.render(
        <ToastProvider>
          <RoutinesTimelineWidget t={enT} localeTag="en-US" language="en" />
        </ToastProvider>,
      );
    });
    await flush();

    const board = container.querySelector<HTMLElement>("[data-testid='routines-scheduled-runs']")!;
    expect(board.textContent).toContain("7-day routine board");
    expect(board.querySelectorAll("[data-piece-key]").length).toBe(7);
    expect(board.textContent).toContain("1 routines");
    expect(board.querySelector("[role='grid']")?.getAttribute("aria-label")).toBe("Sessions by day");
    expect(board.querySelector(".aui-scheduled-runs-agents")?.getAttribute("aria-label")).toBe("Highlight agent");
    expect(board.textContent).not.toMatch(/[가-힣]/);

    const runWindow = container.querySelector<HTMLElement>("[data-testid='routines-run-window']")!;
    expect(runWindow).toBeTruthy();
    expect(runWindow.querySelector(".aui-run-window")).toBeTruthy();
    expect(runWindow.querySelectorAll("[role='slider']")).toHaveLength(0);
    expect(runWindow.textContent).toContain("Next active routine daily window (KST · read-only)");
    expect(runWindow.textContent).toContain("09:00");
    expect(runWindow.textContent).not.toMatch(/[가-힣]/);
  });

  it("does not count down to a run that is due on a later day", async () => {
    const enT: TFunction = (translations) => translations.en;
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date("2026-12-01T01:00:00Z")); // 10:00 KST
    api.getRoutines.mockResolvedValue([{ ...routine("rt-later", "enabled"), next_due_at: "2026-12-02T14:55:00Z" }]);
    await act(async () => {
      root.render(
        <ToastProvider>
          <RoutinesTimelineWidget t={enT} localeTag="en-US" language="en" />
        </ToastProvider>,
      );
    });
    await flush();

    const note = container.querySelector("[data-testid='routines-run-window']")!.textContent;
    expect(note).toContain("Due 12/02 23:55 KST");
    expect(note).not.toContain("Starts in");
    vi.useRealTimers();
  });
});
