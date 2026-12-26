// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Project, ProjectItem } from "../../api/projects";
import { useOfflineRecheck } from "../../lib/liveChanges";
import ProjectsPage from "./ProjectsPage";
import { projectFixture, projectItemFixture } from "./projectFixtures";
import { useProjectLive } from "./projectLive";
import { projectKey } from "./projectQueries";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("../../contexts/WorkspaceContext", () => ({ useWorkspaceAgents: () => [] }));

type Reply = [status: number, body: unknown];
type Call = { method: string; path: string; body: any };

const stages = () => [{ id: "implement", name: "구현", run: { agent: "x" } }, { id: "review", name: "리뷰", needs: ["implement"] }];
const server = { items: [] as ProjectItem[], stages: stages() as Array<Record<string, unknown>>, revision: 3, fails: "", put: null as Reply | null, hold: null as Promise<void> | null };
let calls: Call[] = [];
let root: Root;
let container: HTMLDivElement;

function project(): Project {
  const count = (stage: string) => server.items.filter((item) => item.board_stage === stage).length;
  const board = [{ id: "$todo", name: "시작 전", kind: "todo" }, ...server.stages.map(({ id, name }) => ({ id: String(id), name: String(name), kind: "active" })), { id: "$done", name: "끝남", kind: "done" }];
  return projectFixture({ board, pipeline_revision: server.revision, stage_counts: board.map(({ id }) => ({ board_stage: id, count: count(id) })) });
}

async function respond({ method, path, body }: Call): Promise<Reply> {
  const [url, query] = path.split("?");
  if (server.fails && path.includes(server.fails)) return [400, { error: "bad" }];
  if (url === "/api/projects") return [200, { projects: [project()], next_cursor: null }];
  if (url === "/api/projects/p1") return [200, { project: project() }];
  if (url === "/api/projects/p1/items") {
    const stage = new URLSearchParams(query).get("board_stage");
    return [200, { items: server.items.filter((item) => item.board_stage === stage), sources: project().sources, next_cursor: null }];
  }
  if (url.startsWith("/api/projects/p1/items/")) {
    await server.hold;
    const item = server.items.find((known) => url.endsWith(`/${known.id}`));
    return item ? [200, { item: { ...item, body: "", acceptance: [], stages: [], depends_on: [] } }] : [404, { error: "none" }];
  }
  if (method === "PUT") {
    if (server.put) return server.put;
    server.stages = body.definition.stages;
    server.revision += 1;
    return [200, { dry_run: false, revision: server.revision, new_definition_items: 0, old_definition_items: 1 }];
  }
  const written = (revision: number) => ({ id: `r${revision}`, project_id: "p1", revision, actor: "소유자", reason: `이유 ${revision}`, created_at: "2026-12-20T00:00:00Z" });
  if (url.endsWith("/revisions")) return [200, { revisions: [written(server.revision), written(1)] }];
  if (url.endsWith("/revisions/1")) return [200, { pipeline: { ...written(1), definition: { stages: [{ id: "old", name: "옛 단계", run: { tool: "land_pr" } }] } } }];
  return [200, { pipeline: { ...written(server.revision), definition: { release_after: "merge", stages: server.stages } } }];
}

const settle = (ms = 10) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const columns = () => Object.fromEntries([...container.querySelectorAll<HTMLElement>("[data-board-column]")].map((column) => [
  column.getAttribute("aria-label"), [...column.querySelectorAll<HTMLElement>("[data-board-card]")].map((card) => card.dataset.boardCard),
]));
const button = (name: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find((item) => (item.getAttribute("aria-label") ?? item.textContent)?.includes(name))!;
const tab = (name: string) => act(async () => [...container.querySelectorAll<HTMLElement>('[role="tab"]')].find((item) => item.textContent === name)!.click());
const change = (topic: string, id: string, revision: number, hint: unknown = null) => act(async () => window.dispatchEvent(new CustomEvent("pcd-ws-event", {
  detail: { type: "dashboard_changed", payload: { topic, id, project_id: "p1", op: "updated", revision, hint } },
})) as unknown as void);

function Shell({ connected }: { connected: boolean }) {
  useProjectLive();
  useOfflineRecheck(connected);
  return <ProjectsPage language="ko" />;
}

let client: QueryClient;
const show = (connected = true) => act(async () => root.render(
  <QueryClientProvider client={client}><MemoryRouter initialEntries={["/projects?id=p1"]}><Shell connected={connected} /></MemoryRouter></QueryClientProvider>,
));

beforeEach(async () => {
  vi.useFakeTimers();
  calls = [];
  Object.assign(server, { items: [projectItemFixture({ id: "a" }), projectItemFixture({ id: "b" })], stages: stages(), revision: 3, fails: "", put: null, hold: null });
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const call = { method: init.method ?? "GET", path, body: init.body ? JSON.parse(String(init.body)) : undefined };
    calls.push(call);
    const [status, body] = await respond(call);
    return new Response(JSON.stringify(body), { status });
  });
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
  client = new QueryClient();
  await show();
  await settle();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
});

it("shows the issue and line when only part of a project synced", async () => {
  const message = "완료 기준을 확인하세요.\nowner/repo#7 18줄";
  const github = { status: "stale", as_of: null, error: { reason: "github_sync_failed", message } };
  await act(async () => { client.setQueryData(projectKey("p1"), { ...project(), sources: { github } }); });
  await settle();
  expect(container.textContent).toContain("owner/repo#7 18줄");
  expect(columns().구현).toEqual(["a", "b"]);
  await act(async () => { client.setQueryData(projectKey("p1"), project()); });
  await settle();
  expect(container.textContent).not.toContain("owner/repo#7 18줄");
});

it("moves a card when the next revision arrives, before the card itself is read again", async () => {
  expect(columns()).toEqual({ "시작 전": [], 구현: ["a", "b"], 리뷰: [], 끝남: [] });
  let release = () => {};
  server.hold = new Promise((resolve) => { release = resolve; });
  server.items = [projectItemFixture({ id: "a", revision: 2, board_stage: "review", title: "새 제목" }), server.items[1]];
  await change("project_item", "a", 2, { board_stage: "review" });
  await settle();
  expect(columns()).toMatchObject({ 구현: ["b"], 리뷰: ["a"] });
  release();
  await settle();
  expect(container.querySelector('[data-board-card="a"]')?.textContent).toContain("새 제목");

  server.items = [server.items[0], projectItemFixture({ id: "b", revision: 5, board_stage: "$done", status: "done" })];
  await change("project_item", "b", 4, { board_stage: "review" });
  await settle();
  expect(columns()).toMatchObject({ 구현: [], 리뷰: ["a"], 끝남: ["b"] });
});

it("reads nothing while nothing changes, and once a minute only while the socket is down", async () => {
  calls = [];
  await settle(5 * 60_000);
  expect(calls).toEqual([]);
  await show(false);
  await settle(61_000);
  expect(calls.filter((call) => call.path === "/api/projects/p1").length).toBeGreaterThan(0);
  calls = [];
  await show(true);
  await settle(5 * 60_000);
  expect(calls).toEqual([]);
});

it("recovers by itself after a read fails, with no event to wait for", async () => {
  server.fails = "/api/projects/p1/pipeline";
  await tab("파이프라인");
  await settle();
  expect(container.textContent).toContain("파이프라인을 불러오지 못했어요.");
  server.fails = "";
  await settle(61_000);
  expect(container.querySelectorAll("[data-stage-id]")).toHaveLength(2);
  calls = [];
  await settle(5 * 60_000);
  expect(calls).toEqual([]);
});

it("saves stage names and order into the board, keeping every other field of the definition", async () => {
  await tab("파이프라인");
  await settle();
  await act(async () => button("리뷰 위로").click());
  const name = container.querySelector<HTMLInputElement>('[data-stage-id="implement"] input')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(name, "만들기");
    name.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => button("저장").click());
  await settle();
  expect(calls.find((call) => call.method === "PUT")?.body).toMatchObject({
    expected_revision: 3,
    definition: { release_after: "merge", stages: [{ id: "review", name: "리뷰", needs: ["implement"] }, { id: "implement", name: "만들기", run: { agent: "x" } }] },
  });
  await tab("보드");
  await settle();
  expect(Object.keys(columns())).toEqual(["시작 전", "리뷰", "만들기", "끝남"]);
});

it("shows the new definition when someone else saved first", async () => {
  await tab("파이프라인");
  await settle();
  await act(async () => button("리뷰 위로").click());
  server.stages = [{ id: "implement", name: "다른 사람이 바꾼 이름" }, { id: "review", name: "리뷰" }];
  server.revision = 4;
  server.put = [409, { error: "conflict", context: { reason: "pipeline_revision_conflict", current_revision: 4 } }];
  await act(async () => button("저장").click());
  await settle();
  expect([...container.querySelectorAll<HTMLInputElement>("[data-stage-id] input")].map((input) => input.value)).toEqual(["다른 사람이 바꾼 이름", "리뷰"]);
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("저장하지 않았어요");
  expect(button("저장").disabled).toBe(true);
});

it("opens an earlier definition from the history without touching the current one", async () => {
  await tab("파이프라인");
  await settle();
  await act(async () => button("1번째 정의").click());
  await settle();
  const opened = document.querySelector('[data-testid="pipeline-revision"]')!;
  expect(opened.textContent).toContain("이유 1");
  expect(opened.textContent).toContain("옛 단계");
  expect(opened.textContent).toContain("land_pr");
  expect([...container.querySelectorAll<HTMLInputElement>("[data-stage-id] input")].map((input) => input.value)).toEqual(["구현", "리뷰"]);
  expect(calls.every((call) => call.method === "GET")).toBe(true);
});

it("keeps the board usable when one task cannot be read", async () => {
  server.fails = "/items/a";
  await act(async () => container.querySelector<HTMLElement>('[data-board-card="a"]')!.click());
  await settle();
  expect(document.body.textContent).toContain("작업 내용을 불러오지 못했어요.");
  expect(columns()).toMatchObject({ 구현: ["a", "b"] });
  await act(async () => container.querySelector<HTMLElement>('[data-board-card="b"]')!.click());
  await settle();
  expect(document.body.textContent).not.toContain("작업 내용을 불러오지 못했어요.");
});
