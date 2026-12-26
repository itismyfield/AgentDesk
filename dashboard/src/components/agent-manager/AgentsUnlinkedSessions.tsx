import { useId, useLayoutEffect, useMemo, useState } from "react";
import { ChevronDown, RotateCcw, X } from "lucide-react";
import { getProviderMeta } from "../../app/providerTheme";
import { formatRelativeTime } from "../../app/shellFormatting";
import { Button } from "../../kit/free/button-clean";
import { IconButton } from "../../kit/free/icon-button-clean";
import type { DispatchedSession } from "../../types";
import AgentPersona from "../AgentPersona";
import { Cap, KitCard, RowButton, StatusDot, cn } from "../common/KitPrimitives";
import { SessionInfoCard } from "../session-panel/SessionInfoCard";
import {
  canCleanupStaleIdleSession,
  canReconcileStaleSession,
  cleanupStaleIdleSession,
  compareSessions,
  isSameSessionRow,
  isStaleIdleSession,
  reconcileStaleSessionTurn,
  sessionLastActivityTs,
  sessionPersona,
  sessionState,
  sessionStateText,
  sessionSummaryCounts,
  sessionTitle,
} from "../session-panel/SessionPanelModel";
import { AgentOverlay } from "./AgentOverlay";
import type { Translator } from "./types";

function isIdleSubagentToolSession(session: DispatchedSession): boolean {
  const { title } = sessionTitle(session);
  const isToolSession =
    /toolu_/i.test(session.session_key) ||
    /toolu_/i.test(session.name ?? "") ||
    /toolu_/i.test(title);
  if (!isToolSession) return false;
  const state = sessionState(session);
  return state === "resting" || state === "closed";
}

function AgentsUnlinkedSessionList({
  sessions,
  locale,
  tr,
  isKo,
  onSessionsChange,
}: {
  sessions: DispatchedSession[];
  locale: string;
  tr: Translator;
  isKo: boolean;
  onSessionsChange?: () => void;
}) {
  const baseId = useId();
  const [open, setOpen] = useState<string | null>(null);
  const [subtoolsOpen, setSubtoolsOpen] = useState(false);
  const [reconcilingKey, setReconcilingKey] = useState<string | null>(null);
  const [verdicts, setVerdicts] = useState<Record<string, { text: string; row: DispatchedSession }>>({});
  useLayoutEffect(() => {
    setVerdicts((prev) => {
      const kept = Object.entries(prev).filter(([key, { text, row }]) => {
        if (text !== "ok" && text !== "disconnected") return true;
        return !sessions.some((s) => s.session_key === key && !isSameSessionRow(s, row));
      });
      return kept.length === Object.keys(prev).length ? prev : Object.fromEntries(kept);
    });
  }, [sessions, verdicts]);
  const effective = useMemo(
    () =>
      sessions
        .filter((s) => verdicts[s.session_key]?.text !== "disconnected")
        .map((s) => (verdicts[s.session_key]?.text === "ok" ? { ...s, status: "idle" as const, last_seen_at: Date.now() } : s)),
    [sessions, verdicts],
  );
  const sorted = useMemo(() => [...effective].sort(compareSessions), [effective]);
  const primarySessions = useMemo(() => sorted.filter((s) => !isIdleSubagentToolSession(s)), [sorted]);
  const idleSubtoolSessions = useMemo(() => sorted.filter((s) => isIdleSubagentToolSession(s)), [sorted]);

  const handleReconcile = async (session: DispatchedSession) => {
    setReconcilingKey(session.session_key);
    try {
      const res = await reconcileStaleSessionTurn(session.session_key);
      const verdict = res.reconciled ? "ok" : (res.reason || tr("아직 응답하는 중이라 그대로 뒀어요.", "Turn is still live; kept as-is."));
      setVerdicts((prev) => ({ ...prev, [session.session_key]: { text: verdict, row: session } }));
      if (res.reconciled) onSessionsChange?.();
    } catch {
      setVerdicts((prev) => ({ ...prev, [session.session_key]: { text: tr("정리 요청에 실패했어요. 다시 시도해 보세요.", "Reconcile failed. Try again."), row: session } }));
    } finally {
      setReconcilingKey(null);
    }
  };

  const handleCleanupIdle = async (session: DispatchedSession) => {
    setReconcilingKey(session.session_key);
    try {
      const res = await cleanupStaleIdleSession(session.session_key);
      const verdict = res.disconnected ? "disconnected" : (res.reason || tr("아직 활성 상태라 세션을 유지했어요.", "Session is still active; kept as-is."));
      setVerdicts((prev) => ({ ...prev, [session.session_key]: { text: verdict, row: session } }));
      if (res.disconnected) onSessionsChange?.();
    } catch {
      setVerdicts((prev) => ({ ...prev, [session.session_key]: { text: tr("정리 요청에 실패했어요. 다시 시도해 보세요.", "Cleanup failed. Try again."), row: session } }));
    } finally {
      setReconcilingKey(null);
    }
  };

  const renderRows = (items: DispatchedSession[], testId?: string) => (
    <ul data-testid={testId} className="m-0 min-w-0 list-none border-y border-(--line-soft) p-0">
      {items.map((session) => {
        const { title, child } = sessionTitle(session);
        const last = sessionLastActivityTs(session);
        const info = session.session_info?.split("\n")[0]?.trim();
        const line = [
          sessionStateText(session, tr),
          child ? tr("백그라운드 작업", "Background job") : null,
          info || (last === null ? null : tr(`마지막 신호 ${formatRelativeTime(last, isKo)}`, `Last signal ${formatRelativeTime(last, isKo)}`)),
        ].filter(Boolean).join(" · ");
        const expanded = open === session.id;
        const detailId = `${baseId}-${session.id}`;
        const stale = isStaleIdleSession(session);
        const note = verdicts[session.session_key]?.text;
        const reconcilable = canReconcileStaleSession(session) && note !== "ok";
        const cleanableIdle = canCleanupStaleIdleSession(session) && note !== "disconnected";
        return (
          <li key={session.id} className="border-t border-(--line-soft) first:border-t-0">
            <div className="flex min-w-0 items-center gap-1.5 pr-2">
              <RowButton data-session-row={session.id} aria-expanded={expanded} aria-controls={expanded ? detailId : undefined} onClick={() => setOpen(expanded ? null : session.id)} className="min-h-14 flex-1 py-2.5 pr-2 text-[13px]">
                <span aria-hidden className="flex"><AgentPersona {...sessionPersona(session)} size={28} /></span>
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-sm leading-5 font-medium" title={session.session_key}>{title}</span>
                  <span className="block truncate text-xs leading-4 text-(--fg-muted)" title={line}>{line}</span>
                </span>
                {note === "ok" || stale ? (
                  <span className="flex shrink-0 items-center gap-1.5 text-xs text-(--fg-dim)">
                    <StatusDot tone={note === "ok" ? "ok" : "neutral"} />{note === "ok" ? tr("정리됨", "Reconciled") : tr("7일 넘게 안 씀", "Unused 7+ days")}
                  </span>
                ) : null}
                <span className="hidden w-20 shrink-0 truncate text-right text-xs text-(--fg-dim) sm:block">{getProviderMeta(session.provider).label}</span>
                <ChevronDown size={16} aria-hidden className={cn("shrink-0 text-(--fg-muted) transition-transform motion-reduce:transition-none", expanded && "rotate-180")} />
              </RowButton>
              {reconcilable ? (
                <Button variant="secondary" size="sm" icon={<RotateCcw size={13} aria-hidden />} loading={reconcilingKey === session.session_key} onClick={() => void handleReconcile(session)} data-testid={`reconcile-session-${session.id}`}>
                  {tr("멈춘 응답 정리", "Reconcile stale turn")}
                </Button>
              ) : cleanableIdle ? (
                <Button variant="secondary" size="sm" loading={reconcilingKey === session.session_key} onClick={() => void handleCleanupIdle(session)} data-testid={`cleanup-session-${session.id}`}>
                  {tr("정리", "Clean up")}
                </Button>
              ) : null}
            </div>
            {note && note !== "ok" ? <Cap className="block px-3 pb-2.5 text-(--warn) sm:px-4" role="status">{note}</Cap> : null}
            {expanded ? <SessionInfoCard id={detailId} session={session} locale={locale} tr={tr} isKo={isKo} /> : null}
          </li>
        );
      })}
    </ul>
  );

  return (
    <div data-testid="agents-sessions" className="flex min-w-0 flex-col gap-3">
      <Cap className="block">
        {tr(
          "에이전트에 붙지 않은 채 열려 있는 세션이에요. 줄을 누르면 실시간 출력이 보이고, 멈춘 응답은 바로 정리할 수 있어요.",
          "Open sessions no agent owns. Open a row to preview live output; stale turns can be reconciled here.",
        )}
      </Cap>
      {primarySessions.length > 0 ? renderRows(primarySessions) : null}
      {idleSubtoolSessions.length > 0 ? (
        <div className="flex min-w-0 flex-col gap-2">
          <Button
            variant="ghost"
            size="sm"
            className="self-start"
            aria-expanded={subtoolsOpen}
            data-testid="toggle-subtool-sessions"
            icon={<ChevronDown size={14} aria-hidden className={cn("transition-transform motion-reduce:transition-none", subtoolsOpen && "rotate-180")} />}
            onClick={() => setSubtoolsOpen((prev) => !prev)}
          >
            {subtoolsOpen
              ? tr(`하위 도구 세션 ${idleSubtoolSessions.length}개 접기`, `Hide ${idleSubtoolSessions.length} sub-tool sessions`)
              : tr(`하위 도구 세션 ${idleSubtoolSessions.length}개 보기`, `Show ${idleSubtoolSessions.length} sub-tool sessions`)}
          </Button>
          {subtoolsOpen ? renderRows(idleSubtoolSessions, "agents-subtool-sessions") : null}
        </div>
      ) : null}
    </div>
  );
}

export function AgentsUnlinkedSessions({
  sessions,
  locale,
  tr,
  isKo,
  onSessionsChange,
}: {
  sessions: DispatchedSession[];
  locale: string;
  tr: Translator;
  isKo: boolean;
  onSessionsChange?: () => void;
}) {
  const [sheetOpen, setSheetOpen] = useState(false);
  if (sessions.length === 0) return null;
  const label = tr("연결되지 않은 세션", "Unlinked sessions");
  return (
    <KitCard as="section" aria-label={label} data-testid="agents-unlinked">
      <RowButton aria-haspopup="dialog" onClick={() => setSheetOpen(true)}>
        <span className="min-w-0 flex-1">
          <span className="block truncate font-medium text-(--fg)">{label} <span className="font-display font-normal text-(--fg-muted) tabular-nums">{sessions.length}</span></span>
          <Cap className="block truncate" data-testid="unlinked-sessions-summary">{sessionSummaryCounts(sessions, tr)}</Cap>
        </span>
        <span className="shrink-0 text-xs font-medium text-(--fg-dim)">{tr("보기", "View")}</span>
      </RowButton>
      {sheetOpen ? (
        <AgentOverlay
          variant="drawer"
          ariaLabel={label}
          onClose={() => setSheetOpen(false)}
          header={(
            <div className="flex min-h-11 items-center justify-between gap-3">
              <span className="text-sm font-semibold">{label}</span>
              <IconButton icon={<X size={15} />} label={tr("닫기", "Close")} onClick={() => setSheetOpen(false)} />
            </div>
          )}
        >
          <AgentsUnlinkedSessionList sessions={sessions} locale={locale} tr={tr} isKo={isKo} onSessionsChange={onSessionsChange} />
        </AgentOverlay>
      ) : null}
    </KitCard>
  );
}
