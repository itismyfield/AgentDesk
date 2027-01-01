import { useState } from "react";
import { StatusDot, cn, type DotTone } from "../common/KitPrimitives";
import type { TranscriptTranslator } from "./TurnTranscriptModel";

export type TurnToolCallStatus = "running" | "done" | "failed" | "waiting";

export interface TurnToolCall {
  id: string;
  tool: string;
  at: string;
  status: TurnToolCallStatus;
  input: string;
  tokens?: number;
  duration?: string;
}

const PAGE = 50;

const STATUS_TONE: Record<TurnToolCallStatus, DotTone> = { running: "info", done: "ok", failed: "err", waiting: "neutral" };

export function TurnToolCallList({ calls, tr }: { calls: TurnToolCall[]; tr: TranscriptTranslator }) {
  const [openId, setOpenId] = useState<string | null>(null);
  const [failedOnly, setFailedOnly] = useState(false);
  const [limit, setLimit] = useState(PAGE);
  const statusLabel: Record<TurnToolCallStatus, string> = {
    running: tr("실행 중", "Running"),
    done: tr("끝남", "Done"),
    failed: tr("실패", "Failed"),
    waiting: tr("기다림", "Waiting"),
  };

  if (calls.length === 0) {
    return <p className="m-0 py-4 text-[13px] text-(--fg-muted)">{tr("부른 도구가 없어요.", "No tools were called.")}</p>;
  }

  const counts = new Map<string, number>();
  for (const call of calls) counts.set(call.tool, (counts.get(call.tool) ?? 0) + 1);
  const byTool = Array.from(counts).sort((left, right) => right[1] - left[1]);
  const failures = calls.filter((call) => call.status === "failed");
  const failed = failures.length;
  const canFilter = failed > 0 && failed < calls.length;
  const matching = canFilter && failedOnly ? failures : calls;
  const visible = matching.slice(0, limit);
  const hidden = matching.length - visible.length;

  return (
    <div className="flex min-w-0 flex-col">
      {byTool.length > 1 || canFilter ? <div className="flex min-h-8 min-w-0 flex-wrap items-center justify-between gap-x-4 gap-y-1">
        {byTool.length > 1 ? <p data-testid="turn-tool-counts" className="m-0 flex min-w-0 flex-wrap gap-x-3 text-xs leading-5 text-(--fg-muted)">
          {byTool.map(([tool, count]) => (
            <span key={tool} className="[overflow-wrap:anywhere]">{tool} <span className="tabular-nums text-(--fg)">{count}</span></span>
          ))}
        </p> : null}
        {canFilter ? (
          <button
            type="button"
            aria-pressed={failedOnly}
            onClick={() => setFailedOnly((value) => !value)}
            className={cn(
              "inline-flex min-h-11 items-center gap-1.5 rounded-(--r-sm) border-0 px-2 text-xs sm:min-h-7 focus-visible:outline-2 focus-visible:outline-(--accent)",
              failedOnly ? "bg-(--accent-soft) text-(--fg)" : "bg-transparent text-(--fg-muted) hover:text-(--fg)",
            )}
          >
            <StatusDot tone="err" />{tr(`실패만 ${failed}`, `Failed only ${failed}`)}
          </button>
        ) : null}
      </div> : null}
      <ul aria-label={tr("도구 호출 목록", "Tool calls")} className="m-0 list-none p-0">
        {visible.map((call) => {
          const open = openId === call.id;
          const measured = [call.duration, call.tokens == null ? null : tr(`${call.tokens.toLocaleString()} 토큰`, `${call.tokens.toLocaleString()} tokens`)].filter(Boolean).join(" · ");
          return (
            <li key={call.id} className="border-b border-(--line-soft) last:border-b-0">
              <button
                type="button"
                data-tool-call={call.id}
                data-status={call.status}
                aria-expanded={open}
                onClick={() => setOpenId(open ? null : call.id)}
                className="-mx-2 flex min-h-11 w-[calc(100%+1rem)] min-w-0 flex-col gap-0.5 border-0 bg-transparent px-2 py-2 text-left hover:bg-(--bg-3) focus-visible:-outline-offset-2"
              >
                <span className="flex min-w-0 items-center gap-2 text-[13px] leading-5 text-(--fg)">
                  <span className="min-w-0 flex-1 truncate font-medium">{call.tool}</span>
                  <span className={cn("inline-flex shrink-0 items-center gap-1.5 text-xs", call.status === "failed" ? "text-(--err-fg)" : "text-(--fg-dim)")}>
                    <StatusDot tone={STATUS_TONE[call.status]} />{statusLabel[call.status]}
                  </span>
                </span>
                <span className={cn("min-w-0 max-w-full font-mono text-xs leading-5 text-(--fg-dim)", open ? "whitespace-pre-wrap [overflow-wrap:anywhere]" : "truncate")}>{call.input}</span>
                <span className="text-xs leading-4 tabular-nums text-(--fg-muted)">{measured ? `${call.at} · ${measured}` : call.at}</span>
              </button>
            </li>
          );
        })}
      </ul>
      {hidden > 0 ? (
        <button
          type="button"
          onClick={() => setLimit((value) => value + PAGE)}
          className="min-h-11 w-full border-0 bg-transparent text-xs text-(--fg-dim) hover:text-(--fg) focus-visible:-outline-offset-2 sm:min-h-9"
        >
          {tr(`${hidden}개 더 보기`, `Show ${hidden} more`)}
        </button>
      ) : null}
    </div>
  );
}
