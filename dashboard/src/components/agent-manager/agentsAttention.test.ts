import { afterEach, describe, expect, it, vi } from "vitest";
import type { Agent } from "../../types";
import { buildAttention } from "./agentsAttention";

const NOW = Date.parse("2026-11-23T12:00:00Z");
const tr = (ko: string) => ko;
const agent = (id: string, extra: object = {}) => ({ id, name: id, name_ko: id, status: "working", ...extra }) as Agent;

afterEach(() => vi.useRealTimers());

describe("buildAttention", () => {
  it("identifies stuck turns per agent", () => {
    vi.useFakeTimers({ now: NOW });
    const rows = buildAttention({
      agents: [agent("ada", { visual_status_code: "stuck-suspect" }), agent("luna"), agent("nova")],
      tr,
    });
    expect(rows.map(({ agent: { id }, reasons }) => [id, reasons.map((reason) => reason.key)])).toEqual([
      ["ada", ["stuck:ada"]],
    ]);
    expect(rows[0].reasons[0]).toMatchObject({ chip: "멈춤 의심" });
  });

  it("surfaces a looping turn in attention reasons before stuck fallback", () => {
    vi.useFakeTimers({ now: NOW });
    const turns = new Map([
      [
        "ada",
        {
          status: "working",
          started_at: "2026-11-23T11:55:00Z",
          updated_at: "2026-11-23T11:59:00Z",
          provider: "claude",
          current_tool_line: "Read src/lib.rs",
          tool_events: Array.from({ length: 4 }, () => ({
            kind: "tool",
            status: "success",
            tool_name: "Read",
            summary: "src/lib.rs",
          })),
        },
      ],
    ]);
    const rows = buildAttention({
      agents: [agent("ada", { visual_status_code: "stuck-suspect" })],
      turns,
      tr,
    });
    expect(rows).toHaveLength(1);
    expect(rows[0].reasons[0].chip).toBe("같은 일 반복");
    expect(rows[0].reasons[0].detail).toContain("Read: 같은 호출을 4번");
  });
});
