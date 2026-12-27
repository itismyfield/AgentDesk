import { describe, expect, it } from "vitest";

import { buildSetupBody, validateWizardStep, type WizardDraft } from "./setupWizardHelpers";

function draftFixture(overrides: Partial<WizardDraft> = {}): WizardDraft {
  return {
    agentId: "adk-researcher",
    name: "Researcher",
    nameKo: "리서처",
    provider: "claude",
    channelId: "123456789012345678",
    promptTemplatePath: "~/.adk/release/config/agents/_shared.prompt.md",
    promptContent: "",
    skillsText: "",
    cronEnabled: false,
    cronSpec: "0 9 * * 1-5",
    ...overrides,
  };
}

describe("validateWizardStep", () => {
  it("rejects an invalid agent_id", () => {
    const result = validateWizardStep(
      "role",
      draftFixture({ agentId: "!!" }),
      "create",
    );
    expect(result.valid).toBe(false);
    expect(result.errors[0]).toMatch(/agent_id/);
  });

  it("rejects a non-numeric channel id", () => {
    const result = validateWizardStep(
      "discord",
      draftFixture({ channelId: "not-a-number" }),
      "create",
    );
    expect(result.valid).toBe(false);
    expect(result.errors[0]).toMatch(/channel_id/);
  });
});

describe("buildSetupBody / buildDuplicateBody", () => {
  it("trims agent_id and skills", () => {
    const body = buildSetupBody(
      draftFixture({ agentId: "  spaced-id  ", skillsText: " a ,b \n c " }),
      true,
    );
    expect(body.agent_id).toBe("spaced-id");
    expect(body.skills).toEqual(["a", "b", "c"]);
    expect(body.dry_run).toBe(true);
  });

  it("propagates the dry_run flag", () => {
    const body = buildSetupBody(draftFixture(), false);
    expect(body.dry_run).toBe(false);
  });
});
