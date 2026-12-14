import { useCallback, useMemo, useState, type CSSProperties } from "react";
import { Link, useNavigate } from "react-router";
import type { RuntimeConfigResponse } from "../../api/settingsRuntime";
import { useKanban } from "../../contexts/KanbanContext";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { Button } from "../../kit/free/button-clean";
import {
  AgentIssueStack,
  type AgentIssue,
  type AgentIssuePriority,
  type AgentIssueStackLabels,
} from "../../kit/pro/agent-issue-stack";
import {
  RunTransit,
  type RunTransitLabels,
  type TransitAgent,
  type TransitEndpoint,
  type TransitStatus,
} from "../../kit/pro/run-transit";
import { UsageMeter, type UsageMeterLabels } from "../../kit/pro/usage-meter";
import { useNow } from "../../lib/useNow";
import type { Agent, KanbanCard } from "../../types";
import { cardTitle, labelForStatus } from "../agent-manager/kanban-utils";
import {
  CAMPAIGN_STAGES,
  campaignStageStep,
  campaignTaskNumber,
  campaignTaskTitle,
} from "../campaigns/campaignModel";
import { STAGE_LABELS } from "../campaigns/serverCampaignModel";
import {
  Cap, CardNote, CardSkeleton, Chip, HeaderLink, InspSection, MeterBar, Row, RowLink, SectionCard, StageTrack, toneText,
} from "../common/KitPrimitives";
import { describeRoutinePurpose, formatClock } from "../dashboard/routineModel";
import {
  agentName,
  autoPauseRule,
  buildCampaignRows,
  buildTodayRoutines,
  buildUsageRows,
  pauseMeterScale,
  usageDetail,
  type RawUsageProvider,
  type Tr,
} from "./homeModel";
import { loadHomeRoutines, loadHomeUsage, loadRuntimeConfig, usePolled, type HomeCampaigns, type Loaded } from "./useHomeData";

const CAMPAIGN_ROWS = 4;
const MAX_ACTIVE_ISSUES = 12;
const ACTIVE_KANBAN_STATUSES = new Set(["in_progress", "review", "qa_in_progress", "requested"]);
const PRIORITY_RANK: Record<AgentIssuePriority, number> = {
  urgent: 4,
  high: 3,
  medium: 2,
  low: 1,
};

const FULL_TOUCH_BUTTON_STYLE = {
  "--aui-button-clean-h": "44px",
  "--aui-button-clean-muted": "var(--fg-dim)",
  width: "100%",
} as CSSProperties;

export interface HomeActiveTransit {
  title: string;
  from: TransitEndpoint;
  to: TransitEndpoint;
  progress: number;
  status: TransitStatus;
  agent?: TransitAgent;
  href: string;
}

export interface HomeActiveWorkModel {
  issues: AgentIssue[];
  transit: HomeActiveTransit | null;
}

function normalizePriority(raw: string | null | undefined): AgentIssuePriority | undefined {
  const key = raw?.trim().toLowerCase();
  if (key === "urgent" || key === "critical" || key === "p0") return "urgent";
  if (key === "high" || key === "p1") return "high";
  if (key === "medium" || key === "normal" || key === "p2") return "medium";
  if (key === "low" || key === "p3") return "low";
  return undefined;
}

function kanbanTransitProgress(card: KanbanCard): number {
  if (card.status === "review") return 0.85;
  if (card.status === "qa_in_progress") return 0.74;
  if (card.status === "in_progress") return 0.58;
  if (card.latest_dispatch_status === "in_progress") return 0.55;
  if (card.latest_dispatch_status === "dispatched" || card.status === "requested") return 0.28;
  return 0.4;
}

export function buildHomeActiveWorkModel({
  cards,
  campaigns,
  agents,
  tr,
  isKo,
}: {
  cards: readonly KanbanCard[];
  campaigns?: HomeCampaigns | null;
  agents?: readonly Agent[] | null;
  tr: Tr;
  isKo: boolean;
}): HomeActiveWorkModel {
  const agentById = new Map((agents ?? []).map((a) => [a.id, a]));
  const resolveAgentLabel = (id: string | null | undefined): string | null => {
    const clean = id?.trim();
    if (!clean) return null;
    const found = agentById.get(clean);
    return found ? agentName(found, isKo) : clean;
  };

  const activeCards = cards
    .filter((card) => ACTIVE_KANBAN_STATUSES.has(card.status))
    .sort((a, b) => {
      const workingDiff =
        Number(b.status === "in_progress" || b.latest_dispatch_status === "in_progress") -
        Number(a.status === "in_progress" || a.latest_dispatch_status === "in_progress");
      if (workingDiff !== 0) return workingDiff;
      const prioA = normalizePriority(a.priority);
      const prioB = normalizePriority(b.priority);
      return (prioB ? PRIORITY_RANK[prioB] : 0) - (prioA ? PRIORITY_RANK[prioA] : 0);
    });

  const issues: AgentIssue[] = activeCards.slice(0, MAX_ACTIVE_ISSUES).map((card) => {
    const cleanTitle = cardTitle(card.title);
    const statusText = labelForStatus(card.status, tr);
    const dispatchNote =
      card.latest_dispatch_title && card.latest_dispatch_title.trim() !== cleanTitle
        ? card.latest_dispatch_title.trim()
        : null;
    const ownerId = card.assignee_agent_id ?? card.owner_agent_id;
    const ownerLabel = resolveAgentLabel(ownerId);

    return {
      id: card.id,
      title: cleanTitle,
      text: [statusText, dispatchNote, card.github_repo].filter(Boolean).join(" · "),
      ref:
        card.github_issue_number != null
          ? {
              kind: card.status === "review" ? "pr" : "branch",
              label: `#${card.github_issue_number}`,
            }
          : undefined,
      priority: normalizePriority(card.priority),
      owner:
        ownerId && ownerLabel
          ? {
              id: ownerId,
              name: ownerLabel,
              working:
                card.status === "in_progress" ||
                card.status === "qa_in_progress" ||
                card.latest_dispatch_status === "in_progress",
            }
          : undefined,
    };
  });

  // Supplement with running campaign nodes when no active kanban cards exist.
  if (issues.length === 0 && campaigns) {
    for (const doc of campaigns.documents) {
      const defById = new Map(doc.definition.nodes.map((n) => [n.id, n]));
      for (const nodeView of doc.view.nodes) {
        const disp = nodeView.runtime.disposition;
        if (disp !== "running" && disp !== "verifying" && disp !== "assigned") continue;
        if (issues.length >= MAX_ACTIVE_ISSUES) break;
        const def = defById.get(nodeView.id);
        const stageText = tr(...(STAGE_LABELS[nodeView.runtime.stage] ?? [nodeView.runtime.stage, nodeView.runtime.stage]));
        issues.push({
          id: `srv:${doc.view.campaign_id}:${nodeView.id}`,
          title: def?.title ?? nodeView.id,
          text: [doc.definition.title, stageText].filter(Boolean).join(" · "),
        });
      }
    }
    for (const legacy of campaigns.legacy ?? []) {
      if (legacy.status !== "active") continue;
      for (const node of legacy.nodes) {
        if (node.status !== "running") continue;
        if (issues.length >= MAX_ACTIVE_ISSUES) break;
        const ownerId = node.assignee ?? null;
        const ownerLabel = resolveAgentLabel(ownerId);
        issues.push({
          id: `leg:${legacy.id}:${node.id ?? issues.length}`,
          title: node.title?.trim() || node.id || legacy.title,
          text: [legacy.title, node.stage?.trim()].filter(Boolean).join(" · "),
          owner:
            ownerId && ownerLabel
              ? { id: ownerId, name: ownerLabel, working: true }
              : undefined,
        });
      }
    }
  }

  let transit: HomeActiveTransit | null = null;

  const dispatchCard =
    cards.find(
      (c) =>
        c.status !== "done" &&
        (c.latest_dispatch_status === "in_progress" || c.latest_dispatch_status === "dispatched"),
    ) ??
    activeCards.find(
      (c) =>
        (c.status === "in_progress" || c.status === "qa_in_progress" || c.status === "review") &&
        Boolean(c.assignee_agent_id || c.owner_agent_id || c.latest_dispatch_id),
    );

  if (dispatchCard) {
    const targetId = dispatchCard.assignee_agent_id ?? dispatchCard.owner_agent_id;
    const targetName = resolveAgentLabel(targetId);
    const requesterName = resolveAgentLabel(dispatchCard.requester_agent_id);
    const stageText = labelForStatus(dispatchCard.status, tr);

    const fromCode =
      dispatchCard.github_issue_number != null
        ? `#${dispatchCard.github_issue_number}`
        : requesterName ?? tr("대기열", "Queue");
    const fromLabel = dispatchCard.github_repo ?? tr("칸반 대기열", "Kanban queue");

    const toCode = targetName ?? stageText;
    const toLabel = [
      targetName ? stageText : null,
      dispatchCard.latest_dispatch_type ?? null,
    ]
      .filter(Boolean)
      .join(" · ") || tr("실행 단계", "Active stage");

    transit = {
      title: dispatchCard.latest_dispatch_title?.trim() || cardTitle(dispatchCard.title),
      from: { code: fromCode, label: fromLabel },
      to: { code: toCode, label: toLabel },
      progress: kanbanTransitProgress(dispatchCard),
      status: dispatchCard.latest_dispatch_status === "failed" ? "failed" : "running",
      agent: targetId && targetName ? { id: targetId, name: targetName } : undefined,
      href: "/kanban",
    };
  } else if (campaigns) {
    for (const doc of campaigns.documents) {
      const activeNode = doc.view.nodes.find(
        (n) => n.runtime.disposition === "running" || n.runtime.disposition === "verifying",
      );
      if (!activeNode) continue;
      const def = doc.definition.nodes.find((n) => n.id === activeNode.id);
      const stageLabel = tr(
        ...(STAGE_LABELS[activeNode.runtime.stage] ?? [activeNode.runtime.stage, activeNode.runtime.stage]),
      );
      const session = activeNode.runtime.current_attempt
        ? doc.view.sessions.find((s) => s.attempt_id === activeNode.runtime.current_attempt)
        : undefined;
      transit = {
        title: def?.title ?? activeNode.id,
        from: {
          code: campaignTaskNumber({ id: activeNode.id }) ?? activeNode.id,
          label: doc.definition.title,
        },
        to: {
          code: session?.identity.session ?? stageLabel,
          label: session ? `${stageLabel} · ${session.identity.gate.host}` : stageLabel,
        },
        progress: activeNode.runtime.disposition === "verifying" ? 0.8 : 0.5,
        status: "running",
        agent: session
          ? { id: session.identity.session, name: session.identity.session }
          : undefined,
        href: "/campaigns",
      };
      break;
    }

    if (!transit) {
      for (const legacy of campaigns.legacy ?? []) {
        if (legacy.status !== "active") continue;
        const runningNode = legacy.nodes.find((n) => n.status === "running");
        if (!runningNode) continue;
        const assigneeLabel = resolveAgentLabel(runningNode.assignee);
        const step = campaignStageStep(runningNode.stage);
        const stageName =
          step.index >= 0
            ? tr(...CAMPAIGN_STAGES[step.index].label)
            : tr("진행 중", "Running");
        const toCode = assigneeLabel ?? stageName;
        const toLabel = assigneeLabel
          ? step.raw || stageName
          : step.raw && step.raw !== stageName
            ? step.raw
            : tr("캠페인 단계 실행", "Campaign stage run");
        const stageProgress =
          step.index >= 0
            ? Math.round(((step.index + 1) / (CAMPAIGN_STAGES.length + 1)) * 100) / 100
            : 0.35;
        transit = {
          title: campaignTaskTitle(runningNode).trim() || runningNode.id || legacy.title,
          from: {
            code: campaignTaskNumber(runningNode) ?? tr("원장", "Ledger"),
            label: legacy.title,
          },
          to: {
            code: toCode,
            label: toLabel,
          },
          progress: stageProgress,
          status: "running",
          agent:
            runningNode.assignee && assigneeLabel
              ? { id: runningNode.assignee, name: assigneeLabel }
              : undefined,
          href: "/campaigns",
        };
        break;
      }
    }
  }

  return { issues, transit };
}

function buildIssueStackLabels(tr: Tr): Partial<AgentIssueStackLabels> {
  return {
    carousel: tr("진행 중 작업 스택", "Active work stack"),
    prev: tr("이전 작업", "Previous issue"),
    next: tr("다음 작업", "Next issue"),
    empty: tr("진행 중인 작업이 없어요.", "No active issues."),
    slideOf: (index, total, title) => tr(`${total}개 중 ${index}번째: ${title}`, `${index} of ${total}: ${title}`),
    workingOnIt: (name) => tr(`${name} 작업 중`, `${name} is working on it`),
    usersTouched: (formatted) => tr(`연관 ${formatted}건`, `${formatted} linked`),
    priority: {
      urgent: tr("긴급", "Urgent"),
      high: tr("높음", "High"),
      medium: tr("보통", "Medium"),
      low: tr("낮음", "Low"),
    },
  };
}

function buildRunTransitLabels(tr: Tr, isCampaign = false): Partial<RunTransitLabels> {
  return {
    title: tr("활성 디스패치 진행", "Active dispatch transit"),
    actionLabel: tr("열기", "Open"),
    etaSuffix: tr("남음", "left"),
    tookPrefix: tr("소요", "Took"),
    paused: tr("일시정지", "Paused"),
    done: tr("도착 완료", "Completed"),
    failed: tr("실패", "Failed"),
    running: tr("이동 중", "In transit"),
    empty: tr("실행 중인 디스패치가 없어요.", "No active dispatch in transit."),
    defaultAgent: isCampaign ? tr("캠페인 작업", "Campaign task") : tr("에이전트", "Agent"),
    progressAria: (agent, from, to, pct, statusText) =>
      tr(
        `${agent}: ${from}에서 ${to}로 진행 ${pct}% (${statusText})`,
        `${agent}: ${from} to ${to}, ${pct}% (${statusText})`,
      ),
  };
}

export function HomeActiveWorkCard({
  cards,
  campaigns,
  agents,
  tr,
  className = "basis-full",
}: {
  cards: readonly KanbanCard[];
  campaigns?: HomeCampaigns | null;
  agents?: readonly Agent[] | null;
  tr: Tr;
  className?: string;
}) {
  const navigate = useNavigate();
  const isKo = tr("ko", "en") === "ko";
  const activeWork = useMemo(
    () => buildHomeActiveWorkModel({ cards, campaigns, agents, tr, isKo }),
    [agents, campaigns, cards, isKo, tr],
  );
  const issueLabels = useMemo(() => buildIssueStackLabels(tr), [tr]);
  const isCampaignTransit = activeWork.transit?.href === "/campaigns";
  const transitLabels = useMemo(() => buildRunTransitLabels(tr, isCampaignTransit), [isCampaignTransit, tr]);

  const hasIssues = activeWork.issues.length > 0;
  const hasTransit = activeWork.transit !== null;

  if (!hasIssues && !hasTransit) {
    return null;
  }

  const bothVisible = hasIssues && hasTransit;

  return (
    <SectionCard
      title={tr("진행 중 작업 흐름", "Active work flow")}
      count={hasIssues ? activeWork.issues.length : null}
      aside={<HeaderLink to="/kanban">{tr("칸반 보기", "See kanban")}</HeaderLink>}
      testId="home-active-work"
      className={className}
    >
      <div
        className={`grid min-w-0 grid-cols-1 items-start gap-3 p-3 sm:p-4 ${bothVisible ? "lg:grid-cols-2" : ""}`}
      >
        {hasIssues && (
          <div data-testid="home-issue-stack" className="min-w-0 [&_.aui-agent-issue-stack]:max-w-none">
            <AgentIssueStack
              issues={activeWork.issues}
              autoPlay={false}
              label={tr("진행 중 작업 스택", "Active work stack")}
              labels={issueLabels}
            />
          </div>
        )}
        {activeWork.transit && (
          <div data-testid="home-run-transit" className="min-w-0 [&_.aui-run-transit]:max-w-none">
            <RunTransit
              title={activeWork.transit.title}
              from={activeWork.transit.from}
              to={activeWork.transit.to}
              progress={activeWork.transit.progress}
              status={activeWork.transit.status}
              agent={activeWork.transit.agent}
              onAction={() => navigate(activeWork.transit!.href)}
              labels={transitLabels}
            />
          </div>
        )}
      </div>
    </SectionCard>
  );
}

function HomeActiveWorkFromContext({
  campaigns,
  agents,
  tr,
}: {
  campaigns?: HomeCampaigns | null;
  agents?: readonly Agent[] | null;
  tr: Tr;
}) {
  const { kanbanCards } = useKanban();
  return <HomeActiveWorkCard cards={kanbanCards} campaigns={campaigns} agents={agents} tr={tr} />;
}

export function HomeCampaignsCard({
  campaigns,
  tr,
  className,
  cards,
  agents,
}: {
  campaigns: Loaded<HomeCampaigns>;
  tr: Tr;
  className?: string;
  cards?: readonly KanbanCard[];
  agents?: readonly Agent[] | null;
}) {
  const [expanded, setExpanded] = useState(false);
  const workspaceAgents = useWorkspaceAgents();
  const resolvedAgents = agents !== undefined ? agents : workspaceAgents;
  const { rows, shown } = buildCampaignRows({
    legacy: campaigns.data?.legacy ?? null,
    summaries: campaigns.data?.summaries ?? null,
    documents: campaigns.data?.documents ?? [],
    tr,
    limit: CAMPAIGN_ROWS,
  });
  const unreadable = campaigns.failed || Boolean(campaigns.data && (!campaigns.data.legacy || !campaigns.data.summaries));
  const rest = rows.length - shown;
  return (
    <>
      {cards !== undefined ? (
        <HomeActiveWorkCard cards={cards} campaigns={campaigns.data} agents={resolvedAgents} tr={tr} />
      ) : (
        <HomeActiveWorkFromContext campaigns={campaigns.data} agents={resolvedAgents} tr={tr} />
      )}
      <SectionCard
        title={tr("캠페인", "Campaigns")}
        count={campaigns.data && !(unreadable && rows.length === 0) ? rows.length : null}
        aside={<HeaderLink to="/campaigns">{tr("모두 보기", "See all")}</HeaderLink>}
        testId="home-campaigns"
        className={className}
      >
        {!campaigns.data && !campaigns.failed ? (
          <CardSkeleton label={tr("캠페인 불러오는 중", "Loading campaigns")} />
        ) : rows.length === 0 ? (
          <CardNote>{unreadable ? tr("캠페인 목록을 읽지 못해 확인 불가예요.", "Campaign lists did not load, so campaigns are unknown.") : tr("진행 중인 캠페인이 없어요.", "No open campaigns.")}</CardNote>
        ) : (
          <ul className="m-0 list-none border-t border-[var(--line-soft)] p-0">
            {(expanded ? rows : rows.slice(0, shown)).map((row) => (
              <li key={row.key} className="border-t border-[var(--line-soft)] first:border-t-0">
                <RowLink to={row.to} className="flex-col items-stretch gap-1.5 py-2.5 sm:min-h-16 sm:flex-row sm:items-center sm:gap-3.5 sm:py-3">
                  <span className="flex min-w-0 items-baseline justify-between gap-2 sm:block sm:w-40 sm:shrink-0">
                    <span className="min-w-0 flex-1 truncate text-sm leading-5 font-medium sm:block" title={row.title}>{row.title}</span>
                    <span className="shrink-0 text-xs leading-4 sm:mt-0.5 sm:block sm:truncate" style={{ color: toneText(row.tone) ?? "var(--fg-muted)" }}>
                      {row.status}
                    </span>
                  </span>
                  <span className="min-w-0 flex-1">
                    {row.segments ? <StageTrack segments={row.segments} /> : row.ratio !== null ? <MeterBar ratio={row.ratio} tone="ok" /> : null}
                    <Cap className={`block truncate ${row.segments || row.ratio !== null ? "mt-1.5" : ""}`}>{row.line}</Cap>
                  </span>
                </RowLink>
              </li>
            ))}
            {rest > 0 ? (
              <li className="flex justify-center border-t border-[var(--line-soft)] px-3 py-1.5 sm:px-4">
                <Button
                  variant="ghost"
                  aria-expanded={expanded}
                  onClick={() => setExpanded((value) => !value)}
                  style={FULL_TOUCH_BUTTON_STYLE}
                >
                  {expanded ? tr("접기", "Show less") : tr(`${rest}개 더 보기`, `Show ${rest} more`)}
                </Button>
              </li>
            ) : null}
          </ul>
        )}
        {unreadable && rows.length > 0 ? <CardNote>{tr("캠페인 목록을 다 읽지 못해 일부는 확인 불가예요.", "Not every campaign list loaded, so some campaigns are unknown.")}</CardNote> : null}
      </SectionCard>
    </>
  );
}

export function HomeRoutinesCard({ tr, isKo, className }: { tr: Tr; isKo: boolean; className?: string }) {
  const routines = usePolled(loadHomeRoutines, 60_000);
  const now = useNow(60_000);
  const t = useCallback((messages: { ko: string; en?: string }) => (isKo ? messages.ko : messages.en ?? messages.ko), [isKo]);
  const rows = buildTodayRoutines(routines.data ?? [], now, tr);
  const finished = rows.filter((row) => row.finished).length;

  return (
    <SectionCard
      title={tr("오늘 루틴", "Today's routines")}
      aside={routines.data ? (
        rows.length ? (
          <Cap className="font-display tabular-nums">{tr(`${rows.length}개 중 ${finished}개 끝남`, `${finished} of ${rows.length} done`)}</Cap>
        ) : (
          <HeaderLink to="/routines">{tr("루틴 보기", "Routines")}</HeaderLink>
        )
      ) : null}
      testId="home-routines"
      className={className}
    >
      {!routines.data ? (
        routines.failed ? <CardNote>{tr("루틴을 읽지 못했어요.", "Could not read routines.")}</CardNote> : <CardSkeleton label={tr("루틴 불러오는 중", "Loading routines")} />
      ) : rows.length === 0 ? (
        <CardNote>{tr("오늘 도는 루틴이 없어요.", "No routines run today.")}</CardNote>
      ) : (
        <ul className="m-0 list-none border-t border-[var(--line-soft)] p-0">
          {rows.map((row) => {
            const purpose = describeRoutinePurpose(row.routine, t);
            return (
              <Row as="li" key={row.key} density="sm" data-testid={`home-routine-${row.key}`}>
                <Cap className="w-11 shrink-0 font-display tabular-nums">{formatClock(row.at)}</Cap>
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-sm leading-5" title={row.routine.name}>{row.routine.name}</span>
                  {purpose !== row.routine.name ? <Cap className="mt-0.5 block truncate" title={purpose}>{purpose}</Cap> : null}
                </span>
                <Chip tone={row.tone}>{row.chip}</Chip>
              </Row>
            );
          })}
        </ul>
      )}
    </SectionCard>
  );
}

const AUTO_PAUSE_SETTINGS = "/settings?category=usage";
const USAGE_METER_STYLE = { "--aui-usage-meter-meter-fill": "var(--accent)" } as CSSProperties;

function usageLabels(tr: Tr, rule: ReturnType<typeof autoPauseRule>): Partial<UsageMeterLabels> {
  const hasPauseBelowLimit = Boolean(rule?.enabled && rule.pct !== null && rule.pct < 100);
  return {
    limits: tr("공급자별 한도", "Limits by provider"),
    limitReached: tr("한도 도달", "Limit reached"),
    nearLimit: tr("한도에 가까움", "Close to the limit"),
    danger: hasPauseBelowLimit ? tr("자동 진행 멈춤 기준 이상", "At or past the auto-run pause") : tr("한도 소진 임박", "Critical limit"),
    notMeasured: tr("측정 안 됨", "Not measured"),
    unlimited: tr("무제한", "Unlimited"),
    announce: (state, title, actual, percent) => state === "limit"
      ? tr(`${title}, 한도 도달. ${actual}.`, `${title}, limit reached. ${actual}.`)
      : state === "warn" ? tr(`${title}, ${percent}% 썼어요.`, `${title}, ${percent}% used.`) : tr(`${title}, ${actual} 썼어요.`, `${title}, ${actual} used.`),
    announceDanger: (title, _actual, percent) => hasPauseBelowLimit
      ? tr(`${title}, 자동 진행 멈춤 기준 이상이에요. ${percent}%.`, `${title}, at or past the auto-run pause. ${percent}%.`)
      : tr(`${title}, 한도 소진이 임박했어요. ${percent}%.`, `${title}, approaching the limit. ${percent}%.`),
  };
}

export function HomeUsageCard({
  tr,
  isKo,
  usageState,
  runtimeState,
  className,
}: {
  tr: Tr;
  isKo: boolean;
  usageState?: Loaded<RawUsageProvider[]>;
  runtimeState?: Loaded<RuntimeConfigResponse>;
  className?: string;
}) {
  const internalUsage = usePolled(loadHomeUsage, 60_000, usageState === undefined);
  const internalRuntime = usePolled(loadRuntimeConfig, 300_000, runtimeState === undefined);
  const usage = usageState ?? internalUsage;
  const runtime = runtimeState ?? internalRuntime;
  const rows = buildUsageRows(usage.data ?? [], isKo);
  const measured = rows.map((row) => row.measuredAt).filter((time): time is number => time !== null);
  const unknown = tr("확인 불가", "Unknown");
  const measuredLabel = (() => {
    if (measured.length === 0) return unknown;
    const latestClock = formatClock(Math.max(...measured));
    const oldestClock = formatClock(Math.min(...measured));
    if (rows.some((row) => row.stale && row.measuredAt !== null) && oldestClock !== latestClock) {
      return tr(`${oldestClock}–${latestClock} 측정`, `measured ${oldestClock}–${latestClock}`);
    }
    return tr(`${latestClock} 측정`, `measured ${latestClock}`);
  })();
  const rule = autoPauseRule(runtime.data);
  const meters = [
    { title: tr("공급자별 한도", "Limits by provider"), rows: rows.filter((row) => !row.displayOnly), rule, scale: pauseMeterScale(rule) },
    { title: tr("표시 전용 한도", "Display-only limits"), rows: rows.filter((row) => row.displayOnly), rule: null, scale: {} },
  ];
  const hasRows = Boolean(usage.data && rows.length > 0);
  const ruleText = rule
    ? rule.enabled && rule.pct !== null
      ? tr(`사용량이 ${rule.pct}% 이상이면 자동 진행을 멈춰요`, `Auto-run pauses at ${rule.pct}% usage`)
      : tr("사용량으로 자동 진행을 멈추지 않아요", "Auto-run does not pause for usage")
    : runtime.failed ? tr("자동 진행을 멈추는 기준은 확인 불가예요", "The auto-run pause rule is unknown") : null;

  const pauseFooter = (
    <p className={`m-0 flex flex-wrap items-center gap-x-1.5 text-xs leading-4 text-[var(--fg-muted)] ${hasRows ? "" : "px-3 pb-3.5 sm:px-4"}`}>
      {ruleText ? <span>{ruleText} ·</span> : null}
      <Link
        to={AUTO_PAUSE_SETTINGS}
        className="-my-3.5 -mx-1.5 inline-flex min-h-11 min-w-11 shrink-0 items-center justify-center rounded-[var(--r-sm)] px-1.5 font-medium text-[var(--accent-fg)] hover:underline focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[var(--accent)]"
      >
        {tr("설정", "Settings")}
      </Link>
    </p>
  );

  return (
    <SectionCard
      title={tr("사용량", "Usage")}
      aside={usage.data || usage.failed ? (
        <Cap className="font-display tabular-nums">
          {measuredLabel}
        </Cap>
      ) : null}
      testId="home-usage"
      className={className}
    >
      {!usage.data ? (
        <>
          {usage.failed ? <CardNote>{tr("사용량은 지금 확인 불가예요.", "Usage is unknown right now.")}</CardNote> : <CardSkeleton label={tr("사용량 불러오는 중", "Loading usage")} />}
          {pauseFooter}
        </>
      ) : rows.length === 0 ? (
        <>
          <CardNote>{tr("측정값이 없어 확인 불가예요.", "No measurements, so usage is unknown.")}</CardNote>
          {pauseFooter}
        </>
      ) : (
        <InspSection className="gap-3 [&_.aui-usage-meter]:max-w-none!" style={USAGE_METER_STYLE}>
          {meters.filter((meter) => meter.rows.length > 0).map((meter) => (
            <UsageMeter
              key={meter.title}
              layout="limits"
              title={meter.title}
              locale={isKo ? "ko-KR" : "en-US"}
              limits={meter.rows.map((row) => ({ group: row.group ?? undefined, label: row.label, used: row.pct, total: 100, unit: "%", decimals: row.pct !== null && !Number.isInteger(row.pct) ? 2 : undefined, detail: usageDetail(row, meter.rule, tr) }))}
              {...meter.scale}
              labels={usageLabels(tr, meter.rule)}
            />
          ))}
          {pauseFooter}
        </InspSection>
      )}
    </SectionCard>
  );
}
