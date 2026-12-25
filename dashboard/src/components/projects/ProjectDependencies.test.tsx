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
  depends_on, body: "", acceptance: [], stages: [{ attempt: 1, evidence: ["check"], dispatch_id: id }],
});
const fixture = () => [task("A"), task("B"), task("C", ["A"]), task("D", ["B"])];
let items = fixture();
let root: Root;
let container: HTMLDivElement;
let client: QueryClient;
const more = vi.fn();
const calls: string[] = [];
const buttons = () => [...container.querySelectorAll("button")];
const button = (name: string) => buttons().find((b) => (b.getAttribute("aria-label") ?? b.textContent) === name)!;
const click = (name: string) => act(async () => button(name).click());
const settle = () => act(async () => { await vi.advanceTimersByTimeAsync(20); });
const edges = () => [...container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')].map((el) => el.getAttribute("aria-label"));
const select = async (edge: string) => {
  const input = container.querySelector<HTMLInputElement>(`input[aria-label="${edge}"]`);
  expect(input, `연결 목록에서 ${edge} 선택`).toBeTruthy();
  await act(async () => input!.click());
};
const show = async (cursor: string | null = null, selectedId: string | null = null, control: "running" | "stopped" = "running") => {
  const project = projectFixture({ control, counts: { total: items.length, active: items.length, done: 0, todo: 0, waiting: 0 } });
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
  vi.useRealTimers();
});

it("ties A→C and B→D without crossing identities or writing to the running project", async () => {
  await show();
  expect(calls).toEqual([]);
  await act(async () => button("의존선 보기")?.click());
  await settle();
  await act(async () => button("선 묶기")?.click());
  await select("A → C");
  await select("B → D");
  await click("2개 묶기");
  await click("오른쪽");
  expect(edges()).toEqual(["A → C", "B → D"]);
  expect(container.textContent).toContain("2/2");
  expect(calls.filter((call) => !call.startsWith("GET /api/projects/p1/items/"))).toEqual([]);
});
