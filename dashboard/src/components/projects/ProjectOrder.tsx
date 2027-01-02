import { useEffect, useRef, useState, type RefObject } from "react";
import type { Project, ProjectItem } from "../../api/projects";
import { formatDurationSeconds } from "../../lib/formatDuration";
import { plainLine } from "../../lib/plainLine";
import { useNow } from "../../lib/useNow";
import { Cap, KitCard, StatusDot, cn } from "../common/KitPrimitives";
import { itemState, personWait, taskName, waitingLine, type Tr } from "./projectView";
import type { Board } from "./projectQueries";
import { taskOrder, type OrderedTask } from "./taskOrder";

type Order = ReturnType<typeof taskOrder>;
type Shared = { selectedId: string | null; controls?: string; onOpen: (id: string) => void; tr: Tr };

export default function ProjectOrder({ project, board, language, ...shared }: Shared & { project: Project; board: Board; language: string }) {
  const { tr } = shared;
  if (!project.controls) return <Cap className="block py-8 text-center">{tr("일감 순서를 확인할 수 없어요.", "The item order is unavailable.")}</Cap>;
  const order = taskOrder(project.controls.tasks);
  const first = order.columns[0]?.[0];
  if (!first) return <Cap className="block py-8 text-center">{tr("이어진 일감이 없어요. 남은 일감은 서로 기다리지 않아요.", "No linked items. None of the remaining items wait for each other.")}</Cap>;
  const { task, behind } = first;
  return (
    <section aria-label={tr("일감 순서", "Item order")} className="grid min-w-0 gap-2 text-[13px]">
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
        <span className="min-w-0 text-[var(--warn)] [overflow-wrap:anywhere]">
          {tr(`${taskName(task)} 뒤에 ${behind.size}개가 기다려요`, `${behind.size} waiting behind ${taskName(task)}`)}
        </span>
        <Cap className="min-[900px]:ml-auto">
          {tr(`이어진 일감 ${order.linked.size}개 · 따로 가는 일감 ${order.alone}개`, `${order.linked.size} linked · ${order.alone} independent`)}
        </Cap>
      </div>
      <OrderColumns order={order} first={task.id} items={board.items} isKo={language === "ko"} {...shared} />
    </section>
  );
}

function OrderColumns({ order, first, items, selectedId, controls, onOpen, isKo, tr }: Shared & { order: Order; first: string; items: ProjectItem[]; isKo: boolean }) {
  const box = useRef<HTMLDivElement>(null);
  const [pointed, point] = useState<string | null>(null);
  const focus = order.linked.get(pointed ?? selectedId ?? "");
  const near = focus && new Set([focus.task.id, ...focus.ahead, ...focus.behind]);
  const lead = order.linked.get(first)!;
  const lit = near ?? new Set([first, ...lead.behind]);
  const lines = order.links.filter(([from, to]) => lit.has(from) && lit.has(to));
  const last = order.columns.length - 1;
  const heading = (index: number) => index === 0 ? tr("먼저", "First") : index === last && last > 1 ? tr("마지막", "Last")
    : index === 1 ? tr("그다음", "Next") : tr(`${index + 1}번째`, `Step ${index + 1}`);
  const now = useNow(60_000);
  const since = new Map(items.map((item) => [item.id, now - Date.parse(item.stage_entered_at)]));
  return (
    <KitCard className="overflow-x-auto p-3">
      <div ref={box} className="relative grid min-w-0 auto-cols-[minmax(13rem,1fr)] grid-flow-col gap-x-12 max-[899px]:grid-flow-row max-[899px]:auto-cols-auto max-[899px]:gap-y-4">
        <Links box={box} lines={JSON.stringify(lines)} />
        {order.columns.map((column, index) => (
          <div key={index} className="grid min-w-0 content-start gap-2">
            <h3 className="m-0 flex items-baseline gap-2 text-[13px] font-semibold">
              {heading(index)}<span className="font-medium text-[var(--fg-muted)] tabular-nums">{column.length}</span>
            </h3>
            {column.map((ordered) => {
              const { id } = ordered.task;
              return (
                <button
                  key={id}
                  type="button"
                  data-task-id={id}
                  data-near={near ? near.has(id) : undefined}
                  aria-current={id === selectedId || undefined}
                  aria-controls={controls}
                  onClick={() => onOpen(id)}
                  onPointerEnter={({ pointerType }) => { if (pointerType !== "touch") point(id); }}
                  onPointerLeave={() => point(null)}
                  onFocus={() => point(id)}
                  onBlur={() => point(null)}
                  className={cn(
                    "relative grid min-h-11 w-full min-w-0 gap-1 rounded-[var(--r-sm)] border border-[var(--line)] bg-[var(--bg-2)] px-2.5 py-2 text-left text-[var(--fg)] transition-opacity motion-reduce:transition-none",
                    near?.has(id) && "border-[var(--accent)]",
                    near && !near.has(id) && "opacity-40",
                    focus?.task.id === id && "bg-[var(--accent-soft)]",
                  )}
                >
                  <OrderCard ordered={ordered} since={since.get(id)} isKo={isKo} tr={tr} />
                </button>
              );
            })}
          </div>
        ))}
      </div>
    </KitCard>
  );
}

function OrderCard({ ordered: { task, needs, behind }, since = 0, isKo, tr }: { ordered: OrderedTask; since?: number; isKo: boolean; tr: Tr }) {
  const person = personWait(task);
  const ahead = needs.map(taskName).join(", ");
  const why = !person && ahead ? tr(`${ahead} 기다림`, `Waiting for ${ahead}`) : waitingLine(task, tr) ?? itemState(task, tr).text;
  const minutes = task.status === "running" ? Math.floor(since / 60_000) : 0;
  return <>
    <span className="flex min-w-0 items-baseline gap-2">
      {task.number && <span className="shrink-0 font-mono text-[11px] text-[var(--fg-muted)]">#{task.number}</span>}
      <span className="min-w-0 font-medium [overflow-wrap:anywhere] [word-break:keep-all]">{orderTitle(task)}</span>
    </span>
    <span className="flex min-w-0 items-baseline gap-1.5 text-xs text-[var(--fg-muted)]">
      <StatusDot tone={person ? "warn" : task.status === "failed" ? "err" : task.status === "running" ? "info" : "neutral"} />
      <span className="min-w-0 [overflow-wrap:anywhere] [word-break:keep-all]">{why}{minutes > 0 && ` · ${formatDurationSeconds(minutes * 60, isKo)}`}</span>
      {behind.size > 0 && <span className="ml-auto shrink-0 font-semibold text-[var(--warn)]">{tr(`${behind.size}개가 기다림`, `${behind.size} waiting`)}</span>}
    </span>
  </>;
}

const orderTitle = ({ title, number }: OrderedTask["task"]) => plainLine(title).replace(new RegExp(`\\s*\\(이슈 #?${number}\\)$`), "");

function Links({ box, lines }: { box: RefObject<HTMLDivElement | null>; lines: string }) {
  const [paths, setPaths] = useState<string[]>([]);
  useEffect(() => {
    const root = box.current;
    if (!root) return;
    const card = (id: string) => root.querySelector<HTMLElement>(`[data-task-id="${CSS.escape(id)}"]`)!;
    const draw = () => setPaths((JSON.parse(lines) as [string, string][]).map(([from, to]) => {
      const a = card(from), b = card(to);
      const x1 = a.offsetLeft + a.offsetWidth, y1 = a.offsetTop + a.offsetHeight / 2, x2 = b.offsetLeft, y2 = b.offsetTop + b.offsetHeight / 2;
      return `M${x1} ${y1}C${x1 + 28} ${y1} ${x2 - 28} ${y2} ${x2} ${y2}`;
    }));
    draw();
    const watch = new ResizeObserver(draw);
    watch.observe(root);
    return () => watch.disconnect();
  }, [box, lines]);
  return <svg aria-hidden className="pointer-events-none absolute inset-0 size-full max-[899px]:hidden">
    {paths.map((d, index) => <path key={index} data-order-link d={d} fill="none" stroke="var(--accent)" strokeWidth="1.75" />)}
  </svg>;
}
