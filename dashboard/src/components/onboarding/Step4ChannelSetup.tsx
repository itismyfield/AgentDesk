import type { AgentDef, SelectableOnboardingGuild as Guild } from "../onboardingDraft";
import type { Dispatch, RefObject, SetStateAction } from "react";

import { Select } from "../../kit/free/select-clean";
import { Cap, cn } from "../common/KitPrimitives";
import type { ChannelAssignment } from "../onboardingDraft";
import { SELECT_TOKEN_CLASS } from "../settings/SettingsPrimitives";
import {
  ChecklistPanel,
  secretaryDescription,
  StepIntro,
  type ChecklistItem,
} from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;

interface Step4ChannelSetupProps {
  actionRow: string;
  agents: AgentDef[];
  borderInput: string;
  btnPrimary: string;
  btnSecondary: string;
  channelAssignments: ChannelAssignment[];
  channelAssignmentsReady: boolean;
  goToStep: (step: number) => void;
  guild: Guild | undefined;
  guilds: Guild[];
  hasSelectedGuild: boolean;
  inputStyle: string;
  labelStyle: string;
  selectedGuild: string;
  setChannelAssignments: Dispatch<SetStateAction<ChannelAssignment[]>>;
  setSelectedGuild: Dispatch<SetStateAction<string>>;
  step4Checklist: ChecklistItem[];
  stepBox: string;
  stepHeadingRef: RefObject<HTMLHeadingElement | null>;
  tr: Tr;
}

export function Step4ChannelSetup({
  actionRow,
  agents,
  borderInput,
  btnPrimary,
  btnSecondary,
  channelAssignments,
  channelAssignmentsReady,
  goToStep,
  guild,
  guilds,
  hasSelectedGuild,
  inputStyle,
  labelStyle,
  selectedGuild,
  setChannelAssignments,
  setSelectedGuild,
  step4Checklist,
  stepBox,
  stepHeadingRef,
  tr,
}: Step4ChannelSetupProps) {
  return (
    <div className={stepBox}>
      <StepIntro headingRef={stepHeadingRef} title={tr("채널 정하기", "Channel Setup")}>
        {tr(
          "에이전트마다 쓸 Discord 채널을 골라 주세요. 있는 채널을 쓰거나 새로 만들 수 있어요.",
          "Configure real Discord channels for each agent. Reuse existing channels or create new ones from the recommended names.",
        )}
      </StepIntro>

      {guilds.length === 1 ? (
        <div className="flex min-w-0 items-center justify-between gap-4 text-[13.5px] leading-5">
          <span className={labelStyle}>{tr("Discord 서버", "Discord Server")}</span>
          <span className="min-w-0 text-[var(--fg)] [overflow-wrap:anywhere]">{guilds[0].name}</span>
        </div>
      ) : guilds.length > 1 ? (
        <Select
          id="onboarding-discord-guild"
          label={tr("Discord 서버", "Discord Server")}
          aria-label={tr("Discord 서버", "Discord server")}
          size="lg"
          className={`${SELECT_TOKEN_CLASS} w-full`}
          value={selectedGuild}
          error={!selectedGuild && tr("채널을 연결할 서버를 골라 주세요.", "Choose a server for these channels.")}
          placeholder={tr("서버 선택", "Select server")}
          onChange={(value) => setSelectedGuild(value)}
          options={[
            { value: "", label: tr("서버 선택", "Select server") },
            ...guilds.map((item) => ({ value: item.id, label: item.name })),
          ]}
        />
      ) : (
        <div className="rounded-[var(--r-sm)] bg-[var(--warn-soft)] px-3 py-2.5 text-[13px] leading-5 break-keep text-[var(--warn-fg)]">
          {tr(
            "커맨드 봇이 아직 서버에 없거나 토큰을 검증하지 않았어요. 첫 단계로 돌아가 봇을 초대해 주세요.",
            "The command bot is not invited to any server yet, or token validation is incomplete. Go back to Step 1 and finish the invite before continuing.",
          )}
        </div>
      )}

      {channelAssignments.length > 0 ? (
        <div className="border-t border-[var(--line-soft)]">
          {channelAssignments.map((assignment, index) => {
            const kind = agents.find((agent) => agent.id === assignment.agentId)?.kind;
            return (
              <div key={assignment.agentId} className="grid min-w-0 grid-cols-1 items-center gap-x-4 gap-y-1.5 border-b border-[var(--line-soft)] py-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,1.4fr)]">
                <div className="min-w-0 [overflow-wrap:anywhere]">
                  <span className="text-[13.5px] leading-5 font-medium text-[var(--fg)]">{assignment.agentName}</span>
                  <Cap className="block leading-[18px]">
                    {kind === "secretary" ? tr("비서", "Secretary") : kind === "general" ? tr("일반", "General") : tr("기존 종류 유지 (새 에이전트: 일반)", "Keep existing kind (new: General)")}
                    {kind === "secretary" ? ` · ${secretaryDescription(tr)}` : null}
                  </Cap>
                </div>
                {guild && guild.channels.length > 0 ? (
                  <Select
                    aria-label={tr(
                      `${assignment.agentName} 채널`,
                      `Channel for ${assignment.agentName}`,
                    )}
                    size="lg"
                    className={`${SELECT_TOKEN_CLASS} w-full min-w-0`}
                    value={assignment.channelId}
                    onChange={(nextChannelId) => {
                      const channel = guild.channels.find((candidate) => candidate.id === nextChannelId);
                      setChannelAssignments((current) => {
                        const copy = [...current];
                        copy[index] = {
                          ...assignment,
                          channelId: nextChannelId,
                          channelName: channel?.name || assignment.recommendedName,
                        };
                        return copy;
                      });
                    }}
                    options={[
                      {
                        value: "",
                        label: tr(`새 채널: #${assignment.recommendedName}`, `New: #${assignment.recommendedName}`),
                      },
                      ...guild.channels.map((channel) => ({
                        value: channel.id,
                        label: `#${channel.name}`,
                      })),
                    ]}
                  />
                ) : (
                  <input
                    type="text"
                    aria-label={tr(
                      `${assignment.agentName} 채널 이름`,
                      `Channel name for ${assignment.agentName}`,
                    )}
                    value={assignment.channelName || assignment.recommendedName}
                    readOnly
                    className={inputStyle}
                    style={{ borderColor: borderInput }}
                    placeholder={assignment.recommendedName}
                  />
                )}
              </div>
            );
          })}
          <Cap className="block pt-2.5 leading-[18px] break-keep">
            {guild
              ? tr("‘새 채널’을 고르면 설정을 마칠 때 커맨드 봇이 채널을 만들어요.", "Selecting \"New\" makes the command bot create that channel automatically during onboarding.")
              : tr("서버를 고르면 있는 채널에 이을 수 있어요.", "Once a server is selected, each recommended channel can be linked to an existing channel or created as a new one.")}
          </Cap>
        </div>
      ) : null}

      <ChecklistPanel title={tr("확인할 것", "Checklist")} items={step4Checklist} />

      <div className={actionRow}>
        <button type="button" onClick={() => goToStep(3)} className={cn(btnSecondary, "mr-auto")}>
          {tr("이전", "Back")}
        </button>
        <button type="button" onClick={() => goToStep(5)} disabled={!hasSelectedGuild || !channelAssignmentsReady} className={btnPrimary}>
          {tr("다음", "Next")}
        </button>
      </div>
    </div>
  );
}
