// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter, useLocation } from "react-router";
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
const server = { items: [] as ProjectItem[], stages: stages() as Array<Record<string, unknown>>, revision: 3, detail: {} as object, fails: "", put: null as Reply | null, hold: null as Promise<void> | null };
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
  if (url === "/api/project-timeline") {
    const end = Date.parse("2026-12-25T18:00:00Z");
    const at = (minutes: number) => new Date(end - minutes * 60_000).toISOString();
    const run = (round: number, start: number, stop: number) => ({
      id: String(round), round, repeats: true, name: "구현", start: at(start), end: at(stop), outcome: "passed",
    });
    const item = { project_id: "p1", id: "fix", title: "[ui] 이름 고치기", status: "done", first_at: at(180), last_at: at(20), runs: [run(1, 180, 160), run(2, 40, 20)] };
    return [200, { items: [item, { ...item, id: "other", title: "동시 작업", status: "running", first_at: at(50), last_at: at(10), runs: [run(1, 50, 10)] },
      { ...item, id: "quiet", title: "시작 전 일감", first_at: null, last_at: null, runs: [] }] }];
  }
  if (url === "/api/projects") return [200, { projects: [project()], next_cursor: null }];
  if (url === "/api/projects/p1") return [200, { project: project() }];
  if (url === "/api/projects/p1/items") {
    const stage = new URLSearchParams(query).get("board_stage");
    return [200, { items: server.items.filter((item) => item.board_stage === stage), sources: project().sources, next_cursor: null }];
  }
  if (url.startsWith("/api/projects/p1/items/")) {
    await server.hold;
    const item = server.items.find((known) => url.endsWith(`/${known.id}`));
    return item ? [200, { item: { ...item, body: "", acceptance: [], stages: [], depends_on: [], ...server.detail } }] : [404, { error: "none" }];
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
  return <><ProjectsPage language="ko" /><output>{useLocation().search}</output></>;
}

let client: QueryClient;
const show = (connected = true) => act(async () => root.render(
  <QueryClientProvider client={client}><MemoryRouter initialEntries={["/projects?id=p1"]}><Shell connected={connected} /></MemoryRouter></QueryClientProvider>,
));

beforeEach(async () => {
  vi.useFakeTimers({ now: new Date("2026-12-20T03:00:00Z") });
  calls = [];
  Object.assign(server, { items: [projectItemFixture({ id: "a" }), projectItemFixture({ id: "b" })], stages: stages(), revision: 3, detail: {}, fails: "", put: null, hold: null });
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

it("moves the card, phase and start time together when a new revision arrives", async () => {
  expect(columns()).toEqual({ 구현: ["a", "b"] });
  let release = () => {};
  server.hold = new Promise((resolve) => { release = resolve; });
  server.items = [projectItemFixture({ id: "a", revision: 2, board_stage: "review", phases: [{ stage: "review", kind: "reviewing", round: 1 }], stage_entered_at: "2026-12-20T02:30:00Z", title: "새 제목" }), server.items[1]];
  await change("project_item", "a", 2, { board_stage: "review" });
  await settle();
  expect(columns()).toEqual({ 구현: ["a", "b"] });
  release();
  await settle();
  expect(columns()).toMatchObject({ 구현: ["b"], 리뷰: ["a"] });
  const moved = container.querySelector('[data-board-card="a"]')!;
  expect(moved.querySelector("time")?.dateTime).toBe("2026-12-20T02:30:00Z");
  expect(moved.textContent).toContain("심사 중");
  expect(container.querySelector('[data-board-card="a"]')?.textContent).toContain("새 제목");

  server.items = [server.items[0], projectItemFixture({ id: "b", revision: 5, board_stage: "$done", status: "done" })];
  await change("project_item", "b", 4, { board_stage: "review" });
  await settle();
  expect(columns()).toEqual({ 리뷰: ["a"], 끝남: ["b"] });
});

it("rereads moving items once a minute, then reads nothing until something changes or the socket is down", async () => {
  server.items = server.items.map((item) => ({ ...item, status: "done", board_stage: "$done" }));
  await settle(61_000);
  expect(columns()).toEqual({ 끝남: ["a", "b"] });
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
  expect(Object.keys(columns())).toEqual(["만들기"]);
  await act(async () => button("빈 단계 3개 보기").click());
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
  expect(document.body.textContent).toContain("일감 내용을 불러오지 못했어요.");
  expect(columns()).toMatchObject({ 구현: ["a", "b"] });
  await act(async () => container.querySelector<HTMLElement>('[data-board-card="b"]')!.click());
  await settle();
  expect(document.body.textContent).not.toContain("일감 내용을 불러오지 못했어요.");
});

const step = (id: string, state: string, attempt = 1) => ({ id, key: "one", state, attempt, started: attempt > 0, run_id: null, thread: null });
const openItem = async (patch: Partial<ProjectItem>, detail: object) => {
  server.items = [projectItemFixture({ id: "a", title: "issue-11376 설계 리뷰(884e2c0a1f): 대시보드", ...patch })];
  server.detail = detail;
  await act(async () => client.invalidateQueries());
  await settle();
  await act(async () => container.querySelector<HTMLElement>('[data-board-card="a"]')!.click());
  await settle();
};
const shown = (id: string) => document.querySelector(`[data-testid="${id}"]`)?.textContent ?? null;
const folds = () => [...document.querySelectorAll<HTMLButtonElement>('[data-testid="project-item"] h3 button')];

const phase = (kind: string, stage = "implement", round = 1) => ({ kind, stage, round });

it.each<[string, string, Partial<ProjectItem>, object[], string, string | null, string | null]>([
  ["고치는 중 (2번째)", "fixing", {}, [step("implement", "started", 2), step("review", "waiting", 0)], "리뷰", null, "단계0/2"],
  ["심사 중", "reviewing", { board_stage: "review" }, [step("implement", "passed"), step("review", "started")], "끝남", null, "단계1/2"],
  ["자리 기다림", "seat", { pending: { reason: "seat", stage: "review", text: "시작할 자리가 나기를 기다려요" } }, [step("implement", "passed"), step("review", "reserved", 0)],
    "리뷰", "시작할 자리가 나기를 기다려요", "단계1/2"],
  ["앞선 일감 기다림", "needs", { status: "waiting", board_stage: "$todo", pending: { reason: "needs", stage: null, text: "앞선 일감을 기다려요 · #1" } }, [],
    "시작 전", "앞선 일감을 기다려요 · #1", null],
  ["시험 결과 기다림", "result", { pending: { reason: "result", stage: "implement", text: "시험 결과를 기다려요" } }, [step("implement", "started")],
    "끝남", "시험 결과를 기다려요", "단계0/1"],
  ["사용자 답변 기다림", "user_reply", { pending: { reason: "user_reply", stage: "implement", text: "사용자의 답변을 기다려요" } }, [step("implement", "started")],
    "답변을 받으면 이어서 해요", "사용자의 답변을 기다려요", "단계0/1"],
  ["코디 확인 기다림", "coord", { pending: { reason: "coord", stage: "review", text: "코디의 확인을 기다려요" } }, [],
    "리뷰", "코디의 확인을 기다려요", null],
  ["담당자 확인 기다림", "review", { status: "needs_decision", waiting: { reason: "agent_question", text: "담당 에이전트: ada", decision_request_id: null }, pending: { reason: "review", stage: null, text: "담당 에이전트의 판단을 기다려요" } }, [step("implement", "needs_decision")],
    "구현", "담당 에이전트의 판단을 기다려요", "단계0/1"],
  ["확인 기다림", "approval", { waiting: { reason: "approval", text: "배포본 953881cdd 위에서 이대로 진행할까요?", decision_request_id: "d-1" } }, [step("implement", "started"), step("review", "needs_decision")],
    "답을 고르면 이어서 해요 · 결정 열기", "배포본 커밋 위에서 이대로 진행할까요?", "단계0/2"],
  ["보류 중", "hold", { status: "waiting", waiting: { reason: "hold", text: "배포를 기다려요", decision_request_id: null, condition: { kind: "after", at: "2026-12-27T00:00:00Z" } } }, [step("implement", "waiting", 0)],
    "12월 27일 09:00부터 이어서 해요", "배포를 기다려요", "단계0/1"],
  ["실패", "failed", { status: "failed", waiting: { reason: "failed", text: "시험이 통과하지 못했어요", decision_request_id: null } }, [step("implement", "failed")],
    "다시 할지 취소할지 에이전트에게 알려 주세요", "시험이 통과하지 못했어요", "단계0/1"],
  ["준비 안 됨", "draft", { status: "draft", board_stage: "$todo" }, [step("implement", "waiting", 0)], "완료 기준을 적으면 시작해요", null, "단계0/1"],
  ["끝남", "done", { status: "done", board_stage: "$done" }, [step("implement", "waiting", 0)], "더 할 일이 없어요", null, null],
  ["취소됨", "cancelled", { status: "cancelled", board_stage: "$done" }, [step("implement", "passed"), step("review", "cancelled")], "더 할 일이 없어요", null, "단계1/2"],
])("says what an item is, where it stands and what comes next: %s", async (label, kind, patch, stages, next, why, summary) => {
  await openItem({ ...patch, phases: [phase(kind, patch.board_stage, 2)] }, { stages });
  expect(container.querySelector('[data-board-card="a"] [data-status-chip]')?.textContent).toBe(label);
  expect(["item-title", "item-now", "item-next", "item-why"].map(shown)).toEqual(["#11376 설계 리뷰: 대시보드", label + "09:00부터 · 3시간", next, why]);
  expect(folds().map((fold) => fold.textContent)).toEqual(summary ? [summary] : []);
});

it("keeps parallel review and CI on the server clock and shows elapsed times for completed stages", async () => {
  const phases = [phase("reviewing", "review"), phase("checking", "ci")];
  const stages = [{ ...step("implement", "passed"), duration_ms: 122000 }, step("review", "reserved"), step("ci", "started")];
  await openItem({ board_stage: "review", phases, stage_entered_at: "2026-12-20T02:53:00Z" }, { stages });
  expect(columns()).toEqual({ 리뷰: ["a"] });
  expect(shown("item-now")).toBe("심사 중 · 자동 검사 중11:53부터 · 7분");
  await settle(60_000);
  expect(shown("item-now")).toBe("심사 중 · 자동 검사 중11:53부터 · 8분");
  expect(container.querySelector('[data-board-card="a"] time')?.textContent).toBe("11:53부터 · 8분");
  await act(async () => folds()[0].click());
  expect(document.querySelector('[data-testid="project-item"] li')?.textContent).toContain("통과 · 2분 2초");
  Object.assign(server.items[0], { phases: [phase("reviewing", "review")], revision: 2, stage_entered_at: "2026-12-20T03:01:00Z" });
  await change("project_item", "a", 2);
  await settle();
  expect(shown("item-now")).toBe("심사 중12:01부터 · 1분 미만");
});

it("keeps the details folded and opens each with one press as headings and lists", async () => {
  const body = "> **내 부탁** 2026-12-26 — 한눈에 보이게\n\n<!-- adk-stage:start -->\n기계용 표시\n<!-- adk-stage:end -->\n<details><summary>자세히</summary>\n\n- 첫째\n</details>";
  const unasked = { reason: "review", stage: null, text: "담당 에이전트의 판단을 기다려요" };
  await openItem({ status: "needs_decision", phases: [phase("review")], pending: unasked }, { body, acceptance: [{ id: "c1", text: "한 줄 기준" }], stages: [step("implement", "needs_decision")] });
  const panel = document.querySelector('[data-testid="project-item"]')!;
  expect(folds().map((fold) => [fold.textContent, fold.getAttribute("aria-expanded")])).toEqual([["단계0/1", "false"], ["완료 기준1", "false"], ["이슈 본문", "false"]]);
  expect(panel.querySelector("header p")?.textContent).toBe("한눈에 보이게");
  expect(panel.querySelector("li")).toBeNull();
  await act(async () => folds().forEach((fold) => fold.click()));
  await settle();
  expect([...panel.querySelectorAll("h2, li")].map((part) => part.textContent)).toEqual(expect.arrayContaining(["구현 · one담당자 확인 기다림", "한 줄 기준", "자세히", "첫째"]));
  expect(panel.textContent).not.toMatch(/기계용 표시|<!--|adk-/);
});

const mountTimeline = async (search: string) => {
  await act(async () => root.render(
    <QueryClientProvider client={client}><MemoryRouter key={search} initialEntries={["/projects" + search]}><Shell connected /></MemoryRouter></QueryClientProvider>,
  ));
  await settle();
};
const timelineSearch = () => container.querySelector("output")!.textContent!;
const click = async (el: HTMLElement) => {
  await act(async () => el.click());
  await settle();
};

it("opens the same period from workspace to retry and back, including a copied item link", async () => {
  const up = () => click([...container.querySelectorAll<HTMLElement>("nav a")].at(-1)!);
  const end = "2026-12-25T18:00:00Z";
  vi.setSystemTime(new Date("2026-12-26T05:00:00Z"));
  await mountTimeline(`?view=timeline&ws=agentdesk&range=6h&end=${end}`);
  expect(button("새 대시보드").textContent).toContain("움직인 시간 1시간");
  expect(container.querySelector('ul[aria-label="범례"]')?.textContent).toContain("2개");
  await click(button("새 대시보드"));
  await click(button("프로젝트 열기"));
  expect(container.textContent).toContain("이 기간에 안 움직인 일감 1개");
  expect(container.textContent).not.toContain("시작 전 일감");
  await click(button("이름 고치기"));
  expect(container.querySelector("ol")?.textContent).toContain("구현 기다림");
  await click(button("일감 열기"));
  const copied = timelineSearch();
  expect(new URLSearchParams(copied).get("focus")).toBe("fix");
  await mountTimeline(copied);
  expect(button("구현 2번째").textContent).toContain("앞서 대기 2시간");
  expect(container.querySelector("dl")?.textContent).toContain("작업40분");
  await up();
  expect(button("이름 고치기")).toBeTruthy();
  await up();
  expect(Object.fromEntries(new URLSearchParams(timelineSearch()))).toEqual({ view: "timeline", ws: "agentdesk", range: "6h", end });
  expect(calls.some(({ path }) => path.startsWith("/api/project-timeline?project=p1&") && new URLSearchParams(path.split("?")[1]).get("from") === "2026-12-25T12:00:00.000Z")).toBe(true);
});

it.each([6, 24])("opens the previous %ih window after a longer live session and restores it from the URL", async (hours) => {
  const span = hours * 3_600_000;
  const opened = Date.parse("2026-12-26T05:00:00Z");
  vi.setSystemTime(opened);
  await mountTimeline(`?view=timeline&ws=agentdesk&range=${hours}h`);
  vi.setSystemTime(opened + span + 3_600_000);
  await settle(61_000);

  const request = () => {
    const last = calls.filter(({ path }) => path.startsWith("/api/project-timeline?")).at(-1)!;
    return new URLSearchParams(last.path.split("?")[1]);
  };
  const end = request().get("from")!;
  expect(Date.parse(end)).toBeGreaterThan(opened);
  await click(button("이전 기간"));
  const copied = timelineSearch();
  expect(new URLSearchParams(copied).get("end")).toBe(end);
  const expected = { from: new Date(Date.parse(end) - span).toISOString(), to: end };
  expect(Object.fromEntries(request())).toMatchObject(expected);
  calls = [];
  await mountTimeline(copied);
  expect(Object.fromEntries(request())).toMatchObject(expected);
});

it("shows work at the window end across all levels without counting later time", async () => {
  vi.setSystemTime(new Date("2026-12-26T05:00:00Z"));
  await mountTimeline("?view=timeline&ws=agentdesk&range=6h&end=2026-12-25T17:40:00Z");
  expect.soft(button("새 대시보드").textContent).toContain("1개 작업 중");
  await click(button("새 대시보드"));
  await click(button("프로젝트 열기"));
  expect.soft(button("이름 고치기").textContent).toContain("끝남");
  expect.soft(button("동시 작업").textContent).toMatch(/30분째.*진행 중/);
  await click(button("동시 작업"));
  await click(button("일감 열기"));
  expect.soft(button("구현 1번째").textContent).toMatch(/30분.*진행 중/);
  expect.soft(container.querySelector("dl")?.textContent).toContain("대기0분");
});
