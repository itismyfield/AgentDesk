import { routineDefaults } from "../../../tests/routineDefaults";
import { describe, expect, it } from "vitest";
import type { RoutineRecord } from "../../api";
import type { TFunction } from "./model";
import {
  describeRoutinePurpose,
  describeRoutineSchedule,
  formatRelative,
  formatScheduleAbsolute,
  runSummaryLabel,
  sortRoutinesChronologically,
  statusTone,
  summarizeRoutineRunResult,
} from "./routineModel";

const koT: TFunction = (translations) => translations.ko;
const HOUR = 3_600_000;
// Local noon, so day boundaries do not depend on the test machine's time zone.
const NOW = new Date(2026, 10, 18, 12, 0, 0).getTime();
const iso = (offset: number) => new Date(NOW + offset).toISOString();

function routineFixture(
  patch: Partial<RoutineRecord> & Pick<RoutineRecord, "id" | "name">,
): RoutineRecord {
  return {
    agent_id: null,
    ...routineDefaults, script_ref: `${patch.id}.js`,
    status: "enabled",
    schedule: null,
    next_due_at: null,
    last_run_at: null,
    last_result: null,
    checkpoint: null,
    discord_thread_id: null,
    in_flight_run_id: null,
    created_at: "2026-05-17T00:00:00Z",
    updated_at: "2026-05-17T00:00:00Z",
    ...patch,
  };
}

const lastRun = (id: string, status: string, offset: number) => ({
  id: `${id}-run`,
  routine_id: id,
  status,
  action: null,
  turn_id: null,
  lease_expires_at: null,
  retry_count: 0, next_retry_at: null, attempts: [], run_spec: null, failure_incident: null,
  result_json: null,
  error: null,
  discord_log_status: null,
  discord_log_error: null,
  discord_message_id: null,
  discord_log_sections: null,
  started_at: iso(offset),
  finished_at: null,
  created_at: iso(offset),
  updated_at: iso(offset),
});

describe("routine schedule labels", () => {
  it("labels days relative to now and keeps 24h clocks", () => {
    expect(formatScheduleAbsolute(NOW + 2 * HOUR, NOW, "ko-KR", koT)).toBe("오늘 14:00");
    expect(formatScheduleAbsolute(NOW + 21 * HOUR, NOW, "ko-KR", koT)).toBe("내일 09:00");
    expect(formatScheduleAbsolute(NOW - 15 * HOUR, NOW, "ko-KR", koT)).toBe("어제 21:00");
    expect(formatScheduleAbsolute(NOW + 3 * 24 * HOUR, NOW, "ko-KR", koT)).toMatch(/^[월화수목금토일] 12:00$/);
    expect(formatScheduleAbsolute(NOW + 20 * 24 * HOUR, NOW, "ko-KR", koT)).toBe("12월 8일 12:00");
    expect(formatRelative(NOW + 2 * HOUR, "ko-KR", NOW)).toBe("2시간 후");
    expect(formatRelative(iso(-30 * 60_000), "en-US", NOW)).toBe("30 minutes ago");
  });
});

it("labels queued channel input without mistaking it for a delivered turn", () => {
  const run = { ...lastRun("channel", "succeeded", 0), action: "agent" };
  expect(runSummaryLabel(run, koT)).toBe("최근 성공");
  expect(runSummaryLabel({ ...run, result_json: { reason: "input_enqueued" } }, koT)).toBe("입력 적재됨");
  expect(runSummaryLabel({ ...run, status: "failed", result_json: { reason: "input_enqueued" } }, koT)).toBe("최근 실패");
});

describe("routine helpers", () => {
  it("sorts routines by next due time and keeps manual routines last", () => {
    const sorted = sortRoutinesChronologically([
      routineFixture({
        id: "manual",
        name: "Manual",
        next_due_at: null,
        last_run_at: "2026-05-17T03:00:00Z",
      }),
      routineFixture({
        id: "later",
        name: "Later",
        next_due_at: "2026-05-17T09:00:00Z",
      }),
      routineFixture({
        id: "soon",
        name: "Soon",
        next_due_at: "2026-05-17T05:00:00Z",
      }),
    ]);

    expect(sorted.map((routine) => routine.id)).toEqual([
      "soon",
      "later",
      "manual",
    ]);
  });

  it("uses the most recent last run as the tie-breaker", () => {
    const sorted = sortRoutinesChronologically([
      routineFixture({
        id: "old",
        name: "Old",
        next_due_at: "2026-05-17T05:00:00Z",
        last_run_at: "2026-05-16T01:00:00Z",
      }),
      routineFixture({
        id: "recent",
        name: "Recent",
        next_due_at: "2026-05-17T05:00:00Z",
        last_run_at: "2026-05-16T04:00:00Z",
      }),
    ]);

    expect(sorted.map((routine) => routine.id)).toEqual(["recent", "old"]);
  });

  it("renders common schedule strings as user-facing labels", () => {
    expect(describeRoutineSchedule("0 15 * * *", "ko")).toBe("매일 15:00");
    expect(describeRoutineSchedule("30 9 * * 1-5", "en")).toBe(
      "Weekdays 09:30",
    );
    expect(describeRoutineSchedule("@every 15m", "ko")).toBe("15분마다");
    expect(describeRoutineSchedule("0 */6 * * *", "ko")).toBe(
      "6시간마다 정각",
    );
    expect(describeRoutineSchedule("30 */4 * * *", "en")).toBe(
      "Every 4h at :30",
    );
    expect(describeRoutineSchedule("0,30 12-20 * * *", "ko")).toBe(
      "매일 12:00~20:30, 30분마다",
    );
    expect(describeRoutineSchedule("15,45 12-20 * * *", "ko")).toBe(
      "매일 12:15~20:45, 30분마다",
    );
    expect(describeRoutineSchedule("0 9 * * 0", "ko")).toBe(
      "매주 일요일 09:00",
    );
    expect(describeRoutineSchedule("0 10 * * 1", "ko")).toBe(
      "매주 월요일 10:00",
    );
    expect(describeRoutineSchedule(null, "en")).toBe("Manual run");
  });

  it("summarizes routine purpose from known routine families", () => {
    expect(
      describeRoutinePurpose(
        routineFixture({
          id: "janitor",
          name: "harness-worktree-janitor",
          script_ref: "local-worktree-gc.js",
        }),
        koT,
      ),
    ).toContain("worktree");
    expect(describeRoutinePurpose(routineFixture({ id: "kids", name: "kidsnote-daily", agent_id: "personal-obiseo" }), koT)).toBe("kidsnote daily");
  });

  it("keeps paused and detached routines neutral and running ones blue", () => {
    const tones = [
      routineFixture({ id: "on", name: "on" }),
      routineFixture({ id: "off", name: "off", status: "paused" }),
      routineFixture({ id: "cut", name: "cut", status: "detached" }),
      routineFixture({ id: "run", name: "run", status: "paused", in_flight_run_id: "r1" }),
    ].map(statusTone);
    expect(tones).toEqual(["success", "neutral", "neutral", "info"]);
  });

  it("summarizes known routine result fields without requiring raw JSON first", () => {
    const result = summarizeRoutineRunResult({
      status: "ok",
      outcome_summary: "성공 요약: 새 자동화 추천 후보 없음",
      decision_summary: "임계값 이하라 보류",
      scoring_summary: "scored=4, deduped=2",
      observation_count: 12,
      active_candidate_count: 3,
      recommendations_today: 1,
    });

    expect(result.structured).toBe(true);
    expect(result.summary).toBe("성공 요약: 새 자동화 추천 후보 없음");
    expect(result.notes).toContainEqual({
      key: "decision",
      value: "임계값 이하라 보류",
    });
    expect(result.notes).toContainEqual({
      key: "scoring",
      value: "scored=4, deduped=2",
    });
    expect(result.facts).toEqual(
      expect.arrayContaining([
        { key: "status", value: "ok", mono: false },
        { key: "observations", value: "12", mono: false },
        { key: "active_candidates", value: "3", mono: false },
        { key: "recommendations_today", value: "1", mono: false },
      ]),
    );
  });

  it("extracts agent completion previews and routing metadata", () => {
    const result = summarizeRoutineRunResult({
      status: "completed",
      agent_id: "codex",
      attempt_kind: "primary",
      turn_id: "turn-123456",
      duration_ms: 1234,
      assistant_message_preview: "자동화 후보는 보류합니다.\n근거가 부족합니다.",
    });

    expect(result.structured).toBe(true);
    expect(result.assistantPreview).toBe(
      "자동화 후보는 보류합니다.\n근거가 부족합니다.",
    );
    expect(result.facts).toEqual(
      expect.arrayContaining([
        { key: "status", value: "completed", mono: false },
        { key: "agent", value: "codex", mono: false },
        { key: "attempt", value: "primary", mono: false },
        { key: "turn", value: "turn-123456", mono: true },
        { key: "duration", value: "1.2s", mono: false },
      ]),
    );
  });

  it("falls back to raw preview for unknown JSON shapes", () => {
    const result = summarizeRoutineRunResult({
      nested: { value: true },
    });

    expect(result.structured).toBe(false);
    expect(result.summary).toBeNull();
    expect(result.rawPreview).toContain('"nested"');
  });
});
