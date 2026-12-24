// @vitest-environment happy-dom

import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { request } from "../../api/httpClient";
import { getCampaigns } from "../../api/campaigns";
import { type HomeTurn } from "./homeModel";
import { AgentTurnsProvider, campaignTodoSource, cleanupStaleIdleSession, loadHomeCampaigns, loadHomeMemento, useAgentTurns, usePolled, type Loaded } from "./useHomeData";

vi.mock("../../api/httpClient", () => ({ ApiRequestError: class extends Error {}, request: vi.fn(async () => ({ status: "working" })) }));
vi.mock("../../api/campaigns", () => ({ getCampaigns: vi.fn(async () => ({ campaigns: [] })) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

describe("home data", () => {
  // A failed assertion must not leave fake timers or a never-answering request to the tests after it.
  afterEach(() => {
    vi.useRealTimers();
    vi.mocked(request).mockReset().mockImplementation(async () => ({ status: "working" }));
  });

  it("sums up each project and reports a failed read rather than an empty to-do source", async () => {
    const node = (id: string, status: string, extra: object = {}) => ({ id, title: id, status, assignee: null, issue_url: null, stage: "", next_action: null, blocker: null, updated_at: null, ...extra });
    const nodes = [
      node("land", "running", { stage: "리뷰 → 착지 승인 대기" }),
      node("moved-on", "running", { stage: "착지 승인 대기 → 배포 뒤 확인" }),
      node("done", "completed", { next_action: "배포 승인 대기" }),
      node("held", "blocked", { blocker: "사용자 승인 대기", issue_url: "https://github.com/example/CookingHeart/issues/1" }),
    ];
    const campaign = (id: string, status: string) => ({ id, title: id, status, updated_at: "2026-12-22T00:00:00Z", nodes });
    vi.mocked(getCampaigns).mockResolvedValueOnce({ campaigns: [campaign("open", "active"), campaign("over", "cancelled")], live: {} } as never);
    const data = await loadHomeCampaigns();
    expect(data.legacy).toMatchObject([
      { id: "open", workspace: "cookingheart", node_total: 4, node_counts: { running: 2, completed: 1, blocked: 1 }, pending_approvals: [{ id: "land" }, { id: "held" }] },
      { id: "over", pending_approvals: [] },
    ]);
    expect(campaignTodoSource({ data, failed: false, at: 0 })).toBe("ok");
    vi.mocked(getCampaigns).mockRejectedValueOnce(new Error("ledger unreadable"));
    await expect(loadHomeCampaigns()).rejects.toThrow("ledger unreadable");
    expect(campaignTodoSource({ data, failed: true, at: 0 })).toBe("failed");
  });

  let latest = new Map<string, HomeTurn>();
  const Probe = ({ ids }: { ids: string[] }) => { latest = useAgentTurns(ids); return null; };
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

  it("keeps rereading agents already working while others join faster than the cycle", async () => {
    vi.useFakeTimers();
    vi.mocked(request).mockClear();
    const root = createRoot(document.createElement("div"));
    for (const ids of [["a"], ["a", "b"], ["a", "b", "c"]]) {
      await act(async () => root.render(<Probe ids={ids} />));
      await act(async () => { vi.advanceTimersByTime(20_000); });
    }
    expect(reads().filter((id) => id === "a").length).toBeGreaterThanOrEqual(2);
    await act(async () => root.unmount());
  });

  it("keeps the newer turn when an older read of the same agent answers last", async () => {
    const answers: Array<(turn: unknown) => void> = [];
    vi.mocked(request).mockImplementation(() => new Promise((resolve) => answers.push(resolve)));
    const root = createRoot(document.createElement("div"));
    for (const ids of [["a", "b"], ["a"], ["a", "b"]]) await act(async () => root.render(<Probe ids={ids} />));
    await act(async () => answers[2]({ status: "new" }));
    await act(async () => { answers[0]({ status: "a" }); answers[1]({ status: "old" }); });
    expect(latest.get("b")).toEqual({ status: "new" });
    await act(async () => root.unmount());
  });

  it("keeps the newer poll when an older read fails afterwards", async () => {
    vi.useFakeTimers();
    const answers: Array<(value: string) => void> = [];
    const rejects: Array<(error: Error) => void> = [];
    const load = vi.fn(() => new Promise<string>((resolve, reject) => { answers.push(resolve); rejects.push(reject); }));
    let polled: Loaded<string> = { data: null, failed: false, at: null };
    const Poll = () => { polled = usePolled(load, 60_000); return null; };
    const root = createRoot(document.createElement("div"));
    await act(async () => root.render(<Poll />));
    await act(async () => { vi.advanceTimersByTime(60_000); });
    expect(load).toHaveBeenCalledTimes(2);
    await act(async () => answers[1]("new"));
    await act(async () => rejects[0](new Error("stale")));
    expect(polled).toMatchObject({ data: "new", failed: false });
    await act(async () => root.unmount());
  });

  it("does not read while polling is disabled", async () => {
    const load = vi.fn(async () => "ready");
    const Poll = ({ enabled }: { enabled: boolean }) => { usePolled(load, 60_000, enabled); return null; };
    const root = createRoot(document.createElement("div"));
    await act(async () => root.render(<Poll enabled={false} />));
    expect(load).not.toHaveBeenCalled();
    await act(async () => root.render(<Poll enabled />));
    expect(load).toHaveBeenCalledTimes(1);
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
