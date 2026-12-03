import { expect, it } from "vitest";
import { accountLimits, claudeWindowLabel } from "./StatsAccountLimits";
import { msg } from "./statsModel";

const t = (messages: ReturnType<typeof msg>) => messages.ko;

it("keys each account window apart, explains unmeasured slots, uses server labels, and maps Fable", () => {
  expect(claudeWindowLabel("7d Fable", t)).toBe("7일 상위 모델 (Fable)");
  const rows = accountLimits({
    accounts: [
      { number: 2, label: "#2", usage: { fiveHour: null, sevenDay: { pct: 99.6, resetsAt: "2026-11-23T02:30:00Z" } } },
      { number: 5, label: "#5", active: true },
    ],
  }, t, Date.parse("2026-11-23T00:00:00Z"));
  expect(rows.map((row) => [row.group, row.label, row.used, row.detail])).toEqual([
    ["#2", "5시간", null, "최근 호출 없음 · 첫 요청 후 집계돼요"],
    ["#2", "7일", 100, "2시간 30분 후 초기화"],
    ["#5 · 사용 중", "5시간", null, "최근 호출 없음 · 첫 요청 후 집계돼요"],
    ["#5 · 사용 중", "7일", null, "최근 호출 없음 · 첫 요청 후 집계돼요"],
  ]);
});
