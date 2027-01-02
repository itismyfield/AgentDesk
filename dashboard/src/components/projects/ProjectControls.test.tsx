// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import ProjectsPage from "./ProjectsPage";
import { projectFixture, projectItemFixture } from "./projectFixtures";
import { projectKey } from "./projectQueries";

vi.mock("../../contexts/WorkspaceContext", () => ({ useWorkspaceAgents: () => [] }));

const base = "/api/projects/p1";
const task = (id: string, depends_on: string[] = []) => ({
  number: null, ...projectItemFixture({ id, title: id, status: depends_on.length ? "waiting" : "ready", board_stage: "$todo", pinned_pipeline_revision: null }),
  body: "", priority: "1", depends_on, children: [], acceptance: [{ id: "keep", text: "완료" }], issue_number: 1, repo: "o/r", pinned_spec: null, stages: [],
  retryable: false, run_state: null, ready_after: null,
});
const sample = () => ({
  ...projectFixture({ status: "planned", board: [{ id: "$todo", name: "시작 전", kind: "todo" }] }),
  controls: { event_seq: 7, sessions: 0, unknown: 0, external: 0, unsettled: 0, edit_denied: null, graph_denied: null,
    can_resume: false, can_start: true, stop_modes: [] as string[], tasks: [] as ReturnType<typeof task>[] },
});
let project: ReturnType<typeof sample>;
let root: Root;
let el: HTMLDivElement;
let client: QueryClient;
let write: (path: string, body: any) => Response;
const reply = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
const settle = async (fn: () => void) => {
  await act(async () => { fn(); });
  await act(async () => { await vi.advanceTimersByTimeAsync(25); });
};
const show = async (wsConnected = true) => {
  await settle(() => root.render(
    <QueryClientProvider client={client}><MemoryRouter initialEntries={["/projects?id=p1"]}><ProjectsPage language="ko" wsConnected={wsConnected} /></MemoryRouter></QueryClientProvider>,
  ));
  const fold = el.querySelector<HTMLButtonElement>("h3 button[aria-expanded=false]");
  if (fold) await settle(() => fold.click());
};
const button = (name: string) => [...el.querySelectorAll("button")].find((b) => b.textContent === name)!;
const click = (name: string) => settle(() => button(name).click());
const field = (name: string) => el.querySelector<HTMLInputElement>(`[name="${name}"]`)!;
const fill = (name: string, value: string) => settle(() => {
  const input = field(name);
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")!.set!.call(input, value);
  input.dispatchEvent(new Event(input.tagName === "SELECT" ? "change" : "input", { bubbles: true }));
});

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers();
  project = sample();
  client = new QueryClient();
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
  write = () => reply({}, 400);
  vi.stubGlobal("fetch", async (path: string, init: RequestInit) => {
    if (init.body) return write(path, JSON.parse(String(init.body)));
    if (path === base) return reply({ project });
    if (path.startsWith(base + "/items/")) return reply({ item: project.controls.tasks.find((t) => path.endsWith("/" + t.id)) });
    return reply({ items: [], next_cursor: null });
  });
});
afterEach(async () => {
  await act(async () => root.unmount());
  client.clear();
  el.remove();
  delete document.documentElement.dataset.theme;
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("creates A → B and independent C from board and list, then explicitly activates the plan", async () => {
  const calls: unknown[] = [];
  write = (path, body) => {
    calls.push([path, body]);
    if (path === base) {
      project.status = "active";
      return reply({ project });
    }
    const item = task(body.id, body.depends_on);
    project.controls.tasks.push(item);
    return reply({ item });
  };
  await show();
  for (const id of ["a", "b", "c"]) {
    if (id === "c") await click("목록");
    await click("일감 추가");
    await fill("id", id);
    await fill("title", id.toUpperCase());
    await fill("issue_number", String(calls.length + 1));
    await fill("acceptance", "검증");
    await fill("priority", "1");
    if (id === "b") await fill("depends_on", "a");
    await click("일감 저장");
  }
  await click("프로젝트 시작");
  expect(calls).toEqual([
    ...["a", "b", "c"].map((id, i) => [base + "/items", expect.objectContaining({
      id, title: id.toUpperCase(), priority: "1", issue_number: i + 1, acceptance: [{ id: expect.any(String), text: "검증" }], depends_on: i === 1 ? ["a"] : [],
    })]),
    [base, expect.objectContaining({ status: "active", expected_revision: 1 })],
  ]);
});

it("keeps focus, draft, current values and successors on conflict, and locks offline and regressing snapshots", async () => {
  const a = task("a");
  const b = task("b", ["a"]);
  Object.assign(b, { ready_after: "a" });
  project.controls.tasks = [a, b, task("c"), task("d", ["a", "c"])];
  const sent: unknown[] = [];
  write = (_, body) => {
    sent.push(body);
    Object.assign(a, { title: "서버 제목", revision: 2 });
    project.controls.event_seq++;
    return reply({ error: "변경됨", context: { reason: "item_revision_conflict" } }, 409);
  };
  await show();
  await fill("task", "a");
  expect(el.textContent).toContain("바로 뒤따르는 일감 · b, d");
  expect(el.textContent).toContain("이 일감이 끝나면 시작할 수 있는 일감 · b");
  await fill("title", "내 초안");
  field("title").focus();
  await click("일감 저장");
  expect(sent).toEqual([{ title: "내 초안", expected_revision: 1 }]);
  expect(document.activeElement).toBe(field("title"));
  expect(field("title").value).toBe("내 초안");
  expect(el.textContent).toContain("서버 제목");
  await click("새 버전에 내 변경 적용");
  await show(false);
  expect(button("일감 저장").disabled).toBe(true);
  expect(button("프로젝트 시작").disabled).toBe(true);
  project.controls.event_seq = 1;
  await settle(() => { void client.invalidateQueries({ queryKey: projectKey("p1") }); });
  await show();
  expect(button("일감 저장").disabled).toBe(true);
  expect(field("title").value).toBe("내 초안");
});

it.each([
  ["a new item", { id: "n1", title: "새 제목", priority: "0", issue_number: "7", acceptance: "첫째\n둘째" }],
  ["an edited item", { title: "고친 제목", priority: "0", issue_number: "7", acceptance: "첫째\n둘째" }],
])("keeps what was typed for %s while the controls are folded", async (_, typed) => {
  project.controls.tasks = [task("a")];
  await show();
  await ("id" in typed ? click("일감 추가") : fill("task", "a"));
  for (const [name, value] of Object.entries(typed)) await fill(name, value);
  await click("프로젝트 제어");
  expect([...el.querySelectorAll("form")].every((form) => form.closest("[hidden]"))).toBe(true);
  await click("프로젝트 제어");
  expect(field("title").closest("[hidden]")).toBeNull();
  expect(Object.fromEntries(Object.keys(typed).map((name) => [name, field(name).value]))).toEqual(typed);
});

it("keeps typing through a background refresh and saves the complete draft afterwards", async () => {
  project.status = "active";
  project.controls.tasks = [task("a")];
  let saved;
  write = (_, body) => {
    saved = body;
    return reply({ item: project.controls.tasks[0] });
  };
  await show();
  await fill("task", "a");
  await fill("title", "초");
  const fetch = globalThis.fetch;
  let release!: () => void;
  const pending = new Promise<void>((resolve) => { release = resolve; });
  vi.stubGlobal("fetch", async (...args: Parameters<typeof fetch>) => {
    await pending;
    return fetch(...args);
  });
  await settle(() => { void client.invalidateQueries({ queryKey: projectKey("p1") }); });
  expect(button("일감 저장").disabled).toBe(true);
  expect(field("title").readOnly).toBe(false);
  expect(field("acceptance").readOnly).toBe(false);
  expect(field("priority").disabled).toBe(false);
  await fill("title", "초안");
  await settle(release);
  await click("일감 저장");
  expect(saved).toEqual({ expected_revision: 1, title: "초안" });
});

it("keeps the draft when an old matching read follows a lost edit response", async () => {
  const a = task("a");
  project.controls.tasks = [a];
  await show();
  await fill("task", "a");
  await fill("title", "내 변경");
  const read = globalThis.fetch;
  write = () => {
    Object.assign(a, { revision: 3, title: "후속 변경" });
    project.controls.event_seq++;
    vi.stubGlobal("fetch", (path: string, init: RequestInit) => path === base + "/items/a"
      ? Promise.resolve(reply({ item: { ...a, revision: 2, title: "내 변경" } })) : read(path, init));
    throw new TypeError("response lost");
  };
  await click("일감 저장");
  expect(el.textContent).toContain("적용 여부를 확인할 수 없어요");
  expect(field("title").value).toBe("내 변경");
  expect(button("일감 저장").disabled).toBe(true);
});

it("reconciles a lost finish response and never repeats the escalation against a later run", async () => {
  project.status = "active";
  project.controls.stop_modes = ["finish", "immediate"];
  const calls: unknown[] = [];
  write = (path, body) => {
    calls.push([path, body]);
    if (body.mode === "finish") {
      project.control = "stopping";
      project.stop_mode = "finish";
      project.control_epoch++;
      Object.assign(project.controls, { stop_modes: ["immediate"], edit_denied: "project_stopping", sessions: 1, unsettled: 1 });
    } else {
      project.control = "running";
      project.stop_mode = null;
      project.control_epoch += 2;
      Object.assign(project.controls, { stop_modes: ["immediate", "finish"], edit_denied: null });
    }
    project.controls.event_seq += 3;
    throw new TypeError("response lost");
  };
  await show();
  await click("현재 단계 마무리");
  expect(el.textContent).toContain("서버 응답은 놓쳤지만 변경은 적용됐어요");
  expect(button("재개").disabled).toBe(true);
  await click("즉시 중단");
  expect(el.textContent).toContain("적용 여부를 확인할 수 없어요");
  expect(calls).toEqual(["finish", "immediate"].map((mode, index) =>
    [base + "/stop", expect.objectContaining({ mode, expected_control_epoch: index, expected_pipeline_revision: 1 })]));
});

it("keeps both stops locked through live, unknown and external work, then separates retry from resume", async () => {
  project.status = "active";
  project.control = "stopping";
  const failed = task("a");
  failed.status = "failed";
  project.controls.tasks = [failed];
  const calls: string[] = [];
  write = (path, body) => {
    calls.push(body.action ?? path);
    return reply({});
  };
  await show();
  await fill("task", "a");
  const refresh = () => settle(() => { void client.invalidateQueries({ queryKey: projectKey("p1") }); });
  for (const mode of ["finish", "immediate"] as const) {
    project.stop_mode = mode;
    for (const fact of ["sessions", "unknown", "external"] as const) {
      Object.assign(project.controls, { edit_denied: "project_stopping", sessions: 0, external: 0, unknown: 0, unsettled: 1, [fact]: 1 });
      await refresh();
      for (const name of ["일감 추가", "일감 취소", "재시도 준비", "재개"]) expect(button(name).disabled).toBe(true);
    }
  }
  project.control = "stopped";
  failed.retryable = true;
  Object.assign(project.controls, { edit_denied: null, sessions: 0, unsettled: 0, external: 0, can_resume: true });
  await refresh();
  await click("재시도 준비");
  expect(calls).toEqual(["reopen"]);
  await click("재개");
  expect(calls).toEqual(["reopen", base + "/resume"]);
});

it("edits dependencies of an incomplete draft during a live session and protects prior work", async () => {
  project.status = "active";
  const past = Object.assign(task("past"), { pinned_pipeline_revision: 1, status: "done", pinned_spec: { acceptance: [] } });
  const draft = Object.assign(task("draft"), { status: "draft", priority: null, acceptance: [] });
  Object.assign(project.controls, { sessions: 1, graph_denied: "project_session_live", tasks: [past, draft] });
  let saved;
  write = (path, body) => {
    saved = { path, body };
    return reply({ item: draft });
  };
  await show();
  await fill("task", "past");
  expect(field("depends_on").disabled).toBe(true);
  await fill("task", "draft");
  expect(field("depends_on").disabled).toBe(false);
  Object.assign(project.controls, { external: 1, unknown: 1, unsettled: 2 });
  await settle(() => { void client.invalidateQueries({ queryKey: projectKey("p1") }); });
  expect(field("depends_on").disabled).toBe(false);
  await fill("depends_on", "past");
  await click("일감 저장");
  expect(saved).toEqual({ path: base + "/items/draft", body: { expected_revision: 1, depends_on: ["past"] } });
});

it("shows validation and server cycle paths while protecting pinned criteria and execution data", async () => {
  const a = task("a");
  Object.assign(a, { pinned_spec: { acceptance: [{ id: "original", text: "고정 기준" }] } });
  project.controls.tasks = [a, task("b", ["a"])];
  const sent: unknown[] = [];
  write = (_, body) => {
    sent.push(body);
    return reply({ error: "순환", context: { reason: "dependency_cycle", path: ["a", "b", "a"] } }, 422);
  };
  await show();
  await fill("task", "a");
  expect(field("acceptance").disabled).toBe(true);
  await fill("depends_on", "missing");
  expect(button("일감 저장").disabled).toBe(true);
  await fill("depends_on", "b,b");
  expect(button("일감 저장").disabled).toBe(true);
  await fill("depends_on", "b");
  await click("일감 저장");
  await click("프로젝트 제어");
  const refused = [...el.querySelectorAll("[role=status]")].find((line) => line.textContent!.includes("a → b → a"));
  expect(refused!.closest("[hidden]")).toBeNull();
  expect(sent).toEqual([{ expected_revision: 1, depends_on: ["b"] }]);
});

it("copies only the link, observation, revision, event and state, and never turns an unknown run into completion", async () => {
  project.status = "active";
  const a = task("a");
  Object.assign(a, { run_state: "unknown", phases: [{ stage: "make", kind: "unknown", round: 1 }], status: "running", title: "private title", pending: { reason: "unknown", stage: null, text: "private note" } });
  Object.assign(project.controls, { tasks: [a], unknown: 1, unsettled: 1 });
  Object.assign(project.counts, { done: 1, active: 0 });
  const copy = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
  await show();
  await fill("task", "a");
  await click("상태 복사");
  const parts = copy.mock.calls[0][0].split(" · ");
  expect(parts).toEqual([expect.stringMatching(/\/projects\?id=p1&item=a$/), expect.stringMatching(/^\d{4}-.*Z$/), "r1", "#7", "확인 불가"]);
  expect(el.querySelector("header")?.textContent).not.toContain("끝남");
  copy.mockRestore();

  const { pathname, search } = new URL(parts[0]);
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: window.innerWidth <= Number(query.match(/max-width: (\d+)px/)?.[1]), addEventListener() {}, removeEventListener() {},
  }));
  for (const width of [390, 820, 1440]) {
    vi.stubGlobal("innerWidth", width);
    for (const theme of ["light", "dark"]) {
      document.documentElement.dataset.theme = theme;
      const fresh = new QueryClient();
      await settle(() => root.render(
        <QueryClientProvider client={fresh}><MemoryRouter key={width + theme} initialEntries={[pathname + search]}>
          <ProjectsPage language="ko" wsConnected />
        </MemoryRouter></QueryClientProvider>,
      ));
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      const detail = document.querySelector('[data-testid="project-item"]')!;
      expect(detail.querySelector("h2")?.textContent).toBe("private title");
      expect(detail.querySelector('[data-testid="item-now"]')?.textContent).toContain("확인 불가");
      expect(detail.querySelector('[data-testid="item-next"]')?.textContent).toContain("실행 상태를 확인");
      expect(Boolean(detail.closest("aside"))).toBe(width === 1440);
      await act(async () => root.render(null));
      fresh.clear();
    }
  }
});

it("lets a user cancel or prepare retry for a failed item directly from the item detail panel", async () => {
  project.status = "active";
  project.control = "running";
  project.board = [
    { id: "$todo", name: "시작 전", kind: "todo" },
    { id: "make", name: "작업", kind: "active" },
    { id: "$done", name: "끝남", kind: "done" },
  ];
  project.stage_counts = [{ board_stage: "make", count: 1 }];
  const failed: ReturnType<typeof task> = Object.assign(task("f1"), {
    status: "failed",
    board_stage: "make",
    phases: [{ stage: "make", kind: "failed", round: 0 }],
    waiting: { reason: "failed", text: "권한 요청에 답이 없어 멈췄습니다.", decision_request_id: null },
    stages: [{ id: "make", key: "", state: "stopped", attempt: 1, started: true, run_id: "r1", thread: null, retry_reasons: [] }],
  });
  project.controls.tasks = [failed];
  const actions: string[] = [];
  write = (_, body) => {
    actions.push(body.action);
    if (body.action === "cancel") {
      failed.status = "cancelled";
      failed.board_stage = "$done";
      failed.waiting = null;
      failed.phases = [{ stage: "$done", kind: "cancelled", round: 0 }];
      project.stage_counts = [{ board_stage: "$done", count: 1 }];
    }
    if (body.action === "reopen") {
      failed.status = "running";
      failed.retryable = false;
      failed.waiting = null;
      failed.phases = [{ stage: "make", kind: "stopped", round: 0 }];
    }
    failed.revision += 1;
    project.controls.event_seq += 1;
    return reply({ item: failed, cancel: [] });
  };
  vi.stubGlobal("fetch", async (path: string, init: RequestInit) => {
    if (init.body) return write(path, JSON.parse(String(init.body)));
    if (path === base) return reply({ project });
    if (path.startsWith(base + "/items/f1")) return reply({ item: failed });
    if (path.includes("board_stage=make")) return reply({ items: failed.board_stage === "make" ? [failed] : [], next_cursor: null });
    return reply({ items: failed.board_stage === "$done" ? [failed] : [], next_cursor: null });
  });

  await settle(() => root.render(
    <QueryClientProvider client={client}>
      <MemoryRouter initialEntries={["/projects?id=p1&item=f1"]}>
        <ProjectsPage language="ko" wsConnected />
      </MemoryRouter>
    </QueryClientProvider>,
  ));
  const detail = () => document.querySelector('[data-testid="project-item"]')!;
  const detailButton = (name: string) => [...detail().querySelectorAll("button")].find((b) => b.textContent === name)!;

  expect(detail().querySelector('[data-testid="item-next"]')?.textContent).toBe("일감을 취소하거나 프로젝트를 멈춘 뒤 다시 시도할 수 있어요");
  expect(detailButton("일감 취소").disabled).toBe(false);
  expect(detailButton("재시도 준비").disabled).toBe(true);
  expect(detail().querySelector('[data-testid="item-actions"]')?.textContent).toContain("프로젝트 제어에서 먼저 멈춘 뒤 재시도 준비를 누를 수 있어요.");

  project.control = "stopped";
  project.controls.can_resume = true;
  failed.retryable = true;
  project.controls.event_seq += 1;
  await settle(() => { void client.invalidateQueries({ queryKey: projectKey("p1") }); });
  expect(detailButton("재시도 준비").disabled).toBe(false);
  await settle(() => detailButton("재시도 준비").click());
  expect(actions).toEqual(["reopen"]);
  expect(detail().textContent).toContain("재시도 준비를 마쳤어요");

  failed.status = "failed";
  failed.board_stage = "make";
  failed.waiting = { reason: "failed", text: "다시 실패", decision_request_id: null };
  failed.phases = [{ stage: "make", kind: "failed", round: 0 }];
  failed.revision += 1;
  project.control = "running";
  project.controls.can_resume = false;
  project.controls.event_seq += 1;
  await settle(() => { void client.invalidateQueries(); });
  await settle(() => detailButton("일감 취소").click());
  expect(actions).toEqual(["reopen", "cancel"]);
  expect(detail().querySelector('[data-testid="item-actions"]')).toBeNull();
  expect(detail().textContent).toContain("일감을 취소했어요.");
});
