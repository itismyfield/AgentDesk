import { ArrowUpRight, ChevronRight, Plus } from "lucide-react";
import { useId, type Dispatch, type RefObject, type SetStateAction } from "react";

import { useI18n } from "../../i18n";
import { NEW_TOKEN_INPUT_SEMANTICS } from "../../lib/credentialInputSemantics";
import { Cap, StatusDot, cn } from "../common/KitPrimitives";
import type { BotInfo, ProviderBotEntry } from "../onboardingDraft";
import {
  BOT_PROVIDERS,
  providerLabel,
} from "./providerConfig";
import {
  actionRow,
  borderInput,
  borderLight,
  btnPrimary,
  btnSecondary,
  btnSmall,
  inputStyle,
  stepBox,
  ChecklistPanel,
  StepIntro,
  WizardSection,
  type ChecklistItem,
} from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;

interface Step1BotConnectionProps {
  commandBotInfo: BotInfo | null;
  commandReady: boolean;
  commandToken: string;
  providerBots: ProviderBotEntry[];
  providerBotsReady: boolean;
  makeInviteUrl: (botId: string, permissions: string) => string;
  notifyBotInfo: BotInfo | null;
  notifyToken: string;
  permissions: {
    command: string;
    provider: string;
    notify: string;
  };
  setCommandToken: (token: string) => void;
  setProviderBots: Dispatch<SetStateAction<ProviderBotEntry[]>>;
  setNotifyToken: (token: string) => void;
  step1Checklist: ChecklistItem[];
  stepHeadingRef: RefObject<HTMLHeadingElement | null>;
  tr: Tr;
  validating: boolean;
  validateStep1: () => Promise<void>;
  goToStep: (step: number) => void;
}

function VerifiedBot({ info, inviteUrl, inviteLabel }: { info: BotInfo; inviteUrl: string; inviteLabel: string }) {
  return (
    <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[13px] leading-5">
      <span className="inline-flex items-center gap-2 text-[var(--fg)]"><StatusDot tone="ok" />{info.bot_name}</span>
      <a href={inviteUrl} target="_blank" rel="noopener noreferrer" className="inline-flex min-h-8 items-center gap-1 font-medium text-[var(--accent-fg)] hover:underline max-[899px]:min-h-11 pointer-coarse:min-h-11">
        {inviteLabel}<ArrowUpRight size={13} aria-hidden />
      </a>
    </div>
  );
}

export function Step1BotConnection({
  commandBotInfo,
  commandReady,
  commandToken,
  providerBots,
  providerBotsReady,
  makeInviteUrl,
  notifyBotInfo,
  notifyToken,
  permissions,
  setCommandToken,
  setProviderBots,
  setNotifyToken,
  step1Checklist,
  stepHeadingRef,
  tr,
  validating,
  validateStep1,
  goToStep,
}: Step1BotConnectionProps) {
  const id = useId();
  const { t } = useI18n();
  const tokenField = (key: string, label: string, placeholder: string, value: string, info: BotInfo | null, set: (value: string) => void) => {
    const problem = !value.trim()
      ? key === "notify" ? null : tr("설정을 마치려면 토큰을 입력해 주세요.", "Enter a token to finish setup.")
      : info?.valid === false ? tr("토큰이 맞지 않아요. 다시 확인해 주세요.", "Invalid token. Check it and try again.") : null;
    const messageId = `${id}-${key}`;
    return (
      <>
        <input type="password" disabled={validating} {...NEW_TOKEN_INPUT_SEMANTICS}
          aria-label={label} placeholder={placeholder} value={value} onChange={(event) => set(event.target.value)}
          aria-invalid={problem ? true : undefined} aria-describedby={problem ? messageId : undefined}
          className={inputStyle} style={{ borderColor: borderInput }} />
        {problem && <Cap id={messageId} aria-live="polite" className="text-[var(--err-fg)]">{problem}</Cap>}
      </>
    );
  };
  const notifyLabel = tr("알림 봇 토큰 (선택)", "Notification bot token (optional)");
  const flow = [
    ["Discord"],
    [tr("AgentDesk 허브", "AgentDesk Hub")],
    ["Claude", "Codex", "Antigravity"],
  ];

  return (
    <div className={stepBox}>
      <StepIntro headingRef={stepHeadingRef} title={tr("Discord 봇 연결", "Connect Discord Bots")}>
        {tr(
          "AI 서비스 봇을 1~3개 연결하고 커맨드 봇을 하나 연결해 주세요. 봇마다 다른 토큰을 사용하세요.",
          "Connect one to three provider bots and one command bot. Use a different token for each bot.",
        )}
      </StepIntro>

      <figure data-testid="step1-integration-flow" className="m-0 mx-auto flex w-full max-w-[440px] flex-col items-center gap-1.5">
        <div className="flex max-w-full flex-wrap items-center justify-center gap-x-2.5 gap-y-1 text-[13px] leading-5 text-[var(--fg)]">
          {flow.map((names, index) => (
            <span key={names.join()} className="inline-flex items-center gap-2.5">
              {index > 0 ? <ChevronRight size={14} aria-hidden className="shrink-0 text-[var(--fg-faint)]" /> : null}
              {names.join(" · ")}
            </span>
          ))}
        </div>
      </figure>

      <details open className="group border-y py-1" style={{ borderColor: borderLight }}>
        <summary className="flex min-h-9 cursor-pointer list-none items-center gap-1.5 text-[13.5px] leading-5 font-medium text-[var(--fg)] max-[899px]:min-h-11 [&::-webkit-details-marker]:hidden">
          <ChevronRight size={14} aria-hidden className="text-[var(--fg-faint)] transition-transform group-open:rotate-90 motion-reduce:transition-none" />
          {tr("봇 토큰을 얻는 방법", "How to get bot tokens")}
        </summary>
        <ol className="m-0 list-decimal space-y-1 pt-1 pb-3 pl-9 text-[13px] leading-5 break-keep text-[var(--fg-dim)]">
          <li>
            <a href="https://discord.com/developers/applications" target="_blank" rel="noopener noreferrer" className="relative text-[var(--fg)] underline underline-offset-4 after:absolute after:inset-x-0 after:-inset-y-4">
              Discord Developer Portal
            </a>
            {tr("에서 New Application을 눌러요.", ": click New Application.")}
          </li>
          <li>{tr("왼쪽 Bot 탭에서 Reset Token을 눌러 토큰을 복사해요.", "Left Bot tab: Reset Token, then copy the token.")}</li>
          <li>{tr("같은 탭에서 MESSAGE CONTENT Intent를 켜요. 꺼져 있으면 봇이 메시지를 읽지 못해요.", "On the same tab, enable MESSAGE CONTENT Intent. Without it the bot cannot read messages.")}</li>
          <li>{tr("아래에 토큰을 붙여넣고 검증하면 서버 초대 링크가 생겨요.", "Paste tokens below and validate. Invite links are generated automatically.")}</li>
        </ol>
      </details>

      <WizardSection
        title={tr("AI 서비스 봇", "Provider Bot")}
        note={tr("필수", "Required")}
      >
        <p className="m-0 text-[13px] leading-5 break-keep text-[var(--fg-dim)]">
          {tr(
            "사용할 AI 서비스마다 봇을 하나씩 추가하세요. 첫 번째 봇의 AI가 기본으로 답해요. 채널에서 AI를 바꾸려면 서버에서 전환을 켜야 해요.",
            "Add one bot per AI service. The first bot’s AI replies by default. Switching AI services in a channel requires the server setting to be enabled.",
          )}
        </p>
        {providerBots.map((bot, i) => (
          <div key={i} className={cn("flex min-w-0 flex-col gap-2", i > 0 && "mt-1.5 border-t pt-4")} style={{ borderColor: borderLight }}>
            <div className="flex flex-wrap items-center gap-2">
              <div role="group" aria-label={tr(`AI 서비스 봇 ${i + 1}`, `Provider Bot ${i + 1}`)} className="inline-flex overflow-hidden rounded-[var(--r-sm)] border" style={{ borderColor: borderInput }}>
                {BOT_PROVIDERS.map((p) => (
                  <button type="button" disabled={validating}
                    key={p}
                    aria-pressed={bot.provider === p}
                    onClick={() => {
                      setProviderBots((prev) => {
                        const copy = [...prev];
                        copy[i] = { ...copy[i], provider: p, botInfo: null };
                        return copy;
                      });
                    }}
                    className="min-h-8 min-w-16 border-0 border-l border-[var(--line)] bg-transparent px-3 text-[13px] leading-5 text-[var(--fg-muted)] first:border-l-0 aria-pressed:bg-[var(--bg-3)] aria-pressed:font-medium aria-pressed:text-[var(--fg)] max-[899px]:min-h-11 pointer-coarse:min-h-11"
                  >
                    {providerLabel(p)}
                  </button>
                ))}
              </div>
              {providerBots.length > 1 && (
                <button type="button" disabled={validating}
                  onClick={() => setProviderBots((prev) => prev.filter((_, j) => j !== i))}
                  className="ml-auto min-h-8 min-w-11 rounded-[var(--r-sm)] border-0 bg-transparent px-2 text-[13px] text-[var(--err)] hover:underline max-[899px]:min-h-11 pointer-coarse:min-h-11"
                >
                  {tr("제거", "Remove")}
                </button>
              )}
            </div>
            {tokenField(`provider-${i}`, tr(`AI 서비스 봇 ${i + 1} 토큰`, `Provider bot ${i + 1} token`),
              tr("봇 토큰 붙여넣기", "Paste bot token"), bot.token, bot.botInfo, (token) =>
                setProviderBots((bots) => bots.map((item, index) => index === i ? { ...item, token, botInfo: null } : item)))}
            {bot.botInfo?.valid ? (
              <VerifiedBot info={bot.botInfo} inviteUrl={makeInviteUrl(bot.botInfo.bot_id!, permissions.provider)} inviteLabel={tr("서버에 초대", "Invite to server")} />
            ) : null}
          </div>
        ))}
        <Cap className="leading-[18px]">
          {tr(
            "초대할 때 받는 권한: 메시지 보내기, 메시지 기록 보기, 메시지 관리, 스레드 관리, 공개 스레드 만들기, 스레드에서 메시지 보내기",
            "Auto-configured: Send Messages, Read Message History, Manage Messages, Manage Threads, Create Public Threads, Send Messages in Threads",
          )}
        </Cap>
        {providerBots.length < BOT_PROVIDERS.length && (
          <button type="button" disabled={validating}
            onClick={() => {
              const used = new Set(providerBots.map((bot) => bot.provider));
              const other = BOT_PROVIDERS.find((provider) => !used.has(provider)) ?? "claude";
              setProviderBots((prev) => [...prev, { provider: other, token: "", botInfo: null }]);
            }}
            className={cn(btnSmall, "self-start")}
          >
            <Plus size={14} aria-hidden />{providerBots.length === 1
              ? tr("두 번째 AI 서비스 봇 추가", "Add second provider bot")
              : tr("세 번째 AI 서비스 봇 추가", "Add third provider bot")}
          </button>
        )}
      </WizardSection>

      <WizardSection
        title={tr("커맨드 봇", "Command Bot")}
        note={tr("필수", "Required")}
      >
        <p className="m-0 text-[13px] leading-5 break-keep text-[var(--fg-dim)]">
          {tr(
            "에이전트끼리 일을 주고받을 때 쓰는 봇이라, 이 봇의 메시지에는 에이전트가 답해요. 다른 봇과 토큰이 달라야 해요.",
            "Agents use this bot to hand work to each other, so they answer its messages. Its token must differ from the other bots'.",
          )}
        </p>
        {tokenField("command", tr("커맨드 봇 토큰", "Command bot token"),
          tr("커맨드 봇 토큰 붙여넣기", "Paste command bot token"), commandToken, commandBotInfo, setCommandToken)}
        {commandBotInfo?.valid ? (
          <VerifiedBot info={commandBotInfo} inviteUrl={makeInviteUrl(commandBotInfo.bot_id!, permissions.command)} inviteLabel={tr("서버에 초대 (관리자 권한)", "Invite to server (Admin)")} />
        ) : null}
        <Cap className="leading-[18px] break-keep">
          {tr("채널을 만들고 봇 권한을 정할 수 있게 관리자 권한으로 초대해요.", "Invited as Administrator so it can create channels and set bot permissions.")}
        </Cap>
      </WizardSection>

      <WizardSection
        title={tr("알림 봇", "Notification Bot")}
        note={tr("선택", "Optional")}
      >
        <p className="m-0 text-[13px] leading-5 break-keep text-[var(--fg-dim)]">
          {tr(
            "상태와 오류 알림만 보내요. 이 봇의 메시지에는 에이전트가 답하지 않아요.",
            "Sends status and error notices only. Agents do not answer its messages.",
          )}
        </p>
        {tokenField("notify", notifyLabel, notifyLabel, notifyToken, notifyBotInfo, setNotifyToken)}
        {notifyBotInfo?.valid ? (
          <VerifiedBot info={notifyBotInfo} inviteUrl={makeInviteUrl(notifyBotInfo.bot_id!, permissions.notify)} inviteLabel={tr("서버에 초대", "Invite to server")} />
        ) : null}
        <Cap>{tr("초대할 때 받는 권한: 메시지 보내기", "Auto-configured: Send Messages")}</Cap>
      </WizardSection>

      <ChecklistPanel title={tr("확인할 것", "Checklist")} items={step1Checklist} />

      <div className="flex min-w-0 flex-col gap-3">
        <div className={actionRow}>
          <button type="button"
            onClick={() => void validateStep1()}
            disabled={providerBots.some((bot) => !bot.token.trim()) || !commandToken.trim() || validating}
            className={btnSecondary}
          >
            {validating ? tr("검증 중…", "Validating...") : tr("토큰 검증", "Validate Tokens")}
          </button>
          {providerBotsReady && commandReady ? (
            <button type="button" onClick={() => goToStep(2)} className={btnPrimary}>
              {tr("다음", "Next")}
            </button>
          ) : (
            <button type="button" onClick={() => goToStep(2)} className={btnSecondary}>
              {tr("나중에 입력", "Skip for now")}
            </button>
          )}
        </div>
        {!providerBotsReady || !commandReady ? (
          <Cap className="leading-[18px] break-keep">
            {tr(
              "지금은 건너뛰어도 돼요. 설정을 마치려면 커맨드 봇과 추가한 모든 AI 서비스 봇을 검증하고 서버에 초대하세요.",
              "You can skip this for now. To finish setup, validate and invite the command bot and every provider bot you added.",
            )}
          </Cap>
        ) : null}
        <Cap className="leading-[18px]">
          {t({
            ko: "나중에 이 파일에 토큰을 넣어도 돼요.",
            en: "You can add tokens to this file later.",
            ja: "トークンは後でこのファイルに追加できます。",
            zh: "稍后也可以将令牌添加到这个文件中。",
          })}{" "}
          <code className="font-mono [overflow-wrap:anywhere]">config/agentdesk.yaml</code>
        </Cap>
      </div>
    </div>
  );
}
