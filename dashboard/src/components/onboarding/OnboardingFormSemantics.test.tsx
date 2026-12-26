// @vitest-environment happy-dom

import { createRef, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { Step1BotConnection } from "./Step1BotConnection";
import { Step3AgentSelection } from "./Step3AgentSelection";
import { Step4ChannelSetup } from "./Step4ChannelSetup";
import { Step5OwnerConfirm } from "./Step5OwnerConfirm";

const english = (_ko: string, en: string) => en;
const korean = (ko: string, _en: string) => ko;
const noop = () => undefined;
const asyncNoop = async () => undefined;

function render(element: ReactNode): HTMLDivElement {
  const container = document.createElement("div");
  container.innerHTML = renderToStaticMarkup(element);
  return container;
}

function renderStep1(tr = english): HTMLDivElement {
  return render(
    <Step1BotConnection
      actionRow=""
      commandBotInfo={null}
      commandReady={false}
      commandToken=""
      borderInput=""
      borderLight=""
      btnPrimary=""
      btnSecondary=""
      btnSmall=""
      providerBots={[
        { provider: "claude", token: "", botInfo: null },
        { provider: "codex", token: "", botInfo: null },
      ]}
      providerBotsReady={false}
      goToStep={noop}
      inputStyle=""
      makeInviteUrl={() => ""}
      notifyBotInfo={null}
      notifyToken=""
      permissions={{ command: "", provider: "", notify: "" }}
      setCommandToken={noop}
      setProviderBots={noop}
      setNotifyToken={noop}
      step1Checklist={[]}
      stepBox=""
      stepHeadingRef={createRef<HTMLHeadingElement>()}
      tr={tr}
      validateStep1={asyncNoop}
      validating={false}
    />,
  );
}

describe("onboarding form semantics", () => {
  it("names the required provider and command bots and shows what each bot is for", () => {
    const step = renderStep1();
    expect(step.querySelector("h2 + p")?.textContent).toContain("(Provider + Command)");
    const visible = Array.from(step.querySelectorAll("p"), (paragraph) => paragraph.textContent);
    expect(visible).toEqual(expect.arrayContaining([
      "Runs the AI sessions for your agents and posts their answers.",
      "Messages from this bot become agent input and start a turn. Agents use it to hand work to each other.",
      "Sends status and error notices only. Its messages never start a turn.",
    ]));
  });

  it("explains each blank token beside its input and exempts the optional bot", () => {
    const fields = renderStep1().querySelectorAll('input[type="password"]');
    for (const input of Array.from(fields).slice(0, 3)) {
      expect(input.getAttribute("aria-invalid")).toBe("true");
      expect(input.nextElementSibling?.id).toBe(input.getAttribute("aria-describedby"));
      expect(input.nextElementSibling?.textContent).toContain("token");
    }
    expect(fields[3].hasAttribute("aria-invalid")).toBe(false);
  });

  it("offers only registered providers, never the retired Gemini", () => {
    for (const tr of [english, korean]) {
      const step = renderStep1(tr);
      const labels = Array.from(step.querySelectorAll("button"), (button) => button.textContent?.trim());
      expect(labels).toEqual(expect.arrayContaining(["Claude", "Codex", "Antigravity"]));
      expect(step.innerHTML).not.toMatch(/gemini/i);
    }
  });

  it("shows how the bots connect above the bot token guide", () => {
    const koStep = renderStep1(korean);
    const banner = koStep.querySelector<HTMLElement>('[data-testid="step1-integration-flow"]');
    expect(banner).not.toBeNull();
    expect(banner?.textContent).toMatch(/^Discord.*AgentDesk 허브.*Claude · Codex · Antigravity/);
    expect(banner?.textContent).not.toContain("Data Analysis");
    const html = koStep.innerHTML;
    expect(html.indexOf('data-testid="step1-integration-flow"')).toBeLessThan(html.indexOf("봇 토큰을 얻는 방법"));
  });

  it("gives every token input a unique name and shared credential-manager hints", () => {
    const tokenInputs = Array.from(
      renderStep1().querySelectorAll<HTMLInputElement>('input[type="password"]'),
    );

    expect(tokenInputs.map((input) => input.getAttribute("aria-label"))).toEqual([
      "Provider bot 1 token",
      "Provider bot 2 token",
      "Command bot token",
      "Notification bot token (optional)",
    ]);
    for (const input of tokenInputs) {
      expect(input.getAttribute("autocomplete")).toBe("new-password");
      expect(input.getAttribute("autocapitalize")).toBe("none");
      expect(input.getAttribute("autocorrect")).toBe("off");
      expect(input.getAttribute("spellcheck")).toBe("false");
      expect(input.getAttribute("data-1p-ignore")).toBe("true");
    }

    const koreanLabels = Array.from(
      renderStep1(korean).querySelectorAll<HTMLInputElement>('input[type="password"]'),
      (input) => input.getAttribute("aria-label"),
    );
    expect(koreanLabels).toEqual([
      "AI 서비스 봇 1 토큰",
      "AI 서비스 봇 2 토큰",
      "커맨드 봇 토큰",
      "알림 봇 토큰 (선택)",
    ]);
  });

  it("names agent prompt and custom-agent fields from their rendered context", () => {
    const target = render(
      <Step3AgentSelection
        actionRow=""
        addCustomAgent={noop}
        agents={[
          {
            id: "reviewer",
            name: "검토자",
            nameEn: "Reviewer",
            description: "검토",
            descriptionEn: "Review",
            prompt: "Review carefully",
          },
        ]}
        borderInput=""
        btnPrimary=""
        btnSecondary=""
        btnSmall=""
        customDesc=""
        customDescEn=""
        customName=""
        customNameEn=""
        expandedAgent="reviewer"
        chooseAgentKind={asyncNoop}
        generateAiPrompt={asyncNoop}
        generatingPrompt={false}
        goToStep={noop}
        inputStyle=""
        labelStyle=""
        removeAgent={noop}
        selectTemplate={noop}
        selectedTemplate={null}
        setAgents={noop}
        setCustomDesc={noop}
        setCustomDescEn={noop}
        setCustomName={noop}
        setCustomNameEn={noop}
        setExpandedAgent={noop}
        step3Checklist={[]}
        stepBox=""
        stepHeadingRef={createRef<HTMLHeadingElement>()}
        tr={english}
      />,
    );

    expect(target.querySelector("textarea")?.getAttribute("aria-label")).toBe(
      "System prompt for Reviewer",
    );
    const kind = target.querySelector('[role="combobox"]');
    expect(kind?.getAttribute("aria-label")).toBe("Agent kind for Reviewer");
    expect(kind?.textContent).toBe("Default (keep existing)");
    const hint = kind?.getAttribute("aria-describedby");
    const hintText = Array.from(target.querySelectorAll("[id]")).find((element) => element.id === hint)?.textContent;
    expect(hintText).toContain("a secretary first acknowledges human requests, researches broadly, and asks before paying or sending");
    expect(hintText).toContain("Default keeps the existing kind");
    expect(
      Array.from(target.querySelectorAll<HTMLInputElement>('input[type="text"]'), (input) =>
        input.getAttribute("aria-label"),
      ),
    ).toEqual([
      "Agent name",
      "Brief description",
      "English name (optional)",
      "English description (optional)",
    ]);
  });

  it("names server and per-agent channel controls in both channel modes", () => {
    const commonProps = {
      actionRow: "",
      agents: [{ id: "reviewer", name: "Reviewer", description: "Review", prompt: "Review carefully", kind: "secretary" as const }],
      borderInput: "",
      btnPrimary: "",
      btnSecondary: "",
      channelAssignments: [
        {
          agentId: "reviewer",
          agentName: "Reviewer",
          recommendedName: "reviewer",
          channelId: "",
          channelName: "reviewer",
        },
      ],
      channelAssignmentsReady: true,
      goToStep: noop,
      guilds: [
        { id: "guild-1", name: "Primary", channels: [] },
        { id: "guild-2", name: "Secondary", channels: [] },
      ],
      hasSelectedGuild: true,
      inputStyle: "",
      labelStyle: "",
      selectedGuild: "guild-1",
      setChannelAssignments: noop,
      setSelectedGuild: noop,
      step4Checklist: [],
      stepBox: "",
      stepHeadingRef: createRef<HTMLHeadingElement>(),
      tr: english,
    };
    const selectedGuild = {
      id: "guild-1",
      name: "Primary",
      channels: [{ id: "channel-1", name: "existing", category_id: null }],
    };

    const selectMode = render(
      <Step4ChannelSetup {...commonProps} guild={selectedGuild} />,
    );
    for (const [tr, label, description] of [
      [english, "Secretary", "first acknowledges human requests"],
      [korean, "비서", "요청에 먼저 접수를 알리고"],
    ] as const) {
      const withKind = render(<Step4ChannelSetup {...commonProps} tr={tr} guild={selectedGuild} />);
      expect(withKind.textContent).toContain(label);
      expect(withKind.textContent).toContain(description);
      const defaults = render(<Step4ChannelSetup {...commonProps} agents={[]} tr={tr} guild={selectedGuild} />);
      expect(defaults.textContent).not.toContain(description);
    }
    expect(selectMode.querySelectorAll("select")).toHaveLength(0);
    expect(
      Array.from(selectMode.querySelectorAll('[role="combobox"]'), (select) =>
        select.getAttribute("aria-label"),
      ),
    ).toEqual(["Discord server", "Channel for Reviewer"]);

    const createMode = render(
      <Step4ChannelSetup {...commonProps} guild={undefined} />,
    );
    expect(
      createMode.querySelector('input[readonly]')?.getAttribute("aria-label"),
    ).toBe("Channel name for Reviewer");
  });

  it("names the owner identifier independently of its numeric placeholder", () => {
    const target = render(
      <Step5OwnerConfirm
        actionRow=""
        commandBotInfo={null}
        commandToken=""
        applySummary={[]}
        borderInput=""
        btnPrimary=""
        btnSecondary=""
        channelAssignments={[]}
        providerBots={[]}
        completing={false}
        completionChecklist={null}
        completionReady={false}
        confirmRerunOverwrite={false}
        goToStep={noop}
        guilds={[]}
        handleComplete={asyncNoop}
        hasExistingSetup={false}
        inputStyle=""
        notifyToken=""
        ownerId=""
        selectedGuild=""
        setConfirmRerunOverwrite={noop}
        setOwnerId={noop}
        step5Checklist={[]}
        stepBox=""
        stepHeadingRef={createRef<HTMLHeadingElement>()}
        tr={english}
      />,
    );

    expect(target.querySelector('input[type="text"]')?.getAttribute("aria-label")).toBe(
      "Owner Discord ID",
    );
  });
});
