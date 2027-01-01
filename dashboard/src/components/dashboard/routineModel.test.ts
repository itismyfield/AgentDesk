import { routineDefaults } from "../../../tests/routineDefaults";
import { describe, expect, it } from "vitest";
import type { RoutineRecord } from "../../api";
import type { TFunction } from "./model";
import { skipReason, formatRelative, formatScheduleAbsolute, routineSchedule, runSummaryLabel, statusLabel, summarizeRoutineRunResult } from "./routineModel";

const koT: TFunction = (translations) => translations.ko;
const HOUR = 3_600_000;
const NOW = Date.parse("2026-11-18T12:00:00+09:00");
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

it("names the time zone when a schedule does not run on Seoul time", () => {
  const daily = (schedule_timezone: string, schedule = "0 9 * * *") => routineSchedule(routineFixture({ id: "r", name: "r", schedule, schedule_timezone }), "en");
  const seoul = daily("Asia/Seoul");
  expect(daily("America/New_York")).toBe(`${seoul} (America/New_York)`);
  expect(daily("America/New_York", "@every 5m")).toBe(daily("Asia/Seoul", "@every 5m"));
});

it("labels queued channel input without mistaking it for a delivered turn", () => {
  const run = { ...lastRun("channel", "succeeded", 0), action: "agent" };
  expect(runSummaryLabel(run, koT)).toBe("완료");
  expect(runSummaryLabel({ ...run, result_json: { reason: "input_enqueued" } }, koT)).toBe("보냄");
  expect(runSummaryLabel({ ...run, status: "failed", result_json: { reason: "input_enqueued" } }, koT)).toBe("실패");
});

describe("routine helpers", () => {
  it("explains detection skips in both run history and the latest result", () => {
    const run = lastRun("watch", "skipped", 0);
    const reason = "not_detected: exited 1";
    const row = routineFixture({ id: "watch", name: "밀린 결정 확인", last_run: run, last_result: reason });
    expect(skipReason(run, row, koT)).toBe("실행 조건에 맞는 항목을 찾지 못했어요");
    const history = (reason: string) => skipReason({ id: "past", result_json: { reason } }, row, koT);
    expect(history(reason)).toBe("실행 조건에 맞는 항목을 찾지 못했어요");
    expect(history("not_detected: timed_out none")).toBe("실행 조건을 확인하지 못했어요");
    expect(history("same_detection")).toBe("새로 감지된 내용이 없어요");
  });

  it("shows an unreachable watch until it can be reached", () => {
    const row = routineFixture({ id: "watch", name: "감시", last_result: "지금은 접속되지 않아요." });
    expect(statusLabel(row, koT)).toBe("지금은 접속되지 않아요");
    expect(statusLabel({ ...row, status: "paused" }, koT)).toBe("일시정지");
    expect(statusLabel({ ...row, last_result: "check_not_met" }, koT)).toBe("켜짐");
  });

  it("keeps a missing historical reason separate from the latest skip", () => {
    const run = lastRun("daily", "skipped", 0);
    const row = routineFixture({ id: "daily", name: "확인", last_run: run, last_result: "already_triggered_today" });
    expect(skipReason(run, row, koT)).toBe("오늘은 이미 실행했어요");
    expect(skipReason({ ...run, id: "past" }, row, koT)).toBe("기록된 사유를 확인할 수 없어요");
    expect(skipReason({ ...run, result_json: { reason: "before_daily_slot" } }, row, koT)).toContain("아직");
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
