import { useCallback, useMemo, useRef, useState } from "react";
import { Link } from "react-router";
import { startActions } from "../startActions";
import { PageFrame } from "../../app/PageFrame";
import { AlertDialog } from "../../kit/free/dialog-clean";
import type { Notification } from "../NotificationCenter";
import { useWorkspace } from "../../contexts/WorkspaceContext";
import { useNow } from "../../lib/useNow";
import type { Agent } from "../../types";
import { isSameSessionRow } from "../session-panel/SessionPanelModel";
import { HomeProjectsCard, HomeRoutinesCard, HomeUsageCard } from "./HomeActivityCards";
import { HomeAgentsCard, HomeSystemCard, HomeTodoCard } from "./HomeSummaryCards";
import {
  agentName,
  autoPauseRule,
  buildHomeAgents,
  buildTodoItems,
  buildTriageAlerts,
  buildUsageRows,
} from "./homeModel";
import {
  NO_TOPICS,
  TURN_TOPICS,
  loadHomeHealth,
  loadHomeMemento,
  loadHomeUsage,
  loadRuntimeConfig,
  reconcileStaleSessionTurn,
  stopAgentTurn,
  useAgentTurns,
  useLiveRead,
} from "./useHomeData";
import { useOpenDecisions } from "../decisions/decisionModel";
import { useProjects, useWaitingItems } from "../projects/projectQueries";
import { useProjectScope } from "../projects/workspaces";
import { CardBoundary } from "../common/CardBoundary";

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
  const { sessions, setSessions, sessionsFailed, refreshAgents, refreshSessions } = useWorkspace();
  const scope = useProjectScope();
  const projects = useProjects();
  const waiting = useWaitingItems();
  const decisions = useOpenDecisions();
  const health = useLiveRead(loadHomeHealth, TURN_TOPICS);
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

  const [busyKeys, setBusyKeys] = useState<Set<string>>(() => new Set());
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
        tr,
        isKo,
      }),
    [decisions.data, waiting.items, tr, isKo],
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
        health: health.failed ? null : health.data,
        tr,
        isKo,
      }),
    [usageRows, now, rule, sessions, entries, liveTurns, health.failed, health.data, tr, isKo],
  );

  const handleReconcileSession = useCallback(async (sessionKey: string) => {
    setBusyKeys((prev) => new Set(prev).add(sessionKey));
    try {
      const target = sessions.find((session) => session.session_key === sessionKey);
      const result = await reconcileStaleSessionTurn(sessionKey);
      if (result.reconciled) {
        setSessions((prev) =>
          prev.map((session) =>
            isSameSessionRow(session, target)
              ? { ...session, status: "idle", last_seen_at: Date.now() }
              : session,
          ),
        );
        onNotify?.(tr("멈춘 세션을 정리했어요.", "Reconciled the stale session."), "success");
      } else {
        onNotify?.(
          result.reason
            ? tr(`세션 상태 확인 완료 (${result.reason})`, `Session checked (${result.reason})`)
            : tr("멈춘 세션 상태를 확인했어요.", "Checked session state."),
          "info",
        );
      }
      refreshSessions();
    } catch (error) {
      onNotify?.(
        error instanceof Error ? error.message : tr("세션 정리에 실패했어요.", "Failed to reconcile session."),
        "error",
      );
    } finally {
      setBusyKeys((prev) => {
        const next = new Set(prev);
        next.delete(sessionKey);
        return next;
      });
    }
  }, [onNotify, refreshSessions, sessions, setSessions, tr]);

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
      onNotify?.(tr(`${name}의 응답을 멈췄어요.`, `Stopped ${name}'s turn.`), "success");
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
        <section data-testid="home-start-actions" className="grid min-w-0 gap-2">
          <h2 className="m-0 text-sm font-semibold">{tr("이런 일을 시작해요", "Get started")}</h2>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 xl:grid-cols-3">
            {startActions(isKo).map(({ id, label, hint, path }) => (
              <Link key={id} to={path} className="grid min-w-0 gap-1 rounded-[var(--r-md)] border border-[var(--line-soft)] p-3 text-[var(--fg)] hover:bg-[var(--bg-2)]">
                <strong className="text-sm font-semibold">{label}</strong>
                <span className="text-xs text-[var(--fg-muted)] break-keep">{hint}</span>
              </Link>
            ))}
          </div>
        </section>
        <div className="flex min-w-0 flex-wrap items-start gap-3 sm:gap-4">
          <CardBoundary name={tr("할 일", "to-dos")} isKo={isKo}>
          <HomeTodoCard
            items={todo}
            alerts={triageAlerts}
            agents={agents}
            decisions={decisionsSource}
            projects={waiting.state}
            tr={tr}
            onReconcileSession={handleReconcileSession}
            busySessionKeys={busyKeys}
            className="flex-[2_1_32.5rem]"
          />
          </CardBoundary>
          <CardBoundary name={tr("시스템", "system status")} isKo={isKo}>
          <HomeSystemCard healthState={health} mementoState={memento} tr={tr} className="flex-[1_1_18.75rem]" />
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
          <CardBoundary name={tr("오늘 루틴", "today's routines")} isKo={isKo}>
          <HomeRoutinesCard tr={tr} isKo={isKo} className="flex-[2_1_18.75rem]" />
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
        description={tr("진행 중인 응답만 멈추고 대기열에 남은 작업은 유지돼요.", "Only the running turn stops; queued items stay.")}
        cancelLabel={tr("취소", "Cancel")}
        confirmLabel={tr("응답 중단", "Stop turn")}
        onConfirm={() => (stopTarget ? confirmStopAgentTurn(stopTarget) : undefined)}
      />
    </PageFrame>
  );
}
