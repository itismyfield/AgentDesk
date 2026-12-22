import { routineDefaults } from "./routineDefaults";
// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { beginAuthentication } from "../src/api/authState";
import { ToastProvider } from "../src/components/common/overlay/ToastProvider";
import type { TFunction } from "../src/components/dashboard/model";
import ReceiptWidget from "../src/components/dashboard/ReceiptWidget";
import { buildScheduledRunsModel, RoutinesTimelineWidget } from "../src/components/dashboard/RoutinesTimelineWidget";
import SettingsView from "../src/components/SettingsView";
import StatsPageView from "../src/components/StatsPageView";
import DailyTokenCompositionChart from "../src/components/stats/DailyTokenCompositionChart";
import { StatsAccountLimits } from "../src/components/stats/StatsAccountLimits";
import { StatsSummaryGrid } from "../src/components/stats/StatsSummaryCards";
import { dailySeries } from "../src/components/stats/statsModel";

const TOKEN = "slice4-test-token";
const koT: TFunction = (m) => m.ko;

type Handler = (init: RequestInit) => { status?: number; body: unknown };
let routes: Record<string, Handler> = {};
let calls: Array<{ key: string; body?: unknown }> = [];
let root: Root | undefined;
let container: HTMLDivElement | undefined;

function serve(table: Record<string, Handler>) {
  routes = table;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init: RequestInit = {}) => {
      const cleanUrl = String(url);
      const key = `${(init.method ?? "GET").toUpperCase()} ${cleanUrl}`;
      calls.push({ key, body: typeof init.body === "string" && init.body ? JSON.parse(init.body) : undefined });
      const reply = routes[key]?.(init) ?? { body: {} };
      return new Response(JSON.stringify(reply.body), { status: reply.status ?? 200 });
    }),
  );
}

async function settle(rounds = 8) {
  for (let i = 0; i < rounds; i += 1) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
}

async function render(element: ReactNode) {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root!.render(element);
  });
  await settle();
  return container;
}

function typeInto(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
  input.dispatchEvent(new Event("change", { bubbles: true }));
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  if (!("ResizeObserver" in window)) {
    vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} unobserve() {} });
  }
  calls = [];
  beginAuthentication(TOKEN);
});

afterEach(async () => {
  await act(async () => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  beginAuthentication(null);
  vi.unstubAllGlobals();
});

describe("Slice 4 — Stats: one-click Claude account switch, account labels, BreakdownChart & KpiChart defaultIndex", () => {
  it("shows server labels, sorts measured spare accounts ahead of unmeasured ones, maps 7d Fable, and switches by slot", async () => {
    let activeNum = 1;
    serve({
      "GET /api/claude-accounts": () => ({
        body: {
          hostname: "node-alpha",
          fetchedAt: new Date().toISOString(),
          accounts: [
            {
              number: 1,
              label: "#1",
              active: activeNum === 1,
              usage: {
                fiveHour: { pct: 98, resetsAt: new Date(Date.now() + 3600_000).toISOString() },
                sevenDay: { pct: 85, resetsAt: new Date(Date.now() + 86400_000).toISOString() },
                "7d Fable": { pct: 64, resetsAt: new Date(Date.now() + 86400_000).toISOString() },
              },
            },
            {
              number: 2,
              label: "#2",
              active: activeNum === 2,
              usage: null,
            },
            {
              number: 3,
              label: "#3",
              active: activeNum === 3,
              usage: { fiveHour: { pct: 18 }, sevenDay: { pct: 25 } },
            },
          ],
        },
      }),
      "POST /api/claude-accounts/switch": (init) => {
        const parsed = JSON.parse(String(init.body)) as { account: string };
        activeNum = Number(parsed.account);
        return { body: { status: "ok", switched: true, to: activeNum } };
      },
    });

    const view = await render(<StatsAccountLimits t={koT} locale="ko-KR" allowSwitch />);

    expect(view.textContent).toContain("#1 · 사용 중");
    expect(view.querySelector("[data-testid='stats-claude-mask-toggle']")).toBeNull();
    expect(view.textContent).toContain("7일 상위 모델 (Fable)");
    expect(view.textContent).toContain("비활성 슬롯 · 전환하거나 새로고침하면 측정돼요");

    // Measured spare account (#3, 25%) sorts ahead of unmeasured account (#2, null -> Infinity)
    const switchButtons = Array.from(view.querySelectorAll("button[data-testid^='stats-claude-switch-']"))
      .map((el) => el.getAttribute("data-testid"));
    expect(switchButtons).toEqual(["stats-claude-switch-3", "stats-claude-switch-2"]);

    const switchBtn = view.querySelector<HTMLButtonElement>("[data-testid='stats-claude-switch-3']")!;
    await act(async () => switchBtn.click());
    expect(view.querySelector("[data-testid='stats-claude-switch-confirm']")?.textContent).toContain("#3");
    const confirmBtn = view.querySelector<HTMLButtonElement>("[data-testid='stats-claude-switch-submit']")!;
    await act(async () => confirmBtn.click());
    await settle();

    const switchCalls = calls.filter((c) => c.key === "POST /api/claude-accounts/switch");
    expect(switchCalls).toHaveLength(1);
    expect(switchCalls[0].body).toEqual({ account: "3" });
    expect(view.textContent).toContain("#3 · 사용 중");
    expect(view.querySelector("[data-testid='stats-claude-switch-feedback']")?.textContent).toContain("계정 #3로 전환했어요.");
  });

  it("renders BreakdownChart for daily token composition, passes defaultIndex to KpiChart, and uses v3 KitPrimitives in ReceiptWidget", async () => {
    serve({
      "GET /api/receipt?period=month": () => ({
        body: {
          period_label: "이번 달",
          period_start: "2026-11-01",
          period_end: "2026-11-24",
          models: [{ model: "claude-4", display_name: "Claude Sonnet", total_tokens: 24000, cost: 1.25, provider: "claude" }],
          subtotal: 1.5,
          cache_discount: 0.25,
          total: 1.25,
          stats: { total_messages: 12, total_sessions: 3 },
          providers: [{ provider: "claude", tokens: 24000, percentage: 100 }],
          agents: [],
        },
      }),
    });

    const daily = [
      { date: "2026-11-23", input_tokens: 1000, output_tokens: 500, cache_read_tokens: 2000, cache_creation_tokens: 300, total_tokens: 3800, cost: 0.42 },
      { date: "2026-11-24", input_tokens: 2200, output_tokens: 900, cache_read_tokens: 4100, cache_creation_tokens: 400, total_tokens: 7600, cost: 0.88 },
    ];

    const view = await render(
      <div>
        <StatsSummaryGrid
          t={koT}
          numberFormatter={new Intl.NumberFormat("ko-KR")}
          localeTag="ko-KR"
          rangeDays={7}
          summary={{
            total_tokens: 11400,
            total_cost: 1.3,
            cache_discount: 0.2,
            active_days: 2,
            average_daily_tokens: 5700,
            total_messages: 12,
            total_sessions: 3,
            peak_day: { date: "2026-11-24", total_tokens: 7600, cost: 0.88 },
          }}
          daily={daily}
          loading={false}
          failed={false}
          tokenMomentumDelta={null}
          cacheSavingsDelta={null}
        />
        <DailyTokenCompositionChart t={koT} daily={daily} series={dailySeries((m) => m.ko)} />
        <ReceiptWidget t={koT} />
      </div>,
    );

    expect(view.querySelector(".aui-breakdown-chart")).not.toBeNull();
    const reading = view.querySelector("[data-testid='stats-summary-total-tokens'] .aui-kpi-chart-reading")!;
    expect(reading.getAttribute("data-visible")).toBe("true");
    expect(reading.querySelector(".aui-kpi-chart-reading-content")?.textContent).toContain("7.6K");
    expect(view.textContent).toContain("토큰 영수증");
    expect(view.textContent).toContain("$1.25");
  });

  it("renders distinct linear Y-axis ticks on MeteringChart for billion-token peaks", async () => {
    const { MeteringChart } = await import("../src/kit/pro/metering-chart");
    const { formatTokens } = await import("../src/components/stats/statsModel");
    const view = await render(
      <MeteringChart
        title="Daily tokens"
        days={[
          { label: "11-23", total: 1.4e9 },
          { label: "11-24", total: 2.7e9 },
        ]}
        format={formatTokens}
      />,
    );
    const yLabels = Array.from(view.querySelectorAll(".aui-metering-chart-y span"), (el) => el.textContent);
    expect(yLabels).toEqual(["3.0B", "2.0B", "1.0B", "0"]);
  });
});

describe("Slice 4 — Routines: v3 ScheduledRuns board + one-click POST /api/routines/{id}/run-now", () => {
  it("excludes >=7d routines from ScheduledRuns reserved cells and handles completed/failed run-now outcomes", async () => {
    const baseNow = Date.parse("2026-11-24T03:00:00Z");
    const model = buildScheduledRunsModel(
      [
        {
          id: "rt-far",
          agent_id: "ops",
          ...routineDefaults, script_ref: "far.js",
          name: "far-routine",
          status: "enabled",
          schedule: "0 9 15 * *",
          next_due_at: new Date(baseNow + 10 * 86_400_000).toISOString(),
          last_run_at: null,
          last_result: null,
          checkpoint: null,
          discord_thread_id: null,
          in_flight_run_id: null,
          created_at: "2026-11-01T00:00:00Z",
          updated_at: "2026-11-24T00:00:00Z",
        },
      ],
      baseNow,
      "ko",
      koT,
    );
    expect(model.tasks[0]?.reserved).toBeUndefined();

    let nextOutcome = "completed";
    serve({
      "GET /api/routines": () => ({
        body: {
          routines: [
            {
              id: "rt-briefing",
              agent_id: "fixture-owner",
              script_ref: "morning-briefing.js",
              name: "morning-briefing",
              status: "enabled",
              schedule: "0 9 * * *",
              next_due_at: new Date(Date.now() + 7200_000).toISOString(),
              last_run_at: null,
              last_result: "어제 브리핑 완료",
              checkpoint: null,
              discord_thread_id: null,
              in_flight_run_id: null,
              created_at: "2026-11-01T00:00:00Z",
              updated_at: "2026-11-24T00:00:00Z",
            },
          ],
        },
      }),
      "GET /api/routines/rt-briefing/runs?limit=8": () => ({ body: { runs: [] } }),
      "POST /api/routines/rt-briefing/run-now": () => ({ body: { outcome: { status: nextOutcome, error: nextOutcome === "failed" ? "script exit 1" : null } } }),
    });

    const view = await render(
      <ToastProvider>
        <RoutinesTimelineWidget t={koT} localeTag="ko-KR" language="ko" />
      </ToastProvider>,
    );

    expect(view.querySelector(".aui-scheduled-runs")).not.toBeNull();
    const rowRunBtn = view.querySelector<HTMLButtonElement>("[data-testid='routine-run-now-rt-briefing']")!;
    await act(async () => rowRunBtn.click());
    await settle();
    expect(calls.filter((c) => c.key === "POST /api/routines/rt-briefing/run-now")).toHaveLength(1);
    expect(document.body.textContent).toContain("morning-briefing 루틴을 바로 실행했어요.");

    nextOutcome = "failed";
    await act(async () => view.querySelector<HTMLButtonElement>("[data-testid='routine-row-rt-briefing']")!.click());
    await settle();
    const detailRunBtn = view.querySelector<HTMLButtonElement>("[data-testid='routine-detail-run-now']")!;
    await act(async () => detailRunBtn.click());
    await settle();
    expect(document.body.textContent).toContain("morning-briefing 실행이 실패로 끝났어요: script exit 1");
  });
});

describe("Slice 4 — Settings: live runtime health truth and one flat catalog", () => {
  it("suppresses false disconnected warnings, opens details in place, stays quiet on ready connectors, and searches every category", async () => {
    serve({
      "GET /api/settings/config": () => ({
        body: {
          entries: [
            { key: "context_compact_percent", value: "80", baseline: "70", baseline_source: "hardcoded", override_active: true, category: "context", label_ko: "압축 기준", label_en: "Compact threshold", restart_behavior: "persist-live-override" },
            { key: "server_port", value: "8791", baseline: "8791", baseline_source: "yaml", category: "system", label_ko: "서버 포트", label_en: "Server port", editable: false, restart_behavior: "config-only" },
          ],
        },
      }),
      "GET /api/settings/runtime-config": () => ({
        body: {
          current: {
            dispatchRateLimitGateEnabled: true,
            rateLimitStaleSec: 180,
          },
          defaults: {
            dispatchRateLimitGateEnabled: true,
            rateLimitStaleSec: 300,
          },
        },
      }),
      "GET /api/onboarding/status": () => ({
        body: { guild_id: null, owner_id: null, bot_providers: {} },
      }),
      "GET /api/health/detail": () => ({
        body: {
          status: "healthy",
          version: "2.4.1",
          db: true,
          dashboard: true,
          deferred_hooks: 0,
          queue_depth: 0,
          watcher_count: 0,
          recovery_duration: 0,
          degraded_reasons: [],
          startup_degraded_reasons: [],
          providers: [
            { name: "claude", connected: true, active_turns: 1, queue_depth: 0, sessions: 3, restart_pending: false, last_turn_at: null },
            { name: "codex", connected: true, active_turns: 0, queue_depth: 0, sessions: 2, restart_pending: false, last_turn_at: null },
          ],
        },
      }),
      "GET /api/settings/operator-connectors": () => ({
        body: {
          connectors: [
            {
              id: "obsidian_agent_prompts",
              name: "Obsidian prompts",
              state: "ready",
              optional: true,
              env_var: "AGENTDESK_OBSIDIAN_PROMPTS",
              source: "/srv/vault",
              reason: null,
              detail: "",
              setup_actions: [],
              capabilities: ["prompts"],
            },
          ],
          summary: { ready: 1, skipped: 0, missing_config: 0, missing_path: 0, missing_provider: 0, invalid_config: 0, invalid: 0, total: 1, core_runtime_blocking: false },
        },
      }),
      "GET /api/settings/prompt-manifest-retention": () => ({
        body: { enabled: true, retention_days: 30, restart_required_for_config_changes: true, total_stored_bytes: 1024, layer_count: 4, truncated_count: 0 },
      }),
      "GET /api/agents": () => ({ body: { agents: [] } }),
    });

    const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const view = await render(
      <QueryClientProvider client={queries}>
        <MemoryRouter>
          <SettingsView isKo={true} language="ko" theme="dark" onSaveSettings={vi.fn()} />
        </MemoryRouter>
      </QueryClientProvider>,
    );

    expect(view.textContent).not.toContain("아직 연결하지 않았어요");
    expect(view.textContent).not.toContain("아직 고르지 않았어요");

    const row = (key: string) => view.querySelector<HTMLElement>(`[data-testid="setting-row-${key}"]`);
    const toggle = (key: string) => row(key)!.querySelector<HTMLButtonElement>("button[aria-expanded]")!;
    expect(row("rateLimitStaleSec")).not.toBeNull();
    expect(row("context_compact_percent")!.textContent).toContain("기본값과 다름 (70)");
    expect(row("server_port")!.textContent).toContain("설정 파일에서만 바꿔요");
    expect(row("server_port")!.querySelector("input")).toBeNull();

    expect(view.querySelector("[data-testid='settings-inline-details']")).toBeNull();
    expect(toggle("obsidian_agent_prompts").getAttribute("aria-expanded")).toBe("false");
    await act(async () => toggle("obsidian_agent_prompts").click());
    expect(toggle("obsidian_agent_prompts").getAttribute("aria-expanded")).toBe("true");
    const details = view.querySelectorAll("[data-testid='settings-inline-details']");
    expect(details).toHaveLength(1);
    expect(details[0].textContent).toContain("/srv/vault");
    expect(details[0].querySelector("[role='alert']")).toBeNull();

    const connections = view.querySelector<HTMLButtonElement>("[data-testid='settings-category-connections']")!;
    await act(async () => connections.click());
    expect(row("rateLimitStaleSec")).toBeNull();
    expect(row("obsidian_agent_prompts")).not.toBeNull();

    const searchInput = view.querySelector<HTMLInputElement>("[data-testid='settings-search-input']")!;
    await act(async () => typeInto(searchInput, "rateLimitStaleSec"));
    await settle(2);
    expect(view.querySelector("[data-testid='setting-row-rateLimitStaleSec']")).not.toBeNull();
  });

  it("defers /api/skills/* calls on StatsPageView mount and isolates skill errors from top-level stats banner", async () => {
    let failSkillRanking = true;
    serve({
      "GET /api/token-analytics?period=7d": () => ({
        body: {
          period: "7d",
          period_label: "최근 7일",
          days: 7,
          generated_at: "2026-11-26T00:00:00Z",
          summary: {
            total_tokens: 12000,
            total_cost: 2.5,
            cache_discount: 0.4,
            total_messages: 10,
            total_sessions: 2,
            active_days: 3,
            average_daily_tokens: 4000,
            peak_day: { date: "2026-11-26", total_tokens: 6000, cost: 1.2 },
          },
          receipt: {
            period_label: "최근 7일",
            period_start: "2026-11-20",
            period_end: "2026-11-26",
            models: [],
            subtotal: 2.9,
            cache_discount: 0.4,
            total: 2.5,
            stats: { total_messages: 10, total_sessions: 2 },
            providers: [],
            agents: [{ agent: "adk-cc", tokens: 12000, cost: 2.5, percentage: 100 }],
          },
          daily: [
            { date: "2026-11-26", input_tokens: 3000, output_tokens: 1000, cache_read_tokens: 7000, cache_creation_tokens: 1000, total_tokens: 12000, cost: 2.5 },
          ],
          heatmap: [],
        },
      }),
      "GET /api/claude-accounts": () => ({ body: { accounts: [] } }),
      "GET /api/settings/runtime-config": () => ({ body: { current: {}, defaults: {} } }),
      "GET /api/receipt?period=month": () => ({
        body: { period_label: "이번 달", period_start: "2026-11-01", period_end: "2026-11-26", models: [], subtotal: 0, cache_discount: 0, total: 0, stats: { total_messages: 0, total_sessions: 0 }, providers: [], agents: [] },
      }),
      "GET /api/skills/catalog": () => ({
        body: { catalog: [{ name: "agent-browser", description: "Browser CLI", desc_ko: "브라우저 자동화" }] },
      }),
      "GET /api/skills/ranking?window=7d&limit=16": () =>
        failSkillRanking
          ? { status: 400, body: { error: "skill query rejected" } }
          : { body: { window: "7d", overall: [{ skill_name: "agent-browser", skill_desc_ko: "브라우저 자동화", calls: 9, last_used_at: 0 }], byAgent: [] } },
    });

    const view = await render(
      <MemoryRouter>
        <StatsPageView settings={{ companyName: "ADK", ceoName: "CEO", language: "ko", theme: "dark" }} />
      </MemoryRouter>,
    );

    // Cold start makes 0 /api/skills/* requests
    expect(calls.some((c) => c.key.includes("/api/skills/"))).toBe(false);
    expect(view.querySelector("[data-testid='stats-skill-load-button']")).not.toBeNull();

    // Request skill usage -> first attempt fails with 500, isolated inside SkillUsageCard
    const loadBtn = view.querySelector<HTMLButtonElement>("[data-testid='stats-skill-load-button']")!;
    await act(async () => loadBtn.click());
    await settle();

    expect(calls.some((c) => c.key.includes("/api/skills/ranking"))).toBe(true);
    expect(view.textContent).not.toContain("일부 통계를 불러오지 못했어요.");
    expect(view.querySelector("[data-testid='stats-skill-error']")?.textContent).toContain("스킬 랭킹을 불러오지 못했습니다.");

    // Retry succeeds and renders skill row
    failSkillRanking = false;
    const retryBtn = view.querySelector<HTMLButtonElement>("[data-testid='stats-skill-retry-button']")!;
    await act(async () => retryBtn.click());
    await settle();

    expect(view.querySelector("[data-testid='stats-skill-error']")).toBeNull();
    expect(view.textContent).toContain("agent-browser");
    expect(view.textContent).toContain("이 기간 9회 호출");
  });
});
