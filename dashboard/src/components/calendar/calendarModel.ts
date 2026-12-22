import type { ReleaseNoteSummary } from "../../api/releaseNotes";

export type CalendarSource = "release" | "google" | "record";

export interface CalendarEntry {
  id: string;
  day: string;
  source: CalendarSource;
  title: string;
  noteId?: string;
}

export interface MonthCursor {
  year: number;
  month: number;
}

const pad = (value: number) => String(value).padStart(2, "0");
export const dayKey = (year: number, month: number, day: number) => `${year}-${pad(month)}-${pad(day)}`;

/** Today in Seoul, whatever the device clock's zone is. */
export function todayKey(now = new Date()): string {
  return new Intl.DateTimeFormat("en-CA", { timeZone: "Asia/Seoul", year: "numeric", month: "2-digit", day: "2-digit" }).format(now);
}

export function monthOf(day: string): MonthCursor {
  return { year: Number(day.slice(0, 4)), month: Number(day.slice(5, 7)) };
}

export function shiftMonth({ year, month }: MonthCursor, by: number): MonthCursor {
  const index = year * 12 + (month - 1) + by;
  return { year: Math.floor(index / 12), month: (index % 12) + 1 };
}

/** Whole weeks, Sunday first, that cover the month. */
export function monthDays({ year, month }: MonthCursor): Array<{ key: string; day: number; inMonth: boolean }> {
  const first = new Date(Date.UTC(year, month - 1, 1));
  const length = new Date(Date.UTC(year, month, 0)).getUTCDate();
  const lead = first.getUTCDay();
  const cells = Math.ceil((lead + length) / 7) * 7;
  return Array.from({ length: cells }, (_, index) => {
    const date = new Date(Date.UTC(year, month - 1, 1 - lead + index));
    return {
      key: dayKey(date.getUTCFullYear(), date.getUTCMonth() + 1, date.getUTCDate()),
      day: date.getUTCDate(),
      inMonth: date.getUTCMonth() + 1 === month,
    };
  });
}

/** A note sits on the last day it covers, which is the day it describes. */
export function releaseEntries(notes: readonly ReleaseNoteSummary[]): CalendarEntry[] {
  return notes.map((note) => ({ id: `release:${note.id}`, day: note.period_end, source: "release", title: note.title, noteId: note.id }));
}

export function entriesByDay(entries: readonly CalendarEntry[]): Map<string, CalendarEntry[]> {
  const days = new Map<string, CalendarEntry[]>();
  for (const entry of entries) days.set(entry.day, [...(days.get(entry.day) ?? []), entry]);
  return days;
}
