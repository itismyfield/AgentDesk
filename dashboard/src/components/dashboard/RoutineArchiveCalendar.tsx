import { useEffect, useState } from "react";
import { Check, ChevronLeft, ChevronRight, CircleAlert, CircleStop, Ellipsis, Pause, RefreshCw } from "lucide-react";
import { getRoutineRunArchive, type RoutineRecord, type RoutineRunArchive } from "../../api/routines";
import { Button } from "../../kit/free/button-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { Cap, Chip, SectionCard, type DotTone } from "../common/KitPrimitives";
import type { TFunction } from "./model";
import { compactResultText, runStatusLabel, runStatusTone, summarizeRoutineRunResult, type RoutineTone } from "./routineModel";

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

function RunRow({ run, t, time, onOpen }: {
  run: Run;
  t: TFunction;
  time: Intl.DateTimeFormat;
  onOpen?: ArchiveProps["onOpen"];
}) {
  const status = run.status === "error" ? "failed" : run.status;
  const label = runStatusLabel(status, t)?.replace(/^(최근|Last|前回|最近)\s?/, "");
  const result = summarizeRoutineRunResult(run.result_json);
  const summary = result.summary ?? result.assistantPreview ?? result.notes[0]?.value ?? result.rawPreview;
  const error = compactResultText(run.error ?? "");
  const name = run.name || run.routine_id;

  return (
    <li className="flex min-w-0 flex-col gap-1 px-3 py-2 text-[13px] [overflow-wrap:anywhere] sm:px-4">
      <div className="flex flex-wrap items-center gap-x-2">
        <time className="text-xs tabular-nums text-[var(--fg-muted)]" dateTime={run.started_at}>{time.format(Date.parse(run.started_at))}</time>
        <Chip tone={tones[runStatusTone(status)]}>{label}</Chip>
        <button type="button" disabled={!onOpen} onClick={(e) => onOpen?.(run.routine_id, e.currentTarget)}
          aria-label={t({ ko: `${name} 상세 열기`, en: `Open details for ${name}`, ja: `${name} の詳細を開く`, zh: `查看 ${name} 的详情` })}
          className="flex min-h-11 min-w-0 flex-1 items-center justify-end gap-1 text-right font-medium text-[var(--accent-fg)] hover:underline focus-visible:outline-2 disabled:text-[var(--fg-muted)]">
          {name}{onOpen && <ChevronRight size={14} className="shrink-0" aria-hidden />}
        </button>
      </div>
      {error && <span className="whitespace-pre-wrap text-[var(--err)]">{error}</span>}
      {summary && summary !== error && <span className="whitespace-pre-wrap">{summary}</span>}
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
  const routineIds = new Set(routines.map((r) => r.id));
  const selectedDay = days?.find((day) => day.date === selected);
  const active = days?.filter((day) => day.total > 0).length;
  const navigate = (key: string) => {
    setSelected(null);
    setAnchor(key);
  };
  const stats = [
    { key: "succeeded", name: m("완료", "Completed", "完了", "完成"), tone: "ok", Icon: Check },
    { key: "failed", name: m("오류", "Errors", "エラー", "错误"), tone: "err", Icon: CircleAlert },
    { key: "interrupted", name: m("중단", "Interrupted", "中断", "中断"), tone: "warn", Icon: CircleStop },
    { key: "paused", name: m("보류", "Paused", "保留", "暂停"), tone: "info", Icon: Pause },
  ] as const;
  const total = m("전체", "Total", "合計", "总计");
  const describe = (day: Day) => [
    day.date, `${total} ${day.total}`, ...stats.map(({ key, name }) => `${name} ${day[key]}`),
  ].join(" · ");
  const time = new Intl.DateTimeFormat(localeTag, { timeZone: "Asia/Seoul", hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  const title = period === "month" ? from.slice(0, 7) : `${from} – ${to}`;
  const loading = m("불러오는 중…", "Loading…", "読み込み中…", "正在加载…");
  const unavailable = (
    <p className="p-3 text-sm text-[var(--err)]" role="alert">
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
      {listError && <p role="alert">{m("루틴 목록을 새로 읽지 못했어요.", "Could not refresh routines.", "ルーチンを更新できませんでした。", "无法刷新例程。")}</p>}
      <div className="grid min-w-0 grid-cols-1 items-start gap-3 @[52rem]/archive:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)]">
        <SectionCard title={`${title} · KST`} testId="routine-archive-calendar">
          {days && (
            <div className="flex flex-wrap items-center gap-1.5 px-3 pb-3 tabular-nums sm:px-4">
              <Cap className="mr-1">{m("활동 일수", "Active days", "稼働日数", "活跃天数")} {active}</Cap>
              {stats.map(({ key, name, tone, Icon }) => (
                <Chip key={key} tone={tone}>
                  <Icon aria-hidden />{name} {days.reduce((sum, day) => sum + day[key], 0)}
                </Chip>
              ))}
            </div>
          )}
          {state === "error" && !selected && unavailable}
          {state === "loading" && !selected && <p className="px-3 pb-3 text-sm" role="status">{loading}</p>}
          {active === 0 && state === "ready" && (
            <p className="px-3 pb-3 text-sm" role="status">
              {m("이 기간에는 실행 기록이 없어요.", "No runs in this period.", "この期間の実行履歴はありません。", "本期没有运行记录。")}
            </p>
          )}
          {days && (
            <div className="grid grid-cols-7 gap-0.5 border-t border-[var(--line-soft)] p-1.5 text-xs tabular-nums sm:gap-1 sm:p-3">
              {weekdays.map((label) => <span key={label} className="py-1 text-center text-[var(--fg-muted)]">{label}</span>)}
              {days.map((day, i) => {
                const other = day.total - day.succeeded - day.failed - day.interrupted - day.paused;
                return (
                  <button
                    key={day.date} type="button" aria-label={describe(day)} title={describe(day)}
                    aria-current={today === day.date ? "date" : undefined} aria-pressed={selected === day.date}
                    style={i === 0 ? { gridColumnStart: new Date(from).getUTCDay() + 1 } : undefined}
                    onClick={() => setSelected(day.date)}
                    onKeyDown={(event) => {
                      const offset = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -7, ArrowDown: 7 }[event.key];
                      if (!offset || event.altKey || event.ctrlKey || event.metaKey) return;
                      event.preventDefault();
                      event.currentTarget.parentElement?.querySelectorAll("button")[i + offset]?.focus();
                    }}
                    className="flex min-h-14 min-w-0 flex-col items-center gap-1 rounded-[var(--r-sm)] border border-[var(--line-soft)] bg-[var(--bg-1)] px-0.5 py-1 hover:bg-[var(--bg-3)] focus-visible:outline-2 focus-visible:outline-[var(--th-focus-ring,var(--accent))] aria-pressed:border-[var(--accent)] aria-pressed:bg-[var(--bg-3)] sm:min-h-16"
                  >
                    <span className={today === day.date ? "font-bold text-[var(--accent-fg)] underline underline-offset-2" : day.total ? "font-medium" : "text-[var(--fg-muted)]"}>
                      {Number(day.date.slice(-2))}
                    </span>
                    <span className="flex max-w-full flex-wrap justify-center gap-0.5 [overflow-wrap:anywhere]">
                      {stats.map(({ key, tone, Icon }) => day[key] > 0 && (
                        <Chip key={key} tone={tone} className="h-auto max-w-full shrink gap-0.5 px-0.5 py-0.5 text-[11px] whitespace-normal sm:px-1">
                          <Icon aria-hidden className="shrink-0" />{day[key]}
                        </Chip>
                      ))}
                      {other > 0 && <span className="inline-flex items-center gap-0.5 text-[var(--fg-muted)]"><Ellipsis size={12} aria-hidden />{other}</span>}
                    </span>
                  </button>
                );
              })}
            </div>
          )}
        </SectionCard>
        <SectionCard title={selected ?? m("날짜별 실행 기록", "Daily runs", "日別の実行履歴", "每日运行记录")} testId="routine-archive-runs">
          <div aria-live="polite" className="min-w-0 border-t border-[var(--line-soft)]">
            {!selected ? (
              <p className="p-4 text-sm text-[var(--fg-muted)]">{m("날짜를 선택해 실행 결과를 확인하세요.", "Choose a day to see its results.", "日付を選択して結果を確認できます。", "选择日期查看结果。")}</p>
            ) : state === "loading" ? (
              <p className="p-4 text-sm" role="status">{loading}</p>
            ) : state === "error" ? unavailable : runs && selectedDay ? (
              <>
                <div className="flex flex-wrap items-center gap-2 px-3 pt-3 sm:px-4">
                  <Cap>{selectedDay.total > runs.length
                    ? m(`전체 ${selectedDay.total}건 중 ${runs.length}건 표시`, `Showing ${runs.length} of ${selectedDay.total}`, `全${selectedDay.total}件中${runs.length}件を表示`, `共${selectedDay.total}条，显示${runs.length}条`)
                    : `${total} ${runs.length}`}</Cap>
                  {stats.map(({ key, name, tone }) => selectedDay[key] > 0 && <Chip key={key} tone={tone}>{name} {selectedDay[key]}</Chip>)}
                </div>
                {runs.length === 0 ? (
                  <p className="p-4 text-sm">{m("이날은 실행 기록이 없어요.", "No runs on this day.", "この日の実行履歴はありません。", "当天没有运行记录。")}</p>
                ) : (
                  <ul className="m-0 list-none divide-y divide-[var(--line-soft)] p-0">
                    {runs.map((run) => <RunRow key={run.id} run={run} time={time} t={t} onOpen={routineIds.has(run.routine_id) ? onOpen : undefined} />)}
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
