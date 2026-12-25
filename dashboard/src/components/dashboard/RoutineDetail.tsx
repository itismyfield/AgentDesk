import { lazy, Suspense, useState, type ReactNode } from "react";
import { ChevronRight, FileText, MessageSquare } from "lucide-react";
import type { RoutineRecord, RoutineRunRecord } from "../../api";
import type { RoutineExecutionMode } from "../../api/routines";
import type { Agent } from "../../types";
import { Select } from "../../kit/free/select-clean";
import { AgentExecutionNodeSelect } from "../agent-manager/AgentExecutionNodeSelect";
import { Button } from "../../kit/free/button-clean";
import { Loading, Skeleton } from "../../kit/free/skeleton-clean";
import { StatusDot, toneText, type DotTone } from "../common/KitPrimitives";
import type { TFunction } from "./model";
import { normalizeDiscordMessageUrl } from "../agent-manager/discord-routing";
import {
  compactResultText,
  describeRoutinePurpose,
  describeRoutineSchedule,
  formatDateTime,
  formatRelative,
  formatScheduleAbsolute,
  parseTime,
  previewValue,
  runResultFactLabel,
  runResultNoteLabel,
  runInputQueued,
  runSummaryLabel,
  runStatusTone,
  statusLabel,
  statusTone,
  summarizeRoutineRunResult,
  type RoutineTone,
} from "./routineModel";
import { cx } from "./ui";

const MarkdownContent = lazy(() => import("../common/MarkdownContent"));

const DOT_TONE: Record<RoutineTone, DotTone> = { info: "info", success: "ok", warn: "warn", neutral: "neutral", danger: "err" };
const focusRing = "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--th-focus-ring,var(--accent))]";

function RoutineRunResultPayload({ error, result, wakeOnCheck, t }: { error: string | null; result: unknown | null; wakeOnCheck: boolean; t: TFunction }) {
  const hasError = Boolean(error?.trim());
  const errorText = hasError ? compactResultText(error ?? "", 520) : null;
  const summary = result === null || result === undefined ? null : summarizeRoutineRunResult(result);
  const visibleSummary = summary?.summary && summary.summary !== errorText ? summary.summary : null;
  if (!hasError && !summary) return null;
  const rawPreview = wakeOnCheck && result && typeof result === "object"
    && "reason" in result && result.reason === "check_not_met"
    && "exitCode" in result && typeof result.exitCode === "number"
    && "stderr" in result && typeof result.stderr === "string"
    ? JSON.stringify({ reason: result.reason, exitCode: result.exitCode, stderr: result.stderr.slice(0, 1024) }, null, 2)
    : summary?.rawPreview;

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
      {rawPreview ? (
        <details className="group">
          <summary className={cx("flex min-h-11 w-fit cursor-pointer items-center text-[var(--fg-muted)] select-none min-[900px]:min-h-7", focusRing)}>
            <ChevronRight size={14} aria-hidden className="mr-1 transition-transform group-open:rotate-90" />
            {t({ ko: "원본 보기", en: "Raw JSON", ja: "元JSON", zh: "原始 JSON" })}
          </summary>
          <pre className="m-0 max-h-36 overflow-auto font-mono text-[11px] leading-5 break-words whitespace-pre-wrap">{rawPreview}</pre>
        </details>
      ) : null}
    </div>
  );
}

function RoutineRunDiagnostics({ sections, t }: { sections: RoutineRunRecord["discord_log_sections"]; t: TFunction }) {
  if (!sections || typeof sections !== "object" || Array.isArray(sections)) return null;
  const entries = [
    ["started", t({ ko: "시작", en: "Started", ja: "開始", zh: "开始" })],
    ["js_inputs", t({ ko: "스크립트 입력", en: "Script inputs", ja: "スクリプト入力", zh: "脚本输入" })],
    ["js_action", t({ ko: "스크립트 동작", en: "Script action", ja: "スクリプト動作", zh: "脚本动作" })],
    ["outcome", t({ ko: "결과", en: "Outcome", ja: "結果", zh: "结果" })],
  ].flatMap(([key, label]) => {
    const text = sections[key];
    return typeof text === "string" && text.trim() ? [{ key, label, text }] : [];
  });
  if (!entries.length) return null;
  return (
    <details className="group mt-1 text-xs text-[var(--fg-dim)]">
      <summary className={cx("flex min-h-11 w-fit cursor-pointer items-center text-[var(--fg-muted)] select-none min-[900px]:min-h-7", focusRing)}>
        <ChevronRight size={14} aria-hidden className="mr-1 transition-transform group-open:rotate-90" />
        {t({ ko: "진단", en: "Diagnostics", ja: "診断", zh: "诊断" })}
      </summary>
      {entries.map(({ key, label, text }) => (
        <div key={key} className="mt-2 min-w-0">
          <h4 className="m-0 text-xs font-medium text-[var(--fg-muted)]">{label}</h4>
          <pre className="m-0 max-h-36 overflow-auto font-mono text-[11px] leading-5 whitespace-pre-wrap [overflow-wrap:anywhere]">{text}</pre>
        </div>
      ))}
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
        <Button variant="ghost" size="sm" className="mt-1" aria-expanded={expanded} onClick={() => setExpanded((value) => !value)}>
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
  agent?: Agent;
  modePending?: boolean;
  onModeChange?: (mode: RoutineExecutionMode) => void;
  action?: ReactNode;
}

export function RoutineDetailBody({ routine, threadUrl, runs, runsLoading, runsError, t, localeTag, language, now, agentName, agent, modePending, onModeChange, action }: RoutineDetailBodyProps) {
  const sourceUrl = normalizeDiscordMessageUrl(routine.source_message_url);
  const lastResult = runInputQueued(routine.last_run) ? runSummaryLabel(routine.last_run, t) : routine.last_result?.trim();
  const due = parseTime(routine.next_due_at);
  const paused = routine.status !== "enabled";
  const tone = statusTone(routine);
  const note = "m-0 text-[13px] leading-5 text-[var(--fg-muted)] [word-break:keep-all]";
  const runLabel = (run: Parameters<typeof runSummaryLabel>[0]) => runSummaryLabel(run, t)?.replace(/^(최근|Last|前回|最近)\s?/, "") ?? run?.status;
  const modeLabel = t({ ko: "실행 방식", en: "Input target", ja: "入力先", zh: "输入目标" });
  const modes: { value: RoutineExecutionMode; label: string }[] = [
    { value: "channel", label: t({ ko: "채널", en: "Channel", ja: "チャンネル", zh: "频道" }) },
    { value: "thread", label: t({ ko: "새 스레드", en: "New thread", ja: "新規スレッド", zh: "新帖子" }) },
    ...(!routine.wake_on_check && !routine.one_shot ? [{ value: "script" as const, label: t({ ko: "스크립트만", en: "Script only", ja: "スクリプトのみ", zh: "仅脚本" }) }] : []),
  ];

  return (
    <div className="flex min-w-0 flex-col gap-4" data-testid="routine-detail">
      <section className="flex min-w-0 flex-col gap-2">
        <p className="m-0 flex flex-wrap items-center gap-x-1.5 text-[13px] leading-5 text-[var(--fg)]">
          <StatusDot tone={DOT_TONE[tone]} />
          <span>{statusLabel(routine, t)}</span>
          <span className="text-[var(--fg-muted)]">· {describeRoutineSchedule(routine.schedule, language)}</span>
        </p>
        <p className="m-0 font-mono text-xs leading-5 text-[var(--fg-muted)] [overflow-wrap:anywhere]">{routine.name}</p>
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

      {lastResult ? (
        <Section title={t({ ko: "최근 결과", en: "Latest result", ja: "前回結果", zh: "最近结果" })}>
          <ExpandableResult text={lastResult} t={t} />
        </Section>
      ) : null}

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
            {t({ ko: "예정된 실행이 없어요. 수동으로만 실행해요.", en: "No run is scheduled. It only runs manually.", ja: "予定された実行はありません。手動でのみ実行します。", zh: "没有计划运行，仅手动运行。" })}
          </p>
        )}
      </Section>

      <Section title={t({ ko: "설정", en: "Settings", ja: "設定", zh: "设置" })}>
        <dl className="m-0 grid grid-cols-1 gap-x-4 min-[360px]:grid-cols-2">
          <DetailField label={t({ ko: "최근 실행", en: "Last run", ja: "前回実行", zh: "上次运行" })} value={formatDateTime(routine.last_run_at, localeTag)} />
          <DetailField label={t({ ko: "담당", en: "Agent", ja: "担当", zh: "负责" })} value={agentName ?? routine.agent_id} />
          {onModeChange ? (
            <div className="min-w-0 py-1.5">
              <dt className="text-xs leading-4 text-[var(--fg-muted)]">{modeLabel}</dt>
              <dd className="m-0 mt-0.5">
                <Select aria-label={modeLabel} value={routine.effective_execution_mode ?? null} options={modes} disabled={modePending}
                  hint={t({ ko: "다음 실행부터 적용", en: "Applies from the next run", ja: "次回実行から適用", zh: "从下次运行起生效" })}
                  onChange={(value) => { const mode = modes.find((option) => option.value === value); if (mode) onModeChange(mode.value); }} />
              </dd>
            </div>
          ) : <DetailField label={modeLabel} value={routine.effective_execution_mode ?? "-"} />}
          {routine.pause_reason ? (
            <DetailField label={t({ ko: "멈춘 이유", en: "Why paused", ja: "停止理由", zh: "暂停原因" })} value={routine.pause_reason} />
          ) : null}
        </dl>
        {agent && onModeChange ? (
          <div className="flex min-w-0 flex-col gap-1.5 pt-2">
            <AgentExecutionNodeSelect key={agent.id} agentId={agent.id} provider={(agent.cli_provider || (agent as { provider?: string }).provider)?.trim() || "claude"} tr={(ko, en) => t({ ko, en, ja: en, zh: en })} />
            <p className={note}>{t({ ko: "이 에이전트의 모든 입력에 적용됩니다.", en: "Applies to all inputs for this agent.", ja: "このエージェントの全入力に適用されます。", zh: "适用于此智能体的所有输入。" })}</p>
          </div>
        ) : null}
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
                    <StatusDot tone={DOT_TONE[runStatusTone(run.status)]} />{runLabel(run)}
                  </span>
                </div>
                <RoutineRunResultPayload error={run.error} result={run.result_json} wakeOnCheck={routine.wake_on_check} t={t} />
                <RoutineRunDiagnostics sections={run.discord_log_sections} t={t} />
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
    ? describeRoutinePurpose(routine, t)
    : t({ ko: "루틴 상세", en: "Routine detail", ja: "ルーチン詳細", zh: "例程详情" });
}
