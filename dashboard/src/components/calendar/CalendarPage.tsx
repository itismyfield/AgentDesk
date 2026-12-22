import { useQuery } from "@tanstack/react-query";
import { ChevronLeft, ChevronRight } from "lucide-react";
import { Suspense, useCallback, useMemo } from "react";
import { useSearchParams } from "react-router";
import { getReleaseNote, getReleaseNotes } from "../../api/releaseNotes";
import { PageFrame } from "../../app/PageFrame";
import { lazyRoute } from "../../app/staleChunkReload";
import { Button } from "../../kit/free/button-clean";
import { IconButton } from "../../kit/free/icon-button-clean";
import { SectionErrorRetry, SectionLoading } from "../agent-manager/AgentInfoCardSections";
import { CardBoundary } from "../common/CardBoundary";
import { Cap, cn } from "../common/KitPrimitives";
import { Drawer } from "../common/overlay/Drawer";
import { entriesByDay, monthDays, monthOf, releaseEntries, shiftMonth, todayKey, type CalendarEntry, type CalendarSource } from "./calendarModel";

const ReleaseNoteSurface = lazyRoute(() => import("../release-notes/ReleaseNoteSurface"));

const SOURCE_COLOR: Record<CalendarSource, string> = { release: "var(--accent)", google: "var(--ok)", record: "var(--warn)" };
const WEEKDAYS: Array<[string, string]> = [["일", "Sun"], ["월", "Mon"], ["화", "Tue"], ["수", "Wed"], ["목", "Thu"], ["금", "Fri"], ["토", "Sat"]];
const VISIBLE_PER_DAY = 3;

export default function CalendarPage({ isKo, isMobileViewport }: { isKo: boolean; isMobileViewport: boolean }) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const [params, setParams] = useSearchParams();
  const today = todayKey();
  const list = useQuery({ queryKey: ["release-notes"], queryFn: ({ signal }) => getReleaseNotes(signal) });
  const entries = useMemo(() => releaseEntries(list.data ?? []), [list.data]);
  const days = useMemo(() => entriesByDay(entries), [entries]);

  const noteId = params.get("note");
  const note = list.data?.find((item) => item.id === noteId);
  const requestedDay = params.get("day");
  const selectedDay = requestedDay && /^\d{4}-\d{2}-\d{2}$/.test(requestedDay) ? requestedDay : note?.period_end ?? today;
  const cursor = monthOf(selectedDay);
  const cells = useMemo(() => monthDays({ year: cursor.year, month: cursor.month }), [cursor.year, cursor.month]);
  const update = (next: Record<string, string | null>) => setParams((previous) => {
    const merged = new URLSearchParams(previous);
    for (const [key, value] of Object.entries(next)) {
      if (value === null) merged.delete(key);
      else merged.set(key, value);
    }
    return merged;
  }, { replace: true });
  const goMonth = (by: number) => {
    const next = shiftMonth(cursor, by);
    update({ day: `${next.year}-${String(next.month).padStart(2, "0")}-01`, note: null });
  };
  const openEntry = (entry: CalendarEntry) => update({ day: entry.day, note: entry.noteId ?? null });

  const detail = useQuery({
    queryKey: ["release-notes", note?.id, note?.updated_at],
    queryFn: ({ signal }) => getReleaseNote(note!.id, signal),
    enabled: Boolean(note),
  });

  const monthLabel = isKo ? `${cursor.year}년 ${cursor.month}월` : new Date(Date.UTC(cursor.year, cursor.month - 1, 1)).toLocaleDateString("en-US", { month: "long", year: "numeric", timeZone: "UTC" });
  const dayEntries = days.get(selectedDay) ?? [];
  const entryRow = (entry: CalendarEntry) => (
    <button
      key={entry.id}
      type="button"
      onClick={() => openEntry(entry)}
      className="flex min-h-11 w-full min-w-0 items-center gap-2.5 rounded-[var(--r-sm)] border-0 bg-transparent px-2 text-left text-[13.5px] text-[var(--fg)] hover:bg-[var(--bg-1)]"
    >
      <span aria-hidden className="size-2 shrink-0 rounded-full" style={{ background: SOURCE_COLOR[entry.source] }} />
      <span className="min-w-0 flex-1 truncate">{entry.title}</span>
    </button>
  );

  return (
    <PageFrame
      testId="calendar-page"
      title={tr("캘린더", "Calendar")}
      description={tr("날짜별로 있었던 일을 돌아봐요.", "Look back at what happened each day.")}
      actions={
        <div className="flex items-center gap-1">
          <strong className="mr-2 text-[14.5px] leading-5 font-semibold tabular-nums">{monthLabel}</strong>
          <IconButton variant="ghost" size="sm" icon={<ChevronLeft />} label={tr("이전 달", "Previous month")} onClick={() => goMonth(-1)} />
          <Button variant="ghost" size="sm" onClick={() => update({ day: today, note: null })}>{tr("오늘", "Today")}</Button>
          <IconButton variant="ghost" size="sm" icon={<ChevronRight />} label={tr("다음 달", "Next month")} onClick={() => goMonth(1)} />
        </div>
      }
    >
      <div className="grid min-w-0 gap-4">
        {list.isError ? <SectionErrorRetry message={tr("릴리스 노트를 불러오지 못했어요. 달력은 그대로 쓸 수 있어요.", "Could not load release notes. The calendar still works.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void list.refetch()} /> : null}
        <div className="min-w-0 overflow-hidden rounded-[var(--r-lg)] border border-[var(--line-soft)]">
          <div aria-hidden className="grid grid-cols-7 border-b border-[var(--line-soft)] bg-[var(--bg-1)]">
            {WEEKDAYS.map((label) => <span key={label[1]} className="px-2 py-1.5 text-center text-[11px] leading-4 font-medium text-[var(--fg-muted)] sm:text-left">{tr(...label)}</span>)}
          </div>
          <div className="grid grid-cols-7">
            {cells.map((cell, index) => {
              const items = days.get(cell.key) ?? [];
              const isToday = cell.key === today;
              const isSelected = cell.key === selectedDay && (isMobileViewport || Boolean(requestedDay));
              return (
                <div
                  key={cell.key}
                  className={cn("min-w-0 border-[var(--line-soft)]", index % 7 !== 0 && "border-l", index >= 7 && "border-t", !cell.inMonth && "bg-[var(--bg-1)]", isMobileViewport ? "min-h-13" : "min-h-28 p-1.5")}
                >
                  <button
                    type="button"
                    aria-pressed={isSelected}
                    aria-label={list.data ? `${cell.key}, ${tr(`기록 ${items.length}개`, `${items.length} entries`)}` : cell.key}
                    onClick={() => update({ day: cell.key, note: null })}
                    className={cn("flex border-0 bg-transparent text-xs leading-4 tabular-nums", isMobileViewport ? "min-h-13 w-full flex-col items-center gap-1 pt-1.5" : "rounded-full p-0")}
                  >
                    <span className={cn("grid size-6 place-items-center rounded-full", isToday ? "bg-[var(--accent)] font-semibold text-[var(--accent-ink)]" : isSelected ? "bg-[var(--bg-3)] text-[var(--fg)]" : cell.inMonth ? "text-[var(--fg-dim)]" : "text-[var(--fg-faint)]")}>{cell.day}</span>
                    {isMobileViewport && items.length > 0 ? (
                      <span aria-hidden className="flex gap-0.5">{[...new Set(items.map((item) => item.source))].map((source) => <i key={source} className="size-1.5 rounded-full" style={{ background: SOURCE_COLOR[source] }} />)}</span>
                    ) : null}
                  </button>
                  {isMobileViewport ? null : (
                    <div className="mt-1 grid min-w-0 gap-px">
                      {items.slice(0, VISIBLE_PER_DAY).map((entry) => (
                        <button key={entry.id} type="button" onClick={() => openEntry(entry)} title={entry.title} className="flex min-w-0 items-center gap-1.5 rounded-[4px] border-0 bg-transparent px-1 py-0.5 text-left text-xs leading-4 text-[var(--fg-dim)] hover:bg-[var(--bg-3)] hover:text-[var(--fg)] pointer-coarse:min-h-11">
                          <span aria-hidden className="size-1.5 shrink-0 rounded-full" style={{ background: SOURCE_COLOR[entry.source] }} />
                          <span className="min-w-0 truncate">{entry.title}</span>
                        </button>
                      ))}
                      {items.length > VISIBLE_PER_DAY ? <Cap className="px-1">{tr(`${items.length - VISIBLE_PER_DAY}개 더`, `${items.length - VISIBLE_PER_DAY} more`)}</Cap> : null}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </div>
        {isMobileViewport ? (
          <section aria-label={selectedDay} className="grid min-w-0">
            <h2 className="m-0 px-2 pb-1 text-[13.5px] font-semibold">{tr(`${Number(selectedDay.slice(5, 7))}월 ${Number(selectedDay.slice(8, 10))}일`, selectedDay)}</h2>
            {dayEntries.length ? dayEntries.map(entryRow) : <Cap className="px-2 py-2">{list.data ? tr("기록이 없어요.", "Nothing recorded.") : list.isError ? tr("기록을 읽지 못해 확인할 수 없어요.", "Records could not be read.") : tr("불러오는 중이에요.", "Loading.")}</Cap>}
          </section>
        ) : null}
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-[var(--fg-muted)]">
          <span className="flex items-center gap-1.5"><i aria-hidden className="size-2 rounded-full" style={{ background: SOURCE_COLOR.release }} />{tr("릴리스 노트", "Release notes")}</span>
          <span>{tr("구글 캘린더와 직접 추가는 아직 연결 전이에요.", "Google Calendar and your own records are not connected yet.")}</span>
        </div>
      </div>
      <Drawer open={Boolean(note)} onClose={() => update({ note: null })} title={note?.title} ariaLabel={note?.title ?? tr("릴리스 노트", "Release note")} width="min(760px, 100vw)">
        {detail.isError ? (
          <SectionErrorRetry message={tr("이 노트를 불러오지 못했어요.", "Could not load this note.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void detail.refetch()} />
        ) : detail.data ? (
          <CardBoundary key={detail.data.id} name={tr("이 노트", "this note")} isKo={isKo}>
            <Suspense fallback={<SectionLoading label={tr("노트를 불러오는 중", "Loading the note")} />}>
              <ReleaseNoteSurface note={detail.data} tr={tr} />
            </Suspense>
          </CardBoundary>
        ) : <SectionLoading label={tr("노트를 불러오는 중", "Loading the note")} />}
      </Drawer>
    </PageFrame>
  );
}
