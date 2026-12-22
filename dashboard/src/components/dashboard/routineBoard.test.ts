import { routineDefaults } from "../../../tests/routineDefaults";
import { describe, expect, it } from "vitest";
import type { RoutineRecord } from "../../api";
import { buildRoutineBoard, buildRoutineDistinguishers } from "./routineBoard";
import type { TFunction } from "./model";

const koT: TFunction = (translations) => translations.ko;
const NOW = Date.parse("2026-12-01T01:20:00Z");
const MINUTE = 60_000;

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

const lastRun = (status: string, startedAt: string) => ({ status, started_at: startedAt }) as RoutineRecord["last_run"];
const board = (routines: RoutineRecord[], now = NOW) => buildRoutineBoard(routines, now, "ko", koT);
const today = (patch: Partial<RoutineRecord>, now = NOW) => board([routineFixture({ id: "r", name: "r", ...patch })], now).rows[0]?.days[0] ?? [];

describe("routine board", () => {
  it("covers seven Korean days from today and marks the weekend", () => {
    const { days, nowMin } = board([], Date.parse("2026-12-01T15:30:00Z"));
    expect(nowMin).toBe(30);
    expect(days.map((day) => `${day.weekday} ${day.date}`)).toEqual(["수 12/2", "목 12/3", "금 12/4", "토 12/5", "일 12/6", "월 12/7", "화 12/8"]);
    expect(days.map((day) => day.weekend)).toEqual([false, false, false, true, true, false, false]);
  });

  it("orders active routines by clock time and leaves out paused, detached and manual ones", () => {
    const { rows } = board([
      routineFixture({ id: "late", name: "late", schedule: "0 19 * * *" }),
      routineFixture({ id: "early", name: "early", schedule: "30 6 * * *", agent_id: "personal-obiseo" }),
      routineFixture({ id: "paused", name: "paused", schedule: "0 8 * * *", status: "paused" }),
      routineFixture({ id: "cut", name: "cut", schedule: "0 8 * * *", status: "detached" }),
      routineFixture({ id: "manual", name: "manual" }),
    ]);
    expect(rows.map((row) => row.id)).toEqual(["early", "late"]);
    expect(rows[0]).toMatchObject({ agent: "원비서", schedule: "매일 06:30" });
    expect(rows.map((row) => row.days.map((bars) => bars[0].label))).toEqual([Array(7).fill("06:30"), Array(7).fill("19:00")]);
  });

  it("reads weekday, list, range and step fields", () => {
    const { rows } = board([
      routineFixture({ id: "weekdays", name: "weekdays", schedule: "0 15 * * 1-5" }),
      routineFixture({ id: "sunday", name: "sunday", schedule: "0 9 * * 7" }),
      routineFixture({ id: "date", name: "date", schedule: "0 10 3,20 * *" }),
      routineFixture({ id: "broken", name: "broken", schedule: "0 99 * * *" }),
    ]);
    const daysOf = (id: string) => rows.find((row) => row.id === id)?.days.flatMap((bars, index) => (bars.length ? [index] : []));
    expect(daysOf("weekdays")).toEqual([0, 1, 2, 3, 6]);
    expect(daysOf("sunday")).toEqual([5]);
    expect(daysOf("date")).toEqual([2]);
    expect(daysOf("broken")).toBeUndefined();
  });

  it("draws close runs as one bar with its rhythm and keeps far ones apart", () => {
    expect(today({ schedule: "15,45 12-20 * * *" })).toMatchObject([{ startMin: 735, endMin: 1245, count: 18, label: "12:15–20:45", repeat: "30분마다" }]);
    expect(today({ schedule: "0 */2 * * *" })).toMatchObject([{ label: "00:00–22:00", repeat: "2시간마다" }]);
    expect(today({ schedule: "0 9,18 * * *" }).map((bar) => [bar.label, bar.repeat])).toEqual([["09:00", null], ["18:00", null]]);
    expect(today({ schedule: "0,10,40 9 * * *" })).toMatchObject([{ count: 3, repeat: "3회" }]);
  });

  it("adds the server's next run once, on its own day, and drops runs seven days away", () => {
    const same = board([routineFixture({ id: "r", name: "r", schedule: "0 15 * * *", next_due_at: "2026-12-01T06:00:00.463Z" })]);
    expect(same.rows[0].days[0]).toHaveLength(1);
    const later = board([routineFixture({ id: "r", name: "r", next_due_at: "2026-12-02T14:55:00Z" })]);
    expect(later.rows[0].days.map((bars) => bars.map((bar) => bar.label))).toEqual([[], ["23:55"], [], [], [], [], []]);
    expect(board([routineFixture({ id: "r", name: "r", next_due_at: "2026-12-08T01:20:00Z" })]).rows).toEqual([]);
  });

  it("tells past, upcoming, running and failed runs apart", () => {
    const states = (patch: Partial<RoutineRecord>) => today(patch).map((bar) => [bar.label, bar.state]);
    expect(states({ schedule: "0 9,18 * * *" })).toEqual([["09:00", "past"], ["18:00", "upcoming"]]);
    expect(states({ schedule: "0 9 * * *", last_run: lastRun("failed", "2026-12-01T00:00:20Z") })).toEqual([["09:00", "failed"]]);
    expect(states({ schedule: "0 9 * * *", last_run: lastRun("failed", "2026-11-30T00:00:20Z") })).toEqual([["09:00", "past"]]);
    expect(states({ schedule: "0 18 * * *", in_flight_run_id: "x", last_run: lastRun("running", new Date(NOW - 5 * MINUTE).toISOString()) }))
      .toEqual([["10:15", "running"], ["18:00", "upcoming"]]);
  });

  it("marks only the run that failed inside a merged bar", () => {
    const [bar] = today({ schedule: "*/30 * * * *", last_run: lastRun("failed", "2026-12-01T00:00:20Z") });
    expect(bar).toMatchObject({ count: 48, state: "upcoming", mark: { minute: 540, state: "failed" } });
    expect(today({ schedule: "0 8,9 * * *", last_run: lastRun("failed", "2026-12-01T00:22:00Z") })).toMatchObject([{ label: "08:00–09:00", mark: { minute: 562 } }]);
  });

  it("draws interval and named-weekday schedules and nothing before the next run or after the end", () => {
    expect(today({ schedule: "@every 30m", next_due_at: "2026-12-01T01:30:00Z" })).toMatchObject([{ label: "10:30–23:30", repeat: "30분마다" }]);
    expect(today({ schedule: "every 6 h", next_due_at: "2026-12-01T03:00:00Z" }).map((bar) => bar.label)).toEqual(["12:00", "18:00"]);
    expect(today({ schedule: "every 15 minutes", next_due_at: "2026-12-01T01:30:00Z" })).toMatchObject([{ label: "10:30–23:45", repeat: "15분마다" }]);
    expect(today({ schedule: "@every 90s", next_due_at: "2026-12-01T01:30:20Z" })).toMatchObject([{ label: "10:30–23:58", repeat: "90초마다" }]);
    const labels = (patch: Partial<RoutineRecord>) => board([routineFixture({ id: "r", name: "r", ...patch })]).rows[0]?.days.map((bars) => bars.length);
    expect(labels({ schedule: "0 9 * * MON-FRI" })).toEqual([1, 1, 1, 1, 0, 0, 1]);
    expect(labels({ schedule: "0 12 * * *", next_due_at: "2026-12-03T03:00:00Z" })).toEqual([0, 0, 1, 1, 1, 1, 1]);
    expect(labels({ schedule: "0 12 * * *", next_due_at: "2026-12-01T03:00:00Z", expires_at: "2026-12-02T00:00:00Z" })).toEqual([1, 0, 0, 0, 0, 0, 0]);
    expect(today({ schedule: null, next_due_at: "2026-12-01T06:00:00Z", expires_at: "2026-12-01T05:00:00Z" })).toEqual([]);
  });

  it("gives each agent its own mark and tells same-purpose routines apart", () => {
    const { rows } = board([
      routineFixture({ id: "a", name: "queue-stability-alpha", schedule: "0 9 * * *", agent_id: "personal-obiseo" }),
      routineFixture({ id: "b", name: "queue-stability-beta", schedule: "0 10 * * *", agent_id: "personal-yobiseo" }),
    ]);
    expect(rows.map((row) => row.agent)).toEqual(["원비서", "지비서"]);
    expect(rows[0].mark).not.toBe(rows[1].mark);
    expect(rows.map((row) => row.title.split(" · ")[0])).toEqual(["alpha", "beta"]);
  });

  it("extracts differing name tokens for routines that share the same purpose", () => {
    const pair = buildRoutineDistinguishers([
      "daily-briefing-alpha-ag",
      "daily-briefing-beta-ag",
    ]);
    expect(pair.get("daily-briefing-alpha-ag")).toBe("alpha");
    expect(pair.get("daily-briefing-beta-ag")).toBe("beta");

    const partial = buildRoutineDistinguishers([
      "sync-alpha-daily",
      "sync-beta-daily",
      "sync-alpha-weekly",
    ]);
    expect(partial.get("sync-alpha-daily")).toBe("alpha-daily");
    expect(partial.get("sync-beta-daily")).toBe("beta");
    expect(partial.get("sync-alpha-weekly")).toBe("weekly");
  });
});
