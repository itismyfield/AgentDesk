import { ArrowUpRight, ChevronRight, Plus } from "lucide-react";
import { useId, type Dispatch, type RefObject, type SetStateAction } from "react";

import { Cap, StatusDot, cn } from "../common/KitPrimitives";
import type { BotInfo, ProviderBotEntry } from "../onboardingDraft";
import {
  BOT_PROVIDERS,
  providerLabel,
} from "./providerConfig";
import {
  ChecklistPanel,
  StepIntro,
  WizardSection,
  type ChecklistItem,
} from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;

const TOKEN_INPUT_SEMANTICS = {
  autoCapitalize: "none",
  autoComplete: "new-password",
  autoCorrect: "off",
  "data-1p-ignore": "true",
  spellCheck: false,
} as const;

interface Step1BotConnectionProps {
  actionRow: string;
  commandBotInfo: BotInfo | null;
  commandReady: boolean;
  commandToken: string;
  borderInput: string;
  borderLight: string;
  btnPrimary: string;
  btnSecondary: string;
  btnSmall: string;
  providerBots: ProviderBotEntry[];
  providerBotsReady: boolean;
  inputStyle: string;
  makeInviteUrl: (botId: string, permissions: string) => string;
  notifyBotInfo: BotInfo | null;
  notifyToken: string;
  permissions: {
    command: string;
    provider: string;
    notify: string;
  };
  setCommandToken: Dispatch<SetStateAction<string>>;
  setProviderBots: Dispatch<SetStateAction<ProviderBotEntry[]>>;
  setNotifyToken: Dispatch<SetStateAction<string>>;
  step1Checklist: ChecklistItem[];
  stepBox: string;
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
  actionRow,
  commandBotInfo,
  commandReady,
  commandToken,
  borderInput,
  borderLight,
  btnPrimary,
  btnSecondary,
  btnSmall,
  providerBots,
  providerBotsReady,
  inputStyle,
  makeInviteUrl,
  notifyBotInfo,
  notifyToken,
  permissions,
  setCommandToken,
  setProviderBots,
  setNotifyToken,
  step1Checklist,
  stepBox,
  stepHeadingRef,
  tr,
  validating,
  validateStep1,
  goToStep,
}: Step1BotConnectionProps) {
  const id = useId();
  const tokenField = (key: string, label: string, placeholder: string, value: string, info: BotInfo | null, set: (value: string) => void) => {
    const problem = !value.trim()
      ? key === "notify" ? null : tr("설정을 마치려면 토큰을 입력해 주세요.", "Enter a token to finish setup.")
      : info?.valid === false ? tr("토큰이 맞지 않아요. 다시 확인해 주세요.", "Invalid token. Check it and try again.") : null;
    const messageId = `${id}-${key}`;
    return (
      <>
        <input type="password" disabled={validating} {...TOKEN_INPUT_SEMANTICS}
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
          "봇이 두 개 이상 필요해요. 에이전트를 실행하는 AI 서비스 봇과 메시지를 나르는 커맨드 봇이에요.",
          "AgentDesk runs AI agents through Discord bots. You need at least 2 bots (Provider + Command).",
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
        <figcaption><Cap>{tr("Discord에서 두 봇이 함께 일하는 모습", "Discord Provider & Command Orchestration")}</Cap></figcaption>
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
        tip={tr(
          "에이전트의 AI 세션을 실행하는 봇이에요. Discord에서 메시지를 받으면 고른 AI 서비스의 CLI를 실행해요.",
          "Runs AI sessions for agents.\nWhen a message arrives, this bot\nlaunches the selected provider CLI.",
        )}
      >
        <p className="m-0 text-[13px] leading-5 break-keep text-[var(--fg-dim)]">
          {tr(
            "에이전트의 AI 세션을 실행하고 답변을 게시해요.",
            "Runs the AI sessions for your agents and posts their answers.",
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
            "초대할 때 받는 권한: Send Messages, Read Message History, Manage Messages, Create Public Threads, Send Messages in Threads",
            "Auto-configured: Send Messages, Read Message History, Manage Messages, Create Public Threads, Send Messages in Threads",
          )}
        </Cap>
        {providerBots.length < 2 && (
          <button type="button" disabled={validating}
            onClick={() => {
              const used = new Set(providerBots.map((bot) => bot.provider));
              const other = BOT_PROVIDERS.find((provider) => !used.has(provider)) ?? "claude";
              setProviderBots((prev) => [...prev, { provider: other, token: "", botInfo: null }]);
            }}
            className={cn(btnSmall, "self-start")}
          >
            <Plus size={14} aria-hidden />{tr("두 번째 AI 서비스 봇", "Add second provider bot")}
          </button>
        )}
      </WizardSection>

      <WizardSection
        title={tr("커맨드 봇", "Command Bot")}
        note={tr("필수", "Required")}
        tip={tr(
          "에이전트끼리 일을 부탁하고 결과를 돌려줄 때 쓰는 봇이에요. 처음 설정할 때 채널을 만들고 다른 봇의 권한도 정해요. 메시지가 섞이지 않게 별도 봇이어야 해요.",
          "Used for agent-to-agent communication.\nAgent A sends tasks to Agent B through this bot.\n\nAlso creates Discord channels during onboarding\nand manages channel permissions for other bots.\n(Must be a separate bot to prevent conflicts)",
        )}
      >
        <p className="m-0 text-[13px] leading-5 break-keep text-[var(--fg-dim)]">
          {tr(
            "이 봇이 보낸 메시지를 받으면 에이전트가 답을 시작해요. 에이전트끼리 일을 주고받을 때 써요.",
            "Messages from this bot become agent input and start a turn. Agents use it to hand work to each other.",
          )}
        </p>
        {tokenField("command", tr("커맨드 봇 토큰", "Command bot token"),
          tr("커맨드 봇 토큰 붙여넣기", "Paste command bot token"), commandToken, commandBotInfo, setCommandToken)}
        {commandBotInfo?.valid ? (
          <VerifiedBot info={commandBotInfo} inviteUrl={makeInviteUrl(commandBotInfo.bot_id!, permissions.command)} inviteLabel={tr("서버에 초대 (관리자 권한)", "Invite to server (Admin)")} />
        ) : null}
        <Cap className="leading-[18px] break-keep">
          {tr("관리자 권한으로 초대해요. 채널 만들기와 봇 권한 설정을 대신해요.", "Invited with Administrator permission. Handles channel creation and bot permission setup automatically.")}
        </Cap>
      </WizardSection>

      <WizardSection
        title={tr("알림 봇", "Notification Bot")}
        note={tr("선택", "Optional")}
        tip={tr(
          "시스템 상태와 오류만 알리는 봇이에요. 에이전트는 이 봇의 메시지에 반응하지 않아요.",
          "Only for system status and error notifications.\nAgents don't respond to this bot's messages.\nOptional - core features work without it.",
        )}
      >
        <p className="m-0 text-[13px] leading-5 break-keep text-[var(--fg-dim)]">
          {tr(
            "상태와 오류 알림만 보내요. 이 봇의 메시지에는 에이전트가 답하지 않아요.",
            "Sends status and error notices only. Its messages never start a turn.",
          )}
        </p>
        {tokenField("notify", notifyLabel, notifyLabel, notifyToken, notifyBotInfo, setNotifyToken)}
        {notifyBotInfo?.valid ? (
          <VerifiedBot info={notifyBotInfo} inviteUrl={makeInviteUrl(notifyBotInfo.bot_id!, permissions.notify)} inviteLabel={tr("서버에 초대", "Invite to server")} />
        ) : null}
        <Cap>{tr("초대할 때 받는 권한: Send Messages", "Auto-configured: Send Messages")}</Cap>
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
              "검증을 건너뛰어도 되지만, 두 필수 봇을 검증하고 초대해야 마지막 단계에서 설정을 마칠 수 있어요.",
              "You can skip validation, but the last step cannot finish until both required bots are validated and invited.",
            )}
          </Cap>
        ) : null}
        <Cap className="leading-[18px]">
          {tr("토큰은 나중에 설정 파일에 넣어도 돼요: ", "Tokens can be set later in: ")}
          <code className="font-mono [overflow-wrap:anywhere]">~/.adk/release/agentdesk.yaml</code>
        </Cap>
      </div>
    </div>
  );
}
