import { useMemo, type ReactNode } from "react";
import { Square } from "lucide-react";
import type * as api from "../../api";
import type { AgentWarning } from "../../agent-insights";
import { getProviderMeta } from "../../app/providerTheme";
import { isThreadSession } from "../../contexts/session-overlay";
import { formatLoopSummary, formatPromptCacheLabel, type PromptCacheStatus } from "../../lib/agentObservability";
import { useNow } from "../../lib/useNow";
import { Button } from "../../kit/free/button-clean";
import { AgentMonitor, type AgentMonitorStep } from "../../kit/pro/agent-monitor";
import type { Agent, DispatchedSession } from "../../types";
import { Select } from "../../kit/free/select-clean";
import { Cap, Chip, StatusDot, type DotTone } from "../common/KitPrimitives";
import { monitorLabels } from "../home/HomeSummaryCards";
import { agentStateLabel, type HomeAgentState, type MonitorView } from "../home/homeModel";
import type { AttentionReason } from "./agentsAttention";
import { describeDispatchedSession } from "./discord-routing";
import type { Translator } from "./types";
import { AgentDetailSection, DiscordDeepLinkChip, DiscordSummaryLabel, DETAIL_LIST_CLASS, DETAIL_ROW_CLASS, type DetailFold } from "./AgentInfoCardSections";
import { isTurnSession } from "./AgentInfoCardModel";
import { AgentStatusBadge } from "./AgentRow";

const WARNING_TONE = { error: "err", warning: "warn", info: "info" } as const;

function sessionStatus(session: DispatchedSession, tr: Translator, open: boolean): { label: string; tone?: DotTone } {
  if (!open) {
    if (session.status === "aborted") return { label: tr("중단됨", "Aborted") };
    if (session.status === "disconnected") return { label: tr("연결 끊김", "Disconnected") };
    return { label: tr("끝남", "Finished") };
  }
  if (isTurnSession(session)) return { label: tr("작업 중", "Working"), tone: "info" };
  if (session.status === "awaiting_bg") return { label: tr("기다림", "Background wait"), tone: "warn" };
  return { label: tr("쉬는 중", "Idle"), tone: "neutral" };
}

export function SessionState({ session, tr, open = true }: { session: DispatchedSession; tr: Translator; open?: boolean }) {
  const { label, tone } = sessionStatus(session, tr, open);
  return (
    <span className="flex shrink-0 flex-col items-end gap-0.5 text-xs leading-4 text-(--fg-dim)">
      <span className="flex items-center gap-1.5">{tone ? <StatusDot tone={tone} /> : null}{label}</span>
      <span className="text-(--fg-muted)">{getProviderMeta(session.provider).label}</span>
    </span>
  );
}

export function AgentNowSection({
  agent, state, tr, isKo, summary, monitor, steps, nowSessions, resolveChannel, resolveParent, promptCache, onOpenLog, onStopTurn, stoppingTurn, stopFeedback, reasons, warnings,
}: {
  agent: Agent; state?: HomeAgentState; tr: Translator; isKo: boolean; summary: string | null;
  monitor: MonitorView | null; steps?: AgentMonitorStep[];
  nowSessions?: DispatchedSession[];
  resolveChannel?: (channelId: string | null | undefined) => api.DiscordChannelInfo | null;
  resolveParent?: (channelInfo: api.DiscordChannelInfo | null | undefined) => api.DiscordChannelInfo | null;
  promptCache?: PromptCacheStatus | null; onOpenLog: () => void;
  onStopTurn?: () => void; stoppingTurn?: boolean; stopFeedback?: { ok: boolean; text: string } | null;
  reasons: AttentionReason[]; warnings: AgentWarning[];
}) {
  const labels = useMemo(() => monitorLabels(tr), [tr]);
  const monitorNow = useNow(1_000, Boolean(monitor));
  const isWorking = state ? state === "working" : agent.status === "working";
  const source = agent.status === "working" && agent.activity_source === "agentdesk" ? tr("AgentDesk 작업", "AgentDesk") : null;
  const term = "text-(--fg-muted)";
  return (
    <AgentDetailSection
      title={tr("지금", "Now")}
      testId="agent-detail-now"
      aside={!monitor && isWorking && onStopTurn ? (
        <Button variant="secondary" size="sm" icon={<Square size={12} aria-hidden />} loading={stoppingTurn} onClick={onStopTurn} data-testid="agent-stop-turn">
          {tr("응답 중단", "Stop turn")}
        </Button>
      ) : undefined}
    >
      <dl className="m-0 grid min-w-0 grid-cols-[5.5rem_minmax(0,1fr)] items-start gap-x-3 gap-y-1.5 text-[13px] leading-5">
        <dt className={term}>{tr("상태", "Status")}</dt>
        <dd className="m-0 flex min-w-0 flex-wrap items-center gap-1.5">
          <AgentStatusBadge status={agent.status} state={state} tr={tr} />
          {source ? <span className="text-xs text-(--fg-muted)">{source}</span> : null}
        </dd>
        {!monitor && summary ? (<><dt className={term}>{tr("하는 일", "Doing")}</dt><dd className="m-0 min-w-0 text-(--fg-dim) [overflow-wrap:anywhere]">{summary}</dd></>) : null}
        {reasons.length > 0 ? (
          <>
            <dt className={term}>{tr("걸린 일", "Waiting")}</dt>
            <dd className="m-0 flex min-w-0 flex-col gap-1">
              {reasons.map((reason) => (
                <span key={reason.key} className="flex min-w-0 items-center gap-1.5">
                  <Chip tone={reason.tone}>{reason.chip}</Chip>
                  <span className="min-w-0 truncate text-xs text-(--fg-muted)" title={reason.detail}>{reason.detail}</span>
                </span>
              ))}
            </dd>
          </>
        ) : null}
      </dl>
      {monitor ? (
        <AgentMonitor
          status="running"
          agent={{ name: agentStateLabel("working", tr), role: monitor.role ?? undefined }}
          steps={steps && steps.length > 0 ? steps : undefined}
          current={steps && steps.length > 0 ? undefined : { label: monitor.label, kind: monitor.kind }}
          started={monitor.started ?? undefined}
          now={monitorNow}
          onCancel={onStopTurn && !stoppingTurn ? onStopTurn : undefined}
          onOpenLog={onOpenLog}
          labels={labels}
          className="[&_.aui-agent-monitor-mark]:hidden"
          style={{ width: "100%" }}
        />
      ) : null}
      {nowSessions && nowSessions.length > 0 ? (
        <div className="flex min-w-0 flex-col gap-1.5" data-testid="agent-now-sessions">
          <Cap>
            {tr(`진행·스레드 세션 ${nowSessions.length}`, `Active & thread sessions (${nowSessions.length})`)}
          </Cap>
          <ul className={DETAIL_LIST_CLASS}>
            {nowSessions.map((session) => {
              const targetChannelId =
                session.thread_channel_id ?? session.resolved_thread_channel_id ?? session.thread_id ?? session.channel_id ?? null;
              const channelInfo = resolveChannel ? resolveChannel(targetChannelId) : null;
              const target = describeDispatchedSession(
                { ...session, thread_channel_id: session.thread_channel_id ?? session.resolved_thread_channel_id ?? null },
                channelInfo,
                resolveParent ? resolveParent(channelInfo) : null,
              );
              const isThread = isThreadSession(session);
              const infoLine = session.session_info?.split("\n")[0]?.trim() || null;
              return (
                <li
                  key={session.session_key || session.id}
                  data-testid="agent-now-session-row"
                  className={DETAIL_ROW_CLASS}
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                      <DiscordSummaryLabel summary={target} />
                      {isThread ? <Chip>{tr("스레드", "Thread")}</Chip> : null}
                      <DiscordDeepLinkChip deepLink={target.deepLink} label={tr("앱", "App")} />
                    </div>
                    {infoLine ? (
                      <div className="mt-0.5 truncate text-xs text-(--fg-muted)" title={infoLine}>
                        {infoLine}
                      </div>
                    ) : null}
                  </div>
                  <SessionState session={session} tr={tr} />
                </li>
              );
            })}
          </ul>
        </div>
      ) : null}
      {monitor?.loop ? (
        <div className="flex flex-col gap-1" data-testid="agent-now-loop">
          <span className="flex flex-wrap items-center gap-1.5 text-xs">
            <Chip tone={monitor.loop.pattern === "contract" ? "err" : "warn"}>{tr("같은 일 반복", "Looping")}</Chip>
            <span className="font-medium text-(--fg)">{formatLoopSummary(monitor.loop, tr)}</span>
          </span>
          {monitor.loop.evidence.length > 0 ? (
            <Cap className="truncate font-mono" title={monitor.loop.evidence.join(" → ")}>
              {monitor.loop.evidence.slice(-3).join(" → ")}
            </Cap>
          ) : null}
        </div>
      ) : null}
      {stopFeedback ? <Cap role="status" className={stopFeedback.ok ? "text-(--ok)" : "text-(--warn)"} data-testid="agent-stop-feedback">{stopFeedback.text}</Cap> : null}
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
        <Cap className="tabular-nums">{tr(`완료 ${agent.stats_tasks_done.toLocaleString()}건`, `${agent.stats_tasks_done.toLocaleString()} done`)}</Cap>
        {promptCache && promptCache.phase !== "cold" ? (
          <Chip tone={promptCache.phase === "expiring" ? "warn" : "info"} className="tabular-nums" data-testid="agent-now-cache">
            {formatPromptCacheLabel(promptCache, tr)}
          </Chip>
        ) : null}
        {warnings.map((warning) => <Chip key={warning.code} tone={WARNING_TONE[warning.severity]} dot>{isKo ? warning.ko : warning.en}</Chip>)}
      </div>
    </AgentDetailSection>
  );
}

export function AgentRunSettingsSection({
  tr, fold, summary,
  selectedProvider, providerOptions, providerLabels, providerSelectDisabled, providerNotice, savingProvider, onSaveProvider,
  selectedAuthProfile, authProfileOptions, savingAuthProfile, onSaveAuthProfile, children,
}: {
  tr: Translator; fold: DetailFold; summary: string;
  selectedProvider: string; providerOptions: string[]; providerLabels?: Record<string, string>;
  providerSelectDisabled?: boolean; providerNotice?: string | null; savingProvider: boolean; onSaveProvider: (nextProvider: string) => void;
  selectedAuthProfile: string; authProfileOptions: string[]; savingAuthProfile: boolean; onSaveAuthProfile: (profileId: string) => void;
  children: ReactNode;
}) {
  const savingLabel = tr("저장 중...", "Saving...");
  return (
    <AgentDetailSection title={tr("실행 설정", "Run settings")} summary={fold.foldable ? summary : undefined} fold={fold} testId="agent-detail-run">
      <div className="@container min-w-0">
        <div className="grid min-w-0 gap-3 @md:grid-cols-2">
          <Select
            label={tr("메인 Provider", "Main Provider")} value={selectedProvider} onChange={onSaveProvider} disabled={savingProvider || providerSelectDisabled} hint={savingProvider ? savingLabel : providerNotice ?? undefined}
            options={providerOptions.map((p) => ({ value: p, label: providerLabels?.[p] ?? p }))}
          />
          <Select
            label={tr("Provider 계정", "Provider Account")} value={selectedAuthProfile} onChange={onSaveAuthProfile} disabled={savingAuthProfile} hint={savingAuthProfile ? savingLabel : undefined}
            options={authProfileOptions.map((id) => ({ value: id, label: id === "__primary__" ? tr("Provider 기본 계정", "Provider primary account") : id === "default" ? tr("시스템 기본", "System default") : id }))}
          />
        </div>
      </div>
      {children}
    </AgentDetailSection>
  );
}
