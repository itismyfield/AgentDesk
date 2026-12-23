import { describe, expect, it } from "vitest";
import type { RoutineRecord } from "../../api/routines";
import { mergeAgentStatus } from "../../contexts/session-overlay";
import type { Agent, DispatchedSession } from "../../types";
import {
  agentLine, autoPauseRule, buildCampaignRows, buildSystemRows, buildTodayRoutines, buildTodoItems, buildTriageAlerts, buildUsageRows, classifyAgents, describeHealthReasons, monitorView, pauseMeterScale, systemNeedsAttention, todoHeaderLink, todoStatus, usageDetail,
  type HomeHealth,
  type HomeLegacySummary,
} from "./homeModel";

const tr = (ko: string) => ko;
function ledger(id: string, status: HomeLegacySummary["status"], counts: Partial<HomeLegacySummary["node_counts"]> = {}): HomeLegacySummary {
  const node_counts = { pending: 0, running: 0, blocked: 0, completed: 0, failed: 0, skipped: 0, ...counts };
  return {
    id, title: id, status, workspace: "agentdesk", updated_at: "2026-11-18T00:00:00Z",
    node_counts, node_total: Object.values(node_counts).reduce((a, b) => a + b),
    pending_approvals: [],
  };
}
const agent = (id: string, extra: Partial<Agent> = {}) => ({ id, name: id, name_ko: id, status: "idle", ...extra }) as Agent;
const session = (agentId: string, status: string, lastSeen = "2026-11-18T00:00:00Z", info: string | null = null) =>
  ({ id: `${agentId}-${status}`, linked_agent_id: agentId, status, last_seen_at: lastSeen, session_info: info }) as unknown as DispatchedSession;

describe("home agents", () => {
  it("orders busy agents first and takes each state and line from one session", () => {
    // The session overlay copied the newer CI wait's summary onto ada, who is reviewing a PR.
    const entries = classifyAgents(
      [agent("rest"), agent("gone"), agent("ada", { status: "working", session_info: "CI 대기" }), agent("bg")],
      [
        session("rest", "idle"), session("gone", "disconnected"), session("bg", "awaiting_bg", undefined, "CI 대기"),
        session("ada", "turn_active", "2026-11-18T00:00:00Z", "PR 리뷰\n둘째 줄"), session("ada", "awaiting_bg", "2026-11-18T01:00:00Z", "CI 대기"),
      ],
      false,
    );
    expect(entries.map(({ agent: { id }, state, info }) => [id, state, info])).toEqual([
      ["ada", "working", "PR 리뷰"], ["bg", "background", "CI 대기"], ["rest", "resting", null], ["gone", "noSession", null],
    ]);
    expect(agentLine(entries[3], tr, true)).toMatch(/^세션 없음 · 마지막 세션 \d+(초|분|시간|일) 전$/);
  });

  it("drops a finished background wait once its session turns idle and the agent list's snapshot goes with it", () => {
    const listed = [agent("child", { visual_status_code: "idle-bg-wait" } as Partial<Agent>)];
    const waiting = session("child", "awaiting_bg");
    expect(classifyAgents(listed, [waiting], false)[0].state).toBe("background");
    // Background children show only in the snapshot, so it holds until the next session change.
    expect(classifyAgents(listed, [{ ...waiting, status: "idle" }], false)[0].state).toBe("background");
    // That change arrives as a session update plus agent_status, which carries no visual status.
    expect(classifyAgents(mergeAgentStatus(listed, agent("child")), [{ ...waiting, status: "idle" }], false)[0].state).toBe("resting");
  });

  it("monitors a working agent's live turn, falls back when turn is undefined, and times only in-flight snapshots", () => {
    const [ada] = classifyAgents([agent("ada", { status: "working", session_info: "PR 리뷰", cli_provider: "codex" })], [], false);
    expect(monitorView(undefined, ada, tr)).toEqual({ started: null, label: "PR 리뷰", kind: "think", role: "codex" });
    const turn = { status: "working", started_at: "2026-11-18T00:00:00Z", updated_at: null, provider: "codex", current_tool_line: null };
    expect(monitorView(turn, ada, tr)).toEqual({ started: null, label: "PR 리뷰", kind: "think", role: "codex" });
    const live = { ...turn, updated_at: "2026-11-18T00:05:00Z", current_tool_line: "npm test", tool_events: [{ kind: "tool", tool_name: "Bash" }] };
    const now = Date.parse("2026-11-18T00:06:00Z");
    expect(monitorView(live, ada, tr, now)).toMatchObject({ started: Date.parse(turn.started_at), label: "npm test", kind: "run" });
    expect(monitorView({ ...turn, status: "idle" }, ada, tr, now)).toBeNull();
    // A start well after the snapshot (another time zone) or 13 hours back (a leftover file) hides the clock.
    expect(monitorView({ ...live, started_at: "2026-11-18T09:00:00Z" }, ada, tr, now)?.started).toBeNull();
    expect(monitorView(live, ada, tr, now + 13 * 3_600_000)?.started).toBeNull();
    // Linked agents resolve role from cli_provider before falling back to turn.provider so Antigravity never shows "claude".
    const [sampleAgent] = classifyAgents([agent("sampleAgent", { status: "working", session_info: "예시 채널", cli_provider: "antigravity" })], [], false);
    const mismatchedTurn = { ...live, provider: "claude" };
    expect(monitorView(mismatchedTurn, sampleAgent, tr, now)?.role).toBe("antigravity");
    const [geminiAgent] = classifyAgents([agent("gem", { status: "working", session_info: "분석 중", cli_provider: "gemini" })], [], false);
    expect(monitorView(mismatchedTurn, geminiAgent, tr, now)?.role).toBe("gemini");
    const [fallbackAgent] = classifyAgents([agent("plain", { status: "working", session_info: "분석 중" })], [], false);
    expect(monitorView(mismatchedTurn, fallbackAgent, tr, now)?.role).toBe("claude");
  });

  it("tells an empty session list from one that failed to load", () => {
    expect(classifyAgents([agent("a")], [], false)[0].state).toBe("noSession");
    const [unknown] = classifyAgents([agent("a")], [], true);
    expect([unknown.state, agentLine(unknown, tr, true)]).toEqual(["unknown", "확인 불가"]);
  });
});

describe("home to-dos", () => {
  it("lists ledger LAND_READY approval and leaves work the scheduler assigns", () => {
    const approval = { id: "n1", title: "착지 대상", assignee: "ada", issue_url: "https://github.com/o/r/issues/812" };
    const legacy = [{
      ...ledger("ledger-1", "active", { running: 3, completed: 1 }),
      title: "레거시 프로젝트",
      pending_approvals: [{ ...approval, updated_at: "2026-11-18T00:00:00Z" }],
    }];
    const items = buildTodoItems({ legacy, tr, isKo: true });
    expect(items.map((item) => [item.key, item.kind, item.chip])).toEqual([
      ["legacy:ledger-1:n1", "approve", "승인 대기"],
    ]);
    expect(items[0]).toMatchObject({ title: "#812 착지 대상", agentId: "ada", tone: "warn", to: "/projects?mode=legacy&campaign=ledger-1&node=n1" });
  });

  it("lists open decisions first and links each to its detail", () => {
    const decisions = [{ request_id: "d-1", title: "링크 미리보기를 끌까요?", created_at: "2026-12-22T00:00:00Z", agent_id: "ada" }];
    const legacy = [{ ...ledger("ledger-1", "active"), pending_approvals: [{ id: "n1", title: "착지 대상", assignee: null, issue_url: null, updated_at: null }] }] as unknown as HomeLegacySummary[];
    const items = buildTodoItems({ decisions, legacy, tr, isKo: true });
    expect(items.map((item) => item.kind)).toEqual(["decide", "approve"]);
    expect(items[0]).toMatchObject({ title: "링크 미리보기를 끌까요?", to: "/decisions?id=d-1", agentId: "ada", chip: "결정" });
  });

  it("strips duplicate leading issue prefixes on ledger campaign approval items", () => {
    const legacy = [{
      ...ledger("ledger-dup", "active", { blocked: 1 }),
      title: "레거시 프로젝트",
      pending_approvals: [{
        id: "n-8299",
        title: "#8299 agy 채널을 Claude·Codex처럼 권한 우회로 실행",
        assignee: null,
        issue_url: "https://github.com/itismyfield/AgentDesk/issues/8299",
        updated_at: "2026-11-18T00:00:00Z",
      }],
    }];
    const items = buildTodoItems({ legacy, tr, isKo: true });
    expect(items.map((item) => [item.key, item.title])).toEqual([
      ["legacy:ledger-dup:n-8299", "#8299 agy 채널을 Claude·Codex처럼 권한 우회로 실행"],
    ]);
    expect(todoHeaderLink(items, [], tr)).toEqual({ to: "/decisions", label: "결정에서 보기" });
  });

  it("surfaces stalled linked agents in triage alerts, aggregates health reasons, and resolves dynamic header links", () => {
    const entries = classifyAgents(
      [agent("nova", { name_ko: "노바", status: "working", session_info: "Bash 실행", visual_status_code: "stuck-suspect" } as Partial<Agent>)],
      [],
      false,
    );
    expect(entries[0].stalled).toBe(true);
    const health: HomeHealth = {
      status: "degraded",
      degraded_reasons: [
        "turn_presence_unknown:claude:1491250000180000000:none:1:60",
        "turn_presence_unknown:claude:1491250000180000001:none:1:60",
      ],
    };
    expect(describeHealthReasons(health, tr)).toEqual(["claude 턴 상태 미확인 세션 2개"]);
    const alerts = buildTriageAlerts({
      usageRows: [],
      rule: null,
      sessions: [],
      agentEntries: entries,
      health,
      tr,
      isKo: true,
    });
    expect(alerts.map((a) => [a.kind, a.chip, a.to])).toEqual([
      ["health", "서버 주의", "/settings?category=connections"],
      ["stalled-agent", "막힘 의심", "/agents?agent=nova"],
    ]);
    expect(todoHeaderLink([], alerts, tr)).toEqual({ to: "/settings?category=connections", label: "연결 상태 보기" });
    expect(todoHeaderLink([], [{ ...alerts[0], kind: "quota", to: "/stats" }], tr)).toEqual({ to: "/stats", label: "통계에서 보기" });
    expect(todoHeaderLink([{ key: "legacy:1:n1", kind: "approve", tone: "warn", chip: "승인 대기", title: "#8299 agy", detail: "d", to: "/projects?mode=legacy&campaign=1&node=n1", agentId: null }], alerts, tr))
      .toEqual({ to: "/decisions", label: "결정에서 보기" });
  });

  it("shows the empty state only once every source answered", () => {
    expect(todoStatus(0, ["ok", "loading"])).toBe("loading");
    expect(todoStatus(0, ["ok", "failed"])).toBe("partial");
    expect(todoStatus(0, ["ok", "partial"])).toBe("partial");
    expect(todoStatus(0, ["ok", "ok"])).toBe("empty");
  });
});

describe("home system", () => {
  it("marks detail-only values unknown on a public summary", () => {
    const rows = buildSystemRows({
      health: { status: "degraded", publicOnly: "forbidden", queue_depth: 4 } as HomeHealth,
      healthFailed: false,
      tr,
    });
    expect(Object.fromEntries(rows.map((row) => [row.key, [row.value, row.tone]]))).toEqual({
      server: ["주의", "warn"], discord: ["확인 불가", "neutral"], memento: ["확인 불가", "neutral"], queue: ["확인 불가", "neutral"],
    });
    const connectedMemento = buildSystemRows({
      health: { status: "healthy", providers: [{ name: "claude", connected: true, active_turns: 0, queue_depth: 0, sessions: 1, restart_pending: false, last_turn_at: null }], queue_depth: 0 },
      healthFailed: false,
      memento: { connected: true, status: "connected" },
      tr,
    });
    expect(connectedMemento.find((row) => row.key === "memento")).toEqual({
      key: "memento",
      label: "Memento",
      value: "연결됨",
      tone: "ok",
    });
  });

  it("counts connected bots and the queue from detail health, unless a mailbox went unread", () => {
    const health = { status: "healthy", uptime_secs: 7_200, queue_depth: 0, providers: [{ connected: true }, { connected: false }] } as HomeHealth;
    const rows = buildSystemRows({ health, healthFailed: false, tr });
    expect(rows.map((row) => row.value)).toEqual(["정상 · 2시간째", "1/2개 연결", "확인 불가", "0건"]);
    const blind = buildSystemRows({ health: { ...health, mailbox_observation_failures: [{ channel_id: "1" }] }, healthFailed: false, tr });
    expect(blind.at(-1)?.value).toBe("확인 불가");
  });

  it("needs attention for an off or unknown line but not for Memento's standing unknown", () => {
    const rows = (patch: Partial<HomeHealth>) =>
      buildSystemRows({ health: { status: "healthy", queue_depth: 0, providers: [{ connected: true }], ...patch } as HomeHealth, healthFailed: false, tr });
    expect(systemNeedsAttention(rows({}), tr)).toBe(false);
    expect(systemNeedsAttention(rows({ queue_depth: 1 }), tr)).toBe(true);
  });
});

describe("home campaigns", () => {
  it("shows ledger completion for open campaigns", () => {
    const { rows, shown } = buildCampaignRows({
      legacy: [ledger("planned", "planned"), ledger("done", "completed", { completed: 1 }), ledger("live", "active", { completed: 1, running: 1, pending: 2 })],
      tr,
      limit: 2,
    });
    expect([rows.map((row) => row.key), shown]).toEqual([["legacy:live", "legacy:planned"], 2]);
    expect(rows[0]).toMatchObject({ ratio: 0.25, line: "4개 중 1개 끝남 · 진행 중 1" });
    expect(rows[1]).toMatchObject({ ratio: null, line: "0개 중 0개 끝남" });
  });

  it("leads with ledger campaigns under way and keeps all of them shown", () => {
    const running = ["a", "b", "c", "d", "e"].map((id) => ledger(id, "active"));
    const { rows, shown } = buildCampaignRows({ legacy: [ledger("planned", "planned"), ...running], tr, limit: 4 });
    expect(shown).toBe(5);
    expect(rows.slice(0, shown).every((row) => row.live)).toBe(true);
    expect(rows.at(-1)?.key).toBe("legacy:planned");
  });
});

describe("home routines and usage", () => {
  it("keeps today's runs and later due times, a routine that ran and runs again today in two rows", () => {
    const now = new Date(2026, 10, 19, 12, 0).getTime();
    const at = (hour: number, day = 19) => new Date(2026, 10, day, hour).toISOString();
    const routine = (id: string, extra: Partial<RoutineRecord>) => ({ id, name: id, status: "enabled", in_flight_run_id: null, next_due_at: null, last_run_at: null, ...extra }) as RoutineRecord;
    const run = (status: string, hour: number, action: string | null = null) => ({ status, action, started_at: at(hour) }) as RoutineRecord["last_run"];
    const rows = buildTodayRoutines([
      routine("brief", { last_run: run("succeeded", 6, "agent") }),
      routine("twice", { last_run: run("succeeded", 11, "complete"), next_due_at: at(13) }),
      routine("late", { next_due_at: at(22) }),
      routine("tomorrow", { last_run: { status: "failed", started_at: at(9, 18) } as RoutineRecord["last_run"], next_due_at: at(9, 20) }),
    ], now, tr);
    expect(rows.map((row) => [row.key, row.chip, row.finished])).toEqual([
      ["brief:run", "보냄", true], ["twice:run", "끝남", true], ["twice:due", "예정", false], ["late:due", "예정", false],
    ]);
  });

  it("turns tracker buckets into bars, leaves Gemini's limit-only buckets unmeasured and reads the auto-run pause", () => {
    const rows = buildUsageRows([
      { provider: "claude", buckets: [{ name: "7d", limit: 100, used: 83, remaining: 17, reset: 0 }, { name: "5h", limit: 100, used: 0, remaining: 100, reset: 0 }], stale: true, fetched_at: 1_795_033_577 },
      { provider: "gemini", buckets: [{ name: "rpm", limit: 15, used: 0, remaining: 15, reset: 0 }], stale: false, fetched_at: 1_795_033_600 },
      { provider: "github", buckets: [{ name: "core", limit: 5000, used: 3, remaining: 4997, reset: 0 }], stale: false },
    ], true);
    expect(rows.map((row) => [row.group, row.label, row.pct, row.unmeasured, row.measuredAt])).toEqual([
      ["Claude", "7일", 83, false, 1_795_033_577_000], ["Claude", "5시간", 0, false, 1_795_033_577_000], ["Gemini", "rpm", null, true, null],
    ]);
    expect(rows[0].stale).toBe(true);
    expect(autoPauseRule({ current: { dispatchRateLimitGateEnabled: true, dispatchRateLimitGateDangerPct: 90 }, defaults: {}, explicit_keys: [], key_metadata: {} })).toEqual({ enabled: true, pct: 90 });
    expect(autoPauseRule(null)).toBeNull();
  });

  it("identifies each account when one provider has multiple usage profiles", () => {
    const bucket = { name: "5h", limit: 100, used: 35, remaining: 65, reset: 0 };
    const rows = buildUsageRows([
      { provider: "claude", profile_id: "main", buckets: [bucket], stale: false },
      { provider: "claude", profile_id: "default", buckets: [{ ...bucket, used: 91, remaining: 9 }], stale: false },
      { provider: "claude", profile_id: "work", buckets: [{ ...bucket, used: 12, remaining: 88 }], stale: true },
      { provider: "codex", profile_id: "default", buckets: [bucket], stale: false },
    ], false);
    expect(rows.map(({ group, label, pct, stale }) => [group, label, pct, stale])).toEqual([
      ["Claude · main", "5h", 35, false],
      ["Claude · default", "5h", 91, false],
      ["Claude · work", "5h", 12, true],
      ["Codex", "5h", 35, false],
    ]);
  });

  it("always keeps a danger scale for 100% red tone and names the pause on the row only for a rule at 100% or more", () => {
    const [high, full] = buildUsageRows([{ provider: "claude", buckets: [{ name: "7d", limit: 100, used: 92, remaining: 8, reset: 0 }, { name: "5h", limit: 100, used: 100, remaining: 0, reset: 0 }], stale: false }], true);
    expect([{ enabled: true, pct: 90 }, { enabled: true, pct: 70 }, { enabled: true, pct: 100 }, { enabled: false, pct: 90 }, null].map(pauseMeterScale))
      .toEqual([
        { warnAt: 0.8, dangerAt: 0.9 },
        { warnAt: 0.7, dangerAt: 0.7 },
        { warnAt: 0.8, dangerAt: 0.99 },
        { warnAt: 0.8, dangerAt: 0.99 },
        { warnAt: 0.8, dangerAt: 0.99 },
      ]);
    expect(usageDetail(high, { enabled: true, pct: 90 }, tr)).toBeUndefined();
    expect([usageDetail(full, { enabled: true, pct: 100 }, tr), usageDetail(high, { enabled: true, pct: 100 }, tr)]).toEqual(["자동 진행 멈춤 기준 이상", undefined]);
    expect(usageDetail(full, { enabled: false, pct: 100 }, tr)).toBeUndefined();
  });

  it("keeps Antigravity usage visible without treating it as an automatic pause", () => {
    const bucket = { name: "7d Gemini", limit: 100, used: 100, remaining: 0, reset: 0 };
    const rows = buildUsageRows([
      { provider: "antigravity", buckets: [bucket], stale: false },
      { provider: "codex", buckets: [{ ...bucket, name: "7d" }], stale: false },
      { provider: "antigravity", profile_id: "mac-mini", buckets: [], stale: false },
    ], true);
    const rule = { enabled: true, pct: 100 };
    expect(rows.map((row) => [row.group, row.label, row.pct])).toEqual([
      ["Antigravity", "7일 Gemini", 100], ["Codex", "7일", 100], [null, "Antigravity mac-mini", null],
    ]);
    expect(usageDetail(rows[0], rule, tr)).toBeUndefined();
    expect(usageDetail(rows[2], rule, tr)).toBe("확인 불가");
    expect(buildTriageAlerts({ usageRows: rows, rule, sessions: [], health: null, tr, isKo: true })
      .map((alert) => alert.title)).toEqual(["Codex 7일 100%"]);
  });
});
