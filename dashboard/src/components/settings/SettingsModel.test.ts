import { describe, expect, it } from "vitest";
import { applyText, configItems, defaultText, formatSettingValue, isResetValue, resolveCategory, runtimeItems, type ConfigEntry } from "./SettingsModel";
import { resettable } from "./SettingsViewLayout";

const ko = (text: string) => text;
const entry = (key: string, extra: Partial<ConfigEntry> = {}): ConfigEntry => ({
  key, category: "x", value: "1", label_ko: `${key} 이름`, label_en: key, restart_behavior: "persist-live-override", ...extra,
});

describe("settings catalog", () => {
  it("reads the category from the URL and maps old tab ids", () => {
    expect(resolveCategory(new URLSearchParams("category=connections"))).toBe("connections");
    const old = { general: "system", voice: "system", ai: "usage", providers: "usage", connections: "connections", connectors: "connections", onboarding: "connections", machine: "system" };
    for (const [id, category] of Object.entries(old)) expect(resolveCategory(new URLSearchParams(`settingsPanel=${id}`))).toBe(category);
    expect(resolveCategory(new URLSearchParams("category=nope"))).toBe("all");
  });

  it("labels runtime keys and compares saved values with defaults", () => {
    const items = runtimeItems({
      saved: { rateLimitStaleSec: 5, dispatchRateLimitGateEnabled: true },
      draft: { rateLimitStaleSec: 7, dispatchRateLimitGateEnabled: true },
      defaults: { rateLimitStaleSec: 3, dispatchRateLimitGateEnabled: true },
      changedKeys: new Set(["rateLimitStaleSec"]),
    }, true, true);
    expect(items[0]).toMatchObject({ label: "사용량 정보 유효 시간 (초)", saved: "5", draft: "7", overridden: true, input: "number" });
    expect(items[1]).toMatchObject({ input: "toggle", overridden: false, draft: null });
    expect(applyText(items[0], ko)).toBe("바로 · 재시작하면 기본값으로");
    expect(defaultText(items[0], ko)).toBe("3 · 서버 기본값");
  });

  it("resets a config value to its baseline", () => {
    const codex = (value: string) => configItems([entry("context_compact_percent_codex", { value, baseline: "70", override_active: value !== "70" })], {}, true)[0];
    const [changed, same] = [codex("80"), codex("70")];
    expect(changed).toMatchObject({ resetTo: "70", overridden: true });
    expect([isResetValue(changed, "70"), resettable(changed), resettable(same)]).toEqual([true, true, false]);
    expect(formatSettingValue("", changed, ko)).toBe("없음");
  });
});
