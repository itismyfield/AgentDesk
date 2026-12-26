import { useEffect, useState } from "react";
import { ChevronLeft, ChevronRight, RefreshCw } from "lucide-react";
import { getRoutineRunArchive, type RoutineRecord, type RoutineRunArchive } from "../../api/routines";
import { Button } from "../../kit/free/button-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { SectionCard, StatusDot, toneText, type DotTone } from "../common/KitPrimitives";
import type { TFunction } from "./model";
import { RoutineSkipReason } from "./RoutineSkipReason";
import { compactResultText, routineDisplay, runInputQueued, runStatusTone, summarizeRoutineRunResult, type RoutineTone } from "./routineModel";

type Period = "month" | "week";
type Day = RoutineRunArchive["days"][number];
type Run = RoutineRunArchive["runs"][number];

interface ArchiveProps {
  t: TFunction;
  localeTag: string;
  today: string;
  weekdays: readonly string[];
  routines: RoutineRecord[];
  onOpen: (id: string, trigger: HTMLElement) => void;
  listError: boolean;
  reloadKey: number;
  onRefresh: () => void;
}

const DAY = 86_400_000;
const dateKey = (time: number) => new Date(time).toISOString().slice(0, 10);

function range(anchor: string, period: Period) {
  const day = new Date(anchor);
  if (period === "week") {
    const start = day.getTime() - day.getUTCDay() * DAY;
    return { from: dateKey(start), to: dateKey(start + 6 * DAY), previous: dateKey(start - 7 * DAY), next: dateKey(start + 7 * DAY) };
  }
  const year = day.getUTCFullYear(), month = day.getUTCMonth();
  const next = Date.UTC(year, month + 1, 1);
  return {
    from: dateKey(Date.UTC(year, month, 1)),
    to: dateKey(next - DAY),
    previous: dateKey(Date.UTC(year, month - 1, 1)),
    next: dateKey(next),
  };
}

function useArchive(from: string, to: string, date: string | null, reloadKey: number) {
  const [response, setResponse] = useState<RoutineRunArchive>();
  const [state, setState] = useState<"loading" | "ready" | "error">("loading");

  useEffect(() => {
    const controller = new AbortController();
    setState("loading");
    getRoutineRunArchive(from, to, date, controller.signal).then((result) => {
      if (controller.signal.aborted) return;
      setResponse(result);
      setState("ready");
    }).catch(() => {
      if (!controller.signal.aborted) setState("error");
    });
    return () => controller.abort();
  }, [from, to, date, reloadKey]);

  const current = response?.from === from && response.to === to ? response : undefined;
  return { days: current?.days, runs: current?.date === date && state === "ready" ? current.runs : undefined, state };
}

const tones: Record<RoutineTone, DotTone> = { info: "info", success: "ok", warn: "warn", neutral: "neutral", danger: "err" };

function RunRow({ run, routine, t, time, onOpen }: {
  run: Run;
  routine?: RoutineRecord;
  t: TFunction;
  time: Intl.DateTimeFormat;
  onOpen?: ArchiveProps["onOpen"];
}) {
  const [expanded, setExpanded] = useState(false);
  const status = run.status === "error" ? "failed" : run.status;
  const result = summarizeRoutineRunResult(run.result_json);
  const summary = run.status === "skipped" || runInputQueued(run) ? null : result.summary ?? result.assistantPreview ?? result.notes[0]?.value ?? result.rawPreview;
  const error = run.status === "skipped" ? "" : compactResultText(run.error ?? "");
  const { title, description } = routineDisplay(routine, t);
  const tone = tones[runStatusTone(status)];

  return (
    <li className="flex min-w-0 flex-col px-3 py-1.5 text-[13px] leading-5 [overflow-wrap:anywhere] sm:px-4">
      <div className="relative flex items-center gap-2">
        <button type="button" disabled={!onOpen} onClick={(e) => onOpen?.(run.routine_id, e.currentTarget)}
          className="flex min-h-11 min-w-0 flex-1 after:absolute after:inset-0 items-center gap-2 rounded-[var(--r-sm)] border-0 bg-transparent p-0 text-left enabled:hover:underline focus-visible:outline-2 focus-visible:outline-[var(--accent)] min-[900px]:min-h-8">
          <time className="shrink-0 text-xs text-[var(--fg-muted)] tabular-nums" dateTime={run.started_at}>{time.format(Date.parse(run.started_at))}</time>
          <span className="min-w-0 flex-1 font-medium">{title}
            {description && <span className="block text-xs font-normal text-[var(--fg-muted)]">{description}</span>}
          </span>
        </button>
        <span className="inline-flex shrink-0 items-center gap-1.5 text-xs" style={{ color: toneText(tone) }}><StatusDot tone={tone} /><RoutineSkipReason run={run} routine={routine} t={t} /></span>
      </div>
      {error && <span className="whitespace-pre-wrap text-[var(--err)]">{error}</span>}
      {summary && summary !== error && (
        <button type="button" aria-expanded={expanded} onClick={() => setExpanded((value) => !value)}
          className="rounded-[var(--r-sm)] border-0 bg-transparent p-0 text-left text-xs leading-5 text-[var(--fg-muted)] hover:text-[var(--fg)] focus-visible:outline-2 focus-visible:outline-[var(--accent)] pointer-coarse:min-h-11">
          <span className={expanded ? "whitespace-pre-wrap" : "line-clamp-3 whitespace-pre-wrap"}>{summary}</span>
        </button>
      )}
    </li>
  );
}

export function RoutineArchiveCalendar({ t, localeTag, today, weekdays, routines, onOpen, listError, reloadKey, onRefresh }: ArchiveProps) {
  const m = (ko: string, en: string, ja: string, zh: string) => t({ ko, en, ja, zh });
  const [period, setPeriod] = useState<Period>("month");
  const [anchor, setAnchor] = useState(today);
  const [selected, setSelected] = useState<string | null>(null);
  const { from, to, previous, next } = range(selected ?? anchor, period);
  const { days, runs, state } = useArchive(from, to, selected, reloadKey);
  const byId = new Map(routines.map(r => [r.id, r]));
  const selectedDay = days?.find((day) => day.date === selected);
  const active = days?.filter((day) => day.total > 0).length;
  const navigate = (key: string) => {
    setSelected(null);
    setAnchor(key);
  };
  const stats = [
    { key: "succeeded", name: m("완료", "Completed", "完了", "完成"), tone: "ok" },
    { key: "failed", name: m("오류", "Errors", "エラー", "错误"), tone: "err" },
    { key: "interrupted", name: m("중단", "Interrupted", "中断", "中断"), tone: "warn" },
    { key: "paused", name: m("보류", "Paused", "保留", "暂停"), tone: "neutral" },
  ] as const;
  const total = m("전체", "Total", "合計", "总计");
  const describe = (day: Day) => [
    day.date, `${total} ${day.total}`, ...stats.map(({ key, name }) => `${name} ${day[key]}`),
  ].join(" · ");
  const time = new Intl.DateTimeFormat(localeTag, { timeZone: "Asia/Seoul", hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  const title = period === "month" ? from.slice(0, 7) : `${from} – ${to}`;
  const loading = m("불러오는 중…", "Loading…", "読み込み中…", "正在加载…");
  const unavailable = (
    <p className="m-0 px-3 py-3 text-[13px] text-[var(--err)] sm:px-4" role="alert">
      {m("실행 기록을 불러오지 못했어요.", "Could not load run history.", "実行履歴を読み込めませんでした。", "无法加载运行记录。")}
    </p>
  );

  return (
    <div className="@container/archive flex min-w-0 flex-col gap-3">
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
        <SegmentedControl
          size="sm" variant="tray" value={period} onChange={setPeriod}
          aria-label={m("조회 단위", "Period", "表示単位", "查看周期")}
          options={[
            { value: "month", label: m("월간", "Month", "月間", "月") },
            { value: "week", label: m("주간", "Week", "週間", "周") },
          ]}
        />
        <div className="flex flex-wrap items-center gap-1">
          <Button size="sm" variant="ghost" icon={<ChevronLeft size={16} />} onClick={() => navigate(previous)}
            aria-label={m("이전 기간", "Previous period", "前の期間", "上一期")} />
          <Button size="sm" variant="secondary" onClick={() => setSelected(today)}>{m("오늘", "Today", "今日", "今天")}</Button>
          <Button size="sm" variant="ghost" icon={<ChevronRight size={16} />} onClick={() => navigate(next)}
            aria-label={m("다음 기간", "Next period", "次の期間", "下一期")} />
          <Button size="sm" variant="secondary" icon={<RefreshCw size={14} />} onClick={onRefresh}
            aria-label={m("새로고침", "Refresh", "更新", "刷新")} />
        </div>
      </div>
      {listError && <p role="alert" className="m-0 text-[13px] text-[var(--fg-muted)]">{m("루틴 목록을 새로 읽지 못했어요.", "Could not refresh routines.", "ルーチンを更新できませんでした。", "无法刷新例程。")}</p>}
      <div className="grid min-w-0 grid-cols-1 items-start gap-3 @[52rem]/archive:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)]">
        <SectionCard title={title} testId="routine-archive-calendar">
          {days && (
            <p className="m-0 flex flex-wrap items-center gap-x-4 gap-y-1 px-3 pb-3 text-xs leading-5 text-[var(--fg-dim)] tabular-nums sm:px-4">
              <span>{m("활동 일수", "Active days", "稼働日数", "活跃天数")} {active}</span>
              {stats.map(({ key, name, tone }) => (
                <span key={key} className="inline-flex items-center gap-1.5">
                  <StatusDot tone={tone} />{name} {days.reduce((sum, day) => sum + day[key], 0)}
                </span>
              ))}
            </p>
          )}
          {state === "error" && !selected && unavailable}
          {state === "loading" && !selected && <p className="m-0 px-3 pb-3 text-[13px] sm:px-4" role="status">{loading}</p>}
          {active === 0 && state === "ready" && (
            <p className="m-0 px-3 pb-3 text-[13px] sm:px-4" role="status">
              {m("이 기간에는 실행 기록이 없어요.", "No runs in this period.", "この期間の実行履歴はありません。", "本期没有运行记录。")}
            </p>
          )}
          {days && (
            <div className="grid grid-cols-7 border-t border-[var(--line-soft)] px-1.5 py-2 text-xs tabular-nums sm:px-3">
              {weekdays.map((label) => <span key={label} className="py-1 text-center text-[11px] text-[var(--fg-muted)]">{label}</span>)}
              {days.map((day, i) => {
                const other = day.total - day.succeeded - day.failed - day.interrupted - day.paused;
                const isToday = today === day.date;
                return (
                  <button
                    key={day.date} type="button" aria-label={describe(day)} title={describe(day)}
                    aria-current={isToday ? "date" : undefined} aria-pressed={selected === day.date}
                    style={i === 0 ? { gridColumnStart: new Date(from).getUTCDay() + 1 } : undefined}
                    onClick={() => setSelected(day.date)}
                    onKeyDown={(event) => {
                      const offset = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -7, ArrowDown: 7 }[event.key];
                      if (!offset || event.altKey || event.ctrlKey || event.metaKey) return;
                      event.preventDefault();
                      event.currentTarget.parentElement?.querySelectorAll("button")[i + offset]?.focus();
                    }}
                    className="flex min-h-14 min-w-0 flex-col items-center gap-0.5 border-0 border-t border-solid border-[var(--line-soft)] bg-transparent px-0.5 py-1.5 hover:bg-[var(--bg-1)] focus-visible:outline-2 focus-visible:outline-[var(--accent)] aria-pressed:bg-[var(--accent-soft)] sm:min-h-16"
                  >
                    <span className={isToday ? "font-semibold text-[var(--accent-fg)]" : day.total ? "text-[var(--fg)]" : "text-[var(--fg-muted)]"}>
                      {Number(day.date.slice(-2))}
                    </span>
                    <span className="flex max-w-full flex-wrap justify-center gap-x-1.5 text-[11px] leading-4 text-[var(--fg-muted)]">
                      {stats.map(({ key, tone }) => day[key] > 0 && (
                        <span key={key} className="inline-flex items-center gap-1" style={{ color: toneText(tone) }}><StatusDot tone={tone} />{day[key]}</span>
                      ))}
                      {other > 0 && <span className="inline-flex items-center gap-1"><StatusDot tone="neutral" />{other}</span>}
                    </span>
                  </button>
                );
              })}
            </div>
          )}
        </SectionCard>
        <SectionCard title={selected ?? m("날짜별 실행 기록", "Daily runs", "日別の実行履歴", "每日运行记录")} count={selectedDay?.total} testId="routine-archive-runs">
          <div aria-live="polite" className="min-w-0 border-t border-[var(--line-soft)]">
            {!selected ? (
              <p className="m-0 px-3 py-4 text-[13px] text-[var(--fg-muted)] sm:px-4">{m("날짜를 고르면 그날의 실행 결과가 나와요.", "Choose a day to see its results.", "日付を選択して結果を確認できます。", "选择日期查看结果。")}</p>
            ) : state === "loading" ? (
              <p className="m-0 px-3 py-4 text-[13px] sm:px-4" role="status">{loading}</p>
            ) : state === "error" ? unavailable : runs && selectedDay ? (
              <>
                {selectedDay.total > runs.length ? (
                  <p className="m-0 px-3 pt-3 text-xs text-[var(--fg-muted)] sm:px-4">
                    {m(`전체 ${selectedDay.total}건 중 ${runs.length}건 표시`, `Showing ${runs.length} of ${selectedDay.total}`, `全${selectedDay.total}件中${runs.length}件を表示`, `共${selectedDay.total}条，显示${runs.length}条`)}
                  </p>
                ) : null}
                {runs.length === 0 ? (
                  <p className="m-0 px-3 py-4 text-[13px] sm:px-4">{m("이날은 실행 기록이 없어요.", "No runs on this day.", "この日の実行履歴はありません。", "当天没有运行记录。")}</p>
                ) : (
                  <ul className="m-0 list-none divide-y divide-[var(--line-soft)] p-0">
                    {runs.map((run) => <RunRow key={run.id} run={run} routine={byId.get(run.routine_id)} time={time} t={t} onOpen={byId.has(run.routine_id) ? onOpen : undefined} />)}
                  </ul>
                )}
              </>
            ) : null}
          </div>
        </SectionCard>
      </div>
    </div>
  );
}
