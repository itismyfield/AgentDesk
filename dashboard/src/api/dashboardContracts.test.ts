import { afterEach, beforeEach, describe, expect, expectTypeOf, it, vi } from "vitest";
import fixtures from "../../../tests/fixtures/dashboard-api/contracts.json";
import { normalizeDashboardSocketEvent } from "../app/useDashboardSocket";
import { loadHealthDetailOnDemand, loadHomeHealth, loadHomeRoutines } from "../components/home/useHomeData";
import { accountLimits, loadClaudeAccounts } from "../components/stats/StatsAccountLimits";
import { mergeAgentStatus } from "../contexts/session-overlay";
import { agentStatusWire, setupFailure } from "./agentContracts";
import { assignDispatchedSession, getAgentDispatchedSessions, getDispatchedSessions } from "./agentActivity";
import { summarizeRollback } from "./agentsSetup";
import { beginAuthentication } from "./authState";
import { getCampaignDetail, getCampaigns } from "./campaigns";
import { getClusterNodes, getNodeSessions } from "./clusterNodes";
import { getDashboardSession, getDashboardSocketTicket } from "./dashboardAuth";
import { ApiRequestError } from "./httpClient";
import { getMachineResourceHistory } from "./machineResourceHistory";
import { getAgentAnchors, getPromptAudit } from "./promptAudit";
import { getReleaseNote, getReleaseNotes } from "./releaseNotes";
import { getRoutines } from "./routines";
import { applySessionPatch, sessionFromWire, sessionPatch, sessionWire } from "./sessionContracts";
import { createAgent, duplicateAgent, getAgent, getAgents, setupAgent, updateAgent } from "./sessionOfficeAgents";

type Case = keyof typeof fixtures;
const setup = { agent_id: "new-agent", channel_id: "123456789012345678", dry_run: true };
const duplicate = { new_agent_id: setup.agent_id, channel_id: setup.channel_id, dry_run: true };
const signal = () => new AbortController().signal;
const knownTime = Date.parse("2026-12-03T00:00:00Z");
const io = (body: unknown, status: number, headers?: HeadersInit) => new Response(
  status === 304 ? null : JSON.stringify(body), { status, headers },
);

function mockHttp(name: Case, replacement: unknown = fixtures[name].body) {
  const fixture = fixtures[name];
  if (!("path" in fixture)) throw new Error(`${name} is not an HTTP contract`);
  const base = "http://dashboard.invalid";
  const target = new URL(fixture.path, base);
  const mocked = vi.fn(async (input: string, init: RequestInit) => {
    const url = new URL(input, base);
    if (input === "/api/health/detail" && target.pathname === "/api/health") return io({ error: "forbidden" }, 403);
    expect(url.pathname).toBe(target.pathname);
    target.searchParams.forEach((value, key) => expect(url.searchParams.get(key)).toBe(value));
    expect(init.method?.toUpperCase() ?? "GET").toBe(fixture.method);
    return io(replacement, fixture.status, { ETag: '"contract"' });
  });
  vi.stubGlobal("fetch", mocked);
  return mocked;
}

function socket(name: Case) {
  const fixture = fixtures[name];
  if (!("event" in fixture)) throw new Error(`${name} is not a socket contract`);
  const event = normalizeDashboardSocketEvent(fixture.body);
  expect(event?.type).toBe(fixture.event);
  if (!event) throw new Error(`unreadable event: ${name}`);
  return event;
}

const parseNewSession = (name: "session_list" | "ws_session_new" = "ws_session_new") =>
  sessionFromWire(sessionWire.parse(name === "session_list" ? fixtures[name].body.sessions[0] : socket(name).payload));

async function checkedMachineHistory(body: unknown = fixtures.machine_history.body) {
  mockHttp("machine_history", body);
  const rows = await getMachineResourceHistory(fixtures.machine_history.body.instance_id);
  expect(rows).toHaveLength(fixtures.machine_history.body.samples.length);
  expect(rows[0].cpu).toMatchObject(fixtures.machine_history.body.samples[0].cpu);
}

async function checkedAnchorType(body: unknown = fixtures.anchors.body) {
  mockHttp("anchors", body);
  const result = await getAgentAnchors("audit-fixture", "claude");
  expect(result.anchors).toHaveLength(fixtures.anchors.body.anchors.length);
  fixtures.anchors.body.anchors.forEach((anchor, index) => {
    expect(result.anchors[index]).toHaveProperty("type", anchor.type);
    expect(result.anchors[index].overlap_candidates).toEqual(anchor.overlap_candidates);
  });
  expect(result.source).toBe(fixtures.anchors.body.source);
}

const checks = {
  agent_list: async () => {
    mockHttp("agent_list");
    const [row] = await getAgents();
    expectTypeOf(row.created_at).toEqualTypeOf<number | null>();
    expect(row).toMatchObject(fixtures.agent_list.normalized);
  },
  agent_detail: async () => {
    mockHttp("agent_detail");
    expect(await getAgent("dept-agent")).toMatchObject({ id: "dept-agent", prompt_content: "Fixture" });
  },
  agent_detail_error: async () => {
    mockHttp("agent_detail_error");
    await expect(getAgent("missing")).rejects.toMatchObject({ status: 200, serverCode: "not_found", body: fixtures.agent_detail_error.body });
  },
  agent_create: async () => {
    mockHttp("agent_create");
    const row = await createAgent({ id: "new-agent" });
    expect(row).toMatchObject(fixtures.agent_create.normalized);
    expect(row).not.toHaveProperty("agent");
  },
  agent_update: async () => {
    mockHttp("agent_update");
    expect(await updateAgent("new-agent", {})).toMatchObject({ id: "new-agent", name: "New Agent" });
  },
  setup_plan: async () => {
    mockHttp("setup_plan");
    expect(await setupAgent(setup)).toMatchObject({ dry_run: true, planned: [{ status: "planned" }], transaction: { audit_log: null } });
  },
  setup_rollback: async () => {
    mockHttp("setup_rollback");
    const error: unknown = await setupAgent({ ...setup, dry_run: false }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(ApiRequestError);
    if (!(error instanceof ApiRequestError)) throw error;
    const report = setupFailure(error.body);
    expect(report?.transaction.audit_log).toBeTruthy();
    expect(summarizeRollback(report).reverted).toEqual(["config"]);
  },
  duplicate_plan: async () => {
    mockHttp("duplicate_plan");
    expect(await duplicateAgent("dept-agent", duplicate)).toMatchObject({ dry_run: true, new_agent_id: "new-agent", planned: [{ step: "config" }] });
  },
  duplicate_success: async () => {
    mockHttp("duplicate_success");
    expect(await duplicateAgent("dept-agent", { ...duplicate, dry_run: false })).toMatchObject({ dry_run: false, agent: { id: "new-agent" } });
    mockHttp("duplicate_success", { ...fixtures.duplicate_success.body, agent: { id: "new-agent" } });
    expect((await duplicateAgent("dept-agent", { ...duplicate, dry_run: false })).agent).toEqual({ id: "new-agent" });
  },
  session_list: async () => {
    mockHttp("session_list");
    const [row] = await getDispatchedSessions();
    expectTypeOf(row.connected_at).toEqualTypeOf<number | null>();
    expect(row).toMatchObject(fixtures.session_list.normalized);
  },
  session_agent: async () => {
    mockHttp("session_agent");
    const [row] = await getAgentDispatchedSessions("dept-agent");
    expectTypeOf(row.id).toEqualTypeOf<string>();
    expect(row).toMatchObject(fixtures.session_agent.normalized);
  },
  session_patch_ack: async () => {
    mockHttp("session_patch_ack");
    expect(await assignDispatchedSession("42", {})).toEqual({ ok: true });
  },
  ws_connected: () => { expect(socket("ws_connected")).toMatchObject({ id: undefined, payload: null }); },
  ws_agent_status: async () => {
    mockHttp("agent_list");
    const result = mergeAgentStatus(await getAgents(), agentStatusWire.parse(socket("ws_agent_status").payload));
    expect(result[0]).toMatchObject({ created_at: knownTime + 123, status: "working", stats_tasks_done: 0 });
  },
  ws_session_new: () => { expect(parseNewSession()).toMatchObject({ id: "42", connected_at: null, last_seen_at: knownTime }); },
  ws_session_update: () => {
    const current = { ...parseNewSession(), channel_web_url: "https://example.invalid/channel", model: "original" };
    const patch = sessionPatch(socket("ws_session_update").payload);
    if (!patch) throw new Error("missing thin session update");
    expect(applySessionPatch([current], patch)[0]).toMatchObject({
      channel_web_url: current.channel_web_url, avatar_emoji: current.avatar_emoji,
      linked_agent_id: current.linked_agent_id, last_seen_at: knownTime, model: "fixture-model",
    });
    const cleared = sessionPatch({ id: current.id, linked_agent_id: null, model: null });
    if (!cleared) throw new Error("missing explicit null update");
    expect(applySessionPatch([current], cleared)[0]).toMatchObject({ linked_agent_id: null, model: null, avatar_emoji: current.avatar_emoji });
  },
  ws_session_update_full: () => {
    const patch = sessionPatch(socket("ws_session_update_full").payload);
    if (!patch) throw new Error("missing full session update");
    expect(applySessionPatch([parseNewSession("session_list")], patch)[0]).toMatchObject({ id: "42", avatar_emoji: "🦊", last_seen_at: knownTime });
  },
  ws_session_disconnect: () => { expect(socket("ws_session_disconnect").payload).toEqual({ id: "42" }); },
  routine_command: async () => {
    mockHttp("routine_command");
    const [routine] = await getRoutines();
    expectTypeOf(routine.script_ref).toEqualTypeOf<string | null>();
    expect(routine).toMatchObject({ script_ref: null, runner: { kind: "command" } });
    expect(await loadHomeRoutines()).toEqual([routine]);
  },
  auth_session: async () => {
    mockHttp("auth_session");
    expect(await getDashboardSession()).toEqual(fixtures.auth_session.body);
  },
  auth_ticket: async () => {
    mockHttp("auth_ticket");
    expect(await getDashboardSocketTicket(signal())).toEqual(fixtures.auth_ticket.body);
  },
  prompt_audit: async () => {
    mockHttp("prompt_audit");
    const projection = await getPromptAudit("audit-fixture", "claude");
    expect(projection.sections).toHaveLength(fixtures.prompt_audit.body.sections.length);
    expect(projection.sections[0]).toMatchObject(fixtures.prompt_audit.body.sections[0]);
  },
  anchors: () => checkedAnchorType(),
  health_public: async () => {
    mockHttp("health_public");
    expect(await loadHomeHealth()).toMatchObject({ status: "healthy", publicOnly: "forbidden" });
  },
  health_public_unavailable: async () => {
    mockHttp("health_public_unavailable");
    expect(await loadHomeHealth()).toMatchObject({ status: "unhealthy", server_up: false, degraded_reasons: ["db_slow"] });
  },
  health_detail: async () => {
    mockHttp("health_detail");
    expect(await loadHealthDetailOnDemand()).toMatchObject({ status: "healthy", server_up: true });
  },
  cluster_nodes: async () => {
    mockHttp("cluster_nodes");
    const result = await getClusterNodes();
    expect(result.cluster).toMatchObject(fixtures.cluster_nodes.body.cluster);
    expect(result.nodes).toHaveLength(fixtures.cluster_nodes.body.nodes.length);
  },
  machine_history: () => checkedMachineHistory(),
  claude_accounts: async () => {
    mockHttp("claude_accounts");
    const result = await loadClaudeAccounts(signal());
    expect(result.status).toBe("ready");
    const rows = accountLimits(result.data ?? null, (messages) => messages.en, knownTime);
    expect(rows).toEqual(expect.arrayContaining([expect.objectContaining({ group: "#2 · In use", used: 0 }), expect.objectContaining({ used: 64 })]));
  },
  claude_accounts_uninstalled: async () => {
    mockHttp("claude_accounts_uninstalled");
    expect(await loadClaudeAccounts(signal())).toMatchObject({ status: "notInstalled" });
  },
  campaign_summary: async () => {
    mockHttp("campaign_summary");
    const summary = await getCampaigns();
    expect(summary.campaigns[0]).toMatchObject({ nodes_partial: true, nodes: [{ id: "n1", summary: "gist" }] });
    expect((await getCampaigns({ view: "home" })).campaigns[0].nodes).toHaveLength(1);
  },
  campaign_detail: async () => {
    mockHttp("campaign_detail");
    expect((await getCampaignDetail("summary")).campaign.nodes[0]).toMatchObject({ details: "long notes", evidence: ["fixture"] });
  },
  release_note_list: async () => {
    mockHttp("release_note_list");
    expect((await getReleaseNotes())[0]).toMatchObject(fixtures.release_note_list.normalized);
  },
  release_note_detail: async () => {
    mockHttp("release_note_detail");
    const note = await getReleaseNote("1");
    expect(note).toMatchObject({ id: "1", messages: fixtures.release_note_detail.body.messages, data_model: { deploys: 5 } });
  },
} satisfies Record<Case, () => void | Promise<void>>;

describe("dashboard wire contracts", () => {
  beforeEach(() => beginAuthentication(null));
  afterEach(() => vi.unstubAllGlobals());

  it.each(Object.entries(checks))("%s", (name, check) => {
    expect(Object.hasOwn(fixtures, name)).toBe(true);
    return check();
  });

  it("rejects a renamed required field but allows additive keys and explicit null", async () => {
    const { created_at: original, ...rest } = fixtures.agent_create.body.agent;
    mockHttp("agent_create", { agent: { ...rest, createdAt: original } });
    await expect(createAgent({})).rejects.toThrow();
    mockHttp("agent_create", { agent: { added: true, ...rest, created_at: null } });
    expect((await createAgent({})).created_at).toBeNull();
    const { script_ref: ref, ...routine } = fixtures.routine_command.body.routines[0];
    expect(ref).toBeNull();
    mockHttp("routine_command", { routines: [routine] });
    await expect(getRoutines()).rejects.toThrow();
  });

  it("does not let tolerant projection hide malformed array items or absent tags", async () => {
    const missing = structuredClone(fixtures.anchors.body);
    Reflect.deleteProperty(missing.anchors[0], "type");
    await expect(checkedAnchorType(missing)).rejects.toThrow();
    const wrongTag = { ...fixtures.anchors.body, source: "wrong" };
    await expect(checkedAnchorType(wrongTag)).rejects.toThrow();
    const corrupted = { ...fixtures.machine_history.body, samples: [{ ...fixtures.machine_history.body.samples[0], cpu: null }] };
    await expect(checkedMachineHistory(corrupted)).rejects.toThrow();
  });

  it("checks known live and replay payloads before dispatch, without narrowing future events", () => {
    const raw = fixtures.ws_session_update.body;
    expect(normalizeDashboardSocketEvent(raw)).toEqual(normalizeDashboardSocketEvent(JSON.parse(JSON.stringify(raw))));
    expect(normalizeDashboardSocketEvent({ id: raw.id, type: raw.type })).toBeNull();
    expect(normalizeDashboardSocketEvent({ ...raw, data: { ...raw.data, id: 42 } })).toBeNull();
    expect(normalizeDashboardSocketEvent({ type: "future-event", data: { value: true } })?.payload).toEqual({ value: true });
  });

  it.each([true, false])("keeps the full shared wire interpretation across 200, concurrent callers, and 304 (node first: %s)", async (nodeFirst) => {
    const read = mockHttp("session_list");
    const global = () => getDispatchedSessions();
    const node = () => getNodeSessions().then(({ sessions }) => sessions);
    const first = nodeFirst ? node : global;
    const second = nodeFirst ? global : node;
    await Promise.all([first(), second()]);
    expect(read).toHaveBeenCalledTimes(1);
    read.mockImplementation(async (url, init) => {
      expect(url).toBe(fixtures.session_list.path);
      expect(new Headers(init.headers).get("if-none-match")).toBe('"contract"');
      return io(null, 304);
    });
    expect((await global())[0]).toMatchObject({ avatar_emoji: "🦊", last_seen_at: knownTime, linked_agent_id: "dept-agent" });
    expect((await node())[0]).toMatchObject({ id: "42", session_key: "node:fixture" });
    expect(read).toHaveBeenCalledTimes(3);
  });
});
