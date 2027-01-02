// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { CalendarEntry, CalendarSourceName } from "../../api/personal";
import MyTasksPage from "../tasks/MyTasksPage";
import CalendarPage from "./CalendarPage";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const entry = (source: CalendarSourceName, title: string): CalendarEntry => ({
  id: `${source}:1`, source, title, editable: source === "manual", revision: source === "manual" ? 1 : null, description: "", all_day: true,
  starts_at: null, ends_at: null, start_date: "2026-12-23", end_date: "2026-12-24", time_zone: "Asia/Seoul",
  workspace_id: null, project_id: null, url: null, updated_at: "2026-12-23T00:00:00Z",
});
const task = (title: string, sync_state: string, sync_error: string | null) => ({
  id: title, title, sync_state, sync_error, list_id: "l", notes: "", due_at: null, completed: false, completed_at: null, revision: 1, updated_at: "2026-12-23T00:00:00Z",
});
const OK = { status: "ok", as_of: null, error: null };
const TITLES: Record<CalendarSourceName, string> = { manual: "정기 점검", google: "치과 예약", release_note: "릴리스 노트" };

let server: { authenticated: boolean; approved: boolean; failing: string | null };
let writes: Array<{ path: string; body: Record<string, unknown> }>;
let pairings: number;
let taskReads: number;
let client: QueryClient;
let root: Root;
let container: HTMLDivElement;

function respond(method: string, url: URL, body: Record<string, unknown>): [number, unknown] {
  const refusal = (reason: string): [number, unknown] => [403, { error: reason, context: { reason } }];
  if (url.pathname.startsWith("/api/user-session/pairings")) {
    if (method === "POST") pairings += 1;
    return [200, { pairing: { pairing_id: "p", display_code: "42", state: server.approved ? "approved" : "pending", dm_state: "sent" } }];
  }
  if (url.pathname === "/api/user-session") {
    if (method === "POST") server.authenticated = true;
    return [200, { authenticated: server.authenticated }];
  }
  if (method !== "GET") {
    writes.push({ path: url.pathname, body });
    return server.authenticated ? [201, { entry: entry("manual", String(body.title)) }] : refusal("actor_required");
  }
  if (url.pathname === "/api/my-tasks") {
    taskReads += 1;
    const tasks = [task("보내는 일", "pending", null), { ...task("기기에서 바뀐 일", "failed", "changed_on_device"), notes: "sync:2026-12-23:2\n준비물 챙기기" }];
    return server.authenticated ? [200, { tasks, lists: [{ id: "l", name: "집" }], sources: { reminders: OK }, next_cursor: null }] : refusal("owner_required");
  }
  const source = url.searchParams.get("source") as CalendarSourceName;
  if (source === server.failing) return [400, { error: "failed" }];
  const last = url.searchParams.get("cursor") === "a&b";
  return [200, { entries: last ? [entry(source, TITLES[source])] : [], sources: { manual: OK, google: OK, release_note: OK }, next_cursor: last ? null : "a&b" }];
}

beforeEach(() => {
  server = { authenticated: true, approved: false, failing: null };
  client = new QueryClient();
  writes = [];
  pairings = 0;
  taskReads = 0;
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const [status, body] = respond(init.method ?? "GET", new URL(path, "http://localhost"), init.body ? JSON.parse(String(init.body)) : {});
    await new Promise((resolve) => setTimeout(resolve, 5));
    return new Response(JSON.stringify(body), { status });
  });
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const until = (check: () => void) => vi.waitFor(async () => {
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 5)); });
  check();
}, { timeout: 4_000, interval: 10 });
const shown = (text: string) => until(() => expect(document.body.textContent).toContain(text));
const labels = () => [...document.querySelectorAll('[role="dialog"] button')].map((button) => button.textContent);
const press = async (name: string) => {
  const button = [...document.querySelectorAll("button")].reverse().find((item) => item.textContent === name)!;
  await act(async () => button.click());
};
const render = (path: string, page: React.ReactNode) => act(async () => root.render(
  <QueryClientProvider client={client}><MemoryRouter initialEntries={[path]}>{page}</MemoryRouter></QueryClientProvider>,
));
const calendar = <CalendarPage isKo isMobileViewport={false} wsConnected />;

it.each(["manual", "google", "release_note"] as const)("keeps the other calendar sources working when %s fails", async (failing) => {
  server.failing = failing;
  await render("/calendar?day=2026-12-23", calendar);
  await shown("최신 내용을 불러오지 못했어요");
  for (const [source, title] of Object.entries(TITLES)) {
    if (source !== failing) await shown(title);
  }
});

it("offers edit and delete for a manual record but not for a Google event", async () => {
  await render("/calendar?day=2026-12-23&entry=google:1", calendar);
  await shown("여기서는 보기만 할 수 있어요");
  expect(labels()).not.toContain("수정");
  await act(async () => root.unmount());
  root = createRoot(container);
  await render("/calendar?day=2026-12-23&entry=manual:1", calendar);
  await until(() => expect(labels()).toEqual(expect.arrayContaining(["수정", "삭제"])));
});

it("saves a record once the device is connected, without asking to write it again", async () => {
  server.authenticated = false;
  await render("/calendar?day=2026-12-23", calendar);
  await press("기록 추가");
  const title = document.querySelector<HTMLInputElement>('[data-testid="calendar-entry-form"] input')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(title, "백업 확인");
    title.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await press("저장");
  await shown("42");
  server.approved = true;
  document.dispatchEvent(new Event("visibilitychange"));
  await until(() => expect(document.querySelector('[data-testid="calendar-entry-form"]')).toBeNull());
  expect(writes).toHaveLength(2);
  expect(writes[1]).toEqual(writes[0]);
  expect(writes[1].body).toMatchObject({ title: "백업 확인", all_day: true, start_date: "2026-12-23", end_date: "2026-12-24" });
});

it("keeps one pairing request while the task list refetches, then shows how each task synced", async () => {
  server.authenticated = false;
  await render("/my-tasks", <MyTasksPage isKo wsConnected />);
  await shown("이 기기를 먼저 연결해 주세요");
  await press("이 기기 연결");
  await shown("42");
  const code = document.querySelector('[data-testid="connect-code"]')!;
  const before = taskReads;
  window.dispatchEvent(new Event("pcd-ws-reconnected"));
  await until(() => {
    expect(taskReads).toBeGreaterThan(before);
    expect(client.isFetching()).toBe(0);
  });
  expect(code.isConnected).toBe(true);
  expect(pairings).toBe(1);
  server.approved = true;
  document.dispatchEvent(new Event("visibilitychange"));
  await shown("기기에 반영하는 중이에요");
  await shown("기기에서 먼저 바뀌어 기기 내용을 남겼어요");
  expect(document.body.textContent).not.toContain("sync:2026-12-23:2");
  await act(async () => [...document.querySelectorAll("button")].find((item) => item.textContent?.includes("준비물"))!.click());
  expect(document.querySelector("textarea")!.value).toBe("sync:2026-12-23:2\n준비물 챙기기");
});

it("closes only the open list or confirmation on Escape and keeps what was typed", async () => {
  await render("/my-tasks", <MyTasksPage isKo wsConnected />);
  await shown("준비물 챙기기");
  await act(async () => [...document.querySelectorAll("button")].find((item) => item.textContent?.includes("준비물"))!.click());
  const notes = document.querySelector("textarea")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(notes, "우유도 사기");
    notes.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const escape = () => act(async () => {
    document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  });
  const list = document.querySelector<HTMLElement>('[role="combobox"]')!;
  for (const focused of [list, notes]) {
    await act(async () => list.click());
    focused.focus();
    expect(document.querySelector('[role="listbox"]')).not.toBeNull();
    await escape();
    expect(document.querySelector('[role="listbox"]')).toBeNull();
  }
  await press("삭제");
  expect(document.querySelector("dialog[open]")).not.toBeNull();
  await escape();
  await until(() => expect(document.querySelector("dialog")).toBeNull());
  expect(document.querySelector("textarea")).toBe(notes);
  expect(notes.value).toBe("우유도 사기");
  for (const keep of [escape, () => press("계속 편집")]) {
    await escape();
    await shown("저장하지 않은 내용이 있어요.");
    await keep();
    await until(() => expect(document.querySelector("dialog")).toBeNull());
    expect(document.querySelector("textarea")!.value).toBe("우유도 사기");
  }
  await escape();
  await press("버리고 나가기");
  await until(() => expect(document.querySelector("textarea")).toBeNull());
  expect(writes).toEqual([]);
});

it("asks before dropping a record being written, and closes an untouched one at once", async () => {
  await render("/calendar?day=2026-12-23", calendar);
  await shown("정기 점검");
  await press("기록 추가");
  await press("취소");
  await until(() => expect(document.querySelector("textarea")).toBeNull());
  await press("기록 추가");
  const title = document.querySelector<HTMLInputElement>('[role="dialog"] input')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(title, "치과");
    title.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await press("취소");
  await shown("저장하지 않은 내용이 있어요.");
  await press("계속 편집");
  expect(title.value).toBe("치과");
  await press("취소");
  await press("버리고 나가기");
  await until(() => expect(document.querySelector("textarea")).toBeNull());
  expect(writes).toEqual([]);
});

it("returns keyboard focus to the manual record's Edit button after cancel or save", async () => {
  const originalFocus = HTMLElement.prototype.focus;
  const focusSpy = vi.spyOn(HTMLElement.prototype, "focus").mockImplementation(function (this: HTMLElement, options) {
    const modal = document.querySelector("dialog[open]");
    if (modal && !modal.contains(this)) return;
    originalFocus.call(this, options);
  });
  try {
    await render("/calendar?day=2026-12-23&entry=manual:1", calendar);
    const edit = () => [...document.querySelectorAll<HTMLButtonElement>('[data-testid="calendar-entry-detail"] button')].find((button) => button.textContent === "수정");
    await until(() => expect(edit()).toBeTruthy());
    await press("수정");
    await press("취소");
    await until(() => expect(document.activeElement).toBe(edit()));
    await press("수정");
    const title = document.querySelector<HTMLInputElement>('[data-testid="calendar-entry-form"] input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(title, "임시 변경");
      title.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await press("취소");
    await press("버리고 나가기");
    await until(() => {
      expect(document.querySelector("dialog[open]")).toBeNull();
      expect(document.activeElement).toBe(edit());
    });
    expect(writes).toEqual([]);
    await press("수정");
    await press("저장");
    await until(() => expect(document.activeElement).toBe(edit()));
    expect(writes).toHaveLength(1);
  } finally {
    focusSpy.mockRestore();
  }
});
