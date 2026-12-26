import { describe, expect, it } from "vitest";
import {
  expectedRateLimitPct,
  formatRateLimitResetLabel,
  normalizeMiniRateLimitProviderLabel,
  transformRLProviders,
} from "./MiniRateLimitBarModel";

describe("MiniRateLimitBar model helpers", () => {
  it("normalizes provider labels for compact cards", () => {
    expect(normalizeMiniRateLimitProviderLabel("gemini")).toBe("Gemini");
  });

  it("drops unsupported providers without measurable buckets but keeps stale measurable rows", () => {
    const rows = transformRLProviders([
      {
        provider: "antigravity",
        buckets: [],
        stale: false,
        unsupported: true,
        reason: "No Antigravity rate-limit telemetry source is implemented yet.",
      },
      {
        provider: "gemini",
        buckets: [{ name: "1h", limit: 100, used: 92, remaining: 8, reset: 1_700_000_600 }],
        stale: false,
      },
      {
        provider: "antigravity",
        buckets: [{ name: "1h", limit: 50, used: 10, remaining: 40, reset: 1_700_000_600 }],
        stale: true,
        unsupported: true,
        reason: "Rendering last known measurable bucket until live telemetry lands.",
      },
    ]);

    expect(rows).toHaveLength(2);
    expect(rows[0]?.provider).toBe("Gemini");
    expect(rows[0]?.buckets[0]).toMatchObject({
      label: "1h",
      utilization: 92,
      level: "warning",
    });
    expect(rows[1]).toMatchObject({
      provider: "Antigravity",
      stale: true,
      unsupported: true,
      reason: "Rendering last known measurable bucket until live telemetry lands.",
    });
    expect(rows[1]?.buckets[0]).toMatchObject({
      label: "1h",
      utilization: 20,
      level: "normal",
    });
  });

  it("treats negative usage sentinels as unknown utilization", () => {
    const rows = transformRLProviders([
      {
        provider: "gemini",
        buckets: [{ name: "rpm", limit: 15, used: -1, remaining: -1, reset: 0 }],
        stale: false,
      },
    ]);

    expect(rows[0]?.buckets[0]).toMatchObject({
      label: "rpm",
      utilization: null,
      level: "normal",
    });
  });

  it("keeps 5h/7d bucket labels and reads the elapsed share of each window", () => {
    const nowMs = Date.UTC(2026, 5, 25, 0, 0, 0);
    const rows = transformRLProviders(
      [
        {
          provider: "claude",
          buckets: [
            {
              name: "5h",
              limit: 100,
              used: 50,
              remaining: 50,
              reset: Math.floor((nowMs + 3_600_000) / 1000),
            },
            {
              name: "7d",
              limit: 100,
              used: 25,
              remaining: 75,
              reset: Math.floor((nowMs + 86_400_000) / 1000),
            },
          ],
          stale: false,
        },
      ],
      { nowMs },
    );

    expect(rows[0]?.buckets[0]).toMatchObject({
      label: "5h",
      utilization: 50,
      expectedUtilization: 80,
    });
    expect(rows[0]?.buckets[1]).toMatchObject({
      label: "7d",
      utilization: 25,
      expectedUtilization: 86,
    });
  });

  it("formats reset text with absolute time and relative distance", () => {
    const nowMs = Date.UTC(2026, 5, 25, 0, 0, 0);
    const label = formatRateLimitResetLabel(nowMs + 90 * 60_000, true, nowMs);

    expect(label).toContain("초기화");
    expect(label).toContain("1시간 30분 후");
  });

  it("has no expected share for unknown windows or windows that have not started", () => {
    const nowMs = Date.UTC(2026, 5, 25, 0, 0, 0);
    const resetAtMs = nowMs + 5 * 3_600_000;

    expect(expectedRateLimitPct({ label: "requests", resetAtMs }, nowMs)).toBeNull();
    expect(expectedRateLimitPct({ label: "5h", resetAtMs }, nowMs)).toBeNull();
    expect(expectedRateLimitPct({ label: "7d Gemini", resetAtMs }, nowMs)).toBe(97);
  });

  it("names the tracker's Opus window after the Fable limit it measures", () => {
    const [row] = transformRLProviders([
      { provider: "claude", buckets: [{ name: "7d Opus", limit: 100, used: 0, remaining: 100, reset: 0 }], stale: false },
    ]);
    expect(row?.buckets[0]?.label).toBe("7d Fable");
  });
});
