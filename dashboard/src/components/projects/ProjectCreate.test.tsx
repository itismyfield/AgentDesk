// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Project } from "../../api/projects";
import { STORAGE_KEYS } from "../../lib/storageKeys";
import ProjectsPage from "./ProjectsPage";
import { projectFixture } from "./projectFixtures";
import { projectListKey } from "./projectQueries";
import { freshDefinition, PABCD_DRAFT, type Definition } from "./pipelineDefinition";
import pabcd from "./pabcd.json";
import { ProjectScopeProvider } from "./workspaces";

vi.mock("../../contexts/WorkspaceContext", () => ({ useWorkspaceAgents: () => [] }));

const fields = { id: "draft", name: "프로젝트".repeat(40), repo: "owner/repo", description: "초안 검토", umbrella_issue: "7438" };
const project = { ...fields, workspace_id: "lab", status: "planned", umbrella_issue: 7438 };
const pipeline = { pipeline: "docs", stages: [{ id: "make", name: "만들기", run: { tool: "write" }, outputs: { doc: "data" } }] };
const source = projectFixture({ workspace_id: "lab", name: "기존".repeat(100), pipeline_revision: 7 });
const made = projectFixture({ id: fields.id, name: fields.name, workspace_id: "lab", status: "planned", counts: { total: 0, todo: 0, active: 0, done: 0, waiting: 0, pending: 0 } });
const writes: unknown[] = [];
let projects: Project[];
let savedDefinition: Definition | undefined;
let generated: Definition;
let hasVerificationTool: boolean;
const previewCalls: unknown[] = [];
const choice = (value: string, label = value) => ({ value, label, description: "" });
const candidates = ["owner", "tester", "agent-tester"].flatMap(agent => ["claude", "codex"].map(provider => ({
  ...choice(`${agent}/${provider}//`, provider), provider, by: { agent, provider },
})));
function draftOptions(definition: Definition) {
  return {
    roles: Object.keys(definition.roles ?? {}).map(role => ({ ...choice(role), models: candidates })),
    stages: definition.stages.map(s => choice(s.id, s.name)), failures: [choice("default")],
    actions: [
      choice("", "에이전트에게 맡기기"), { ...choice("write", "문서 작성"), outputs: { result: "data" }},
      { ...choice("land_pr", "합칠 준비"), outputs: { pr: "data" }, failures: [choice("conflict")] },
      { ...choice("ci_status", "필수 검사"), measures: ["required_failed", "required_missing"].map(m => ({ ...choice(m), boolean: false, unit: "" })) },
    ].filter(action => hasVerificationTool || action.value !== "ci_status"),
    operators: [choice("=="), choice(">=")], booleans: [choice("true"), choice("false")],
  };
}
let client: QueryClient;
let root: Root;
let container: HTMLDivElement;

const settle = () => act(async () => { await vi.advanceTimersByTimeAsync(10); });
const button = (name: string) => [...container.querySelectorAll("button")].find((el) => el.textContent === name);
const press = (key: string) => act(async () => {
  document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
});
const field = (name: string) => container.querySelector<HTMLInputElement | HTMLTextAreaElement>(`[name="${name}"]`)!;
function fill(name: string, value: string) {
  const el = field(name);
  const prototype = el instanceof HTMLInputElement ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
  Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(el, value);
  el.dispatchEvent(new Event("input", { bubbles: true }));
}

beforeEach(async () => {
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("innerWidth", 390);
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: window.innerWidth <= Number(query.match(/max-width: (\d+)px/)?.[1]), addEventListener() {}, removeEventListener() {},
  }));
  writes.length = 0;
  previewCalls.length = 0;
  savedDefinition = undefined;
  generated = { ...pipeline, roles: {} };
  hasVerificationTool = true;
  projects = [projectFixture({ id: "other", name: "다른 공간" })];
  const workspace = { project_count: 0, nodes: [], tools: ["write"] };
  const workspaces = [
    { ...workspace, id: "agentdesk", name: "이전", order: 0, decision_agent: null },
    { ...workspace, id: "lab", name: "연구", order: 1, decision_agent: "owner" },
  ];
  vi.stubGlobal("fetch", async (path: string, init: RequestInit) => {
    if (path === "/api/projects/pipeline/draft") {
      const body = JSON.parse(String(init.body));
      previewCalls.push(body);
      return Response.json({ definition: generated, options: draftOptions(generated), revision: null });
    }
    if (path === "/api/projects/pipeline/options") {
      const body = JSON.parse(String(init.body));
      previewCalls.push(body);
      return Response.json(draftOptions(body.definition));
    }
    if (init.method && init.method !== "GET") {
      writes.push([init.method, path, JSON.parse(String(init.body))]);
      if (projects.includes(source)) return Response.json({ error: "중복된 식별자" }, { status: 409 });
      savedDefinition = JSON.parse(String(init.body)).pipeline;
      projects.push(made);
      return Response.json({ project: made }, { status: 201 });
    }
    if (path === "/api/workspaces") return Response.json({ workspaces });
    if (path.startsWith("/api/projects?")) return Response.json({ projects, next_cursor: null });
    if (path === "/api/projects/draft") return Response.json({ project: made });
    if (path === "/api/projects/draft/pipeline/revisions") return Response.json({ revisions: [] });
    if (path === "/api/projects/draft/pipeline" && savedDefinition) return Response.json({
      pipeline: { id: "revision", project_id: made.id, revision: 1, actor: "owner", reason: "draft",
        created_at: made.created_at, definition: savedDefinition },
      options: draftOptions(savedDefinition),
    });
    return Response.json({ items: [], next_cursor: null });
  });
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
  client = new QueryClient();
  await act(async () => root.render(
    <QueryClientProvider client={client}><MemoryRouter initialEntries={["/projects"]}>
      <ProjectScopeProvider><ProjectsPage language="ko" /></ProjectScopeProvider>
    </MemoryRouter></QueryClientProvider>,
  ));
  await settle();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  client.clear();
  localStorage.removeItem(STORAGE_KEYS.dashboardWorkspace);
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function openDraft() {
  expect(button("새 프로젝트")).toBeUndefined();
  await act(async () => container.querySelector<HTMLButtonElement>("[data-testid=workspace-switcher]")!.click());
  await press("ArrowDown");
  await act(async () => (document.activeElement as HTMLButtonElement).click());
  expect(button("새 프로젝트"), "등록된 공간에서 프로젝트 생성").toBeDefined();
  await act(async () => button("새 프로젝트")!.click());
  await act(async () => { for (const [name, value] of Object.entries(fields)) fill(name, value); });
}

it("creates one planned project from an empty workspace and opens its detail", async () => {
  await openDraft();
  const save = container.querySelector<HTMLButtonElement>('button[type="submit"]')!;
  await act(async () => fill("pipeline", "{"));
  await act(async () => save.click());
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("JSON");
  expect(field("pipeline").value).toBe("{");
  expect(writes).toEqual([]);
  await act(async () => fill("pipeline", JSON.stringify(pipeline)));
  await act(async () => { save.click(); save.click(); });
  await settle();
  expect(writes).toEqual([["POST", "/api/projects", { project, pipeline }]]);
  expect(container.querySelector("h1")?.textContent).toBe(fields.name);
  expect(container.querySelector("header")?.textContent).toContain("시작 전");
  await act(async () => container.querySelector<HTMLAnchorElement>('a[href="/projects"]')!.click());
  await settle();
  expect(container.querySelector('[data-project-id="draft"]')?.textContent).toContain(fields.name);
});

it("copies only a local definition by keyboard at 390px and keeps a rejected draft through refresh", async () => {
  projects.push(source);
  await act(async () => client.invalidateQueries({ queryKey: projectListKey }));
  await settle();
  await openDraft();
  const select = container.querySelector<HTMLButtonElement>('[role="combobox"]')!;
  select.focus();
  await press("Enter");
  const list = container.querySelector('dialog [role="listbox"]');
  expect(list?.textContent).toContain(source.name);
  expect(list?.textContent).not.toContain("다른 공간");
  await press("ArrowDown");
  await press("Enter");
  expect(document.activeElement).toBe(select);
  expect(select.textContent).toContain(source.name);
  await act(async () => container.querySelector("form")!.requestSubmit());
  await settle();
  expect(writes).toEqual([["POST", "/api/projects", { project, pipeline_from: source.id }]]);
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("중복된 식별자");
  expect(select.textContent).toContain(source.name);
  projects = projects.filter((p) => p !== source);
  await act(async () => client.invalidateQueries({ queryKey: projectListKey }));
  await settle();
  for (const [name, value] of Object.entries(fields)) expect(field(name).value).toBe(value);
  expect(container.querySelector<HTMLButtonElement>('button[type="submit"]')?.disabled).toBe(true);
});

const click = (element: HTMLElement | undefined | null) => act(async () => {
  expect(element).toBeTruthy();
  element!.click();
});
const stage = (id: string) => container.querySelector<HTMLButtonElement>(`[data-stage-id="${id}"]`);
const byLabel = (label: string) => container.querySelector<HTMLElement>(`[aria-label="${label}"]`);
async function pick(label: string, option: string) {
  const el = label ? byLabel(label) : container.querySelector<HTMLElement>('[role="combobox"]');
  await click(el);
  const selected = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(el => el.textContent === option);
  await click(selected);
  await settle();
}
async function stageText(label: string, value: string) {
  const el = byLabel(label) as HTMLInputElement;
  await act(async () => {
    expect(el).toBeTruthy();
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}
async function append(name: string, needs: string[]) {
  await click(button("단계 추가"));
  await click([...document.querySelectorAll<HTMLButtonElement>("[data-add-item]")].find(el => el.textContent?.includes("문서 작성")));
  await stageText("표시 이름", name);
  for (const parent of needs) await pick("앞 단계 추가", parent);
  await click(byLabel("설정 닫기"));
}

it.each([["빈 초안", 0], ["PABCD 예제 복제", pabcd.stages.length]] as const)(
  "edits %s without execution, saves parallel paths and reloads the independent definition", async (mode, initial) => {
    await openDraft();
    const original = structuredClone(pabcd);
    const sibling = freshDefinition(PABCD_DRAFT);
    await pick("", mode);
    expect(previewCalls).toHaveLength(1);
    expect(container.querySelectorAll("[data-stage-id]")).toHaveLength(initial);
    expect(button("초안 저장")?.hasAttribute("disabled")).toBe(true);
    if (initial) {
      hasVerificationTool = false;
      await act(async () => client.invalidateQueries({ queryKey: ["project-draft-options"] }));
      await settle();
      expect(container.textContent).toContain("ci_status 도구가 필요해요");
      expect(button("초안 저장")?.hasAttribute("disabled")).toBe(true);
      hasVerificationTool = true;
      await act(async () => client.invalidateQueries({ queryKey: ["project-draft-options"] }));
      await settle();
      for (const id of ["p", "a", "b", "d"]) {
        await click(stage(id));
        await pick("에이전트", "owner");
        if (id === "a") await pick("모델", "codex · 기본 모델owner");
        if (id === "a") await stageText("승인 조건 1", "복제본에서만 바꾼 승인 기준");
        await click(byLabel("설정 닫기"));
      }
    } else {
      await append("시작", []);
    }
    const parent = initial ? "D 완료 기록" : "시작";
    await append("분기 하나", [parent]);
    await append("분기 둘", [parent]);
    await append("합류", ["분기 하나", "분기 둘"]);
    expect(writes).toEqual([]);
    expect(pabcd).toEqual(original);
    expect(sibling).toEqual(freshDefinition(PABCD_DRAFT));
    await click(button("초안 저장"));
    await settle();
    expect(writes).toHaveLength(1);
    const [method, path, body] = writes[0] as [string, string, { project: typeof project; pipeline: Definition; pipeline_from?: string }];
    expect([method, path, body.project.status]).toEqual(["POST", "/api/projects", "planned"]);
    expect(body.pipeline_from).toBeUndefined();
    const names = new Map(body.pipeline.stages.map(s => [s.name, s.id]));
    expect(body.pipeline.stages.find(s => s.name === "합류")?.needs).toEqual([names.get("분기 하나"), names.get("분기 둘")]);
    if (initial) {
      expect(body.pipeline.roles?.reviewer?.[0]?.provider).toBe("codex");
      expect(body.pipeline.stages.find(s => s.id === "a")?.criteria).toEqual([{ id: "scope", text: "복제본에서만 바꾼 승인 기준" }, original.stages[1].criteria?.[1]]);
      const land = body.pipeline.stages.find(s => s.run.tool === "land_pr");
      expect(body.pipeline.stages.find(s => s.id === "c")).toMatchObject({
        judges: land?.id, pass: [{ measure: "required_failed", op: "==", value: 0 }, { measure: "required_missing", op: "==", value: 0 }],
      });
    }
    expect(pabcd).toEqual(original);
    expect(sibling).toEqual(freshDefinition(PABCD_DRAFT));
    await click([...container.querySelectorAll<HTMLElement>('[role="tab"]')].find(el => el.textContent === "파이프라인"));
    await settle();
    const join = names.get("합류");
    for (const branch of ["분기 하나", "분기 둘"]) {
      expect(container.querySelector(`[data-edge-id="${names.get(branch)}:${join}"]`)).toBeTruthy();
    }
    expect(writes).toHaveLength(1);
  });

it("always leaves one assignee in a stage that no longer follows its role", async () => {
  await openDraft();
  await pick("", "PABCD 예제 복제");
  await click(stage("d"));
  await pick("에이전트", "owner");
  expect(byLabel("담당 후보 1 삭제")).not.toBeNull();
  await pick("에이전트", "tester");
  expect(byLabel("담당 후보 1 삭제")).toBeNull();
  await pick("모델 추가", "codex · 기본 모델tester · agent-tester");
  await click(byLabel("담당 후보 1 삭제"));
  expect(byLabel("담당 후보 1 삭제")).toBeNull();
  await click(button("역할 기본값으로"));
  expect(stage("d")?.textContent).toContain("owner");
});

it("adds another agent as a second candidate of a new draft", async () => {
  const owner = { agent: "owner", provider: "claude" };
  const deep = { agent: "tester", provider: "codex", model: "deep", effort: "high" };
  const run = { agent: "maker", brief: "" };
  const hard = { id: "hard", name: "어려운 일", run: { ...run, candidates: [{ ...deep, level: "top", rework: false }] }, outputs: { doc: "data" } };
  generated = { pipeline: "docs", roles: { maker: [owner] }, stages: [hard, { id: "easy", name: "쉬운 일", run, outputs: { doc: "data" } }] };
  await openDraft();
  await click(button("초안 만들기"));
  await settle();
  await click(stage("easy"));
  await pick("모델 추가", "codex · deep · hightester");
  expect(stage("easy")?.textContent).toContain("ownertester");
  await click(button("저장"));
  await settle();
  expect(savedDefinition?.roles?.maker).toEqual([owner, deep]);
  expect(savedDefinition?.stages[0]).toEqual(hard);
});

it("generates a read-only project draft, restores the prior input on discard, and saves only on confirmation", async () => {
  await openDraft();
  await act(async () => fill("pipeline", JSON.stringify(pipeline)));
  await click(button("초안 만들기"));
  await settle();
  expect(previewCalls).toEqual([{ workspace_id: "lab", goal: fields.description }]);
  expect(writes).toEqual([]);
  expect(stage("make")).toBeTruthy();
  await click(stage("make"));
  await stageText("표시 이름", "수정한 초안");
  expect(container.textContent).toContain("수정한 초안");
  await click(button("버리기"));
  expect(field("pipeline").value).toBe(JSON.stringify(pipeline));
  expect(writes).toEqual([]);
  await click(button("초안 만들기"));
  await settle();
  await click(button("저장"));
  await settle();
  expect(writes).toEqual([["POST", "/api/projects", { project, pipeline: { ...pipeline, roles: {} } }]]);
});
