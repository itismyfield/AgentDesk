import { describe, expect, it } from "vitest";
import {
  getDangerousConfigKeys,
  getDangerousConfigLabel,
  isDangerousConfigKey,
} from "./settingsDangerousConfig";

describe("settingsDangerousConfig", () => {
  it("detects only dangerous edits", () => {
    expect(
      getDangerousConfigKeys({
        rateLimitStaleSec: "300",
        context_clear_percent: "95",
      }),
    ).toEqual(["context_clear_percent"]);
  });

  it("narrows known dangerous keys", () => {
    expect(isDangerousConfigKey("context_clear_percent")).toBe(true);
    expect(isDangerousConfigKey("pm_decision_gate_enabled")).toBe(false);
    expect(isDangerousConfigKey("server_port")).toBe(false);
  });

  it("returns localized labels and falls back to the raw key", () => {
    expect(getDangerousConfigLabel("context_clear_percent", true)).toBe("컨텍스트 초기화 기준");
    expect(getDangerousConfigLabel("context_clear_percent", false)).toBe("Context clear threshold");
    expect(getDangerousConfigLabel("unknown_key", true)).toBe("unknown_key");
  });
});
