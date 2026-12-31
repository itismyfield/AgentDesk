// @vitest-environment happy-dom

import { act, type ReactNode, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { OnboardingEngine, OnboardingEnginesResponse, OnboardingProgram } from "../../api/generated/dashboardResponses";
import OnboardingWizard from "../OnboardingWizard";
import { EngineSection, useEngineSetup } from "./EngineSetup";
import { OnboardingWizardLayout } from "./OnboardingWizardLayout";
import { SetupFollowUp } from "./SetupFollowUp";

let root: Root;
let container: HTMLDivElement;
const calls: [string, unknown][] = [];
let replies: Record<string, unknown> = {};
const ko = (text: string) => text;

const COMMAND = "curl -fsSL https://example.test/install.sh | sh";
const engine = (name: string, usability: OnboardingEngine["usability"], install: OnboardingEngine["install"] = { kind: "run", value: COMMAND }): OnboardingEngine =>
  ({ engine: name, note: `${name} 설명`, usability, install });
const pg: OnboardingProgram = { id: "postgres", name: "PostgreSQL", note: "DB 연결", state: "ready", install: { kind: "open", value: "https://example.test/pg" }, manual: "DB 연결 확인", required: true };

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  calls.length = 0;
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    calls.push([`${method} ${url}`, init?.body ? JSON.parse(String(init.body)) : undefined]);
    return { ok: true, status: 200, json: async () => replies[`${method} ${url}`] };
  });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const settle = () => new Promise((done) => setTimeout(done));
const show = (node: ReactNode) => act(async () => { root.render(node); await settle(); });
const button = (label: string) => [...container.querySelectorAll("button")].find((item) => item.textContent === label);
const click = (label: string) => act(async () => { button(label)!.click(); await settle(); });
const type = (label: string, value: string) => act(async () => {
  const input = container.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)!;
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
});

function Engines() {
  const setup = useEngineSetup(true, ...useState<string | null>(null))!;
  return <><output>{setup.engine}</output><output data-testid="required-ready">{String(setup.ready)}</output><EngineSection setup={setup} tr={ko} /></>;
}
const showEngines = (found: Omit<OnboardingEnginesResponse, "programs"> & { programs?: OnboardingProgram[] }, key?: string) => {
  replies = { "GET /api/onboarding/engines": { programs: [pg], ...found } };
  return show(<Engines key={key} />);
};

it("runs an install only after the person agrees and retries just that step", async () => {
  await showEngines({ engines: [engine("hc", { state: "absent" }), engine("rex", { state: "absent" }, { kind: "open", value: "https://example.test/rex" })], selected: null, step: "install" });
  expect(container.textContent).toContain(COMMAND);
  expect(container.querySelector("a")!.getAttribute("href")).toBe("https://example.test/rex");
  expect(calls.filter(([url]) => url.startsWith("POST"))).toEqual([]);

  replies["POST /api/onboarding/install-engine"] = { error: "no network" };
  await click("이 명령으로 설치");
  expect(container.textContent).toContain("no network");
  expect(container.textContent).toContain(COMMAND);

  replies["POST /api/onboarding/install-engine"] = { error: null };
  replies["GET /api/onboarding/engines"] = { engines: [engine("hc", { state: "usable" })], selected: "hc", step: "chosen", programs: [pg] };
  await click("이 명령으로 설치");
  expect(calls.filter(([url]) => url.startsWith("POST"))).toEqual(Array(2).fill(["POST /api/onboarding/install-engine", { engine: "hc" }]));
  expect(container.querySelector("output")!.textContent).toBe("hc");
  expect(container.textContent).toContain("hc 하나만 쓸 수 있어 기본 엔진으로 정했어요.");
});

it("shows a silent engine's own error without offering a reinstall", async () => {
  await showEngines({ engines: [engine("hc", { state: "unanswered", error: "socket refused" }), engine("rex", { state: "absent" })], selected: null, step: "recheck" });
  expect(container.textContent).toContain("socket refused");
  expect(container.textContent).toContain("다시 확인");
  expect(container.querySelectorAll("button, a")).toHaveLength(0);
});

it("lets the person switch away from the preselected engine", async () => {
  await showEngines({ engines: [engine("hc", { state: "usable" }), engine("rex", { state: "usable" })], selected: "hc", step: "ask" });
  expect(container.querySelector<HTMLInputElement>("input:checked")!.value).toBe("hc");
  await act(async () => container.querySelector<HTMLInputElement>('input[value="rex"]')!.click());
  expect(container.querySelector("output")!.textContent).toBe("rex");
});

it("recommends only missing programs and installs only the explicitly selected item", async () => {
  const optional = (id: string, name: string, note: string, manual = "설치 안내"): OnboardingProgram =>
    ({ id, name, note, manual, required: false, state: "missing", install: { kind: "open", value: "https://example.test/download" } });
  const programs: OnboardingProgram[] = [
    pg,
    { ...optional("gh", "gh", "이슈 동기화"), install: { kind: "run", value: "fixture-install-gh" } },
    optional("cua-driver", "cua-driver", "화면 조작", "접근성 권한은 직접 허용"),
    optional("ego-browser", "ego lite", "로그인된 웹사이트에서 작업"),
    optional("tailscale", "Tailscale", "다른 기기 연결"),
  ];
  const found: OnboardingEnginesResponse = { engines: [engine("hc", { state: "usable" })], selected: "hc", step: "chosen", programs };
  await showEngines(found);
  const recommended = () => container.querySelector('[aria-label="있으면 좋은 프로그램"]')!;
  expect(recommended()).not.toBeNull();
  for (const item of programs.slice(1)) {
    expect(recommended().textContent).toContain(item.name);
    expect(recommended().textContent).toContain(item.note);
  }
  expect(recommended().textContent).toContain("접근성 권한은 직접 허용");
  expect(container.querySelector('[data-testid="required-ready"]')!.textContent).toBe("true");
  expect(calls.filter(([url]) => url.startsWith("POST"))).toEqual([]);
  replies["POST /api/onboarding/install-engine"] = { error: "fixture install failed" };
  await click("이 명령으로 설치");
  expect(container.querySelector('[data-testid="required-ready"]')!.textContent).toBe("true");
  expect(container.textContent).toContain("fixture install failed");
  const after = { ...found, programs: programs.map((item) => item.id === "gh" ? { ...item, state: "ready" as const } : item) };
  replies["POST /api/onboarding/install-engine"] = { error: null };
  replies["GET /api/onboarding/engines"] = after;
  await click("이 명령으로 설치");
  expect(calls.filter(([url]) => url.startsWith("POST"))).toEqual(Array(2).fill(["POST /api/onboarding/install-engine", { engine: "gh" }]));
  expect(recommended().textContent).not.toContain("이슈 동기화");
  await showEngines(after, "reopened");
  expect(recommended().textContent).not.toContain("이슈 동기화");
});

it("allows setup without a terminal engine only where the server requires none", async () => {
  const found = { engines: [], selected: null, step: "not_required" as const };
  await showEngines(found);
  expect(container.querySelector('[data-testid="required-ready"]')!.textContent).toBe("true");
  expect(container.textContent).not.toContain("터미널 엔진");
  await showEngines({ ...found, programs: [{ ...pg, state: "unavailable" }] }, "missing-db");
  expect(container.querySelector('[data-testid="required-ready"]')!.textContent).toBe("false");
});

it("requires Windows communications programs without offering an automatic adapter installation", async () => {
  const programs: OnboardingProgram[] = [pg, ...["node", "claude-acp", "codex-acp", "acp-initialize"].map((id): OnboardingProgram => ({
    id, name: id, note: "통신 프로그램 확인", state: id === "node" ? "missing" : id === "codex-acp" ? "unavailable" : "ready",
    install: { kind: "open", value: "https://example.test/guide" }, manual: "설치와 초기화를 확인하세요.", required: true,
  }))];
  const found = { engines: [], selected: null, step: "not_required" as const, programs };
  const ready = () => container.querySelector('[data-testid="required-ready"]')!.textContent;
  await showEngines(found);
  expect(ready()).toBe("false");
  expect(container.textContent).toContain("codex-acp");
  expect(container.textContent).not.toContain("터미널 엔진");
  expect(container.textContent).not.toContain("이 명령으로 설치");
  await showEngines({ ...found, programs: programs.map((item) => ({ ...item, state: "ready" as const })) }, "manual-install-complete");
  expect(ready()).toBe("true");
  expect(calls.filter(([url]) => url.startsWith("POST"))).toEqual([]);
});

it("requires a ready database and a usable selected engine even when all optional programs are skipped", async () => {
  const found = { engines: [engine("hc", { state: "usable" })], selected: "hc" as const, step: "chosen" as const };
  const ready = () => container.querySelector('[data-testid="required-ready"]')!.textContent;
  await showEngines({ ...found, programs: [{ ...pg, state: "unavailable", manual: "DB 설치 필요" }] }, "missing-db");
  expect(ready()).toBe("false");
  expect(container.textContent).toContain("DB 설치 필요");
  expect(container.querySelector('a[href="https://example.test/pg"]')).not.toBeNull();
  await showEngines({ ...found, engines: [engine("hc", { state: "absent" })], selected: null, step: "install" }, "missing-engine");
  expect(ready()).toBe("false");
  await showEngines(found, "ready");
  expect(ready()).toBe("true");
  expect(calls.filter(([url]) => url.startsWith("POST"))).toEqual([]);
});

const check = (id: string, status: string, detail: string, extra = {}) => ({ id, name: id, status, detail, guidance: null, next_steps: [], evidence: null, ...extra });
const showFollowUp = (memory: unknown) => {
  replies = {
    "GET /api/onboarding/memory": memory,
    "GET /api/doctor/startup/latest": { artifact: { checks: [
      check("server", "pass", "running"),
      check("codex", "pass", "not configured [x]"),
      check("vault", "pass", "no path", { evidence: { state: "missing_config" } }),
      check("disk", "warn", "low", { next_steps: ["df -h"] }),
      check("bot", "fail", "no token", { guidance: "agentdesk reconfigure" }),
    ] } },
  };
  return show(<SetupFollowUp channel="help-cc" tr={ko} />);
};
const states = () => Object.fromEntries([...container.querySelectorAll("li[data-state]")].map((row) => [row.querySelector("span.font-medium")!.textContent, row.lastElementChild!.textContent]));

it("maps the doctor result to four states and does not call an unanswered store connected", async () => {
  await showFollowUp({ connected: false, error: null, first_message: null });
  expect(states()).toEqual({ server: "정상", codex: "꺼짐", vault: "꺼짐", disk: "일부", bot: "오류", AnchorMind: "꺼짐" });
  expect(container.textContent).toContain("df -h");
  expect(container.textContent).toContain("agentdesk reconfigure");
  expect(container.querySelector('section[aria-label="직접 확인할 목록"]')).not.toBeNull();
  expect(container.textContent).not.toContain("연결돼 있어요");
});

it("connects without keeping the key on screen and asks nothing once connected", async () => {
  await showFollowUp({ connected: false, error: null, first_message: null });
  const form = container.querySelector("form");
  expect(form).not.toBeNull();
  const urlInput = form!.querySelector<HTMLInputElement>('input[aria-label="서버 주소"]')!;
  const keyInput = form!.querySelector<HTMLInputElement>('input[aria-label="접속 키"]')!;
  expect(urlInput.getAttribute("type")).toBe("url");
  expect(urlInput.getAttribute("autocomplete")).toBe("url");
  expect(keyInput.getAttribute("type")).toBe("password");
  expect(keyInput.getAttribute("autocomplete")).toBe("current-password");
  expect(keyInput.getAttribute("autocapitalize")).toBe("none");
  expect(keyInput.getAttribute("autocorrect")).toBe("off");
  expect(keyInput.getAttribute("spellcheck")).toBe("false");
  expect(keyInput.hasAttribute("data-1p-ignore")).toBe(false);
  expect(button("이 서버에 연결")!.getAttribute("type")).toBe("submit");
  expect(button("에이전트에게 보낼 설치 요청 준비")!.getAttribute("type")).toBe("button");
  expect(button("건너뛰기")!.getAttribute("type")).toBe("button");

  await act(async () => {
    form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await settle();
  });
  expect(calls.filter(([url]) => url.startsWith("POST"))).toEqual([]);

  const secret = ["fixture", "access"].join("-");
  await type("서버 주소", "http://memory.test");
  await type("접속 키", secret);
  replies["POST /api/onboarding/memory"] = { connected: false, error: "401", first_message: null };
  await click("이 서버에 연결");
  expect(calls.at(-1)).toEqual(["POST /api/onboarding/memory", { choice: "connect", url: "http://memory.test", key: secret }]);
  expect(container.textContent).toContain("401");
  expect(states().AnchorMind).toBe("오류");
  replies["POST /api/onboarding/memory"] = { connected: true, error: null, first_message: null };
  await act(async () => {
    form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await settle();
  });
  expect(calls.at(-1)).toEqual(["POST /api/onboarding/memory", { choice: "connect", url: "http://memory.test", key: secret }]);
  expect(states().AnchorMind).toBe("정상");
  expect(container.querySelector("input")).toBeNull();
  expect(container.innerHTML).not.toContain(secret);
});

it("keeps install-request and skip buttons from submitting the AnchorMind connect form", async () => {
  await showFollowUp({ connected: false, error: null, first_message: null });
  await type("서버 주소", "http://memory.test");
  await type("접속 키", ["fixture", "access"].join("-"));

  replies["POST /api/onboarding/memory"] = { connected: false, error: null, first_message: "설치해 줘" };
  await click("에이전트에게 보낼 설치 요청 준비");
  expect(calls.filter(([url]) => url === "POST /api/onboarding/memory")).toEqual([
    ["POST /api/onboarding/memory", { choice: "agent" }],
  ]);

  await type("접속 키", ["fixture", "access"].join("-"));
  replies["POST /api/onboarding/memory"] = { connected: false, error: null, first_message: null };
  await click("건너뛰기");
  expect(calls.filter(([url]) => url === "POST /api/onboarding/memory")).toEqual([
    ["POST /api/onboarding/memory", { choice: "agent" }],
    ["POST /api/onboarding/memory", { choice: "skip" }],
  ]);
});

it("gives the first message in restart-then-paste order with its channel", async () => {
  await showFollowUp({ connected: false, error: null, first_message: null });
  replies["POST /api/onboarding/memory"] = { connected: false, error: null, first_message: "설치해 줘" };
  await click("에이전트에게 보낼 설치 요청 준비");
  const steps = [...container.querySelectorAll("ol li")].map((item) => item.textContent);
  expect(steps[0]).toContain("agentdesk restart-dcserver");
  expect(steps[1]).toContain("#help-cc");
  expect(container.textContent).toContain("설치해 줘");
  expect(button("복사")).toBeDefined();
});

it("offers the skipped memory store as soon as an existing setup is reopened", async () => {
  replies = {
    "GET /api/onboarding/status": { completed: true, agent_count: 1, agents: [], guild_id: null, owner_id: null, bot_providers: { provider: null, provider2: null, provider3: null }, bot_tokens: { provider: null, command: null, notify: null, provider2: null, provider3: null }, draft_available: false, setup_mode: "rerun", resume_state: "none", completion_state: null, partial_apply: false, retry_recommended: false, rerun_policy: { applied: "reuse_existing", explicit: false, supported: ["reuse_existing", "replace_existing"] } },
    "GET /api/onboarding/draft": { draft: null },
    "GET /api/onboarding/memory": { connected: false, error: null, first_message: null },
    "GET /api/doctor/startup/latest": { artifact: null },
  };
  await show(<OnboardingWizard isKo onComplete={() => {}} />);
  await act(settle);
  expect(container.textContent).toContain("기억 저장소 (AnchorMind)");
  replies["POST /api/onboarding/memory"] = { connected: false, error: null, first_message: "설치해 줘" };
  await click("에이전트에게 보낼 설치 요청 준비");
  expect(container.textContent).toContain("설치해 줘");
  expect(container.textContent).not.toContain("#undefined");
});

it("says that setup finished without a terminal engine", async () => {
  replies = { "GET /api/onboarding/memory": { connected: true, error: null, first_message: null }, "GET /api/doctor/startup/latest": { artifact: null } };
  const finish = (engine: string | null) => show(
    <OnboardingWizardLayout
      step={5}
      tr={ko}
      isKo
      stepStatusItems={[]}
      setItemRef={() => {}}
      draft={null}
      error=""
      hasExistingSetup={false}
      completion={{ engineSetup: { engine }, onComplete: () => {} }}
    >
      {null}
    </OnboardingWizardLayout>,
  );
  await finish(null);
  expect(container.textContent).toContain("터미널 엔진이 정해지지 않아");
  await finish("hc");
  expect(container.textContent).not.toContain("터미널 엔진이 정해지지 않아");
});

it("ignores the expired first reply even when it arrives after retry", async () => {
  const pending: Array<(text: string) => void> = [];
  const starts: string[] = [];
  const target = { agent_id: "helper", channel_id: "12345" };
  replies = {
    "GET /api/onboarding/status": { completed: true, guild_id: "98765", agents: [target], partial_apply: false },
    "GET /api/doctor/startup/latest": { artifact: null },
    "GET /api/onboarding/memory": { connected: true },
    "POST /api/agents/helper/turn/start": { ok: true, channel_id: target.channel_id },
  };
  const original = fetch;
  vi.stubGlobal("fetch", (url: string, init: RequestInit) => {
    if (url.endsWith("/turn/start")) starts.push(JSON.parse(String(init.body)).origin_id);
    if (!url.includes("/input-result?")) return original(url, init);
    const origin_id = new URL(url, "http://localhost").searchParams.get("origin_id");
    return { ok: true, status: 200, json: () => new Promise((resolve) => {
      pending.push((text) => resolve({ ...target, origin_id, contract: "input-result-v1", ok: true, consumption: "consumed",
        terminal: { outcome: "completed", status: "success", final_answer_text: text } }));
    }) };
  });
  await show(<SetupFollowUp tr={ko} />);
  expect(starts).toHaveLength(0);
  expect(button("시험 전송")).toBeDefined();
  vi.useFakeTimers();
  try {
    await act(async () => { button("시험 전송")!.click(); button("시험 전송")!.click(); });
    expect(starts).toHaveLength(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(120_000); });
    expect(container.textContent).toContain("답변이 제때 오지 않았어요");
    await act(async () => button("다시 전송")!.click());
    expect(new Set(starts).size).toBe(2);
    await act(async () => pending[0]("지난 답변"));
    expect(container.textContent).not.toContain("첫 답변을 받았어요");
    expect(container.textContent).not.toContain("지난 답변");
    await act(async () => pending[1]("이번 답변"));
    expect(container.textContent).toContain("첫 답변을 받았어요");
    expect(container.textContent).toContain("이번 답변");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(121_000);
      root.render(<SetupFollowUp key="reopen" tr={ko} />);
    });
    expect(container.textContent).not.toContain("답변이 제때 오지 않았어요");
    expect(button("시험 전송")).toBeDefined();
    expect(starts).toHaveLength(2);
  } finally {
    vi.useRealTimers();
  }
});

it("checks the current channel after a lost start response and a temporary result outage", async () => {
  const target = { agent_id: "helper", channel_id: "2468" };
  replies = {
    "GET /api/onboarding/status": { completed: true, guild_id: "98765", agents: [target], partial_apply: false,
      completion_state: { guild_id: "98765", stage: "completed", channels: [
        { role_id: "helper", channel_id: "12345", channel_name: "old-channel" },
      ] } },
    "GET /api/doctor/startup/latest": { artifact: null },
    "GET /api/onboarding/memory": { connected: true },
  };
  const original = fetch;
  const starts: { channel_id: string; origin_id: string }[] = [];
  let unavailable = true;
  vi.stubGlobal("fetch", (url: string, init: RequestInit) => {
    if (url.endsWith("/turn/start")) {
      starts.push(JSON.parse(String(init.body)));
      throw new TypeError("Lost connection");
    }
    if (!url.includes("/input-result?")) return original(url, init);
    if (unavailable) {
      unavailable = false;
      return { ok: false, status: 503, json: async () => ({ error: "input_result_unavailable" }) };
    }
    const origin_id = new URL(url, "http://local").searchParams.get("origin_id");
    return { ok: true, status: 200, json: async () => ({ ...target, origin_id, contract: "input-result-v1", ok: true,
      consumption: "consumed", terminal: { outcome: "completed", status: "success", final_answer_text: "복구된 답변" } }) };
  });
  await show(<SetupFollowUp tr={ko} />);
  expect(container.textContent).toContain(target.channel_id);
  expect(container.textContent).not.toContain("old-channel");
  vi.useFakeTimers();
  try {
    await act(async () => button("시험 전송")!.click());
    await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
    expect(container.textContent).toContain("복구된 답변");
    expect(starts).toHaveLength(1);
    expect(starts[0].channel_id).toBe(target.channel_id);
  } finally {
    vi.useRealTimers();
  }
});

it("reports a rejected test send immediately without looking up an unaccepted turn", async () => {
  replies = {
    "GET /api/onboarding/status": { completed: true, guild_id: "98765", partial_apply: false,
      agents: [{ agent_id: "helper", channel_id: "5678" }], bot_restart_required: true },
    "GET /api/doctor/startup/latest": { artifact: null },
    "GET /api/onboarding/memory": { connected: true },
  };
  const original = fetch;
  const lookup = vi.fn();
  vi.stubGlobal("fetch", (url: string, init: RequestInit) => {
    if (url.endsWith("/turn/start")) return new Response("{}", { status: 503 });
    if (url.includes("/input-result?")) {
      lookup();
      return new Response(JSON.stringify({ error: "origin_not_found" }), { status: 404 });
    }
    return original(url, init);
  });
  await show(<SetupFollowUp tr={ko} />);
  await click("시험 전송");
  expect(container.textContent).toContain("답변을 확인하지 못했어요");
  expect(button("다시 전송")).toBeDefined();
  expect(lookup).not.toHaveBeenCalled();
});
