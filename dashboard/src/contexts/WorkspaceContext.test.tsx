// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useNotifications } from "../components/NotificationCenter";
import type { Agent, DispatchedSession } from "../types";
import { useWorkspace, WorkspaceProvider } from "./WorkspaceContext";

vi.mock("../api/client", () => ({ getAgents: vi.fn(), getDispatchedSessions: vi.fn() }));

import { getAgents, getDispatchedSessions } from "../api/client";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const session = {
  id: "s1",
  session_key: "mac:session",
  name: "session",
  linked_agent_id: null,
  provider: "codex",
  model: null,
  status: "idle",
  session_info: null,
  avatar_emoji: "📡",
  tokens: 0,
  connected_at: 1,
  last_seen_at: 1,
} as DispatchedSession;

describe("workspace session bootstrap", () => {
  let container: HTMLDivElement;
  let root: Root;
  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("retries unknown agents every thirty seconds until successful and keeps the last good roster", async () => {
    vi.useFakeTimers();
    const agent = { id: "fixture-agent", name: "Ada", status: "idle" } as Agent;
    vi.mocked(getAgents).mockReset().mockResolvedValue([agent]);
    const notify = vi.fn();
    let workspace!: ReturnType<typeof useWorkspace>;
    const Probe = () => {
      workspace = useWorkspace();
      return null;
    };
    container = document.createElement("div");
    root = createRoot(container);
    await act(async () => {
      root.render(
        <WorkspaceProvider initialAgents={null} initialSessions={[]} pushNotification={notify}>
          <Probe />
        </WorkspaceProvider>,
      );
    });
    expect(workspace.agentsFailed).toBe(true);
    expect(workspace.agents).toEqual([]);
    expect(getAgents).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
    expect(getAgents).toHaveBeenCalledWith({ suppressErrorToast: true, maxRetries: 0 });
    expect(workspace.agentsFailed).toBe(false);
    expect(workspace.agents.map(a => a.id)).toEqual([agent.id]);
    await act(async () => { await vi.advanceTimersByTimeAsync(300_000); });
    expect(getAgents).toHaveBeenCalledTimes(1);
    vi.mocked(getAgents).mockRejectedValueOnce(new Error("offline"));
    await act(async () => { workspace.refreshAgents(); });
    expect(workspace.agentsFailed).toBe(false);
    expect(workspace.agents.map(a => a.id)).toEqual([agent.id]);
    expect(notify).not.toHaveBeenCalled();
  });

  it("keeps one line of news per agent and none for test agents", async () => {
    const agent = (id: string, status: string) => ({ id, name: id, status }) as Agent;
    let shown: string[] = [];
    let workspace!: ReturnType<typeof useWorkspace>;
    const Probe = () => { workspace = useWorkspace(); return null; };
    const emit = (type: string, payload: unknown) => act(async () => { window.dispatchEvent(new CustomEvent("pcd-ws-event", { detail: { type, payload } })); });
    const Shell = () => {
      const { notifications, pushNotification } = useNotifications();
      shown = notifications.map(({ message }) => message);
      return <WorkspaceProvider initialAgents={["ada", "bo", "relay-e2e"].map((id) => agent(id, "idle"))} initialSessions={[]} pushNotification={pushNotification} language="ko"><Probe /></WorkspaceProvider>;
    };
    container = document.createElement("div");
    root = createRoot(container);
    await act(async () => root.render(<Shell />));
    for (const [id, status] of [["ada", "working"], ["relay-e2e", "working"], ["ada", "idle"], ["bo", "working"], ["ada", "working"]]) {
      await act(async () => { window.dispatchEvent(new CustomEvent("pcd-ws-event", { detail: { type: "agent_status", payload: agent(id, status) } })); });
    }
    expect(shown).toEqual(["ada 일을 시작했어요", "bo 일을 시작했어요"]);
    const own = (id: string) => ({ ...session, id, session_key: id, linked_agent_id: "bo", status: "turn_active" });
    const activity = (key: string, active: boolean, working: boolean) => emit("dashboard_changed",
      { topic: "agent", id: "bo", project_id: null, op: "updated", revision: null, hint: { working, session: { key, active } } });
    const statuses = () => Object.fromEntries(workspace.sessions.map(({ id, status }) => [id, status]));
    await emit("dispatched_session_new", own("first"));
    await emit("dispatched_session_new", own("second"));
    await activity("first", false, false);
    expect(statuses()).toEqual({ first: "idle", second: "turn_active" });
    await activity("second", false, false);
    await activity("second", true, true);
    expect(statuses()).toEqual({ first: "idle", second: "turn_active" });
    await activity("second", false, false);
    expect(statuses()).toEqual({ first: "idle", second: "idle" });
    expect(shown).toContain("bo 일을 끝냈어요");
  });

  it("reads agents and sessions again when the server asks for a resync", async () => {
    vi.useFakeTimers();
    const api = await vi.importActual<typeof import("../api/client")>("../api/client");
    vi.mocked(getAgents).mockReset().mockImplementation(api.getAgents);
    vi.mocked(getDispatchedSessions).mockReset().mockImplementation(api.getDispatchedSessions);
    const unavailable = new Set(["/api/agents", "/api/dispatched-sessions?view=live"]);
    vi.spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json({ agents: [] }))
      .mockImplementation(async (url) => unavailable.delete(String(url))
        ? Response.json({ error: "offline" }, { status: 500 })
        : Response.json({ agents: [{ id: "ada", name: "Ada", status: "idle" }], sessions: [] }));
    let workspace!: ReturnType<typeof useWorkspace>;
    const Probe = () => {
      workspace = useWorkspace();
      return null;
    };
    container = document.createElement("div");
    root = createRoot(container);
    await act(async () => {
      root.render(
        <WorkspaceProvider
          initialAgents={[{ id: "ada", name: "Ada", status: "working" } as Agent]}
          initialSessions={[{ ...session, status: "turn_active" }]}
          pushNotification={() => {}}
        >
          <Probe />
        </WorkspaceProvider>,
      );
    });
    expect(workspace.sessions).toHaveLength(1);
    await act(async () => {
      const earlier = api.getAgents();
      window.dispatchEvent(new CustomEvent("pcd-ws-event", { detail: { type: "dashboard_resync", payload: { reason: "history_gap" } } }));
      await earlier;
      await vi.runAllTimersAsync();
    });
    expect(workspace.sessions).toEqual([]);
    expect(workspace.agents[0].status).toBe("idle");
  });

  it("retries a missing session list without a toast and then clears the failure", async () => {
    vi.mocked(getDispatchedSessions).mockReset().mockResolvedValue([session]);
    let failed = true;
    let count = 0;
    const Probe = () => {
      const workspace = useWorkspace();
      failed = workspace.sessionsFailed;
      count = workspace.sessions.length;
      return null;
    };
    container = document.createElement("div");
    root = createRoot(container);
    await act(async () => {
      root.render(
        <WorkspaceProvider initialAgents={[]} initialSessions={null} pushNotification={() => {}}>
          <Probe />
        </WorkspaceProvider>,
      );
    });
    await act(async () => { await Promise.resolve(); });
    expect(getDispatchedSessions).toHaveBeenCalledWith("live", { suppressErrorToast: true, maxRetries: 0 });
    expect(failed).toBe(false);
    expect(count).toBe(1);
  });
});
