import { lazy, Suspense, useState, type ReactNode } from "react";
import { ChevronRight, FileText, MessageSquare } from "lucide-react";
import type { RoutineRecord, RoutineRunRecord } from "../../api";
import { Button } from "../../kit/free/button-clean";
import { Loading, Skeleton } from "../../kit/free/skeleton-clean";
import { formatDurationMs } from "../../lib/formatDuration";
import { StatusDot, toneText } from "../common/KitPrimitives";
import type { TFunction } from "./model";
import { normalizeDiscordMessageUrl } from "../agent-manager/discord-routing";
import {
  compactResultText,
  routineDisplay,
  routineSchedule,
  formatDateTime,
  formatRelative,
  formatScheduleAbsolute,
  parseTime,
  previewValue,
  runResultFactLabel,
  runResultNoteLabel,
  runFailureReason,
  runInputQueued,
  runStatusTone,
  statusLabel,
  statusTone,
  summarizeRoutineRunResult,
  DOT_TONE,
} from "./routineModel";
import { RoutineRunAi, routineAiSetting } from "./RoutineRunAi";
import { RoutineSkipReason } from "./RoutineSkipReason";
import { cx } from "./ui";

const MarkdownContent = lazy(() => import("../common/MarkdownContent"));

const focusRing = "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--th-focus-ring,var(--accent))]";

function RoutineRunResultPayload({ error, result, t }: { error: string | null; result: unknown | null; t: TFunction }) {
  const hasError = Boolean(error?.trim());
  const errorText = hasError ? compactResultText(runFailureReason(error ?? "", t, result), 520) : null;
  const summary = result === null || result === undefined ? null : summarizeRoutineRunResult(result);
  const visibleSummary = summary?.summary && summary.summary !== compactResultText(error ?? "", 280) ? summary.summary : null;
  if (!hasError && !summary?.structured) return null;

  return (
    <div className="mt-1 flex min-w-0 flex-col gap-1 text-xs leading-5 text-[var(--fg-dim)] [overflow-wrap:anywhere]">
      {hasError ? (
        <p className="m-0 whitespace-pre-wrap text-[var(--err)]">
          <span className="sr-only">{t({ ko: "오류: ", en: "Error: ", ja: "エラー: ", zh: "错误：" })}</span>{errorText}
        </p>
      ) : null}
      {summary?.structured ? (
        <>
          {visibleSummary ? <p className="m-0">{visibleSummary}</p> : null}
          {summary.assistantPreview ? <p className="m-0 whitespace-pre-wrap">{summary.assistantPreview}</p> : null}
          {summary.notes.map((note) => (
            <p key={note.key} className="m-0"><span className="text-[var(--fg-muted)]">{runResultNoteLabel(note.key, t)}</span> {note.value}</p>
          ))}
          {summary.facts.length ? (
            <p className="m-0 flex flex-wrap gap-x-3 text-[11px] leading-5">
              {summary.facts.map((fact) => (
                <span key={`${fact.key}:${fact.value}`} className="min-w-0">
                  <span className="text-[var(--fg-muted)]">{runResultFactLabel(fact.key, t)}</span>{" "}
                  <span className={cx("break-all", fact.mono ? "font-mono" : "tabular-nums")}>{fact.value}</span>
                </span>
              ))}
            </p>
          ) : null}
        </>
      ) : null}
    </div>
  );
}

const LOG_FOLD_CHARS = 600;

function RunLog({ label, text }: { label: string; text: string }) {
  return (
    <details className="group/log min-w-0" open={text.length <= LOG_FOLD_CHARS}>
      <summary className={cx("flex min-h-11 w-fit cursor-pointer items-center text-xs text-[var(--fg-muted)] select-none min-[900px]:min-h-7", focusRing)}>
        <ChevronRight size={14} aria-hidden className="mr-1 transition-transform group-open/log:rotate-90" />{label}
      </summary>
      <pre className="m-0 max-h-72 overflow-auto rounded-[var(--r-sm)] bg-[var(--bg-1)] p-2 font-mono text-[11px] leading-5 break-words whitespace-pre-wrap text-[var(--fg-dim)]">{text}</pre>
    </details>
  );
}

function RunDetails({ run, language, t }: { run: RoutineRunRecord; language: string; t: TFunction }) {
  const m = (ko: string, en: string) => t({ ko, en, ja: en, zh: en });
  const started = parseTime(run.started_at), finished = parseTime(run.finished_at);
  const error = run.error?.trim();
  const failed = runStatusTone(run.status) === "danger";
  const reason = error ? runFailureReason(error, t, run.result_json) : failed && m("기록된 이유가 없어요.", "No reason was recorded.");
  const output = typeof run.result_json === "string" ? run.result_json : run.result_json == null ? "" : JSON.stringify(run.result_json, null, 2);
  const fromScript = ["complete", "skip", "pause"].includes(run.action ?? "");
  const sections = Object(run.discord_log_sections) as Record<string, unknown>;
  const logs = [
    [m("시작 기록", "Start"), sections.started],
    [m("준비 기록", "Inputs"), sections.js_inputs],
    [m("스크립트가 정한 일", "Script action"), sections.js_action],
    [m("끝난 기록", "Outcome"), sections.outcome],
    [m("기록 저장 문제", "Log warning"), run.discord_log_error],
  ].filter((log): log is [string, string] => typeof log[1] === "string" && log[1].trim() !== "");
  return (
    <details className="group/run min-w-0" data-testid="routine-run-details">
      <summary className={cx("flex min-h-11 w-fit cursor-pointer items-center text-xs text-[var(--fg-muted)] select-none min-[900px]:min-h-7", focusRing)}>
        <ChevronRight size={14} aria-hidden className="mr-1 transition-transform group-open/run:rotate-90" />{m("자세히 보기", "Details")}
      </summary>
      <div className="flex min-w-0 flex-col gap-1 pl-4">
        <dl className="m-0">
          <DetailField label={m("걸린 시간", "Duration")} value={started != null && finished != null ? formatDurationMs(finished - started, language === "ko") : m("아직 끝나지 않았어요", "Not finished")} />
          {reason && <DetailField label={m("실패 이유", "Failure reason")} value={reason} />}
        </dl>
        {error && error !== reason && <RunLog label={m("오류 원문", "Original error")} text={error} />}
        {output && <RunLog label={fromScript ? m("스크립트 출력", "Script output") : m("실행 결과", "Run result")} text={output} />}
        {logs.map(([label, text]) => <RunLog key={label} label={label} text={text} />)}
        {!output && !logs.length && <p className="m-0 text-xs text-[var(--fg-muted)]">{m("남은 진단 기록이 없어요.", "No diagnostics were recorded.")}</p>}
      </div>
    </details>
  );
}

function DetailField({ label, value, mono = false }: { label: string; value: string | number | null | undefined; mono?: boolean }) {
  return (
    <div className="min-w-0 py-1.5">
      <dt className="text-xs leading-4 text-[var(--fg-muted)]">{label}</dt>
      <dd className={cx("m-0 mt-0.5 min-w-0 text-[var(--fg)] [overflow-wrap:anywhere]", mono ? "font-mono text-xs leading-5" : "text-[13px] leading-5")}>
        {value ?? "-"}
      </dd>
    </div>
  );
}

const RESULT_PREVIEW_CHARS = 140;

function ExpandableResult({ text, t }: { text: string; t: TFunction }) {
  const [expanded, setExpanded] = useState(false);
  const long = text.length > RESULT_PREVIEW_CHARS || text.includes("\n");
  return (
    <div data-testid="routine-last-result" className="min-w-0">
      <div
        className={cx(
          "min-w-0 text-[13.5px] leading-6 text-[var(--fg)] [overflow-wrap:anywhere]",
          long && !expanded ? "max-h-12 overflow-hidden [mask-image:linear-gradient(to_bottom,black_55%,transparent)]" : "",
        )}
      >
        <Suspense fallback={<p className="whitespace-pre-wrap">{text}</p>}>
          <MarkdownContent content={text} />
        </Suspense>
      </div>
      {long ? (
        <Button variant="ghost" size="sm" className="mt-1 -ml-2" aria-expanded={expanded} onClick={() => setExpanded((value) => !value)}>
          {expanded ? t({ ko: "접기", en: "Show less", ja: "閉じる", zh: "收起" }) : t({ ko: "펼치기", en: "Show more", ja: "もっと見る", zh: "展开" })}
        </Button>
      ) : null}
    </div>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex min-w-0 flex-col gap-1.5 border-t border-[var(--line-soft)] pt-4">
      <h3 className="m-0 text-xs leading-4 font-semibold text-[var(--fg-muted)]">{title}</h3>
      {children}
    </section>
  );
}

export interface RoutineDetailBodyProps {
  routine: RoutineRecord;
  threadUrl: string | null;
  runs: RoutineRunRecord[];
  runsLoading: boolean;
  runsError: boolean;
  t: TFunction;
  localeTag: string;
  language: "ko" | "en" | "ja" | "zh";
  now: number;
  agentName?: string;
  action?: ReactNode;
}

export function RoutineDetailBody({ routine, threadUrl, runs, runsLoading, runsError, t, localeTag, language, now, agentName, action }: RoutineDetailBodyProps) {
  const sourceUrl = normalizeDiscordMessageUrl(routine.source_message_url);
  const { description } = routineDisplay(routine, t);
  const lastResult = routine.last_run?.status === "skipped" || runInputQueued(routine.last_run) ? null : routine.last_result?.trim();
  const lastResultText = lastResult === "routine_answer_failed" ? runFailureReason(lastResult, t, routine.last_run?.result_json) : lastResult;
  const mode = routine.effective_execution_mode;
  const modes: Record<string, string> = { channel: "채널", thread: "스레드", script: "스크립트", headless: "백그라운드 실행" };
  const reasons: Record<string, string> = { manual: "직접 멈춤", failure: "실행 실패", screen: "화면 대기", decision: "결정 대기", completed: "완료", expired: "만료" };
  const due = parseTime(routine.next_due_at);
  const paused = routine.status !== "enabled";
  const tone = statusTone(routine);
  const note = "m-0 text-[13px] leading-5 text-[var(--fg-muted)] [word-break:keep-all]";
  return (
    <div className="flex min-w-0 flex-col gap-4" data-testid="routine-detail">
      <section className="flex min-w-0 flex-col gap-2">
        {description && <p className="m-0 text-sm leading-6 [overflow-wrap:anywhere]">{description}</p>}
        <p className="m-0 flex flex-wrap items-center gap-x-1.5 text-[13px] leading-5 text-[var(--fg)]">
          <StatusDot tone={DOT_TONE[tone]} />
          <span>{statusLabel(routine, t)}</span>
          <span className="text-[var(--fg-muted)]">· {routineSchedule(routine, language)}</span>
        </p>
        {action || threadUrl || sourceUrl ? (
          <div className="mt-1 flex flex-wrap items-center gap-x-4 gap-y-2">
            {action}
            {threadUrl ? (
              <a
                href={threadUrl}
                target="_blank"
                rel="noreferrer"
                data-testid="routine-thread-link"
                className={cx("inline-flex min-h-11 w-fit max-w-full items-center gap-1.5 rounded-[var(--r-sm)] text-[13px] font-medium text-[var(--accent-fg)] hover:underline min-[900px]:min-h-7", focusRing)}
              >
                <MessageSquare size={14} aria-hidden />
                {t({ ko: "디스코드 스레드 열기", en: "Open Discord thread", ja: "Discord スレッドを開く", zh: "打开 Discord 帖子" })}
              </a>
            ) : null}
            {sourceUrl ? (
              <a
                href={sourceUrl}
                target="_blank"
                rel="noopener noreferrer"
                data-testid="routine-source-link"
                className={cx("inline-flex min-h-11 w-fit max-w-full items-center gap-1.5 rounded-[var(--r-sm)] text-[13px] font-medium text-[var(--accent-fg)] hover:underline min-[900px]:min-h-7", focusRing)}
              >
                <FileText size={14} aria-hidden />
                {t({ ko: "디스코드 원본 메시지 열기", en: "Open original Discord message", ja: "Discord 元メッセージを開く", zh: "打开 Discord 原始消息" })}
              </a>
            ) : null}
          </div>
        ) : null}
      </section>

      <Section title={t({ ko: "최근 결과", en: "Latest result", ja: "前回結果", zh: "最近结果" })}>
        <span className="text-sm"><RoutineSkipReason run={routine.last_run} routine={routine} t={t} /></span>
        {runInputQueued(routine.last_run) && <p className={note}>{t({
          ko: "담당에게 요청을 보냈어요. 답변 완료 여부는 아직 알 수 없어요.",
          en: "Sent to the agent. A reply is not yet confirmed.", ja: "送信済みです。回答は未確認です。", zh: "请求已发送，尚未确认回复。"
        })}</p>}
        {lastResultText && <ExpandableResult text={lastResultText} t={t} />}
      </Section>

      <Section title={t({ ko: "다음 실행", en: "Next run", ja: "次回実行", zh: "下次运行" })}>
        {paused ? (
          <p className={note}>
            {routine.status === "detached"
              ? t({ ko: "분리되어 자동 실행하지 않아요.", en: "Detached, so it does not run on its own.", ja: "切り離されているため自動実行しません。", zh: "已分离，不会自动运行。" })
              : t({ ko: "일시정지되어 앞으로의 자동 실행이 멈췄어요.", en: "Paused, so upcoming automatic runs are on hold.", ja: "一時停止中のため自動実行は止まっています。", zh: "已暂停，后续自动运行已停止。" })}
          </p>
        ) : due != null ? (
          <p className="m-0 flex flex-wrap items-baseline gap-x-2 text-[13.5px] leading-5">
            <span className="font-medium whitespace-nowrap text-[var(--fg)] tabular-nums">{formatScheduleAbsolute(due, now, localeTag, t)}</span>
            <span className="text-xs text-[var(--fg-muted)]">{formatRelative(due, localeTag, now)}</span>
          </p>
        ) : (
          <p className={note}>
            {t({ ko: "다음 시각 미정", en: "No run is scheduled.", ja: "予定された実行はありません。手動でのみ実行します。", zh: "没有计划运行，仅手动运行。" })}
          </p>
        )}
      </Section>

      <Section title={t({ ko: "설정", en: "Settings", ja: "設定", zh: "设置" })}>
        <dl className="m-0 grid grid-cols-1 gap-x-4 min-[360px]:grid-cols-2">
          <DetailField label={t({ ko: "최근 실행", en: "Last run", ja: "前回実行", zh: "上次运行" })} value={formatDateTime(routine.last_run_at, localeTag)} />
          <DetailField label={t({ ko: "담당", en: "Agent", ja: "担当", zh: "负责" })} value={agentName ?? routine.agent_id} />
          <DetailField label={t({ ko: "실행 방식", en: "Input target", ja: "入力先", zh: "输入目标" })} value={language === "ko" && mode ? modes[mode] ?? "확인 중" : mode} />
          {mode !== "script" && <DetailField label={t({ ko: "답할 AI", en: "AI", ja: "AI", zh: "AI" })} value={routineAiSetting(routine, t)} />}
          {routine.pause_reason ? (
            <DetailField label={t({ ko: "멈춘 이유", en: "Why paused", ja: "停止理由", zh: "暂停原因" })} value={language === "ko" ? reasons[routine.pause_reason] ?? "확인 중" : routine.pause_reason} />
          ) : null}
        </dl>
        <details className="group">
          <summary className={cx("flex min-h-11 w-fit cursor-pointer select-none items-center rounded-[var(--r-sm)] text-[13px] font-medium text-[var(--fg-dim)] min-[900px]:min-h-8", focusRing)}>
            <ChevronRight size={14} aria-hidden className="mr-1 transition-transform group-open:rotate-90" />
            {t({ ko: "고급 정보", en: "Advanced", ja: "詳細情報", zh: "高级信息" })}
          </summary>
          <dl className="m-0">
            <DetailField label={t({ ko: "스크립트", en: "Script", ja: "スクリプト", zh: "脚本" })} value={routine.script_ref ?? "-"} mono />
            <DetailField label={t({ ko: "루틴 ID", en: "Routine ID", ja: "ルーチン ID", zh: "例程 ID" })} value={routine.id} mono />
            <DetailField label={t({ ko: "스레드 ID", en: "Thread ID", ja: "スレッド ID", zh: "帖子 ID" })} value={routine.discord_thread_id ?? "-"} mono />
            <DetailField label={t({ ko: "체크포인트", en: "Checkpoint", ja: "チェックポイント", zh: "检查点" })} value={previewValue(routine.checkpoint)} mono />
          </dl>
        </details>
      </Section>

      <Section title={t({ ko: "실행 기록", en: "Run history", ja: "実行履歴", zh: "运行记录" })}>
        {runsLoading ? (
          <Loading label={t({ ko: "실행 기록을 불러오는 중", en: "Loading runs", ja: "実行履歴を読み込み中", zh: "正在加载运行记录" })} className="flex flex-col gap-3 py-2">
            {[72, 56, 64].map((width) => (
              <span key={width} className="flex items-center justify-between gap-3">
                <Skeleton width={`${width}%`} height={10} line={20} />
                <Skeleton width={44} height={18} radius={6} />
              </span>
            ))}
          </Loading>
        ) : runsError ? (
          <p className={note}>{t({ ko: "실행 기록을 불러오지 못했어요.", en: "Runs could not be loaded.", ja: "実行履歴を読み込めませんでした。", zh: "无法加载运行记录。" })}</p>
        ) : runs.length === 0 ? (
          <p className={note}>{t({ ko: "아직 실행 기록이 없어요.", en: "No runs yet.", ja: "実行履歴はまだありません。", zh: "还没有运行记录。" })}</p>
        ) : (
          <ul className="m-0 list-none divide-y divide-[var(--line-soft)] p-0" data-testid="routine-run-history">
            {runs.slice(0, 8).map((run) => (
              <li key={run.id} className="py-2.5">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="min-w-0 text-xs tabular-nums text-[var(--fg-muted)]">
                    {formatDateTime(run.started_at, localeTag)}
                    {run.finished_at ? ` → ${formatDateTime(run.finished_at, localeTag)}` : ""}
                  </span>
                  <span className="inline-flex shrink-0 items-center gap-1.5 text-xs leading-5" style={{ color: toneText(DOT_TONE[runStatusTone(run.status)]) }}>
                    <StatusDot tone={DOT_TONE[runStatusTone(run.status)]} /><RoutineSkipReason run={run} routine={routine} t={t} />
                  </span>
                </div>
                {run.status !== "skipped" && !runInputQueued(run) && <RoutineRunResultPayload error={run.error} result={run.result_json} t={t} />}
                <RoutineRunAi run={run} t={t} />
                <RunDetails run={run} language={language} t={t} />
              </li>
            ))}
          </ul>
        )}
      </Section>
    </div>
  );
}

export function routineDetailTitle(routine: RoutineRecord | null, t: TFunction): string {
  return routine
    ? routineDisplay(routine, t).title
    : t({ ko: "루틴 상세", en: "Routine detail", ja: "ルーチン詳細", zh: "例程详情" });
}
