// @vitest-environment happy-dom

import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { request } from "../../api/httpClient";
import { monitorView, type HomeTurn } from "./homeModel";
import type { Agent } from "../../types";
import { AgentTurnsProvider, TURN_TOPICS, cleanupStaleIdleSession, loadHomeMemento, useAgentTurns, useLiveRead, type Loaded } from "./useHomeData";

vi.mock("../../api/httpClient", () => ({ ApiRequestError: class extends Error {}, request: vi.fn(async () => ({ status: "working" })) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

describe("home data", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.mocked(request).mockReset().mockImplementation(async () => ({ status: "working" }));
  });

  let latest = new Map<string, HomeTurn>();
  const Probe = ({ ids }: { ids: string[] }) => { latest = useAgentTurns(ids); return null; };
  const emit = (topic: string, id: string, hint: unknown = null) => window.dispatchEvent(new CustomEvent("pcd-ws-event", {
    detail: { type: "dashboard_changed", payload: { topic, id, project_id: null, op: "updated", revision: null, hint } },
  }));
  const reads = () => vi.mocked(request).mock.calls.map(([path]) => String(path).split("/")[3]);

  it("reads only the agent that just started working and drops one that stopped", async () => {
    const root = createRoot(document.createElement("div"));
    await act(async () => root.render(<Probe ids={["a", "b"]} />));
    expect(reads()).toEqual(["a", "b"]);
    vi.mocked(request).mockClear();
    await act(async () => root.render(<Probe ids={["a", "b", "c"]} />));
    expect(reads()).toEqual(["c"]);
    await act(async () => root.render(<Probe ids={["a"]} />));
    expect([...latest.keys()]).toEqual(["a"]);
    await act(async () => root.unmount());
  });

  it("rereads a working agent when an event names it, at most twice a minute, and nobody else", async () => {
    vi.useFakeTimers();
    vi.mocked(request).mockClear().mockImplementation(async () => ({ status: "working", session_key: "s-a" }));
    const root = createRoot(document.createElement("div"));
    await act(async () => root.render(<Probe ids={["a", "b"]} />));
    vi.mocked(request).mockClear();
    await act(async () => { vi.advanceTimersByTime(120_000); });
    expect(reads()).toEqual([]);
    for (let second = 0; second < 60; second += 1) {
      await act(async () => {
        emit("turn", "turn-1", { agent_id: "a", channel_id: "1", running: true });
        vi.advanceTimersByTime(1_000);
      });
    }
    expect(reads()).toEqual(["a", "a"]);
    vi.mocked(request).mockClear();
    const tool = { name: "Bash", started_at: "2027-01-02T00:00:05Z" };
    await act(async () => {
      emit("turn", "turn-1", { agent_id: "a", channel_id: "1", running: true, session_key: "s-a", tool });
      emit("turn", "turn-2", { agent_id: "a", channel_id: "2", running: true, session_key: "s-thread", tool: { name: null, started_at: null } });
      vi.advanceTimersByTime(60_000);
    });
    expect(latest.get("a")).toMatchObject({ status: "working", live_tool: tool });
    const a = { id: "a", name: "a", status: "working" } as Agent;
    const view = monitorView({ ...latest.get("a")!, started_at: null, updated_at: null, provider: "claude", current_tool_line: null },
      { agent: a, state: "working", seenAt: null }, (ko) => ko, Date.parse("2027-01-02T00:00:09Z"));
    expect(view).toMatchObject({ label: "명령 실행 중", started: Date.parse(tool.started_at) });
    expect(reads()).toEqual([]);
    await act(async () => root.unmount());
  });

  it("keeps a tool that starts while the reads are pending, and follows the session still working", async () => {
    const answers: Array<(turn: unknown) => void> = [];
    vi.mocked(request).mockImplementation(() => new Promise((resolve) => answers.push(resolve)));
    const root = createRoot(document.createElement("div"));
    await act(async () => root.render(<Probe ids={["a", "b"]} />));
    await act(async () => answers[0]({ status: "working", session_key: "s-a" }));
    const tool = { name: "Bash", started_at: "2027-01-02T00:00:05Z" };
    const hint = { agent_id: "a", channel_id: "1", running: true, session_key: "s-a" };
    await act(async () => emit("turn", "turn-1", { ...hint, tool }));
    await act(async () => answers[1]({ status: "idle", session_key: "s-b" }));
    expect(latest.get("a")?.live_tool).toEqual(tool);
    expect(latest.get("b")?.live_tool).toBeUndefined();
    await act(async () => emit("turn", "turn-3", { agent_id: "b", channel_id: "3", running: true, session_key: "s-b", tool }));
    expect(latest.get("b")).toMatchObject({ status: "working", live_tool: tool });
    const read = { name: "Read", started_at: "2027-01-02T00:00:07Z" };
    await act(async () => emit("turn", "turn-2", { ...hint, channel_id: "2", session_key: "s-thread", tool: read }));
    expect(latest.get("a")?.live_tool).toEqual(tool);
    await act(async () => emit("agent", "a", { working: true, session: { key: "s-a", active: false } }));
    expect(latest.get("a")?.live_tool).toEqual(read);
    await act(async () => emit("turn", "turn-2", { agent_id: "a", channel_id: "2", running: false }));
    expect(latest.get("a")?.live_tool).toBeUndefined();
    await act(async () => root.unmount());
  });

  it.each([["A", ["A"], "B"], ["B", ["A", "B"], "A"]])("when %s ends after rereads of %j, shows %s until the agent rests", async (ended, reads, left) => {
    vi.useFakeTimers();
    vi.mocked(request).mockClear().mockImplementation(async () => ({ status: "working", session_key: "A" }));
    const root = createRoot(document.createElement("div"));
    try {
      await act(async () => root.render(<Probe ids={["a"]} />));
      const tool = { name: "Bash", started_at: "2027-01-02T00:00:05Z" };
      await act(async () => {
        emit("agent", "a", { working: true, session: { key: "B", active: true } });
        emit("turn", "tb", { agent_id: "a", channel_id: "2", session_key: "B", running: true, tool });
        emit("turn", "ta", { agent_id: "a", channel_id: "1", session_key: "A", running: true, tool });
      });
      for (const session_key of reads) {
        vi.mocked(request).mockImplementation(async () => ({ status: "working", session_key }));
        await act(async () => emit("agent", "a", { working: true }));
        await act(async () => { vi.advanceTimersByTime(30_000); });
      }
      expect(request).toHaveBeenCalledTimes(1 + reads.length);
      await act(async () => emit("agent", "a", { working: true, session: { key: ended, active: false } }));
      expect(latest.get("a")).toMatchObject({ status: "working", session_key: left, live_tool: tool });
      vi.mocked(request).mockImplementation(async () => ({ status: "idle", session_key: "A" }));
      await act(async () => { vi.advanceTimersByTime(30_000); });
      expect(latest.get("a")).toMatchObject({ status: "idle", live_tool: undefined });
    } finally {
      await act(async () => root.unmount());
      vi.useRealTimers();
    }
  });

  it("keeps the newer turn when an older read of the same agent answers last", async () => {
    const answers: Array<(turn: unknown) => void> = [];
    vi.mocked(request).mockImplementation(() => new Promise((resolve) => answers.push(resolve)));
    const root = createRoot(document.createElement("div"));
    for (const ids of [["a", "b"], ["a"], ["a", "b"]]) await act(async () => root.render(<Probe ids={ids} />));
    await act(async () => answers[2]({ status: "new" }));
    await act(async () => { answers[0]({ status: "a" }); answers[1]({ status: "old" }); });
    expect(latest.get("b")).toMatchObject({ status: "new" });
    await act(async () => root.unmount());
  });

  it("reads again only after a live change or a lost socket, and keeps the newer answer when an older read fails later", async () => {
    vi.useFakeTimers();
    const answers: Array<(value: string) => void> = [];
    const rejects: Array<(error: Error) => void> = [];
    const load = vi.fn(() => new Promise<string>((resolve, reject) => { answers.push(resolve); rejects.push(reject); }));
    let read: Loaded<string> = { data: null, failed: false, at: null };
    const Reader = ({ enabled }: { enabled: boolean }) => { read = useLiveRead(load, TURN_TOPICS, enabled); return null; };
    const root = createRoot(document.createElement("div"));
    await act(async () => root.render(<Reader enabled={false} />));
    expect(load).not.toHaveBeenCalled();
    await act(async () => root.render(<Reader enabled />));
    await act(async () => { emit("calendar", "c-1"); vi.advanceTimersByTime(10 * 60_000); });
    expect(load).toHaveBeenCalledTimes(1);
    await act(async () => { emit("turn", "t-1"); emit("turn", "t-1"); vi.advanceTimersByTime(1); });
    expect(load).toHaveBeenCalledTimes(2);
    await act(async () => answers[1]("new"));
    await act(async () => rejects[0](new Error("stale")));
    expect(read).toMatchObject({ data: "new", failed: false });
    await act(async () => { window.dispatchEvent(new Event("pcd-ws-reconnected")); vi.advanceTimersByTime(1); });
    expect(load).toHaveBeenCalledTimes(3);
    await act(async () => root.unmount());
  });

  it("counts the read of a restarted agent toward the gap before the next one", async () => {
    vi.useFakeTimers();
    vi.mocked(request).mockClear();
    vi.mocked(request).mockResolvedValue({ status: "working" });
    const root = createRoot(document.createElement("div"));
    await act(async () => root.render(<Probe ids={["a"]} />));
    await act(async () => { emit("agent", "a"); vi.advanceTimersByTime(28_000); });
    await act(async () => root.render(<Probe ids={[]} />));
    await act(async () => root.render(<Probe ids={["a"]} />));
    expect(reads()).toEqual(["a", "a"]);
    await act(async () => { emit("agent", "a"); vi.advanceTimersByTime(29_000); });
    expect(reads()).toEqual(["a", "a"]);
    await act(async () => { vi.advanceTimersByTime(1_000); });
    expect(reads()).toEqual(["a", "a", "a"]);
    await act(async () => root.unmount());
  });

  it("does not read an agent the surrounding shell is already watching", async () => {
    vi.mocked(request).mockClear();
    const root = createRoot(document.createElement("div"));
    const Shell = ({ ids, extra }: { ids: string[]; extra: string[] }) => {
      const turns = useAgentTurns(ids);
      return <AgentTurnsProvider turns={turns} watched={ids}><Probe ids={[...ids, ...extra]} /></AgentTurnsProvider>;
    };
    await act(async () => root.render(<Shell ids={["a"]} extra={[]} />));
    expect(reads()).toEqual(["a"]);
    vi.mocked(request).mockClear();
    await act(async () => root.render(<Shell ids={["a"]} extra={["b"]} />));
    expect(reads()).toEqual(["b"]);
    expect(latest.get("a")).toEqual({ status: "working" });
    await act(async () => root.unmount());
  });

  it("requests one guarded idle cleanup and never retries a preserved execution", async () => {
    const key = "claude/discord_test/host:AgentDesk-claude-cell";
    vi.mocked(request).mockResolvedValueOnce({ ok: true, hosted_terminated: true, session_row_disconnected: true });
    expect(await cleanupStaleIdleSession(key)).toEqual({ disconnected: true, reason: undefined });
    expect(vi.mocked(request)).toHaveBeenCalledWith(
      `/api/sessions/${encodeURIComponent(key)}/idle-cleanup`,
      { method: "POST", body: "{}", maxRetries: 0, suppressErrorToast: true },
      expect.anything(),
    );
    expect(vi.mocked(request)).toHaveBeenCalledTimes(1);

    vi.mocked(request).mockClear();
    vi.mocked(request).mockResolvedValueOnce({ ok: true, preserved_reason: "session_occupied_or_recent" });
    expect(await cleanupStaleIdleSession(key)).toEqual({ disconnected: false, reason: "session_occupied_or_recent" });
    expect(vi.mocked(request)).toHaveBeenCalledTimes(1);

    vi.mocked(request).mockClear();
    vi.mocked(request).mockResolvedValueOnce({ ok: true, session_row_disconnected: true });
    expect(await cleanupStaleIdleSession(key)).toEqual({ disconnected: false, reason: undefined });
    await expect(cleanupStaleIdleSession(" ")).rejects.toThrow("Session key unavailable");
    expect(vi.mocked(request)).toHaveBeenCalledTimes(1);
  });

  it("probes live Memento connection status from the first bound non-test agent's anchors endpoint", async () => {
    vi.mocked(request).mockClear().mockResolvedValueOnce({ memento: { status: "connected" } });
    const status = await loadHomeMemento([
      { id: "relay-e2e", discord_channel_cc: "9" } as never,
      { id: "adk-dashboard", discord_channel_cc: "1" } as never,
    ]);
    expect(status).toEqual({ connected: true, status: "connected" });
    expect(vi.mocked(request).mock.calls[0][0]).toBe("/api/agents/adk-dashboard/anchors?provider=claude");

    vi.mocked(request).mockClear().mockResolvedValueOnce({ memento: { status: "connected" } });
    await loadHomeMemento([{ id: "agy-agent", cli_provider: "antigravity", discord_channel_id: "3" } as never]);
    expect(vi.mocked(request).mock.calls[0][0]).toBe("/api/agents/agy-agent/anchors?provider=antigravity");
  });
});
