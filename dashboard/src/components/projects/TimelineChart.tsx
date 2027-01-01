import { ChevronRight } from "lucide-react";
import { useState, type CSSProperties, type ReactNode } from "react";
import { Button } from "../../kit/free/button-clean";
import { StatusDot, cn, type DotTone } from "../common/KitPrimitives";
import type { Tr } from "./projectView";
import { duration, ticks, type Phase, type PhaseKind, type Row, type RunState, type Window } from "./timeline";

const GRID = "grid w-full min-w-0 grid-cols-[minmax(0,34%)_minmax(0,1fr)_minmax(0,15rem)] items-center gap-x-3.5 px-4 @max-3xl:grid-cols-1 @max-3xl:px-3";
const TRACK = "relative block @max-3xl:row-start-3";
const stripes = (color: string) => `repeating-linear-gradient(135deg, ${color} 0 4px, color-mix(in srgb, ${color} 55%, var(--bg-2)) 4px 8px)`;
const PAINT: Record<PhaseKind, CSSProperties> = {
  agent: { background: "var(--accent)" },
  retry: { background: stripes("var(--accent)") },
  check: { background: "var(--ok)" },
  approval: { background: stripes("var(--warn)") },
  wait: { background: "repeating-linear-gradient(90deg, var(--fg-faint) 0 3px, transparent 3px 6px)", height: 2 },
  two: { background: "var(--accent)" },
  many: { background: "var(--accent)" },
};
const LOAD: Partial<Record<PhaseKind, number>> = { agent: 6, two: 12, many: 18 };
export const ROW_TONE: Record<RunState, DotTone> = { done: "ok", failed: "err", "needs-you": "warn", running: "info", scheduled: "neutral", stopped: "neutral" };

const paint = ({ kind, failed, usual }: Phase, load: boolean): CSSProperties => ({
  height: load ? LOAD[kind] : undefined,
  ...PAINT[kind],
  ...(failed && { background: "var(--err)" }),
  ...(usual && { background: "var(--warn)" }),
});
const two = (value: number) => String(value).padStart(2, "0");
const clock = (time: number, dated: boolean) => {
  const at = new Date(time);
  return dated && !at.getHours() ? `${at.getMonth() + 1}/${at.getDate()}` : `${at.getHours()}:${two(at.getMinutes())}`;
};

function Track({ phases, at, tr, load = false, named = false, className }: { phases: Phase[]; at: (time: number) => number; tr: Tr; load?: boolean; named?: boolean; className: string }) {
  return <span className={cn(TRACK, className)}>
    {phases.map((phase) => {
      const left = at(phase.start), wide = at(phase.end) - left;
      return <span key={phase.id} title={`${phase.title} · ${duration(phase.end - phase.start, tr)}`} data-kind={phase.kind} data-slow={phase.usual ? "" : undefined}
        className="@container absolute top-1/2 h-[18px] -translate-y-1/2 overflow-hidden rounded-[4px] text-[11px] leading-[18px] font-semibold whitespace-nowrap text-[var(--bg)]"
        style={{ left: `min(${left}%, calc(100% - 3px))`, width: `max(3px, calc(${wide}% - 1px))`, ...paint(phase, load) }}>
        {named && phase.kind !== "wait" && <span className="block truncate px-1.5 @max-[4rem]:hidden">{phase.title}</span>}
      </span>;
    })}
  </span>;
}

export function TimelineChart({ rows, window, title, head, load = false, openLabel, onOpen, legend, tr }: {
  rows: Row[]; window: Window; title: string; head: ReactNode; load?: boolean; openLabel?: string; onOpen?: (id: string) => void;
  legend: Partial<Record<PhaseKind, string>>; tr: Tr;
}) {
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set());
  const at = (time: number) => 100 * (Math.min(window.to, Math.max(window.from, time)) - window.from) / (window.to - window.from);
  const dated = window.to - window.from > 24 * 3_600_000;
  const used = new Set(rows.flatMap(({ phases }) => phases.map(({ kind }) => kind)));
  const slow = rows.some(({ usual }) => usual);
  const toggle = (id: string) => setOpened((current) => {
    const next = new Set(current);
    if (!next.delete(id)) next.add(id);
    return next;
  });
  const line = (row: Row, nested = false) => {
    const open = opened.has(row.id);
    const folds = !nested && !!row.stages?.length;
    const opens = folds || !nested && !!onOpen;
    const body = <>
      <span className={cn("flex min-w-0 items-center gap-2", nested && "pl-9 @max-3xl:pl-5")}>
        {opens && <ChevronRight size={14} aria-hidden className={cn("shrink-0 text-[var(--fg-faint)] transition-transform motion-reduce:transition-none", open && "rotate-90")} />}
        {row.number && <span className="shrink-0 font-mono text-[11px] text-[var(--fg-muted)]">#{row.number}</span>}
        <span title={row.label} className={cn("min-w-0 truncate", nested ? "text-[var(--fg-dim)]" : "font-medium")}>{row.label}</span>
      </span>
      <Track phases={row.phases} at={at} tr={tr} load={load} named={folds} className={nested ? "h-8 @max-3xl:h-5" : "h-11 @max-3xl:h-6"} />
      <span title={row.note} className={cn("flex min-w-0 items-center gap-1.5 text-xs text-[var(--fg-muted)] @max-3xl:row-start-2", nested ? "@max-3xl:pl-5" : opens && "@max-3xl:pl-[22px]", !!row.usual && "text-[var(--warn)]")}>
        <StatusDot tone={row.usual ? "warn" : ROW_TONE[row.state]} /><span className="line-clamp-2 min-w-0 [word-break:keep-all]">{row.note}</span>
      </span>
    </>;
    const look = cn(GRID, "border-0 bg-transparent text-left text-[13px] text-[var(--fg)] @max-3xl:py-2", nested && "bg-[var(--bg-1)]");
    return <li key={row.id} data-row-id={row.id} className="min-w-0 border-t border-[var(--line-soft)]">
      {opens
        ? <button type="button" aria-expanded={folds ? open : undefined} onClick={() => folds ? toggle(row.id) : onOpen!(row.id)}
          className={cn(look, "hover:bg-[color-mix(in_oklch,var(--fg)_5%,transparent)]")}>{body}</button>
        : <div className={look}>{body}</div>}
      {folds && open && <>
        <ul className="m-0 list-none p-0">{row.stages!.map((stage) => line(stage, true))}</ul>
        {onOpen && <div className="border-t border-[var(--line-soft)] bg-[var(--bg-1)] px-4 py-2 @max-3xl:px-3">
          <Button variant="secondary" size="sm" onClick={() => onOpen(row.id)}>{openLabel}</Button>
        </div>}
      </>}
    </li>;
  };
  return <section aria-label={title} className="@container min-w-0 overflow-hidden rounded-[var(--r-lg)] border border-[var(--line)] bg-[var(--bg-2)]">
    <header className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1 px-4 py-2.5 text-[13px] @max-3xl:px-3">
      <h3 className="m-0 text-[14px] font-semibold">{title}</h3>{head}
    </header>
    {rows.length > 0 && <>
      <div aria-hidden className={cn(GRID, "border-t border-[var(--line-soft)] text-xs text-[var(--fg-muted)] tabular-nums")}>
        <span className="@max-3xl:hidden" />
        <span className="relative block h-7">
          {ticks(window).filter((time) => at(time) > 2 && at(time) < 98).map((time) => <span key={time} style={{ left: `${at(time)}%` }}
            className="absolute top-1.5 -translate-x-1/2 whitespace-nowrap @max-3xl:even:hidden">{clock(time, dated)}</span>)}
        </span>
      </div>
      <ul className="m-0 list-none p-0">{rows.map((row) => line(row))}</ul>
      <ul aria-label={tr("범례", "Legend")} className="m-0 flex list-none flex-wrap gap-x-4 gap-y-1 border-t border-[var(--line-soft)] px-4 py-2.5 text-xs text-[var(--fg-muted)] @max-3xl:px-3">
        {(Object.entries(legend) as [PhaseKind, string][]).filter(([kind]) => used.has(kind)).map(([kind, name]) => <li key={kind} className="flex items-center gap-1.5">
          <span aria-hidden className="h-2 w-3.5 rounded-[3px]" style={{ ...PAINT[kind], ...(load && LOAD[kind] && { height: LOAD[kind] / 2 }) }} />{name}
        </li>)}
        {slow && <li className="flex items-center gap-1.5"><span aria-hidden className="h-2 w-3.5 rounded-[3px] bg-[var(--warn)]" />{tr("보통의 5배를 넘김", "Over 5× the usual time")}</li>}
      </ul>
    </>}
  </section>;
}
