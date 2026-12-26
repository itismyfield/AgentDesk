import { describe, expect, it, vi } from "vitest";

import {
  agentToServerDraft, readOnboardingDraft, writeOnboardingDraft,
  isMeaningfulOnboardingDraft,
  normalizeOnboardingDraft,
  pickPreferredOnboardingDraft,
  restoreServerDraftLocation,
  serverDraftToLocalDraft,
  type OnboardingDraft,
} from "./onboardingDraft";

function makeDraft(overrides: Partial<OnboardingDraft> = {}): OnboardingDraft {
  return {
    version: 1,
    updatedAtMs: 1,
    step: 1,
    engine: null,
    providerBots: [{ provider: "claude", token: "", botInfo: null }],
    commandToken: "",
    notifyToken: "",
    commandBotInfo: null,
    notifyBotInfo: null,
    providerStatuses: {},
    selectedTemplate: null,
    agents: [],
    customName: "",
    customDesc: "",
    customNameEn: "",
    customDescEn: "",
    expandedAgent: null,
    selectedGuild: "",
    channelAssignments: [],
    ownerId: "",
    hasExistingSetup: false,
    confirmRerunOverwrite: false,
    ...overrides,
  };
}

describe("onboardingDraft", () => {
  it("resumes browser drafts without credentials, approvals or old validation", () => {
    let stored = "";
    vi.stubGlobal("window", { localStorage: {
      getItem: () => stored, setItem: (_: string, value: string) => { stored = value; },
    } });
    try {
      const token = "temporary-value";
      writeOnboardingDraft(makeDraft({
        step: 3, confirmRerunOverwrite: true, commandToken: token, notifyToken: token,
        providerBots: [{ provider: "codex", token, botInfo: { valid: true } }],
        providerStatuses: { codex: { installed: true, logged_in: true } },
      }));
      expect(stored).not.toContain(token);
      expect(readOnboardingDraft()).toMatchObject({
        step: 3, confirmRerunOverwrite: false, commandToken: "", notifyToken: "",
        providerBots: [{ provider: "codex", token: "", botInfo: null }], providerStatuses: {},
      });
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("prefers the newer server draft when restoring", () => {
    const localDraft = makeDraft({
      updatedAtMs: 10,
      step: 2,
      providerBots: [{ provider: "claude", token: "local-token", botInfo: null }],
    });
    const serverDraft = serverDraftToLocalDraft({
      version: 1,
      updated_at_ms: 20,
      step: 4,
      engine: "rex",
      provider_bots: [{ provider: "codex", token: "server-token" }],
      command_token: "announce-token",
      selected_template: "operations",
      selected_guild: "guild-1",
      channel_assignments: [
        {
          agent_id: "adk-cdx",
          agent_name: "Dispatch Desk",
          recommended_name: "adk-cdx-cdx",
          channel_id: "1234",
          channel_name: "dispatch-room",
        },
      ],
    });

    const preferred = pickPreferredOnboardingDraft(localDraft, serverDraft);
    expect(preferred?.updatedAtMs).toBe(20);
    expect(normalizeOnboardingDraft(JSON.parse(JSON.stringify(preferred)))).toMatchObject({ engine: "rex" });
    expect(preferred?.providerBots[0]?.provider).toBe("codex");
    expect(preferred?.providerBots[0]?.token).toBe("server-token");
    expect(preferred?.channelAssignments[0]?.channelId).toBe("1234");
  });

  it("restores selected agent kinds while preserving omitted legacy choices", () => {
    const legacy = { id: "old", name: "Legacy", description: "", prompt: "Old prompt" };
    const raw = [legacy, { ...legacy, id: "secretary", kind: "secretary" as const, secretary_answers: ["대장", null] },
      { ...legacy, id: "clear", kind: "general" as const }];
    const restored = serverDraftToLocalDraft({ version: 1, agents: raw });
    expect(restored?.agents.map((agent) => agent.kind)).toEqual([undefined, "secretary", "general"]);
    expect(restored?.agents[0]).not.toHaveProperty("kind");
    const reloaded = normalizeOnboardingDraft(JSON.parse(JSON.stringify(restored)));
    expect(reloaded?.agents.map((agent) => agent.kind)).toEqual([undefined, "secretary", "general"]);
    expect(reloaded?.agents[0]).not.toHaveProperty("kind");
    const persisted = reloaded?.agents.map(agentToServerDraft);
    expect(persisted?.[1]).toHaveProperty("secretary_answers", ["대장", null]);
    expect(persisted?.map((agent) => agent.kind)).toEqual([undefined, "secretary", "general"]);
    expect(persisted?.[0]).not.toHaveProperty("kind");
    expect(serverDraftToLocalDraft({ version: 1, agents: persisted })?.agents).toEqual(restored?.agents);
  });

  it("does not treat status-only prefill as a meaningful draft", () => {
    expect(
      isMeaningfulOnboardingDraft(
        makeDraft({
          selectedGuild: "guild-1",
          ownerId: "42",
          hasExistingSetup: true,
        }),
      ),
    ).toBe(false);

    expect(
      isMeaningfulOnboardingDraft(
        makeDraft({
          step: 4,
          selectedGuild: "guild-1",
        }),
      ),
    ).toBe(true);
  });

  it("drops retired provider slots when restoring a saved draft", () => {
    const retired = [
      { provider: "qwen", token: "retired-qwen" },
      { provider: "opencode", token: "retired-opencode" },
    ];
    const active = { provider: "codex", token: "active-codex" };
    for (const [saved, expected] of [
      [retired, [{ provider: "claude", token: "", botInfo: null }]],
      [[retired[0], active, retired[1]], [{ ...active, botInfo: null }]],
    ]) {
      const stored = JSON.stringify({ version: 1, provider_bots: saved });
      expect(serverDraftToLocalDraft(JSON.parse(stored))?.providerBots).toEqual(expected);
    }
  });

  describe("restoreServerDraftLocation", () => {
    it("keeps credentials empty when only the redacted server draft is available", () => {
      const serverDraft = makeDraft({
        providerBots: [{ provider: "claude", token: "", botInfo: null }],
        commandToken: "",
      });

      const restored = restoreServerDraftLocation(serverDraft, { guild_id: "42", owner_id: null });

      expect(restored.providerBots[0].token).toBe("");
      expect(restored.commandToken).toBe("");
      expect(restored.selectedGuild).toBe("42");
    });
  });
});

it("migrates a saved local draft without losing provider bots or onboarding progress", () => {
  const legacyBots = [
    { provider: "codex", token: "first-value", botInfo: { valid: true, bot_id: "7" } },
    { provider: "claude", token: "second-value", botInfo: null },
  ];
  const saved = JSON.parse(JSON.stringify({
    version: 1, step: 4, updatedAtMs: 142, selectedGuild: "8",
    announceToken: "announce-value", commandBots: legacyBots,
  }));
  const migrated = normalizeOnboardingDraft(saved);
  expect(migrated).toMatchObject({
    version: 1, step: 4, updatedAtMs: 142, selectedGuild: "8",
    commandToken: "announce-value", providerBots: legacyBots,
  });
  expect(migrated).not.toHaveProperty("commandBots");
  expect(migrated).not.toHaveProperty("announceToken");
  expect(normalizeOnboardingDraft(JSON.parse(JSON.stringify(migrated)))).toEqual(migrated);
  expect(normalizeOnboardingDraft({ ...saved, providerBots: legacyBots.slice(1) })?.providerBots)
    .toMatchObject(legacyBots.slice(1));
});
