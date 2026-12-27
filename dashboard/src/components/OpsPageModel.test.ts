import { describe, expect, it } from "vitest";

import { buildSignalCards, describeDegradedReason, publicOnlyHealthNote } from "./OpsPageModel";

describe("describeDegradedReason", () => {
  it("hides channel ids and session internals behind readable labels", () => {
    expect(describeDegradedReason("tui_o:boundary_pending:1512374896552000000", true)).toBe("TUI 출력 마무리 대기");
    expect(describeDegradedReason("tui_o:cleanup_retired:1476011523204000000", true)).toBe("끝난 TUI 출력 정리 대기");
    expect(describeDegradedReason("tui_o:spool_full", true)).toBe("TUI 출력 경보");
    expect(
      describeDegradedReason("turn_presence_unknown:codex:adk-dashboard:session_identity_unresolved:exact_canonical_mismatch:1:11328", true),
    ).toBe("adk-dashboard 응답 상태 확인 불가 (codex)");
    expect(describeDegradedReason("brand_new_reason:1234567890123", false)).toBe("brand new reason");
  });
});

describe("public-only health", () => {
  it("shows no zero-valued signal cards and explains why detail is missing", () => {
    const tr = (ko: string) => ko;
    expect(buildSignalCards({ status: "healthy", publicOnly: "forbidden" }, true)).toEqual([]);
    expect(publicOnlyHealthNote({ status: "healthy", publicOnly: "forbidden" }, tr)).toContain("서버가 도는 맥");
    expect(publicOnlyHealthNote({ status: "healthy", publicOnly: "failed" }, tr)).toContain("요약만");
    expect(publicOnlyHealthNote({ status: "healthy" }, tr)).toBeNull();
  });

  it("reports actual connected provider ratio instead of claiming disconnected providers are connected", () => {
    const cards = buildSignalCards(
      {
        status: "degraded",
        providers: ["claude", "codex", "gemini"].map((name) => ({
          name,
          connected: false,
          active_turns: 0,
          queue_depth: 0,
          sessions: 0,
          restart_pending: false,
          last_turn_at: null,
        })),
      },
      true,
    );
    const connectivity = cards.find((c) => c.key === "connected_providers");
    expect(connectivity?.rawValue).toBe(0);
    expect(connectivity?.note).toBe("AI 서비스 0/3개 연결");
  });
});
