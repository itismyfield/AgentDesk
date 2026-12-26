import { useId, useMemo, useRef, useState, type KeyboardEvent } from "react";
import type * as api from "../../api";
import { getProviderAccent, getProviderLabel } from "../../app/providerTheme";
import {
  AgentTiming,
  type TimingActor,
  type TimingSpan,
} from "../../kit/pro/agent-timing";
import {
  TokenBudget,
  type BudgetModel,
  type BudgetRun,
  type TokenBudgetLabels,
} from "../../kit/pro/token-budget";
import { cn } from "../common/KitPrimitives";
import { TurnToolCallList, type TurnToolCall, type TurnToolCallStatus } from "./TurnToolCallList";
import type { TranscriptTranslator } from "./TurnTranscriptModel";
import { formatTranscriptTimestamp, parseTranscriptDate } from "./turn-transcript-utils";

export const EST_TURN_TOKEN_BUDGET_LIMIT = 32_000;
export const MAX_TOKEN_BUDGET_TURNS = 16;

export type TranscriptTraceViewMode = "timing" | "calls";

export function estimateEventChars(event: api.SessionTranscriptEvent): number {
  const contentLen = event.content?.length ?? 0;
  const summaryLen =
    event.summary && event.summary !== event.content ? event.summary.length : 0;
  return contentLen + summaryLen;
}

export function estimateTranscriptTokens(transcript: api.SessionTranscript): number {
  const userChars = transcript.user_message?.length ?? 0;
  const assistantChars = transcript.assistant_message?.length ?? 0;
  const eventChars = (transcript.events ?? []).reduce(
    (sum, ev) => sum + estimateEventChars(ev),
    0,
  );
  const totalChars = userChars + assistantChars + eventChars;
  return totalChars > 0 ? Math.ceil(totalChars / 4) : 0;
}

const CALL_ERROR_RE = /\b(fail|failed|error|err|reject|rejected|denied|timeout)\b/;
const CALL_WAIT_RE = /\b(wait|waiting|ask|pending|approval|confirm|queued)\b/;
const CALL_RUN_RE = /\b(running|active|in_progress|working)\b/;

export function isTranscriptTurnSettled(
  transcript: api.SessionTranscript,
  events: api.SessionTranscriptEvent[],
): boolean {
  return (
    Boolean(transcript.assistant_message?.trim()) ||
    events.some((ev) => ev.kind === "result" || ev.kind === "assistant")
  );
}

export function resolveTranscriptCallStatus(
  event: api.SessionTranscriptEvent,
  result?: api.SessionTranscriptEvent | null,
  options?: { settled?: boolean },
): TurnToolCallStatus {
  if (event.is_error || result?.is_error || event.kind === "error") {
    return "failed";
  }
  if (result) {
    const resRaw = (result.status ?? "").toLowerCase();
    if (CALL_ERROR_RE.test(resRaw)) return "failed";
    if (CALL_WAIT_RE.test(resRaw)) return "waiting";
    if (CALL_RUN_RE.test(resRaw)) return options?.settled ? "done" : "running";
    return "done";
  }
  const evRaw = (event.status ?? "").toLowerCase();
  if (CALL_ERROR_RE.test(evRaw)) return "failed";
  if (CALL_WAIT_RE.test(evRaw)) return "waiting";
  if (CALL_RUN_RE.test(evRaw)) return options?.settled ? "done" : "running";
  return "done";
}

/** O(N) pairing between tool_use and subsequent matching tool_result events. */
export function pairTranscriptToolEvents(events: api.SessionTranscriptEvent[]): {
  pairedResultForUse: Int32Array;
  usedResult: Uint8Array;
} {
  const n = events.length;
  const pairedResultForUse = new Int32Array(n).fill(-1);
  const usedResult = new Uint8Array(n);
  const prevOpen = new Int32Array(n).fill(-1);
  const nextOpen = new Int32Array(n).fill(-1);
  let openHead = -1;
  let openTail = -1;
  const openByName = new Map<string | null | undefined, number>();

  const appendOpen = (idx: number) => {
    prevOpen[idx] = openTail;
    nextOpen[idx] = -1;
    if (openTail !== -1) nextOpen[openTail] = idx;
    else openHead = idx;
    openTail = idx;
  };

  const removeOpen = (idx: number) => {
    const p = prevOpen[idx];
    const nx = nextOpen[idx];
    if (p !== -1) nextOpen[p] = nx;
    else openHead = nx;
    if (nx !== -1) prevOpen[nx] = p;
    else openTail = p;
    prevOpen[idx] = -1;
    nextOpen[idx] = -1;
  };

  for (let i = 0; i < n; i += 1) {
    const event = events[i];
    if (event.kind === "tool_use") {
      const prevIdx = openByName.get(event.tool_name);
      if (prevIdx !== undefined) removeOpen(prevIdx);
      openByName.set(event.tool_name, i);
      appendOpen(i);
    } else if (event.kind === "tool_result") {
      let matchedIdx = -1;
      if (!event.tool_name) {
        matchedIdx = openHead;
      } else {
        for (const key of [event.tool_name, null, undefined, ""] as const) {
          const candidateIdx = openByName.get(key);
          if (
            candidateIdx !== undefined &&
            (matchedIdx === -1 || candidateIdx < matchedIdx)
          ) {
            matchedIdx = candidateIdx;
          }
        }
      }
      if (matchedIdx !== -1) {
        pairedResultForUse[matchedIdx] = i;
        usedResult[i] = 1;
        openByName.delete(events[matchedIdx].tool_name);
        removeOpen(matchedIdx);
      }
    }
  }

  return { pairedResultForUse, usedResult };
}

function normalizeBudgetProvider(
  provider: string | null | undefined,
): { id: string; name: string; color: string } | null {
  const raw = provider?.trim().toLowerCase() || "";
  if (!raw) return null;
  const themeKey = raw === "agy" ? "antigravity" : raw;
  const accent = getProviderAccent(themeKey);
  const name = raw === "agy" ? "AGY" : getProviderLabel(themeKey);
  const color =
    raw === "agy"
      ? "var(--antigravity, var(--gemini))"
      : accent !== "var(--fg-faint)"
        ? accent
        : "var(--info)";
  return { id: raw, name, color };
}

/** Maps up to 16 recent turns chronologically (oldest -> newest) for TokenBudget. */
export function buildTurnTokenBudget(
  transcripts: api.SessionTranscript[],
  isKo: boolean,
): { runs: BudgetRun[]; models: BudgetModel[]; limit: number } {
  const indexed = transcripts.map((transcript, idx) => ({
    transcript,
    idx,
    timeMs: parseTranscriptDate(transcript.created_at)?.getTime() ?? null,
  }));

  indexed.sort((a, b) => {
    if (a.timeMs != null && b.timeMs != null && a.timeMs !== b.timeMs) {
      return a.timeMs - b.timeMs;
    }
    return b.idx - a.idx;
  });

  const recentChronological = indexed.slice(-MAX_TOKEN_BUDGET_TURNS);
  const modelMap = new Map<string, BudgetModel>();
  const runs: BudgetRun[] = recentChronological.map(({ transcript }) => {
    const providerMeta = normalizeBudgetProvider(transcript.provider);
    if (providerMeta && !modelMap.has(providerMeta.id)) {
      modelMap.set(providerMeta.id, {
        id: providerMeta.id,
        name: providerMeta.name,
        color: providerMeta.color,
      });
    }
    return {
      id: transcript.turn_id,
      tokens: estimateTranscriptTokens(transcript),
      model: providerMeta?.id,
      label: formatTranscriptTimestamp(transcript.created_at, isKo),
    };
  });

  return {
    runs,
    models: Array.from(modelMap.values()),
    limit: EST_TURN_TOKEN_BUDGET_LIMIT,
  };
}

function buildTokenBudgetLabels(tr: TranscriptTranslator): TokenBudgetLabels {
  return {
    title: tr("턴별 추정 토큰 예산", "Per-turn est. token budget"),
    actionLabel: tr("열기", "Open"),
    avgSuffix: tr("턴당 평균 (추정)", "est. avg / turn"),
    limitPrefix: tr("기준 한도", "Ref. limit"),
    withinLimit: tr("모든 턴이 기준 한도 이내 (추정)", "All turns within est. limit"),
    unknownModel: tr("미지정", "Unassigned"),
    empty: tr("모아 둔 토큰 기록이 없어요.", "No turn token estimates available."),
    chartAria: tr(
      "턴별 추정 토큰 사용량 막대 차트 (글자수/4 기준)",
      "Per-turn estimated token usage bar chart (chars/4)",
    ),
    overCount: (count) =>
      tr(`${count}개 턴 한도 초과 (추정)`, `${count} over est. limit`),
    moreModels: (count) => tr(`+${count}개 더`, `+${count} more`),
    runDetail: (label, model, tokens, overBy) =>
      overBy
        ? tr(
            `${label} · ${model} · 약 ${tokens} (+${overBy} 초과)`,
            `${label} · ${model} · ~${tokens} (+${overBy} over limit)`,
          )
        : tr(`${label} · ${model} · 약 ${tokens}`, `${label} · ${model} · ~${tokens}`),
  };
}

export function TurnTokenBudgetSection({
  transcripts,
  isKo,
  tr,
}: {
  transcripts: api.SessionTranscript[];
  isKo: boolean;
  tr: TranscriptTranslator;
}) {
  const budget = useMemo(
    () => buildTurnTokenBudget(transcripts, isKo),
    [transcripts, isKo],
  );
  const labels = useMemo(() => buildTokenBudgetLabels(tr), [tr]);

  if (budget.runs.length === 0) return null;

  return (
    <div data-testid="turn-transcript-token-budget" className="min-w-0 [&_.aui-token-budget-limit-line]:border-t! [&_.aui-token-budget-limit-line]:border-[var(--line)]! [&_.aui-token-budget-limit-pill]:hidden! [&_.aui-token-budget-limit-tag]:text-[11px]! [&_.aui-token-budget-limit-tag]:text-[var(--fg-muted)]! [&_.aui-token-budget-over-badge]:bg-transparent! [&_.aui-token-budget-over-badge]:p-0! [&_.aui-token-budget-over-badge]:text-[var(--err-fg)]! [&_.aui-token-budget-over-seg]:bg-[var(--err)]! [&_.aui-token-budget-frame]:rounded-none! [&_.aui-token-budget-frame]:border-0! [&_.aui-token-budget-frame]:bg-transparent! [&_.aui-token-budget-frame]:p-0! [&_.aui-token-budget-frame]:shadow-none! [&_.aui-token-budget-mark]:hidden! [&_.aui-token-budget-ok-badge]:hidden! [&_.aui-token-budget-stage]:rounded-none! [&_.aui-token-budget-stage]:border-b! [&_.aui-token-budget-stage]:border-[var(--line-soft)]! [&_.aui-token-budget-stage]:bg-transparent! [&_.aui-token-budget-stage]:px-0! [&_.aui-token-budget-title]:text-xs! [&_.aui-token-budget-title]:text-[var(--fg-muted)]!">
      <TokenBudget
        title={labels.title}
        runs={budget.runs}
        models={budget.models}
        limit={budget.limit}
        labels={labels}
      />
    </div>
  );
}

export interface TurnTraceViewsSectionProps {
  events: api.SessionTranscriptEvent[];
  timing: { actors: TimingActor[]; spans: TimingSpan[]; duration: number } | null;
  toolCalls: TurnToolCall[];
  tr: TranscriptTranslator;
  view?: TranscriptTraceViewMode;
  defaultView?: TranscriptTraceViewMode;
  onViewChange?: (next: TranscriptTraceViewMode) => void;
}

export function TurnTraceViewsSection({
  events,
  timing,
  toolCalls,
  tr,
  view: viewProp,
  defaultView = "timing",
  onViewChange,
}: TurnTraceViewsSectionProps) {
  const [innerView, setInnerView] = useState<TranscriptTraceViewMode>(defaultView);
  const view = viewProp ?? innerView;
  const setView = (next: TranscriptTraceViewMode) => {
    if (viewProp === undefined) setInnerView(next);
    onViewChange?.(next);
  };
  const tabRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const baseId = useId();
  const panelId = `${baseId}-panel`;

  if (events.length === 0) return null;

  const tabs: Array<{ mode: TranscriptTraceViewMode; label: string; count?: number }> = [
    { mode: "timing", label: tr("진행 순서", "Timing") },
    { mode: "calls", label: tr("도구 호출", "Tool calls"), count: toolCalls.length },
  ];

  const handleTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>, idx: number) => {
    let nextIdx: number | null = null;
    if (event.key === "ArrowRight") nextIdx = (idx + 1) % tabs.length;
    else if (event.key === "ArrowLeft") nextIdx = (idx - 1 + tabs.length) % tabs.length;
    else if (event.key === "Home") nextIdx = 0;
    else if (event.key === "End") nextIdx = tabs.length - 1;
    if (nextIdx !== null) {
      event.preventDefault();
      setView(tabs[nextIdx].mode);
      tabRefs.current[nextIdx]?.focus();
    }
  };

  return (
    <div className="flex min-w-0 flex-col gap-3" data-testid="turn-transcript-trace-views">
      <div
        role="tablist"
        aria-label={tr("실행 기록 보기", "Execution trace view")}
        data-testid="turn-transcript-trace-tabs"
        className="flex min-w-0 gap-4 border-b border-(--line-soft)"
      >
        {tabs.map((tab, idx) => {
          const active = view === tab.mode;
          return (
            <button
              key={tab.mode}
              ref={(el) => {
                tabRefs.current[idx] = el;
              }}
              type="button"
              role="tab"
              id={`${baseId}-${tab.mode}`}
              aria-selected={active}
              aria-controls={panelId}
              tabIndex={active ? 0 : -1}
              data-trace-view={tab.mode}
              data-testid={`turn-transcript-trace-tab-${tab.mode}`}
              onClick={() => setView(tab.mode)}
              onKeyDown={(e) => handleTabKeyDown(e, idx)}
              className={cn(
                "-mb-px inline-flex min-h-[44px] min-w-[44px] items-center justify-center gap-1.5 border-0 border-b-2 bg-transparent px-0.5 text-[13px] font-medium transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--th-focus-ring,var(--accent))]",
                active ? "border-(--fg) text-(--fg)" : "border-transparent text-(--fg-muted) hover:text-(--fg)",
              )}
            >
              {tab.label}
              {tab.count ? <span className="text-xs text-(--fg-muted) tabular-nums">{tab.count}</span> : null}
            </button>
          );
        })}
      </div>

      <div role="tabpanel" id={panelId} aria-labelledby={`${baseId}-${view}`} className="min-w-0">
        {view === "timing" && timing ? (
          <div data-testid="turn-transcript-timing" className="min-w-0 [&_.aui-agent-timing]:rounded-none! [&_.aui-agent-timing]:border-0! [&_.aui-agent-timing]:bg-transparent! [&_.aui-agent-timing]:p-0! [&_.aui-agent-timing]:shadow-none! [&_.aui-agent-timing-axis]:grid-cols-1! [&_.aui-agent-timing-axis>span]:hidden! [&_.aui-agent-timing-head]:hidden! [&_.aui-agent-timing-lane]:h-9! [&_.aui-agent-timing-name]:hidden! [&_.aui-agent-timing-row]:grid-cols-1! [&_.aui-agent-timing-span]:top-2! [&_.aui-agent-timing-span]:h-5! [&_.aui-agent-timing-span]:rounded-(--r-sm)! [&_.aui-agent-timing-span]:leading-[18px]! [&_.aui-agent-timing-span[data-kind=waiting]]:[--lane:var(--fg-muted)]!">
            <AgentTiming
              title={tr("실행 순서", "Execution timing")}
              labels={{
                title: tr("실행 순서", "Execution timing"),
                idle: tr("쉬는 중", "Idle"),
                active: tr("진행 중", "Running"),
              }}
              actors={timing.actors}
              spans={timing.spans}
              duration={timing.duration}
              className="mt-0!"
            />
            <p className="mt-2 text-xs text-(--fg-muted)">
              {tr("막대는 순서만 보여 줘요. 길이는 실제 걸린 시간이 아니에요.", "Bars show order only; lengths are not measured times.")}
            </p>
          </div>
        ) : null}

        {view === "calls" ? (
          <div data-testid="turn-transcript-tool-calls" className="min-w-0">
            <TurnToolCallList calls={toolCalls} tr={tr} />
          </div>
        ) : null}
      </div>
    </div>
  );
}
