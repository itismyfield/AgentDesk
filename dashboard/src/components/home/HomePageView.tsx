import { useCallback, useMemo, useRef, useState } from "react";
import { Link } from "react-router";
import { getOnboardingConnectionStatus } from "../../api/settingsRuntime";
import { useI18n } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { onboardingDismissed } from "../onboardingDraft";
import { SettingsOnboardingOverlay } from "../settings/SettingsOnboardingOverlay";
import { startActions } from "../startActions";
import { PageFrame } from "../../app/PageFrame";
import { AlertDialog } from "../../kit/free/dialog-clean";
import type { Notification } from "../NotificationCenter";
import { useWorkspace } from "../../contexts/WorkspaceContext";
import { useNow } from "../../lib/useNow";
import type { Agent } from "../../types";
import { HomeProjectsCard, HomeRoutinesCard, HomeUsageCard } from "./HomeActivityCards";
import { HomeAgentsCard, HomeSystemCard, HomeTodoCard } from "./HomeSummaryCards";
import {
  agentName,
  autoPauseRule,
  buildHomeAgents,
  buildTodoItems,
  buildTriageAlerts,
  buildUsageRows,
  onlyMissingBots,
  type Tr,
} from "./homeModel";
import {
  NO_TOPICS,
  ROUTINE_TOPICS,
  TURN_TOPICS,
  loadHomeHealth,
  loadHomeMemento,
  loadHomeRoutines,
  nextRoutineRead,
  useStartCardVisit,
  loadHomeUsage,
  loadRuntimeConfig,
  stopAgentTurn,
  stoppedCommands,
  useAgentTurns,
  useLiveRead,
} from "./useHomeData";
import { useOpenDecisions } from "../decisions/decisionModel";
import { useProjects, useWaitingItems } from "../projects/projectQueries";
import { useProjectScope } from "../projects/workspaces";
import { CardBoundary } from "../common/CardBoundary";

function HomeSetup({ needed, isKo, tr, label }: { needed: boolean; isKo: boolean; tr: Tr; label: string }) {
  const [open, setOpen] = useState<boolean | null>(null);
  const { t } = useI18n(isKo ? "ko" : undefined);
  if (needed && open === null) setOpen(!onboardingDismissed());
  return (
    <>
      {needed && (
        <section className="flex flex-wrap items-center justify-between gap-3 rounded-[var(--r-md)] border border-[var(--line)] bg-[var(--bg-2)] p-3">
          <strong className="text-sm font-semibold">{label}</strong>
          <Button onClick={() => setOpen(true)}>
            {t({ ko: "이어서 하기", en: "Resume setup", ja: "設定を再開", zh: "继续设置" })}
          </Button>
        </section>
      )}
      <SettingsOnboardingOverlay firstSetup={needed} isKo={isKo} open={open === true} onClose={() => setOpen(false)} tr={tr} />
    </>
  );
}

export default function HomePageView({
  isKo,
  agents,
  onOpenAgent,
  onNotify,
}: {
  isKo: boolean;
  agents: Agent[];
  onOpenAgent: (agent: Agent) => void;
  onNotify?: (message: string, type?: Notification["type"]) => void;
}) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const { t } = useI18n(isKo ? "ko" : undefined);
  const { sessions, setSessions, sessionsFailed, refreshAgents } = useWorkspace();
  const scope = useProjectScope();
  const projects = useProjects();
  const waiting = useWaitingItems();
  const decisions = useOpenDecisions();
  const showStart = useStartCardVisit();
  const [routineRevision, reloadRoutines] = useState(0);
  const routines = useLiveRead(loadHomeRoutines, ROUTINE_TOPICS, true, routineRevision, nextRoutineRead);
  const onboarding = useLiveRead(getOnboardingConnectionStatus, NO_TOPICS);
  const health = useLiveRead(loadHomeHealth, TURN_TOPICS);
  const needsSetup = !onboarding.failed && onboarding.data?.completed === false;
  const setupLabel = t({
    ko: "처음 설정이 남았어요",
    en: "Finish setting up AgentDesk",
    ja: "初期設定がまだ終わっていません",
    zh: "初始设置尚未完成",
  });
  const missingBots = !health.failed && onlyMissingBots(health.data);
  const checkingSetup = missingBots && !onboarding.failed && !onboarding.data;
  const setupOnly = missingBots && needsSetup;
  const triageHealth = health.failed || checkingSetup || setupOnly ? null : health.data;
  const usage = useLiveRead(loadHomeUsage, TURN_TOPICS);
  const runtime = useLiveRead(loadRuntimeConfig, NO_TOPICS);

  const agentsRef = useRef(agents);
  agentsRef.current = agents;
  const mementoKey = useMemo(
    () =>
      agents
        .map((a) => `${a.id}:${a.discord_channel_cc ?? ""}:${a.discord_channel_cdx ?? ""}:${a.discord_channel_alt ?? ""}:${a.discord_channel_id ?? ""}`)
        .join("|"),
    [agents],
  );
  const readMemento = useCallback(() => loadHomeMemento(agentsRef.current), [mementoKey]);
  const memento = useLiveRead(readMemento, NO_TOPICS);

  const [stopTarget, setStopTarget] = useState<Agent | null>(null);

  const entries = useMemo(
    () => buildHomeAgents(agents, sessions, sessionsFailed),
    [agents, sessions, sessionsFailed],
  );
  const workingAgentIds = useMemo(
    () => entries.filter((entry) => entry.state === "working" && !entry.agent.id.startsWith("dispatched:")).map((entry) => entry.agent.id),
    [entries],
  );
  const liveTurns = useAgentTurns(workingAgentIds);
  const todo = useMemo(
    () =>
      buildTodoItems({
        decisions: decisions.data?.decisions,
        waiting: waiting.items,
        routines: routines.data,
        tr,
        isKo,
      }),
    [decisions.data, waiting.items, routines.data, tr, isKo],
  );
  const now = useNow(60_000);
  const usageRows = useMemo(() => buildUsageRows(usage.data ?? [], isKo, now), [usage.data, isKo, now]);
  const rule = useMemo(() => autoPauseRule(runtime.data), [runtime.data]);
  const triageAlerts = useMemo(
    () =>
      buildTriageAlerts({
        usageRows,
        now,
        rule,
        sessions,
        agentEntries: entries,
        turns: liveTurns,
        health: triageHealth,
        tr,
        isKo,
      }),
    [usageRows, now, rule, sessions, entries, liveTurns, triageHealth, tr, isKo],
  );

  const confirmStopAgentTurn = useCallback(async (agent: Agent) => {
    const name = agentName(agent, isKo);
    try {
      const response = await stopAgentTurn(agent.id);
      if (response.session_key) {
        setSessions((prev) =>
          prev.map((session) =>
            session.session_key === response.session_key ? { ...session, status: "disconnected" } : session,
          ),
        );
      }
      refreshAgents();
      onNotify?.(tr(`${name}의 응답을 멈췄어요.`, `Stopped ${name}'s turn.`) + stoppedCommands(response, tr), "success");
    } catch (error) {
      onNotify?.(
        error instanceof Error ? error.message : tr(`${name}의 응답을 멈추지 못했어요.`, `Failed to stop ${name}'s turn.`),
        "error",
      );
    }
  }, [isKo, onNotify, refreshAgents, setSessions, tr]);

  const decisionsSource = decisions.isError ? "failed" : decisions.data ? "ok" : "loading";
  const stopName = stopTarget ? agentName(stopTarget, isKo) : "";

  return (
    <PageFrame
      testId="home-page"
      title={tr("홈", "Home")}
    >
      <div className="flex min-w-0 flex-col gap-3 sm:gap-4">
        <HomeSetup needed={needsSetup} isKo={isKo} tr={tr} label={setupLabel} />
        {showStart && <section data-testid="home-start-actions" className="grid min-w-0 gap-2">
          <h2 className="m-0 text-sm font-semibold">{tr("이런 일을 시작해요", "Get started")}</h2>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 xl:grid-cols-3">
            {startActions(isKo).map(({ id, label, hint, path }) => (
              <Link key={id} to={path} className="grid min-w-0 gap-1 rounded-[var(--r-md)] border border-[var(--line-soft)] p-3 text-[var(--fg)] hover:bg-[var(--bg-2)]">
                <strong className="text-sm font-semibold">{label}</strong>
                <span className="text-xs text-[var(--fg-muted)] break-keep">{hint}</span>
              </Link>
            ))}
          </div>
        </section>}
        <div className="flex min-w-0 flex-wrap items-start gap-3 sm:gap-4">
          <CardBoundary name={tr("할 일", "to-dos")} isKo={isKo}>
          <HomeTodoCard
            items={todo}
            alerts={triageAlerts}
            agents={agents}
            decisions={decisionsSource}
            projects={waiting.state}
            tr={tr}
            className="flex-[2_1_32.5rem]"
          />
          </CardBoundary>
          <CardBoundary name={tr("시스템", "system status")} isKo={isKo}>
          <HomeSystemCard
            healthState={checkingSetup ? { ...health, data: null } : health}
            mementoState={memento}
            setupLabel={setupOnly ? setupLabel : undefined}
            tr={tr}
            className="flex-[1_1_18.75rem]"
          />
          </CardBoundary>
        </div>
        <CardBoundary name={tr("에이전트", "agents")} isKo={isKo}>
        <HomeAgentsCard
          entries={entries}
          turns={liveTurns}
          tr={tr}
          isKo={isKo}
          onOpenAgent={onOpenAgent}
          onStopAgentTurn={setStopTarget}
        />
        </CardBoundary>
        <div className="flex min-w-0 flex-wrap items-stretch gap-3 sm:gap-4">
          <CardBoundary name={tr("프로젝트", "projects")} isKo={isKo}>
          <HomeProjectsCard projects={projects.data ? scope?.projects ?? projects.data : null} failed={projects.isError} tr={tr} className="flex-[3_1_26.25rem]" />
          </CardBoundary>
          <CardBoundary resetKey={routines.at} name={tr("오늘 루틴", "today's routines")} isKo={isKo} onRetry={() => reloadRoutines(value => value + 1)}>
          <HomeRoutinesCard routines={routines} tr={tr} isKo={isKo} className="flex-[2_1_18.75rem]" />
          </CardBoundary>
          <CardBoundary name={tr("사용량", "usage")} isKo={isKo}>
          <HomeUsageCard tr={tr} isKo={isKo} usageState={usage} runtimeState={runtime} className="flex-[2_1_16.25rem]" />
          </CardBoundary>
        </div>
      </div>

      <AlertDialog
        open={Boolean(stopTarget)}
        onOpenChange={(open) => { if (!open) setStopTarget(null); }}
        danger
        title={tr(`${stopName}의 응답을 중단할까요?`, `Stop ${stopName}'s running turn?`)}
        description={tr("기다리는 메시지는 그대로 남아요.", "Queued messages stay.")}
        cancelLabel={tr("취소", "Cancel")}
        confirmLabel={tr("응답 중단", "Stop turn")}
        onConfirm={() => (stopTarget ? confirmStopAgentTurn(stopTarget) : undefined)}
      />
    </PageFrame>
  );
}
