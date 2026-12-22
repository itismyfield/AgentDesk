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
  it("names the required provider and command bots and shows what each of the three bots is for", () => {
    expect(renderStep1().querySelector("h2 + p")?.textContent).toContain("(Provider + Command)");
    const purposes = (tr: typeof english) => ["provider", "command", "notify"].map((key) =>
      renderStep1(tr).querySelector(`[data-testid="step1-${key}-bot-purpose"]`)?.textContent);
    expect(purposes(english)).toEqual([
      "Agents receive messages and post their answers as this bot.",
      "Messages from this bot become agent input and start a turn. Used for agent-to-agent requests and channel setup.",
      "Notifications only. Messages from this bot never start an agent turn.",
    ]);
    expect(purposes(korean)[1]).toContain("에이전트 입력이 되어 턴을 시작합니다");
  });

  it("offers only registered providers, never the retired Gemini", () => {
    for (const tr of [english, korean]) {
      const step = renderStep1(tr);
      const labels = Array.from(step.querySelectorAll("button"), (button) => button.textContent?.trim());
      expect(labels).toEqual(expect.arrayContaining(["Claude", "Codex"]));
      expect(step.innerHTML).not.toMatch(/gemini/i);
    }
  });

  it("renders the IntegrationFlow banner above the bot token guide", () => {
    const koStep = renderStep1(korean);
    const banner = koStep.querySelector<HTMLElement>('[data-testid="step1-integration-flow"]');
    expect(banner).not.toBeNull();
    expect(banner?.querySelector('.aui-integration-flow[role="img"]')).not.toBeNull();
    expect(banner?.textContent).toContain("Discord");
    expect(banner?.textContent).toContain("AgentDesk");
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
      "프로바이더 봇 1 토큰",
      "프로바이더 봇 2 토큰",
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
        borderLight=""
        btnPrimary=""
        btnSecondary=""
        btnSmall=""
        customDesc=""
        customDescEn=""
        customName=""
        customNameEn=""
        expandedAgent="reviewer"
        generateAiPrompt={asyncNoop}
        generatingPrompt={false}
        goToStep={noop}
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
      borderInput: "",
      borderLight: "",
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
        borderLight=""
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
        onComplete={noop}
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
