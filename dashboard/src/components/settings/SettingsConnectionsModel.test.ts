import { describe, expect, it } from "vitest";
import type { HealthResponse, OnboardingConnectionStatus } from "../../api/settingsRuntime";
import { buildConnectionSignalRows, connectionItems, connectionStatusRows, describeDegradedReason } from "./SettingsConnectionsModel";

const onboarding = {
  completed: true, bot_restart_required: false, agent_count: 1, agents: [], draft_available: false, setup_mode: "rerun" as const,
  resume_state: "none" as const, completion_state: null, partial_apply: false, retry_recommended: false,
  rerun_policy: null, bot_tokens: { provider: null, provider2: null, provider3: null, command: null, notify: null },
  bot_providers: { provider: null, provider2: null, provider3: null },
};
const tr = (ko: string) => ko;
const ready = <T,>(data: T) => ({ data, isError: false, isPending: false });
const bot = (name: string, connected: boolean) => ({
  name, connected, active_turns: 0, queue_depth: 0, sessions: 0, restart_pending: false, last_turn_at: null,
});

describe("connection status rows", () => {
  it("reports onboarding setup or live runtime health without false disconnected warnings", () => {
    const onboarded = connectionStatusRows(
      ready<OnboardingConnectionStatus>({ ...onboarding, guild_id: "1", owner_id: "2", bot_providers: { provider: "claude", provider2: "codex", provider3: null } }),
      ready<HealthResponse>({ status: "healthy", providers: [bot("claude", true), bot("codex", true)] }),
      tr,
    );
    expect(onboarded.map((row) => [row.key, row.value, row.tone])).toEqual([
      ["bot", "연결됨", "ok"], ["server", "연결됨", "ok"], ["owner", "설정됨", "ok"], ["ai", "Claude, Codex 사용 중", "ok"],
    ]);

    const runtimeLive = connectionStatusRows(
      ready<OnboardingConnectionStatus>({ ...onboarding, guild_id: null, owner_id: null }),
      ready<HealthResponse>({ status: "healthy", providers: [bot("claude", true), bot("codex", true)] }),
      tr,
    );
    expect(runtimeLive.map((row) => [row.key, row.value, row.tone])).toEqual([
      ["bot", "연결됨", "ok"], ["server", "연결됨 · 봇 2개 가동", "ok"], ["owner", "서버 설정 기준 운영 중", "ok"], ["ai", "Claude, Codex 사용 중", "ok"],
    ]);
  });

  it("flags missing setup and disconnected bots, and never claims success when unknown", () => {
    const rows = connectionStatusRows(
      ready<OnboardingConnectionStatus>({ ...onboarding, guild_id: null, owner_id: null }),
      ready<HealthResponse>({ status: "degraded", providers: [bot("claude", true), bot("codex", false)] }),
      tr,
    );
    expect(rows.map((row) => row.tone)).toEqual(["warn", "warn", "warn", "warn"]);
    expect(rows[0].value).toBe("연결 끊김: Codex");

    const unknown = connectionStatusRows({ data: undefined, isError: true, isPending: false }, { data: undefined, isError: false, isPending: true }, tr);
    const limited = connectionStatusRows(ready<OnboardingConnectionStatus>({ ...onboarding, guild_id: "1", owner_id: "2" }), ready<HealthResponse>({ status: "healthy", publicOnly: "forbidden" }), tr);
    expect([limited[0].value, limited[0].tone]).toEqual(["이 기기에서는 확인할 수 없어요", "unknown"]);
    expect(unknown.map((row) => [row.value, row.tone])).toEqual([
      ["확인 중…", "unknown"], ["확인하지 못했어요", "unknown"], ["확인하지 못했어요", "unknown"], ["확인하지 못했어요", "unknown"],
    ]);
  });

  it("hides only the provider reasons a metric row already shows", () => {
    const rows = buildConnectionSignalRows({
      status: "unhealthy",
      deferred_hooks: 50,
      providers: [{ name: "claude", connected: false }],
      queue_depth: 2,
      degraded_reasons: [
        "provider:claude:disconnected", "provider:claude:deferred_hooks_backlog:50", "provider:codex:native_boot_refused",
        "provider:claude:pending_queue_depth:2", "provider:claude:restart_pending", "provider:claude:reconcile_failed",
        "provider:claude:recovering_channels:1", "provider:claude:disconnected:unknown", "gateway_standby",
      ],
    } as HealthResponse, true);
    expect(rows.map((row) => row.rawKey).sort()).toEqual([
      "deferred_hooks", "provider:codex:native_boot_refused", "provider_disconnects", "pending_queue",
      "provider:claude:restart_pending", "provider:claude:reconcile_failed", "provider:claude:recovering_channels:1",
      "provider:claude:disconnected:unknown", "gateway_standby",
    ].sort());
  });

  it("aggregates identical degraded labels into a single signal row with joined rawKey tooltip", () => {
    expect(describeDegradedReason("db_slow", true)).toBe("데이터베이스 응답 지연");
    const health: HealthResponse = {
      status: "degraded",
      degraded_reasons: [
        "tui_o:unresolved:1491250000180000000",
        "tui_o:unresolved:1491250000180000001",
      ],
    };
    const signalRows = buildConnectionSignalRows(health, true);
    expect(signalRows).toEqual([
      expect.objectContaining({
        label: "TUI 출력 확인 필요",
        count: 2,
        rawKey: "tui_o:unresolved:1491250000180000000, tui_o:unresolved:1491250000180000001",
      }),
    ]);
    const items = connectionItems(
      {
        statusRows: [],
        health: ready(health),
        retention: { data: undefined, isError: false, isPending: true },
        connectors: { data: undefined, isError: false, isPending: true },
      },
      tr,
      true,
    );
    expect(items[0].status?.notes).toEqual([
      expect.objectContaining({
        title: "TUI 출력 확인 필요",
        count: 2,
        tooltip: "tui_o:unresolved:1491250000180000000, tui_o:unresolved:1491250000180000001",
      }),
    ]);
  });
});
