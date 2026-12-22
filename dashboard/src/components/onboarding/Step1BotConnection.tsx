import type { Dispatch, RefObject, SetStateAction } from "react";

import { IntegrationFlow, type IntegrationFlowItem } from "../../kit/illustrations/integration-flow";
import type { BotInfo, ProviderBotEntry } from "../onboardingDraft";
import {
  BOT_PROVIDERS,
  providerLabel,
} from "./providerConfig";
import {
  ChecklistPanel,
  Tip,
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
  const hubTitle = tr("AgentDesk 허브", "AgentDesk Hub");
  const hubSub = tr("Discord 프로바이더·커맨드 봇 오케스트레이션", "Discord Provider & Command Bot Orchestration");
  const integrationItems: IntegrationFlowItem[] = [
    { name: "Discord", title: tr("봇·채널 허브", "Bots & Channels") },
    { name: "Claude", title: tr("프로바이더 봇", "Provider Bot") },
    { name: "Codex", title: tr("프로바이더 봇", "Provider Bot") },
    { name: "Antigravity", title: tr("클라우드 에이전트", "Cloud Agent") },
  ];

  return (
    <div className={stepBox} style={{ borderColor: borderLight }}>
      <div>
        <h2 ref={stepHeadingRef} tabIndex={-1} className="text-base font-semibold outline-none" style={{ color: "var(--th-text-heading)" }}>
          {tr("Discord 봇 연결", "Connect Discord Bots")}
        </h2>
        <p className="mt-1 text-xs leading-5" style={{ color: "var(--th-text-muted)" }}>
          {tr(
            "AgentDesk는 Discord 봇을 통해 AI 에이전트를 운영합니다. 각 봇의 역할이 다르므로 최소 2개(프로바이더 봇 + 커맨드 봇)가 필요합니다.",
            "AgentDesk runs AI agents through Discord bots. You need at least 2 bots (Provider + Command).",
          )}
        </p>
      </div>

      <div
        data-testid="step1-integration-flow"
        className="mx-auto w-full max-w-[440px] overflow-hidden rounded-xl border border-[var(--th-border-subtle)] bg-[var(--th-overlay-subtle)]"
      >
        <IntegrationFlow
          label={tr(
            "Discord 봇과 AgentDesk, AI 프로바이더 연동 흐름",
            "Discord bots, AgentDesk, and AI provider integration flow",
          )}
          hubTitle={hubTitle}
          hubSubtitle={hubSub}
          items={integrationItems}
        />
      </div>

      <div
        className="rounded-lg p-4 text-sm space-y-2"
        style={{
          background: "var(--th-overlay-subtle)",
          border: "1px solid var(--th-border-subtle)",
        }}
      >
        <div className="font-medium" style={{ color: "var(--th-text-primary)" }}>
          {tr("봇 토큰을 얻는 방법", "How to get bot tokens")}
        </div>
        <ol className="list-decimal list-inside space-y-1" style={{ color: "var(--th-text-secondary)" }}>
          <li>
            <a href="https://discord.com/developers/applications" target="_blank" rel="noopener noreferrer" className="inline-flex min-h-11 items-center text-th-text-primary underline underline-offset-4">
              Discord Developer Portal
            </a>
            {tr("에서 New Application 클릭", " -> Click New Application")}
          </li>
          <li>{tr("왼쪽 Bot 탭 -> Reset Token -> 토큰 복사", "Left Bot tab -> Reset Token -> Copy token")}</li>
          <li>
            {tr(
              "같은 Bot 탭 -> Privileged Gateway Intents에서 MESSAGE CONTENT Intent를 활성화",
              "On the same Bot tab -> Privileged Gateway Intents -> enable MESSAGE CONTENT Intent",
            )}
            <span className="block ml-4 mt-0.5" style={{ color: "var(--th-text-muted)" }}>
              {tr(
                "이 설정이 없으면 봇이 메시지 내용을 읽지 못해 정상 동작하지 않습니다",
                "Without this, the bot cannot read message content and will not function properly",
              )}
            </span>
          </li>
          <li>{tr("아래에 토큰을 붙여넣고 검증하면, 서버 초대 링크가 자동 생성됩니다", "Paste tokens below and validate - invite links are generated automatically")}</li>
        </ol>
      </div>

      <div className="space-y-3">
        <div className="flex items-center gap-2">
          <span className="text-sm font-medium" style={{ color: "var(--th-text-heading)" }}>
            {tr("프로바이더 봇", "Provider Bot")}
          </span>
          <Tip text={tr(
            "에이전트의 AI 세션을 실행하는 봇입니다.\nDiscord에서 메시지를 받으면 이 봇이\nClaude Code 또는 Codex CLI를 실행하여\n에이전트가 작업합니다.",
            "Runs AI sessions for agents.\nWhen a message arrives, this bot\nlaunches Claude Code or Codex CLI.",
          )} />
        </div>
        <p data-testid="step1-provider-bot-purpose" className="text-xs leading-5" style={{ color: "var(--th-text-muted)" }}>
          {tr("에이전트가 이 봇으로 메시지를 받고 답변을 올립니다.", "Agents receive messages and post their answers as this bot.")}
        </p>

        {providerBots.map((bot, i) => (
          <div key={i} className="rounded-lg p-4 border space-y-2" style={{ borderColor: borderLight }}>
            <div className="flex items-center gap-3">
              <span className="text-xs" style={{ color: "var(--th-text-muted)" }}>
                {tr(`프로바이더 봇 ${i + 1}`, `Provider Bot ${i + 1}`)}
              </span>
              <div className="flex min-w-0 flex-wrap gap-1 rounded-md border" style={{ borderColor: "var(--th-border-subtle)" }}>
                {BOT_PROVIDERS.map((p) => (
                  <button type="button"
                    key={p}
                    onClick={() => {
                      setProviderBots((prev) => {
                        const copy = [...prev];
                        copy[i] = { ...copy[i], provider: p };
                        return copy;
                      });
                    }}
                    className="min-h-11 min-w-11 px-3 py-1 text-xs transition-colors"
                    style={{
                      backgroundColor: bot.provider === p ? "color-mix(in srgb, var(--th-accent-primary-soft) 84%, transparent)" : "transparent",
                      color: bot.provider === p ? "var(--th-text-primary)" : "var(--th-text-muted)",
                    }}
                  >
                    {providerLabel(p)}
                  </button>
                ))}
              </div>
              {providerBots.length > 1 && (
                <button type="button"
                  onClick={() => setProviderBots((prev) => prev.filter((_, j) => j !== i))}
                  className="ml-auto min-h-11 min-w-11 rounded-md px-2 text-xs text-[var(--th-accent-danger)]"
                >
                  {tr("제거", "Remove")}
                </button>
              )}
            </div>
            <input
              type="password"
              {...TOKEN_INPUT_SEMANTICS}
              aria-label={tr(`프로바이더 봇 ${i + 1} 토큰`, `Provider bot ${i + 1} token`)}
              placeholder={tr("봇 토큰 붙여넣기", "Paste bot token")}
              value={bot.token}
              onChange={(event) => {
                setProviderBots((prev) => {
                  const copy = [...prev];
                  copy[i] = { ...copy[i], token: event.target.value };
                  return copy;
                });
              }}
              className={inputStyle}
              style={{ borderColor: borderInput, color: "var(--th-text-primary)" }}
            />
            {bot.botInfo?.valid && (
              <div className="flex items-center gap-2">
                <span className="text-xs text-emerald-400">OK {bot.botInfo.bot_name}</span>
                <a
                  href={makeInviteUrl(bot.botInfo.bot_id!, permissions.provider)}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="min-h-11 min-w-11 text-xs px-2 py-2 rounded-md border transition-colors hover:opacity-100"
                  style={{
                    borderColor: "color-mix(in srgb, var(--th-accent-primary) 26%, var(--th-border) 74%)",
                    background: "color-mix(in srgb, var(--th-accent-primary-soft) 78%, transparent)",
                    color: "var(--th-text-primary)",
                  }}
                >
                  {tr("서버에 초대 ->", "Invite to server ->")}
                </a>
              </div>
            )}
            <div className="text-xs" style={{ color: "var(--th-text-muted)" }}>
              {tr(
                "자동 설정 권한: Send Messages, Read Message History, Manage Messages, Create Public Threads, Send Messages in Threads",
                "Auto-configured: Send Messages, Read Message History, Manage Messages, Create Public Threads, Send Messages in Threads",
              )}
            </div>
          </div>
        ))}

        {providerBots.length < 2 && (
          <button type="button"
            onClick={() => {
              const used = new Set(providerBots.map((bot) => bot.provider));
              const other = BOT_PROVIDERS.find((provider) => !used.has(provider)) ?? "claude";
              setProviderBots((prev) => [...prev, { provider: other, token: "", botInfo: null }]);
            }}
            className={btnSmall}
            style={{ borderColor: "var(--th-border-subtle)", color: "var(--th-text-secondary)" }}
          >
            + {tr("두 번째 프로바이더 봇 추가 (듀얼 프로바이더)", "Add second provider bot (dual provider)")}
          </button>
        )}
      </div>

      <div className="space-y-2">
        <div className="flex items-center gap-2">
          <span className="text-sm font-medium" style={{ color: "var(--th-text-heading)" }}>
            {tr("커맨드 봇", "Command Bot")}
          </span>
          <Tip text={tr(
            "에이전트들이 서로 메시지를 보낼 때 사용하는 봇입니다.\n에이전트 A가 에이전트 B에게 작업을 요청하거나\n결과를 회신할 때 이 봇을 통해 전송합니다.\n\n또한 온보딩 시 Discord 채널을 자동 생성하고,\n다른 봇들의 채널 접근 권한을 설정합니다.\n(별도의 봇이어야 메시지 충돌이 방지됩니다)",
            "Used for agent-to-agent communication.\nAgent A sends tasks to Agent B through this bot.\n\nAlso creates Discord channels during onboarding\nand manages channel permissions for other bots.\n(Must be a separate bot to prevent conflicts)",
          )} />
          <span className="text-xs px-1.5 py-0.5 rounded bg-red-500/20 text-red-300 font-medium">
            {tr("필수", "Required")}
          </span>
        </div>
        <p data-testid="step1-command-bot-purpose" className="text-xs leading-5" style={{ color: "var(--th-text-muted)" }}>
          {tr("이 봇이 보낸 메시지는 에이전트 입력이 되어 턴을 시작합니다. 에이전트 간 작업 요청과 채널 생성에 사용합니다.", "Messages from this bot become agent input and start a turn. Used for agent-to-agent requests and channel setup.")}
        </p>
        <input
          type="password"
          {...TOKEN_INPUT_SEMANTICS}
          aria-label={tr("커맨드 봇 토큰", "Command bot token")}
          placeholder={tr("커맨드 봇 토큰 붙여넣기", "Paste command bot token")}
          value={commandToken}
          onChange={(event) => setCommandToken(event.target.value)}
          className={inputStyle}
          style={{ borderColor: borderInput, color: "var(--th-text-primary)" }}
        />
        {commandBotInfo?.valid && (
          <div className="flex items-center gap-2">
            <span className="text-xs text-emerald-400">OK {commandBotInfo.bot_name}</span>
            <a
              href={makeInviteUrl(commandBotInfo.bot_id!, permissions.command)}
              target="_blank"
              rel="noopener noreferrer"
              className="min-h-11 min-w-11 text-xs px-2 py-2 rounded-md border transition-colors hover:opacity-100"
              style={{
                borderColor: "color-mix(in srgb, var(--th-accent-primary) 26%, var(--th-border) 74%)",
                background: "color-mix(in srgb, var(--th-accent-primary-soft) 78%, transparent)",
                color: "var(--th-text-primary)",
              }}
            >
              {tr("서버에 초대 (관리자 권한) ->", "Invite to server (Admin) ->")}
            </a>
          </div>
        )}
        <div className="text-xs" style={{ color: "var(--th-text-muted)" }}>
          {tr(
            "관리자(Administrator) 권한으로 초대됩니다. 채널 생성, 봇 권한 설정 등을 자동으로 처리합니다.",
            "Invited with Administrator permission. Handles channel creation and bot permission setup automatically.",
          )}
        </div>
      </div>

      <div className="space-y-2">
        <div className="flex items-center gap-2">
          <span className="text-sm font-medium" style={{ color: "var(--th-text-heading)" }}>
            {tr("알림 봇", "Notification Bot")}
          </span>
          <Tip text={tr(
            "시스템 상태, 오류, 경고 등 정보 전달에만 사용됩니다.\n이 봇의 메시지에는 에이전트가 반응하지 않습니다.\n없어도 기본 기능에 지장은 없습니다.",
            "Only for system status and error notifications.\nAgents don't respond to this bot's messages.\nOptional - core features work without it.",
          )} />
          <span
            className="text-xs px-1.5 py-0.5 rounded font-medium"
            style={{
              color: "var(--th-text-muted)",
              background: "color-mix(in srgb, var(--th-bg-surface) 94%, transparent)",
            }}
          >
            {tr("선택", "Optional")}
          </span>
        </div>
        <p data-testid="step1-notify-bot-purpose" className="text-xs leading-5" style={{ color: "var(--th-text-muted)" }}>
          {tr("알림 전용입니다. 이 봇의 메시지는 에이전트 턴을 시작하지 않습니다.", "Notifications only. Messages from this bot never start an agent turn.")}
        </p>
        <input
          type="password"
          {...TOKEN_INPUT_SEMANTICS}
          aria-label={tr("알림 봇 토큰 (선택)", "Notification bot token (optional)")}
          placeholder={tr("알림 봇 토큰 (선택)", "Notification bot token (optional)")}
          value={notifyToken}
          onChange={(event) => setNotifyToken(event.target.value)}
          className={inputStyle}
          style={{ borderColor: borderInput, color: "var(--th-text-primary)" }}
        />
        {notifyBotInfo?.valid && (
          <div className="flex items-center gap-2">
            <span className="text-xs text-emerald-400">OK {notifyBotInfo.bot_name}</span>
            <a
              href={makeInviteUrl(notifyBotInfo.bot_id!, permissions.notify)}
              target="_blank"
              rel="noopener noreferrer"
              className="min-h-11 min-w-11 text-xs px-2 py-2 rounded-md border transition-colors hover:opacity-100"
              style={{
                borderColor: "color-mix(in srgb, var(--th-accent-primary) 26%, var(--th-border) 74%)",
                background: "color-mix(in srgb, var(--th-accent-primary-soft) 78%, transparent)",
                color: "var(--th-text-primary)",
              }}
            >
              {tr("서버에 초대 ->", "Invite to server ->")}
            </a>
          </div>
        )}
        <div className="text-xs" style={{ color: "var(--th-text-muted)" }}>
          {tr("자동 설정 권한: Send Messages", "Auto-configured: Send Messages")}
        </div>
      </div>

      <ChecklistPanel title={tr("Step 1 체크리스트", "Step 1 checklist")} items={step1Checklist} />

      <div className={actionRow}>
        <button type="button"
          onClick={() => void validateStep1()}
          disabled={!providerBots[0]?.token || !commandToken || validating}
          className={btnSecondary}
          style={{
            borderColor: "color-mix(in srgb, var(--th-accent-primary) 32%, var(--th-border) 68%)",
            color: "var(--th-text-primary)",
          }}
        >
          {validating ? tr("검증 중...", "Validating...") : tr("토큰 검증", "Validate Tokens")}
        </button>
        {providerBots[0]?.botInfo?.valid && commandBotInfo?.valid ? (
          <button type="button" onClick={() => goToStep(2)} className={btnPrimary}>
            {tr("다음", "Next")}
          </button>
        ) : (
          <button type="button" onClick={() => goToStep(2)} className={btnSecondary} style={{ borderColor: "var(--th-border-subtle)" }}>
            {tr("나중에 입력", "Skip for now")}
          </button>
        )}
      </div>
      {!providerBotsReady || !commandReady ? (
        <p className="text-xs leading-5" style={{ color: "var(--th-badge-amber-text)" }}>
          {tr(
            "이 단계 검증을 건너뛰면 Step 5에서 완료가 막힙니다. 최소한 프로바이더 봇과 커맨드 봇 검증, 서버 초대까지 끝내는 편이 안전합니다.",
            "Skipping validation here will block completion in Step 5. It is safer to finish provider/command bot validation and server invites first.",
          )}
        </p>
      ) : null}
      <p className="text-xs" style={{ color: "var(--th-text-muted)" }}>
        {tr("토큰은 나중에 설정 파일에서 직접 입력할 수 있습니다: ", "Tokens can be set later in: ")}
        <code
          className="text-xs px-1 py-0.5 rounded"
          style={{ background: "color-mix(in srgb, var(--th-bg-surface) 94%, transparent)" }}
        >
          ~/.adk/release/agentdesk.yaml
        </code>
      </p>
    </div>
  );
}
