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
import { ProjectScopeProvider } from "./workspaces";

vi.mock("../../contexts/WorkspaceContext", () => ({ useWorkspaceAgents: () => [] }));

const fields = { id: "draft", name: "프로젝트".repeat(40), repo: "owner/repo", description: "초안 검토", umbrella_issue: "7438" };
const project = { ...fields, workspace_id: "lab", status: "planned", umbrella_issue: 7438 };
const pipeline = { pipeline: "docs", stages: [{ id: "make", name: "만들기", run: { tool: "write" }, outputs: { doc: "data" } }] };
const source = projectFixture({ workspace_id: "lab", name: "기존".repeat(100), pipeline_revision: 7 });
const made = projectFixture({ id: fields.id, name: fields.name, workspace_id: "lab", status: "planned", counts: { total: 0, todo: 0, active: 0, done: 0, waiting: 0, pending: 0 } });
const writes: unknown[] = [];
let projects: Project[];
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
  projects = [projectFixture({ id: "other", name: "다른 공간" })];
  const workspace = { project_count: 0, nodes: [], tools: ["write"] };
  const workspaces = [
    { ...workspace, id: "agentdesk", name: "이전", order: 0, decision_agent: null },
    { ...workspace, id: "lab", name: "연구", order: 1, decision_agent: "owner" },
  ];
  vi.stubGlobal("fetch", async (path: string, init: RequestInit) => {
    if (init.method && init.method !== "GET") {
      writes.push([init.method, path, JSON.parse(String(init.body))]);
      if (projects.includes(source)) return Response.json({ error: "중복된 식별자" }, { status: 409 });
      projects.push(made);
      return Response.json({ project: made }, { status: 201 });
    }
    if (path === "/api/workspaces") return Response.json({ workspaces });
    if (path.startsWith("/api/projects?")) return Response.json({ projects, next_cursor: null });
    if (path === "/api/projects/draft") return Response.json({ project: made });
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
