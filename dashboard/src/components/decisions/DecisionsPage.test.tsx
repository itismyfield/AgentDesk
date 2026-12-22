// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Decision } from "../../api/decisions";
import DecisionsPage from "./DecisionsPage";
import { decisionFixture } from "./decisionFixtures";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

type Call = { method: string; path: string; body: any };
type Reply = [status: number, body: unknown];

const server = {
  decision: decisionFixture(),
  authenticated: true,
  pairing: { pairing_id: "p-1", display_code: "42", state: "pending", dm_state: "sent" },
  answer: null as null | ((call: Call) => Reply),
  listFails: false,
};
let calls: Call[] = [];
let root: Root;
let container: HTMLDivElement;

const refusal = (status: number, reason: string): Reply => [status, { error: reason, code: "policy", context: { reason } }];

function respond(call: Call): Reply {
  const path = call.path.split("?")[0];
  const listed = call.path.includes("status=all") || server.decision.lifecycle === "open" ? [server.decision] : [];
  if (path === "/api/user-session/pairings") return [201, { pairing: server.pairing }];
  if (path.startsWith("/api/user-session/pairings/")) return [200, { pairing: server.pairing }];
  if (path === "/api/user-session") {
    if (call.method === "POST") server.authenticated = true;
    return [200, { authenticated: server.authenticated, user: null, expires_at: null }];
  }
  if (path === "/api/decision-inbox") return server.listFails ? refusal(400, "invalid_query") : [200, { open_count: listed.length, decisions: listed, next_cursor: null }];
  if (call.method === "GET") return path.endsWith("/d-1") ? [200, { decision: { ...server.decision, opinions: [] } }] : refusal(404, "decision_not_found");
  if (server.answer) return server.answer(call);
  if (!server.authenticated) return refusal(403, "user_session_required");
  if (path.endsWith("/selection")) choose(call.body.option_ordinal, "dashboard");
  return [201, { recorded: true }];
}

function choose(ordinal: number, source: string) {
  const label = server.decision.options[ordinal - 1].label;
  server.decision = decisionFixture({
    lifecycle: "selecting", selectable: false,
    selection: { ordinal, label, selected_at: "2026-12-22T01:00:00Z", source },
  } satisfies Partial<Decision>);
}

beforeEach(() => {
  calls = [];
  Object.assign(server, { decision: decisionFixture(), authenticated: true, answer: null, listFails: false });
  server.pairing = { ...server.pairing, state: "pending", dm_state: "sent" };
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const call = { method: init.method ?? "GET", path, body: init.body ? JSON.parse(String(init.body)) : undefined };
    calls.push(call);
    const [status, body] = respond(call);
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

async function openDetail() {
  await open("/decisions?id=d-1");
  await until(() => expect(document.querySelectorAll("input[type=radio]")).toHaveLength(2));
}

it("opens a decision, sends the picked option and shows the recorded answer", async () => {
  await open();
  await until(() => expect(text()).toContain("링크 미리보기를 끌까요?"));
  await click(button("링크 미리보기를 끌까요?"));
  await until(() => expect(text()).toContain("추천 92%"));
  expect(button("이걸로 정하기").disabled).toBe(true);
  await click(document.querySelectorAll<HTMLInputElement>("input[type=radio]")[0]);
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
  await click(document.querySelectorAll<HTMLInputElement>("input[type=radio]")[1]);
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
  await click(document.querySelectorAll<HTMLInputElement>("input[type=radio]")[0]);
  await click(button("이걸로 정하기"));
  await until(() => expect(text()).toContain("연결을 거절했어요"));
  server.pairing = { ...server.pairing, state: "pending", display_code: "57" };
  await click(button("다시 연결하기"));
  await until(() => expect(document.querySelector('[data-testid="connect-code"]')?.textContent).toBe("57"));
  expect(writes()).toEqual([]);
});

it("shows the answer that was recorded first when Discord won the race", async () => {
  server.answer = () => { choose(2, "discord"); return refusal(409, "already_selected"); };
  await openDetail();
  await click(document.querySelectorAll<HTMLInputElement>("input[type=radio]")[0]);
  await click(button("이걸로 정하기"));
  await until(() => expect(text()).toContain("다른 곳에서 먼저 골랐어요"));
  await until(() => expect(document.querySelector('[aria-label="고른 답"]')?.closest('[role="listitem"]')?.textContent).toContain("그대로 두기"));
});

it("keeps the same key when a failed opinion is sent again", async () => {
  server.answer = () => refusal(503, "database_unavailable");
  await openDetail();
  const field = document.querySelector("textarea")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, "가족 채널은 빼 주세요");
    field.dispatchEvent(new Event("input", { bubbles: true }));
  });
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
});

it("keeps the page usable when only the list fails, and says when a link is dead", async () => {
  server.listFails = true;
  await open("/decisions?id=gone");
  await until(() => expect(text()).toContain("결정을 불러오지 못했어요."));
  await until(() => expect(text()).toContain("이 결정을 찾지 못했어요."));
});

it("lists settled decisions with what was chosen", async () => {
  choose(1, "discord");
  await open("/decisions?view=past");
  await until(() => expect(text()).toContain("전부 끄기 · ada"));
});
