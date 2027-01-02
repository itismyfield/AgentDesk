import { routineDefaults } from "../../../tests/routineDefaults";
// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { RoutineRecord } from "../../api";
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
    script_description: `작업 ${id}`,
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
    await act(async () => root.render(<QueryClientProvider client={new QueryClient()}><MemoryRouter><ToastProvider><RoutinesPageView /></ToastProvider></MemoryRouter></QueryClientProvider>));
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
    const routines = [routine("late", "enabled"), routine("early", "paused"), routine("gone", "detached")];
    api.getRoutines.mockImplementation(async (filter) =>
      routines.filter((row) => filter ? row.status === filter.status : row.status !== "detached"));
    const late = "2026-12-31", early = "2027-01-01";
    const runs = [
      { id: "a", routine_id: "late", name: "late", started_at: "2026-12-31T14:55:00Z", status: "succeeded", result_json: { outcome_summary: "월말 보고 완료" }, error: null },
      { id: "b", routine_id: "early", name: "early", started_at: "2026-12-31T14:54:00Z", status: "paused", result_json: null, error: null },
      { id: "d", routine_id: "gone", name: "gone", started_at: "2026-12-31T14:53:00Z", status: "succeeded", result_json: null, error: null },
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
        days.push({ date: key, total: key === late ? 3 : key === early ? 2 : 0, succeeded: key === late ? 2 : 0,
          failed: key === early ? 2 : 0, interrupted: 0, paused: +(key === late) });
      }
      return Response.json({ timezone: "Asia/Seoul", from, to, date, days, limit: date === early ? 1 : 20,
        runs: date === late ? runs.slice(0, 3) : date === early ? runs.slice(3) : [] });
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
    await click(button("켜짐")!);
    expect(api.getRoutines).toHaveBeenLastCalledWith({ status: "enabled" });
    await click(button("실행 기록")!);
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
    await click(dialog.querySelector<HTMLButtonElement>("button[aria-label='상세 닫기']")!);
    await vi.waitFor(() => expect(document.activeElement).toBe(trigger));
    expect(day(early).getAttribute("aria-pressed")).toBe("true");
    await click(button("주간")!);
    expect(container.textContent).toContain("활동 일수 2");
    expect(container.textContent).toContain("완료 2");
    await click(day(late));
    expect(container.textContent).toContain("23:55");
    expect(container.textContent).toContain("월말 보고 완료");
    expect(container.textContent).not.toContain("수집 실패");
    expect(archiveRun("late")).toBeDefined();
    expect(archiveRun("early")).toBeDefined();
    const detached = archiveRun("gone");
    expect(detached).toBeDefined();
    expect(detached!.disabled).toBe(false);
    await click(detached!);
    expect(api.getRoutineRuns).toHaveBeenCalledWith("gone", 8);
    const detail = document.querySelector("[role='dialog']")!;
    expect(detail.textContent).toContain("작업 gone");
    await click(detail.querySelector<HTMLButtonElement>("button[aria-label='상세 닫기']")!);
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

  it("asks for Korean text and selects the new routine without triggering a run", async () => {
    const created = { ...routine("new", "enabled"), name: "새 글 확인", description: "매일 아침 새 글을 확인해요." };
    api.getRoutines.mockResolvedValueOnce([]).mockResolvedValue([created]);
    const post = vi.fn().mockResolvedValue(Response.json({ routine: created }, { status: 201 }));
    vi.stubGlobal("fetch", post);
    const click = async (label: string) => {
      const button = Array.from(document.querySelectorAll("button")).find(b => b.textContent?.includes(label))!;
      await act(async () => button.click());
      await flush();
    };
    await mount();
    await click("새 루틴");
    await click("취소");
    await click("새 루틴");
    const kind = document.querySelector<HTMLSelectElement>("select[name=kind]")!;
    await act(async () => { kind.value = "script"; kind.dispatchEvent(new Event("change", { bubbles: true })); });
    const name = document.querySelector<HTMLInputElement>("input[name=name]")!;
    name.value = "internal";
    document.querySelector<HTMLTextAreaElement>("textarea[name=description]")!.value = created.description;
    document.querySelector<HTMLInputElement>("input[name=script_ref]")!.value = "new.js";
    await click("저장");
    expect(document.querySelector("form [role=alert]")?.textContent).toContain("한국어");
    expect(post).not.toHaveBeenCalled();
    name.value = created.name;
    await act(async () => { kind.dispatchEvent(new Event("input", { bubbles: true })); });
    await click("저장");
    expect(post).toHaveBeenCalledTimes(1);
    expect(post.mock.calls[0][0]).toBe("/api/routines");
    expect(JSON.parse(post.mock.calls[0][1].body)).toMatchObject({name: created.name, description: created.description, schedule: null});
    expect(document.querySelector("[data-testid=routine-detail]")?.textContent).toContain(created.description);
  });

  it("edits only the description, keeps a failed draft and groups test runs separately", async () => {
    const row = { ...routine("real", "enabled"), name: "소식 확인", description: "매일 소식을 확인해요." };
    const test = { ...routine("sample", "enabled"), is_test: true };
    const changed = "아침 9시에 새 글을 확인해요.";
    api.getRoutines.mockResolvedValue([row, test]);
    const fetchMock = vi.fn().mockResolvedValueOnce(Response.json({}, { status: 422 }))
      .mockResolvedValueOnce(Response.json({ routine: { ...row, description: changed } }));
    vi.stubGlobal("fetch", fetchMock);
    await mount();
    expect(container.querySelector("[data-row=sample], [data-timeline-row=sample]")).toBeNull();
    const click = async (button: HTMLButtonElement) => { await act(async () => button.click()); await flush(); };
    const label = (value: string) => Array.from(document.querySelectorAll("button")).find(b => b.textContent?.includes(value))!;
    await click(label("시험용 루틴"));
    expect(container.querySelector("[data-timeline-row=sample]")).toBeTruthy();
    await click(container.querySelector<HTMLButtonElement>("[data-row=real]")!);
    await click(label("루틴 수정"));
    const field = () => document.querySelector<HTMLTextAreaElement>("textarea[name=description]")!;
    field().value = changed;
    await click(label("저장"));
    expect(field().value).toBe(changed);
    expect(document.querySelector("form [role=alert]")).toBeTruthy();
    api.getRoutines.mockResolvedValue([{ ...row, description: changed }, test]);
    await click(label("저장"));
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(fetchMock.mock.calls[1][1].body).toBe(JSON.stringify({ description: changed }));
    expect(container.querySelector("[data-row=real]")?.textContent).toContain(changed);
    expect(container.querySelector("[data-row=sample]")).toBeTruthy();
    expect(api.pauseRoutine).not.toHaveBeenCalled();
  });

  it("saves a changed run mode and explains a mode the server refuses", async () => {
    const row = { ...routine("wake", "enabled"), name: "소식 확인", effective_execution_mode: "thread" };
    api.getRoutines.mockResolvedValue([row]);
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(Response.json({ error: 'violates check constraint "routines_wake_lifecycle_check"' }, { status: 409 }))
      .mockResolvedValueOnce(Response.json({ routine: { ...row, effective_execution_mode: "channel" } }));
    vi.stubGlobal("fetch", fetchMock);
    await mount();
    const click = async (button: HTMLButtonElement) => { await act(async () => button.click()); await flush(); };
    const label = (value: string) => Array.from(document.querySelectorAll("button")).find(b => b.textContent?.includes(value))!;
    await click(container.querySelector<HTMLButtonElement>("[data-row=wake]")!);
    await click(label("루틴 수정"));
    const mode = document.querySelector<HTMLSelectElement>("select[name=execution_mode]")!;
    expect(mode.value).toBe("thread");
    mode.value = "script";
    await click(label("저장"));
    expect(document.querySelector("form [role=alert]")?.textContent).toContain("스레드나 채널을 골라 주세요");
    mode.value = "channel";
    await click(label("저장"));
    expect(fetchMock.mock.calls.map(([path, init]) => [path, init.method, JSON.parse(init.body)])).toEqual([
      ["/api/routines/wake", "PATCH", { execution_mode: "script" }], ["/api/routines/wake", "PATCH", { execution_mode: "channel" }],
    ]);
  });

  it("explains a failed run and shows its output, diagnostics and duration", async () => {
    const row = routine("broken", "enabled");
    api.getRoutines.mockResolvedValue([row]);
    api.getRoutineRuns.mockResolvedValue([{
      id: "failed", routine_id: row.id, status: "failed", action: "agent", error: "routine_tick_exception",
      started_at: "2026-12-27T00:00:00Z", finished_at: "2026-12-27T00:01:05Z", result_json: { script_ref: "broken.js" },
      discord_log_sections: { outcome: "마무리 진단", started: "시작 진단" }, discord_log_error: null,
    }]);
    await mount();
    await act(async () => container.querySelector<HTMLButtonElement>("[data-row=broken]")!.click());
    await flush();
    const details = document.querySelector("[data-testid=routine-run-details]")!.textContent!;
    for (const text of ["스크립트를 실행하다 오류가 나서 멈췄어요", "1분 5초", "broken.js", "시작 진단", "마무리 진단"]) expect(details).toContain(text);
  });

  it.each([
    ["wake check timeout (15s)", "조건 확인 시간이 15초를 넘었어요.", undefined],
    ["routine_answer_failed", "답을 끝내지 못했어요.", undefined],
    ["routine_answer_failed", "답을 만드는 중 오류가 나 같은 대화에서 한 번 다시 시도했지만 끝내지 못했어요.", 1],
  ] as const)("shows the same failure in the list and run details (%s, %s)", async (reason, message, answer_retry_count) => {
    const last_run = { id: "run", status: "failed", result_json: { reason, answer_retry_count } };
    api.getRoutines.mockResolvedValue([{ ...routine("watch", "enabled"), last_result: reason, last_run }]);
    api.getRoutineRuns.mockResolvedValue([{
      ...last_run, routine_id: "watch", error: reason,
      started_at: "2026-12-27T00:00:00Z", finished_at: "2026-12-27T00:00:15Z",
    }]);
    await mount();
    const button = container.querySelector<HTMLButtonElement>("[data-row=watch]")!;
    expect(button.closest("li")!.textContent).toContain(message);
    await act(async () => button.click());
    await flush();
    expect(document.querySelector("[data-testid=routine-run-details]")!.textContent).toContain(message);
  });

  it("shows the skip reason on hover, focus or tap without opening the routine", async () => {
    const last_run = { id: "run", status: "skipped", result_json: { reason: "same_detection" } };
    api.getRoutines.mockResolvedValue([{ ...routine("brief", "enabled"), last_run }]);
    await mount();
    const row = container.querySelector("[data-row=brief]")!.closest("li")!;
    const trigger = row.querySelector<HTMLButtonElement>('button[aria-label="건너뜀"]')!;
    const tip = () => document.querySelector('[role="tooltip"]');
    expect(row.querySelector("details")).toBeNull();
    expect(tip()).toBeNull();
    await act(async () => { trigger.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" })); });
    expect(tip()?.textContent).toBe("새로 감지된 내용이 없어요");
    await act(async () => { trigger.dispatchEvent(new PointerEvent("pointerout", { bubbles: true, pointerType: "mouse" })); });
    expect(tip()).toBeNull();
    await act(async () => trigger.focus());
    expect(trigger.getAttribute("aria-describedby")).toBe(tip()!.id);
    await act(async () => trigger.blur());
    expect(tip()).toBeNull();
    vi.stubGlobal("innerWidth", 390);
    await act(async () => {
      trigger.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "touch" }));
      trigger.click();
    });
    expect(tip()?.textContent).toBe("새로 감지된 내용이 없어요");
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    await act(async () => { document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "touch" })); });
    expect(tip()).toBeNull();

    const reason = "새 보고서가 없어 정리를 건너뛰었어요. ".repeat(12).trim();
    api.getRoutineRuns.mockResolvedValue([{
      ...last_run, id: "previous", routine_id: "brief", started_at: "2026-11-01T00:00:00Z", result_json: { reason },
    }]);
    await act(async () => row.querySelector<HTMLButtonElement>("[data-row]")!.click());
    await flush();
    const dialog = document.querySelector('[role="dialog"]')!;
    const previous = dialog.querySelector<HTMLButtonElement>('[data-testid="routine-run-history"] button[aria-label="건너뜀"]')!;
    await act(async () => previous.click());
    expect(dialog.querySelector('[role="tooltip"]')?.textContent).toBe(reason);
  });

  it("shows screen wait instead of running and locks edits while the same run is held", async () => {
    api.getRoutines.mockResolvedValue([{
      ...routine("held", "paused"), pause_reason: "screen", in_flight_run_id: "waiting",
    }]);
    await mount();
    await act(async () => container.querySelector<HTMLButtonElement>("li button[aria-expanded]")!.click());
    const row = container.querySelector<HTMLButtonElement>("[data-row=held]")!;
    expect(row.textContent).toContain("화면 대기");
    expect(switchOf("held").disabled).toBe(true);
    await act(async () => row.click());
    const detail = document.querySelector("[data-testid=routine-detail]")!;
    expect(detail.textContent).toContain("화면 대기");
    expect(detail.textContent).not.toContain("루틴 수정");
  });

  it("pauses at once, locks only that switch, then reloads the list and the detail follows", async () => {
    api.getRoutines
      .mockResolvedValueOnce([routine("rt-a", "enabled"), routine("rt-b", "enabled"), routine("rt-c", "detached")])
      .mockResolvedValue([routine("rt-a", "paused"), routine("rt-b", "enabled"), routine("rt-c", "detached")]);
    const request = deferred<{ ok: boolean; routine_id: string }>();
    api.pauseRoutine.mockReturnValue(request.promise);
    await mount();

    expect(switchOf("rt-c")).toBeNull();
    await act(async () => container.querySelector<HTMLButtonElement>("li button[aria-expanded]")!.click());
    expect(switchOf("rt-c").disabled).toBe(true);
    expect(switchOf("rt-c").getAttribute("aria-label")).toContain("분리된 루틴이라 켜고 끌 수 없어요");
    await act(async () => container.querySelector<HTMLButtonElement>("[data-row='rt-a']")!.click());
    const pane = () => document.querySelector("[role='dialog'] [data-testid='routine-detail']")!;
    expect(pane().textContent).toContain("켜짐");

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

    await act(async () => container.querySelector<HTMLButtonElement>("li button[aria-expanded]")!.click());
    expect(switchOf("rt-b").checked).toBe(false);
    await act(async () => switchOf("rt-b").click());
    await flush();
    expect(api.resumeRoutine).toHaveBeenCalledWith("rt-b");
    expect(switchOf("rt-b").checked).toBe(false);
    expect(switchOf("rt-b").disabled).toBe(false);
    expect(document.body.textContent).toContain("작업 rt-b 다시 켜지 못했어요.");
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

  it("shows historical results without exposing retired run placement", async () => {
    const row = routine("history", "enabled");
    api.getRoutines.mockResolvedValue([row]);
    api.getRoutineRuns.mockResolvedValue([
      { id: "legacy", routine_id: row.id, status: "succeeded", started_at: row.created_at,
        finished_at: null, error: null, result_json: { outcome_summary: "이전 실행 성공" },
        run_spec: { placement: { execution_instance_id: "historical-instance", fallback_reason: "placement_inactive" } } },
      { id: "current", routine_id: row.id, status: "failed", started_at: row.created_at,
        finished_at: null, error: "현재 실행 실패", result_json: null },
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
  });

  const enT: TFunction = (translations) => translations.en;
  const timeline = () => container.querySelector<HTMLElement>("[data-testid='routines-run-window'], [data-testid='routines-scheduled-runs']")!;
  const scale = (label: string) => act(async () =>
    Array.from(timeline().querySelectorAll<HTMLButtonElement>("[role='radio']")).find((el) => el.textContent?.trim() === label)!.click());
  async function mountEnglish(rows: RoutineRecord[]) {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date("2026-12-01T01:00:00Z"));
    api.getRoutines.mockResolvedValue(rows.map(row => ({ ...row, script_description: null })));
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
    await act(async () => container.querySelector<HTMLButtonElement>("li button[aria-expanded]")!.click());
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
