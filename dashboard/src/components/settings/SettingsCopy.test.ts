import { describe, expect, it } from "vitest";
import { connectorReason, connectorSetupSteps, providerDisplayName, usageBucketLabel } from "./SettingsCopy";

const ko = (text: string) => text;
const en = (_ko: string, text: string) => text;

describe("settings copy", () => {
  it("spells out usage windows instead of 5h / 7d shorthand", () => {
    expect(usageBucketLabel("5h", ko)).toBe("5시간 한도");
    expect(usageBucketLabel("7d", ko)).toBe("7일 한도");
    expect(usageBucketLabel("7d Fable", ko)).toBe("7일 한도 · 상위 모델 (Fable)");
    expect(usageBucketLabel("7일 Fable", ko)).toBe("7일 한도 · 상위 모델 (Fable)");
    expect(usageBucketLabel("7d Fable", en)).toBe("7-day limit · frontier model (Fable)");
    expect(usageBucketLabel("monthly", ko)).toBe("monthly");
  });

  it("names providers and connector problems in plain words", () => {
    expect(providerDisplayName("claude")).toBe("Claude");
    expect(providerDisplayName("custom")).toBe("custom");
    expect(connectorReason("missing_path", ko)).toBe("지정한 폴더가 없어요.");
    expect(connectorReason("something_new", ko)).toBe("something_new");
  });

  it("writes connector setup steps in Korean and keeps the server's steps otherwise", () => {
    const folder = { id: "obsidian_agent_prompts", state: "missing_path", reason: "missing_path", env_var: "AGENTDESK_OBSIDIAN_AGENTS_SRC", source: "/vault/prompts", setup_actions: ["Create the configured directory: /vault/prompts"] };
    expect(connectorSetupSteps(folder, true)).toEqual({
      steps: ["지정한 폴더를 만드세요: /vault/prompts", "AGENTDESK_OBSIDIAN_AGENTS_SRC를 지우거나 이미 있는 폴더로 바꾸세요."],
      translated: true,
    });
    expect(connectorSetupSteps(folder, false)).toEqual({ steps: folder.setup_actions, translated: false });
    const unknown = { ...folder, reason: "something_new" };
    expect(connectorSetupSteps(unknown, true)).toEqual({ steps: folder.setup_actions, translated: false });
  });
});
