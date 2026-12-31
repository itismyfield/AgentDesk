import type { Dispatch, RefObject, SetStateAction } from "react";

import type { BotInfo, ChannelAssignment, ProviderBotEntry } from "../onboardingDraft";
import { Cap, cn } from "../common/KitPrimitives";
import { DetailItem, DetailList, SettingsNotice } from "../settings/SettingsPrimitives";
import { providerLabel } from "./providerConfig";
import {
  actionRow,
  borderInput,
  btnPrimary,
  btnSecondary,
  inputStyle,
  stepBox,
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
  commandBotInfo: BotInfo | null;
  commandToken: string;
  applySummary: ApplySummaryItem[];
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
  notifyToken: string;
  ownerId: string;
  selectedGuild: string;
  setConfirmRerunOverwrite: Dispatch<SetStateAction<boolean>>;
  setOwnerId: Dispatch<SetStateAction<string>>;
  step5Checklist: ChecklistItem[];
  stepHeadingRef: RefObject<HTMLHeadingElement | null>;
  tr: Tr;
}

export function Step5OwnerConfirm({
  commandBotInfo,
  commandToken,
  applySummary,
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
  notifyToken,
  ownerId,
  selectedGuild,
  setConfirmRerunOverwrite,
  setOwnerId,
  step5Checklist,
  stepHeadingRef,
  tr,
}: Step5OwnerConfirmProps) {
  const ownerError = step5Checklist.find((item) => item.key === "owner-id" && !item.ok)?.detail;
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
          aria-invalid={ownerError ? true : undefined}
          aria-describedby={ownerError ? "owner-id-error" : undefined}
          onChange={(event) => setOwnerId(event.target.value)}
          className={inputStyle}
          style={{ borderColor: borderInput }}
        />
        {ownerError && <Cap id="owner-id-error" className="text-[var(--err-fg)]">{ownerError}</Cap>}
        <Cap className="leading-[18px] break-keep">
          {tr(
            "비워 두면 처음 메시지를 보낸 사람이 소유자가 돼요. ID는 Discord 설정 → 고급에서 개발자 모드를 켠 뒤 내 이름을 우클릭하면 복사할 수 있어요.",
            "If blank, the first person to send a message becomes the owner. To copy your ID, turn on Developer Mode in Discord Settings → Advanced, then right-click your name.",
          )}
        </Cap>
      </WizardSection>

      <WizardSection title={tr("설정 요약", "Setup Summary")}>
        <DetailList>
          <DetailItem label={tr("AI 서비스 봇", "Provider Bot")}>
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
            <span className="font-medium">{tr("이미 설정이 있어요.", "You already have a setup.")}</span>{" "}
            {tr(
              "지금 구성은 이 화면에 불러오지 않아요. ID가 같은 에이전트와 채널 연결은 새 내용으로 바뀔 수 있어요. 이번에 입력하지 않은 AI 봇의 연결은 지워져요.",
              "It is not loaded on this screen. Agents with the same ID and their channel links may change. Any AI bots you leave out will be disconnected.",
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
                "기존 에이전트와 채널 연결이 바뀌어도 괜찮아요.",
                "I accept that existing agents and channel links may change.",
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

      {completionChecklist ? null : (
        <div className={actionRow}>
          <button type="button" onClick={() => goToStep(4)} className={cn(btnSecondary, "mr-auto")}>
            {tr("이전", "Back")}
          </button>
          <button type="button" onClick={() => void handleComplete()} disabled={completing || !completionReady} className={btnPrimary}>
            {completing ? tr("설정하는 중…", "Setting up...") : tr("설정 마치기", "Complete Setup")}
          </button>
        </div>
      )}
    </div>
  );
}
