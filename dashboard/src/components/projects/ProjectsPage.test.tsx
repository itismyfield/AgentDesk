// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter, useLocation } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Candidate, Project, ProjectItem, TaskState } from "../../api/projects";
import type { PipelineUse, PipelineUseUpdate } from "../../api/generated/dashboardResponses";
import { useOfflineRecheck } from "../../lib/liveChanges";
import { changeAgent } from "./pipelineDefinition";
import { ItemProgress } from "./ProjectBoard";
import ProjectsPage from "./ProjectsPage";
import { projectFixture, projectItemFixture } from "./projectFixtures";
import { useProjectLive } from "./projectLive";
import { projectKey } from "./projectQueries";
import { findItems } from "./projectView";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("../../contexts/WorkspaceContext", () => ({ useWorkspaceAgents: () => [] }));

type Reply = [status: number, body: unknown];
type Call = { method: string; path: string; body: any };

const stages = () => [
  { id: "implement", name: "구현", run: { agent: "writer", brief: "설계대로 고쳐요" }, outputs: { doc: "data" }, limit: 3, timeout_min: 90 },
  { id: "review", name: "리뷰", run: { tool: "verify", with: { checked: true } }, judges: "implement",
    pass: [{ measure: "errors", op: "<=", value: 4 }], on_fail: "implement", timeout_min: 60 },
];
const roles = { writer: [
  { agent: "build", provider: "claude", model: "a", level: "top" },
  { agent: "build", provider: "codex", model: "b", effort: "high" },
  { agent: "build", provider: "agy", model: "c", level: "small" },
] };
const choice = (value: string, label: string) => ({ value, label, description: label + " 설명" });
const models = [...roles.writer, { agent: "build", provider: "codex", model: "e", effort: "low" }, { agent: "spare", provider: "codex", model: "d" }].map(({ agent, provider, model, effort }: Candidate) => {
  const name = { claude: "Claude", codex: "Codex" }[provider] ?? provider;
  return { ...choice([agent, provider, model, effort].join("/"), `${name} · ${model}`), provider: name, by: { agent, provider, model, effort } };
});
const options = () => ({
  actions: [choice("", "에이전트에게 맡기기"), { ...choice("verify", "결과 검사"), measures: [choice("errors", "오류 수"), choice("warnings", "경고 수")] },
    { ...choice("combine", "합성"), outputs: { video: "data" } }],
  roles: [{ ...choice("writer", "제작"), models }],
  stages: server.stages.map(s => choice(String(s.id), String(s.name))),
  failures: [choice("default", "실패하면")], operators: [choice("==", "같음"), choice("<=", "이하")], booleans: [],
});
const sourceUse = (revision = 12): PipelineUse => ({ name: "공통", project: "origin", revision, stages: ["implement", "review"], bind: {} });
const pairing = () => ({ pairing_id: "pair-1", display_code: "42", state: "pending", dm_state: "sent" });
const server = { pairing: pairing(), uses: [] as PipelineUse[], previousUses: [] as PipelineUse[], updates: [] as PipelineUseUpdate[], source: false, sourcePrivate: false, puts: [] as Reply[], stop: null as Project["control"] | null, stopReason: undefined as string | undefined, folders: {} as Record<string, string>, folderDenied: null as string | null, graphDenied: null as string | null, editDenied: null as string | null, timeline: null as object[] | null, tasks: [] as TaskState[], items: [] as ProjectItem[], stages: stages() as Array<Record<string, unknown>>, previous: stages() as Array<Record<string, unknown>>, revision: 3, detail: {} as object, fails: "", put: null as Reply | null, hold: null as Promise<void> | null, aiHold: null as Promise<void> | null, aiReply: null as Reply | null };
let calls: Call[] = [];
let root: Root;
let container: HTMLDivElement;

function project(): Project {
  const count = (stage: string) => server.items.filter((item) => item.board_stage === stage).length;
  const board = [{ id: "$todo", name: "시작 전", kind: "todo" }, ...server.stages.map(({ id, name }) => ({ id: String(id), name: String(name), kind: "active", shared: server.uses.find(group => group.stages.some(stage => (group.bind[stage] ?? stage) === id))?.name })), { id: "$done", name: "끝남", kind: "done" }];
  return projectFixture({
    board, ...(server.stop && {control: server.stop}), pipeline_revision: server.revision, stage_counts: board.map(({ id }) => ({ board_stage: id, count: count(id) })),
    controls: { event_seq: 1, sessions: 0, unknown: 0, external: 0, unsettled: 0, edit_denied: server.editDenied, graph_denied: server.graphDenied, waiting_reason: server.stopReason,
      can_resume: false, can_start: false, stop_modes: [], tasks: server.tasks },
  });
}

async function respond({ method, path, body }: Call): Promise<Reply> {
  const [url, query] = path.split("?");
  if (url === "/api/user-session/pairings") return [201, { pairing: server.pairing }];
  if (url.startsWith("/api/user-session/pairings/")) return [200, { pairing: server.pairing }];
  if (url === "/api/user-session") return [200, { authenticated: true, user: null, expires_at: null }];
  if (server.fails && path.includes(server.fails)) return [400, { error: "bad" }];
  if (url === "/api/project-timeline") {
    const end = Date.parse("2026-12-25T18:00:00Z");
    const at = (minutes: number) => new Date(end - minutes * 60_000).toISOString();
    const run = (round: number, start: number, stop: number) => ({
      id: String(round), stage_id: "implement", round, repeats: true, name: "구현", start: at(start), end: at(stop), outcome: "passed",
    });
    const item = { project_id: "p1", id: "fix", title: "[ui] 이름 고치기", status: "done", first_at: at(180), last_at: at(20), runs: [run(1, 180, 160), run(2, 40, 20)] };
    return [200, { items: server.timeline ?? [item, { ...item, id: "other", title: "동시 작업", status: "running", first_at: at(50), last_at: at(10), runs: [run(1, 50, 10)] },
      { ...item, id: "asked", title: "물어본 일감", first_at: at(170), last_at: at(50), runs: [{ ...run(1, 170, 50), decision: true }] },
      { ...item, id: "quiet", title: "시작 전 일감", first_at: null, last_at: null, runs: [] }] }];
  }
  if (url === "/api/workspaces") return [200, { workspaces: [{ id: "agentdesk", name: "AgentDesk", order: 0, project_count: 1, decision_agent: "build", nodes: ["studio", "laptop"], worktree_dirs: server.folders, tools: [] }] }];
  if (url === "/api/workspaces/agentdesk") {
    if (server.folderDenied) return [422, { error: server.folderDenied, context: { reason: "worktree_dir_unusable" } }];
    for (const [node, dir] of Object.entries<string | null>(body.worktree_dirs)) {
      const { [node]: _, ...rest } = server.folders;
      server.folders = dir === null ? rest : { ...rest, [node]: dir };
    }
    return [200, { id: "agentdesk", worktree_dirs: server.folders }];
  }
  if (url === "/api/cluster/nodes") return [200, { cluster: { enabled: true, local_instance_id: "studio" }, nodes: [{ instance_id: "studio", hostname: "Studio Mac", capabilities: {} }], session_owner_error: null }];
  const sourceProject = projectFixture({ id: "origin", name: "원본 프로젝트", pipeline_revision: 15, private: server.sourcePrivate,
    ...(server.sourcePrivate ? { owner: { id: "other", name: "다른 사람", color: "#555" } } : {}) });
  if (url === "/api/projects") return [200, { projects: [project(), ...(server.source ? [sourceProject] : [])], next_cursor: null }];
  if (url === "/api/projects/origin") return [200, { project: sourceProject }];
  if (url.startsWith("/api/projects/origin/")) {
    const revision = url.endsWith("/12") ? 12 : 15;
    const written = (n: number) => ({ id: `src${n}`, project_id: "origin", revision: n, actor: "owner", reason: "source", created_at: "2026-12-20T00:00:00Z" });
    if (url.endsWith("/revisions")) return [200, { revisions: [written(15), written(12)] }];
    return [200, { pipeline: { ...written(revision), definition: { stages: stages() } } }];
  }
  if (url === "/api/projects/p1") return [200, { project: project() }];
  if (url === "/api/projects/p1/items") {
    const stage = new URLSearchParams(query).get("board_stage");
    return [200, { items: server.items.filter((item) => item.board_stage === stage), sources: project().sources, next_cursor: null }];
  }
  if (url.startsWith("/api/projects/p1/items/")) {
    await server.hold;
    const item = server.items.find((known) => url.endsWith(`/${known.id}`));
    return item ? [200, { item: { ...item, body: "", acceptance: [], stages: [], depends_on: [], children: [], ...server.detail } }] : [404, { error: "none" }];
  }
  if (url === "/api/projects/pipeline/draft") {
    await server.aiHold;
    if (server.aiReply) return server.aiReply;
    const definition = { roles: { reviewer: [roles.writer[0]] }, stages: [
      { ...stages()[0], run: { agent: "reviewer", brief: "새 지시" }, timeout_min: 10 },
      { id: "new", name: body.goal === "이전 요청" ? "늦은 응답" : "새 단계", run: { tool: "combine" }, needs: ["implement"] },
    ] };
    const draftOptions = { ...options(), roles: [...options().roles, { ...choice("reviewer", "검토"), models }] };
    return [200, { definition, options: draftOptions, revision: body.expected_revision }];
  }
  if (method === "PUT") {
    if (server.put) return server.put;
    if (server.puts.length) {
      const reply = server.puts.shift()!;
      if (reply[0] === 200 && !body.dry_run) {
        const result = reply[1] as { revision: number; definition: { stages: Array<Record<string, unknown>> }; uses: PipelineUse[] };
        server.stages = result.definition.stages; server.revision = result.revision; server.uses = result.uses; server.updates = [];
      }
      return reply;
    }
    if (body.dry_run) return [200, { dry_run: true, revision: server.revision }];
    server.stages = body.definition.stages;
    server.revision += 1;
    return [200, { dry_run: false, revision: server.revision, new_definition_items: 0, old_definition_items: 1 }];
  }
  const written = (revision: number) => ({ id: `r${revision}`, project_id: "p1", revision, actor: "소유자", reason: `이유 ${revision}`, created_at: "2026-12-20T00:00:00Z", uses: revision === 2 ? server.previousUses : revision === server.revision ? server.uses : [] });
  if (url.endsWith("/revisions")) return [200, { revisions: [written(server.revision), written(2), written(1)] }];
  if (url.endsWith("/revisions/2")) return [200, { pipeline: { ...written(2), definition: { stages: server.previous } } }];
  if (url.endsWith("/revisions/1")) return [200, { pipeline: { ...written(1), definition: { stages: [{ id: "old", name: "옛 단계", run: { tool: "land_pr" } }] } } }];
  return [200, { updates: server.updates, options: options(), pipeline: { ...written(server.revision), definition: { release_after: "implement", roles, stages: server.stages } } }];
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

function Shell({ connected, language }: { connected: boolean; language: "ko" | "en" }) {
  useProjectLive();
  useOfflineRecheck(connected);
  return <><ProjectsPage language={language} wsConnected={connected} /><output>{useLocation().search}</output></>;
}

let client: QueryClient;
const show = (connected = true, entry = "/projects?id=p1", language: "ko" | "en" = "ko") => act(async () => root.render(
  <QueryClientProvider client={client}><MemoryRouter key={entry} initialEntries={[entry]}><Shell connected={connected} language={language} /></MemoryRouter></QueryClientProvider>,
));

beforeEach(async () => {
  vi.useFakeTimers({ now: new Date("2026-12-20T03:00:00Z") });
  calls = [];
  Object.assign(server, { pairing: pairing(), uses: [], previousUses: [], updates: [], source: false, sourcePrivate: false, puts: [], folders: { studio: "/Volumes/Work/trees" }, folderDenied: null, stop: null, stopReason: undefined, graphDenied: null, editDenied: null, timeline: null, tasks: [], items: [projectItemFixture({ id: "a" }), projectItemFixture({ id: "b" })], stages: stages(), previous: stages(), revision: 3, detail: {}, fails: "", put: null, hold: null, aiHold: null, aiReply: null });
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

it("opens a legacy campaign bookmark at the list without taking control of a same-named project", async () => {
  calls = [];
  await show(true, "/projects?mode=legacy&campaign=p1&node=a");
  await settle();
  expect(container.querySelector('[data-project-id="p1"]')?.textContent).toContain("새 대시보드");
  expect(container.textContent).not.toContain("프로젝트 제어");
  expect(document.querySelector('[data-testid="project-item"]')).toBeNull();
  expect(calls.every(({ method, path }) => method === "GET" && !path.startsWith("/api/projects/p1"))).toBe(true);
});

it("shows the current stop blocker on the project page and removes it after stopping", async () => {
  const reason = "작업용 컴퓨터 꺼져 있음 · 구현 단계의 응답을 기다려요";
  server.items = [];
  server.stop = "stopping";
  await act(async () => { await client.invalidateQueries({ queryKey: projectKey("p1") }); });
  await settle();
  expect(container.textContent).not.toContain(reason);
  server.stopReason = reason;
  await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
  await settle();
  expect(container.textContent).toContain(reason);
  server.stop = "stopped";
  server.stopReason = undefined;
  await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
  await settle();
  expect(container.textContent).not.toContain(reason);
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
  expect(moved.textContent).toContain("리뷰 중");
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

const card = (id: string) => container.querySelector<HTMLButtonElement>(`[data-stage-id="${id}"]`)!;
const combo = (label: string) => container.querySelector<HTMLButtonElement>(`[role="combobox"][aria-label="${label}"]`)!;
const field = (label: string) => container.querySelector<HTMLInputElement | HTMLTextAreaElement>(`[aria-label="${label}"]`)!;
const pick = async (label: string, value: string) => {
  await click(combo(label));
  const list = [...document.querySelectorAll<HTMLElement>('[role="option"]')];
  const shown = list.map(el => el.textContent);
  await click(list.find(el => el.textContent?.includes(value))!);
  return shown;
};
const fill = (label: string, value: string) => act(async () => {
  const el = field(label);
  const prototype = el instanceof HTMLInputElement ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
  Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(el, value);
  el.dispatchEvent(new Event("input", { bubbles: true }));
});
const openGraph = async () => { await tab("파이프라인"); await settle(); };
const savedDefinition = () => calls.find(c => c.method === "PUT")?.body.definition;

it("saves a stage name, brief and threshold while keeping the rest of the definition and board", async () => {
  await openGraph();
  expect(card("implement").textContent).toContain("일감 2개");
  expect(card("implement").textContent).toContain("Claude · Codex · agy");
  expect(card("implement").textContent).toContain("build");
  expect(card("implement").textContent).not.toContain("spare");
  expect(card("review").textContent).toContain("서버가 자동으로 해요");
  expect(container.querySelectorAll("[data-return]")).toHaveLength(0);
  await click(card("implement"));
  expect(container.querySelectorAll("[data-return]")).toHaveLength(1);
  expect(field("지시문").value).toBe("설계대로 고쳐요");
  expect(field("시간 제한 (분)").value).toBe("90");
  await fill("자원 이름", "tablet");
  expect(field("자원 이름").value).toBe("tablet");
  await fill("자원 이름", "");
  expect(field("자원 이름").value).toBe("");
  await fill("자원 이름", "tablet");
  expect(combo("맡을 역할").textContent).toContain("제작");
  expect(combo("하는 일").textContent).toContain("에이전트에게 맡기기");
  expect([...container.querySelectorAll('[role="combobox"][aria-label^="모델"]')].map(el => [el.getAttribute("aria-label"), el.textContent]))
    .toEqual([["모델 · 가장 어려운 일감", "Claude · a"], ["모델 · 기본", "Codex · b · high"], ["모델 · small", "agy · c"]]);
  expect(combo("에이전트").textContent).toContain("build");
  expect(await pick("모델 · 기본", "Codex · d")).toEqual(["Claude · abuild", "Codex · b · highbuild", "agy · cbuild", "Codex · e · lowbuild", "Codex · dspare"]);
  expect(combo("모델 · 기본 · spare").textContent).toBe("Codex · d");
  expect(combo("에이전트").textContent).toContain("여러 에이전트");
  expect(card("implement").textContent).toContain("buildspare");
  await fill("표시 이름", "만들기");
  await fill("지시문", "바꾸고 확인해요");
  await click(card("review"));
  expect(combo("하는 일").textContent).toContain("결과 검사");
  expect(field("자원 이름")).toBeNull();
  expect(combo("검사할 결과를 내는 단계").textContent).toContain("만들기");
  expect(combo("돌아갈 단계").textContent).toContain("만들기");
  expect(combo("비교").textContent).toContain("이하");
  expect(field("기준").value).toBe("4");
  expect(await pick("측정값", "오류 수")).toEqual(["오류 수오류 수 설명", "경고 수경고 수 설명"]);
  await fill("기준", "2");
  await click(button("저장"));
  await settle();
  const [make, check] = stages();
  const [top, , small] = roles.writer;
  expect(calls.find(c => c.method === "PUT")?.body.expected_revision).toBe(3);
  expect(savedDefinition()).toEqual({ release_after: "implement", roles: { writer: [top, models.at(-1)!.by, small] }, stages: [
    { ...make, name: "만들기", resource: "tablet", run: { agent: "writer", brief: "바꾸고 확인해요" } },
    { ...check, pass: [{ measure: "errors", op: "<=", value: 2 }] },
  ] });
  expect(container.textContent).toContain("4번째 정의");
  await tab("보드");
  await settle();
  expect(Object.keys(columns())).toEqual(["만들기"]);
  await click(button("빈 단계 3개 보기"));
  expect(Object.keys(columns())).toEqual(["시작 전", "만들기", "리뷰", "끝남"]);
});

it("gives one stage its own agent without moving the others that share its role", async () => {
  const [make, check] = stages();
  server.stages = [make, { ...check, run: { agent: "writer", brief: "살펴봐요" }, pass: undefined }];
  await openGraph();
  await click(card("review"));
  expect(container.textContent).toContain("에이전트를 바꾸면 이 단계만 바뀌어요. 모델을 바꾸면 그 에이전트까지 같은 역할의 다른 단계 1개에도 적용돼요.");
  expect(await pick("에이전트", "spare")).toEqual(["build", "spare"]);
  expect(card("review").textContent).toContain("spare");
  expect(card("implement").textContent).not.toContain("spare");
  expect(container.textContent).not.toContain("에이전트를 바꾸면");
  expect(combo("맡을 역할").textContent).toContain("제작");
  expect(combo("모델 · 기본").textContent).toBe("Codex · b · high");
  await click(button("역할 기본값으로"));
  expect(card("review").textContent).not.toContain("spare");
  expect(button("저장").disabled).toBe(true);
  await pick("에이전트", "spare");
  expect((await pick("모델 · small", "b · high"))[0]).toBe("Codex · dspare");
  await click(button("저장"));
  await settle();
  const spare = { agent: "spare", provider: "codex", model: "d" };
  const high = { ...spare, model: "b", effort: "high" };
  expect(savedDefinition()).toEqual({ release_after: "implement", roles, stages: [make, { ...check, pass: undefined,
    run: { agent: "writer", brief: "살펴봐요", candidates: [{ ...spare, level: "top" }, high, { ...high, level: "small" }] } }] });
});

it("puts refused assignees on the stage that uses them and drops the list when going back to the role", async () => {
  const [make, check] = stages();
  const brief = "살펴봐요";
  server.stages = [
    { ...make, run: { agent: "writer", brief, candidates: [{ agent: "build", provider: "codex", model: "d", rework: false }, roles.writer[0]] } },
    { ...check, run: { agent: "writer", brief }, pass: undefined },
  ];
  await openGraph();
  await click(card("implement"));
  await pick("에이전트", "spare");
  server.put = [422, { error: "validation", context: { reason: "pipeline_invalid", problems: [
    { at: "stages.implement.run.candidates[0]", code: "unknown_name", detail: "구현 단계의 담당을 바꿔 주세요." },
    { at: "roles.writer[0]", code: "unknown_name", detail: "리뷰 단계의 담당을 바꿔 주세요." },
  ] } }];
  await click(button("저장"));
  await settle();
  const spare = { agent: "spare", provider: "codex", model: "d" };
  expect(savedDefinition().stages[0].run.candidates).toEqual([{ ...spare, rework: false }, { ...spare, level: "top" }]);
  expect(card("implement").querySelector('[role="alert"]')?.textContent).toBe("구현 단계의 담당을 바꿔 주세요.");
  expect(card("review").querySelector('[role="alert"]')?.textContent).toBe("리뷰 단계의 담당을 바꿔 주세요.");
  await click(button("역할 기본값으로"));
  await click(button("저장"));
  await settle();
  expect(calls.filter(c => c.method === "PUT").at(-1)?.body.definition.stages[0].run).toStrictEqual({ agent: "writer", brief });
});

it("keeps the candidate that skips rework apart when two land on the same agent", () => {
  const stage = { id: "make", name: "구현", run: { agent: "writer", candidates: [
    { agent: "build", provider: "codex", model: "d", rework: false }, { agent: "build", provider: "claude" },
  ] } };
  const spare = { agent: "spare", provider: "codex", model: "d" };
  const moved = changeAgent({ stages: [stage] }, stage, models, "spare");
  expect(moved.stages[0].run.candidates).toEqual([{ ...spare, rework: false }, spare]);
});

it("asks before a tab or a link drops the pipeline draft", async () => {
  await openGraph();
  await tab("보드");
  expect(container.querySelector('[data-testid="pipeline-editor"]')).toBeNull();
  await tab("파이프라인");
  await settle();
  await click(card("implement"));
  await fill("표시 이름", "만들기");
  const link = document.body.appendChild(Object.assign(document.createElement("a"), { href: "/calendar" }));
  const followed = vi.fn((event: Event) => event.preventDefault());
  link.addEventListener("click", followed);
  for (const leave of [() => tab("보드"), () => click(link)]) {
    await leave();
    expect(document.querySelector("dialog[open]")?.textContent).toContain("저장하지 않은 내용이 있어요.");
    await click(button("계속 편집"));
    expect(field("표시 이름").value).toBe("만들기");
  }
  expect(followed).not.toHaveBeenCalled();
  await click(link);
  await click(button("버리고 나가기"));
  expect(followed).toHaveBeenCalledOnce();
  link.remove();
});

it("closes the stage settings with Escape right after picking a stage", async () => {
  await openGraph();
  await click(card("implement"));
  const settings = () => container.querySelector('aside[aria-label="단계 설정"]');
  expect(settings()).not.toBeNull();
  await act(async () => { card("implement").dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
  expect(settings()).toBeNull();
});

it("finds an item by the assignee name on the card", () => {
  const item = projectItemFixture({ agent: { id: "adk-dashboard" } } as Partial<ProjectItem>);
  const agents = [{ id: "adk-dashboard", name: "Dashboard", name_ko: "대시보드 담당" }];
  expect(findItems([item], "담당", agents)).toEqual([item]);
  expect(findItems([item], "담당")).toEqual([]);
});

it("adds a registered tool and saves a connection chosen from the stage list", async () => {
  await openGraph();
  await click(button("리뷰 뒤에 단계 추가"));
  expect([...container.querySelectorAll("[data-add-item]")].map(el => el.textContent)).toEqual(["결과 검사결과 검사 설명", "합성합성 설명"]);
  await click(button("합성"));
  expect(combo("먼저 끝나야 하는 단계").textContent).toContain("리뷰");
  await pick("먼저 끝나야 하는 단계", "구현");
  await click(button("저장"));
  await settle();
  expect(savedDefinition().stages[2]).toMatchObject({ name: "합성", run: { tool: "combine" }, needs: ["implement"], outputs: { video: "data" } });
  expect(card(savedDefinition().stages[2].id).textContent).toContain("합성");
});

it("shows a refused cycle at the stage from the server, with its draft intact", async () => {
  await openGraph();
  server.put = [422, { error: "validation", context: { reason: "pipeline_invalid", problems: [
    { at: "stages.implement", code: "cycle", detail: "구현 → 리뷰 → 구현" },
  ] } }];
  await click(card("implement"));
  await pick("앞 단계 추가", "리뷰");
  await click(card("review"));
  await click(button("저장"));
  await settle();
  expect(savedDefinition().stages[0].needs).toEqual(["review"]);
  expect(card("implement").querySelector('[role="alert"]')?.textContent).toBe("앞 단계가 서로 물려 시작할 수 없어요. 구현 → 리뷰 → 구현");
  expect(card("review").querySelector('[role="alert"]')).toBeNull();
  expect(combo("먼저 끝나야 하는 단계").textContent).toContain("리뷰");
  expect(button("저장").disabled).toBe(false);
});

it("draws both branches from the storyboard and joins them without an edge between peers", async () => {
  server.stages = [
    { id: "story", name: "콘티", run: { tool: "write" }, outputs: { scenes: "data" } },
    { id: "video", name: "영상", run: { tool: "film" }, each: "story.scenes", outputs: { clip: "data" } },
    { id: "audio", name: "음성", run: { tool: "voice" }, each: "story.scenes", outputs: { voice: "data" } },
    { id: "join", name: "합성", run: { tool: "combine" }, needs: ["video", "audio"], outputs: { result: "data" } },
  ];
  await openGraph();
  expect(card("video").style.top).toBe(card("audio").style.top);
  expect(card("video").style.left).not.toBe(card("audio").style.left);
  expect([...container.querySelectorAll("[data-edge-id]")].map(el => el.getAttribute("data-edge-id")).sort())
    .toEqual(["audio:join", "story:audio", "story:video", "video:join"]);
});

it("keeps the draft next to the new definition when someone else saved first", async () => {
  await tab("파이프라인");
  await settle();
  await click(card("implement"));
  await fill("표시 이름", "수정 중");
  server.stages = [{ id: "implement", name: "다른 사람이 바꾼 이름" }, { id: "review", name: "리뷰" }];
  server.revision = 4;
  server.put = [409, { error: "conflict", context: { reason: "pipeline_revision_conflict", current_revision: 4 } }];
  await act(async () => button("저장").click());
  await settle();
  expect(field("표시 이름").value).toBe("수정 중");
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("저장하지 않았어요");
  expect([...container.querySelectorAll('[data-testid="pipeline-editor"] dd')].map(el => el.textContent)).toContain("다른 사람이 바꾼 이름");
  expect(button("저장").disabled).toBe(true);
  await click(button("초안 버리기"));
  expect(field("표시 이름").value).toBe("다른 사람이 바꾼 이름");
  expect(button("저장").disabled).toBe(true);
});

it("keeps the pipeline draft locked across disconnect and a failed refresh until a fresh read", async () => {
  server.graphDenied = "project_session_live";
  await openGraph();
  await click(card("implement"));
  await fill("표시 이름", "내 단계");
  expect(button("저장").disabled).toBe(false);
  await show(false);
  expect(button("저장").disabled).toBe(true);
  await click(button("저장"));
  server.editDenied = "project_stopping";
  server.fails = "/pipeline";
  await act(async () => { window.dispatchEvent(new Event("pcd-ws-reconnected")); });
  await show();
  await settle();
  expect(container.textContent).toContain("파이프라인을 불러오지 못했어요.");
  expect(button("저장").disabled).toBe(true);
  expect(savedDefinition()).toBeUndefined();
  server.fails = "";
  await click(button("다시 시도"));
  expect(button("저장").disabled).toBe(true);
  server.editDenied = null;
  await act(async () => client.invalidateQueries({ queryKey: projectKey("p1") }));
  await settle();
  expect(field("표시 이름").value).toBe("내 단계");
  await click(button("저장"));
  expect(savedDefinition().stages[0].name).toBe("내 단계");
});

it("compares only changed text by stage id with the immediately preceding revision", async () => {
  server.previous = [stages()[1], { id: "implement", name: "작성", run: { agent: "writer", brief: "먼저 작성해요" } }];
  await tab("파이프라인");
  await settle();
  await act(async () => button("3번째 정의").click());
  await settle();
  const changes = document.querySelector('[aria-label="앞 판과 달라진 글"]')!;
  expect([...changes.querySelectorAll("dd")].map(cell => cell.textContent))
    .toEqual(["작성", "구현", "먼저 작성해요", "설계대로 고쳐요"]);
  expect(changes.textContent).not.toContain("리뷰");
});

it("shows criterion-only changes by id, skipping reordered text and acceptance references", async () => {
  const same = { id: "same", text: "그대로인 기준" };
  server.previous[0].criteria = server.stages[0].criteria = "acceptance";
  server.previous[1].criteria = [{ id: "scope", text: "옛 심사 기준" }, same];
  server.stages[1].criteria = [same, { id: "scope", text: "새 심사 기준" }];
  await tab("파이프라인");
  await settle();
  await act(async () => button("3번째 정의").click());
  await settle();
  expect([...document.querySelectorAll('[aria-label="앞 판과 달라진 글"] dd')].map(cell => cell.textContent))
    .toEqual(["옛 심사 기준", "새 심사 기준"]);
});

it("opens an earlier definition from the history without touching the current one", async () => {
  await tab("파이프라인");
  await settle();
  await act(async () => button("1번째 정의").click());
  await settle();
  const opened = document.querySelector('[data-testid="pipeline-revision"]')!;
  expect(opened.textContent).toContain("이유 1");
  expect(opened.textContent).not.toContain("앞 판과 달라진 글");
  expect(calls.some(call => call.path.endsWith("/revisions/0"))).toBe(false);
  expect(opened.textContent).toContain("옛 단계");
  expect(opened.textContent).toContain("land_pr");
  expect(card("implement").textContent).toContain("구현");
  expect(card("review").textContent).toContain("리뷰");
  expect(calls.every((call) => call.method === "GET")).toBe(true);
});

it.each([
  ["en", ["To start", "구현", "Done"], "Starts when you turn on the project", "Waiting for free memory on a computer"],
  ["ko", ["시작 전", "구현", "끝남"], "프로젝트를 켜면 시작해요", "컴퓨터의 메모리에 여유가 나기를 기다려요"],
] as const)("shows fixed board text in %s and leaves mixed or unknown text as sent (#13079)", async (language, names, planned, memory) => {
  const todo = (id: string, reason: string, text: string) => projectItemFixture({ id, status: "ready", board_stage: "$todo", pending: { reason, stage: null, text } });
  const sent = [["needs", "앞선 일감을 기다려요 · #1"], ["result", "시험 결과를 기다려요"], ["new_reason", "새 이유예요"]];
  server.items = [todo("planned", "planned", "프로젝트를 켜면 시작해요"),
    todo("memory", "node_strained", "컴퓨터의 메모리에 여유가 나기를 기다려요"), ...sent.map(([reason, text]) => todo(reason, reason, text)),
    projectItemFixture({ id: "b" }), projectItemFixture({ id: "c", status: "done", board_stage: "$done" })];
  await show(true, "/projects?id=p1", language);
  await act(async () => client.invalidateQueries());
  await settle();
  expect(Object.keys(columns())).toEqual(names);
  const why = (id: string) => container.querySelector(`[data-board-card="${id}"] span[title]`)?.textContent;
  expect(["planned", "memory", ...sent.map(([reason]) => reason)].map(why)).toEqual([planned, memory, ...sent.map(([, text]) => text)]);
  await act(async () => container.querySelector<HTMLElement>('[data-board-card="planned"]')!.click());
  await settle();
  expect(document.querySelector('[data-testid="item-why"]')?.textContent).toBe(planned);
});

it.each([
  ["en", "Not measured yet", "Measured 3", "GitHub details may be out of date."],
  ["ko", "아직 잰 값 없음", "잰 값 3", "GitHub 정보가 최신이 아닐 수 있어요."],
] as const)("shows goal measurements in %s and the GitHub notice only when linked (#13079)", async (language, missing, measured, notice) => {
  const goal = { id: "g1", text: "goal", op: ">=", value: 5, measured: null, status: "pending", run: null };
  const open = (status: string) => act(async () => client.setQueryData(projectKey("p1"), {
    ...project(), goals: [goal, { ...goal, id: "g2", measured: 3 }], sources: { github: { status, as_of: null, error: null } },
  }));
  await show(true, "/projects?id=p1", language);
  await open("disabled");
  await settle();
  expect(container.textContent).toContain(missing);
  expect(container.textContent).toContain(measured);
  expect(container.textContent).not.toContain(notice);
  await open("stale");
  await settle();
  expect(container.textContent).toContain(notice);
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

it.each<[string, string, Partial<ProjectItem>, object[], string, string | null, string | null, string?]>([
  ["고치는 중 (2번째)", "fixing", {}, [step("implement", "started", 2), step("review", "waiting", 0)], "리뷰", null, "단계0/2"],
  ["리뷰 중", "reviewing", { board_stage: "review" }, [step("implement", "passed"), step("review", "started")], "끝남", null, "단계1/2"],
  ["준비됨 · 배정 기다림", "seat", { status: "ready", board_stage: "$todo", pending: { reason: "seat", stage: null, text: "배정을 기다려요" } }, [], "시작 전", "배정을 기다려요", null],
  ["자리 기다림", "seat", { pending: { reason: "seat", stage: "review", text: "시작할 자리가 나기를 기다려요" } }, [step("implement", "passed"), step("review", "reserved", 0)],
    "리뷰", "시작할 자리가 나기를 기다려요", "단계1/2"],
  ["앞선 일감 기다림", "needs", { status: "waiting", board_stage: "$todo", pending: { reason: "needs", stage: null, text: "앞선 일감을 기다려요 · #1" } }, [],
    "시작 전", "앞선 일감을 기다려요 · #1", null],
  ["시험 결과 기다림", "result", { pending: { reason: "result", stage: "implement", text: "시험 결과를 기다려요" } }, [step("implement", "started")],
    "끝남", "시험 결과를 기다려요", "단계0/1"],
  ["사용자 답변 기다림", "user_reply", { pending: { reason: "user_reply", stage: "implement", text: "사용자의 답변을 기다려요" } }, [step("implement", "started")],
    "답변을 받으면 이어서 해요", "사용자의 답변을 기다려요", "단계0/1"],
  ["담당자 확인 기다림", "review", { status: "needs_decision", waiting: { reason: "agent_question", text: "담당 에이전트: ada", decision_request_id: null }, pending: { reason: "review", stage: null, text: "담당 에이전트의 판단을 기다려요" } }, [step("implement", "needs_decision")],
    "구현", "담당 에이전트의 판단을 기다려요", "단계0/1"],
  ["확인 기다림", "approval", { waiting: { reason: "approval", text: "배포본 953881cdd 위에서 이대로 진행할까요?", decision_request_id: "d-1" } }, [step("implement", "started"), step("review", "needs_decision")],
    "답을 고르면 이어서 해요 · 결정 열기", "배포본 커밋 위에서 이대로 진행할까요?", "단계0/2"],
  ["보류 중", "hold", { status: "waiting", waiting: { reason: "hold", text: "배포를 기다려요", decision_request_id: null, condition: { kind: "after", at: "2026-12-27T00:00:00Z" } } }, [step("implement", "waiting", 0)],
    "12월 27일 09:00부터 이어서 해요", "배포를 기다려요", "단계0/1"],
  ["실패", "failed", { status: "failed", waiting: { reason: "failed", text: "시험이 통과하지 못했어요", decision_request_id: null } }, [step("implement", "failed")],
    "다시 할지 취소할지 에이전트에게 알려 주세요", "시험이 통과하지 못했어요", "단계0/1", "09:00에 실패"],
  ["준비 안 됨", "draft", { status: "draft", board_stage: "$todo" }, [step("implement", "waiting", 0)], "완료 기준을 적으면 시작해요", null, "단계0/1"],
  ["끝남", "done", { status: "done", board_stage: "$done" }, [step("implement", "waiting", 0)], "더 할 일이 없어요", null, null, "09:00에 끝남"],
  ["취소됨", "cancelled", { status: "cancelled", board_stage: "$done", stage_entered_at: "2026-12-19T14:23:00Z" },
    [step("implement", "passed"), step("review", "cancelled")], "더 할 일이 없어요", null, "단계1/2", "12/19 23:23에 취소됨"],
])("says what an item is, where it stands and what comes next: %s", async (label, kind, patch, stages, next, why, summary, time = "09:00부터 · 3시간") => {
  await openItem({ ...patch, phases: [phase(kind, patch.board_stage, 2)] }, { stages });
  expect(container.querySelector('[data-board-card="a"] [data-status-chip]')?.textContent).toBe(label);
  expect(container.querySelector('[data-board-card="a"] time')?.textContent).toBe(time);
  expect(["item-title", "item-now", "item-next", "item-why"].map(shown)).toEqual(["#11376 설계 리뷰: 대시보드", label + time, next, why]);
  expect(folds().map((fold) => fold.textContent)).toEqual(summary ? [summary] : []);
});

it("adds the Seoul date to a finished card and its open details at midnight", async () => {
  await openItem({ status: "done", board_stage: "$done", phases: [phase("done", "$done")] }, {});
  const label = () => container.querySelector('[data-board-card="a"] time')?.textContent;
  await settle(Date.parse("2026-12-20T14:59:59Z") - Date.now());
  expect(label()).toBe("09:00에 끝남");
  await settle(1_000);
  expect(label()).toBe("12/20 09:00에 끝남");
  expect(shown("item-now")).toBe("끝남12/20 09:00에 끝남");
});

it("rejects late completion and evidence after a newer live item reaches the open board", async () => {
  await openItem({ revision: 2 }, { stages: [step("implement", "started")] });
  server.items = [projectItemFixture({ revision: 3, title: "다시 심사", board_stage: "review", phases: [phase("reviewing", "review")] })];
  server.detail = { stages: [step("implement", "passed"), step("review", "started")] };
  await change("project_item", "a", 3);
  await settle();
  expect(folds()[0].textContent).toBe("단계1/2");
  server.items = [projectItemFixture({ revision: 1, status: "done", board_stage: "$done", phases: [phase("done")] })];
  server.detail = { stages: [step("implement", "passed")], acceptance: [{ id: "old", text: "예전 기준" }] };
  await change("project_item", "a", 1);
  await settle();
  expect(columns()).toEqual({ 리뷰: ["a"] });
  expect(shown("item-title")).toBe("다시 심사");
  expect(folds().map(fold => fold.textContent)).toEqual(["단계1/2"]);
});

it("shows a change that arrives while an earlier project read is still on its way", async () => {
  const fetching = globalThis.fetch;
  let release = () => {};
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    const reply = await fetching(path, init);
    if (path === "/api/projects/p1" && server.revision === 4) await new Promise<void>((resolve) => { release = resolve; });
    return reply;
  });
  server.revision = 4;
  await change("project_item", "a", 1);
  await settle(2_000);
  server.revision = 5;
  await change("project_item", "a", 1);
  await settle(5_000);
  release();
  await settle(5_000);
  expect(client.getQueryData<Project>(projectKey("p1"))?.pipeline_revision).toBe(5);
});

it("keeps parallel review and CI on the server clock and shows elapsed times for completed stages", async () => {
  const phases = [phase("reviewing", "review"), phase("checking", "ci")];
  const stages = [{ ...step("implement", "passed"), duration_ms: 122000 }, step("review", "reserved"), step("ci", "started")];
  await openItem({ board_stage: "review", phases, stage_entered_at: "2026-12-20T02:53:00Z" }, { stages });
  expect(columns()).toEqual({ 리뷰: ["a"] });
  expect(shown("item-now")).toBe("리뷰 중 · 자동 검사 중11:53부터 · 7분");
  await settle(60_000);
  expect(shown("item-now")).toBe("리뷰 중 · 자동 검사 중11:53부터 · 8분");
  expect(container.querySelector('[data-board-card="a"] time')?.textContent).toBe("11:53부터 · 8분");
  await act(async () => folds()[0].click());
  expect(document.querySelector('[data-testid="project-item"] li')?.textContent).toContain("통과 · 2분 2초");
  Object.assign(server.items[0], { phases: [phase("reviewing", "review")], revision: 2, stage_entered_at: "2026-12-20T03:01:00Z" });
  await change("project_item", "a", 2);
  await settle();
  expect(shown("item-now")).toBe("리뷰 중12:01부터 · 1분 미만");
});

it("keeps the details folded and opens each with one press as headings and lists", async () => {
  const body = "> **내 부탁** 2026-12-26 — 한눈에 보이게\n\n<!-- adk-stage:start -->\n기계용 표시\n<!-- adk-stage:end -->\n<details><summary>자세히</summary>\n\n- 첫째\n\n### 옮기기 전 본문\n```text\n## 기계용 표시\n```\n</details>\n<details><summary>자세한 내용</summary>\n\n### 의존성\n```text\n- 둘째\n```\n\n### 실패 기록\n\n```text\n- 셋째\n```\n</details>";
  const unasked = { reason: "review", stage: null, text: "담당 에이전트의 판단을 기다려요" };
  await openItem({ status: "needs_decision", phases: [phase("review")], pending: unasked }, { body, acceptance: [{ id: "c1", text: "`한 줄` 기준 1~2, 3~4" }], stages: [step("implement", "needs_decision")] });
  const panel = document.querySelector('[data-testid="project-item"]')!;
  expect(folds().map((fold) => [fold.textContent, fold.getAttribute("aria-expanded")])).toEqual([["단계0/1", "false"], ["완료 기준1", "false"], ["이슈 본문", "false"]]);
  expect(panel.querySelector("header p")?.textContent).toBe("한눈에 보이게");
  expect(panel.querySelector("li")).toBeNull();
  await act(async () => folds().forEach((fold) => fold.click()));
  await settle();
  expect([...panel.querySelectorAll("h2, h3, li, pre")].map((part) => part.textContent?.trim())).toEqual(expect.arrayContaining(["구현 · one담당자 확인 기다림", "한 줄 기준 1~2, 3~4", "자세히", "첫째", "자세한 내용", "의존성", "둘째", "- 셋째"]));
  expect(panel.querySelector("del")).toBeNull();
  expect(panel.textContent).not.toMatch(/기계용 표시|<!--|adk-/);
});

const mountTimeline = async (search: string) => {
  await act(async () => root.render(
    <QueryClientProvider client={client}><MemoryRouter key={search} initialEntries={["/projects" + search]}><Shell connected language="ko" /></MemoryRouter></QueryClientProvider>,
  ));
  await settle();
};
const timelineSearch = () => container.querySelector("output")!.textContent!;
const row = (name: string) => [...container.querySelectorAll<HTMLElement>("[data-row-id]")].filter((item) => item.textContent!.includes(name)).at(-1)!;
const click = async (el: HTMLElement) => {
  await act(async () => el.click());
  await settle();
};

it.each([["wide", false], ["phone", true]])("focuses the close button and closes the item with it or Escape on a %s screen", async (_name, phone) => {
  if (phone) vi.spyOn(window, "matchMedia").mockImplementation((query) => Object.assign(new EventTarget(), { matches: true, media: query }) as MediaQueryList);
  await show(true, "/projects?id=p1&view=board");
  await settle();
  const opener = container.querySelector<HTMLElement>('[data-task-id="a"]')!;
  for (const leave of [() => click(button("상세 닫기")), () => act(async () => {
    document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  })]) {
    opener.focus();
    await click(opener);
    await settle();
    expect(document.activeElement).toBe(button("상세 닫기"));
    await leave();
    await settle(600);
    expect(document.querySelector('[data-testid="project-item"]')).toBeNull();
    expect(document.activeElement).toBe(opener);
  }
  for (const id of ["a", "b"]) await click(container.querySelector<HTMLElement>(`[data-task-id="${id}"]`)!);
  expect(document.querySelectorAll('[aria-label="상세 닫기"]')).toHaveLength(1);
  expect(document.activeElement).toBe(button("상세 닫기"));
  vi.restoreAllMocks();
});

it("separates a user's stop from an expired decision in the timeline", async () => {
  const end = "2026-12-25T18:00:00Z";
  const start = "2026-12-25T15:00:00Z";
  vi.setSystemTime(new Date("2026-12-26T05:00:00Z"));
  server.timeline = ["선택", "만료"].map((id) => ({
    project_id: "p1", id, title: id, status: "failed", user_stopped: id === "선택", first_at: start, last_at: end,
    runs: [{ id, stage_id: "check", name: "검사", start, end, outcome: "stopped", decision: true }],
  }));
  await mountTimeline(`?view=timeline&id=p1&range=6h&end=${end}`);
  expect(button("선택").textContent).toContain("사용자가 멈춤");
  expect(button("만료").textContent).toContain("실패");
});

it("says why an item waits now and which stage runs far past its usual time", async () => {
  const now = Date.parse("2026-12-25T18:00:00Z");
  vi.setSystemTime(now);
  const at = (minutes: number) => new Date(now - minutes * 60_000).toISOString();
  const item = (id: string, start: number, stop: number | null) => ({
    project_id: "p1", id, title: id, status: stop === null ? "running" : "done", first_at: at(start), last_at: stop === null ? null : at(stop),
    runs: [{ id, stage_id: "implement", name: "구현", start: at(start), end: stop === null ? null : at(stop), outcome: stop === null ? null : "passed" }],
  });
  server.timeline = [item("끝1", 300, 290), item("끝2", 280, 270), item("끝3", 260, 250), item("결과", 120, null), item("작업", 30, null), item("새 일", 0.5, null)];
  server.tasks = [{ ...projectItemFixture({ id: "결과", pending: { reason: "result", stage: "implement", text: "구현 결과를 기다려요" } }),
    number: null, depends_on: [], run_state: null, retryable: false, ready_after: null }];
  client.clear();
  await mountTimeline("?view=timeline&id=p1&range=6h");
  const chart = container.querySelector('section[aria-label="일감"]')!;
  expect(row("결과").textContent).toContain("구현 결과를 기다려요 · 2시간 · 보통 10분");
  expect(row("작업").textContent).toContain("구현 30분째");
  expect(row("작업").textContent).not.toContain("보통");
  expect(row("새 일").textContent).toContain("구현 방금 시작");
  expect(chart.querySelector("header")!.textContent).toContain("진행 중 2 · 대기 1 · 끝남 3보통보다 오래 걸리는 단계 1개");
  expect(chart.querySelector("header")!.textContent).toContain("12/25");
});

it("combines overlapping runs under the current stage name in the period summary (#7438)", async () => {
  const end = "2026-12-25T18:00:00Z";
  vi.setSystemTime(new Date("2026-12-26T05:00:00Z"));
  const item = (id: string, name: string, start: string, stop: string) => ({
    project_id: "p1", id, title: id, status: "done", first_at: start, last_at: stop,
    runs: [{ id, stage_id: "review", name, start, end: stop, outcome: "passed" }],
  });
  server.timeline = [item("a", "독립 리뷰", "2026-12-25T10:11:00Z", "2026-12-25T13:00:00Z"),
    item("b", "코드 심사", "2026-12-25T12:00:00Z", end)];
  await mountTimeline(`?view=timeline&id=p1&range=24h&end=${end}`);
  expect([...container.querySelectorAll("details li")].map((row) => row.textContent)).toEqual(["리뷰7시간 49분"]);
});

it("opens the same period from workspace to retry and back, including a copied item link", async () => {
  const up = () => click([...container.querySelectorAll<HTMLElement>("nav a")].at(-1)!);
  const end = "2026-12-25T18:00:00Z";
  vi.setSystemTime(new Date("2026-12-26T05:00:00Z"));
  await mountTimeline(`?view=timeline&ws=agentdesk&range=6h&end=${end}`);
  expect(button("새 대시보드").textContent).toContain("움직인 시간 1시간");
  expect(container.querySelector('ul[aria-label="범례"]')?.textContent).toContain("2개");
  await click(button("새 대시보드"));
  expect(container.textContent).toContain("이 기간에 안 움직인 일감 1개");
  expect(container.textContent).not.toContain("시작 전 일감");
  expect(container.querySelector("details li")?.textContent).toBe("구현60분");
  await click(button("이름 고치기"));
  expect(row("구현 2번째").textContent).toContain("앞서 대기 2시간");
  await click(button("일감 열기"));
  const copied = timelineSearch();
  expect(new URLSearchParams(copied).get("focus")).toBe("fix");
  await mountTimeline(copied);
  expect(row("구현 2번째").textContent).toContain("앞서 대기 2시간");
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
  expect.soft(button("이름 고치기").textContent).toContain("끝남");
  expect.soft(button("동시 작업").textContent).toContain("구현 1번째 30분째");
  await click(button("동시 작업"));
  await click(button("일감 열기"));
  expect.soft(row("구현 1번째").textContent).toMatch(/30분.*진행 중/);
  expect.soft(container.querySelector("dl")?.textContent).toContain("대기0분");
});

it("skips clock subscriptions for finished items and updates active elapsed minutes every 60s", async () => {
  const tr = (ko: string) => ko;
  await act(async () => root.render(null));
  const intervalSpy = vi.spyOn(window, "setInterval");

  for (const status of ["done", "cancelled", "failed"] as const) {
    await act(async () => root.render(<ItemProgress item={projectItemFixture({ id: status, status, stage_entered_at: "2026-12-20T03:00:00Z" })} today="2026-12-20" tr={tr} isKo />));
    await settle(60_000);
  }
  expect(intervalSpy).not.toHaveBeenCalled();

  const startedAt = new Date(Date.now()).toISOString();
  await act(async () => root.render(<ItemProgress item={projectItemFixture({ id: "active", status: "running", stage_entered_at: startedAt })} today="2026-12-20" tr={tr} isKo />));
  expect(intervalSpy).toHaveBeenCalledTimes(1);
  expect(intervalSpy).toHaveBeenLastCalledWith(expect.any(Function), 60_000);
  expect(container.querySelector("time")?.textContent).toContain("1분 미만");

  await settle(59_000);
  expect(container.querySelector("time")?.textContent).toContain("1분 미만");

  await settle(1_000);
  expect(container.querySelector("time")?.textContent).toContain("1분");
  expect(container.querySelector("time")?.textContent).not.toContain("1분 미만");
  vi.restoreAllMocks();
});

it("keeps generated stage and role changes local until explicitly saved and refuses a stale revision", async () => {
  await openGraph();
  const goal = container.querySelector<HTMLTextAreaElement>('[name="pipeline_goal"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(goal, "검토를 먼저 해 주세요");
    goal.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await click(button("초안 만들기"));
  await settle();
  expect(calls.find(c => c.path === "/api/projects/pipeline/draft")?.body).toMatchObject({ project_id: "p1", goal: "검토를 먼저 해 주세요", expected_revision: 3 });
  expect(calls.filter(c => c.method === "PUT")).toHaveLength(0);
  const preview = container.querySelector('[aria-label="초안 변경 내용"]')!;
  expect(preview.textContent).toContain("새 단계");
  expect(preview.textContent).toContain("리뷰");
  expect(preview.textContent).toContain("시간 제한");
  expect(preview.textContent).toContain("reviewer");
  await click(card("implement"));
  await fill("표시 이름", "수정한 초안");
  await click(button("버리기"));
  expect(container.querySelector('[aria-label="초안 변경 내용"]')).toBeNull();
  expect(card("review").textContent).toContain("리뷰");
  await click(button("초안 만들기"));
  await settle();
  server.revision = 4;
  await act(async () => client.invalidateQueries({ queryKey: projectKey("p1") }));
  await settle();
  expect(button("저장").disabled).toBe(true);
  expect(calls.filter(c => c.method === "PUT")).toHaveLength(0);
});

it("preserves goal on validation failure and saves a generated draft through a dry run on retry", async () => {
  await openGraph();
  const goal = container.querySelector<HTMLTextAreaElement>('[name="pipeline_goal"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(goal, "검토");
    goal.dispatchEvent(new Event("input", { bubbles: true }));
  });
  server.aiReply = [403, { error: "연결 필요", context: { reason: "user_session_required" } }];
  await click(button("초안 만들기"));
  await settle();
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("먼저 이 기기를 연결해 주세요");
  expect(button("이 기기 연결")).toBeTruthy();
  expect(goal.value).toBe("검토");
  server.aiReply = [422, { error: "없는 도구", context: { problems: [{ at: "stages.review.run.tool", detail: "검사 도구를 찾을 수 없어요", code: "missing" }] } }];
  await click(button("다시 시도"));
  await settle();
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("stages.review.run.tool");
  expect(container.textContent).toContain("검사 도구를 찾을 수 없어요");
  expect(goal.value).toBe("검토");
  server.aiReply = null;
  await click(button("다시 시도"));
  await settle();
  await click(button("저장"));
  await settle();
  expect(calls.filter(c => c.method === "PUT").map(c => [c.body.dry_run, c.body.expected_revision])).toEqual([[true, 3], [undefined, 3]]);
});

it("ignores an earlier response after explicit discard and a new request", async () => {
  await openGraph();
  const goal = container.querySelector<HTMLTextAreaElement>('[name="pipeline_goal"]')!;
  const enterGoal = (value: string) => act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(goal, value);
    goal.dispatchEvent(new Event("input", { bubbles: true }));
  });
  let release!: () => void;
  server.aiHold = new Promise<void>(resolve => { release = resolve; });
  await enterGoal("이전 요청");
  await click(button("초안 만들기"));
  await settle();
  await click(button("버리기"));
  server.aiHold = null;
  await enterGoal("새 요청");
  await click(button("초안 만들기"));
  await settle();
  expect(card("new").textContent).toContain("새 단계");
  await act(async () => release());
  await settle();
  expect(card("new").textContent).toContain("새 단계");
  expect(container.textContent).not.toContain("늦은 응답");
  expect(calls.filter(c => c.method === "PUT")).toHaveLength(0);
});

const folder = (node: string) => container.querySelector<HTMLElement>(`[data-folder-node="${node}"]`)!;
const write = (node: string, text: string) => act(async () => {
  const input = folder(node).querySelector("input")!;
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text);
  input.dispatchEvent(new Event("input", { bubbles: true }));
});
const press = async (node: string, name: string) => {
  await act(async () => [...folder(node).querySelectorAll("button")].find((item) => item.textContent === name)!.click());
  await settle();
};
const openFolders = async (language: "ko" | "en" = "ko") => {
  await show(true, "/projects?view=folders", language);
  await settle();
};

it("shows each computer's work folder and when a new one applies", async () => {
  await show(true, "/projects");
  await settle();
  await tab("작업 폴더");
  await settle();
  expect(folder("studio").textContent).toContain("Studio Mac지금 위치 · /Volumes/Work/trees");
  expect(folder("laptop").textContent).toContain("laptop지금 위치 · 기본 위치");
  expect(folder("laptop").textContent).not.toContain("기본값으로 되돌리기");
  expect(container.textContent).toContain("바꾼 위치는 새 일감부터 써요.");
});

it("changes one computer's work folder and returns it to the default", async () => {
  await openFolders();
  const sent = () => calls.filter(({ method }) => method === "PATCH").map(({ path, body }) => [path, body]);
  await write("laptop", "/mnt/trees");
  await press("laptop", "저장");
  expect(sent()).toEqual([["/api/workspaces/agentdesk", { worktree_dirs: { laptop: "/mnt/trees" } }]]);
  expect(folder("laptop").textContent).toContain("지금 위치 · /mnt/trees");
  expect(folder("studio").textContent).toContain("/Volumes/Work/trees");
  await press("laptop", "기본값으로 되돌리기");
  expect(sent()[1]).toEqual(["/api/workspaces/agentdesk", { worktree_dirs: { laptop: null } }]);
  expect(folder("laptop").textContent).toContain("지금 위치 · 기본 위치");
  expect(folder("laptop").querySelector("input")!.value).toBe("");
});

it("keeps what was typed next to the server's reason when a work folder is refused", async () => {
  await openFolders();
  server.folderDenied = "studio: 폴더를 찾지 못했어요. 디스크 연결과 경로를 확인해 주세요";
  await write("studio", "/Volumes/Gone/trees");
  await press("studio", "저장");
  const input = folder("studio").querySelector("input")!;
  expect(input.value).toBe("/Volumes/Gone/trees");
  expect(document.getElementById(input.getAttribute("aria-describedby")!)!.textContent).toBe(server.folderDenied);
  expect(folder("studio").textContent).toContain("지금 위치 · /Volumes/Work/trees");
  expect(folder("laptop").textContent).not.toContain("찾지 못했어요");
});

it("shows work folders in English", async () => {
  await openFolders("en");
  expect(folder("studio").textContent).toContain("Current location · /Volumes/Work/trees");
  expect(folder("studio").textContent).toContain("SaveReset to default");
  expect(folder("laptop").textContent).toContain("Current location · Default");
  expect(container.textContent).toContain("A new location applies to new items.");
  expect(container.querySelector(".grid")!.textContent).not.toMatch(/[가-힣]/);
});

it("shows the server's reason on an item that waits for its work folder", async () => {
  const text = "외장 디스크를 기다려요";
  server.items = [projectItemFixture({ id: "a", status: "ready", pending: { reason: "work_disk", stage: "implement", text } })];
  client.clear();
  await show(true, "/projects?id=p1&item=a");
  await settle();
  expect(container.querySelector('[data-board-card="a"]')!.textContent).toContain(text);
  expect(document.querySelector('[data-testid="item-why"]')!.textContent).toContain(text);
});

it("collapses adjacent shared board columns without losing counts or card stage names", async () => {
  server.uses = [{ project: "sample", name: "공통", revision: 15, stages: ["implement", "review"], bind: {} }];
  server.items = [projectItemFixture({ id: "a" }), projectItemFixture({ id: "b", revision: 2, board_stage: "review" })];
  await act(async () => client.setQueryData(projectKey("p1"), project()));
  await change("project_item", "b", 2, { board_stage: "review" });
  await settle();
  expect(columns()).toEqual({ 구현: ["a"], 리뷰: ["b"] });
  await click(button("공통 접기"));
  const grouped = container.querySelector('[data-board-column="$shared:implement"]')!;
  expect(grouped.querySelector("h3")?.textContent).toBe("공통2");
  expect(grouped.querySelector('[data-board-card="a"]')?.textContent).toContain("구현");
  expect(grouped.querySelector('[data-board-card="b"]')?.textContent).toContain("리뷰");
  await click(button("공통 펼치기"));
  expect(columns()).toEqual({ 구현: ["a"], 리뷰: ["b"] });
});

it("does not join shared board columns across an intervening empty stage", async () => {
  server.uses = [{ project: "sample", name: "공통", revision: 15, stages: ["implement", "review"], bind: {} }];
  server.stages.splice(1, 0, { id: "gap", name: "중간 단계", run: { tool: "combine" } });
  server.items = [projectItemFixture({ id: "a" }), projectItemFixture({ id: "b", revision: 2, board_stage: "review" })];
  await act(async () => client.setQueryData(projectKey("p1"), project()));
  await change("project_item", "b", 2, { board_stage: "review" });
  await settle();
  expect(columns()).toEqual({ 구현: ["a"], 리뷰: ["b"] });
  expect(button("공통 접기")).toBeUndefined();
  expect([...container.querySelectorAll("[data-board-column]")].every(el => el.textContent?.includes("공통"))).toBe(true);
});

it("shows shared group revision upgrades in history alongside the previous stage comparison", async () => {
  server.uses = [{ name: "공통", revision: 15, stages: ["implement"], bind: {} }];
  server.previousUses = [{ name: "공통", revision: 12, stages: ["implement"], bind: {} }];
  server.previous[0].name = "옛 이름";
  await openGraph();
  expect(container.querySelector('[data-revision="3"]')?.textContent).toContain("공통 12 → 15");
  await click(button("3번째 정의"));
  await settle();
  const detail = document.querySelector('[data-testid="pipeline-revision"]')!;
  expect(detail.textContent).toContain("공통 12 → 15");
  expect(detail.querySelector('[aria-label="앞 판과 달라진 글"]')?.textContent).toContain("옛 이름");
});

const setSelect = async (label: string, value: string) => {
  const el = container.querySelector<HTMLSelectElement>(`select[aria-label="${label}"]`)!;
  await act(async () => { el.value = value; el.dispatchEvent(new Event("change", { bubbles: true })); });
  await settle();
};
const chooseSource = async (name: string) => {
  await click(button("단계 묶음 가져오기"));
  await settle();
  await setSelect("원본 프로젝트", "origin");
  await fill("묶음 이름", name);
  const review = [...container.querySelectorAll<HTMLLabelElement>('label')].find(el => el.textContent?.includes("리뷰 · review"))!;
  await click(review.querySelector("input")!);
  await setSelect("bind implement", "implement");
};
const groupReply = (definition: unknown, uses: PipelineUse[], dry_run = true, revision = 3): Reply =>
  [200, { revision, dry_run, definition, uses, old_definition_items: 1, new_definition_items: 1 }];

it("previews a shared import against the selected source revision and saves only the confirmed use request", async () => {
  server.source = true;
  await act(async () => { await client.invalidateQueries({ queryKey: ["projects", "list"] }); });
  await openGraph();
  await chooseSource("새 묶음");
  await fill("bind review", "imported-review");
  const group: PipelineUse = { project: "origin", revision: 15, name: "새 묶음", stages: ["review"], bind: { implement: "implement", review: "imported-review" } };
  const expanded = { stages: [...stages(), { ...stages()[1], id: "imported-review" }], roles, release_after: "implement" };
  server.puts = [groupReply(expanded, [group]), groupReply(expanded, [group], false, 4)];
  calls = [];
  await click(button("미리 보기")); await settle();
  expect(calls.filter(c => c.method === "PUT").map(c => c.body)).toHaveLength(1);
  const preview = calls.find(c => c.method === "PUT")!.body;
  expect(preview).toMatchObject({ dry_run: true, expected_revision: 3 });
  expect(preview.definition.stages).toEqual([...stages(), { use: group }]);
  expect(container.querySelector('[aria-label="초안 변경 내용"]')?.textContent).toContain("단계 상태");
  await click(button("저장")); await settle();
  const final = calls.filter(c => c.method === "PUT")[1].body;
  expect(final.definition).toEqual(preview.definition);
  expect(final.dry_run).toBeUndefined();
  expect(card("$shared:새 묶음")).not.toBeNull();
});

it("shows a source update without changing pinned stages and retains the full preview when saving is refused", async () => {
  server.source = true;
  server.uses = [{ ...sourceUse(), stages: ["review"] }];
  server.updates = [{ name: "공통", revision: 15 }];
  await openGraph();
  expect(card("$shared:공통").textContent).toContain("12번째 정의");
  expect(button("새 판으로 올리기 (15)")).toBeTruthy();
  await click(card("$shared:공통"));
  await click(card("review"));
  expect((field("표시 이름").closest("fieldset") as HTMLFieldSetElement).disabled).toBe(true);
  await click(button("새 판으로 올리기 (15)")); await settle();
  await setSelect("bind implement", "implement");
  const group = { ...sourceUse(15), stages: ["review"], bind: { implement: "implement" } };
  const updated = [stages()[0], { ...stages()[1], pass: [{ measure: "errors", op: "<=", value: 1 }], needs: ["implement"], on_fail: "review" }];
  server.puts = [groupReply({ roles, stages: updated }, [group]), [422, { error: "묶음을 확인해 주세요.", context: { reason: "shared_stage_changed" } }]];
  await click(button("미리 보기")); await settle();
  const changes = () => document.querySelector('[aria-label="초안 변경 내용"]')?.textContent ?? "";
  expect(changes()).toContain("합격 조건");
  expect(changes()).toContain("실패 경로");
  expect(changes()).toContain("앞 단계");
  await click(button("저장")); await settle();
  expect(changes()).toContain("합격 조건");
  expect(container.textContent).toContain("묶음을 확인해 주세요.");
  expect(server.revision).toBe(3);
  server.puts = [groupReply({ roles, stages: updated }, [group], false, 4)];
  await click(button("저장")); await settle();
  expect(server.revision).toBe(4);
  expect(container.textContent).toContain("공통 · origin · 15번째 정의");
  expect(button("새 판으로 올리기")).toBeFalsy();
});

it("keeps private source hidden and detaches its ordinary stages with server preview", async () => {
  server.uses = [{ name: "공통", revision: 12, stages: ["review"], bind: {} }];
  await openGraph();
  expect(card("$shared:공통").textContent).toContain("비공개 원본");
  expect(button("새 판으로 올리기")).toBeFalsy();
  expect(button("이을 단계 바꾸기")).toBeFalsy();
  const definition = { stages: stages(), roles, release_after: "implement" };
  server.puts = [groupReply(definition, []), groupReply(definition, [], false, 4)];
  calls = [];
  await click(button("떼어 내기")); await settle();
  expect(calls.find(c => c.method === "PUT")?.body).toMatchObject({ detach: ["공통"], dry_run: true, definition });
  expect(card("review")).not.toBeNull();
  await click(button("저장")); await settle();
  expect(calls.filter(c => c.method === "PUT")[1].body.detach).toEqual(["공통"]);
  await click(card("review"));
  expect((field("표시 이름").closest("fieldset") as HTMLFieldSetElement).disabled).toBe(false);
  expect(calls.every(c => !c.path.includes("/undefined/"))).toBe(true);
});

it("keeps shared graph stages open when an outside stage lies between them", async () => {
  server.stages.splice(1, 0, { id: "outside", name: "바깥 단계", run: { tool: "verify" }, needs: ["implement"] });
  server.uses = [sourceUse()];
  await openGraph();
  expect(card("$shared:공통")).toBeNull();
  expect(card("implement").textContent).toContain("공통");
  expect(card("review").textContent).toContain("공통");
  expect(card("outside").textContent).not.toContain("공통");
});

it("rereads only the consuming pipeline after a linked source change and keeps its pinned revision", async () => {
  server.source = true;
  server.uses = [{ ...sourceUse(), stages: ["review"] }];
  await openGraph();
  expect(button("새 판으로 올리기")).toBeFalsy();
  server.updates = [{ name: "공통", revision: 15 }];
  calls = [];
  await change("project", "origin", 15);
  await settle(3000);
  expect(calls.some(c => c.path === "/api/projects/p1/pipeline")).toBe(true);
  expect(calls.some(c => c.method !== "GET")).toBe(false);
  expect(card("$shared:공통").textContent).toContain("12번째 정의");
  expect(button("새 판으로 올리기 (15)")).toBeTruthy();
});

it("retains the chosen binding and the original revision when the preview is refused", async () => {
  server.source = true;
  server.uses = [{ ...sourceUse(), stages: ["review"] }];
  await openGraph();
  await click(button("이을 단계 바꾸기")); await settle();
  await setSelect("bind implement", "implement");
  server.put = [422, { error: "연결을 확인해 주세요.", context: { reason: "pipeline_invalid" } }];
  await click(button("미리 보기")); await settle();
  expect(container.textContent).toContain("연결을 확인해 주세요.");
  expect((container.querySelector('select[aria-label="bind implement"]') as HTMLSelectElement).value).toBe("implement");
  expect(calls.find(c => c.method === "PUT")?.body).toMatchObject({ expected_revision: 3, dry_run: true });
  expect(server.revision).toBe(3);
});

it("keeps the phone's single-stage board controls and labels the shared stages without a group fold", async () => {
  const media = vi.spyOn(window, "matchMedia").mockImplementation(query =>
    Object.assign(new EventTarget(), { matches: query.includes("899px"), media: query }) as MediaQueryList);
  try {
    server.uses = [sourceUse()];
    server.items = [projectItemFixture({ id: "a" }), projectItemFixture({ id: "b", board_stage: "review" })];
    await show(true, "/projects?id=p1&view=board"); await settle();
    await act(async () => client.setQueryData(projectKey("p1"), project()));
    await change("project_item", "b", 2, { board_stage: "review" }); await settle();
    expect(Object.keys(columns())).toEqual(["구현", "리뷰"]);
    expect(container.querySelector('[data-board-column="implement"]')?.textContent).toContain("공통");
    expect(container.querySelector('[data-board-column="review"]')?.textContent).toContain("공통");
    expect(button("공통 접기")).toBeFalsy();
    expect(container.querySelector('[data-board-column^="$shared:"]')).toBeNull();
  } finally {
    media.mockRestore();
  }
});

it("stops displaying a source's cached stages when the saved group's origin becomes private", async () => {
  server.source = true;
  server.uses = [{ ...sourceUse(), stages: ["review"] }];
  await openGraph();
  await click(button("이을 단계 바꾸기")); await settle();
  expect(container.querySelector('[aria-label="단계 묶음 선택"]')?.textContent).toContain("리뷰 · review");
  server.uses = [{ name: "공통", revision: 12, stages: ["review"], bind: {} }];
  server.sourcePrivate = true;
  await change("project", "origin", 16);
  await settle(3000);
  const form = container.querySelector('[aria-label="단계 묶음 선택"]')!;
  expect(form.textContent).not.toContain("리뷰 · review");
  expect([...form.querySelectorAll("select option")].map(el => (el as HTMLOptionElement).value)).not.toContain("origin");
  expect(button("미리 보기").disabled).toBe(true);
  expect(card("$shared:공통").textContent).toContain("비공개 원본");
});

it("hides newly imported preview content and refuses to save after the source becomes private", async () => {
  server.source = true;
  await act(async () => { await client.invalidateQueries({ queryKey: ["projects", "list"] }); });
  await openGraph();
  await chooseSource("새 묶음");
  await fill("bind review", "imported");
  const group: PipelineUse = { project: "origin", revision: 15, name: "새 묶음", stages: ["review"], bind: { implement: "implement", review: "imported" } };
  const expanded = { stages: [...stages(), { ...stages()[1], id: "imported", name: "새 기록 내용" }], roles };
  server.puts = [groupReply(expanded, [group])];
  await click(button("미리 보기")); await settle();
  expect(container.textContent).toContain("새 기록 내용");
  expect(container.querySelector('[aria-label="단계 차례 변경"]')?.textContent).toContain("imported");
  server.sourcePrivate = true;
  await change("project", "origin", 16); await settle(3000);
  expect(container.textContent).not.toContain("새 기록 내용");
  expect(button("저장").disabled).toBe(true);
  expect(calls.filter(c => c.method === "PUT")).toHaveLength(1);
  expect(button("초안 버리기").disabled).toBe(false);
});

it("connects the device and retries a shared stage preview and save after a session refusal", async () => {
  const definition = { stages: stages(), roles, release_after: "implement" };
  server.uses = [{ ...sourceUse(), stages: ["review"] }];
  server.puts = [
    [403, { error: "a user session or a registered X-Agent-Id is required", context: { reason: "actor_required" } }],
    groupReply(definition, []),
    [403, { error: "a user session is required", context: { reason: "user_session_required" } }],
    groupReply(definition, [], false, 4),
  ];
  await openGraph();
  calls = [];
  await click(button("떼어 내기"));
  await settle();
  expect(document.querySelector('[data-testid="connect-device"]')).not.toBeNull();
  expect(document.querySelector('[data-testid="connect-code"]')?.textContent).toBe("42");
  expect(container.textContent).not.toContain("a user session or a registered X-Agent-Id is required");
  server.pairing = { ...server.pairing, state: "approved" };
  await settle(2500);
  expect(document.querySelector('[data-testid="connect-device"]')).toBeNull();
  expect(card("review")).not.toBeNull();
  expect(calls.filter(c => c.method === "PUT").map(c => [c.body.dry_run, c.body.detach])).toEqual([[true, ["공통"]], [true, ["공통"]]]);

  server.pairing = { pairing_id: "pair-2", display_code: "57", state: "pending", dm_state: "sent" };
  await click(button("저장"));
  await settle();
  expect(document.querySelector('[data-testid="connect-code"]')?.textContent).toBe("57");
  server.pairing = { ...server.pairing, state: "approved" };
  await settle(2500);
  expect(document.querySelector('[data-testid="connect-device"]')).toBeNull();
  expect(server.revision).toBe(4);
  expect(calls.filter(c => c.method === "PUT").map(c => [c.body.dry_run, c.body.detach])).toEqual([
    [true, ["공통"]], [true, ["공통"]], [undefined, ["공통"]], [undefined, ["공통"]],
  ]);
});
