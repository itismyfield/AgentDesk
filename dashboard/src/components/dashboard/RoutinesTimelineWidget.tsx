import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import { CalendarDays, ChevronRight, FileText, MessageSquare, Play, RefreshCw } from "lucide-react";
import { getDiscordChannelInfo, getRoutineRuns, getRoutines, pauseRoutine, resumeRoutine, type RoutineRecord, type RoutineRunRecord } from "../../api";
import { ApiRequestError, request } from "../../api/httpClient";
import { startAccessDenied } from "../startActions";
import { RoutineForm } from "./RoutineForm";
import { RoutineSkipReason } from "./RoutineSkipReason";
import { runNowResponse, type RoutineDisplayRecord } from "../../api/routines";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { Button } from "../../kit/free/button-clean";
import { EmptyState } from "../../kit/free/empty-state-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { Switch } from "../../kit/free/switch-clean";
import { pollWhileVisible } from "../../lib/pollWhileVisible";
import { useNow } from "../../lib/useNow";
import { formatDiscordWebUrl, isDiscordSnowflake, normalizeDiscordMessageUrl } from "../agent-manager/discord-routing";
import { Cap, CardSkeleton, InspSection, Num, ROW_HOVER_CLASS, SectionCard, SELECTED_ROW_STYLE, StatusDot } from "../common/KitPrimitives";
import { Drawer } from "../common/overlay/Drawer";
import { useToast } from "../common/overlay/ToastProvider";
import type { TFunction } from "./model";
import { RoutineArchiveCalendar } from "./RoutineArchiveCalendar";
import { buildRoutineBoard, DAY_LABELS, resolveRoutineAgent, toKstDateKey } from "./routineBoard";
import { RoutineDetailBody, routineDetailTitle } from "./RoutineDetail";
import { isRoutineOverdue, routineDisplay, routineSchedule, filterLabel, formatRelative, formatScheduleAbsolute, canChangeRoutine, parseTime, ROUTINE_FILTERS, runInputQueued, runSummaryLabel, runStatusTone, sortRoutinesChronologically, statusLabel, statusTone, type RoutineFilter, DOT_TONE } from "./routineModel";
import { RoutineTimeline, type RoutineTimelineScale } from "./RoutineTimeline";

let cachedGuildId: string | null = null;
function useDiscordGuildId(sampleChannelId: string | null): string | null {
  const [guildId, setGuildId] = useState(cachedGuildId);
  useEffect(() => {
    if (guildId || !sampleChannelId) return undefined;
    let active = true;
    getDiscordChannelInfo(sampleChannelId).then((info) => { if (active && info.guild_id) { cachedGuildId = info.guild_id; setGuildId(info.guild_id); } }).catch(() => {});
    return () => { active = false; };
  }, [guildId, sampleChannelId]);
  return guildId;
}

function restartKey(routine: RoutineRecord): string | undefined {
  const result = routine.last_run?.result_json;
  if (routine.status !== "enabled") return undefined;
  if (routine.user_stopped_until) return routine.user_stopped_until;
  return result && typeof result === "object" && "restart_key" in result && typeof result.restart_key === "string" ? result.restart_key : undefined;
}

type ReturnTarget = { element: HTMLElement | null; routineId: string | null };

export function RoutinesTimelineWidget({ t, localeTag, language, archive = false, autoOpenCreate = false, onAutoOpenConsumed, linkedId, onCloseLinked }: { linkedId?: string | null; onCloseLinked?: () => void; autoOpenCreate?: boolean; onAutoOpenConsumed?: () => void; archive?: boolean; t: TFunction; localeTag: string; language: "ko" | "en" | "ja" | "zh" }) {
  const m = (ko: string, en: string, ja = en, zh = en) => t({ ko, en, ja, zh });
  const [scheduleFilter, setFilter] = useState<RoutineFilter>("all");
  const filter = archive ? "archive" : scheduleFilter;
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<string | null>(null);
  const [expanded, setExpanded] = useState({ off: false, test: false });
  const [routines, setRoutines] = useState<RoutineRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(false);
  const [denied, setDenied] = useState(false);
  const [refreshFailed, setRefreshFailed] = useState(false);
  const [reloadKey, setReloadKey] = useState(0);
  const [selection, setSelection] = useState<{ id: string; archive: boolean } | null>(null);
  const selectedRoutineId = selection?.archive === archive ? selection.id : !archive ? linkedId ?? null : null;
  const [selectedRuns, setSelectedRuns] = useState<RoutineRunRecord[]>([]);
  const [runsLoading, setRunsLoading] = useState(false);
  const [runsError, setRunsError] = useState(false);
  const [pendingIds, setPendingIds] = useState<ReadonlySet<string>>(() => new Set());
  const [runningIds, setRunningIds] = useState<ReadonlySet<string>>(() => new Set());
  const listGeneration = useRef(0);
  const now = useNow(60_000);
  const optimistic = useRef(new Map<string, string>());
  const listRef = useRef<HTMLUListElement>(null);
  const routinesRef = useRef<RoutineRecord[]>([]);
  routinesRef.current = routines;
  const filterRef = useRef<typeof filter | null>(null);
  const returnTarget = useRef<ReturnTarget>({ element: null, routineId: null });
  const pendingFocus = useRef<ReturnTarget | null>(null);
  const [scale, setScale] = useState<RoutineTimelineScale>("day");
  const toast = useToast();

  useEffect(() => {
    let mounted = true;
    const replace = filterRef.current !== filter;
    filterRef.current = filter;
    const load = async (quiet: boolean) => {
      const requestId = ++listGeneration.current;
      if (!quiet) {
        setError(false);
        setRefreshFailed(false);
        setLoading(true);
        if (replace) {
          routinesRef.current = [];
          setRoutines([]);
        }
      }
      const keepRows = routinesRef.current.length > 0;
      try {
        const next = filter === "archive"
          ? (await Promise.all([getRoutines(), getRoutines({ status: "detached" })])).flat()
          : await getRoutines(filter === "all" ? undefined : { status: filter });
        if (!mounted || requestId !== listGeneration.current) return;
        const p = optimistic.current;
        setRoutines(p.size ? next.map((item) => (p.has(item.id) ? { ...item, status: p.get(item.id)! } : item)) : next);
        setError(false);
        setDenied(false);
        setRefreshFailed(false);
      } catch (cause) {
        if (!mounted || requestId !== listGeneration.current) return;
        setDenied(startAccessDenied(cause));
        if (keepRows) setRefreshFailed(true);
        else setError(true);
      } finally {
        if (mounted && requestId === listGeneration.current) setLoading(false);
      }
    };
    void load(false);
    const stop = pollWhileVisible(() => void load(true), 60_000);
    return () => { mounted = false; stop(); };
  }, [filter, reloadKey]);

  const consumed = useRef(false);
  useEffect(() => {
    if (!autoOpenCreate) { consumed.current = false; return; }
    if (consumed.current || loading || archive) return;
    consumed.current = true;
    if (!error && !refreshFailed && !denied) setCreating(true);
    onAutoOpenConsumed?.();
  }, [autoOpenCreate, loading, archive, error, refreshFailed, denied, onAutoOpenConsumed]);

  const workspaceAgents = useWorkspaceAgents();
  const sortedRoutines = useMemo(() => {
    const ordered = sortRoutinesChronologically(routines);
    return ["enabled", "paused", "detached"].flatMap((status) => ordered.filter((routine) => routine.status === status))
      .concat(ordered.filter((routine) => !["enabled", "paused", "detached"].includes(routine.status)));
  }, [routines]);
  const activeCount = routines.filter((r) => r.status === "enabled").length;
  const selectedRoutine = selectedRoutineId ? routines.find((r) => r.id === selectedRoutineId) ?? null : null;
  const grouped = filter === "all";
  const groups = [
    { key: "main", label: "", rows: sortedRoutines.filter(r => !grouped || (!r.is_test && r.status === "enabled")), open: true },
    { key: "off", label: m("꺼진 루틴", "Inactive routines"), rows: grouped ? sortedRoutines.filter(r => !r.is_test && r.status !== "enabled") : [], open: expanded.off },
    { key: "test", label: m("시험용 루틴", "Test routines"), rows: grouped ? sortedRoutines.filter(r => r.is_test) : [], open: expanded.test },
  ] as const;
  const board = useMemo(() => buildRoutineBoard(
    grouped && !expanded.test ? routines.filter(r => !r.is_test) : routines, now, language, t, workspaceAgents,
  ), [expanded.test, grouped, language, now, routines, t, workspaceAgents]);
  const saved = (record: RoutineDisplayRecord) => {
    listGeneration.current++;
    if (creating) {
      setCreating(false);
      setFilter("all");
      setSelection({ id: record.id, archive: false });
    } else {
      setEditing(null);
      setRoutines(rows => rows.map(row => row.id === record.id ? { ...row, ...record } : row));
    }
    if (record.is_test) setExpanded(prev => ({ ...prev, test: true }));
    setReloadKey(v => v + 1);
  };
  const canEdit = selectedRoutine && canChangeRoutine(selectedRoutine);
  const threadOf = (r: RoutineRecord | null) => {
    const result = r?.last_run?.result_json;
    const inputThread = runInputQueued(r?.last_run) && typeof result === "object" && result != null &&
      "input_thread_id" in result && typeof result.input_thread_id === "string" ? result.input_thread_id : null;
    const thread = isDiscordSnowflake(inputThread) ? inputThread : r?.discord_thread_id;
    return isDiscordSnowflake(thread) ? thread : null;
  };
  const guildId = useDiscordGuildId(routines.map(threadOf).find((thread) => thread != null) ?? null);
  const threadUrlFor = (r: RoutineRecord | null) => {
    const thread = threadOf(r);
    return guildId && thread ? formatDiscordWebUrl(guildId, thread) : null;
  };

  useEffect(() => {
    if (!selectedRoutineId) { setSelectedRuns([]); setRunsError(false); setRunsLoading(false); return; }
    let mounted = true; setRunsLoading(true); setRunsError(false);
    void getRoutineRuns(selectedRoutineId, 8).then((runs) => { if (mounted) setSelectedRuns(runs); }).catch(() => { if (mounted) setRunsError(true); }).finally(() => { if (mounted) setRunsLoading(false); });
    return () => { mounted = false; };
  }, [selectedRoutineId, reloadKey]);

  const detailOpen = Boolean(selectedRoutine);
  useEffect(() => {
    if (detailOpen || !pendingFocus.current) return undefined;
    const target = pendingFocus.current;
    pendingFocus.current = null;
    const timer = window.setTimeout(() => {
      const el = target.element?.isConnected && target.element.getClientRects().length ? target.element : null;
      const row = target.routineId ? listRef.current?.querySelector<HTMLElement>(`[data-row="${CSS.escape(target.routineId)}"]`) : null;
      (el ?? row)?.focus();
    }, 0);
    return () => window.clearTimeout(timer);
  }, [detailOpen]);

  useEffect(() => {
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      const key = event.key.toLowerCase();
      if ((key !== "j" && key !== "k") || event.altKey || event.ctrlKey || event.metaKey || event.defaultPrevented) return;
      if (document.activeElement && document.activeElement !== document.body) return;
      const list = listRef.current, first = list?.querySelector<HTMLElement>("[data-row]");
      if (!list || !first) return;
      event.preventDefault();
      const selected = selectedRoutineId ? list.querySelector<HTMLElement>(`[data-row="${CSS.escape(selectedRoutineId)}"]`) : null;
      (selected ?? first).focus();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [selectedRoutineId]);

  const openRoutine = (routineId: string, trigger: HTMLElement) => {
    returnTarget.current = { element: trigger, routineId };
    setSelection({ id: routineId, archive });
  };
  const closeDetail = () => {
    if (linkedId) onCloseLinked?.();
    pendingFocus.current = returnTarget.current;
    setEditing(null);
    setSelection(null);
  };

  const toggleRoutine = async (routineId: string) => {
    const routine = routines.find((item) => item.id === routineId);
    if (!routine || !canChangeRoutine(routine) || pendingIds.has(routineId)) return;
    const previous = routine.status, pausing = previous === "enabled", next = pausing ? "paused" : "enabled";
    if (pausing && grouped && !routine.is_test) setExpanded(prev => ({ ...prev, off: true }));
    optimistic.current.set(routineId, next);
    setRoutines((list) => list.map((item) => (item.id === routineId ? { ...item, status: next } : item)));
    setPendingIds((cur) => new Set(cur).add(routineId));
    try {
      await (pausing ? pauseRoutine(routineId) : resumeRoutine(routineId));
      optimistic.current.delete(routineId);
      setReloadKey((v) => v + 1);
    } catch {
      optimistic.current.delete(routineId);
      setRoutines((list) => list.map((item) => (item.id === routineId ? { ...item, status: previous } : item)));
      const { title } = routineDisplay(routine, t);
      toast.show({ variant: "error", message: pausing ? m(`${title} 일시정지하지 못했어요.`, `Could not pause ${title}.`) : m(`${title} 다시 켜지 못했어요.`, `Could not resume ${title}.`) });
    } finally { setPendingIds((cur) => { const c = new Set(cur); c.delete(routineId); return c; }); }
  };

  const runNow = async (routine: RoutineRecord) => {
    const until = restartKey(routine);
    if ((routine.wake_on_check && !until) || runningIds.has(routine.id) || routine.status !== "enabled" || Boolean(routine.in_flight_run_id)) return;
    const { title } = routineDisplay(routine, t);
    setRunningIds((cur) => new Set(cur).add(routine.id));
    try {
      const res = await request(`/api/routines/${encodeURIComponent(routine.id)}/run-now`, { method: "POST", body: "{}", headers: until ? { "x-agentdesk-restart-key": until } : undefined, timeoutMs: 60_000, maxRetries: 0, suppressErrorToast: true }, runNowResponse);
      const failed = runStatusTone(res.outcome.status) === "danger";
      toast.show({ variant: failed ? "warning" : "success", message: `${title} · ${res.outcome.status === "queued" ? m("조건 검사를 예약했어요", "Check queued", "条件の確認を予約しました", "已安排条件检查") : runSummaryLabel(res.outcome, t)}` });
      setReloadKey((v) => v + 1);
    } catch (error) {
      let message = m(`${title} 즉시 실행에 실패했어요.`, `Could not run ${title}.`);
      if (until && error instanceof ApiRequestError) {
        if (error.status === 404) message = m("작업 기록을 찾을 수 없어 다시 시작할 수 없어요.", "The routine no longer exists.");
        else if (error.status === 409) message = m("작업 상태가 바뀌어 이 중지 기록으로는 다시 시작할 수 없어요.", "The routine changed. This restart no longer applies.");
        else if (error.serverCode === "worker_node_missing" || error.serverCode === "worker_node_stale") message = m("맡은 컴퓨터가 연결되지 않았어요. 연결되면 다시 눌러 주세요.", "The assigned computer is offline. Try again when it reconnects.");
        setReloadKey((v) => v + 1);
      }
      toast.show({ variant: "error", message });
    } finally { setRunningIds((cur) => { const c = new Set(cur); c.delete(routine.id); return c; }); }
  };

  const detail = (
    <Drawer open={detailOpen} title={routineDetailTitle(selectedRoutine, t)} width="min(520px, 100vw)" onClose={closeDetail}
      closeLabel={m("상세 닫기", "Close detail", "詳細を閉じる", "关闭详情")}>
      {selectedRoutine ? (
        canEdit && editing === selectedRoutine.id ? (
          <RoutineForm key={selectedRoutine.id} routine={selectedRoutine} t={t} language={language} onSaved={saved} onCancel={() => setEditing(null)} />
        ) : <RoutineDetailBody routine={selectedRoutine} threadUrl={threadUrlFor(selectedRoutine)}
          runs={selectedRuns.filter((run) => run.routine_id === selectedRoutine.id)} runsLoading={runsLoading} runsError={runsError}
          t={t} localeTag={localeTag} language={language} now={now}
          agentName={selectedRoutine.agent_id ? resolveRoutineAgent(selectedRoutine.agent_id, language, workspaceAgents).name : undefined}
          action={<>
            {canEdit && <Button size="sm" variant="secondary" onClick={() => setEditing(selectedRoutine.id)}>{m("루틴 수정", "Edit routine")}</Button>}
            {!archive && (
            <Button size="sm" variant="primary" icon={<Play size={14} aria-hidden />} loading={runningIds.has(selectedRoutine.id)} disabled={selectedRoutine.status !== "enabled" || Boolean(selectedRoutine.in_flight_run_id) || runningIds.has(selectedRoutine.id) || (selectedRoutine.wake_on_check && !restartKey(selectedRoutine))} className="min-h-11 min-[900px]:min-h-0" data-testid="routine-detail-run-now" onClick={() => void runNow(selectedRoutine)}>
              {restartKey(selectedRoutine) ? m("지금 다시 시작", "Restart now", "今すぐ再開", "立即重启") : m("지금 실행", "Run now", "今すぐ実行", "立即运行")}
            </Button>
          )}</>} />
      ) : null}
    </Drawer>
  );

  if (filter === "archive") {
    return (
      <>
        <RoutineArchiveCalendar
          t={t} localeTag={localeTag} today={toKstDateKey(now)} weekdays={DAY_LABELS[language]}
          routines={routines} onOpen={openRoutine} listError={error || refreshFailed}
          reloadKey={reloadKey} onRefresh={() => setReloadKey((key) => key + 1)}
        />
        {detail}
      </>
    );
  }

  const refreshLabel = m("루틴 새로고침", "Refresh routines", "ルーチンを再読み込み", "刷新例程");

  return (
    <div className="flex min-w-0 flex-col gap-3.5" data-testid="routines-timeline" aria-busy={loading}>
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div className="min-w-0 max-w-full flex-auto" data-testid="routines-filter-controls">
          <SegmentedControl variant="tray" size="sm" aria-label={m("상태로 거르기", "Filter by status", "状態で絞り込む", "按状态筛选")} value={filter} onChange={(v) => setFilter(v)} options={ROUTINE_FILTERS.map((item) => ({ value: item, label: filterLabel(item, t) }))} />
        </div>
        <div className="flex max-w-full flex-wrap items-center gap-2">
          <Button size="sm" disabled={denied} onClick={() => setCreating(true)}>{m("새 루틴", "New routine")}</Button>
          {loading && routines.length === 0 ? null : <Cap className="font-display tabular-nums" data-testid="routines-active-count">{m("켜짐", "Active", "有効", "活跃")} {activeCount}/{routines.length}</Cap>}
          <Button variant="secondary" size="sm" aria-label={refreshLabel} title={refreshLabel} icon={<RefreshCw size={14} aria-hidden className={loading ? "motion-safe:animate-spin" : ""} />} onClick={() => setReloadKey((v) => v + 1)}>
            {m("새로고침", "Refresh", "更新", "刷新")}
          </Button>
        </div>
      </div>

      {denied ? (
        <p role="alert">{m("루틴을 읽을 권한이 없어요. 운영자에게 접근 권한을 확인해 주세요.", "You cannot read routines. Check access with the operator.")}</p>
      ) : null}
      {refreshFailed && !error ? (
        <p role="alert" data-testid="routines-refresh-error" className="m-0 text-sm text-[var(--fg-muted)]">
          {m("목록을 새로 읽지 못했어요. 마지막 목록을 보여 드려요.", "Could not refresh the list. Showing the last one.", "一覧を更新できませんでした。最後の一覧を表示しています。", "无法刷新列表，仍显示上次的列表。")}
        </p>
      ) : null}
      {error ? (
        <SectionCard title={m("루틴", "Routines")}>
          <InspSection className="items-start gap-3">
            <p role="alert" className="m-0 text-sm text-[var(--fg-muted)]">{m("루틴 목록을 불러오지 못했어요. 새로고침해 주세요.", "Routines could not be loaded. Try refreshing.")}</p>
            <Button variant="secondary" size="sm" icon={<RefreshCw size={14} aria-hidden />} onClick={() => setReloadKey((v) => v + 1)}>{m("다시 불러오기", "Try again")}</Button>
          </InspSection>
        </SectionCard>
      ) : loading && routines.length === 0 ? (
        <SectionCard title={m("루틴 불러오는 중", "Loading routines")} testId="routines-loading"><CardSkeleton label={m("루틴 불러오는 중", "Loading routines")} rows={5} /></SectionCard>
      ) : routines.length === 0 ? (
        <EmptyState data-testid="routines-empty" icon={<CalendarDays size={18} aria-hidden />} title={m("표시할 루틴이 없어요.", "No routines to show.")} text={filter === "all" ? m("에이전트에게 정기 작업을 맡기면 이곳에 반복 예약이 나타나요.", "Routines appear here once an agent takes on recurring work.") : m("이 상태의 루틴이 없어요.", "No routines have this status.")} action={filter === "all" ? undefined : <Button variant="secondary" size="sm" onClick={() => setFilter("all")}>{filterLabel("all", t)}</Button>} />
      ) : (
        <>
          <RoutineTimeline board={board} scale={scale} onScaleChange={setScale} selectedId={selectedRoutineId} onOpen={openRoutine} t={t} />

          <SectionCard title={m("반복 예약", "Recurring schedules", "繰り返し予約", "重复安排")}>
            <ul ref={listRef} className="@container/routine-list m-0 list-none divide-y divide-[var(--line-soft)] border-t border-[var(--line-soft)] p-0" data-testid="routines-timeline-list" onKeyDown={(event) => {
              const lower = event.key.toLowerCase(), down = event.key === "ArrowDown" || lower === "j", up = event.key === "ArrowUp" || lower === "k";
              if ((!down && !up) || event.altKey || event.ctrlKey || event.metaKey) return;
              const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLElement>("[data-row]")), idx = buttons.indexOf(event.target as HTMLElement);
              if (idx >= 0) { event.preventDefault(); buttons[Math.max(0, Math.min(buttons.length - 1, idx + (down ? 1 : -1)))]?.focus(); }
            }}>
              {groups.map(({ key, label, rows, open }) => (
                <Fragment key={key}>
                  {key !== "main" && grouped && <li>
                    <button type="button" aria-expanded={open} onClick={() => setExpanded(prev => ({ ...prev, [key]: !open }))}
                      className="flex min-h-11 w-full items-center gap-2 px-4 text-left text-sm font-medium text-[var(--fg-muted)] hover:text-[var(--fg)]">
                      <ChevronRight size={15} aria-hidden className={open ? "rotate-90" : ""} />{label} <Num>{rows.length}</Num>
                    </button>
                  </li>}
                  {open && rows.map((routine) => {
                    const enabled = routine.status === "enabled", selected = selectedRoutineId === routine.id, due = parseTime(routine.next_due_at);
                    const { title, description } = routineDisplay(routine, t), schedule = routineSchedule(routine, language);
                    const owner = routine.agent_id ? resolveRoutineAgent(routine.agent_id, language, workspaceAgents).name : null;
                    const nextText = !enabled ? statusLabel(routine, t) : due != null ? formatScheduleAbsolute(due, now, localeTag, t) : m("다음 시각 미정", "Not scheduled");
                    const relative = enabled && due != null ? formatRelative(due, localeTag, now) : null, latest = runSummaryLabel(routine.last_run, t), threadUrl = threadUrlFor(routine);
                    const sourceUrl = normalizeDiscordMessageUrl(routine.source_message_url);
                    const overdue = isRoutineOverdue(routine, now);
                    const reason = overdue ? routine.overdue_reason ?? m("예약이 시작되기를 기다려요.", "Waiting for the schedule to start.") : null;
                    const nextPhrase = overdue ? `${m("밀림", "Overdue")} · ${nextText}` : enabled && due != null ? `${m("다음", "next", "次回", "下次")} ${nextText}` : nextText;
                    const rowLabel = [title, description, owner, schedule, nextPhrase, reason, enabled && statusLabel(routine, t), latest].filter(Boolean).join(", ");
                    const runningNow = runningIds.has(routine.id) || Boolean(routine.in_flight_run_id), switchLocked = !canChangeRoutine(routine), switchPending = pendingIds.has(routine.id);
                    const restart = restartKey(routine) ? m("지금 다시 시작", "Restart now", "今すぐ再開", "立即重启") : undefined;
                    const switchLabel = routine.status === "detached" ? m(`${title} 자동 실행 · 분리된 루틴이라 켜고 끌 수 없어요`, `${title} automatic runs · detached routines cannot be switched`) : m(`${title} 자동 실행`, `${title} automatic runs`);
                    return (
                      <li key={routine.id} data-selected={selected || undefined} className={`flex min-w-0 flex-wrap items-center gap-2 py-2.5 pr-1 pl-3 sm:pr-2 sm:pl-4 ${ROW_HOVER_CLASS}`} style={selected ? SELECTED_ROW_STYLE : undefined}>
                        <div className="relative flex min-w-0 flex-1 items-center gap-3 @max-[48rem]/routine-list:basis-full">
                          <button type="button" data-row={routine.id} data-testid={`routine-row-${routine.id}`} aria-current={selected ? "true" : undefined} aria-label={rowLabel} onClick={(e) => openRoutine(routine.id, e.currentTarget)} className="flex min-h-11 min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1 after:absolute after:inset-0 border-0 bg-transparent p-0 text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--th-focus-ring,var(--accent))]">
                            <StatusDot tone={DOT_TONE[statusTone(routine)]} />
                            <span className="flex min-w-0 flex-1 flex-col gap-0.5 text-[13px] leading-5 [overflow-wrap:anywhere] @max-[48rem]/routine-list:basis-[85%]">
                              <strong className={enabled ? "font-medium text-[var(--fg)]" : "font-medium text-[var(--fg-muted)]"}>{title}</strong>
                              {description && <span className="text-[var(--fg-muted)]">{description}</span>}
                              {reason && <span className="text-[var(--fg-muted)]">{reason}</span>}
                            </span>
                            <span className="flex w-44 min-w-0 flex-col text-xs leading-5 text-[var(--fg-muted)] [overflow-wrap:anywhere] @max-[48rem]/routine-list:ml-5 @max-[48rem]/routine-list:w-auto">
                              <span>{schedule}</span>
                              {owner && <span>{owner}</span>}
                            </span>
                            <span className="flex w-28 flex-col text-xs leading-5 @max-[48rem]/routine-list:w-auto">
                              <Num>{nextPhrase}</Num>
                              {relative && <Cap>{relative}</Cap>}
                            </span>
                          </button>
                          <span className="flex w-24 flex-col text-xs leading-5 text-[var(--fg-muted)] @max-[48rem]/routine-list:w-auto">
                            {enabled && <span>{statusLabel(routine, t)}</span>}
                            <span className="inline-flex items-center gap-1.5"><StatusDot tone={DOT_TONE[runStatusTone(routine.last_run?.status)]} /><RoutineSkipReason run={routine.last_run} routine={routine} t={t} /></span>
                          </span>
                        </div>
                        <div className="ml-auto flex shrink-0 items-center">
                          <Button size="sm" variant="ghost" icon={<Play size={14} aria-hidden />} loading={runningIds.has(routine.id)} disabled={!enabled || runningNow || (routine.wake_on_check && !restartKey(routine))} className="min-h-11! min-w-11! shrink-0" data-testid={`routine-run-now-${routine.id}`} title={restart ?? m("지금 실행", "Run now", "今すぐ実行", "立即运行")} aria-label={restart ?? m(`${title} 지금 실행`, `Run ${title} now`)} onClick={() => void runNow(routine)}>{restart}</Button>
                          {threadUrl ? <a href={threadUrl} target="_blank" rel="noreferrer" data-testid={`routine-thread-${routine.id}`} aria-label={m(`${title} 디스코드 스레드 열기`, `Open ${title} Discord thread`)} className="inline-flex size-11 shrink-0 items-center justify-center rounded-[var(--r-sm)] text-[var(--fg-muted)] hover:text-[var(--fg)] @max-[36rem]/routine-list:hidden"><MessageSquare size={16} aria-hidden /></a> : null}
                          {sourceUrl ? <a href={sourceUrl} target="_blank" rel="noopener noreferrer" data-testid={`routine-source-${routine.id}`} aria-label={m(`${title} 디스코드 원본 메시지 열기`, `Open ${title} original Discord message`, `${title} の Discord 元メッセージを開く`, `打开 ${title} 的 Discord 原始消息`)} title={m("디스코드 원본 메시지", "Original Discord message", "Discord 元メッセージ", "Discord 原始消息")} className="inline-flex size-11 shrink-0 items-center justify-center rounded-[var(--r-sm)] text-[var(--fg-muted)] hover:text-[var(--fg)] @max-[36rem]/routine-list:hidden"><FileText size={16} aria-hidden /></a> : null}
                          <span className="inline-flex size-11 shrink-0 items-center justify-center">
                            <Switch size="sm" checked={enabled} disabled={switchLocked || switchPending} aria-busy={switchPending || undefined} aria-label={switchLabel} data-testid={`routine-switch-${routine.id}`} onChange={() => void toggleRoutine(routine.id)} />
                          </span>
                        </div>
                      </li>
                    );
                  })}
                </Fragment>
              ))}
            </ul>
          </SectionCard>
        </>
      )}
      <Drawer open={creating && !denied} title={m("새 루틴", "New routine")} onClose={() => setCreating(false)}>
        {creating && !denied && <RoutineForm t={t} language={language} onSaved={saved} onCancel={() => setCreating(false)} />}
      </Drawer>
      {detail}
    </div>
  );
}
