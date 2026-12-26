import { expect, it } from "vitest";
import { accountLimits } from "./StatsAccountLimits";
import { msg } from "./statsModel";

const t = (messages: ReturnType<typeof msg>) => messages.ko;

it("groups usage windows by the server label and explains unmeasured slots", () => {
  const rows = accountLimits({
    accounts: [
      { number: 2, label: "#2", usage: { fiveHour: null, sevenDay: { pct: 99.6, resetsAt: "2026-11-23T02:30:00Z" } } },
      { number: 5, label: "#5", active: true },
      { number: 7, label: "#7", usage: null },
    ],
  }, t, Date.parse("2026-11-23T00:00:00Z"));
  expect(rows.map((row) => [row.name, row.reason, row.windows.map((window) => [window.label, window.pct, window.note])])).toEqual([
    ["5번", "최근 호출 없음 · 첫 요청 후 집계돼요", []],
    ["2번", null, [["5시간", null, "최근 호출 없음 · 첫 요청 후 집계돼요"], ["7일", 100, "2시간 30분 후 초기화"]]],
    ["7번", "쓰지 않는 계정 · 전환하거나 새로고침하면 측정돼요", []],
  ]);
});

it("puts the account in use first, then spare accounts with the most room", () => {
  const usage = (five: number, seven: number) => ({ fiveHour: { pct: five }, sevenDay: { pct: seven } });
  const rows = accountLimits({
    accounts: [
      { number: 1, label: "#1", usage: null },
      { number: 2, label: "#2", usage: usage(10, 90) },
      { number: 3, label: "#3", usage: usage(18, 25) },
      { number: 4, label: "#4", active: true, usage: usage(98, 85) },
    ],
  }, t, 0);
  expect(rows.map((row) => row.name)).toEqual(["4번", "3번", "2번", "1번"]);
});
