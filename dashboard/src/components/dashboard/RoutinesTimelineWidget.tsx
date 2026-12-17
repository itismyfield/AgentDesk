import { useEffect, useMemo, useRef, useState } from "react";
import { CalendarDays, MessageSquare, Play, RefreshCw, Repeat2 } from "lucide-react";
import { getDiscordChannelInfo, getRoutineRuns, getRoutines, pauseRoutine, resumeRoutine, type RoutineRecord, type RoutineRunRecord } from "../../api";
import { generatedResponse, request } from "../../api/httpClient";
import { patchRoutineExecutionNode } from "../../api/routines";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { EmptyState } from "../../kit/free/empty-state-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { Switch } from "../../kit/free/switch-clean";
import { RunWindow, type WindowAgent } from "../../kit/pro/run-window";
import { ScheduledRuns, type ScheduleAgent, type ScheduleDay, type ScheduledRunsLabels, type ScheduledTask } from "../../kit/pro/scheduled-runs";
import { pollWhileVisible } from "../../lib/pollWhileVisible";
import { useNow } from "../../lib/useNow";
import type { Agent } from "../../types";
import { avatarRoster, botAvatarFor, botAvatarStill, type BotAvatar } from "../agent-avatar/botAvatar";
import { formatDiscordWebUrl, isDiscordSnowflake } from "../agent-manager/discord-routing";
import { Cap, CardSkeleton, Chip, InspSection, Num, ROW_HOVER_CLASS, SectionCard, SELECTED_ROW_STYLE, StatusDot, type ChipTone, type DotTone } from "../common/KitPrimitives";
import { Modal } from "../common/overlay/Modal";
import { BottomSheet } from "../common/overlay/BottomSheet";
import { useToast } from "../common/overlay/ToastProvider";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import type { TFunction } from "./model";
import { RoutineArchiveCalendar } from "./RoutineArchiveCalendar";
import { RoutineDetailBody, RoutineDetailPane, routineDetailTitle } from "./RoutineDetail";
import { describeRoutinePurpose, describeRoutineSchedule, filterLabel, formatRelative, formatScheduleAbsolute, isRoutineRunning, parseTime, ROUTINE_FILTERS, runStatusLabel, runStatusTone, sortRoutinesChronologically, statusLabel, statusTone, type RoutineFilter, type RoutineTone } from "./routineModel";

export { describeRoutinePurpose, describeRoutineSchedule, sortRoutinesChronologically, summarizeRoutineRunResult } from "./routineModel";
export type { RoutineRunResultSummary } from "./routineModel";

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

const KST_OFFSET_MS = 9 * 3_600_000;
const DAY_MINUTES = 1440;
const DOT_TONE: Record<RoutineTone, DotTone> = { info: "info", success: "ok", warn: "warn", neutral: "neutral", danger: "err" };
const CHIP_TONE: Record<RoutineTone, ChipTone> = { info: "info", success: "ok", warn: "warn", neutral: "neutral", danger: "err" };
const DAY_LABELS: Record<"ko" | "en" | "ja" | "zh", readonly string[]> = {
  ko: ["일", "월", "화", "수", "목", "금", "토"],
  en: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
  ja: ["日", "月", "火", "水", "木", "金", "土"],
  zh: ["日", "一", "二", "三", "四", "五", "六"],
};
const SESSION_LABELS: Record<"ko" | "en" | "ja" | "zh", string[]> = {
  ko: ["오전 00–09", "주간 09–15", "오후 15–20", "야간 20–24"],
  en: ["00–09", "09–15", "15–20", "20–24"],
  ja: ["午前 00–09", "日中 09–15", "午後 15–20", "夜間 20–24"],
  zh: ["上午 00–09", "日间 09–15", "下午 15–20", "夜间 20–24"],
};
const sessionBand = (h: number) => (h < 9 ? 0 : h < 15 ? 1 : h < 20 ? 2 : 3);

function toKstMinutesFromMidnight(epochMs: number): number {
  const kst = new Date(epochMs + KST_OFFSET_MS);
  return kst.getUTCHours() * 60 + kst.getUTCMinutes();
}

function toKstDateKey(epochMs: number): string {
  return new Date(epochMs + KST_OFFSET_MS).toISOString().slice(0, 10);
}

function parseCronStartMinutes(schedule: string | null | undefined): number | null {
  if (!schedule) return null;
  const match = schedule.trim().match(/^(\d{1,2})(?:,\d{1,2})*\s+(\d{1,2})(?:-\d{1,2})?\s+/);
  if (!match) return null;
  const minute = Number(match[1]);
  const hour = Number(match[2]);
  if (!Number.isInteger(minute) || minute < 0 || minute > 59) return null;
  if (!Number.isInteger(hour) || hour < 0 || hour > 23) return null;
  return hour * 60 + minute;
}

function resolveRoutineAgent(
  agentId: string,
  language: "ko" | "en" | "ja" | "zh",
  agents?: readonly Agent[] | null,
  rosterMap?: Map<string, BotAvatar>,
): ScheduleAgent {
  const matched = agents?.find((item) => item.id === agentId || item.role_id === agentId);
  const fallbackName =
    agentId === "personal-obiseo"
      ? language === "ko" ? "원비서" : "Obiseo"
      : agentId === "personal-yobiseo"
        ? language === "ko" ? "지비서" : "Yobiseo"
        : agentId.replace(/^(?:personal|team|agent|bot)-/i, "");
  const name = matched ? localeName(language, matched) : fallbackName || agentId;
  return { name, mark: botAvatarStill(botAvatarFor(matched?.id ?? agentId, rosterMap)) };
}

export interface RoutineRunWindowModel {
  routine: RoutineRecord;
  range: [number, number];
  startMin: number;
  endMin: number;
  nowMin: number;
  purpose: string;
  agent?: WindowAgent;
  isSelected: boolean;
  isLiveRunning: boolean;
  dueTomorrowOrLater: boolean;
  /** Next due time in epoch ms. The ruler clamps `startMin`, so text uses this instead. */
  dueMs: number | null;
}

/** Builds a read-only [0, 1440] KST daily RunWindow summary from the selected or nearest enabled routine. */
export function buildRoutineRunWindowModel(
  routines: RoutineRecord[],
  now: number,
  language: "ko" | "en" | "ja" | "zh",
  t: TFunction,
  selectedRoutineId?: string | null,
  workspaceAgents?: readonly Agent[] | null,
): RoutineRunWindowModel | null {
  const nowMin = toKstMinutesFromMidnight(now);
  const todayKey = toKstDateKey(now);

  const extractSlot = (routine: RoutineRecord) => {
    const liveRunning = isRoutineRunning(routine);
    const dueMs = parseTime(routine.next_due_at);
    const startedMs = parseTime(routine.last_run?.started_at) ?? parseTime(routine.last_run_at);
    const rawStartMin = liveRunning
      ? toKstMinutesFromMidnight(startedMs ?? now)
      : dueMs != null
        ? toKstMinutesFromMidnight(dueMs)
        : parseCronStartMinutes(routine.schedule);
    if (rawStartMin == null) return null;

    const durationMin =
      typeof routine.timeout_secs === "number" && Number.isFinite(routine.timeout_secs) && routine.timeout_secs > 0
        ? Math.max(15, Math.min(240, Math.round(routine.timeout_secs / 60)))
        : 30;
    const startMin = Math.max(0, Math.min(DAY_MINUTES - 10, rawStartMin));
    const endMin = Math.min(DAY_MINUTES, Math.max(startMin + 10, rawStartMin + durationMin));
    const dueTomorrowOrLater = dueMs != null && dueMs > now && toKstDateKey(dueMs) > todayKey;
    return { routine, startMin, endMin, dueMs, liveRunning, dueTomorrowOrLater };
  };

  let picked: (ReturnType<typeof extractSlot> & { isSelected: boolean }) | null = null;
  if (selectedRoutineId) {
    const selected = routines.find((item) => item.id === selectedRoutineId);
    const slot = selected ? extractSlot(selected) : null;
    if (slot) picked = { ...slot, isSelected: true };
  }

  if (!picked) {
    const candidates = routines
      .filter((item) => item.status === "enabled")
      .map((item) => extractSlot(item))
      .filter((slot): slot is NonNullable<ReturnType<typeof extractSlot>> => slot !== null)
      .sort((a, b) => {
        if (a.liveRunning !== b.liveRunning) return a.liveRunning ? -1 : 1;
        const aFutureDue = a.dueMs != null && a.dueMs >= now ? a.dueMs - now : null;
        const bFutureDue = b.dueMs != null && b.dueMs >= now ? b.dueMs - now : null;
        if (aFutureDue != null && bFutureDue != null) return aFutureDue - bFutureDue;
        if (aFutureDue != null) return -1;
        if (bFutureDue != null) return 1;
        const aForwardMin = (a.startMin - nowMin + DAY_MINUTES) % DAY_MINUTES;
        const bForwardMin = (b.startMin - nowMin + DAY_MINUTES) % DAY_MINUTES;
        return aForwardMin - bForwardMin || a.routine.name.localeCompare(b.routine.name);
      });
    if (candidates[0]) {
      picked = { ...candidates[0], isSelected: false };
    }
  }

  if (!picked) return null;

  const agentMeta = picked.routine.agent_id
    ? resolveRoutineAgent(picked.routine.agent_id, language, workspaceAgents)
    : undefined;

  return {
    routine: picked.routine,
    range: [0, DAY_MINUTES],
    startMin: picked.startMin,
    endMin: picked.endMin,
    nowMin,
    purpose: describeRoutinePurpose(picked.routine, t),
    agent: picked.routine.agent_id && agentMeta ? { id: picked.routine.agent_id, name: agentMeta.name } : undefined,
    isSelected: picked.isSelected,
    isLiveRunning: picked.liveRunning,
    dueTomorrowOrLater: picked.dueTomorrowOrLater,
    dueMs: picked.dueMs,
  };
}

function matchesCronDowField(dowField: string, jsDow: number): boolean {
  const f = dowField.trim();
  if (f === "*" || f === "?") return true;
  for (const part of f.split(",")) {
    const stepParts = part.split("/");
    const step = stepParts[1] ? Number(stepParts[1]) : 1;
    const rangeStr = stepParts[0];
    if (rangeStr === "*") {
      if (jsDow % step === 0) return true;
      continue;
    }
    if (rangeStr.includes("-")) {
      const [loRaw, hiRaw] = rangeStr.split("-").map(Number);
      const lo = loRaw === 7 ? 0 : loRaw;
      const hi = hiRaw === 7 ? 0 : hiRaw;
      if (Number.isInteger(lo) && Number.isInteger(hi)) {
        if (lo <= hi && jsDow >= lo && jsDow <= hi && (jsDow - lo) % step === 0) return true;
      }
      continue;
    }
    const val = Number(rangeStr);
    if (Number.isInteger(val) && (val % 7) === jsDow) return true;
  }
  return false;
}

function expandRoutineWeekSlots(routine: RoutineRecord, baseMs: number, weekEndMs: number): Array<{ day: number; session: number }> {
  const slots: Array<{ day: number; session: number }> = [];
  const seen = new Set<string>();
  const addSlot = (day: number, session: number) => {
    const key = `${day}:${session}`;
    if (!seen.has(key) && day >= 0 && day < 7) {
      seen.add(key);
      slots.push({ day, session });
    }
  };

  const due = parseTime(routine.next_due_at);
  if (due != null && due >= baseMs && due < weekEndMs) {
    const day = Math.floor((due - baseMs) / 86_400_000);
    addSlot(day, sessionBand(new Date(due).getHours()));
  }

  const parts = (routine.schedule ?? "").trim().split(/\s+/);
  const cronStartMin = parseCronStartMinutes(routine.schedule);
  if (parts.length >= 5 && cronStartMin !== null && (parts[2] === "*" || parts[2] === "?") && (parts[3] === "*" || parts[3] === "?")) {
    const session = sessionBand(Math.floor(cronStartMin / 60));
    for (let d = 0; d < 7; d += 1) {
      const dateObj = new Date(baseMs + d * 86_400_000);
      if (matchesCronDowField(parts[4], dateObj.getDay())) {
        addSlot(d, session);
      }
    }
  }
  return slots;
}

/** Picks differing name tokens to distinguish routines that share the same purpose. */
export function buildRoutineDistinguishers(names: readonly string[]): Map<string, string> {
  const result = new Map<string, string>();
  if (names.length < 2) return result;
  const tokenized = names.map((name) => ({ name, tokens: name.split(/[-_\s]+/).filter(Boolean) }));
  const docFreq = new Map<string, number>();
  for (const { tokens } of tokenized) {
    for (const lower of new Set(tokens.map((t) => t.toLowerCase()))) {
      docFreq.set(lower, (docFreq.get(lower) ?? 0) + 1);
    }
  }
  for (const { name, tokens } of tokenized) {
    const unique = tokens.filter((t) => docFreq.get(t.toLowerCase()) === 1);
    const differing = unique.length > 0
      ? unique
      : tokens.filter((t) => (docFreq.get(t.toLowerCase()) ?? 0) < tokenized.length);
    if (differing.length > 0) result.set(name, differing.join("-"));
  }
  return result;
}

export function buildScheduledRunsModel(
  routines: RoutineRecord[],
  now: number,
  language: "ko" | "en" | "ja" | "zh",
  t: TFunction,
  workspaceAgents?: readonly Agent[] | null,
) {
  const start = new Date(now); start.setHours(0, 0, 0, 0);
  const baseMs = start.getTime(), weekEndMs = baseMs + 7 * 86_400_000;
  const labels = DAY_LABELS[language] ?? DAY_LABELS.en;
  const days: ScheduleDay[] = Array.from({ length: 7 }, (_, i) => { const d = new Date(baseMs + i * 86_400_000); return { label: labels[d.getDay()], date: `${d.getMonth() + 1}/${d.getDate()}` }; });
  const sessions = SESSION_LABELS[language] ?? SESSION_LABELS.en;
  const current = { day: 0, session: sessionBand(new Date(now).getHours()) };
  const rosterMap = workspaceAgents ? avatarRoster(workspaceAgents) : undefined;
  const agentMap = new Map<string, ScheduleAgent>();
  const enabledList = sortRoutinesChronologically(routines).filter((r) => r.status === "enabled").slice(0, 18);
  const purposeGroups = new Map<string, string[]>();
  for (const r of enabledList) {
    const p = describeRoutinePurpose(r, t);
    const group = purposeGroups.get(p);
    if (group) group.push(r.name);
    else purposeGroups.set(p, [r.name]);
  }
  const distinguishersByPurpose = new Map<string, Map<string, string>>();
  for (const [purpose, names] of purposeGroups) {
    if (names.length > 1) distinguishersByPurpose.set(purpose, buildRoutineDistinguishers(names));
  }
  const cellCounts = new Map<string, number>();
  const tasks: ScheduledTask[] = enabledList.map((routine) => {
    const rawSlots = expandRoutineWeekSlots(routine, baseMs, weekEndMs);
    const reservedSlots = rawSlots.filter((slot) => {
      const key = `${slot.day}:${slot.session}`;
      const used = cellCounts.get(key) ?? 0;
      if (used >= 5) return false;
      cellCounts.set(key, used + 1);
      return true;
    });
    let meta: ScheduleAgent | undefined;
    if (routine.agent_id) {
      meta = agentMap.get(routine.agent_id) ?? resolveRoutineAgent(routine.agent_id, language, workspaceAgents, rosterMap);
      agentMap.set(routine.agent_id, meta);
    }
    const basePurpose = describeRoutinePurpose(routine, t);
    const tag = distinguishersByPurpose.get(basePurpose)?.get(routine.name) ?? null;
    const title = tag ? `${tag} · ${basePurpose}` : basePurpose;
    return {
      id: routine.id,
      title,
      usage: 20,
      agent: meta?.name,
      mark: meta?.mark,
      description: `${routine.name} · ${describeRoutineSchedule(routine.schedule, language)}`,
      reserved: reservedSlots[0],
      reservedSlots: reservedSlots.length > 0 ? reservedSlots : undefined,
    };
  });
  const seenNames = new Set<string>();
  const agents = Array.from(agentMap.values()).filter((item) => {
    if (seenNames.has(item.name)) return false;
    seenNames.add(item.name);
    return true;
  });
  return { days, sessions, current, tasks, agents };
}

type ReturnTarget = { element: HTMLElement | null; routineId: string | null };

export function RoutinesTimelineWidget({ t, localeTag, language, archive = false }: { archive?: boolean; t: TFunction; localeTag: string; language: "ko" | "en" | "ja" | "zh" }) {
  const m = (ko: string, en: string, ja = en, zh = en) => t({ ko, en, ja, zh });
  const [scheduleFilter, setFilter] = useState<RoutineFilter>("all");
  const filter = archive ? "all" : scheduleFilter;
  const [routines, setRoutines] = useState<RoutineRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(false);
  const [refreshFailed, setRefreshFailed] = useState(false);
  const [reloadKey, setReloadKey] = useState(0);
  const [nodeReloadKey, setNodeReloadKey] = useState(0);
  const [selection, setSelection] = useState<{ id: string; archive: boolean } | null>(null);
  const selectedRoutineId = selection?.archive === archive ? selection.id : null;
  const [selectedRuns, setSelectedRuns] = useState<RoutineRunRecord[]>([]);
  const [runsLoading, setRunsLoading] = useState(false);
  const [runsError, setRunsError] = useState(false);
  const [pendingIds, setPendingIds] = useState<ReadonlySet<string>>(() => new Set());
  const [runningIds, setRunningIds] = useState<ReadonlySet<string>>(() => new Set());
  const [savingNodes, setSavingNodes] = useState<ReadonlySet<string>>(() => new Set());
  const nodeWrites = useRef(new Set<string>());
  const listGeneration = useRef(0);
  const now = useNow(30_000);
  const optimistic = useRef(new Map<string, string>());
  const listRef = useRef<HTMLUListElement>(null);
  const routinesRef = useRef<RoutineRecord[]>([]);
  routinesRef.current = routines;
  const filterRef = useRef<RoutineFilter | null>(null);
  const returnTarget = useRef<ReturnTarget>({ element: null, routineId: null });
  const pendingFocus = useRef<ReturnTarget | null>(null);
  const isMobile = useIsMobile(), split = !isMobile, toast = useToast();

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
        const next = await getRoutines(filter === "all" ? undefined : { status: filter });
        if (!mounted || requestId !== listGeneration.current) return;
        const p = optimistic.current;
        setRoutines(p.size ? next.map((item) => (p.has(item.id) ? { ...item, status: p.get(item.id)! } : item)) : next);
        setError(false);
        setRefreshFailed(false);
      } catch {
        if (!mounted || requestId !== listGeneration.current) return;
        if (keepRows) setRefreshFailed(true);
        else setError(true);
      } finally {
        if (mounted && requestId === listGeneration.current) setLoading(false);
      }
    };
    void load(false);
    const stop = pollWhileVisible(() => void load(true), 60_000);
    return () => { mounted = false; stop(); };
  }, [filter, reloadKey, nodeReloadKey]);

  const workspaceAgents = useWorkspaceAgents();
  const sortedRoutines = useMemo(() => sortRoutinesChronologically(routines), [routines]);
  const activeCount = routines.filter((r) => r.status === "enabled").length;
  const selectedRoutine = selectedRoutineId ? routines.find((r) => r.id === selectedRoutineId) ?? null : null;
  const runWindowModel = useMemo(
    () => buildRoutineRunWindowModel(routines, now, language, t, selectedRoutineId, workspaceAgents),
    [language, now, routines, selectedRoutineId, t, workspaceAgents],
  );
  const scheduleBoard = useMemo(() => buildScheduledRunsModel(routines, now, language, t, workspaceAgents), [language, now, routines, t, workspaceAgents]);
  const scheduleLabels = useMemo<Partial<ScheduledRunsLabels>>(() => ({
    title: m("7일 실행 배치표", "7-day routine board", "7日間ルーチン配置表", "7日例程排程表"),
    close: m("닫기", "Close", "閉じる", "关闭"),
    statNames: {
      files: m("파일", "Files", "ファイル", "文件"),
      pr: m("변경 요청", "Pull requests", "プルリクエスト", "合并请求"),
      tests: m("테스트", "Tests", "テスト", "测试"),
      messages: m("메시지", "Messages", "メッセージ", "消息"),
      issues: m("이슈", "Issues", "課題", "问题"),
      links: m("링크", "Links", "リンク", "链接"),
    },
    pastSession: m("지난 세션", "Past session", "過去のセッション", "已过时段"),
    cellFull: m("카드 2개로 꽉 참", "Full (2 cards)", "カード2枚で満杯", "已满（2张卡片）"),
    underOnePercent: m("남은 용량 1% 미만", "Under 1% remaining", "残り容量1%未満", "剩余容量不足1%"),
    remainingCapacity: (pct) => m(`남은 용량 ${pct}%`, `${pct}% remaining`, `残り容量 ${pct}%`, `剩余容量 ${pct}%`),
    missingUsage: m("사용량 값이 없어 배치할 수 없음", "Cannot place without usage value", "使用量がなく配置できません", "缺少用量，无法排入"),
    noWholeSession: m("통째로 들어갈 세션이 없음", "No single session fits", "一括で入るセッションがありません", "没有可完整容纳的时段"),
    insufficientSplitCapacity: m("나눠도 남은 용량이 부족함", "Not enough capacity even when split", "分割しても残り容量が不足", "拆分后剩余容量仍不足"),
    insufficientTotalCapacity: m("전체를 담을 용량이 부족함", "Not enough total capacity", "全体を収める容量が不足", "总容量不足"),
    insufficientCapacity: m("용량 부족", "Insufficient capacity", "容量不足", "容量不足"),
    samePosition: m("이미 같은 위치", "Already in this slot", "すでに同じ位置", "已在同一位置"),
    autoCompleteAnnounce: (placed, failedCount) => m(
      `자동 배치 완료: 작업 ${placed}개 배치${failedCount ? `, ${failedCount}개는 용량 부족` : ""}`,
      `Auto-placement complete: ${placed} placed${failedCount ? `, ${failedCount} over capacity` : ""}`,
      `自動配置完了: ${placed}件配置${failedCount ? `、${failedCount}件は容量不足` : ""}`,
      `自动排程完成：已排入 ${placed} 项${failedCount ? `，${failedCount} 项容量不足` : ""}`,
    ),
    splitPlanPrefix: (parts) => m(`${parts}조각으로 나눠 `, `Split into ${parts} parts: `, `${parts}分割で `, `拆分为 ${parts} 段：`),
    unavailablePlan: (reason) => m(`불가: ${reason}`, `Unavailable: ${reason}`, `不可: ${reason}`, `不可用：${reason}`),
    unavailableTargetPlan: (reason) => m(`불가 · ${reason}`, `Unavailable · ${reason}`, `不可 · ${reason}`, `不可用 · ${reason}`),
    targetAvailable: (pos, plan) => m(`${pos}: 놓을 수 있음 · ${plan}`, `${pos}: Available · ${plan}`, `${pos}: 配置可能 · ${plan}`, `${pos}：可放置 · ${plan}`),
    targetUnavailable: (pos, reason) => m(`${pos}: 놓을 수 없음 · ${reason}`, `${pos}: Unavailable · ${reason}`, `${pos}: 配置不可 · ${reason}`, `${pos}：不可放置 · ${reason}`),
    cannotPlaceKeepChoosing: (reason) => m(`놓을 수 없음: ${reason}. 계속 옮길 곳을 고르세요.`, `Cannot place: ${reason}. Choose another slot.`, `配置不可: ${reason}。別の枠を選んでください。`, `无法放置：${reason}。请继续选择其他时段。`),
    placedAnnounce: (title, plan) => m(`${title} 배치 완료: ${plan}`, `Placed ${title}: ${plan}`, `${title} を配置: ${plan}`, `已排入 ${title}：${plan}`),
    moveCancelled: (title) => m(`${title} 옮기기 취소`, `Cancelled moving ${title}`, `${title} の移動をキャンセル`, `已取消移动 ${title}`),
    pastSessionReadOnlyAnnounce: m("지난 세션의 작업은 옮길 수 없습니다. Enter로 상세만 볼 수 있습니다.", "Tasks in past sessions cannot be moved. Press Enter for details.", "過去のセッションのタスクは移動できません。Enterで詳細を表示します。", "已过时段的任务无法移动，按 Enter 查看详情。"),
    pickedAnnounce: (title, targetDesc) => m(`${title} 집음. 방향키로 옮길 곳을 고르고 Space나 Enter로 놓습니다. ${targetDesc}`, `Picked up ${title}. Use arrow keys to choose a slot and press Space or Enter to drop. ${targetDesc}`, `${title} を選択。矢印キーで移動先を選び、SpaceまたはEnterで配置します。${targetDesc}`, `已选中 ${title}。用方向键选择时段，按 Space 或 Enter 放置。${targetDesc}`),
    insufficientWithReason: (reason) => m(`용량 부족 · ${reason}`, `Over capacity · ${reason}`, `容量不足 · ${reason}`, `容量不足 · ${reason}`),
    unplaceableTag: m("배치 불가", "Unplaceable", "配置不可", "无法排入"),
    unplaceableWithReason: (reason) => m(`배치 불가 · ${reason}`, `Unplaceable · ${reason}`, `配置不可 · ${reason}`, `无法排入 · ${reason}`),
    unplaceableLabel: (reason) => m(`배치 불가: ${reason}`, `Unplaceable: ${reason}`, `配置不可: ${reason}`, `无法排入：${reason}`),
    partLabel: (part, total) => m(`${part}/${total} 조각`, `Part ${part}/${total}`, `${part}/${total} 分割`, `第 ${part}/${total} 段`),
    requiredPctLabel: (pct) => m(`필요량 ${pct}%`, `Requires ${pct}%`, `必要量 ${pct}%`, `需占 ${pct}%`),
    noUsageValue: m("사용량 값 없음", "No usage value", "使用量なし", "无用量值"),
    pastHint: m("지난 세션이라 옮길 수 없습니다. Enter로 상세를 봅니다.", "Past session; press Enter to view details.", "過去のセッションのため移動できません。Enterで詳細を表示します。", "已过时段无法移动，按 Enter 查看详情。"),
    moveHint: m("클릭하거나 Enter·Space를 눌러 루틴 일정 상세를 확인해요.", "Click or press Enter or Space to inspect routine schedule details.", "クリックまたはEnter・Spaceで詳細を表示します。", "点击或按 Enter / Space 查看例程详情。"),
    agentLabel: m("에이전트", "Agent", "エージェント", "代理"),
    sessionLabel: m("세션", "Session", "セッション", "时段"),
    waitingStatus: m("대기 중", "Unscheduled", "待機中", "待排程"),
    requiredLabel: m("필요량", "Capacity", "必要量", "所需容量"),
    thisPartPct: (pct) => m(` (이 조각 ${pct}%)`, ` (this part ${pct}%)`, ` (この分割 ${pct}%)`, `（本段 ${pct}%）`),
    pastDetailHint: m("지난 세션이라 옮길 수 없습니다.", "Past session; cannot be moved.", "過去のセッションのため移動できません。", "已过时段，无法移动。"),
    sheetMoveHint: m("아래에서 옮길 세션을 고르면 나뉘는 결과를 먼저 보여 줍니다.", "Select a target session below to preview split placement.", "下で移動先セッションを選ぶと分割結果を表示します。", "在下方选择目标时段即可预览拆分结果。"),
    desktopMoveHint: m("끌어서 옮기거나 Space로 집어 방향키로 옮깁니다.", "Drag to move, or press Space and use arrow keys.", "ドラッグするかSpaceと矢印キーで移動します。", "拖动或按 Space 配合方向键移动。"),
    agentGroupLabel: m("에이전트 강조", "Highlight agent", "エージェント強調", "高亮代理"),
    agentHighlightLabel: (name) => m(`${name} 작업 강조`, `Highlight ${name} routines`, `${name} のタスクを強調`, `高亮 ${name} 的例程`),
    agentTaskCount: (sel, cnt) => sel ? m(`${sel} ${cnt}개`, `${sel} · ${cnt}`, `${sel} ${cnt}件`, `${sel} ${cnt}项`) : m(`작업 ${cnt}개`, `${cnt} routines`, `タスク ${cnt}件`, `${cnt} 项例程`),
    modeGroupLabel: m("배치 방식", "Placement mode", "配置モード", "排程方式"),
    autoMode: m("자동", "Auto", "自動", "自动"),
    manualMode: m("수동", "Manual", "手動", "手动"),
    queueLabel: m("배치 대기", "Unscheduled", "未配置", "待排程"),
    remainingCountLabel: (cnt) => m(`남은 작업 ${cnt}개`, `${cnt} unscheduled`, `残りタスク ${cnt}件`, `剩余 ${cnt} 项`),
    allPlaced: m("모든 작업을 배치했습니다.", "All routines scheduled.", "すべてのタスクを配置しました。", "已排入全部例程。"),
    noTasks: m("배치할 작업이 없습니다.", "No routines to place.", "配置するタスクがありません。", "没有可排程的例程。"),
    boardLabel: m("날짜별 세션 배치", "Sessions by day", "日別セッション配置", "按日时段排程"),
    cellAriaLabel: (day, session, meterPct, count, isPast, cellPlan) => m(
      `${day} ${session}, 사용 ${meterPct}%, 카드 ${count}개${isPast ? ", 지난 세션" : ""}${cellPlan ? (cellPlan.ok ? ", 놓을 수 있음" : `, 놓을 수 없음: ${cellPlan.reason ?? ""}`) : ""}`,
      `${day} ${session}, ${meterPct}% used, ${count} cards${isPast ? ", past session" : ""}${cellPlan ? (cellPlan.ok ? ", available" : `, unavailable: ${cellPlan.reason ?? ""}`) : ""}`,
      `${day} ${session}、使用 ${meterPct}%、カード ${count}枚${isPast ? "、過去のセッション" : ""}${cellPlan ? (cellPlan.ok ? "、配置可能" : `、配置不可: ${cellPlan.reason ?? ""}`) : ""}`,
      `${day} ${session}，已用 ${meterPct}%，${count} 张卡片${isPast ? "，已过时段" : ""}${cellPlan ? (cellPlan.ok ? "，可放置" : `，不可放置：${cellPlan.reason ?? ""}`) : ""}`,
    ),
    morePieces: (cnt) => m(`외 ${cnt}개 조각`, `+${cnt} more parts`, `ほか${cnt}件`, `另 ${cnt} 段`),
    moveTargetTitle: m("옮길 세션", "Target session", "移動先セッション", "目标时段"),
    selectSession: m("세션을 고르세요", "Select a session", "セッションを選択", "请选择时段"),
    moveHere: m("여기로 옮기기", "Move here", "ここへ移動", "移至此处"),
  }), [t]);
  const guildId = useDiscordGuildId(routines.find((r) => isDiscordSnowflake(r.discord_thread_id))?.discord_thread_id ?? null);
  const threadUrlFor = (r: RoutineRecord | null) => guildId && r && isDiscordSnowflake(r.discord_thread_id) ? formatDiscordWebUrl(guildId, r.discord_thread_id) : null;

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
    pendingFocus.current = returnTarget.current;
    setSelection(null);
  };

  const toggleRoutine = async (routineId: string) => {
    const routine = routines.find((item) => item.id === routineId);
    if (!routine || pendingIds.has(routineId) || (routine.status !== "enabled" && routine.status !== "paused")) return;
    const previous = routine.status, pausing = previous === "enabled", next = pausing ? "paused" : "enabled";
    optimistic.current.set(routineId, next);
    setRoutines((list) => list.map((item) => (item.id === routineId ? { ...item, status: next } : item)));
    setPendingIds((cur) => new Set(cur).add(routineId));
    try {
      await (pausing ? pauseRoutine(routineId) : resumeRoutine(routineId));
      optimistic.current.delete(routineId);
      setReloadKey((v) => v + 1);
    } catch (err) {
      optimistic.current.delete(routineId);
      setRoutines((list) => list.map((item) => (item.id === routineId ? { ...item, status: previous } : item)));
      const reason = err instanceof Error ? err.message : String(err);
      toast.show({ variant: "error", message: pausing ? m(`${routine.name} 일시정지하지 못했어요: ${reason}`, `Could not pause ${routine.name}: ${reason}`) : m(`${routine.name} 다시 켜지 못했어요: ${reason}`, `Could not resume ${routine.name}: ${reason}`) });
    } finally { setPendingIds((cur) => { const c = new Set(cur); c.delete(routineId); return c; }); }
  };

  const saveNode = async (id: string, node: string | null) => {
    const writes = nodeWrites.current;
    if (writes.has(id)) return;
    writes.add(id);
    setSavingNodes(new Set(writes));
    try {
      const { execution_node } = await patchRoutineExecutionNode(id, node);
      listGeneration.current += 1;
      setRoutines((list) => list.map((item) => item.id === id ? { ...item, execution_node } : item));
      setNodeReloadKey((key) => key + 1);
      toast.show({ variant: "success", message: execution_node === null
        ? m("실행 노드 지정을 해제했어요.", "Execution node cleared.", "実行ノードの指定を解除しました。", "已取消执行节点指定。")
        : m("실행 노드를 저장했어요.", "Execution node saved.", "実行ノードを保存しました。", "已保存执行节点。") });
    } catch {
      toast.show({ variant: "error", message: m("실행 노드를 저장하지 못했어요.", "Could not save the execution node.", "実行ノードを保存できませんでした。", "无法保存执行节点。") });
    } finally {
      writes.delete(id);
      setSavingNodes(new Set(writes));
    }
  };

  const runNow = async (routine: RoutineRecord) => {
    if (runningIds.has(routine.id) || routine.status !== "enabled" || Boolean(routine.in_flight_run_id)) return;
    setRunningIds((cur) => new Set(cur).add(routine.id));
    try {
      const res = await request(`/api/routines/${encodeURIComponent(routine.id)}/run-now`, { method: "POST", body: "{}", timeoutMs: 60_000, maxRetries: 0, suppressErrorToast: true }, generatedResponse("RoutineRunNowResponse"));
      if (res?.outcome?.status === "failed") {
        const detail = res.outcome.error ? `: ${res.outcome.error}` : "";
        toast.show({ variant: "warning", message: m(`${routine.name} 실행이 실패로 끝났어요${detail}`, `${routine.name} finished with failure${detail}`) });
      } else {
        toast.show({ variant: "success", message: m(`${routine.name} 루틴을 바로 실행했어요.`, `Triggered ${routine.name} now.`) });
      }
      setReloadKey((v) => v + 1);
    } catch (err) {
      toast.show({ variant: "error", message: m(`${routine.name} 즉시 실행 실패: ${err instanceof Error ? err.message : String(err)}`, `Could not run ${routine.name}: ${String(err)}`) });
    } finally { setRunningIds((cur) => { const c = new Set(cur); c.delete(routine.id); return c; }); }
  };

  const routineBody = selectedRoutine ? (
    <RoutineDetailBody routine={selectedRoutine} threadUrl={threadUrlFor(selectedRoutine)}
      runs={selectedRuns.filter((run) => run.routine_id === selectedRoutine.id)} runsLoading={runsLoading} runsError={runsError}
      savingNode={savingNodes.has(selectedRoutine.id)} onSaveNode={(node) => void saveNode(selectedRoutine.id, node)}
      t={t} localeTag={localeTag} language={language} now={now} />
  ) : null;

  if (archive) {
    const Detail = isMobile ? BottomSheet : Modal;
    return (
      <>
        <RoutineArchiveCalendar
          t={t} localeTag={localeTag} today={toKstDateKey(now)} weekdays={DAY_LABELS[language]}
          routines={routines} onOpen={openRoutine} listError={error || refreshFailed}
          reloadKey={reloadKey} onRefresh={() => setReloadKey((key) => key + 1)}
        />
        <Detail open={detailOpen} title={routineDetailTitle(selectedRoutine, t)} onClose={closeDetail}
          closeLabel={m("상세 닫기", "Close detail", "詳細を閉じる", "关闭详情")}>
          {routineBody}
        </Detail>
      </>
    );
  }

  const detailContent = selectedRoutine ? (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-[var(--r-sm)] border border-[var(--line-soft)] bg-[var(--bg-1)] px-3 py-2.5">
        <Cap className="[word-break:keep-all]">{selectedRoutine.status === "enabled" ? m("예약 시각 전이라도 지금 바로 1회 실행할 수 있어요.", "Run this routine immediately outside its schedule.") : m("활성 상태인 루틴만 즉시 실행할 수 있어요.", "Enable this routine before running it now.")}</Cap>
        <Button size="sm" variant="primary" icon={<Play size={14} />} loading={runningIds.has(selectedRoutine.id)} disabled={selectedRoutine.status !== "enabled" || Boolean(selectedRoutine.in_flight_run_id) || runningIds.has(selectedRoutine.id)} data-testid="routine-detail-run-now" onClick={() => void runNow(selectedRoutine)}>
          {m("지금 실행", "Run now", "今すぐ実行", "立即运行")}
        </Button>
      </div>
      {routineBody}
    </div>
  ) : null;

  const refreshLabel = m("루틴 새로고침", "Refresh routines", "ルーチンを再読み込み", "刷新例程");
  const dueIso = runWindowModel?.dueMs != null ? new Date(runWindowModel.dueMs + KST_OFFSET_MS).toISOString() : "";
  const dueWhen = `${dueIso.slice(5, 7)}/${dueIso.slice(8, 10)} ${dueIso.slice(11, 16)} KST`;
  // The ruler shows only a clock position and clamps late starts, so a run due on a later day states its real date and time.
  const dueLaterNote = m(`내일 이후 예정 · ${dueWhen}`, `Due ${dueWhen}`, `明日以降の予定 · ${dueWhen}`, `明天或之后 · ${dueWhen}`);
  const runWindowTitle = runWindowModel?.isSelected
    ? m("선택한 루틴 일간 실행 창 (KST · 읽기 전용)", "Selected routine daily window (KST · read-only)", "選択ルーチンの日次実行枠（KST · 読み取り専用）", "所选例程日间运行窗口（KST · 只读）")
    : m("다음 활성 루틴 일간 실행 창 (KST · 읽기 전용)", "Next active routine daily window (KST · read-only)", "次回有効ルーチンの日次実行枠（KST · 読み取り専用）", "下次活跃例程日间运行窗口（KST · 只读）");

  return (
    <div className="flex min-w-0 flex-col gap-3.5" data-testid="routines-timeline" aria-busy={loading}>
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div className="min-w-0 max-w-full flex-auto" data-testid="routines-filter-controls">
          <SegmentedControl variant="tray" size="sm" aria-label={m("상태로 거르기", "Filter by status", "状態で絞り込む", "按状态筛选")} value={filter} onChange={(v) => setFilter(v)} options={ROUTINE_FILTERS.map((item) => ({ value: item, label: filterLabel(item, t) }))} />
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {loading && routines.length === 0 ? null : <Cap className="font-display tabular-nums" data-testid="routines-active-count">{m("활성", "Active", "有効", "活跃")} {activeCount}/{routines.length}</Cap>}
          <Button variant="secondary" size="sm" aria-label={refreshLabel} title={refreshLabel} icon={<RefreshCw size={14} aria-hidden className={loading ? "motion-safe:animate-spin" : ""} />} onClick={() => setReloadKey((v) => v + 1)}>
            {m("새로고침", "Refresh", "更新", "刷新")}
          </Button>
        </div>
      </div>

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
          {runWindowModel ? (
            <section
              data-testid="routines-run-window"
              className="min-w-0 [&_.aui-run-window]:h-auto! [&_.aui-run-window]:max-w-none! [&_.aui-run-window-frame]:gap-2! [&_.aui-run-window-frame]:px-3.5! [&_.aui-run-window-frame]:py-3! [&_.aui-run-window-ruler]:h-11!"
            >
              <RunWindow
                range={runWindowModel.range}
                start={runWindowModel.startMin}
                end={runWindowModel.endMin}
                now={runWindowModel.nowMin}
                agent={runWindowModel.agent}
                label={runWindowModel.purpose}
                title={runWindowTitle}
                pointInTime={!runWindowModel.isLiveRunning}
                labels={{
                  title: runWindowTitle,
                  label: runWindowModel.purpose,
                  actionLabel: m("열기", "Open", "開く", "打开"),
                  windowSlider: m("실행 창", "Window", "実行枠", "窗口"),
                  startSlider: m("시작", "Start", "開始", "开始"),
                  endSlider: m("종료", "End", "終了", "结束"),
                  runningNow: runWindowModel.isLiveRunning
                    ? m("현재 실행 중", "Running now", "現在実行中", "正在运行")
                    : runWindowModel.dueTomorrowOrLater
                      ? dueLaterNote
                      : m("예정 실행 시간대 (KST)", "In scheduled window (KST)", "予定実行時間帯 (KST)", "处于预定时间窗 (KST)"),
                  startsIn: (dur) =>
                    runWindowModel.dueTomorrowOrLater
                      ? dueLaterNote
                      : m(`KST 기준 ${dur} 후 시작`, `Starts in ${dur} (KST)`, `KST基準 ${dur}後に開始`, `KST 基准 ${dur}后开始`),
                  endedAgo: (dur) =>
                    runWindowModel.dueTomorrowOrLater
                      ? m(
                          `금일 창 ${dur} 전 경과 · 다음 ${dueWhen}`,
                          `Today's slot passed ${dur} ago · next ${dueWhen}`,
                          `本日の枠は${dur}前に経過 · 次回 ${dueWhen}`,
                          `今日窗口已过 ${dur} · 下次 ${dueWhen}`,
                        )
                      : m(
                          `금일 창 ${dur} 전 종료`,
                          `Window ended ${dur} ago`,
                          `本日の枠は${dur}前に終了`,
                          `今日窗口于 ${dur}前结束`,
                        ),
                }}
              />
            </section>
          ) : null}

          <section
            data-testid="routines-scheduled-runs"
            className="min-w-0 overflow-x-auto [scrollbar-width:thin] [&_.aui-scheduled-runs]:max-w-none! [&_.aui-scheduled-runs-agent-mark_img]:size-4! [&_.aui-scheduled-runs-board]:min-w-[684px]! [&_.aui-scheduled-runs-board-scroll]:overflow-x-auto! [&_.aui-scheduled-runs-body]:gap-2.5! [&_.aui-scheduled-runs-body]:p-2! [&_.aui-scheduled-runs-card]:h-[52px]! [&_.aui-scheduled-runs-agent]:min-h-8! [&_.aui-scheduled-runs-agent]:min-w-8! [&_.aui-scheduled-runs-card]:cursor-default! [&_.aui-scheduled-runs-card-mark_img]:size-3.5! [&_.aui-scheduled-runs-cell]:h-auto! [&_.aui-scheduled-runs-cell]:min-h-[40px]! [&_.aui-scheduled-runs-cell]:pb-3.5! [&_.aui-scheduled-runs-detail-hint]:hidden! [&_.aui-scheduled-runs-head]:min-h-9! [&_.aui-scheduled-runs-head]:py-1! [&_.aui-scheduled-runs-modes]:hidden! [&_.aui-scheduled-runs-queue]:min-h-0! [&_.aui-scheduled-runs-queue-list]:max-h-[256px]! [&_.aui-scheduled-runs-row]:grid-cols-[68px_repeat(var(--aui-scheduled-runs-days),minmax(0,1fr))]! [&_.aui-scheduled-runs-slot]:h-[64px]! [&_.aui-scheduled-runs-tapmove]:hidden!"
            onPointerDownCapture={(e) => { if ((e.target as HTMLElement).closest(".aui-scheduled-runs-card")) e.stopPropagation(); }}
            onKeyDownCapture={(e) => { if ((e.key === " " || e.key === "Enter") && (e.target as HTMLElement).closest(".aui-scheduled-runs-card")) e.stopPropagation(); }}
          >
            <ScheduledRuns title={m("7일 실행 배치표", "7-day routine board", "7日間ルーチン配置表", "7日例程排程表")} subtitle={m("읽기 전용 · 시간대별 활성 루틴 밀도와 다음 예정 슬롯을 보여 줘요", "Read-only · active routines mapped onto upcoming 7-day time bands", "読み取り専用 · 時間帯別の有効ルーチン密度と次回予定枠を表示します", "只读 · 按时段展示活跃例程密度与下次预定槽位")} labels={scheduleLabels} tasks={scheduleBoard.tasks} agents={scheduleBoard.agents} days={scheduleBoard.days} sessions={scheduleBoard.sessions} current={scheduleBoard.current} defaultMode="manual" autoStart={false} readOnly hideUsage />
          </section>

          <div className="@container/routines grid min-w-0 grid-cols-1 items-start gap-4 min-[900px]:grid-cols-[minmax(0,1fr)_clamp(320px,36%,430px)]">
            <SectionCard title={m("반복 예약 목록", "Recurring schedules")} count={sortedRoutines.length} aside={<Repeat2 size={14} aria-hidden className="ml-auto text-[var(--fg-muted)]" />}>
              <ul ref={listRef} className="@container/routine-list m-0 list-none divide-y divide-[var(--line-soft)] border-t border-[var(--line-soft)] p-0" data-testid="routines-timeline-list" onKeyDown={(event) => {
                const lower = event.key.toLowerCase(), down = event.key === "ArrowDown" || lower === "j", up = event.key === "ArrowUp" || lower === "k";
                if ((!down && !up) || event.altKey || event.ctrlKey || event.metaKey) return;
                const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLElement>("[data-row]")), idx = buttons.indexOf(event.target as HTMLElement);
                if (idx >= 0) { event.preventDefault(); buttons[Math.max(0, Math.min(buttons.length - 1, idx + (down ? 1 : -1)))]?.focus(); }
              }}>
                {sortedRoutines.map((routine) => {
                  const enabled = routine.status === "enabled", selected = split && selectedRoutineId === routine.id, due = parseTime(routine.next_due_at);
                  const title = describeRoutinePurpose(routine, t), schedule = describeRoutineSchedule(routine.schedule, language);
                  const nextText = !enabled ? statusLabel(routine, t) : due != null ? formatScheduleAbsolute(due, now, localeTag, t) : m("예정 없음", "Not scheduled");
                  const relative = enabled && due != null ? formatRelative(due, localeTag, now) : null, latest = runStatusLabel(routine.last_run?.status, t), threadUrl = threadUrlFor(routine);
                  const nextPhrase = enabled && due != null ? `${m("다음", "next", "次回", "下次")} ${nextText}` : nextText;
                  const rowLabel = `${title} (${routine.name}), ${schedule}, ${nextPhrase}${latest ? `, ${latest}` : ""}`;
                  const runningNow = runningIds.has(routine.id) || Boolean(routine.in_flight_run_id), switchLocked = routine.status !== "enabled" && routine.status !== "paused", switchPending = pendingIds.has(routine.id);
                  const switchLabel = routine.status === "detached" ? m(`${routine.name} 자동 실행 · 분리된 루틴이라 켜고 끌 수 없어요`, `${routine.name} automatic runs · detached routines cannot be switched`) : m(`${routine.name} 자동 실행`, `${routine.name} automatic runs`);
                  return (
                    <li key={routine.id} data-selected={selected || undefined} className={`flex min-w-0 flex-wrap items-center gap-2 px-3 py-2.5 sm:px-4 ${ROW_HOVER_CLASS}`} style={selected ? SELECTED_ROW_STYLE : undefined}>
                      <button type="button" data-row={routine.id} data-testid={`routine-row-${routine.id}`} aria-current={selected ? "true" : undefined} aria-label={rowLabel} onClick={(e) => openRoutine(routine.id, e.currentTarget)} className="flex min-h-11 min-w-[12rem] flex-1 items-center gap-3 border-0 bg-transparent p-0 text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--accent)]">
                        <StatusDot tone={DOT_TONE[statusTone(routine)]} />
                        <span className="flex min-w-0 flex-1 flex-col">
                          <strong className={`truncate text-[13px] leading-5 font-medium ${enabled ? "text-[var(--fg)]" : "text-[var(--fg-muted)]"}`}>{title}</strong>
                          <Cap className="truncate"><span className="font-mono text-[11px]">{routine.name}</span> · {schedule}{routine.agent_id ? ` · ${routine.agent_id}` : ""}</Cap>
                          <span className="hidden text-xs leading-4 tabular-nums text-[var(--fg-dim)] @max-[36rem]/routine-list:block">{nextText}</span>
                        </span>
                        <span className="flex shrink-0 flex-col items-end text-xs @max-[36rem]/routine-list:hidden">
                          <Num className={enabled ? "text-[var(--fg)]" : "text-[var(--fg-muted)]"}>{nextText}</Num>
                          {relative ? <Cap>{relative}</Cap> : null}
                        </span>
                        {latest ? <Chip tone={CHIP_TONE[runStatusTone(routine.last_run?.status)]} className="inline-flex @max-[36rem]/routine-list:hidden">{latest}</Chip> : null}
                      </button>
                      <div className="ml-auto flex shrink-0 items-center gap-1.5">
                        <Button size="sm" variant="secondary" icon={<Play size={13} />} loading={runningIds.has(routine.id)} disabled={!enabled || runningNow} data-testid={`routine-run-now-${routine.id}`} aria-label={m(`${routine.name} 지금 실행`, `Run ${routine.name} now`)} onClick={() => void runNow(routine)}>
                          {m("지금 실행", "Run now")}
                        </Button>
                        {threadUrl ? <a href={threadUrl} target="_blank" rel="noreferrer" data-testid={`routine-thread-${routine.id}`} aria-label={m(`${routine.name} 디스코드 스레드 열기`, `Open ${routine.name} Discord thread`)} className="inline-flex size-11 shrink-0 items-center justify-center rounded-[var(--r-sm)] text-[var(--fg-muted)] hover:text-[var(--fg)]"><MessageSquare size={16} aria-hidden /></a> : null}
                        <span className="inline-flex size-11 shrink-0 items-center justify-center">
                          <Switch size="sm" checked={enabled} disabled={switchLocked || switchPending} aria-busy={switchPending || undefined} aria-label={switchLabel} data-testid={`routine-switch-${routine.id}`} onChange={() => void toggleRoutine(routine.id)} />
                        </span>
                      </div>
                    </li>
                  );
                })}
              </ul>
            </SectionCard>
            {split ? <div className="sticky top-0 flex max-h-[calc(100dvh-7rem)] min-h-[18rem] min-w-0 flex-col"><RoutineDetailPane routine={selectedRoutine} t={t} onClose={closeDetail}>{detailContent}</RoutineDetailPane></div> : null}
          </div>
        </>
      )}
      {!split ? <BottomSheet open={Boolean(selectedRoutine)} onClose={closeDetail} title={routineDetailTitle(selectedRoutine, t)}>{detailContent}</BottomSheet> : null}
    </div>
  );
}
