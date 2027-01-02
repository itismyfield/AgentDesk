import { ChevronDown, GitPullRequest } from "lucide-react";
import { useId, useMemo, useState } from "react";
import type { Project, ProjectItem } from "../../api/projects";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { formatDurationSeconds } from "../../lib/formatDuration";
import { seoulDate, seoulTime } from "../../lib/seoulTime";
import { useNow } from "../../lib/useNow";
import { plainLine } from "../../lib/plainLine";
import type { Agent } from "../../types";
import AgentPersona from "../AgentPersona";
import { Cap, Chip, RowButton, cn } from "../common/KitPrimitives";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { BoardMotion } from "./BoardMotion";
import { TaskFilterBar, useTaskFilter } from "./TaskFilterBar";
import { DONE_STAGE, type Board } from "./projectQueries";
import { isFinished, itemNumber, itemState, needsAttention, newestStageFirst, stageName, waitingLine, type BoardStage, type Tr } from "./projectView";

const PAGE = 20;
const KIND_COLOR: Record<string, string> = { todo: "var(--fg-faint)", active: "var(--info)", done: "var(--ok)" };

interface Column extends BoardStage {
  items: ProjectItem[];
  total: number;
  sharedKey?: string;
  collapsed?: boolean;
}

export function ItemProgress({ item, today, tr, isKo }: { item: ProjectItem; today: string; tr: Tr; isKo: boolean }) {
  const state = itemState(item, tr);
  const finished = ["done", "cancelled", "failed"].includes(item.status);
  const now = useNow(60_000, !finished);
  const at = item.stage_entered_at;
  const date = seoulDate(at);
  const time = (date === today ? "" : date.slice(5).replace("-", "/") + " ") + seoulTime(at);
  let timeLabel: string;
  if (finished) {
    timeLabel = tr(`${time}에 ${state.text}`, `${state.text} at ${time}`);
  } else {
    const seconds = Math.max(0, Math.floor((now - Date.parse(at)) / 1000));
    const elapsed = seconds < 60 ? tr("1분 미만", "<1m") : formatDurationSeconds(seconds - seconds % 60, isKo);
    timeLabel = tr(`${time}부터 · ${elapsed}`, `Since ${time} · ${elapsed}`);
  }
  return (
    <span className="inline-flex min-w-0 flex-col items-start gap-0.5">
      <Chip data-status-chip tone={state.tone} dot={state.tone !== "err"} className="h-auto min-h-5 whitespace-normal leading-4 [word-break:keep-all]">{state.text}</Chip>
      <time dateTime={at} className="text-xs leading-4 whitespace-nowrap text-[var(--fg-muted)] tabular-nums">
        {timeLabel}
      </time>
    </span>
  );
}

function BoardCard({ item, selected, controls, onOpen, roster, today, language, tr, stage }: {
  item: ProjectItem; selected: boolean; stage?: string; controls?: string; onOpen: (id: string) => void; roster: ReadonlyMap<string, Agent>; today: string; language: string; tr: Tr;
}) {
  const agent = item.agent && roster.get(item.agent.id);
  const number = itemNumber(item);
  const why = waitingLine(item, tr);
  const done = isFinished(item);
  return (
    <button
      type="button"
      data-board-card={item.id}
      data-task-id={item.id}
      aria-current={selected || undefined}
      aria-controls={controls}
      onClick={() => onOpen(item.id)}
      className={cn(
        "m-0 flex w-full min-w-0 shrink-0 cursor-pointer flex-col gap-2 rounded-[var(--r-md)] border border-[var(--line-soft)] bg-[var(--bg-2)] px-3 py-2.5 text-left font-inherit text-inherit shadow-[var(--shadow-sm)] transition-colors hover:border-[var(--line)]",
        selected && "border-[var(--accent)] hover:border-[var(--accent)]",
      )}
    >
      {stage && <Cap>{stage}</Cap>}
      {number ? <span className="max-w-full truncate font-mono text-[11px] leading-4 text-[var(--fg-muted)]">{number}</span> : null}
      <span className={cn("line-clamp-3 text-[13.5px] leading-[19px] [overflow-wrap:anywhere] [word-break:keep-all]", done ? "text-[var(--fg-muted)]" : "text-[var(--fg)]")}>{plainLine(item.title)}</span>
      {why ? <span title={why} className={cn("text-xs leading-4 text-[var(--fg-muted)] [overflow-wrap:anywhere]", item.pending?.reason !== "repo_unmapped" && item.pending?.reason !== "user_reply" && "line-clamp-2")}>{why}</span> : null}
      <span className="flex w-full min-w-0 flex-wrap items-center gap-2">
        <ItemProgress item={item} today={today} tr={tr} isKo={language === "ko"} />
        <span className="ml-auto flex shrink-0 items-center gap-1.5 text-[var(--fg-faint)]">
          {item.pull_request ? <GitPullRequest size={13} role="img" aria-label={tr("PR 있음", "Has a pull request")} /> : null}
          {agent ? <span title={localeName(language, agent)}><AgentPersona agent={agent} size={20} /></span> : null}
        </span>
      </span>
    </button>
  );
}

function StageMark({ stage }: { stage: BoardStage }) {
  return <span aria-hidden className="size-2 shrink-0 rounded-full" style={{ background: KIND_COLOR[stage.kind] ?? "var(--fg-faint)" }} />;
}

function columnsOf(project: Project, board: Board, items: ProjectItem[], filtered: boolean, tr: Tr): Column[] {
  const stages = [...project.board ?? []];
  for (const { board_stage: id } of items) {
    if (!stages.some((stage) => stage.id === id)) stages.push({ id, name: id, kind: "active" });
  }
  const finished = project.stage_counts.find((entry) => entry.board_stage === DONE_STAGE)?.count ?? 0;
  return stages.map((stage) => {
    const own = items.filter((item) => item.board_stage === stage.id).sort(newestStageFirst);
    const total = stage.id === DONE_STAGE && board.finishedCursor && !filtered ? Math.max(finished, own.length) : own.length;
    return { ...stage, name: stageName(project.board, stage.id, tr), items: own, total };
  });
}

function groupedColumns(columns: Column[], collapsed: Record<string, boolean>, phone: boolean, everyStage: boolean): Column[] {
  const result: Column[] = [];
  for (let i = 0; i < columns.length;) {
    const first = columns[i++];
    const run = [first];
    while (first.shared && columns[i]?.shared === first.shared) run.push(columns[i++]);
    const visible = run.filter(column => everyStage || column.total > 0);
    if (phone || !first.shared || run.length < 2) {
      result.push(...visible);
      continue;
    }
    const key = "$shared:" + first.id;
    if (collapsed[key] && visible.length) {
      result.push({ ...first, id: key, name: first.shared, sharedKey: key, collapsed: true,
        total: run.reduce((sum, column) => sum + column.total, 0),
        items: run.flatMap(column => column.items).sort(newestStageFirst),
      });
    } else {
      result.push(...visible.map(column => ({ ...column, sharedKey: key })));
    }
  }
  return result;
}

export default function ProjectBoard({ project, board, selectedId, controls, onOpen, onMoreFinished, today, language, tr }: {
  project: Project; board: Board; selectedId: string | null; controls?: string; onOpen: (id: string) => void; onMoreFinished: () => void; today: string; language: string; tr: Tr;
}) {
  const phone = useIsMobile();
  const roster = useWorkspaceAgents();
  const agents = useMemo(() => new Map((roster ?? []).slice().reverse().map((agent) => [agent.id, agent] as const)), [roster]);
  const id = useId();
  const filter = useTaskFilter(board.items);
  const [shown, setShown] = useState<Record<string, number>>({});
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [everyStage, setEveryStage] = useState(false);
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});

  const columns = useMemo(() => columnsOf(project, board, filter.matching, filter.filtered, tr), [project, board, filter.matching, filter.filtered, tr]);
  const visibleColumns = useMemo(() => groupedColumns(columns, collapsed, phone, everyStage), [columns, collapsed, phone, everyStage]);
  const placement = useMemo(() => new Map(visibleColumns.flatMap((column) => column.items.map((item) => [item.id, column.id] as const))), [visibleColumns]);
  const empty = columns.filter((column) => column.total === 0).length;
  const limit = (column: Column) => shown[column.id] ?? PAGE;
  const more = (column: Column) => {
    setShown((current) => ({ ...current, [column.id]: limit(column) + PAGE }));
    if (column.id === DONE_STAGE && limit(column) + PAGE > column.items.length && board.finishedCursor) onMoreFinished();
  };
  const isOpen = (column: Column) => open[column.id] ?? (column.kind !== "done" && column.items.some((item) => column.kind === "active" || needsAttention(item)) || (filter.filtered && column.items.length > 0));

  const body = (column: Column) => {
    const visible = column.items.slice(0, limit(column));
    const rest = column.total - visible.length;
    return (
      <>
        {visible.map((item) => (
          <BoardCard key={item.id} item={item} stage={column.collapsed ? stageName(project.board, item.board_stage, tr) : undefined} selected={item.id === selectedId} controls={controls} onOpen={onOpen} roster={agents} today={today} language={language} tr={tr} />
        ))}
        {column.total === 0 ? <Cap className="block px-1 py-2">{tr("일감이 없어요", "No items")}</Cap> : null}
        {rest > 0 ? (
          <Button variant="ghost" size="sm" onClick={() => more(column)}>{tr(`${Math.min(PAGE, rest)}개 더 보기`, `Show ${Math.min(PAGE, rest)} more`)}</Button>
        ) : null}
      </>
    );
  };

  const emptyStages = empty ? (
    <Button variant="ghost" size="sm" className="w-fit" aria-expanded={everyStage} onClick={() => setEveryStage(!everyStage)}>
      {everyStage ? tr("빈 단계 숨기기", "Hide empty stages") : tr(`빈 단계 ${empty}개 보기`, `Show ${empty} empty stages`)}
    </Button>
  ) : null;

  return (
    <div data-testid="project-board" className="grid min-w-0 gap-3">
      <TaskFilterBar filter={filter} tr={tr}>{phone ? null : emptyStages}</TaskFilterBar>
      {empty === columns.length ? <Cap className="block py-8 text-center">{filter.filtered ? tr("맞는 일감이 없어요.", "No item matches.") : tr("아직 일감이 없어요.", "No items yet.")}</Cap> : null}
      <BoardMotion
        placement={placement}
        viewKey={JSON.stringify([phone, filter.key, shown, open, everyStage, collapsed])}
        className={phone ? "grid min-w-0 gap-1.5" : "-mx-6 flex min-w-0 items-start gap-3 overflow-x-auto px-6 pb-2"}
      >
        {visibleColumns.map((column) => {
          const count = <span className="text-xs font-medium text-[var(--fg-muted)] tabular-nums">{column.total}</span>;
          if (phone) {
            return (
              <section key={column.id} data-board-column={column.id} aria-label={column.name} className="min-w-0 overflow-hidden rounded-[var(--r-lg)] bg-[var(--bg-1)]">
                <RowButton aria-expanded={isOpen(column)} aria-controls={`${id}-${column.id}`} onClick={() => setOpen((current) => ({ ...current, [column.id]: !isOpen(column) }))} className="gap-2 py-2.5 text-[13.5px] font-semibold">
                  <StageMark stage={column} />
                  <span className="min-w-0 truncate">{column.name}</span>
                  {count}
                  {column.shared && <Cap className="truncate">{column.shared}</Cap>}
                  <ChevronDown aria-hidden size={16} className={cn("ml-auto shrink-0 text-[var(--fg-faint)] transition-transform motion-reduce:transition-none", !isOpen(column) && "-rotate-90")} />
                </RowButton>
                {isOpen(column) ? <div id={`${id}-${column.id}`} className="grid min-w-0 gap-1.5 px-2 pb-2">{body(column)}</div> : null}
              </section>
            );
          }
          return (
            <section key={column.id} data-board-column={column.id} aria-label={column.name} className="flex max-h-[calc(100dvh-15rem)] min-h-28 w-[272px] shrink-0 flex-col rounded-[var(--r-lg)] bg-[var(--bg-1)]">
              {column.shared && (column.sharedKey ? <button type="button"
                className="mx-3 mt-2 flex min-w-0 items-center gap-1 text-left text-xs text-[var(--fg-muted)]"
                aria-expanded={!column.collapsed} aria-label={column.collapsed ? tr(`${column.shared} 펼치기`, `Expand ${column.shared}`) : tr(`${column.shared} 접기`, `Collapse ${column.shared}`)}
                onClick={() => setCollapsed(current => ({ ...current, [column.sharedKey!]: !column.collapsed }))}>
                <ChevronDown size={14} className={column.collapsed ? "-rotate-90" : ""} /><span className="truncate">{column.shared}</span>
              </button> : <Cap className="mx-3 mt-2 truncate">{column.shared}</Cap>)}
              <h3 className="m-0 flex shrink-0 items-center gap-2 px-3 pt-2.5 pb-1.5 text-[13px] leading-5 font-semibold text-[var(--fg)]">
                <StageMark stage={column} /><span className="min-w-0 truncate">{column.name}</span>{count}
              </h3>
              <div className="flex min-h-0 flex-1 flex-col gap-1.5 overflow-y-auto px-2 pt-1 pb-2 [scrollbar-width:none]">{body(column)}</div>
            </section>
          );
        })}
      </BoardMotion>
      {phone ? emptyStages : null}
    </div>
  );
}
