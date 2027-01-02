import { useQueries, useQuery } from "@tanstack/react-query";
import { ChevronLeft, ChevronRight, Plus } from "lucide-react";
import { Suspense, useCallback, useMemo, useState } from "react";
import { useSearchParams } from "react-router";
import { listCalendarEntries, type CalendarEntry } from "../../api/personal";
import { getReleaseNote } from "../../api/releaseNotes";
import { PageFrame } from "../../app/PageFrame";
import { lazyRoute } from "../../app/staleChunkReload";
import { Button } from "../../kit/free/button-clean";
import { IconButton } from "../../kit/free/icon-button-clean";
import { addDays, dayLabel } from "../../lib/seoulTime";
import { SectionErrorRetry, SectionLoading } from "../agent-manager/AgentInfoCardSections";
import { CardBoundary } from "../common/CardBoundary";
import { Cap, cn } from "../common/KitPrimitives";
import { Drawer } from "../common/overlay/Drawer";
import { CALENDAR_KEY, liveQuery, useRefreshOnChange } from "../common/personalData";
import { entriesByDay, monthDays, monthOf, noteIdOf, shiftMonth, SOURCES, startTime, todayKey } from "./calendarModel";
import { GoogleNotice, SOURCE_COLOR, sourceName } from "./CalendarSources";
import { EntryDrawer } from "./EntryDrawer";

const ReleaseNoteSurface = lazyRoute(() => import("../release-notes/ReleaseNoteSurface"));

const WEEKDAYS: Array<[string, string]> = [["일", "Sun"], ["월", "Mon"], ["화", "Tue"], ["수", "Wed"], ["목", "Thu"], ["금", "Fri"], ["토", "Sat"]];
const VISIBLE_PER_DAY = 3;

export default function CalendarPage({ isKo, isMobileViewport, wsConnected }: { isKo: boolean; isMobileViewport: boolean; wsConnected: boolean }) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const [params, setParams] = useSearchParams();
  const today = todayKey();
  const [newDay, setNewDay] = useState<string | null>(null);
  useRefreshOnChange("calendar", CALENDAR_KEY);

  const noteId = params.get("note");
  const detail = useQuery({
    queryKey: ["release-notes", noteId],
    queryFn: ({ signal }) => getReleaseNote(noteId!, signal),
    enabled: Boolean(noteId),
  });
  const requestedDay = params.get("day");
  const selectedDay = requestedDay && /^\d{4}-\d{2}-\d{2}$/.test(requestedDay) ? requestedDay : detail.data?.period_end ?? today;
  const cursor = monthOf(selectedDay);
  const cells = useMemo(() => monthDays({ year: cursor.year, month: cursor.month }), [cursor.year, cursor.month]);
  const from = cells[0].key;
  const to = addDays(cells[cells.length - 1].key, 1);
  const lists = useQueries({
    queries: SOURCES.map((source) => ({
      queryKey: [...CALENDAR_KEY, source, from, to],
      queryFn: ({ signal }: { signal: AbortSignal }) => listCalendarEntries(source, from, to, signal),
      ...liveQuery(wsConnected),
    })),
  });
  const [manual, googleEntries, releases] = lists.map((list) => list.data?.entries);
  const entries = useMemo(() => [manual, googleEntries, releases].flatMap((entries) => entries ?? []), [manual, googleEntries, releases]);
  const days = useMemo(() => entriesByDay(entries, from, to), [entries, from, to]);
  const complete = lists.every((list) => list.data);
  const loading = lists.some((list) => list.isPending);
  const google = lists[SOURCES.indexOf("google")].data?.state;
  const openedEntry = entries.find((entry) => entry.id === params.get("entry"));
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
    update({ day: `${next.year}-${String(next.month).padStart(2, "0")}-01`, note: null, entry: null });
  };
  const openEntry = (entry: CalendarEntry, day: string) => {
    const note = noteIdOf(entry);
    update({ day, note, entry: note ? null : entry.id });
  };

  const monthLabel = isKo ? `${cursor.year}년 ${cursor.month}월` : new Date(Date.UTC(cursor.year, cursor.month - 1, 1)).toLocaleDateString("en-US", { month: "long", year: "numeric", timeZone: "UTC" });
  const dayEntries = days.get(selectedDay) ?? [];
  const entryKind = (entry: CalendarEntry) => startTime(entry) ?? sourceName(entry.source, tr);
  const entryRow = (entry: CalendarEntry) => (
    <button
      key={entry.id}
      type="button"
      onClick={() => openEntry(entry, selectedDay)}
      className="flex min-h-11 w-full min-w-0 items-center gap-2.5 rounded-[var(--r-sm)] border-0 bg-transparent px-2 text-left text-[13.5px] text-[var(--fg)] hover:bg-[var(--bg-1)]"
    >
      <span aria-hidden className="size-2 shrink-0 rounded-full" style={{ background: SOURCE_COLOR[entry.source] }} />
      <span className="min-w-0 flex-1 truncate">{entry.title}</span>
      {entry.title.startsWith(entryKind(entry)) ? null : <Cap className="shrink-0 tabular-nums">{entryKind(entry)}</Cap>}
    </button>
  );

  return (
    <PageFrame
      testId="calendar-page"
      title={tr("캘린더", "Calendar")}
      description={tr("날짜별 일정과 있었던 일을 봐요.", "Events and what happened each day.")}
      actions={
        <div className="flex flex-wrap items-center gap-1">
          <strong className="mr-2 text-[14.5px] leading-5 font-semibold tabular-nums">{monthLabel}</strong>
          <IconButton variant="ghost" size="sm" icon={<ChevronLeft />} label={tr("이전 달", "Previous month")} onClick={() => goMonth(-1)} />
          <Button variant="ghost" size="sm" onClick={() => update({ day: today, note: null })}>{tr("오늘", "Today")}</Button>
          <IconButton variant="ghost" size="sm" icon={<ChevronRight />} label={tr("다음 달", "Next month")} onClick={() => goMonth(1)} />
          <Button variant="secondary" size="sm" className="ml-auto sm:ml-2" icon={<Plus size={14} aria-hidden />} onClick={() => setNewDay(selectedDay)}>{tr("기록 추가", "Add")}</Button>
        </div>
      }
    >
      <div className="grid min-w-0 gap-4">
        {lists.map((list, index) => list.isError ? (
          <SectionErrorRetry
            key={SOURCES[index]}
            message={tr(`${sourceName(SOURCES[index], tr)} 최신 내용을 불러오지 못했어요. 나머지는 그대로 볼 수 있어요.`, `Could not load the latest ${sourceName(SOURCES[index], tr).toLowerCase()}. The rest still works.`)}
            retryLabel={tr("다시 시도", "Retry")}
            onRetry={() => void list.refetch()}
          />
        ) : null)}
        {google && google.status !== "ok" ? <GoogleNotice state={google} isKo={isKo} tr={tr} /> : null}
        <div className="min-w-0 overflow-hidden rounded-[var(--r-lg)] border border-[var(--line-soft)]">
          <div aria-hidden className="grid grid-cols-7 border-b border-[var(--line-soft)] bg-[var(--bg-1)]">
            {WEEKDAYS.map((label) => <span key={label[1]} className="px-2 py-1.5 text-center text-[11px] leading-4 font-medium text-[var(--fg-muted)] sm:text-left">{tr(...label)}</span>)}
          </div>
          <div className="grid grid-cols-7">
            {cells.map((cell, index) => {
              const items = days.get(cell.key) ?? [];
              const isToday = cell.key === today;
              const isSelected = cell.key === selectedDay;
              return (
                <div
                  key={cell.key}
                  className={cn("min-w-0 border-[var(--line-soft)]", index % 7 !== 0 && "border-l", index >= 7 && "border-t", !cell.inMonth && "bg-[var(--bg-1)]", isMobileViewport ? "min-h-13" : "min-h-28 p-1.5")}
                >
                  <button
                    type="button"
                    aria-pressed={isSelected}
                    aria-label={complete ? `${cell.key}, ${tr(`기록 ${items.length}개`, `${items.length} entries`)}` : cell.key}
                    onClick={() => update({ day: cell.key, note: null, entry: null })}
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
                        <button key={entry.id} type="button" onClick={() => openEntry(entry, cell.key)} title={entry.title} className="flex min-w-0 items-center gap-1.5 rounded-[4px] border-0 bg-transparent px-1 py-0.5 text-left text-xs leading-4 text-[var(--fg-dim)] hover:bg-[var(--bg-3)] hover:text-[var(--fg)] pointer-coarse:min-h-11">
                          <span aria-hidden className="size-1.5 shrink-0 rounded-full" style={{ background: SOURCE_COLOR[entry.source] }} />
                          <span className="min-w-0 truncate">{entry.title}</span>
                        </button>
                      ))}
                      {items.length > VISIBLE_PER_DAY ? (
                        <button type="button" onClick={() => update({ day: cell.key, note: null, entry: null })} className="rounded-[4px] border-0 bg-transparent px-1 py-0.5 text-left text-xs leading-4 text-[var(--fg-muted)] hover:bg-[var(--bg-3)] pointer-coarse:min-h-11">
                          {tr(`${items.length - VISIBLE_PER_DAY}개 더`, `${items.length - VISIBLE_PER_DAY} more`)}
                        </button>
                      ) : null}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </div>
        <section aria-label={selectedDay} className="grid min-w-0">
          <h2 className="m-0 px-2 pb-1 text-[13.5px] font-semibold">{dayLabel(selectedDay, isKo)}</h2>
          {dayEntries.map(entryRow)}
          {dayEntries.length === 0 || !complete ? (
            <Cap className="px-2 py-2">
              {loading ? tr("불러오는 중이에요.", "Loading.") : complete ? tr("기록이 없어요.", "Nothing recorded.") : tr("읽지 못한 기록이 있을 수 있어요.", "Some records could not be read.")}
            </Cap>
          ) : null}
        </section>
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-[var(--fg-muted)]">
          {SOURCES.map((source) => (
            <span key={source} className="flex items-center gap-1.5"><i aria-hidden className="size-2 rounded-full" style={{ background: SOURCE_COLOR[source] }} />{sourceName(source, tr)}</span>
          ))}
        </div>
        {google?.status === "ok" ? <GoogleNotice state={google} isKo={isKo} tr={tr} /> : null}
      </div>
      <EntryDrawer
        entry={openedEntry}
        newDay={newDay}
        isKo={isKo}
        tr={tr}
        onClose={() => {
          setNewDay(null);
          update({ entry: null });
        }}
      />
      <Drawer open={Boolean(noteId)} onClose={() => update({ day: selectedDay, note: null })} title={detail.data?.title} ariaLabel={detail.data?.title ?? tr("릴리스 노트", "Release note")} width="min(760px, 100vw)">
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
