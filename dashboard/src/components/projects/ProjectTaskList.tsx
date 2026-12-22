import { ChevronRight, GitPullRequest } from "lucide-react";
import { useId, useMemo, useState } from "react";
import { formatRelativeTime } from "../../app/shellFormatting";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import AgentPersona from "../AgentPersona";
import { findAgent, type TaskView } from "../campaigns/campaignOverviewModel";
import { LABELS, LiveChip, type Tr } from "../campaigns/campaignPresentation";
import { Cap, Chip, KitCard, ROW_HOVER_CLASS, SELECTED_ROW_STYLE, StatusDot, cn, type DotTone } from "../common/KitPrimitives";
import { TaskFilterBar, needsAttention, useTaskFilter } from "./TaskFilterBar";
import { DEFAULT_PROCEDURE, stageOf } from "./procedure";

const PAGE = 30;
const time = (task: TaskView) => Date.parse(task.updatedAt ?? "") || 0;

interface Section {
  id: string;
  label: [string, string];
  tone: DotTone;
  open: boolean;
  tasks: TaskView[];
}

export function taskSections(tasks: readonly TaskView[]): Section[] {
  const attention = tasks.filter(needsAttention);
  const rest = tasks.filter((task) => !needsAttention(task));
  const by = (status: TaskView["status"]) => rest.filter((task) => task.status === status);
  const sections: Section[] = [
    { id: "attention", label: ["확인 필요", "Needs attention"], tone: "warn", open: true, tasks: attention },
    { id: "running", label: LABELS.running, tone: "info", open: true, tasks: by("running") },
    { id: "pending", label: LABELS.pending, tone: "neutral", open: true, tasks: by("pending") },
    { id: "completed", label: LABELS.completed, tone: "ok", open: false, tasks: by("completed") },
    { id: "skipped", label: LABELS.skipped, tone: "neutral", open: false, tasks: by("skipped") },
  ];
  return sections.flatMap((section) => section.tasks.length ? [{ ...section, tasks: [...section.tasks].sort((a, b) => time(b) - time(a)) }] : []);
}

function attentionLabel(task: TaskView, tr: Tr): string {
  return task.gate ? tr("승인 대기", "Awaiting approval") : task.status === "failed" ? tr("실패", "Failed") : tr("막힘", "Blocked");
}

/** 현황: one list grouped by what each task needs now. */
export default function ProjectTaskList({ tasks, selectedId, controls, onOpen, language, tr }: {
  tasks: TaskView[]; selectedId: string | null; controls?: string; onOpen: (id: string) => void; language: string; tr: Tr;
}) {
  const roster = useWorkspaceAgents();
  const id = useId();
  const ko = language === "ko";
  const filter = useTaskFilter(tasks);
  const sections = useMemo(() => taskSections(filter.matching), [filter.matching]);
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [shown, setShown] = useState<Record<string, number>>({});
  const stageLabel = (task: TaskView) => {
    const stage = DEFAULT_PROCEDURE.find((entry) => entry.id === stageOf(task));
    return stage && !stage.final && stage.id !== "waiting" ? tr(...stage.label) : null;
  };

  return (
    <div data-testid="project-task-list" className="grid min-w-0 gap-3">
      <TaskFilterBar filter={filter} tr={tr} />
      {sections.length === 0 ? <Cap className="block py-8 text-center">{filter.filtered ? tr("맞는 작업이 없어요.", "No task matches.") : tr("아직 작업이 없어요.", "No tasks yet.")}</Cap> : null}
      {sections.map((section) => {
        const isOpen = open[section.id] ?? (section.open || filter.filtered);
        const visible = isOpen ? section.tasks.slice(0, shown[section.id] ?? PAGE) : [];
        const rest = section.tasks.length - visible.length;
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
              <span className="font-medium text-[var(--fg-muted)] tabular-nums">{section.tasks.length}</span>
            </button>
            {isOpen ? (
              <KitCard id={`${id}-${section.id}`}>
                {visible.map((task) => {
                  const agent = findAgent(roster, task.agent);
                  const stage = stageLabel(task);
                  return (
                    <button
                      key={task.id}
                      type="button"
                      data-task-id={task.id}
                      aria-current={task.id === selectedId || undefined}
                      aria-controls={controls}
                      onClick={() => onOpen(task.id)}
                      style={task.id === selectedId ? SELECTED_ROW_STYLE : undefined}
                      className={cn("flex min-h-10 w-full min-w-0 items-center gap-3 border-0 border-t border-[var(--line-soft)] bg-transparent px-3 py-2 text-left first:border-t-0 max-[899px]:min-h-12 max-[899px]:flex-wrap max-[899px]:gap-x-2 max-[899px]:gap-y-1", ROW_HOVER_CLASS)}
                    >
                      <span className="w-14 shrink-0 truncate font-mono text-[11px] text-[var(--fg-muted)] max-[899px]:w-auto">{task.number ?? ""}</span>
                      <span className="grid min-w-0 flex-1 max-[899px]:basis-full max-[899px]:order-first">
                        <span className={cn("truncate text-[13.5px] leading-5 max-[899px]:line-clamp-2 max-[899px]:whitespace-normal", section.open ? "text-[var(--fg)]" : "text-[var(--fg-muted)]")}>{task.title}</span>
                        {task.blocker && section.open ? <Cap className="truncate" title={task.blocker}>{task.blocker}</Cap> : null}
                      </span>
                      {section.id === "attention" ? <Chip tone={task.status === "failed" ? "err" : "warn"}>{attentionLabel(task, tr)}</Chip> : null}
                      {task.hold ? <Chip title={task.hold}>{tr("병합 뒤 할 일", "Post-merge work")}</Chip> : null}
                      <LiveChip live={task.live} tr={tr} />
                      {stage ? <Cap className="shrink-0">{stage}</Cap> : null}
                      <span className="flex w-24 shrink-0 items-center justify-end gap-2 text-[11px] text-[var(--fg-muted)] max-[899px]:ml-auto max-[899px]:w-auto">
                        {task.prUrl ? <GitPullRequest size={13} role="img" aria-label={tr("PR 있음", "Has a pull request")} /> : null}
                        {task.updatedAt ? <span className="truncate tabular-nums">{formatRelativeTime(Date.parse(task.updatedAt), ko)}</span> : null}
                        {agent ? <span title={localeName(language, agent)}><AgentPersona agent={agent} size={20} /></span> : null}
                      </span>
                    </button>
                  );
                })}
                {rest > 0 ? (
                  <div className="border-t border-[var(--line-soft)] p-1.5">
                    <Button variant="ghost" size="sm" onClick={() => setShown((current) => ({ ...current, [section.id]: visible.length + PAGE }))}>{tr(`${Math.min(PAGE, rest)}개 더 보기`, `Show ${Math.min(PAGE, rest)} more`)}</Button>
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
