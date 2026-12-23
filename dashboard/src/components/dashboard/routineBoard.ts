import type { RoutineRecord } from "../../api";
import { localeName } from "../../i18n";
import type { Agent } from "../../types";
import { avatarRoster, botAvatarFor, botAvatarStill, type BotAvatar } from "../agent-avatar/botAvatar";
import type { TFunction } from "./model";
import { KST_OFFSET_MS, describeRoutinePurpose, describeRoutineSchedule, isRoutineRunning, parseTime, runStatusTone } from "./routineModel";

export type RoutineLanguage = "ko" | "en" | "ja" | "zh";
export type RoutineBarState = "past" | "upcoming" | "running" | "failed";

export interface RoutineBar {
  startMin: number;
  endMin: number;
  count: number;
  label: string;
  repeat: string | null;
  state: RoutineBarState;
  mark: { minute: number; state: "running" | "failed" } | null;
}

export interface RoutineBoardRow {
  id: string;
  title: string;
  schedule: string;
  agent: string | null;
  mark: string | null;
  days: RoutineBar[][];
}

export interface RoutineBoardDay {
  weekday: string;
  date: string;
  weekend: boolean;
}

export interface RoutineBoard {
  days: RoutineBoardDay[];
  nowMin: number;
  rows: RoutineBoardRow[];
}

export const DAY_MINUTES = 1440;
export const BOARD_DAYS = 7;
export const DAY_LABELS: Record<RoutineLanguage, readonly string[]> = {
  ko: ["일", "월", "화", "수", "목", "금", "토"],
  en: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
  ja: ["日", "月", "火", "水", "木", "金", "土"],
  zh: ["日", "一", "二", "三", "四", "五", "六"],
};

const DAY_MS = 86_400_000;
const MERGE_GAP_MIN = 120;

export function toKstDateKey(epochMs: number): string {
  return new Date(epochMs + KST_OFFSET_MS).toISOString().slice(0, 10);
}

export function clockLabel(minutes: number): string {
  return `${String(Math.floor(minutes / 60)).padStart(2, "0")}:${String(minutes % 60).padStart(2, "0")}`;
}

const MONTH_NAMES = ["", "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
const WEEKDAY_NAMES = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

function parseCronField(field: string, min: number, max: number, names: readonly string[] = []): Set<number> | null {
  const values = new Set<number>();
  const numeric = field.toUpperCase().replace(/[A-Z]{3}/g, (name) => (names.includes(name) ? String(names.indexOf(name)) : name));
  for (const part of numeric.split(",")) {
    const match = part.match(/^(\*|\?|\d+)(?:-(\d+))?(?:\/(\d+))?$/);
    if (!match) return null;
    const [, first, last, stepText] = match;
    const step = stepText ? Number(stepText) : 1;
    const wildcard = first === "*" || first === "?";
    const start = wildcard ? min : Number(first);
    const end = last != null ? Number(last) : wildcard || stepText ? max : start;
    if (step < 1 || start < min || end > max || start > end) return null;
    for (let value = start; value <= end; value += step) values.add(value);
  }
  return values;
}

function cronSlots(schedule: string | null | undefined, dayStarts: number[]): number[][] | null {
  const parts = (schedule ?? "").trim().split(/\s+/);
  if (parts.length !== 5) return null;
  const minutes = parseCronField(parts[0], 0, 59);
  const hours = parseCronField(parts[1], 0, 23);
  const dates = parseCronField(parts[2], 1, 31);
  const months = parseCronField(parts[3], 1, 12, MONTH_NAMES);
  const weekdays = parseCronField(parts[4], 0, 7, WEEKDAY_NAMES);
  if (!minutes || !hours || !dates || !months || !weekdays) return null;
  const anyDate = /^[*?]$/.test(parts[2]);
  const anyWeekday = /^[*?]$/.test(parts[4]);
  const slots = [...hours].flatMap((hour) => [...minutes].map((minute) => hour * 60 + minute)).sort((a, b) => a - b);
  return dayStarts.map((start) => {
    const day = new Date(start + KST_OFFSET_MS);
    const weekday = day.getUTCDay();
    const dateHit = dates.has(day.getUTCDate());
    const weekdayHit = weekdays.has(weekday) || (weekday === 0 && weekdays.has(7));
    const hit = anyDate || anyWeekday ? dateHit && weekdayHit : dateHit || weekdayHit;
    return hit && months.has(day.getUTCMonth() + 1) ? slots : [];
  });
}

function everySlots(schedule: string | null | undefined, due: number | null, dayStarts: number[]): number[][] | null {
  const match = (schedule ?? "").trim().match(/^(?:@?every\s+)?(\d+)\s*(s|m|h|d)(?:ec|ecs|econd|econds|in|ins|inute|inutes|r|rs|our|ours|ay|ays)?$/i);
  if (!match || !Number(match[1]) || due == null) return null;
  const unit = { s: 1_000, m: 60_000, h: 3_600_000, d: DAY_MS }[match[2].toLowerCase() as "s" | "m" | "h" | "d"];
  const step = Number(match[1]) * unit;
  const first = due - dayStarts[0];
  const slots = dayStarts.map((): number[] => []);
  for (let at = first < 0 ? first + Math.ceil(-first / step) * step : first; at < dayStarts.length * DAY_MS; at += step) {
    slots[Math.floor(at / DAY_MS)].push((at % DAY_MS) / 60_000);
  }
  return slots;
}

function repeatLabel(slots: number[], t: TFunction): string | null {
  if (slots.length < 2) return null;
  const gap = slots[1] - slots[0];
  const even = slots.length > 2 && slots.every((slot, index) => index === 0 || Math.abs(slot - slots[index - 1] - gap) < 0.001);
  if (!even) return t({ ko: `${slots.length}회`, en: `${slots.length} runs`, ja: `${slots.length}回`, zh: `${slots.length}次` });
  if (gap % 60 === 0) return t({ ko: `${gap / 60}시간마다`, en: `every ${gap / 60}h`, ja: `${gap / 60}時間ごと`, zh: `每${gap / 60}小时` });
  if (Math.abs(gap - Math.round(gap)) > 0.001 || gap < 1) {
    const seconds = Math.round(gap * 60);
    return t({ ko: `${seconds}초마다`, en: `every ${seconds}s`, ja: `${seconds}秒ごと`, zh: `每${seconds}秒` });
  }
  return t({ ko: `${gap}분마다`, en: `every ${gap}m`, ja: `${gap}分ごと`, zh: `每${gap}分钟` });
}

function groupSlots(slots: number[]): number[][] {
  const groups: number[][] = [];
  for (const slot of slots) {
    const last = groups.at(-1);
    if (last && slot - last[last.length - 1] <= MERGE_GAP_MIN) last.push(slot);
    else groups.push([slot]);
  }
  return groups;
}

function dayBars(routine: RoutineRecord, slots: number[], dayStart: number, now: number, t: TFunction): RoutineBar[] {
  const startedAt = parseTime(routine.last_run?.started_at) ?? parseTime(routine.last_run_at);
  const startedMin = startedAt == null ? null : (startedAt - dayStart) / 60_000;
  const nowMin = (now - dayStart) / 60_000;
  const running = isRoutineRunning(routine) && nowMin >= 0 && nowMin < DAY_MINUTES;
  const failed = !running && runStatusTone(routine.last_run?.status) === "danger" && startedMin != null && startedMin >= 0 && startedMin < DAY_MINUTES;
  const marks = running || failed ? Math.floor(Math.max(0, startedMin ?? nowMin)) : null;
  const groups = groupSlots(slots);
  const owner = marks == null ? undefined : groups.filter((group) => marks >= group[0] - 5 && marks <= group[group.length - 1] + 30).at(-1);
  if (marks != null && !owner) {
    groups.push([marks]);
    groups.sort((a, b) => a[0] - b[0]);
  }
  return groups.map((group) => {
    const startMin = Math.floor(group[0]);
    const endMin = Math.floor(group[group.length - 1]);
    const marked = marks != null && (group === owner || (!owner && startMin === marks));
    const outcome = running ? "running" : "failed";
    return {
      startMin,
      endMin,
      count: group.length,
      label: group.length > 1 ? `${clockLabel(startMin)}–${clockLabel(endMin)}` : clockLabel(startMin),
      repeat: repeatLabel(group, t),
      state: marked && group.length === 1 ? outcome : endMin < nowMin ? "past" : "upcoming",
      mark: marked && group.length > 1 ? { minute: Math.max(marks, startMin), state: outcome } : null,
    };
  });
}

export function resolveRoutineAgent(agentId: string, language: RoutineLanguage, agents: readonly Agent[] | null | undefined, roster?: Map<string, BotAvatar>) {
  const matched = agents?.find((item) => item.id === agentId || item.role_id === agentId);
  const fallback =
    agentId === "personal-obiseo"
      ? language === "ko" ? "원비서" : "Obiseo"
      : agentId === "personal-yobiseo"
        ? language === "ko" ? "지비서" : "Yobiseo"
        : agentId.replace(/^(?:personal|team|agent|bot)-/i, "");
  return { name: matched ? localeName(language, matched) : fallback || agentId, mark: botAvatarStill(botAvatarFor(matched?.id ?? agentId, roster)) };
}

export function buildRoutineDistinguishers(names: readonly string[]): Map<string, string> {
  const result = new Map<string, string>();
  if (names.length < 2) return result;
  const tokenized = names.map((name) => ({ name, tokens: name.split(/[-_\s]+/).filter(Boolean) }));
  const docFreq = new Map<string, number>();
  for (const { tokens } of tokenized) {
    for (const lower of new Set(tokens.map((token) => token.toLowerCase()))) {
      docFreq.set(lower, (docFreq.get(lower) ?? 0) + 1);
    }
  }
  for (const { name, tokens } of tokenized) {
    const unique = tokens.filter((token) => docFreq.get(token.toLowerCase()) === 1);
    const differing = unique.length > 0
      ? unique
      : tokens.filter((token) => (docFreq.get(token.toLowerCase()) ?? 0) < tokenized.length);
    if (differing.length > 0) result.set(name, differing.join("-"));
  }
  return result;
}

function routineTitles(routines: RoutineRecord[], t: TFunction): Map<string, string> {
  const groups = new Map<string, RoutineRecord[]>();
  for (const routine of routines) {
    const purpose = describeRoutinePurpose(routine, t);
    groups.set(purpose, [...(groups.get(purpose) ?? []), routine]);
  }
  const titles = new Map<string, string>();
  for (const [purpose, members] of groups) {
    const tags = buildRoutineDistinguishers(members.map((routine) => routine.name));
    for (const routine of members) {
      const tag = tags.get(routine.name);
      titles.set(routine.id, tag ? `${tag} · ${purpose}` : purpose);
    }
  }
  return titles;
}

export function buildRoutineBoard(
  routines: RoutineRecord[],
  now: number,
  language: RoutineLanguage,
  t: TFunction,
  workspaceAgents?: readonly Agent[] | null,
): RoutineBoard {
  const todayStart = Math.floor((now + KST_OFFSET_MS) / DAY_MS) * DAY_MS - KST_OFFSET_MS;
  const dayStarts = Array.from({ length: BOARD_DAYS }, (_, index) => todayStart + index * DAY_MS);
  const roster = workspaceAgents ? avatarRoster(workspaceAgents) : undefined;
  const enabled = routines.filter((routine) => routine.status === "enabled");
  const titles = routineTitles(enabled, t);

  const rows = enabled.map((routine): RoutineBoardRow => {
    const due = parseTime(routine.next_due_at);
    const expires = parseTime(routine.expires_at);
    const planned = cronSlots(routine.schedule, dayStarts) ?? everySlots(routine.schedule, due, dayStarts) ?? dayStarts.map(() => []);
    const slots = planned.map((minutes, day) => minutes.filter((minute) => {
      const at = dayStarts[day] + minute * 60_000;
      return (expires == null || at < expires) && (at <= now || due == null || at + 60_000 > due);
    }));
    const dueDay = due == null ? -1 : Math.floor((due - todayStart) / DAY_MS);
    if (due != null && (expires == null || due < expires) && dueDay >= 0 && dueDay < BOARD_DAYS) {
      const dueMin = Math.floor((due - dayStarts[dueDay]) / 60_000);
      if (!slots[dueDay].some((slot) => Math.floor(slot) === dueMin)) slots[dueDay] = [...slots[dueDay], dueMin].sort((a, b) => a - b);
    }
    const agent = routine.agent_id ? resolveRoutineAgent(routine.agent_id, language, workspaceAgents, roster) : null;
    return {
      id: routine.id,
      title: titles.get(routine.id) ?? routine.name,
      schedule: describeRoutineSchedule(routine.schedule, language),
      agent: agent?.name ?? null,
      mark: agent?.mark ?? null,
      days: dayStarts.map((start, index) => dayBars(routine, slots[index], start, now, t)),
    };
  }).filter((row) => row.days.some((bars) => bars.length > 0));

  const firstMinute = (row: RoutineBoardRow) => Math.min(...row.days.flat().map((bar) => bar.startMin));
  rows.sort((a, b) => firstMinute(a) - firstMinute(b) || a.title.localeCompare(b.title));

  return {
    days: dayStarts.map((start) => {
      const date = new Date(start + KST_OFFSET_MS);
      const weekday = date.getUTCDay();
      return {
        weekday: DAY_LABELS[language][weekday],
        date: `${date.getUTCMonth() + 1}/${date.getUTCDate()}`,
        weekend: weekday === 0 || weekday === 6,
      };
    }),
    nowMin: Math.floor((now - todayStart) / 60_000),
    rows,
  };
}
