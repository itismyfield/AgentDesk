import { ArrowDownWideNarrow, ChevronRight, GitPullRequest } from "lucide-react";
import { useId, useMemo, useState } from "react";
import type { Project, ProjectItem } from "../../api/projects";
import { ItemProgress } from "./ProjectBoard";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import AgentPersona from "../AgentPersona";
import { Cap, KitCard, ROW_HOVER_CLASS, SELECTED_ROW_STYLE, StatusDot, cn, type DotTone } from "../common/KitPrimitives";
import ProjectOrder from "./ProjectOrder";
import { TASK_TOGGLE, TaskFilterBar, useTaskFilter } from "./TaskFilterBar";
import { TODO_STAGE, type Board } from "./projectQueries";
import { plainLine } from "../../lib/plainLine";
import { isFinished, itemNumber, needsAttention, waitingLine, type Tr } from "./projectView";

const PAGE = 30;

type Section = { id: "waiting" | "active" | "pending" | "todo" | "done" | "priority"; label: [string, string]; tone: DotTone };
const PRIORITY: Section[] = [{ id: "priority", label: ["미완료", "Unfinished"], tone: "neutral" }];
const RANK = { "0": 0, "0'": 1, "1": 2, "2": 3 };
const rank = ({ priority }: ProjectItem) => priority === null ? 4 : RANK[priority];
const SECTIONS: Section[] = [
  { id: "waiting", label: ["확인 필요", "Needs attention"], tone: "warn" },
  { id: "active", label: ["진행 중", "Running"], tone: "info" },
  { id: "pending", label: ["기다림", "Waiting"], tone: "neutral" },
  { id: "todo", label: ["시작 전", "To start"], tone: "neutral" },
  { id: "done", label: ["끝남", "Done"], tone: "ok" },
];

const sectionOf = (item: ProjectItem) => (isFinished(item) ? "done" : needsAttention(item) ? "waiting" : item.pending ? "pending"
  : item.board_stage === TODO_STAGE ? "todo" : "active");

export default function ProjectTaskList({ project, board, selectedId, controls, onOpen, onMoreFinished, today, language, tr }: {
  project: Project; board: Board; selectedId: string | null; controls?: string; onOpen: (id: string) => void; onMoreFinished: () => void; today: string; language: string; tr: Tr;
}) {
  const roster = useWorkspaceAgents();
  const agents = useMemo(() => new Map((roster ?? []).slice().reverse().map((agent) => [agent.id, agent] as const)), [roster]);
  const id = useId();
  const filter = useTaskFilter(board.items);
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [shown, setShown] = useState<Record<string, number>>({});
  const [byPriority, setByPriority] = useState(false);
  const grouped = useMemo(() => (byPriority ? PRIORITY : SECTIONS).flatMap((section) => {
    const items = filter.matching
      .filter((item) => byPriority ? !isFinished(item) : sectionOf(item) === section.id)
      .sort((a, b) => (byPriority && rank(a) - rank(b)) || b.updated_at.localeCompare(a.updated_at));
    return items.length ? [{ ...section, items }] : [];
  }), [byPriority, filter.matching]);
  const sections = grouped.map((section) => {
    const { items } = section;
    const more = section.id === "done" && !filter.filtered && Boolean(board.finishedCursor);
    const isOpen = open[section.id] ?? (section.id !== "done" || filter.filtered);
    const limit = shown[section.id] ?? PAGE;
    const visible = isOpen ? items.slice(0, limit) : [];
    return { ...section, isOpen, limit, visible, more, total: more ? Math.max(project.counts.done, items.length) : items.length };
  });

  return (
    <div data-testid="project-task-list" className="grid min-w-0 gap-3">
      <TaskFilterBar filter={filter} tr={tr}>
        <button type="button" aria-pressed={byPriority} title={tr("우선순위순", "By priority")} onClick={() => setByPriority((value) => !value)} className={cn(TASK_TOGGLE, "max-[899px]:w-11 max-[899px]:justify-center")}>
          <ArrowDownWideNarrow size={14} aria-hidden className="max-[899px]:size-4" /><span className="max-[899px]:sr-only">{tr("우선순위순", "By priority")}</span>
        </button>
      </TaskFilterBar>
      <ProjectOrder project={project} items={board.items} selectedId={selectedId} onOpen={onOpen} isKo={language === "ko"} tr={tr} />
      {sections.length === 0 && (
        <Cap className="block py-8 text-center">
          {filter.filtered ? tr("맞는 일감이 없어요.", "No item matches.")
            : byPriority ? tr("미완료 일감이 없어요.", "No unfinished items.") : tr("아직 일감이 없어요.", "No items yet.")}
        </Cap>
      )}
      {sections.map((section) => {
        const { isOpen, limit, visible } = section;
        const rest = section.total - visible.length;
        return (
          <section key={section.id} aria-label={tr(...section.label)} className="grid min-w-0 gap-1">
            <button
              type="button"
              data-task-section={section.id}
              aria-expanded={isOpen}
              aria-controls={`${id}-${section.id}`}
              onClick={() => setOpen((current) => ({ ...current, [section.id]: !isOpen }))}
              className="flex h-8 w-fit items-center gap-2 rounded-[var(--r-sm)] border-0 bg-transparent px-1 text-[13px] font-semibold text-[var(--fg)] pointer-coarse:h-11"
            >
              <ChevronRight size={14} aria-hidden className={cn("text-[var(--fg-faint)] transition-transform motion-reduce:transition-none", isOpen && "rotate-90")} />
              <StatusDot tone={section.tone} />
              {tr(...section.label)}
              <span className="font-medium text-[var(--fg-muted)] tabular-nums">{section.total}</span>
            </button>
            {isOpen ? (
              <KitCard id={`${id}-${section.id}`}>
                {visible.map((item) => {
                  const agent = item.agent && agents.get(item.agent.id);
                  const why = waitingLine(item, tr);
                  return (
                    <button
                      key={item.id}
                      type="button"
                      data-task-id={item.id}
                      aria-current={item.id === selectedId || undefined}
                      aria-controls={controls}
                      onClick={() => onOpen(item.id)}
                      style={item.id === selectedId ? SELECTED_ROW_STYLE : undefined}
                      className={cn("flex min-h-10 w-full min-w-0 items-center gap-3 border-0 border-t border-[var(--line-soft)] bg-transparent px-3 py-2 text-left first:border-t-0 max-[899px]:min-h-12 max-[899px]:flex-wrap max-[899px]:gap-x-2 max-[899px]:gap-y-1", ROW_HOVER_CLASS)}
                    >
                      <span className="w-14 shrink-0 truncate font-mono text-[11px] text-[var(--fg-muted)] max-[899px]:w-auto max-[899px]:max-w-32">{itemNumber(item)}</span>
                      {byPriority && <span className="w-10 shrink-0 text-xs font-semibold tabular-nums text-[var(--fg-dim)]">
                        {item.priority === null ? tr("미지정", "Unset") : tr(`${item.priority}순위`, `P${item.priority}`)}
                      </span>}
                      <span className="grid min-w-0 flex-1 max-[899px]:order-first max-[899px]:basis-full">
                        <span className={cn("truncate text-[13.5px] leading-5 max-[899px]:line-clamp-2 max-[899px]:whitespace-normal", isFinished(item) ? "text-[var(--fg-muted)]" : "text-[var(--fg)]")}>{plainLine(item.title)}</span>
                        {why ? <Cap className={item.pending?.reason === "repo_unmapped" || item.pending?.reason === "user_reply" ? "[overflow-wrap:anywhere]" : "truncate"} title={why}>{why}</Cap> : null}
                      </span>
                      <ItemProgress item={item} today={today} tr={tr} isKo={language === "ko"} />
                      <span className="flex shrink-0 items-center justify-end gap-2 text-[11px] text-[var(--fg-muted)] max-[899px]:ml-auto max-[899px]:w-auto">
                        {item.pull_request ? <GitPullRequest size={13} role="img" aria-label={tr("PR 있음", "Has a pull request")} /> : null}
                        {agent ? <span title={localeName(language, agent)}><AgentPersona agent={agent} size={20} /></span> : null}
                      </span>
                    </button>
                  );
                })}
                {rest > 0 ? (
                  <div className="border-t border-[var(--line-soft)] p-1.5">
                    <Button
                      variant="ghost"
                      size="sm"
                      onClick={() => {
                        setShown((current) => ({ ...current, [section.id]: limit + PAGE }));
                        if (section.more && limit + PAGE > section.items.length) onMoreFinished();
                      }}
                    >
                      {tr(`${Math.min(PAGE, rest)}개 더 보기`, `Show ${Math.min(PAGE, rest)} more`)}
                    </Button>
                  </div>
                ) : null}
              </KitCard>
            ) : null}
          </section>
        );
      })}
    </div>
  );
}
