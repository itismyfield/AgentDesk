// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Project, ProjectItemDetail, TaskState } from "../../api/projects";
import { ProjectItemPanel } from "./ProjectItemPanel";
import { projectFixture, projectItemFixture } from "./projectFixtures";

vi.mock("../../contexts/WorkspaceContext", () => ({ useWorkspaceAgents: () => [] }));

const thread = "1585000000000000001";
const guild = "1585000000000000002";
const commit = "a".repeat(40);
const rollout = { hash: "sha256:" + "c".repeat(64), kind: "data", value: { deployed: "d".repeat(40) } };
const stamp = "2026-01-02T03:04:05Z";
const run = (id: string, provider = "claude") => ({
  id, item_uid: `uid-${id}`, stage_id: "implement", instance_key: "one", attempt: 3, kind: "work",
  pipeline_revision_id: "pinned", state: "settled", started_at: stamp, outcome: "passed", input: { refs: [] },
  executor: { type: "agent", lane: "lane", provider, model: "private-setting" },
  handle: { run_id: id, host: "mac", provider, account: "private-account", log: [
    `${stamp} dispatch turn=1`, `${stamp} refused turn=2 reason=/private/path`, `${stamp} exit turn=1 code=0`,
  ] },
  evidence: { token: "private-token", say: "private-input" },
});
let root: Root;
let container: HTMLElement;
let client: QueryClient;
let calls: string[];
let respond: (id: string) => unknown;
let round: number;
let links: Partial<ProjectItemDetail>;
const settle = () => act(async () => { await vi.advanceTimersByTimeAsync(10); });
async function show(id: string, project: Project = projectFixture()) {
  await act(async () => root.render(
    <QueryClientProvider client={client}><MemoryRouter>
      <ProjectItemPanel id={id} project={project} today="2026-12-20" language="ko" tr={(ko) => ko} />
    </MemoryRouter></QueryClientProvider>,
  ));
  await settle();
}
async function expand() {
  const stages = container.querySelector<HTMLButtonElement>("h3 button[aria-expanded=false]");
  if (stages) await act(async () => stages.click());
  const button = container.querySelector<HTMLButtonElement>("li button[aria-expanded=false]");
  expect(button).toBeTruthy();
  await act(async () => button!.click());
  await settle();
  await settle();
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  calls = [];
  round = 2;
  links = { depends_on: [], children: [] };
  client = new QueryClient();
  container = document.createElement("div");
  root = createRoot(container);
  vi.stubGlobal("fetch", async (path: string, init: RequestInit) => {
    calls.push(`${init.method ?? "GET"} ${path}`);
    const id = path.split("/").at(-1)!;
    const stage = { id: "implement", key: "one", state: "started", attempt: 2, run_id: id, thread: id === "tui" ? thread : null };
    const stages = id === "repeated" ? [
      { ...stage, id: "make", state: "passed", attempt: 1, run_id: null, retry_reasons: [] },
      { ...stage, state: "passed", attempt: 3, duration_ms: 122000, retry_reasons: ["대기 시간 초기화", "main과 충돌"] },
    ] : [stage];
    const item = { ...projectItemFixture({ id }), uid: `uid-${id}`, pinned_pipeline_revision: 1, body: "", acceptance: [], stages, ...links };
    const work = { stage: { round }, inputs: { deploy: { rollout } }, submit: id === "make" || id === "archive" ? { outputs: { commit: "commit" } } : "private-form", previous: { handle: "private-log" } };
    if (path.includes("/items/")) return Response.json({ item });
    if (path.includes("/project-runs/")) return Response.json({ run: await respond(id), work });
    if (path.includes("/pipeline/revisions/")) return Response.json({ pipeline: { id: "pinned", definition: { stages: [{ id: stage.id, run: { agent: "reviewer" } }] } } });
    if (id === thread) return Response.json({ id, guild_id: guild });
    return new Response(null, { status: 404 });
  });
});
afterEach(async () => {
  await act(async () => root.unmount());
  client.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("explains each retry on expansion and leaves a first pass unnumbered", async () => {
  round = 3;
  respond = run;
  await show("repeated");
  await act(async () => container.querySelector<HTMLButtonElement>("h3 button")!.click());
  const rows = container.querySelectorAll("li");
  expect(rows[0].textContent).toMatch(/통과$/);
  expect(rows[1].textContent).toContain("세 번 만에 통과 · 2분 2초");
  expect(container.textContent).not.toContain("대기 시간 초기화");
  await expand();
  expect(Array.from(container.querySelectorAll("li li"), (row) => row.textContent)).toEqual([
    "1회차 · 대기 시간 초기화", "2회차 · main과 충돌",
  ]);
  expect(calls.filter((call) => call.includes("project-runs"))).toEqual(["GET /api/project-runs/repeated"]);
});

it("opens only the selected stage and reads its commit and public events without polling", async () => {
  respond = (id) => ({ ...run(id), outputs: [{ name: "draft", outputs: { commit: { kind: "commit", hash: commit } } }] });
  await show("make");
  expect(calls).toEqual(["GET /api/projects/p1/items/make"]);
  await expand();
  expect(container.textContent).toContain(commit);
  expect(container.textContent).toContain("역할리뷰");
  expect(container.textContent).toContain("exit turn=1 code=0");
  expect(container.textContent).toContain("쓴 모델확인 불가");
  expect(container.textContent).not.toContain("private");
  await act(async () => { await vi.advanceTimersByTimeAsync(120_000); });
  expect(calls.filter((call) => call.includes("project-runs"))).toEqual(["GET /api/project-runs/make"]);
});

it("shows the saved assignment reason only for the selected run", async () => {
  const why = "배정 규칙이 Codex를 골랐어요";
  const picked = "ROUTE engine=codex why=agy_off(limit)";
  respond = (id) => ({ ...run(id), evidence: id === "make" ? { assignment_reason: why, pick_reason: picked } : {} });
  await show("make");
  await expand();
  expect(container.textContent).toContain(why);
  expect(container.textContent).toContain(`고른 이유${picked}`);
  await show("verify");
  await expand();
  expect(container.textContent).not.toContain(why);
});

it("shows why a tool was called again only for the run that lost its answer", async () => {
  const why = "도구의 답을 못 읽음: EOF while parsing";
  respond = (id) => ({ ...run(id), executor: { type: "tool", tool: "land" },
    evidence: id === "make" ? { recalled: `${why} Bearer private-credential` } : {} });
  await show("make");
  await expand();
  expect(container.textContent).toContain(`다시 부른 이유${why} Bearer [REDACTED]`);
  await show("verify");
  await expand();
  expect(container.textContent).toContain("자동 도구");
  expect(container.textContent).not.toContain("다시 부른 이유");
});

it("keeps the retry verdict, observed model and log when an earlier verifier replies late", async () => {
  let release!: () => void;
  const hold = new Promise<void>((resolve) => { release = resolve; });
  respond = async (id) => {
    if (id === "verify") {
      await hold;
      return { ...run(id, "antigravity"), evidence: { model: "old-model" } };
    }
    return { ...run(id, "codex"), outcome: "failed", evidence: { model: "observed-model" },
      verdict: { report: { criteria: [{ id: "correct", pass: false, reason: "중복 제출" }], measures: { required_failed: 1 } } } };
  };
  await show("verify");
  await expand();
  expect(calls).toContain("GET /api/project-runs/verify");
  await show("review");
  await expand();
  release();
  await settle();
  expect(container.textContent).not.toContain("old-model");
  for (const fact of ["결과통과 못 함", "observed-model", "2 / 3", "중복 제출", "required_failed = 1", "dispatch turn=1"]) expect(container.textContent).toContain(fact);
});

it("keeps review evidence and masks credentials within the reason", async () => {
  const reason = "src/domain/tool_text.rs:7 계정 전환 뒤 중복 제출";
  const unavailable = "사용 가능한 계정 또는 레인 자리가 없습니다.";
  const credential = ["private", "credential"].join("-");
  const pat = ["github", "pat", "a".repeat(22), "b".repeat(59)].join("_");
  const access = ["AK", "IA", "Z".repeat(16)].join("");
  const home = "/Users/private";
  respond = (id) => ({ ...run(id, "codex"), outcome: "failed",
    failures: [{ class: "default", keys: [], reasons: [reason, `접근 거부 ${pat} ${access} ${home}/src/review.rs:9`], tests: ["tests/submit.rs"], from: null }],
    verdict: { report: { reason: unavailable, criteria: [{ id: "correct", pass: false, reason: `${reason} Bearer ${credential}` }] } },
  });
  await show("failed-review");
  await expand();
  expect(container.textContent).toContain(`correct ✗ ${reason} Bearer [REDACTED]`);
  expect(container.textContent).toContain(unavailable);
  const reasons = Array.from(container.querySelectorAll("dt")).find((term) => term.textContent === "판정 이유")?.nextElementSibling;
  expect(reasons?.textContent).not.toContain("default");
  expect(reasons?.textContent).toContain(reason);
  expect(reasons?.textContent).toContain("tests/submit.rs");
  expect(reasons?.textContent).toContain("접근 거부 [REDACTED] [REDACTED]");
  expect(reasons?.textContent).toContain("src/review.rs:9");
  for (const secret of [pat, access, home]) expect(container.textContent).not.toContain(secret);
  expect(container.textContent).not.toContain("private");
});

it("shows the human reason for an accepted decision", async () => {
  respond = (id) => ({ ...run(id), executor: { type: "decision" }, handle: null,
    input: { refs: [], ask: { options: [{ key: "approve", label: "승인" }] } },
    verdict: { choice: "approve", comment: "운영자 확인 후 승인" } });
  await show("decision");
  await expand();
  expect(container.textContent).toContain("결과통과 · 승인");
  expect(container.textContent).toContain("판정 이유운영자 확인 후 승인");
});

it("opens the design file and shows the confirmed exit after inspection", async () => {
  const hash = "sha256:" + "b".repeat(64);
  respond = (id) => ({ ...run(id), handle: { ...run(id).handle,
    log: [`${stamp} exit turn=1 code=71`, `${stamp} inspect turn=1 code=0`, `${stamp} inspect turn=1 code=0 account=private`] },
    outputs: [{ name: "draft", outputs: { design: { kind: "file", hash }, invalid: { kind: "file", hash: "../private" } } }] });
  await show("design");
  await expand();
  expect(container.querySelector("a")?.getAttribute("href")).toBe(`/api/project-artifacts/${hash}`);
  expect(container.textContent).toContain("inspect turn=1 code=0");
  expect(container.innerHTML).not.toContain("private");
});

it("shows only the referenced deployment receipt when a historical run has no log", async () => {
  respond = (id) => ({ ...run(id), handle: { ...run(id).handle, log: undefined },
    input: { refs: [{ stage: "deploy", output: "rollout", hash: rollout.hash }, { stage: "merge", output: "main_commit", hash: commit }] } });
  await show("archive");
  await expand();
  expect(container.textContent).toContain(rollout.value.deployed);
  expect(container.textContent).toContain("산출물확인 불가");
  expect(container.textContent).toContain(commit);
  expect(container.textContent).not.toContain("실행 로그");
  expect(container.textContent).not.toContain("private");
});

it("shows the deployed revision alongside the receipt digest in deployment outputs", async () => {
  respond = (id) => ({ ...run(id), executor: { type: "tool", tool: "deploy_seen" }, handle: null,
    outputs: [{ name: "release", outputs: { rollout } }] });
  await show("deploy");
  await expand();
  expect(container.textContent).toContain(rollout.hash);
  expect(container.textContent).toContain(rollout.value.deployed);
  expect(container.querySelector("a")).toBeNull();
});

it("withholds evidence from a different item, instance, stage, run or round", async () => {
  for (const [key, value] of Object.entries({ item_uid: "other", instance_key: "two", stage_id: "other", id: "other", attempt: 1 })) {
    if (key === "attempt") round = 1;
    respond = (id) => ({ ...run(id), [key]: value });
    await show(key);
    await expand();
    expect(container.textContent).toContain("확인 불가");
    expect(container.textContent).not.toContain("dispatch");
  }
});

it("links the existing thread even without a log and never dispatches a session", async () => {
  respond = (id) => ({ ...run(id), handle: null, outcome: "cancelled", executor: { type: "agent", agent: "helper", provider: "claude" } });
  await show("tui");
  await settle();
  expect(container.querySelector("h3 button")?.getAttribute("aria-expanded")).toBe("false");
  expect(container.querySelector("a")?.href).toBe(`https://discord.com/channels/${guild}/${thread}`);
  await expand();
  expect(container.querySelector("a")?.href).toBe(`https://discord.com/channels/${guild}/${thread}`);
  expect(container.textContent).toContain("결과취소됨");
  expect(container.textContent).not.toContain("실행 로그");
  expect(calls.filter((call) => !call.startsWith("GET "))).toEqual([]);
});

it("omits pending and optional facts and uses only observed thread data after settlement", async () => {
  const agent = { type: "agent", provider: "codex", agent: "helper", model: "private-setting" };
  respond = (id) => ({ ...run(id), executor: agent, state: "started", outcome: null, handle: null });
  await show("running");
  await expand();
  const facts = () => container.querySelector("li dl")!.textContent;
  expect(facts()).toContain("역할리뷰");
  expect(facts()).not.toMatch(/started|reviewer|결과|컴퓨터|쓴 모델|판정 이유|산출물|검증|실행 로그|확인 불가|private/);
  respond = (id) => ({ ...run(id), executor: agent, handle: null, outcome: "errored", evidence: {
    session: { host: "mac-book-release", model: agent.model },
  } });
  await show("no-answer");
  await expand();
  expect(facts()).toContain("컴퓨터맥북쓴 모델확인 불가");
  expect(facts()).not.toMatch(/private|release/);
  respond = (id) => ({ ...run(id), executor: agent, handle: null, evidence: { model: "turn-model", session: { model: "later" } } });
  await show("transcript");
  await expand();
  expect(facts()).toContain("컴퓨터확인 불가쓴 모델turn-model");
  expect(facts()).not.toMatch(/later|private/);
});

it("shows cloud location, failure and only an HTTPS session link for a cloud run", async () => {
  const link = "https://cloud.example.org/session/one";
  const reason = "클라우드 실행 시간이 끝났어요";
  respond = (id) => ({
    ...run(id), node_id: id === "local" ? "here" : "cloud:lab-a", state: id === "active" ? "started" : "settled",
    outcome: id === "active" ? null : "errored", handle: { session: "private-session", url: id === "active" || id === "local" ? link
      : id === "http" ? "http://cloud.example.org/session/one" : id === "credential" ? "https://user:password@cloud.example.org/" : "javascript:alert(1)" },
    evidence: id === "active" ? {} : { error: reason },
  });
  await show("active");
  await expand();
  expect(container.textContent).toContain("실행 위치클라우드 · lab-a");
  const a = container.querySelector<HTMLAnchorElement>("li dl a");
  expect(a?.href).toBe(link);
  expect(a?.rel).toBe("noopener noreferrer");
  expect(container.textContent).not.toContain("private-session");
  for (const id of ["http", "credential", "script", "local"]) {
    await show(id);
    await expand();
    expect(container.querySelector("li dl a")).toBeNull();
    expect(container.textContent).toContain(reason);
    expect(container.textContent?.includes("클라우드 · lab-a")).toBe(id !== "local");
  }
  expect(calls.filter((call) => !call.startsWith("GET "))).toEqual([]);
});

it("follows the split children of an open parent through the project state", async () => {
  const child = (id: string, title: string, status: TaskState["status"]) => ({ id, title, status, board_stage: "implement", depends_on: [] });
  const children = [child("first", "저장 칸 추가", "running"), child("second", "화면 연결", "running"), child("third", "옛 화면 정리", "running")];
  links = { depends_on: ["first", "outside", "second", "third"], children };
  const task = (id: string, title: string, status: TaskState["status"], kind: string = status): TaskState => ({
    id, title, status, number: id === "outside" ? 12 : 7, revision: 1, phases: [{ stage: null, kind, round: 1 }], waiting: null, pending: null,
    run_state: null, retryable: false, depends_on: [], ready_after: null,
  });
  const project = (second: TaskState) => projectFixture({
    controls: {
      event_seq: 1, sessions: 0, unsettled: 0, unknown: 0, external: 0, graph_denied: null, edit_denied: null, can_start: false, can_resume: false, stop_modes: [],
      tasks: [task("first", "저장 칸 추가", "done"), task("outside", "먼저 할 일", "running", "making"), second, task("third", "옛 화면 정리", "cancelled")],
    },
  });
  const fact = (label: string) => Array.from(container.querySelectorAll("dt")).find((term) => term.textContent === label)?.nextElementSibling;
  const rows = (label: string) => Array.from(fact(label)?.querySelectorAll("a") ?? [], (link) => [link.textContent, link.getAttribute("href")]);

  await show("parent", project(task("second", "화면 연결", "running", "making")));
  expect(fact("나눈 일감")?.textContent).toContain("2개 중 1개 끝남");
  expect(rows("나눈 일감")).toEqual([
    ["저장 칸 추가 · 끝남", "/projects?id=p1&item=first"],
    ["화면 연결 · 만드는 중", "/projects?id=p1&item=second"],
    ["옛 화면 정리 · 취소됨", "/projects?id=p1&item=third"],
  ]);
  expect(rows("앞선 일감")).toEqual([["#12 먼저 할 일 · 만드는 중", "/projects?id=p1&item=outside"]]);

  await show("parent", project(task("second", "화면 연결", "done")));
  expect(fact("나눈 일감")?.textContent).toContain("2개 중 2개 끝남");
  expect(rows("나눈 일감")[1][0]).toBe("화면 연결 · 끝남");
  expect(calls).toEqual(["GET /api/projects/p1/items/parent"]);
});
