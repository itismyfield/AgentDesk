// @vitest-environment happy-dom

import { onlineManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import DecisionsPage from "./DecisionsPage";
import { decisionFixture } from "./decisionFixtures";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

type Call = { method: string; path: string; body: any };
type Reply = [status: number, body: unknown];

const server = {
  decision: decisionFixture(),
  authenticated: true,
  pairing: { pairing_id: "p-1", display_code: "42", state: "pending", dm_state: "sent" },
  answer: null as null | ((call: Call) => Reply | Promise<Reply>),
  detail: null as null | (() => Reply | Promise<Reply>),
  listFails: false,
  next: null as string | null,
};
let calls: Call[] = [];
let root: Root;
let container: HTMLDivElement;

const refusal = (status: number, reason: string): Reply => [status, { error: reason, code: "policy", context: { reason } }];

function respond(call: Call): Reply | Promise<Reply> {
  const path = call.path.split("?")[0];
  const listed = call.path.includes("status=all") || server.decision.lifecycle === "open" ? [server.decision] : [];
  if (path === "/api/user-session/pairings") return [201, { pairing: server.pairing }];
  if (path.startsWith("/api/user-session/pairings/")) return [200, { pairing: server.pairing }];
  if (path === "/api/user-session") {
    if (call.method === "POST") server.authenticated = true;
    return [200, { authenticated: server.authenticated, user: null, expires_at: null }];
  }
  if (path === "/api/decision-inbox") return server.listFails ? refusal(400, "invalid_query") : [200, { open_count: listed.length, decisions: listed, next_cursor: server.next }];
  if (call.method === "GET" && server.detail) return server.detail();
  if (call.method === "GET") return path.endsWith("/d-1") ? [200, { decision: { ...server.decision, opinions: [] } }] : refusal(404, "decision_not_found");
  if (server.answer) return server.answer(call);
  if (!server.authenticated) return refusal(403, "user_session_required");
  if (path.endsWith("/opinions")) return [201, { recorded: true, event_id: "e-1" }];
  choose(call.body.option_ordinals ?? [call.body.option_ordinal], "dashboard");
  return [201, { recorded: true, lifecycle: server.decision.lifecycle, selection: server.decision.selection }];
}

function choose(ordinals: number[], source: string) {
  const label = ordinals.map((ordinal) => server.decision.options[ordinal - 1].label).join(", ") || null;
  server.decision = {
    ...server.decision, lifecycle: "selecting", selectable: false,
    selection: { ordinals, label, selected_at: "2026-12-22T01:00:00Z", source },
  };
}

beforeEach(() => {
  calls = [];
  Object.assign(server, { decision: decisionFixture(), authenticated: true, answer: null, detail: null, listFails: false, next: null });
  server.pairing = { ...server.pairing, state: "pending", dm_state: "sent" };
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const call = { method: init.method ?? "GET", path, body: init.body ? JSON.parse(String(init.body)) : undefined };
    calls.push(call);
    const [status, body] = await respond(call);
    return new Response(JSON.stringify(body), { status });
  });
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
});

const until = (check: () => void) => vi.waitFor(async () => {
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 5)); });
  check();
}, { timeout: 4_000, interval: 10 });
const text = () => document.body.textContent ?? "";
const button = (name: string) => [...document.querySelectorAll("button")].find((item) => item.textContent?.includes(name))!;
const click = (element: HTMLElement) => act(async () => element.click());
const writes = () => calls.filter((call) => call.method === "POST" && call.path.startsWith("/api/decision-inbox"));

async function open(path = "/decisions") {
  await act(async () => root.render(
    <QueryClientProvider client={new QueryClient()}>
      <MemoryRouter initialEntries={[path]}><DecisionsPage isKo agents={[]} /></MemoryRouter>
    </QueryClientProvider>,
  ));
}

const radios = () => document.querySelectorAll<HTMLInputElement>("input[type=radio]");

async function write(value: string) {
  const field = document.querySelector("textarea")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, value);
    field.dispatchEvent(new Event("input", { bubbles: true }));
  });
  return field;
}

async function openDetail() {
  await open("/decisions?id=d-1");
  await until(() => expect(document.querySelectorAll("input[type=radio]")).toHaveLength(2));
}

it("directs external work to the forum without a dashboard choice or opinion", async () => {
  Object.assign(server.decision, { context: "", selectable: false, not_selectable_reason: "forum_only" });
  await open("/decisions?id=d-1");
  await until(() => expect(document.querySelector('[data-testid="decision-detail"] a')?.getAttribute("href")).toBe("https://discord.com/channels/1/2"));
  expect(text()).toContain("Decision 포럼에서만 선택할 수 있어요");
  expect(radios()).toHaveLength(0);
  expect(document.querySelector("textarea")).toBeNull();
  expect(button("이걸로 정하기")).toBeUndefined();
});

it("opens a decision, sends the picked option and shows the recorded answer", async () => {
  await open();
  await until(() => expect(text()).toContain("링크 미리보기를 끌까요?"));
  await click(button("링크 미리보기를 끌까요?"));
  await until(() => expect(text()).toContain("추천 92%"));
  expect(button("이걸로 정하기").disabled).toBe(true);
  await click(radios()[0]);
  await click(button("이걸로 정하기"));
  await until(() => expect(document.querySelector('[aria-label="고른 답"]')).not.toBeNull());
  expect(writes()).toEqual([{ method: "POST", path: "/api/decision-inbox/d-1/selection", body: { option_ordinal: 1 } }]);
  expect(document.querySelector("input[type=radio]")).toBeNull();
  expect(text()).toContain("기다리는 결정이 없어요");
});

it("connects the device without any input field, then sends the answer that was waiting", async () => {
  server.authenticated = false;
  await openDetail();
  await until(() => expect(calls.some((call) => call.path === "/api/user-session")).toBe(true));
  await click(radios()[1]);
  await click(button("이걸로 정하기"));
  await until(() => expect(document.querySelector('[data-testid="connect-code"]')?.textContent).toBe("42"));
  expect(document.querySelector('[data-testid="connect-device"]')!.querySelector("input, textarea")).toBeNull();
  expect(writes()).toEqual([]);
  server.pairing = { ...server.pairing, state: "approved" };
  await until(() => expect(document.querySelector('[data-testid="connect-device"]')).toBeNull());
  await until(() => expect(document.querySelector('[aria-label="고른 답"]')).not.toBeNull());
  expect(writes().map((call) => call.body)).toEqual([{ option_ordinal: 2 }]);
});

it("offers another try when the owner rejects the device, and sends nothing", async () => {
  server.authenticated = false;
  server.pairing = { ...server.pairing, state: "rejected" };
  await openDetail();
  await until(() => expect(calls.some((call) => call.path === "/api/user-session")).toBe(true));
  await click(radios()[0]);
  await click(button("이걸로 정하기"));
  await until(() => expect(text()).toContain("연결을 거절했어요"));
  server.pairing = { ...server.pairing, state: "pending", display_code: "57" };
  await click(button("다시 연결하기"));
  await until(() => expect(document.querySelector('[data-testid="connect-code"]')?.textContent).toBe("57"));
  expect(writes()).toEqual([]);
});

it("shows the answer that was recorded first when Discord won the race", async () => {
  server.answer = () => {
    choose([2], "discord");
    server.detail = () => refusal(400, "unavailable");
    return [409, { error: "taken", code: "conflict", context: { reason: "already_selected", selection: server.decision.selection } }];
  };
  await openDetail();
  await click(radios()[0]);
  await click(button("이걸로 정하기"));
  await until(() => expect(text()).toContain("다른 곳에서 먼저 골랐어요"));
  await until(() => expect(document.querySelector('[aria-label="고른 답"]')?.closest('[role="listitem"]')?.textContent).toContain("그대로 두기"));
});

it("keeps the same key when a failed opinion is sent again", async () => {
  server.answer = () => refusal(503, "database_unavailable");
  await openDetail();
  const field = await write("가족 채널은 빼 주세요");
  await click(button("의견 보내기"));
  await until(() => expect(text()).toContain("보내지 못했어요"));
  expect(field.value).toBe("가족 채널은 빼 주세요");
  server.answer = null;
  await click(button("의견 보내기"));
  await until(() => expect(text()).toContain("의견을 보냈어요."));
  const [first, second] = writes().map((call) => call.body);
  expect(first.idempotency_key).toMatch(/^[0-9a-f]{32}$/);
  expect(second).toEqual(first);
  expect(field.value).toBe("");
  await write("가족 채널은 빼 주세요");
  await click(button("의견 보내기"));
  await until(() => expect(writes()).toHaveLength(3));
  expect(writes()[2].body.idempotency_key).not.toBe(first.idempotency_key);
});

it("counts the opinion and asks before closing on one that was not sent", async () => {
  await openDetail();
  const field = await write("가족 채널은 빼 주세요");
  expect(text()).toContain("12/1,800");
  const close = document.querySelector<HTMLElement>('[role="dialog"] button[aria-label="Close"]')!;
  await click(close);
  await until(() => expect(text()).toContain("보내지 않은 의견이 있어요."));
  await click(button("계속 편집"));
  expect(field.value).toBe("가족 채널은 빼 주세요");
  await click(close);
  await click(button("버리고 나가기"));
  await until(() => expect(document.querySelector("textarea")).toBeNull());
  expect(writes()).toEqual([]);
});

it("blocks the other kind of answer while one is being sent", async () => {
  let reply!: (value: Reply) => void;
  server.answer = () => new Promise<Reply>((resolve) => { reply = resolve; });
  await openDetail();
  await write("잠깐만요");
  await click(radios()[0]);
  await click(button("이걸로 정하기"));
  await until(() => expect(writes()).toHaveLength(1));
  expect(button("의견 보내기").disabled).toBe(true);
  await click(button("의견 보내기"));
  await act(async () => reply(refusal(503, "database_unavailable")));
  await until(() => expect(text()).toContain("보내지 못했어요"));
  expect(writes()).toHaveLength(1);
});

it("stays locked when the detail is closed and opened again while an answer is being sent", async () => {
  let reply!: (value: Reply) => void;
  server.answer = () => new Promise<Reply>((resolve) => { reply = resolve; });
  await open();
  await until(() => expect(text()).toContain("링크 미리보기를 끌까요?"));
  await click(button("링크 미리보기를 끌까요?"));
  await until(() => expect(radios()).toHaveLength(2));
  await click(radios()[0]);
  await click(button("이걸로 정하기"));
  await until(() => expect(writes()).toHaveLength(1));
  await click(document.querySelector<HTMLButtonElement>('[aria-label="닫기"], [aria-label="Close"]')!);
  await until(() => expect(radios()).toHaveLength(0));
  await click(button("링크 미리보기를 끌까요?"));
  await until(() => expect(radios()).toHaveLength(2));
  expect([...radios()].map((radio) => radio.disabled)).toEqual([true, true]);
  choose([1], "dashboard");
  await act(async () => reply([201, { recorded: true, lifecycle: "selecting", selection: server.decision.selection }]));
  await until(() => expect(document.querySelector('[aria-label="고른 답"]')).not.toBeNull());
  expect(writes()).toHaveLength(1);
});

it("fails at once while offline instead of sending the answer later", async () => {
  await openDetail();
  server.answer = () => { throw new TypeError("offline"); };
  onlineManager.setOnline(false);
  try {
    await click(radios()[0]);
    await click(button("이걸로 정하기"));
    await until(() => expect(text()).toContain("보내지 못했어요"));
  } finally {
    onlineManager.setOnline(true);
  }
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)); });
  expect(writes()).toHaveLength(1);
});

it("keeps the recorded answer when the detail cannot be read again", async () => {
  const stale: Array<(value: Reply) => void> = [];
  await open();
  await until(() => expect(text()).toContain("링크 미리보기를 끌까요?"));
  server.detail = () => new Promise<Reply>((resolve) => { stale.push(resolve); });
  await click(button("링크 미리보기를 끌까요?"));
  await until(() => expect(stale).toHaveLength(1));
  await click(radios()[0]);
  server.detail = () => refusal(400, "unavailable");
  await click(button("이걸로 정하기"));
  await until(() => expect(document.querySelector('[aria-label="고른 답"]')).not.toBeNull());
  await act(async () => stale[0]([200, { decision: decisionFixture({ opinions: [] }) }]));
  await until(() => expect(text()).toContain("최신 내용을 불러오지 못했어요."));
  expect(radios()).toHaveLength(0);
});

it("keeps the page usable when only the list fails, and says when a link is dead", async () => {
  server.listFails = true;
  await open("/decisions?id=gone");
  await until(() => expect(text()).toContain("결정을 불러오지 못했어요."));
  await until(() => expect(text()).toContain("이 결정을 찾지 못했어요."));
});

it.each([
  { press: "이대로 결정", picks: [1, 0], ordinals: [2, 1] },
  { press: "이대로 결정", picks: [0, 1, 0], ordinals: [2] },
  { press: "추천대로", picks: [], ordinals: [2] },
  { press: "모두 제외", picks: [], ordinals: [] },
])("records several options at once: $press $picks", async ({ press, picks, ordinals }) => {
  const [first, second] = server.decision.options;
  server.decision = decisionFixture({ multiple: true, options: [first, { ...second, recommended: true }] });
  const boxes = () => document.querySelectorAll<HTMLInputElement>("input[type=checkbox]");
  await open("/decisions?id=d-1");
  await until(() => expect(boxes()).toHaveLength(2));
  expect(button("이대로 결정").disabled).toBe(true);
  for (const index of picks) await click(boxes()[index]);
  await click(button(press));
  await until(() => expect(boxes()).toHaveLength(0));
  expect(writes().map((call) => call.body)).toEqual([{ option_ordinals: ordinals }]);
  expect(document.querySelectorAll('[aria-label="고른 답"]')).toHaveLength(ordinals.length);
  expect(text().includes("모두 제외했어요")).toBe(ordinals.length === 0);
});

it.each([
  { ordinals: [1], shown: "전부 끄기 ·" },
  { ordinals: [], shown: "모두 제외 ·" },
])("lists settled decisions with what was chosen: $shown", async ({ ordinals, shown }) => {
  choose(ordinals, "discord");
  await open("/decisions?view=past");
  await until(() => expect(text()).toContain(shown));
  expect(button(server.decision.title).textContent!.indexOf("ada")).toBeLessThan(button(server.decision.title).textContent!.indexOf(shown));
});

it("leaves out what test agents asked and still offers the next page", async () => {
  server.decision = decisionFixture({ agent_id: "relay-e2e" });
  await open();
  await until(() => expect(text()).toContain("기다리는 결정이 없어요"));
  choose([1], "discord");
  server.next = "next";
  await act(async () => root.unmount());
  root = createRoot(container);
  await open("/decisions?view=past");
  await until(() => expect(button("더 보기")).toBeDefined());
  expect(text()).not.toMatch(/링크 미리보기를 끌까요|지난 결정이 없어요/);
});

it("shows agent, related project and task before the question on the row and drawer", async () => {
  Object.assign(server.decision, { agent_name: "하늬", project_name: "새뜰", item_title: "표지 교정" });
  await open();
  const heading = "하늬 · 새뜰 / 표지 교정";
  await until(() => expect(button(server.decision.title)?.textContent).toContain(heading));
  expect(button(server.decision.title).textContent!.indexOf(heading)).toBeLessThan(button(server.decision.title).textContent!.indexOf(server.decision.title));
  await click(button(server.decision.title));
  await until(() => expect(document.querySelector('[role="dialog"]')?.textContent).toContain(heading));
  const dialog = document.querySelector('[role="dialog"]')!;
  expect(dialog.textContent!.indexOf(heading)).toBeLessThan(dialog.textContent!.indexOf(server.decision.title));
  expect(dialog.textContent!.split(heading)).toHaveLength(2);
});

it("uses the old agent id when no display fields are supplied", async () => {
  await openDetail();
  await until(() => expect(document.querySelector('[role="dialog"]')?.textContent).toContain("ada"));
  const dialog = document.querySelector('[role="dialog"]')!;
  expect(dialog.textContent!.indexOf("ada")).toBeLessThan(dialog.textContent!.indexOf(server.decision.title));
});
