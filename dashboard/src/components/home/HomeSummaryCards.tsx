import { ChevronDown, ChevronRight } from "lucide-react";
import { useCallback, useMemo, useState, type CSSProperties } from "react";
import { useNavigate } from "react-router";
import { Button } from "../../kit/free/button-clean";
import type { AgentMonitorLabels } from "../../kit/pro/agent-monitor";
import { formatElapsedCompact } from "../../agent-insights";
import { formatLoopSummary } from "../../lib/agentObservability";
import { useNow } from "../../lib/useNow";
import type { Agent } from "../../types";
import { useWorkspaceAgentsRetry } from "../../contexts/WorkspaceContext";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import AgentPersona, { type PersonaState } from "../AgentPersona";
import {
Cap, CardNote, CardSkeleton, Chip, HeaderLink, InspSection, KeyValue, KitCard, RowButton, RowLink, SectionCard, StatusDot, cn,
} from "../common/KitPrimitives";
import { formatClock } from "../dashboard/routineModel";
import {
AGENT_STATES, agentLine, agentName, agentStateLabel, buildSystemRows, describeHealthReasons, entryPromptCacheChip, monitorView,
systemNeedsAttention, todoHeaderLink, todoStatus, unlinkedMonitorView,
type HomeAgent, type HomeAgentState, type HomeHealth, type HomeMementoStatus, type HomeTone, type HomeTurn, type MonitorView,
type SourceState, type TodoItem, type Tr, type TriageAlert,
} from "./homeModel";
import { PROJECTS_PATH } from "../projects/projectView";
import { loadHealthDetailOnDemand, loadHomeHealth, loadHomeMemento, NO_TOPICS, TURN_TOPICS, useAgentTurns, useLiveRead, type Loaded } from "./useHomeData";

const TODO_ROWS = 5;
const FULL_TOUCH_BUTTON_STYLE = {
  "--aui-button-clean-h": "44px",
  "--aui-button-clean-muted": "var(--fg-dim)",
  width: "100%",
} as CSSProperties;

const BUTTON_STYLE = {
  "--aui-button-clean-muted": "var(--fg-dim)",
  "--aui-button-clean-surface": "var(--bg-2)",
  "--aui-button-clean-shadow": "inset 0 0 0 1px var(--line)",
  "--aui-button-clean-shadow-hover": "inset 0 0 0 1px var(--fg-faint)",
} as CSSProperties;

function HealthReasonList({ reasons, tr, loading }: { reasons: string[]; tr: Tr; loading: boolean }) {
  if (loading) {
    return <Cap className="block px-3 pb-3 sm:px-4">{tr("상세 원인을 확인하고 있어요…", "Loading detailed reasons…")}</Cap>;
  }
  if (reasons.length === 0) {
    return (
      <Cap className="block px-3 pb-3 sm:px-4">
        {tr("상세 원인 코드가 비어 있어요. 설정 > 시스템에서 연결 상태를 확인해 주세요.", "No specific reason code was returned; check Settings > System.")}
      </Cap>
    );
  }
  return (
    <ul data-testid="home-health-reasons" className="m-0 flex max-h-52 list-none flex-col gap-1 overflow-y-auto border-t border-[var(--line-soft)] bg-[var(--bg-1)] px-3 py-2.5 text-xs leading-4 text-[var(--fg-dim)] sm:px-4">
      {reasons.map((reason) => (
        <li key={reason} className="flex items-start gap-2">
          <StatusDot tone="warn" className="mt-1" />
          <span>{reason}</span>
        </li>
      ))}
    </ul>
  );
}

/** Top 3-second triage + human to-do card. Collapses to a 1-line status banner when both alerts and to-dos are zero. */
export function HomeTodoCard({
  items,
  alerts = [],
  agents,
  decisions,
  projects,
  tr,
  onReconcileSession,
  busySessionKeys,
  className,
}: {
  items: TodoItem[];
  alerts?: TriageAlert[];
  agents: Agent[];
  decisions: SourceState;
  projects: SourceState;
  tr: Tr;
  onReconcileSession?: (sessionKey: string) => Promise<void> | void;
  busySessionKeys?: ReadonlySet<string>;
  className?: string;
}) {
  const navigate = useNavigate();
  const agentById = useMemo(() => new Map(agents.map((agent) => [agent.id, agent])), [agents]);
  const [healthOpen, setHealthOpen] = useState(false);
  const [detailReasons, setDetailReasons] = useState<string[] | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);

  const total = alerts.length + items.length;
  const hidden = Math.max(0, items.length - TODO_ROWS);
  const status = todoStatus(total, [decisions, projects]);
  const headerLink = todoHeaderLink(items, alerts, tr);

  const toggleHealthReasons = useCallback(async (fallbackReasons: string[]) => {
    setHealthOpen((prev) => {
      const next = !prev;
      if (next) {
        setDetailLoading(true);
        void loadHealthDetailOnDemand()
          .then((detail) => {
            const parsed = describeHealthReasons(detail, tr);
            setDetailReasons(parsed.length > 0 ? parsed : fallbackReasons);
          })
          .catch(() => setDetailReasons(fallbackReasons))
          .finally(() => setDetailLoading(false));
      }
      return next;
    });
  }, [tr]);

  if (status === "empty") {
    return (
      <KitCard
        as="section"
        aria-label={tr("할 일", "To do")}
        data-testid="home-todo"
        data-collapsed="true"
        className={cn("w-full", className)}
      >
        <div className="flex min-h-11 flex-wrap items-center justify-between gap-x-3 gap-y-1 px-3 py-2 sm:px-4">
          <span className="flex min-w-0 items-center gap-2 text-sm leading-5 text-[var(--fg-dim)]">
            <StatusDot tone="ok" />
            <strong className="font-semibold text-[var(--fg)]">{tr("할 일 0", "To do 0")}</strong>
            <span className="truncate text-[var(--fg-muted)]">{tr("지금 할 일이나 긴급 경보가 없어요.", "Nothing needs you right now.")}</span>
          </span>
          <HeaderLink to={PROJECTS_PATH}>{tr("프로젝트에서 보기", "Open projects")}</HeaderLink>
        </div>
      </KitCard>
    );
  }

  return (
    <SectionCard
      title={tr("할 일", "To do")}
      count={status === "loading" || (status === "partial" && total === 0) ? null : total}
      countTone={alerts.some((a) => a.tone === "err") ? "err" : total > 0 ? "warn" : undefined}
      aside={<HeaderLink to={headerLink.to}>{headerLink.label}</HeaderLink>}
      testId="home-todo"
      className={className}
    >
      {status === "loading" ? (
        <CardSkeleton label={tr("할 일 불러오는 중", "Loading to-dos")} />
      ) : (
        <>
          {(alerts.length > 0 || items.length > 0) ? (
            <ul className="m-0 list-none border-t border-[var(--line-soft)] p-0">
              {alerts.map((alert) => {
                const reconciling = Boolean(alert.sessionKey && busySessionKeys?.has(alert.sessionKey));
                return (
                  <li key={alert.key} data-testid={`home-triage-${alert.kind}`} className="border-t border-[var(--line-soft)] first:border-t-0">
                    <div className="flex min-w-0 items-center">
                      <RowLink to={alert.to} className="min-h-14 flex-1">
                        <Chip tone={alert.tone} className="justify-center sm:min-w-[4.5rem]">{alert.chip}</Chip>
                        <span className="min-w-0 flex-1">
                          <span className="block truncate text-sm leading-5 font-medium" title={alert.title}>{alert.title}</span>
                          <Cap className="mt-0.5 block truncate" title={alert.detail}>{alert.detail}</Cap>
                        </span>
                      </RowLink>
                      {alert.kind === "stale-session" && alert.sessionKey && onReconcileSession ? (
                        <span className="shrink-0 pr-3 sm:pr-4">
                          <Button
                            size="md"
                            variant="secondary"
                            loading={reconciling}
                            onClick={() => void onReconcileSession(alert.sessionKey!)}
                            style={BUTTON_STYLE}
                          >
                            {tr("정리", "Clean up")}
                          </Button>
                        </span>
                      ) : alert.kind === "health" ? (
                        <span className="shrink-0 pr-3 sm:pr-4">
                          <Button
                            size="md"
                            variant="secondary"
                            aria-expanded={healthOpen}
                            iconRight={<ChevronDown size={14} className={cn("transition-transform", healthOpen && "rotate-180")} />}
                            onClick={() => void toggleHealthReasons(alert.reasons ?? [])}
                            style={BUTTON_STYLE}
                          >
                            {healthOpen ? tr("접기", "Hide") : tr("원인 보기", "Why")}
                          </Button>
                        </span>
                      ) : (
                        <span className="hidden shrink-0 pr-4 sm:inline-flex">
                          <Button size="md" variant="secondary" onClick={() => navigate(alert.to)} style={BUTTON_STYLE}>
                            {alert.kind === "quota" ? tr("한도 보기", "View limits") : tr("에이전트 보기", "View agent")}
                          </Button>
                        </span>
                      )}
                    </div>
                    {alert.kind === "health" && healthOpen ? (
                      <HealthReasonList reasons={detailReasons ?? alert.reasons ?? []} tr={tr} loading={detailLoading} />
                    ) : null}
                  </li>
                );
              })}
              {items.slice(0, TODO_ROWS).map((item) => {
                const assignee = item.agentId ? agentById.get(item.agentId) : undefined;
                return (
                  <li key={item.key} className="flex min-w-0 items-center border-t border-[var(--line-soft)] first:border-t-0">
                    <RowLink to={item.to} className="min-h-16 flex-1">
                      <Chip tone={item.tone} className="justify-center sm:min-w-[4.5rem]">{item.chip}</Chip>
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-sm leading-5 font-medium" title={item.title}>{item.title}</span>
                        <Cap className="mt-0.5 block truncate">{item.detail}</Cap>
                      </span>
                      {assignee ? (
                        <span aria-hidden className="hidden sm:inline-flex">
                          <AgentPersona agent={assignee} size={24} />
                        </span>
                      ) : null}
                      <ChevronRight size={16} aria-hidden className="shrink-0 text-[var(--fg-muted)]" />
                    </RowLink>
                  </li>
                );
              })}
            </ul>
          ) : null}
          {hidden > 0 ? (
            <div className="border-t border-[var(--line-soft)] px-3 py-3 sm:px-4">
              <HeaderLink to="/decisions">{tr(`${hidden}건 더 보기`, `${hidden} more`)}</HeaderLink>
            </div>
          ) : null}
          {decisions === "failed" ? <CardNote>{tr("결정을 읽지 못했어요. 결정 화면에서 다시 시도해 주세요.", "Decisions did not load. Try again on the Decisions page.")}</CardNote> : null}
          {projects === "failed" ? <CardNote>{tr("프로젝트 요약을 읽지 못해 할 일 일부는 확인 불가예요.", "Project summaries did not load, so some to-dos are unknown.")}</CardNote> : null}
        </>
      )}
    </SectionCard>
  );
}

export function HomeSystemCard({ healthState, mementoState, agents, onlyWhenOff, healthTriageShown, tr, className }: {
  healthState?: Loaded<HomeHealth>;
  mementoState?: Loaded<HomeMementoStatus | null>;
  agents?: Agent[];
  onlyWhenOff?: boolean;
  healthTriageShown?: boolean;
  tr: Tr;
  className?: string;
}) {
  const internalHealth = useLiveRead(loadHomeHealth, TURN_TOPICS, healthState === undefined);
  const loadMemento = useCallback(() => loadHomeMemento(agents), [agents]);
  const internalMemento = useLiveRead(loadMemento, NO_TOPICS, mementoState === undefined);
  const health = healthState ?? internalHealth;
  const memento = mementoState ?? internalMemento;
  const [reasonsOpen, setReasonsOpen] = useState(false);
  const [freshDetail, setFreshDetail] = useState<HomeHealth | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);

  const current = health.failed ? null : health.data;
  const rows = buildSystemRows({
    health: current,
    healthFailed: health.failed,
    memento: memento.failed ? null : memento.data,
    tr,
  });
  const settled = health.data !== null || health.failed;
  const effectiveRows = onlyWhenOff && healthTriageShown ? rows.filter((row) => row.key !== "server") : rows;
  if (onlyWhenOff && !(settled && systemNeedsAttention(effectiveRows, tr))) return null;

  const publicOnly = current?.publicOnly;
  const clock = health.at === null ? null : formatClock(health.at);
  const serverRow = rows.find((row) => row.key === "server");
  const serverDegraded = serverRow?.tone === "warn" || serverRow?.tone === "err";
  const showReasonsButton = serverDegraded && !(onlyWhenOff && healthTriageShown);
  const reasons = describeHealthReasons(freshDetail ?? current, tr);

  const handleToggleReasons = () => {
    setReasonsOpen((prev) => {
      const next = !prev;
      if (next) {
        setLoadingDetail(true);
        void loadHealthDetailOnDemand()
          .then((detail) => setFreshDetail(detail))
          .catch(() => {})
          .finally(() => setLoadingDetail(false));
      }
      return next;
    });
  };

  return (
    <SectionCard
      title={tr("시스템", "System")}
      aside={(
        <span className="flex items-center gap-2">
          {showReasonsButton ? (
            <Button
              size="sm"
              variant="ghost"
              aria-expanded={reasonsOpen}
              data-testid="home-system-reasons-toggle"
              onClick={handleToggleReasons}
            >
              {reasonsOpen ? tr("원인 접기", "Hide why") : tr("원인 보기", "Why")}
            </Button>
          ) : null}
          {clock ? (
            <Cap className="font-display tabular-nums">
              {health.failed ? tr(`마지막 확인 ${clock}`, `Last checked ${clock}`) : tr(`${clock} 확인`, `Checked ${clock}`)}
            </Cap>
          ) : null}
        </span>
      )}
      testId="home-system"
      className={className}
    >
      <InspSection as="dl" className="gap-2.5">
        {rows.map((row) => (
          <KeyValue
            key={row.key}
            dl
            data-testid={`home-system-${row.key}`}
            leading={<StatusDot tone={row.tone} />}
            label={row.label}
            tone={row.tone}
            num={row.key === "queue"}
            valueTitle={row.value}
          >
            {row.value}
          </KeyValue>
        ))}
      </InspSection>
      {showReasonsButton && reasonsOpen ? (
        <HealthReasonList reasons={reasons} tr={tr} loading={loadingDetail} />
      ) : null}
      {publicOnly ? (
        <CardNote>
          {publicOnly === "forbidden"
            ? tr("자세한 값은 서버가 도는 맥에서 열 때만 보여요.", "Details show only on the Mac running the server.")
            : tr("자세한 상태를 읽지 못해 요약만 보여요.", "Detailed status did not load; showing the summary.")}
        </CardNote>
      ) : null}
    </SectionCard>
  );
}

const PERSONA: Record<HomeAgentState, PersonaState> = { working: "working", background: "waiting", resting: "idle", noSession: "idle", unknown: "offline" };
const LEGEND_TONE: Record<HomeAgentState, HomeTone> = { working: "info", background: "neutral", resting: "neutral", noSession: "neutral", unknown: "neutral" };
const DESKTOP_SHOWN = 7;

function AgentCell({ entry, tr, isKo, now, onOpen }: { entry: HomeAgent; tr: Tr; isKo: boolean; now: number; onOpen: (entry: HomeAgent) => void }) {
  const line = agentLine(entry, tr, isKo);
  const cacheChip = entryPromptCacheChip(entry, tr, now);
  return (
    <RowButton className="min-h-14 gap-2.5 py-2.5 sm:py-3" onClick={() => onOpen(entry)}>
      <span aria-hidden className="flex"><AgentPersona agent={entry.agent} state={PERSONA[entry.state]} size={32} /></span>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm leading-5 font-medium">{agentName(entry.agent, isKo)}</span>
        <Cap className="mt-0.5 block truncate" title={line}>{line}</Cap>
      </span>
      {cacheChip ? (
        <Chip tone={cacheChip.expiring ? "warn" : "info"} className="shrink-0 tabular-nums" data-testid={`home-agent-cache-${entry.agent.id}`}>
          {cacheChip.label}
        </Chip>
      ) : null}
    </RowButton>
  );
}

export const monitorLabels = (tr: Tr): Partial<AgentMonitorLabels> => ({
  agent: tr("에이전트", "Agent"),
  statusRunning: tr("실행 중", "Running"),
  cancel: tr("중단", "Stop"),
  log: tr("로그", "Log"),
  elapsed: tr("경과 시간", "Elapsed"),
  expand: (label) => tr(`${label}, 펼치기`, `${label}, expand`),
  fold: (name) => tr(`${name} 모니터 접기`, `Collapse ${name} monitor`),
  timeline: (steps) => tr(`실행한 단계: ${steps}`, `Steps run: ${steps}`),
  recent: tr("완료한 단계", "Finished steps"),
});

function WorkingAgents({ items, tr, isKo, onOpen, onStopTurn }: {
  items: Array<{ entry: HomeAgent; view: MonitorView }>;
  tr: Tr;
  isKo: boolean;
  onOpen: (entry: HomeAgent) => void;
  onStopTurn?: (agent: Agent) => void;
}) {
  const now = useNow(30_000);
  return (
    <ul className="m-0 list-none border-t border-[var(--line-soft)] p-0">
      {items.map(({ entry, view }) => {
        const name = agentName(entry.agent, isKo);
        return (
          <li key={entry.agent.id} data-testid={`home-agent-monitor-${entry.agent.id}`} className="flex min-w-0 items-center border-t border-[var(--line-soft)] first:border-t-0">
            <RowButton className="min-h-14 min-w-0 flex-1 gap-2.5 py-2.5" onClick={() => onOpen(entry)}>
              <span aria-hidden className="flex"><AgentPersona agent={entry.agent} state="working" size={32} /></span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-sm leading-5 font-medium">{name}</span>
                <Cap className="mt-0.5 block truncate" title={view.label}>{view.label}</Cap>
              </span>
              {view.loop ? (
                <Chip tone={view.loop.pattern === "contract" ? "err" : "warn"} data-testid={`home-agent-loop-${entry.agent.id}`} title={formatLoopSummary(view.loop, tr)}>{tr("루프 의심", "Looping")}</Chip>
              ) : null}
              {view.started !== null ? <Cap className="shrink-0 tabular-nums">{formatElapsedCompact(Math.max(0, now - view.started), isKo)}</Cap> : null}
            </RowButton>
            {onStopTurn && !entry.agent.id.startsWith("dispatched:") ? (
              <span className="shrink-0 pr-3 sm:pr-4">
                <Button size="md" variant="secondary" style={BUTTON_STYLE} aria-label={tr(`${name} 중단`, `Stop ${name}`)} onClick={() => onStopTurn(entry.agent)}>{tr("중단", "Stop")}</Button>
              </span>
            ) : null}
          </li>
        );
      })}
    </ul>
  );
}

/** Agents + unlinked lanes, ordered working -> background/stalled -> recent activity, with mobile folded monitors and turn stop. */
export function HomeAgentsCard({
  entries: everyone,
  turns: externalTurns,
  isMobile,
  tr,
  isKo,
  onOpenAgent,
  onStopAgentTurn,
}: {
  entries: HomeAgent[];
  turns?: Map<string, HomeTurn>;
  isMobile: boolean;
  tr: Tr;
  isKo: boolean;
  onOpenAgent: (agent: Agent) => void;
  onStopAgentTurn?: (agent: Agent) => void;
}) {
  const navigate = useNavigate();
  const retry = useWorkspaceAgentsRetry();
  const [expanded, setExpanded] = useState(false);
  const cellNow = useNow(30_000);
  const workingAgentIds = useMemo(
    () => everyone.filter((entry) => entry.state === "working" && !entry.agent.id.startsWith("dispatched:")).map((entry) => entry.agent.id),
    [everyone],
  );
  const internalTurns = useAgentTurns(externalTurns ? [] : workingAgentIds);
  const turns = externalTurns ?? internalTurns;
  const monitors = useMemo(
    () => everyone.flatMap((entry) => {
      const view = entry.unlinkedSession
        ? unlinkedMonitorView(entry, tr)
        : monitorView(turns.get(entry.agent.id), entry, tr);
      return view ? [{ entry, view }] : [];
    }),
    [everyone, tr, turns],
  );
  const monitored = new Set(monitors.map(({ entry }) => entry.agent.id));
  const entries = everyone.filter((entry) => !monitored.has(entry.agent.id));
  const counts = Object.fromEntries(AGENT_STATES.map((state) => [state, everyone.filter((entry) => entry.state === state).length])) as Record<HomeAgentState, number>;
  const busy = entries.filter((entry) => entry.state === "working" || entry.state === "background" || entry.stalled).length;
  const legendStates = AGENT_STATES.filter((state) => counts[state] > 0 || (!isMobile && state !== "unknown"));
  const legend = isMobile ? (
    <Cap className="font-display tabular-nums">
      {legendStates.map((state) => `${agentStateLabel(state, tr)} ${counts[state]}`).join(" · ")}
    </Cap>
  ) : (
    <Cap className="flex flex-wrap items-center gap-x-3.5 gap-y-1">
      {legendStates.map((state) => (
        <span key={state} className="flex items-center gap-1.5 font-display tabular-nums">
          <StatusDot tone={LEGEND_TONE[state]} />
          {agentStateLabel(state, tr)} {counts[state]}
        </span>
      ))}
    </Cap>
  );

  const handleOpenEntry = useCallback((entry: HomeAgent) => {
    if (entry.unlinkedSession || entry.agent.id.startsWith("dispatched:")) {
      navigate("/agents");
      return;
    }
    onOpenAgent(entry.agent);
  }, [navigate, onOpenAgent]);

  const preferred = entries.slice(0, isMobile ? busy : Math.max(DESKTOP_SHOWN, busy));
  const folds = !retry && (isMobile ? preferred.length < entries.length : entries.length > DESKTOP_SHOWN + 1 && preferred.length < entries.length);
  const shown = expanded || !folds ? entries : preferred;
  const rest = entries.length - preferred.length;
  const toggleLabel = expanded
    ? tr("접기", "Show less")
    : isMobile ? tr(`${rest}명 더 보기`, `Show ${rest} more`) : tr(`나머지 ${rest}명`, `${rest} more`);

  return (
    <SectionCard title={tr("에이전트", "Agents")} count={isMobile || retry ? null : everyone.length} aside={retry ? null : legend} testId="home-agents">
      {retry && (
        <div className="px-3 py-2 sm:px-4">
          <SectionErrorRetry message={tr("에이전트 목록을 불러오지 못했어요", "Could not load agents")} retryLabel={tr("다시 시도", "Try again")} onRetry={retry} />
        </div>
      )}
      {monitors.length > 0 ? (
        <WorkingAgents
          items={monitors}
          tr={tr}
          isKo={isKo}
          onOpen={handleOpenEntry}
          onStopTurn={onStopAgentTurn}
        />
      ) : null}
      {everyone.length === 0 && !retry ? (
        <CardNote>{tr("등록된 에이전트가 없어요.", "No agents yet.")}</CardNote>
      ) : entries.length === 0 ? null : isMobile ? (
        <ul className="m-0 list-none border-t border-[var(--line-soft)] p-0">
          {shown.length === 0 && monitors.length === 0 ? (
            <li className="px-3 py-4 text-sm text-[var(--fg-muted)]">
              {counts.unknown > 0 ? tr("세션을 읽지 못해 상태는 확인 불가예요.", "Sessions did not load, so states are unknown.") : tr("모두 쉬는 중이에요.", "Everyone is resting.")}
            </li>
          ) : null}
          {shown.map((entry) => (
            <li key={entry.agent.id} className="border-b border-[var(--line-soft)] last:border-b-0">
              <AgentCell entry={entry} tr={tr} isKo={isKo} now={cellNow} onOpen={handleOpenEntry} />
            </li>
          ))}
          {folds ? (
            <li className="flex justify-center border-t border-[var(--line-soft)] px-3 py-1.5">
              <Button
                variant="ghost"
                aria-expanded={expanded}
                onClick={() => setExpanded((value) => !value)}
                style={FULL_TOUCH_BUTTON_STYLE}
              >
                {toggleLabel}
              </Button>
            </li>
          ) : null}
        </ul>
      ) : (
        <ul className="m-0 -mr-px -mb-px grid list-none grid-cols-4 border-t border-[var(--line-soft)] p-0">
          {shown.map((entry) => (
            <li key={entry.agent.id} className="min-w-0 border-r border-b border-[var(--line-soft)]">
              <AgentCell entry={entry} tr={tr} isKo={isKo} now={cellNow} onOpen={handleOpenEntry} />
            </li>
          ))}
          {folds ? (
            <li className="min-w-0 border-r border-b border-[var(--line-soft)]">
              <RowButton
                aria-expanded={expanded}
                onClick={() => setExpanded((value) => !value)}
                className="min-h-14 gap-2.5 text-sm text-[var(--fg-muted)]"
              >
                {expanded ? null : (
                  <span aria-hidden className="flex">
                    {entries.slice(preferred.length, preferred.length + 3).map((entry, index) => (
                      <span key={entry.agent.id} className={index ? "-ml-1.5" : undefined}>
                        <AgentPersona agent={entry.agent} state={PERSONA[entry.state]} size={24} />
                      </span>
                    ))}
                  </span>
                )}
                <span className="break-keep">{toggleLabel}</span>
              </RowButton>
            </li>
          ) : null}
        </ul>
      )}
    </SectionCard>
  );
}
