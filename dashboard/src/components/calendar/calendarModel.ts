import type { CalendarEntry, CalendarSourceName } from "../../api/personal";
import { addDays, seoulDate, seoulTime } from "../../lib/seoulTime";

export const SOURCES: CalendarSourceName[] = ["manual", "google", "release_note"];

const RELEASE_ID = "release_note:";
export const noteIdOf = (entry: CalendarEntry) => entry.source === "release_note" ? entry.id.slice(RELEASE_ID.length) : null;

export interface MonthCursor {
  year: number;
  month: number;
}

const pad = (value: number) => String(value).padStart(2, "0");
export const dayKey = (year: number, month: number, day: number) => `${year}-${pad(month)}-${pad(day)}`;

export function todayKey(now = new Date()): string {
  return seoulDate(now);
}

export function monthOf(day: string): MonthCursor {
  return { year: Number(day.slice(0, 4)), month: Number(day.slice(5, 7)) };
}

export function shiftMonth({ year, month }: MonthCursor, by: number): MonthCursor {
  const index = year * 12 + (month - 1) + by;
  return { year: Math.floor(index / 12), month: (index % 12) + 1 };
}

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

export function entryDays(entry: CalendarEntry): { first: string; last: string } | null {
  if (entry.start_date && entry.end_date) return { first: entry.start_date, last: addDays(entry.end_date, -1) };
  if (!entry.starts_at || !entry.ends_at) return null;
  const start = Date.parse(entry.starts_at);
  return { first: seoulDate(start), last: seoulDate(Math.max(start, Date.parse(entry.ends_at) - 1)) };
}

export const startTime = (entry: CalendarEntry) => entry.starts_at ? seoulTime(entry.starts_at) : null;

export function entriesByDay(entries: readonly CalendarEntry[], from: string, to: string): Map<string, CalendarEntry[]> {
  const days = new Map<string, CalendarEntry[]>();
  const ordered = [...entries].sort((a, b) => (a.starts_at ?? "").localeCompare(b.starts_at ?? "") || a.id.localeCompare(b.id));
  for (const entry of ordered) {
    const span = entryDays(entry);
    if (!span) continue;
    for (let day = span.first < from ? from : span.first; day <= span.last && day < to; day = addDays(day, 1)) {
      const bucket = days.get(day);
      if (bucket) bucket.push(entry);
      else days.set(day, [entry]);
    }
  }
  return days;
}
