// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import ProjectTaskList from "./ProjectTaskList";
import { projectFixture, projectItemFixture } from "./projectFixtures";
import { itemKey } from "./projectQueries";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("../../contexts/WorkspaceContext", () => ({ useWorkspaceAgents: () => [] }));

const task = (id: string, depends_on: string[] = []) => ({
  ...projectItemFixture({ id, title: id, board_stage: depends_on.length ? "review" : "build" }),
  depends_on, body: "", acceptance: [],
  stages: [{ id: "build", key: id, attempt: 1, run_id: id, state: { evidence: ["check"], dispatch_id: id }, thread: null }],
});
const fixture = () => [task("A"), task("B"), task("C", ["A"]), task("D", ["B"])];
let items = fixture();
let project = projectFixture();
let root: Root;
let container: HTMLDivElement;
let client: QueryClient;
const more = vi.fn();
const calls: string[] = [];
const buttons = () => [...container.querySelectorAll("button")];
const button = (name: string) => buttons().find((b) => (b.getAttribute("aria-label") ?? b.textContent) === name)!;
const click = (name: string) => act(async () => button(name).click());
const settle = (ms = 20) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const open = async () => {
  await click("의존선 보기");
  await settle();
};
const tie = async () => {
  await click("선 묶기");
  await select("A → C");
  await select("B → D");
  await click("2개 묶기");
};
const line = (edge: string) => container.querySelector<SVGPolylineElement>(`[data-connection="${edge}"]`)!;
const path = (edge: string) => line(edge).getAttribute("points")!;
const pointer = (target: Element, type: string, clientX: number, clientY: number, pointerType = "mouse") =>
  act(async () => { target.dispatchEvent(new PointerEvent(type, { pointerType, pointerId: 1, button: 0, clientX, clientY, bubbles: true })); });
const input = (el: HTMLInputElement, text: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(el, text);
  el.dispatchEvent(new Event("input", { bubbles: true }));
});
const edges = () => [...container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')].map((el) => el.getAttribute("aria-label"));
const select = async (edge: string) => {
  const input = container.querySelector<HTMLInputElement>(`input[aria-label="${edge}"]`);
  expect(input, `연결 목록에서 ${edge} 선택`).toBeTruthy();
  await act(async () => input!.click());
};
const show = async (cursor: string | null = null, selectedId: string | null = null, control: "running" | "stopped" = "running") => {
  project = projectFixture({ control, counts: { total: items.length, active: items.length, done: 0, todo: 0, waiting: 0, pending: 0 } });
  const cards = items.map(({ depends_on, stages, ...card }) => card);
  await act(async () => root.render(<QueryClientProvider client={client}>
    <ProjectTaskList project={project} board={{ items: cards, finishedCursor: cursor, finishedPages: 1 }}
      onOpen={vi.fn()} onMoreFinished={more} selectedId={selectedId} language="ko" tr={(ko) => ko} />
  </QueryClientProvider>));
  await settle();
};

beforeEach(() => {
  vi.useFakeTimers();
  items = fixture();
  client = new QueryClient();
  calls.length = 0;
  more.mockClear();
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    calls.push(`${init.method ?? "GET"} ${path}`);
    const item = items.find((row) => path.endsWith("/" + row.id));
    return new Response(JSON.stringify(item ? { item } : { users: [] }), { status: 200 });
  });
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  client.clear();
  localStorage.clear();
  delete document.documentElement.dataset.theme;
  vi.useRealTimers();
});

it("ties A→C and B→D without crossing identities or writing to the running project", async () => {
  await show();
  expect(calls).toEqual([]);
  await open();
  const reads = [...calls];
  const revision = project.pipeline_revision;
  await tie();
  const before = path("A → C");
  await click("오른쪽");
  expect(path("A → C")).not.toBe(before);
  expect(edges()).toEqual(["A → C", "B → D"]);
  expect(container.textContent).toContain("2/2");
  await click("A → C");
  expect([...container.querySelectorAll('[data-highlighted="true"]')].map((el) => el.getAttribute("data-node"))).toEqual(["A", "C"]);
  expect(line("A → C").getAttribute("opacity")).toBe("1");
  expect(Number(line("B → D").getAttribute("opacity"))).toBeLessThan(1);
  await click("타이 해제");
  expect(edges()).toEqual(["A → C", "B → D"]);
  await click("되돌리기");
  expect(button("타이 1")).toBeTruthy();
  await click("초기화");
  expect(button("타이 1")).toBeUndefined();
  await settle(300_000);
  expect(calls).toEqual(reads);
  expect(project.pipeline_revision).toBe(revision);
  expect(calls.every((call) => call.startsWith("GET /api/projects/p1/items/"))).toBe(true);
});

it("keeps two of three stage links tied through regrouping, hidden rows and a neighborhood", async () => {
  await show();
  await open();
  await click("단계별 집계");
  await tie();
  items = [task("E"), task("F", ["E"]), ...items.reverse()];
  await show();
  expect(container.textContent).toContain("2/3");
  const free = path("E → F");
  const tied = path("A → C");
  await click("아래");
  expect(path("E → F")).toBe(free);
  expect(path("A → C")).not.toBe(tied);
  const near = container.querySelector<HTMLSelectElement>('select[aria-label="일감 주변 보기"]')!;
  await act(async () => {
    near.value = "B";
    near.dispatchEvent(new Event("change", { bubbles: true }));
  });
  expect(container.textContent).toContain("전체 2 · 보임 1 · 숨김 1");
  expect(line("A → C")).toBeNull();
  expect(line("B → D")).toBeTruthy();
  const search = container.querySelector<HTMLInputElement>('input[type="search"]')!;
  await input(search, "A");
  expect(container.textContent).toContain("전체 2 · 보임 0 · 숨김 2");
  await input(search, "");
  await act(async () => container.querySelector<HTMLButtonElement>('[data-task-section="active"]')!.click());
  expect(container.textContent).toContain("전체 2 · 보임 0 · 숨김 2");
  expect(edges()).toEqual(["A → C", "B → D", "E → F"]);
});

it("retains unreceived pages, pruning only on complete current details without reviving a deleted member", async () => {
  await show();
  await open();
  await tie();
  await click("오른쪽");
  const d = items.pop()!;
  await show("next");
  await click("전체 연결 보기");
  await click("끝난 일감 더 보기");
  expect(more).toHaveBeenCalledOnce();
  expect(container.textContent).toContain("미확인");
  await click("의존선 닫기");
  await open();
  await click("타이 1");
  expect(container.textContent).toContain("전체 2 · 보임 1 · 숨김 1");
  items.push({ ...d, revision: 2, depends_on: [] });
  await show();
  expect(container.textContent).toContain("미확인");
  await act(async () => { client.setQueryData(itemKey("p1", "D"), items.at(-1)); });
  await settle();
  expect(edges()).toEqual(["A → C"]);
  await click("왼쪽");
  items[3] = { ...d, revision: 3 };
  await act(async () => { client.setQueryData(itemKey("p1", "D"), items[3]); });
  await show();
  await click("되돌리기");
  await click("타이 1");
  expect(container.textContent).toContain("1/2");
});

it("sweeps, previews, cancels and drags in graph coordinates across themes without changing a stopped run", async () => {
  document.documentElement.dataset.theme = "light";
  items[0].status = "failed";
  items[0].phases = [{ kind: "failed", stage: "build", round: 0 }];
  await show(null, null, "stopped");
  await open();
  const snapshot = () => structuredClone({
    project, details: items.map((item) => client.getQueryData(itemKey("p1", item.id))),
    dispatches: items.flatMap(({ stages }) => stages.map(({ state }) => state.dispatch_id)),
  });
  const original = snapshot();
  const reads = [...calls];
  const graph = line("A → C").parentElement!;
  const direct = path("A → C");
  await click("선 묶기");
  await pointer(graph, "pointerdown", 360, 0);
  await pointer(graph, "pointermove", 360, 190);
  await pointer(graph, "pointerup", 360, 190);
  expect(button("2개 묶기").disabled).toBe(false);
  expect(button("타이 1")).toBeUndefined();
  await click("취소");
  expect(path("A → C")).toBe(direct);
  await tie();
  await tie();
  const first = button("타이 1");
  expect(first.classList.contains("size-11")).toBe(true);
  expect(button("타이 2")).toBeTruthy();
  await click("확대");
  await pointer(first, "pointerdown", 325, 130, "touch");
  await pointer(first, "pointermove", 350, 155, "touch");
  await pointer(first, "pointerup", 350, 155, "touch");
  expect(first.style.left).toBe("350px");
  await click("축소");
  expect(first.style.left).toBe("280px");
  const moved = path("A → C");
  await click("원래 선 보기");
  expect(path("A → C")).toBe(direct);
  await click("의존선 닫기");
  document.documentElement.dataset.theme = "dark";
  await open();
  expect(path("A → C")).toBe(moved);
  expect(line("A → C").getAttribute("stroke")).not.toBe(line("B → D").getAttribute("stroke"));
  expect(line("A → C").getAttribute("marker-end")).toBeTruthy();
  await act(async () => button("타이 1").focus());
  await act(async () => { button("타이 1").dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true })); });
  expect(path("A → C")).not.toBe(moved);
  await click("되돌리기");
  expect(path("A → C")).toBe(moved);
  expect(snapshot()).toEqual(original);
  expect(calls).toEqual(reads);
});

it("isolates task scopes and falls back to original lines for damaged or incompatible saved views", async () => {
  await show();
  await open();
  const original = path("A → C");
  await tie();
  const key = Object.keys(localStorage).find((key) => key.includes("project-ties")) ?? localStorage.key(0)!;
  const saved = JSON.parse(localStorage.getItem(key)!);
  const profile = container.querySelector<HTMLInputElement>('input[placeholder="이 브라우저"]')!;
  const switchTo = async (name: string) => {
    await act(async () => profile.focus());
    await input(profile, name);
    await act(async () => profile.blur());
  };
  await switchTo("other");
  expect(button("타이 1")).toBeUndefined();
  await switchTo("");
  expect(button("타이 1")).toBeTruthy();
  await show(null, "A");
  expect(button("타이 1")).toBeUndefined();
  await show();
  expect(button("타이 1")).toBeTruthy();
  for (const bad of ["{", JSON.stringify({ ...saved, version: 99 }), JSON.stringify({ ...saved, ties: [{ ...saved.ties[0], x: "wrong" }] })]) {
    await click("의존선 닫기");
    localStorage.setItem(key, bad);
    await open();
    expect(button("타이 1")).toBeUndefined();
    expect(path("A → C")).toBe(original);
  }
  expect(calls.every((call) => call.startsWith("GET "))).toBe(true);
});

it("orders all unfinished tasks before paging and restores the status list after filtering", async () => {
  const waiting = { reason: "decision", text: "승인 대기", decision_request_id: null };
  items = [
    ...Array.from({ length: 30 }, (_, i) => task(String(i))),
    { ...task("match-later"), priority: "2", waiting },
    { ...task("match-old"), priority: "1", updated_at: "2026-12-18T00:00:00Z" },
    { ...task("match-new"), priority: "1" },
    { ...task("match-next"), priority: "0'", waiting },
    { ...task("match-done"), priority: "0", board_stage: "$done" },
    { ...task("match-now"), priority: "0", updated_at: "2026-12-17T00:00:00Z" },
  ];
  await show();
  const rows = () => buttons().flatMap((b) => b.dataset.taskId ? [b.dataset.taskId] : []);
  const original = rows();
  expect(original).not.toContain("match-now");
  await click("우선순위순");
  const ordered = ["match-now", "match-next", "match-new", "match-old", "match-later"];
  expect(rows().slice(0, 6)).toEqual([...ordered, "0"]);
  const search = container.querySelector<HTMLInputElement>('input[type="search"]')!;
  await input(search, "match");
  expect(rows()).toEqual(ordered);
  await click("확인 필요2");
  expect(rows()).toEqual(["match-next", "match-later"]);
  expect(container.textContent).toContain("승인 대기");
  await click("확인 필요2");
  await input(search, "");
  await click("우선순위순");
  expect(rows()).toEqual(original);
});
