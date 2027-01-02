// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ProjectItemPanel } from "./ProjectItemPanel";
import ProjectOrder from "./ProjectOrder";
import ProjectTaskList from "./ProjectTaskList";
import { projectFixture, projectItemFixture } from "./projectFixtures";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("../../contexts/WorkspaceContext", () => ({ useWorkspaceAgents: () => [] }));

const task = (id: string, depends_on: string[] = []) => ({
  ...projectItemFixture({ id, title: id, board_stage: depends_on.length ? "review" : "build" }),
  depends_on, number: null, retryable: false, run_state: null, ready_after: null,
  stages: [{ id: "build", key: id, attempt: 1, run_id: id, state: { evidence: ["check"], dispatch_id: id }, thread: null }],
});
let items = [task("A")];
let project = projectFixture();
let root: Root;
let container: HTMLDivElement;
let client: QueryClient;
const more = vi.fn();
const opened = vi.fn();
const calls: string[] = [];
const buttons = () => [...container.querySelectorAll("button")];
const button = (name: string) => buttons().find((b) => (b.getAttribute("aria-label") ?? b.textContent) === name)!;
const click = (name: string) => act(async () => button(name).click());
const settle = (ms = 20) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const card = (id: string) => container.querySelector<HTMLElement>(`[data-task-id="${id}"]`);
const input = (el: HTMLInputElement, text: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(el, text);
  el.dispatchEvent(new Event("input", { bubbles: true }));
});
const show = async (cursor: string | null = null, selectedId: string | null = null, View: typeof ProjectTaskList | typeof ProjectOrder = ProjectTaskList) => {
  project = projectFixture({ counts: { total: items.length, active: items.length, done: 0, todo: 0, waiting: 0, pending: 0 },
    controls: { event_seq: 1, sessions: 0, unknown: 0, external: 0, unsettled: 0, edit_denied: null, graph_denied: null,
      can_resume: false, can_start: false, stop_modes: [], tasks: items } });
  const cards = items.map(({ depends_on, stages, ...card }) => card);
  await act(async () => root.render(<QueryClientProvider client={client}>
    <View project={project} board={{ items: cards, finishedCursor: cursor, finishedPages: 1 }}
      onOpen={opened} onMoreFinished={more} selectedId={selectedId} today="2026-12-20" language="ko" tr={(ko) => ko} />
  </QueryClientProvider>));
  await settle();
};

beforeEach(() => {
  vi.useFakeTimers();
  client = new QueryClient();
  calls.length = 0;
  more.mockClear();
  opened.mockClear();
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    calls.push(`${init.method ?? "GET"} ${path}`);
    return new Response(JSON.stringify({ users: [] }), { status: 200 });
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

it("lines up linked items by what they wait for and links the most awaited item until another is picked", async () => {
  items = [task("A"), task("B", ["A"]), task("C", ["A", "B", "done"]), task("D", ["done"]), task("E", ["F"]), task("F"),
    { ...task("done"), status: "done" }, { ...task("gone", ["A"]), status: "cancelled" }];
  await show(null, null, ProjectOrder);
  expect(container.textContent).toContain("A 뒤에 2개가 기다려요");
  expect(container.textContent).toContain("이어진 일감 5개 · 따로 가는 일감 1개");
  expect([...container.querySelectorAll("h3")].map((heading) => [heading.textContent, [...heading.parentElement!.querySelectorAll<HTMLElement>("[data-task-id]")].map(({ dataset }) => dataset.taskId)]))
    .toEqual([["먼저2", ["A", "F"]], ["그다음2", ["B", "E"]], ["마지막1", ["C"]]]);
  expect(card("A")!.textContent).toContain("2개가 기다림");
  expect(card("C")!.textContent).toContain("A, B 기다림");
  const links = () => container.querySelectorAll("[data-order-link]").length;
  const near = () => [...container.querySelectorAll<HTMLElement>('[data-near="true"]')].map(({ dataset }) => dataset.taskId);
  expect([links(), near()]).toEqual([2, []]);
  await act(async () => card("A")!.focus());
  expect([links(), near()]).toEqual([2, ["A", "B", "C"]]);
  await act(async () => card("A")!.blur());
  expect([links(), near()]).toEqual([2, []]);
  await act(async () => card("E")!.click());
  expect(opened).toHaveBeenCalledWith("E");
  await show(null, "E", ProjectOrder);
  expect([links(), near()]).toEqual([1, ["F", "E"]]);
  expect(calls.every((call) => call.startsWith("GET "))).toBe(true);
});

it("says so when nothing waits for another item", async () => {
  items = [task("A"), task("B", ["done"]), { ...task("done"), status: "done" }];
  await show(null, null, ProjectOrder);
  expect(container.textContent).toContain("이어진 일감이 없어요.");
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

it("names the upstream repository issue in the task list and next step", async () => {
  const waiting = { reason: "automatic", text: "other/repo#42", decision_request_id: null,
    condition: { kind: "issue_closed", repo: "other/repo", issue_number: 42 } };
  const item = { ...task("wait-upstream"), status: "waiting" as const, waiting, stages: [],
    phases: [{ kind: "needs", stage: "build", round: 1 }] };
  items = [item];
  await show();
  expect(buttons().find((b) => b.dataset.taskId === item.id)?.textContent).toContain("other/repo#42");
  vi.stubGlobal("fetch", async () => Response.json({ item: { ...item, uid: "upstream", body: "", acceptance: [], children: [] } }));
  for (const [language, expected] of [
    ["ko", "other/repo#42가 닫히면 이어서 해요"],
    ["en", "Continues once other/repo#42 closes"],
  ]) {
    await act(async () => root.render(<QueryClientProvider client={client}><MemoryRouter>
      <ProjectItemPanel project={project} id={item.id} listed={item} today="2026-12-20" language={language}
        tr={(ko, en) => language === "ko" ? ko : en} />
    </MemoryRouter></QueryClientProvider>));
    await settle();
    expect(container.querySelector('[data-testid="item-next"]')?.textContent).toBe(expected);
  }
});
