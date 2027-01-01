import { describe, expect, it } from "vitest";
import type { RoutineRecord } from "../../api/routines";
import { mergeAgentStatus } from "../../contexts/session-overlay";
import type { Agent, DispatchedSession } from "../../types";
import { itemState, nextStep } from "../projects/projectView";
import { projectFixture, projectItemFixture } from "../projects/projectFixtures";
import {
  agentLine, autoPauseRule, buildProjectRows, buildSystemRows, buildTodayRoutines, buildTodoItems, buildTriageAlerts, buildUsageRows, classifyAgents, describeHealthReasons, homePersonaState, monitorView, pauseMeterScale, systemNeedsAttention, todoHeaderLink, todoStatus, usageDetail,
  type HomeHealth,
} from "./homeModel";

const tr = (ko: string) => ko;
const agent = (id: string, extra: Partial<Agent> = {}) => ({ id, name: id, name_ko: id, status: "idle", ...extra }) as Agent;
const session = (agentId: string, status: string, lastSeen = "2026-11-18T00:00:00Z") =>
  ({ id: `${agentId}-${status}`, linked_agent_id: agentId, status, last_seen_at: lastSeen, session_info: "받은 요청 원문" }) as unknown as DispatchedSession;

describe("home agents", () => {
  it("orders busy agents first and takes each state and line from one session", () => {
    const entries = classifyAgents(
      [agent("rest"), agent("gone"), agent("ada", { status: "working" }), agent("bg")],
      [
        session("rest", "idle"), session("gone", "disconnected"), session("bg", "awaiting_bg"),
        session("ada", "turn_active"), session("ada", "awaiting_bg", "2026-11-18T01:00:00Z"),
      ],
      false,
    );
    expect(entries.slice(0, 3).map((entry) => [entry.agent.id, entry.state, agentLine(entry, tr, true).split(" · ")[0]])).toEqual([
      ["ada", "working", "작업 중"], ["bg", "background", "기다림"], ["rest", "resting", "쉬는 중"],
    ]);
    expect(agentLine(entries[3], tr, true)).toMatch(/^세션 없음 · 마지막 세션 \d+(초|분|시간|일) 전$/);
  });

  it("drops a finished background wait once its session turns idle and the agent list's snapshot goes with it", () => {
    const listed = [agent("child", { visual_status_code: "idle-bg-wait" } as Partial<Agent>)];
    const waiting = session("child", "awaiting_bg");
    expect(classifyAgents(listed, [waiting], false)[0].state).toBe("background");
    expect(classifyAgents(listed, [{ ...waiting, status: "idle" }], false)[0].state).toBe("background");
    expect(classifyAgents(mergeAgentStatus(listed, agent("child")), [{ ...waiting, status: "idle" }], false)[0].state).toBe("resting");
  });

  it("monitors a working agent's live turn, falls back when turn is undefined, and times only in-flight snapshots", () => {
    const [ada] = classifyAgents([agent("ada", { status: "working", session_info: "PR 리뷰", cli_provider: "codex" })], [], false);
    expect(monitorView(undefined, ada, tr)).toEqual({ started: null, label: "작업 중", kind: "think", role: "codex" });
    const turn = { status: "working", started_at: "2026-11-18T00:00:00Z", updated_at: null, provider: "codex", current_tool_line: null };
    expect(monitorView(turn, ada, tr)).toEqual({ started: null, label: "생각 중", kind: "think", role: "codex" });
    const live = { ...turn, updated_at: "2026-11-18T00:05:00Z", current_tool_line: "npm test", tool_events: [{ kind: "tool", tool_name: "Bash" }] };
    const now = Date.parse("2026-11-18T00:06:00Z");
    expect(monitorView(live, ada, tr, now)).toMatchObject({ started: Date.parse(turn.started_at), label: "명령 실행 중", kind: "run" });
    expect(monitorView({ ...turn, status: "idle" }, ada, tr, now)).toBeNull();
    expect(monitorView({ ...live, started_at: "2026-11-18T09:00:00Z" }, ada, tr, now)?.started).toBeNull();
    expect(monitorView(live, ada, tr, now + 13 * 3_600_000)?.started).toBeNull();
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
  it("drops elapsed quota windows from alerts and usage while keeping a future limit", () => {
    const now = Math.floor(Date.now() / 1000);
    const buckets = [now - 1, now, now + 3600].map((reset, i) => ({
      name: ["5h", "7d", "7d Fable"][i], used: 99, remaining: 1, limit: 100, reset,
    }));
    const usageRows = buildUsageRows([{ provider: "claude", fetched_at: now - 60, stale: true, buckets }], true, now * 1000);
    const rule = { enabled: true, pct: 99 };
    const alerts = buildTriageAlerts({ usageRows, rule, sessions: [], health: null, tr, isKo: true, now: now * 1000 });
    expect(alerts.map(({ title }) => title)).toEqual(["Claude 7일 Fable 99%"]);
    expect(usageDetail(usageRows[0], rule, tr)).toBe("초기화 후 새 사용량 기다림");
    expect(usageRows.map(({ pct }) => pct)).toEqual([null, null, 99]);
  });

  it("shows a user's stop on the project and keeps only actual failures in to-dos", () => {
    const project = projectFixture();
    const stopped = projectItemFixture({ id: "a", status: "failed", phases: [{ stage: "make", kind: "user_stopped", round: 0 }], waiting: null });
    const failed = projectItemFixture({ id: "b", status: "failed", phases: [{ stage: "make", kind: "failed", round: 0 }],
      waiting: { reason: "failed", text: "결정 기한이 지났어요.", decision_request_id: null } });
    const waiting = [stopped, failed].map((item) => ({ project, item }));
    expect(buildTodoItems({ waiting, tr, isKo: true }).map(({ chip }) => chip)).toEqual(["실패"]);
    expect(itemState(stopped, tr)).toEqual({ tone: "neutral", text: "사용자가 멈춤" });
    expect(nextStep({ project, item: stopped, unread: "", tr, isKo: true })).toBe("더 할 일이 없어요");
  });

  it("lists open decisions first, then waiting items, and never the same decision twice", () => {
    const decisions = [
      { request_id: "d-1", title: "issue-11376 설계 리뷰(884e2c0a1f): 대시보드", created_at: "2026-12-22T00:00:00Z", agent_id: "ada" },
      { request_id: "d-3", title: "시험 결정", created_at: "2026-12-22T00:00:00Z", agent_id: "relay-e2e" },
    ];
    const project = projectFixture({ id: "p1", name: "새 대시보드" });
    const waiting = [
      { project, item: projectItemFixture({ id: "a", waiting: { reason: "approval", text: "목록에 있는 결정", decision_request_id: "d-1" } }) },
      { project, item: projectItemFixture({ id: "e", waiting: { reason: "approval", text: "시험 결정", decision_request_id: "d-3" } }) },
      { project, item: projectItemFixture({ id: "b", phases: [{ stage: "review", kind: "approval", round: 0 }], waiting: { reason: "approval", text: "다른 결정", decision_request_id: "d-2" } }) },
      { project, item: projectItemFixture({ id: "c", phases: [{ stage: "implement", kind: "hold", round: 0 }], title: "#812 권한 확인", agent: { id: "ada", working: false }, waiting: { reason: "blocked", text: "권한이 필요해요", decision_request_id: null } }) },
      { project, item: projectItemFixture({ id: "d", waiting: { reason: "agent_question", text: "담당 에이전트: ada", decision_request_id: null } }) },
    ];
    waiting[3].item.issue = { repo: "o/r", number: 812, url: "https://github.com/o/r/issues/812", title: null, state: null };
    const routine = { id: "timer", name: "Timer", status: "enabled", last_run: { status: "failed" } } as RoutineRecord;
    expect(buildTodoItems({ routines: [routine, routine], tr, isKo: true }).map((row) => row.to)).toEqual(["/routines?id=timer"]);
    for (const updated of [{ ...routine, status: "paused" }, { ...routine, last_run: { ...routine.last_run, status: "succeeded" } }]) {
      expect(buildTodoItems({ routines: [updated as RoutineRecord], tr, isKo: true })).toEqual([]);
    }
    const items = buildTodoItems({ decisions, waiting, tr, isKo: true });
    expect(items.map((item) => [item.chip, item.to])).toEqual([
      ["결정", "/decisions?id=d-1"], ["확인 기다림", "/decisions?id=d-2"], ["보류 중", "/projects?id=p1&item=c"],
    ]);
    expect(items[0].title).toBe("#11376 설계 리뷰: 대시보드");
    expect(items[2]).toMatchObject({ title: "#812 권한 확인", agentId: "ada", tone: "warn" });
    expect(items[2].detail).toContain("새 대시보드 · 권한이 필요해요");
    expect(todoHeaderLink(items.slice(2), [], tr).to).toBe("/projects");
  });

  it("surfaces stalled linked agents in triage alerts, aggregates health reasons, and resolves dynamic header links", () => {
    const entries = classifyAgents(
      [agent("nova", { name_ko: "노바", status: "working", session_info: "Bash 실행", visual_status_code: "stuck-suspect" } as Partial<Agent>)],
      [],
      false,
    );
    expect(entries[0].stalled).toBe(true);
    expect(homePersonaState(entries[0])).toBe("stuck");
    expect(homePersonaState({ state: "background" })).toBe("waiting");
    const health: HomeHealth = {
      status: "degraded",
      degraded_reasons: [
        "turn_presence_unknown:claude:1491250000180000000:none:1:60",
        "turn_presence_unknown:claude:1491250000180000001:none:1:60",
      ],
    };
    expect(describeHealthReasons(health, tr)).toEqual(["claude 응답 상태 미확인 세션 2개"]);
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
      ["stalled-agent", "멈춤 의심", "/agents?agent=nova"],
    ]);
    expect(todoHeaderLink([], alerts, tr)).toEqual({ to: "/settings?category=connections", label: "연결 상태 보기" });
    expect(todoHeaderLink([], [{ ...alerts[0], kind: "quota", to: "/stats" }], tr)).toEqual({ to: "/stats", label: "통계에서 보기" });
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

describe("home projects", () => {
  it("leads with every project under way and leaves out finished ones", () => {
    const counts = { total: 4, todo: 2, active: 1, done: 1, waiting: 0, pending: 0 };
    const running = ["a", "b", "c"].map((id) => projectFixture({ id, counts }));
    const done = projectFixture({ id: "done", counts: { total: 1, todo: 0, active: 0, done: 1, waiting: 0, pending: 0 } });
    const { rows, shown } = buildProjectRows({ projects: [projectFixture({ id: "planned", status: "planned", counts }), done, ...running], tr, limit: 2 });
    expect([rows.map((row) => row.key), shown]).toEqual([["a", "b", "c", "planned"], 3]);
    expect(rows[0]).toMatchObject({ ratio: 0.25, line: "4개 중 1개 끝남 · 진행 중 1 · 시작 전 2" });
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

  it("shows overdue schedules from previous days with the reason but not active or paused runs", () => {
    const now = Date.UTC(2026, 10, 20, 12);
    const old = new Date(now - 2 * 86_400_000).toISOString();
    const reason = "맡은 컴퓨터가 꺼져 있어요. 켜지면 실행돼요.";
    const row = (id: string, extra: Partial<RoutineRecord>) => ({ id, status: "enabled", next_due_at: old, overdue_reason: reason, ...extra }) as RoutineRecord;
    const rows = buildTodayRoutines([
      row("offline", {}), row("running", { in_flight_run_id: "run" }), row("paused", { status: "paused" }),
      row("grace", { next_due_at: new Date(now - 60_000).toISOString() }),
    ], now, tr);
    expect(rows.filter(item => item.chip === "밀림").map(item => [item.key, item.reason, item.at])).toEqual([
      ["offline:due", reason, Date.parse(old)],
    ]);
  });

  it("turns tracker buckets into bars and reads the auto-run pause", () => {
    const rows = buildUsageRows([
      { provider: "claude", buckets: [{ name: "7d", limit: 100, used: 83, remaining: 17, reset: 0 }, { name: "5h", limit: 100, used: 0, remaining: 100, reset: 0 }], stale: true, fetched_at: 1_795_033_577 },
      { provider: "github", buckets: [{ name: "core", limit: 5000, used: 3, remaining: 4997, reset: 0 }], stale: false },
    ], true);
    expect(rows.map((row) => [row.group, row.label, row.pct, row.measuredAt])).toEqual([
      ["Claude", "7일", 83, 1_795_033_577_000], ["Claude", "5시간", 0, 1_795_033_577_000],
    ]);
    expect(rows[0].stale).toBe(true);
    expect(autoPauseRule({ current: { dispatchRateLimitGateEnabled: true, dispatchRateLimitGateDangerPct: 90 }, defaults: {}, explicit_keys: [], key_metadata: {} })).toEqual({ enabled: true, pct: 90 });
    expect(autoPauseRule(null)).toBeNull();
  });

  it("reads the reset time and pace of every measured limit at any usage", () => {
    const fetched_at = 1_798_248_377;
    const day = 86_400;
    const bucket = (name: string, used: number, reset: number) => ({ name, limit: 100, used, remaining: 100 - used, reset });
    const rows = buildUsageRows([{ provider: "claude", stale: false, fetched_at, buckets: [
      bucket("7d", 25, 1_798_527_600),
      bucket("7d Fable", 60, fetched_at + 3.5 * day),
      bucket("7d Sonnet 5", 50, fetched_at + 3.5 * day),
      bucket("5h", 0, fetched_at + 18_000),
    ] }], true, fetched_at * 1000);
    expect(rows.map((row) => [row.label, row.expectedPct, usageDetail(row, null, tr, fetched_at * 1000)])).toEqual([
      ["7일", 54, "12/29 16:00 초기화"],
      ["7일 Fable", 50, "12/29 22:26 초기화"],
      ["7일 Sonnet 5", 50, "12/29 22:26 초기화"],
      ["5시간", null, "아직 시작 전"],
    ]);
  });

  it("orders whole accounts by live general weekly resets with quota left (#9307)", () => {
    const fetched_at = 1_798_248_377;
    const account = (profile_id: string, reset: number | null, used = 35) => ({
      provider: "claude", profile_id, stale: false, fetched_at,
      buckets: [{ name: "7d", limit: 100, used, remaining: 100 - used, reset }],
    });
    const soon = fetched_at + 300;
    const later = account("later", soon + 300);
    const next = account("next", soon);
    const short = { ...next.buckets[0], name: "5h", used: 100, remaining: 0 };
    const raw = [
      { ...account("stale", soon - 1), stale: true },
      account("missing", null), account("expired", fetched_at), account("full", soon - 1, 100),
      account("pending", fetched_at + 604800, 0),
      { ...later, buckets: [...later.buckets, { ...later.buckets[0], name: "7d Fable", reset: soon - 1 }] },
      { ...account("default", soon - 1), source_profile_id: "later" },
      { ...next, provider: "codex", buckets: [short, ...next.buckets] },
    ];
    const rows = buildUsageRows(raw, false, fetched_at * 1000);
    expect(rows.map((row) => row.group)).toEqual([
      "Codex · next", "Codex · next", "Claude · later · in use", "Claude · later · in use",
      "Claude · stale", "Claude · missing", "Claude · expired", "Claude · full", "Claude · pending",
    ]);
    expect(rows[0]).toMatchObject({ label: "5h", pct: 100 });
  });

  it("identifies each account when one provider has multiple usage profiles", () => {
    const bucket = { name: "5h", limit: 100, used: 35, remaining: 65, reset: 0 };
    const rows = buildUsageRows([
      { provider: "claude", profile_id: "main", buckets: [bucket], stale: false },
      { provider: "claude", profile_id: "default", buckets: [{ ...bucket, used: 91, remaining: 9 }], stale: false },
      { provider: "claude", profile_id: "work", buckets: [{ ...bucket, used: 12, remaining: 88 }], stale: true },
      { provider: "codex", profile_id: "default", buckets: [bucket], stale: false },
      { provider: "codex", profile_id: "copy", source_profile_id: "default", buckets: [bucket], stale: false },
    ], false);
    expect(rows.map(({ group, label, pct, stale }) => [group, label, pct, stale])).toEqual([
      ["Claude · main", "5h", 35, false],
      ["Claude · default", "5h", 91, false],
      ["Claude · work", "5h", 12, true],
      ["Codex · in use", "5h", 35, false],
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
