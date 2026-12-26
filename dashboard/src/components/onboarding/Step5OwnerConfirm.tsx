import type { Dispatch, RefObject, SetStateAction } from "react";

import {
  clearOnboardingDraft,
  type BotInfo,
  type ChannelAssignment,
  type ProviderBotEntry,
} from "../onboardingDraft";
import { Cap, cn } from "../common/KitPrimitives";
import { DetailItem, DetailList, SettingsNotice } from "../settings/SettingsPrimitives";
import { providerLabel } from "./providerConfig";
import { SetupFollowUp } from "./SetupFollowUp";
import {
  ChecklistPanel,
  StepIntro,
  WizardSection,
  type ChecklistItem,
  type CompletionChecklistItem,
} from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;

interface Guild {
  id: string;
  name: string;
}

interface ApplySummaryItem {
  detail: string;
  key: string;
  label: string;
}

interface Step5OwnerConfirmProps {
  actionRow: string;
  commandBotInfo: BotInfo | null;
  commandToken: string;
  applySummary: ApplySummaryItem[];
  borderInput: string;
  btnPrimary: string;
  btnSecondary: string;
  channelAssignments: ChannelAssignment[];
  providerBots: ProviderBotEntry[];
  completing: boolean;
  completionChecklist: CompletionChecklistItem[] | null;
  completionReady: boolean;
  confirmRerunOverwrite: boolean;
  goToStep: (step: number) => void;
  guilds: Guild[];
  handleComplete: () => Promise<void>;
  hasExistingSetup: boolean;
  inputStyle: string;
  notifyToken: string;
  onComplete: () => void;
  ownerId: string;
  selectedGuild: string;
  setConfirmRerunOverwrite: Dispatch<SetStateAction<boolean>>;
  setOwnerId: Dispatch<SetStateAction<string>>;
  step5Checklist: ChecklistItem[];
  stepBox: string;
  stepHeadingRef: RefObject<HTMLHeadingElement | null>;
  tr: Tr;
}

export function Step5OwnerConfirm({
  actionRow,
  commandBotInfo,
  commandToken,
  applySummary,
  borderInput,
  btnPrimary,
  btnSecondary,
  channelAssignments,
  providerBots,
  completing,
  completionChecklist,
  completionReady,
  confirmRerunOverwrite,
  goToStep,
  guilds,
  handleComplete,
  hasExistingSetup,
  inputStyle,
  notifyToken,
  onComplete,
  ownerId,
  selectedGuild,
  setConfirmRerunOverwrite,
  setOwnerId,
  step5Checklist,
  stepBox,
  stepHeadingRef,
  tr,
}: Step5OwnerConfirmProps) {
  return (
    <div className={stepBox}>
      <StepIntro headingRef={stepHeadingRef} title={tr("소유자 정하고 마치기", "Owner Setup & Confirm")}>
        {tr("소유자는 에이전트에게 직접 지시하고 관리 기능을 쓸 수 있어요.", "The owner can command agents directly, use admin features, and receive system notifications.")}
      </StepIntro>

      <WizardSection title={tr("Discord 소유자 ID", "Discord Owner ID")} note={tr("선택", "Optional")}>
        <input
          type="text"
          aria-label={tr("소유자 Discord ID", "Owner Discord ID")}
          placeholder="123456789012345678"
          value={ownerId}
          onChange={(event) => setOwnerId(event.target.value)}
          className={inputStyle}
          style={{ borderColor: borderInput }}
        />
        <Cap className="leading-[18px] break-keep">
          {tr(
            "비워 두면 처음 메시지를 보낸 사람이 소유자가 돼요. 17~20자리 숫자이고, Discord 설정 → 고급에서 개발자 모드를 켠 뒤 내 이름을 우클릭하면 복사할 수 있어요.",
            "Leave blank to make the first message sender the owner. It is a 17-20 digit number: turn on Developer Mode in Discord Settings, Advanced, then right-click your name and copy the user ID.",
          )}
        </Cap>
      </WizardSection>

      <WizardSection title={tr("설정 요약", "Setup Summary")}>
        <DetailList>
          <DetailItem label={tr("프로바이더 봇", "Provider Bot")}>
            {providerBots.map((bot) => `${providerLabel(bot.provider)}${bot.botInfo?.bot_name ? ` (${bot.botInfo.bot_name})` : ""}`).join(", ")}
          </DetailItem>
          <DetailItem label={tr("커맨드 봇", "Command")}>{commandBotInfo?.bot_name || (commandToken ? tr("설정됨", "Set") : tr("아직 없음", "Not set"))}</DetailItem>
          {notifyToken ? <DetailItem label={tr("알림 봇", "Notify")}>{tr("설정됨", "Set")}</DetailItem> : null}
          {selectedGuild ? <DetailItem label={tr("서버", "Server")}>{guilds.find((guild) => guild.id === selectedGuild)?.name || selectedGuild}</DetailItem> : null}
          {channelAssignments.map((assignment) => (
            <DetailItem key={assignment.agentId} label={assignment.agentName}>#{assignment.channelName || assignment.recommendedName}</DetailItem>
          ))}
        </DetailList>
      </WizardSection>

      <WizardSection title={tr("마치면 이렇게 돼요", "What completion actually applies")}>
        <ul className="m-0 flex list-none flex-col gap-2 p-0">
          {applySummary.map((item) => (
            <li key={item.key} className="min-w-0 break-keep">
              <span className="block text-[13px] leading-5 text-[var(--fg)]">{item.label}</span>
              <Cap className="block leading-[18px]">{item.detail}</Cap>
            </li>
          ))}
        </ul>
      </WizardSection>

      {hasExistingSetup && (
        <section className="flex min-w-0 flex-col gap-2 border-t border-[var(--line-soft)] pt-4">
          <SettingsNotice tone="warn">
            <span className="font-medium">{tr("이미 설정이 있어요.", "You are re-running onboarding on top of an existing setup.")}</span>{" "}
            {tr(
              "지금 구성은 이 화면에 불러오지 않아요. ID가 같은 에이전트와 채널 연결은 새 내용으로 바뀔 수 있어요.",
              "The current API does not prefill the existing agent/channel layout in this screen. Re-applying the same role IDs can update existing agent rows and channel mappings, so review the summary before running completion.",
            )}
          </SettingsNotice>
          <label className="flex min-h-11 items-start gap-2.5 py-1.5 text-[13px] leading-5 break-keep text-[var(--fg)]">
            <input
              type="checkbox"
              checked={confirmRerunOverwrite}
              onChange={(event) => setConfirmRerunOverwrite(event.target.checked)}
              className="mt-0.5 size-4 shrink-0 accent-[var(--accent)]"
            />
            <span>
              {tr(
                "기존 에이전트와 채널 연결이 바뀔 수 있다는 걸 알고 다시 설정할게요.",
                "I understand that existing role-based agents and channel mappings may be applied again, and I want to re-run onboarding with the current summary.",
              )}
            </span>
          </label>
        </section>
      )}

      <ChecklistPanel
        title={completionChecklist ? tr("적용 결과", "Applied setup result") : tr("확인할 것", "Checklist")}
        items={completionChecklist ?? step5Checklist}
        verbose={Boolean(completionChecklist)}
      />

      {completionChecklist && (
        <p role="status" className="m-0 text-[13px] leading-5 break-keep text-[var(--fg)]">
          {tr("저장했어요. 터미널에서 ", "Setup is saved. To apply it to the Discord bot, restart the server with ")}
          <code className="font-mono text-xs">agentdesk restart-dcserver</code>
          {tr("를 실행하면 Discord 봇에 적용돼요. 하던 대화에는 Discord에서 /restart를 보내거나 새 대화를 시작한 뒤에 적용돼요.", ", then return to the dashboard. Ongoing conversations pick it up after you send /restart in Discord or start a new conversation.")}
        </p>
      )}
      {completionChecklist ? (
        <SetupFollowUp channel={channelAssignments[0]?.channelName} inputStyle={inputStyle} button={btnSecondary} tr={tr} />
      ) : null}

      <div className={actionRow}>
        {completionChecklist ? (
          <button type="button"
            onClick={() => {
              clearOnboardingDraft();
              onComplete();
            }}
            className={btnPrimary}
          >
            {tr("대시보드로 돌아가기", "Return to dashboard")}
          </button>
        ) : (
          <>
            <button type="button" onClick={() => goToStep(4)} className={cn(btnSecondary, "mr-auto")}>
              {tr("이전", "Back")}
            </button>
            <button type="button" onClick={() => void handleComplete()} disabled={completing || !completionReady} className={btnPrimary}>
              {completing ? tr("설정하는 중…", "Setting up...") : tr("설정 마치기", "Complete Setup")}
            </button>
          </>
        )}
      </div>
    </div>
  );
}
