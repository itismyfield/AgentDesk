import type { CSSProperties } from "react";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { cn, ROW_HOVER_CLASS, SectionCard, SELECTED_ROW_STYLE } from "../common/KitPrimitives";
import type { TFunction } from "./model";
import { BOARD_DAYS, clockLabel, DAY_MINUTES, type RoutineBar, type RoutineBarState, type RoutineBoard, type RoutineBoardRow } from "./routineBoard";

export type RoutineTimelineScale = "day" | "week";

const HOUR_TICKS = [0, 3, 6, 9, 12, 15, 18, 21];
const LABEL_FLIP_MIN = DAY_MINUTES - 210;
const LABEL_INSIDE_MIN = 300;
const BAR_TONE: Record<RoutineBarState, string> = {
  past: "var(--fg-faint)",
  upcoming: "var(--accent)",
  running: "var(--info)",
  failed: "var(--err)",
};
const percent = (ratio: number) => `${(ratio * 100).toFixed(3)}%`;

function barStyle(state: RoutineBarState): CSSProperties {
  const tone = BAR_TONE[state];
  return {
    background: state === "past" ? "var(--bg-2)" : `color-mix(in srgb, ${tone} 11%, var(--bg-2))`,
    borderColor: `color-mix(in srgb, ${tone} 32%, transparent)`,
  };
}

const BAR_CLASS = "absolute top-1/2 z-[3] flex h-5 -translate-y-1/2 items-center overflow-hidden rounded-[var(--r-sm)] border text-[11px] leading-4 whitespace-nowrap tabular-nums";
const labelTone = (state: RoutineBarState) => (state === "past" ? "text-[var(--fg-muted)]" : "text-[var(--fg)]");

function MarkDot({ state, className, style }: { state: "running" | "failed"; className?: string; style?: CSSProperties }) {
  return <i aria-hidden data-mark={state} className={cn("size-1.5 rounded-full", className)} style={{ ...style, background: BAR_TONE[state] }} />;
}

function DayTrack({ bars }: { bars: RoutineBar[] }) {
  return bars.map((bar) => {
    const span = Math.max(30, bar.endMin - bar.startMin + 30);
    const start = bar.startMin;
    const end = Math.min(DAY_MINUTES, start + span);
    const inside = span >= LABEL_INSIDE_MIN;
    const flipped = !inside && end > LABEL_FLIP_MIN;
    const text = <>{bar.label}{bar.repeat ? <span className="ml-1.5 text-[var(--fg-muted)]">{bar.repeat}</span> : null}</>;
    return (
      <span key={bar.startMin}>
        <span data-bar={bar.state} className={cn(BAR_CLASS, "min-w-2.5 px-2", labelTone(bar.state))} style={{ ...barStyle(bar.state), left: percent(start / DAY_MINUTES), width: percent((end - start) / DAY_MINUTES), padding: inside ? undefined : 0 }}>
          {inside ? <span className="min-w-0 truncate">{text}</span> : null}
        </span>
        {inside ? null : (
          <span
            className={cn("absolute top-1/2 z-[3] -translate-y-1/2 text-[11px] leading-4 whitespace-nowrap tabular-nums", labelTone(bar.state), flipped ? "-translate-x-full pr-1.5" : "pl-1.5")}
            style={{ left: percent((flipped ? start : end) / DAY_MINUTES) }}
          >
            {text}
          </span>
        )}
        {bar.mark ? <MarkDot state={bar.mark.state} className="absolute top-1/2 z-[4] mt-[7px] -translate-x-1/2" style={{ left: percent(bar.mark.minute / DAY_MINUTES) }} /> : null}
      </span>
    );
  });
}

function weekBar(bars: RoutineBar[], t: TFunction) {
  const count = bars.reduce((sum, bar) => sum + bar.count, 0);
  const first = bars[0], last = bars[bars.length - 1];
  const settled = bars.find((bar) => bar.state === "running" || bar.state === "failed");
  if (count === 1) return { state: first.state, mark: null, full: first.label, short: first.label };
  return {
    state: settled ? "upcoming" as const : last.state,
    mark: bars.find((bar) => bar.mark)?.mark?.state ?? (settled?.state === "running" || settled?.state === "failed" ? settled.state : null),
    full: `${clockLabel(first.startMin)}–${clockLabel(last.endMin)}`,
    short: t({ ko: `${count}회`, en: `×${count}`, ja: `${count}回`, zh: `${count}次` }),
  };
}

function WeekTrack({ row, t }: { row: RoutineBoardRow; t: TFunction }) {
  return row.days.map((bars, index) => {
    if (bars.length === 0) return null;
    const { state, mark, full, short } = weekBar(bars, t);
    return (
      <span
        key={index}
        data-bar={state}
        data-day={index}
        className={cn(BAR_CLASS, "justify-center px-0.5 @[44rem]/timeline:justify-start @[44rem]/timeline:px-1.5", labelTone(state))}
        style={{ ...barStyle(state), left: `calc(${percent(index / BOARD_DAYS)} + 4px)`, width: `calc(${percent(1 / BOARD_DAYS)} - 7px)` }}
      >
        <span className="@[44rem]/timeline:hidden">{short}</span>
        <span className="hidden truncate @[44rem]/timeline:inline">{full}</span>
        {mark ? <MarkDot state={mark} className="ml-1 shrink-0" /> : null}
      </span>
    );
  });
}

export function RoutineTimeline({ board, scale, onScaleChange, selectedId, onOpen, t }: {
  board: RoutineBoard;
  scale: RoutineTimelineScale;
  onScaleChange: (scale: RoutineTimelineScale) => void;
  selectedId: string | null;
  onOpen: (id: string, trigger: HTMLElement) => void;
  t: TFunction;
}) {
  const day = scale === "day";
  const rows = day ? board.rows.filter((row) => row.overdue || row.days[0].length > 0) : board.rows;
  const nowRatio = board.nowMin / DAY_MINUTES;
  const nowLeft = percent(day ? nowRatio : nowRatio / BOARD_DAYS);
  const lines = day ? HOUR_TICKS.map((hour) => hour / 24) : board.days.map((_, index) => index / BOARD_DAYS);
  const title = t({ ko: "실행 시간표", en: "Run timetable", ja: "実行スケジュール", zh: "运行时间表" });
  const scaleLabel = day
    ? t({ ko: "오늘 0시부터 24시까지", en: "Today, 0:00 to 24:00", ja: "今日0時から24時まで", zh: "今天 0 点至 24 点" })
    : t({ ko: "오늘부터 7일", en: "Seven days from today", ja: "今日から7日間", zh: "从今天起 7 天" });
  const nowLabel = t({ ko: `지금 ${clockLabel(board.nowMin)}`, en: `Now ${clockLabel(board.nowMin)}`, ja: `現在 ${clockLabel(board.nowMin)}`, zh: `现在 ${clockLabel(board.nowMin)}` });

  return (
    <SectionCard
      title={title}
      testId={day ? "routines-run-window" : "routines-scheduled-runs"}
      aside={
        <div className="ml-auto flex w-28 justify-end sm:w-24">
          <SegmentedControl
            variant="tray" size="sm" value={scale} onChange={onScaleChange}
            aria-label={t({ ko: "시간표 범위", en: "Timetable range", ja: "表示範囲", zh: "时间范围" })}
            options={[
              { value: "day", label: t({ ko: "24시간", en: "24h", ja: "24時間", zh: "24小时" }) },
              { value: "week", label: t({ ko: "7일", en: "7 days", ja: "7日", zh: "7天" }) },
            ]}
          />
        </div>
      }
    >
      <div className="@container/timeline min-w-0 border-t border-[var(--line-soft)]">
        <div className="relative min-w-0 px-3 [--name:0px] sm:px-4 @[44rem]/timeline:pl-0 @[44rem]/timeline:[--name:15rem]">
          <div aria-hidden className="pointer-events-none absolute inset-y-0 right-3 left-3 sm:right-4 sm:left-4 @[44rem]/timeline:left-[var(--name)]">
            {day ? null : board.days.map((item, index) => item.weekend ? (
              <span key={item.date} className="absolute inset-y-0 bg-[var(--bg-1)]" style={{ left: percent(index / BOARD_DAYS), width: percent(1 / BOARD_DAYS) }} />
            ) : null)}
            {lines.map((ratio) => <span key={ratio} className="absolute inset-y-0 w-px bg-[var(--line-soft)]" style={{ left: percent(ratio) }} />)}
            <span data-testid="routine-now-line" className="absolute top-8 bottom-0 z-[2] w-0.5 -translate-x-1/2 bg-[var(--accent)] opacity-70" style={{ left: nowLeft }} />
          </div>
          <div aria-hidden className={cn("relative flex items-center border-b border-[var(--line-soft)] text-[11px] leading-4 text-[var(--fg-muted)] tabular-nums", day ? "h-12" : "h-8")}>
            <span className="hidden w-[var(--name)] shrink-0 pl-4 @[44rem]/timeline:block">{t({ ko: "한국 시간", en: "Korea time", ja: "韓国時間", zh: "韩国时间" })}</span>
            <span className="relative h-full min-w-0 flex-1">
              {day ? (
                <>
                  {HOUR_TICKS.map((hour, index) => (
                    <span key={hour} className={cn("absolute top-1 pl-1.5", index % 2 === 1 && "hidden @[44rem]/timeline:block")} style={{ left: percent(hour / 24) }}>{clockLabel(hour * 60)}</span>
                  ))}
                  <span
                    className={cn("absolute bottom-1 z-[3] bg-[var(--bg-2)] px-1.5 font-semibold whitespace-nowrap text-[var(--accent-fg)]", nowRatio > 0.7 && "-translate-x-full")}
                    style={{ left: nowLeft }}
                  >
                    {nowLabel}
                  </span>
                </>
              ) : board.days.map((item, index) => (
                <span
                  key={item.date}
                  className={cn("absolute top-1/2 z-[3] flex -translate-y-1/2 flex-wrap justify-center gap-x-1 @[44rem]/timeline:justify-start @[44rem]/timeline:pl-2", index === 0 && "font-semibold text-[var(--accent-fg)]")}
                  style={{ left: percent(index / BOARD_DAYS), width: percent(1 / BOARD_DAYS) }}
                >
                  <span>{item.weekday}</span><span>{item.date.split("/")[1]}</span>
                </span>
              ))}
            </span>
          </div>
          {rows.length === 0 ? (
            <p className="relative z-[3] m-0 bg-[var(--bg-2)] py-4 text-[13px] text-[var(--fg-muted)] @[44rem]/timeline:pl-4">
              {day
                ? t({ ko: "오늘 예정된 실행이 없어요.", en: "Nothing is scheduled today.", ja: "今日の予定はありません。", zh: "今天没有安排运行。" })
                : t({ ko: "7일 안에 예정된 실행이 없어요.", en: "Nothing is scheduled in the next 7 days.", ja: "7日以内の予定はありません。", zh: "7 天内没有安排运行。" })}
            </p>
          ) : (
            <ul aria-label={scaleLabel} className="m-0 list-none divide-y divide-[var(--line-soft)] p-0">
              {rows.map((row) => {
                const selected = row.id === selectedId;
                const today = row.days[0].map((bar) => `${bar.label}${bar.repeat ? ` ${bar.repeat}` : ""}`).join(", ");
                return (
                  <li key={row.id}>
                    <button
                      type="button"
                      data-timeline-row={row.id}
                      aria-current={selected ? "true" : undefined}
                      aria-label={[row.title, row.description, row.overdue, row.agent, day ? today : row.schedule].filter(Boolean).join(", ")}
                      onClick={(event) => onOpen(row.id, event.currentTarget)}
                      style={selected ? SELECTED_ROW_STYLE : undefined}
                      className={cn("flex w-full min-w-0 flex-col border-0 bg-transparent p-0 text-left focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--accent)] @[44rem]/timeline:min-h-14 @[44rem]/timeline:flex-row @[44rem]/timeline:items-center", ROW_HOVER_CLASS)}
                    >
                      <span className="relative z-[3] flex w-full min-w-0 items-center gap-2 bg-[var(--bg-2)] pt-2 text-[13px] leading-5 text-[var(--fg)] @[44rem]/timeline:z-auto @[44rem]/timeline:w-[var(--name)] @[44rem]/timeline:shrink-0 @[44rem]/timeline:bg-transparent @[44rem]/timeline:py-2 @[44rem]/timeline:pr-3 @[44rem]/timeline:pl-4">
                        {row.mark ? <img src={row.mark} alt="" className="size-4 shrink-0" /> : <span className="size-4 shrink-0" />}
                        <span className="flex min-w-0 flex-col [overflow-wrap:anywhere]">
                          <span>{row.title}</span>
                          {row.overdue && <span className="text-xs text-[var(--fg)]">{row.overdue}</span>}
                          {row.description && <span className="text-xs text-[var(--fg-muted)]">{row.description}</span>}
                          <span className="text-xs text-[var(--fg-muted)]">{[row.schedule, row.agent].filter(Boolean).join(" · ")}</span>
                        </span>
                      </span>
                      <span className="relative block h-8 w-full min-w-0 @[44rem]/timeline:flex-1">
                        {day ? <DayTrack bars={row.days[0]} /> : <WeekTrack row={row} t={t} />}
                      </span>
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      </div>
    </SectionCard>
  );
}
