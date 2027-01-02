// @vitest-environment happy-dom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ConversationPage, ConversationTurn } from "../../api/agentActivity";
import type { Agent, DispatchedSession } from "../../types";

const mocks = vi.hoisted(() => ({
  page: vi.fn(),
  live: vi.fn(),
  search: vi.fn(),
  sessions: { current: undefined as { live: DispatchedSession[] } | undefined },
}));
vi.mock("../../api/agentActivity", async (original) => ({
  ...(await original<object>()),
  getAgentConversation: mocks.page,
  getLiveConversation: mocks.live,
  searchConversations: mocks.search,
}));
vi.mock("./useAgentDetailData", async (original) => ({
  ...(await original<object>()),
  useDiscordChannels: () => ({ "1585000000000000001": { id: "1585000000000000001", name: "아침 브리핑" } }),
}));

import AgentConversation from "./AgentConversation";
import { withNewest, workingSessions, type ConversationSpot } from "./agentConversationModel";

const ko = (text: string) => text;
const agent = { id: "ada", name: "Ada", name_ko: "아다" } as Agent;
const MAIN = { channel_id: "100000000000000001", name: "ada-cc", last_at: "2026-12-23T02:00:00Z" };
const THREAD = { channel_id: "1585000000000000001", name: "ada-ag-t1585000000000000001", last_at: "2026-12-22T02:00:00Z" };
const NOON = Date.parse("2026-12-23T03:00:00Z");

const turn = (id: number, over: Partial<ConversationTurn> = {}) => ({
  id, turn_id: `t${id}`, channel_id: MAIN.channel_id, user_message: `질문 ${id}`, assistant_message: `답 ${id}`,
  events: [], event_summary: { tools: 0, errors: 0, thinking: 0 }, duration_ms: 1_000,
  created_at: new Date(NOON + id * 60_000).toISOString(), ...over,
}) as unknown as ConversationTurn;
const span = (from: number, to: number) => Array.from({ length: from - to + 1 }, (_, index) => turn(from - index));
const page = (transcripts: ConversationTurn[], next_before: string | null = null): ConversationPage => ({ transcripts, next_before, channels: [MAIN, THREAD] });
const session = (over: Partial<DispatchedSession> = {}) => ({
  id: "s1", session_key: "claude/x/mac:AgentDesk-claude-ada-cc", status: "idle", status_raw: "idle", last_seen_at: NOON, session_info: "이전 요청", ...over,
}) as DispatchedSession;

let root: Root;
let client: QueryClient;
let container: HTMLDivElement;
let intersect: Array<() => void>;

function Conversation({ isKo }: { isKo: boolean }) {
  const [spot, setSpot] = useState<ConversationSpot | null>(null);
  return <AgentConversation agent={agent} sessions={mocks.sessions.current?.live ?? null} spot={spot} onSpot={setSpot} locale={isKo ? "ko" : "en"} isKo={isKo} tr={isKo ? ko : (_, en) => en} />;
}
const render = (isKo = true) => act(async () => {
  root.render(<QueryClientProvider client={client}><Conversation isKo={isKo} /></QueryClientProvider>);
});
const settle = (ms = 0) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const requests = () => container.querySelectorAll("[data-turn]").length;
const order = () => [...container.querySelectorAll<HTMLElement>("[data-turn]")].map((row) => Number(row.dataset.turn?.slice(1)));
const log = () => container.querySelector<HTMLElement>('[data-testid="agent-conversation-log"]')!;
const button = (text: RegExp) => [...container.querySelectorAll("button")].find((node) => text.test(node.textContent ?? ""));

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers({ now: NOON, toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"] });
  intersect = [];
  vi.stubGlobal("IntersectionObserver", class {
    run: () => void;
    constructor(callback: (entries: Array<{ isIntersecting: boolean }>) => void) { this.run = () => callback([{ isIntersecting: true }]); }
    observe() { intersect.push(this.run); }
    disconnect() { intersect = intersect.filter((run) => run !== this.run); }
  });
  mocks.live.mockReset().mockResolvedValue({ turns: [], sources: { session_node: { status: "unavailable" } } });
  mocks.sessions.current = { live: [session()] };
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  client.clear();
  document.body.replaceChildren();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  mocks.page.mockReset();
});

const notifyTurn = (running = false, agent_id = "ada") => act(async () => {
  window.dispatchEvent(new CustomEvent("pcd-ws-event", { detail: {
    type: "dashboard_changed", payload: { topic: "turn", id: "t13", hint: { agent_id, channel_id: MAIN.channel_id, running } },
  } }));
  await vi.advanceTimersByTimeAsync(1);
});

const reachTop = () => act(async () => { intersect.forEach((run) => run()); await vi.advanceTimersByTimeAsync(0); });
const asked = () => mocks.page.mock.calls.map(([, query]) => query);

describe("AgentConversation", () => {
  it("drops late results, tells unfinished from empty, and opens the found turn in place", async () => {
    const hit = (word: string) => ({
      agent_id: "ada", agent_name: "Ada", channel_id: null, turn_id: "t3", created_at: new Date(NOON).toISOString(),
      sentence: `내일 ${word}했어요`, match_start: 3, match_length: 2, open_before: "at-3", discord_url: "https://discord.com/channels/1/2/3",
    });
    let recover: (page: unknown) => void = () => {};
    mocks.search.mockRejectedValueOnce(new Error("offline")).mockImplementationOnce(() => new Promise((resolve) => { recover = resolve; }));
    let answerLate: (page: unknown) => void = () => {};
    mocks.search.mockImplementation(({ word, before }: { word: string; before: string | null }) => {
      if (word === "약속") return new Promise((resolve) => { answerLate = resolve; });
      const searched_to = "2026-12-01T00:00:00Z";
      return Promise.resolve(before ? { results: [hit("예약")], next_before: null, searched_to } : { results: [], next_before: "next", searched_to });
    });
    mocks.page.mockImplementation((_agent: string, { before }: { before: string | null }) =>
      Promise.resolve(before === "at-3" ? page(span(3, 1)) : page(span(9, 5))));
    await render();
    await settle();
    const field = container.querySelector<HTMLInputElement>('input[type="search"]')!;
    const type = (value: string) => act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, value);
      field.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await type("예");
    await settle(300);
    expect(mocks.search).not.toHaveBeenCalled();
    await type("실패");
    await settle(300);
    await settle();
    expect(container.textContent).toContain("대화를 찾지 못했어요");
    await act(async () => button(/다시 시도/)!.click());
    await settle();
    expect(container.textContent).not.toContain("대화를 찾지 못했어요");
    expect(container.querySelector('[aria-label="대화를 찾는 중이에요."]')).not.toBeNull();
    await act(async () => recover({ results: [], next_before: null, searched_to: "2026-12-01T00:00:00Z" }));
    await type("약속");
    await settle(300);
    await type("예약");
    await settle(300);
    await act(async () => answerLate({ results: [hit("약속")], next_before: null, searched_to: "2026-12-01T00:00:00Z" }));
    await settle();
    expect(container.textContent).not.toContain("약속했어요");
    expect(container.textContent).not.toContain("맞는 낱말이 없어요");
    await act(async () => button(/더 찾기/)!.click());
    await settle();
    expect(container.querySelector('a[href="https://discord.com/channels/1/2/3"]')).not.toBeNull();
    await act(async () => button(/예약했어요/)!.click());
    await settle();
    expect(order()).toEqual([1, 2, 3]);
    const found = container.querySelector<HTMLElement>('[data-turn="t3"]');
    expect(document.activeElement).toBe(found);
    expect(found?.tabIndex).toBe(-1);
    await act(async () => button(/최신으로/)!.click());
    await settle();
    expect(order().at(-1)).toBe(9);
    expect(document.activeElement).toBe(container.querySelector('[data-turn="t9"]'));

    mocks.search.mockRejectedValueOnce(new Error("offline"));
    await type("실패");
    await settle(300);
    await settle();
    expect(container.textContent).toContain("대화를 찾지 못했어요");
    const tries = mocks.search.mock.calls.length;
    await act(async () => button(/다시 시도/)!.click());
    await settle();
    expect(mocks.search.mock.calls.slice(tries).map(([asked]) => [asked.word, asked.before])).toEqual([["실패", null]]);
  });

  it("opens with ten turns, then adds five older turns at a time until the start", async () => {
    mocks.page.mockResolvedValueOnce(page(span(23, 14), "c1")).mockResolvedValueOnce(page(span(13, 9), "c2")).mockResolvedValueOnce(page(span(8, 7)));
    await render();
    await settle();
    expect(order()).toEqual([14, 15, 16, 17, 18, 19, 20, 21, 22, 23]);

    await reachTop();
    await reachTop();
    expect(asked()).toEqual([
      { limit: 10, channelId: null, before: null },
      { limit: 5, channelId: null, before: "c1" },
      { limit: 5, channelId: null, before: "c2" },
    ]);
    expect(order()).toEqual(Array.from({ length: 17 }, (_, index) => index + 7));
    expect(container.textContent).toContain("여기가 처음이에요");
    expect(intersect).toHaveLength(0);
  });

  it.each(["claude", "codex", "antigravity"])("keeps a person's %s turn and an unmarked one as bubbles, and folds the rest into a line that opens", async (provider) => {
    const asked = (id: number, over: Partial<ConversationTurn> = {}) => turn(id, { provider, user_message: `지시문 ${id}`, ...over });
    const turns = [
      asked(1, { origin: "human" }),
      asked(2),
      asked(3, { origin: "routine", routine_name: "아침 점검" }),
      asked(4, { origin: "routine" }),
      asked(5, { origin: "agent", channel_id: THREAD.channel_id }),
      asked(6, { origin: "decision" }),
    ];
    mocks.page.mockResolvedValue(page([...turns].reverse()));
    await render();
    await settle();
    const row = (id: number) => container.querySelector<HTMLElement>(`[data-turn="t${id}"]`)!;
    for (const id of [1, 2]) {
      expect(row(id).textContent).toContain(`지시문 ${id}`);
      expect(row(id).querySelector("button")).toBeNull();
    }
    const labels = { 3: "예약 · 아침 점검", 4: "예약", 5: "다른 에이전트", 6: "결정 답" };
    for (const [key, label] of Object.entries(labels)) {
      const id = Number(key);
      const line = row(id).querySelector("button")!;
      expect(line.querySelector("span")!.textContent).toBe(label);
      expect(line.type).toBe("button");
      expect(line.tabIndex).toBe(0);
      expect(line.getAttribute("aria-expanded")).toBe("false");
      expect(row(id).textContent).not.toContain(`지시문 ${id}`);
      await act(async () => { line.click(); });
      expect(line.getAttribute("aria-expanded")).toBe("true");
      expect(container.querySelector(`[id="${line.getAttribute("aria-controls")}"]`)!.textContent).toContain(`지시문 ${id}`);
      await act(async () => { line.click(); });
      expect(row(id).textContent).not.toContain(`지시문 ${id}`);
    }
  });

  it("names where a turn started in English and keeps an opened line open once the turn is saved", async () => {
    const routine = turn(13, { user_message: "check the disks", origin: "routine", routine_name: "Morning check" });
    mocks.page.mockResolvedValueOnce(page([])).mockResolvedValue(page([routine, turn(12, { origin: "agent" }), turn(11, { origin: "decision" })]));
    mocks.live.mockResolvedValueOnce({
      sources: { session_node: { status: "ok" } },
      turns: [{ ...routine, id: 0, status: "running", revision: 3, partial: false }],
    });
    await render(false);
    await settle();
    await act(async () => { button(/^Scheduled · Morning check/)!.click(); });
    expect(log().textContent).toContain("check the disks");
    await notifyTurn();
    await settle();
    expect(order()).toEqual([11, 12, 13]);
    expect(log().textContent).toContain("check the disks");
    expect(button(/^Another agent/)).toBeTruthy();
    expect(button(/^Decision answer/)).toBeTruthy();
  });

  it("keeps the turn being read in place when older turns arrive above it", async () => {
    vi.spyOn(HTMLElement.prototype, "offsetTop", "get").mockImplementation(function (this: HTMLElement) {
      return [...container.querySelectorAll("[data-turn]")].indexOf(this) * 100;
    });
    vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockImplementation(() => requests() * 100);
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(300);
    mocks.page.mockResolvedValueOnce(page(span(23, 14), "c1")).mockResolvedValueOnce(page(span(13, 9)));
    await render();
    await settle();
    expect(log().scrollTop).toBe(1_000);

    log().scrollTop = 40;
    act(() => { log().dispatchEvent(new Event("scroll")); });
    await reachTop();
    expect(requests()).toBe(15);
    expect(log().scrollTop).toBe(540);
  });

  it("reads new turns only on save, and counts them for a reader further up", async () => {
    vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(2_000);
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(300);
    mocks.page.mockResolvedValue(page(span(12, 3)));
    await render();
    await settle(60_000);
    expect(mocks.page).toHaveBeenCalledTimes(1);
    mocks.page.mockReset().mockResolvedValueOnce(page(span(12, 3))).mockResolvedValue(page(span(14, 5)));

    log().scrollTop = 0;
    act(() => { log().dispatchEvent(new Event("scroll")); });
    expect(button(/최신으로/)).toBeTruthy();

    mocks.sessions.current = { live: [session({ status_raw: "turn_active", session_info: "새 요청" })] };
    await render();
    expect(container.textContent).toContain("작업 중");
    expect(container.textContent).not.toContain("새 요청");
    mocks.sessions.current = { live: [session({ last_seen_at: NOON + 1 })] };
    await render();
    await notifyTurn();
    await settle(1);
    expect(order().at(-1)).toBe(12);
    await notifyTurn();
    await settle(1);
    expect(asked()).toEqual([{ limit: 10, channelId: null, before: null }, { limit: 10, channelId: null, before: null }]);
    await settle(60_000);
    expect(mocks.page).toHaveBeenCalledTimes(2);
    expect(order()).toEqual([3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]);
    expect(button(/새 대화 2개/)).toBeTruthy();
    expect(container.textContent).not.toContain("작업 중");
  });

  it("starts over from the newest turns when more turns passed than one read covers", async () => {
    mocks.page.mockResolvedValueOnce(page(span(12, 3), "old")).mockResolvedValueOnce(page(span(40, 31), "new")).mockResolvedValueOnce(page(span(30, 26)));
    await render();
    await settle();
    mocks.sessions.current = { live: [session({ last_seen_at: NOON + 1 })] };
    await render();
    await notifyTurn();
    await settle(1);
    expect(order()).toEqual([31, 32, 33, 34, 35, 36, 37, 38, 39, 40]);
    await reachTop();
    expect(asked()[2]).toEqual({ limit: 5, channelId: null, before: "new" });
    expect(order()).toEqual(Array.from({ length: 15 }, (_, index) => index + 26));
  });

  it("puts the day line outside the turns, so adding older turns of that day does not move the first one's text", async () => {
    mocks.page.mockResolvedValueOnce(page(span(12, 3), "c1")).mockResolvedValueOnce(page(span(2, 1)));
    await render();
    await settle();
    const separators = () => [...container.querySelectorAll('[role="separator"]')];
    expect(separators().map((node) => node.closest("[data-turn]"))).toEqual([null]);
    await reachTop();
    expect(separators()).toHaveLength(1);
    expect(separators()[0].getAttribute("aria-label")).toBe(separators()[0].textContent);
    expect(separators()[0].nextElementSibling?.getAttribute("data-turn")).toBe("t1");
  });

  it("still follows new turns and offers a retry when older turns fail to load", async () => {
    mocks.page.mockResolvedValueOnce(page(span(12, 3), "c1")).mockRejectedValueOnce(new Error("down"))
      .mockResolvedValueOnce(page(span(13, 4), "later")).mockResolvedValueOnce(page(span(2, 1)));
    await render();
    await settle();
    await reachTop();
    expect(container.textContent).toContain("이전 대화를 불러오지 못했어요");
    expect(requests()).toBe(10);
    expect(intersect).toHaveLength(0);

    mocks.sessions.current = { live: [session({ last_seen_at: NOON + 1 })] };
    await render();
    await notifyTurn();
    await settle(1);
    expect(order().at(-1)).toBe(13);

    await act(async () => { button(/다시 시도/)!.click(); await vi.advanceTimersByTimeAsync(1); });
    expect(order()).toEqual(Array.from({ length: 13 }, (_, index) => index + 1));
  });
});

describe("following the agent's sessions", () => {
  it("shows a first conversation that is still running", async () => {
    mocks.page.mockResolvedValue(page([]));
    await render();
    await settle();
    expect(container.textContent).toContain("끝난 대화가 없어요");
    mocks.sessions.current = { live: [session({ status_raw: "turn_active", session_info: "첫 요청" })] };
    await render();
    expect(container.textContent).toContain("작업 중");
    expect(container.textContent).not.toContain("첫 요청");
  });

  it("shows a turn that ended before the agent's sessions were first read", async () => {
    mocks.sessions.current = undefined;
    mocks.page.mockResolvedValueOnce(page(span(12, 3))).mockResolvedValue(page(span(13, 4)));
    await render();
    await settle(30_000);
    expect(order().at(-1)).toBe(12);
    mocks.sessions.current = { live: [session()] };
    await render();
    await notifyTurn();
    await settle(1);
    expect(order().at(-1)).toBe(13);
  });

  it("counts one tool without a plural in English (#13079)", async () => {
    const used = (id: number, tools: number) => turn(id, { event_summary: { tools, errors: 0, thinking: 0 } });
    mocks.page.mockResolvedValue(page([used(2, 2), used(1, 1)]));
    await render(false);
    await settle();
    expect(button(/^1 tool ·/)).toBeTruthy();
    expect(button(/^2 tools ·/)).toBeTruthy();
  });

  it("appends tool deltas, replaces snapshots and swaps in the saved answer by turn id", async () => {
    const tool = { kind: "tool_use", tool_name: "Read", content: "", is_error: false };
    const live = (revision: number, partial: boolean) => ({
      sources: { session_node: { status: "ok" } },
      turns: [{ ...turn(13), id: 0, status: "running", revision, partial, events: [tool], assistant_message: `진행 ${revision}` }],
    });
    mocks.live.mockResolvedValueOnce(live(7, false)).mockResolvedValueOnce(live(8, true)).mockResolvedValueOnce(live(9, false));
    mocks.page.mockResolvedValueOnce(page([])).mockResolvedValue(page([turn(13)]));
    await render();
    await settle();
    expect(log().textContent).toContain("진행 7");
    expect(button(/도구 1개/)).toBeTruthy();
    await notifyTurn(true, "other");
    await settle(60_000);
    expect(mocks.live).toHaveBeenCalledTimes(1);
    await notifyTurn(true);
    expect(mocks.live).toHaveBeenLastCalledWith("ada", MAIN.channel_id, 7, expect.anything());
    expect(log().textContent).toContain("진행 8");
    expect(button(/도구 2개/)).toBeTruthy();
    await notifyTurn(true);
    expect(button(/도구 1개/)).toBeTruthy();
    expect(mocks.page).toHaveBeenCalledTimes(1);
    await notifyTurn();
    await settle();
    expect(order()).toEqual([13]);
    expect(log().textContent).toContain("답 13");
    expect(log().textContent).not.toContain("작업 중");
  });

  it("keeps concurrent channels ordered and shows working for an unavailable channel", async () => {
    const first = { ...turn(13), id: 0, status: "running", revision: 7, partial: false };
    const second = { ...first, turn_id: "t14", channel_id: THREAD.channel_id, created_at: turn(14).created_at };
    const sources = { session_node: { status: "ok" } };
    mocks.page.mockResolvedValue(page([]));
    mocks.sessions.current = { live: [session({ status_raw: "turn_active" })] };
    mocks.live.mockResolvedValueOnce({ sources, turns: [first, second] })
      .mockResolvedValueOnce({ sources, turns: [{ ...first, revision: 8, partial: true }] });
    await render();
    await settle();
    await notifyTurn(true);
    expect(order()).toEqual([13, 14]);
    await notifyTurn(true);
    expect(order()).toEqual([14]);
    expect(log().querySelector('ul[aria-label="작업 중"]')).toBeTruthy();
  });

  it("keeps the live bubble mounted until the saved page arrives", async () => {
    let resolve!: (page: ConversationPage) => void;
    const saved = new Promise<ConversationPage>((done) => { resolve = done; });
    mocks.page.mockResolvedValueOnce(page([])).mockReturnValueOnce(saved);
    mocks.live.mockResolvedValueOnce({
      sources: { session_node: { status: "ok" } },
      turns: [{ ...turn(13), id: 0, status: "running", revision: 3, partial: false }],
    });
    await render();
    await settle();
    const row = log().querySelector("[data-turn]");
    await notifyTurn();
    expect(log().querySelector("[data-turn]")).toBe(row);
    resolve(page([turn(13, { assistant_message: "저장된 답변" })]));
    await settle();
    expect(log().querySelector("[data-turn]")).toBe(row);
    expect(log().textContent).toContain("저장된 답변");
  });

  it("keeps every turn it has shown as new ones arrive one by one", () => {
    let talk = withNewest(null, page(span(10, 1), "c"));
    for (let last = 11; last <= 25; last += 1) talk = withNewest(talk, page(span(last, last - 9), "later"));
    expect(talk.turns.map((entry) => entry.id)).toEqual(Array.from({ length: 25 }, (_, index) => index + 1));
    expect(talk.before).toBe("c");
  });
});

describe("workingSessions", () => {
  const main = session({ status_raw: "turn_active" });
  const thread = session({ id: "s2", session_key: "antigravity/x/mac:AgentDesk-antigravity-ada-ag-t1585000000000000001", thread_channel_id: THREAD.channel_id, status_raw: "turn_active" });

  it("matches a session to its channel or thread, and leaves out one silent for six hours", () => {
    const all = [main, thread, session({ id: "s3" })];
    expect(workingSessions(all, null, NOON).map((s) => s.id)).toEqual(["s1", "s2"]);
    expect(workingSessions(all, MAIN, NOON).map((s) => s.id)).toEqual(["s1"]);
    expect(workingSessions(all, THREAD, NOON).map((s) => s.id)).toEqual(["s2"]);
    expect(workingSessions(all, null, NOON + 6 * 3_600_000)).toEqual([]);
  });

  it("counts a session the server sees working now, whatever was recorded last", () => {
    const resumed = session({ status: "turn_active", status_raw: "idle" });
    expect(workingSessions([resumed], MAIN, NOON + 6 * 3_600_000)).toEqual([resumed]);
  });
});
