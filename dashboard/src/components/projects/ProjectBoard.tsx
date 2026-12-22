import { ChevronDown, GitPullRequest, Search } from "lucide-react";
import { useId, useMemo, useState } from "react";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { Select } from "../../kit/free/select-clean";
import { TextField } from "../../kit/free/text-field-clean";
import type { Agent } from "../../types";
import AgentPersona from "../AgentPersona";
import type { TaskView } from "../campaigns/CampaignOverview";
import { findAgent, findTasks } from "../campaigns/campaignOverviewModel";
import { LiveChip, type Tr } from "../campaigns/campaignPresentation";
import { Cap, Chip, RowButton, StatusDot, cn, type DotTone } from "../common/KitPrimitives";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { BoardMotion } from "./BoardMotion";
import { boardStages, type BoardStage, type ProcedureStage } from "./procedure";

const PAGE = 20;
const UNGROUPED = "__ungrouped__";

const STAGE_COLOR: Record<string, string> = {
  waiting: "var(--fg-faint)", unrecorded: "var(--fg-faint)", plan: "var(--info)", build: "var(--warn)",
  review: "var(--stage-review)", repair: "var(--stage-repair)", merge: "var(--info)", done: "var(--ok)",
};

function taskState(task: TaskView, tr: Tr): { tone: DotTone; text: string } | null {
  if (task.gate) return { tone: "warn", text: tr("승인 대기", "Awaiting approval") };
  if (task.status === "failed") return { tone: "err", text: tr("실패", "Failed") };
  if (task.attention) return { tone: "warn", text: tr("막힘", "Blocked") };
  if (task.status === "skipped") return { tone: "neutral", text: tr("건너뜀", "Skipped") };
  if (task.status === "running") return { tone: "info", text: tr("진행 중", "Running") };
  return null;
}

function BoardCard({ task, selected, controls, onOpen, roster, language, tr }: {
  task: TaskView; selected: boolean; controls?: string; onOpen: (id: string) => void; roster: Agent[] | null; language?: string; tr: Tr;
}) {
  const agent = findAgent(roster, task.agent);
  const state = taskState(task, tr);
  const done = task.status === "completed" || task.status === "skipped";
  return (
    <button
      type="button"
      data-board-card={task.id}
      data-task-id={task.id}
      aria-current={selected || undefined}
      aria-controls={controls}
      onClick={() => onOpen(task.id)}
      className={cn(
        "m-0 flex w-full min-w-0 shrink-0 cursor-pointer flex-col gap-2 rounded-[var(--r-md)] border border-[var(--line-soft)] bg-[var(--bg-2)] px-3 py-2.5 text-left font-inherit text-inherit shadow-[var(--shadow-sm)] transition-colors hover:border-[var(--line)]",
        selected && "border-[var(--accent)] hover:border-[var(--accent)]",
      )}
    >
      {task.number ? <span className="font-mono text-[11px] leading-4 text-[var(--fg-muted)]">{task.number}</span> : null}
      <span className={cn("line-clamp-3 text-[13.5px] leading-[19px] [overflow-wrap:anywhere] [word-break:keep-all]", done ? "text-[var(--fg-muted)]" : "text-[var(--fg)]")}>{task.title}</span>
      {task.blocker && !done ? (
        <span className="line-clamp-2 text-xs leading-4 text-[var(--fg-muted)] [overflow-wrap:anywhere]">{task.blocker}</span>
      ) : null}
      {state || task.live || task.prUrl || agent ? (
        <span className="flex min-w-0 items-center gap-2">
          {state ? <Chip data-status-chip tone={state.tone} dot={state.tone !== "err"}>{state.text}</Chip> : null}
          <LiveChip live={task.live} tr={tr} />
          <span className="ml-auto flex shrink-0 items-center gap-1.5 text-[var(--fg-faint)]">
            {task.prUrl ? <GitPullRequest size={13} role="img" aria-label={tr("PR 있음", "Has a pull request")} /> : null}
            {agent ? <span title={localeName(language ?? "ko", agent)}><AgentPersona agent={agent} size={20} /></span> : null}
          </span>
        </span>
      ) : null}
    </button>
  );
}

function StageMark({ stage }: { stage: ProcedureStage }) {
  return <span aria-hidden className="size-2 shrink-0 rounded-full" style={{ background: STAGE_COLOR[stage.id] ?? "var(--fg-faint)" }} />;
}

/** Kanban whose columns are the project's procedure stages. A task that changes stage slides to its new column. */
export default function ProjectBoard({ tasks, procedure, selectedId, controls, onOpen, language, tr }: {
  tasks: TaskView[]; procedure?: readonly ProcedureStage[]; selectedId: string | null; controls?: string; onOpen: (id: string) => void; language?: string; tr: Tr;
}) {
  const phone = useIsMobile();
  const roster = useWorkspaceAgents();
  const id = useId();
  const [query, setQuery] = useState("");
  const [group, setGroup] = useState("all");
  const [attention, setAttention] = useState(false);
  const [shown, setShown] = useState<Record<string, number>>({});
  const [open, setOpen] = useState<Record<string, boolean>>({});

  const groups = useMemo(() => [...new Set(tasks.flatMap((task) => task.group?.trim() || []))].sort((a, b) => a.localeCompare(b)), [tasks]);
  const matching = useMemo(() => {
    const found = query.trim() ? findTasks(tasks, query) : tasks;
    return found.filter((task) =>
      (group === "all" || (task.group?.trim() || UNGROUPED) === group) && (!attention || Boolean(task.attention || task.gate || task.status === "failed")));
  }, [tasks, query, group, attention]);
  const stages = useMemo(() => boardStages(matching, procedure), [matching, procedure]);
  const placement = useMemo(() => new Map(stages.flatMap((stage) => stage.tasks.map((task) => [task.id, stage.id] as const))), [stages]);
  const filtered = Boolean(query.trim() || group !== "all" || attention);
  const waiting = tasks.filter((task) => task.attention || task.gate || task.status === "failed").length;

  const limit = (stage: BoardStage) => shown[stage.id] ?? (stage.final && !filtered ? 0 : PAGE);
  const more = (stage: BoardStage) => setShown((current) => ({ ...current, [stage.id]: limit(stage) + PAGE }));
  const urgent = (stage: BoardStage) => !stage.final && stage.tasks.some((task) => task.status === "running" || task.attention || task.gate);
  const isOpen = (stage: BoardStage) => open[stage.id] ?? (urgent(stage) || (filtered && stage.tasks.length > 0));

  const body = (stage: BoardStage) => {
    const visible = stage.tasks.slice(0, limit(stage));
    const rest = stage.tasks.length - visible.length;
    return (
      <>
        {visible.map((task) => (
          <BoardCard key={task.id} task={task} selected={task.id === selectedId} controls={controls} onOpen={onOpen} roster={roster} language={language} tr={tr} />
        ))}
        {stage.tasks.length === 0 ? <Cap className="block px-1 py-2">{tr("작업이 없어요", "No tasks")}</Cap> : null}
        {rest > 0 ? (
          <Button variant="ghost" size="sm" onClick={() => more(stage)}>
            {visible.length ? tr(`${Math.min(PAGE, rest)}개 더 보기`, `Show ${Math.min(PAGE, rest)} more`) : tr(`최근 ${Math.min(PAGE, rest)}개 보기`, `Show latest ${Math.min(PAGE, rest)}`)}
          </Button>
        ) : null}
      </>
    );
  };

  return (
    <div data-testid="project-board" className="grid min-w-0 gap-3">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <div className="min-w-0 flex-[1_1_12rem] sm:max-w-64">
          <TextField type="search" size="sm" value={query} onChange={(event) => setQuery(event.target.value)} aria-label={tr("보드에서 찾기", "Search the board")} placeholder={tr("제목, #번호, 담당", "Title, #number, assignee")} prefix={<Search aria-hidden />} />
        </div>
        {groups.length > 0 ? (
          <div className="w-36 shrink-0">
            <Select
              aria-label={tr("묶음으로 거르기", "Filter by group")}
              size="sm"
              value={group}
              onChange={setGroup}
              options={[{ value: "all", label: tr("모든 묶음", "All groups") }, ...groups.map((value) => ({ value, label: value })), { value: UNGROUPED, label: tr("묶음 없음", "No group") }]}
            />
          </div>
        ) : null}
        <button
          type="button"
          aria-pressed={attention}
          onClick={() => setAttention((value) => !value)}
          className="flex h-8 min-h-0! shrink-0 items-center gap-1.5 rounded-[var(--r-sm)] border border-[var(--line-soft)] bg-transparent px-2.5 text-[13px] text-[var(--fg-dim)] hover:border-[var(--line)] aria-pressed:border-[var(--accent)] aria-pressed:text-[var(--fg)] pointer-coarse:h-11"
        >
          <StatusDot tone={waiting ? "warn" : "neutral"} />{tr("확인 필요", "Needs attention")}<span className="tabular-nums">{waiting}</span>
        </button>
      </div>
      <BoardMotion
        placement={placement}
        viewKey={JSON.stringify([phone, query, group, attention, shown, open])}
        className={phone ? "grid min-w-0 gap-1.5" : "-mx-6 flex min-w-0 items-start gap-3 overflow-x-auto px-6 pb-2"}
      >
        {stages.map((stage) => {
          const count = <span className="text-xs font-medium text-[var(--fg-muted)] tabular-nums">{stage.tasks.length}</span>;
          if (phone) {
            return (
              <section key={stage.id} data-board-column={stage.id} aria-label={tr(...stage.label)} className="min-w-0 overflow-hidden rounded-[var(--r-lg)] bg-[var(--bg-1)]">
                <RowButton aria-expanded={isOpen(stage)} aria-controls={`${id}-${stage.id}`} onClick={() => setOpen((current) => ({ ...current, [stage.id]: !isOpen(stage) }))} className="gap-2 py-2.5 text-[13.5px] font-semibold">
                  <StageMark stage={stage} />
                  <span className="min-w-0 truncate">{tr(...stage.label)}</span>
                  {count}
                  <ChevronDown aria-hidden size={16} className={cn("ml-auto shrink-0 text-[var(--fg-faint)] transition-transform motion-reduce:transition-none", !isOpen(stage) && "-rotate-90")} />
                </RowButton>
                {isOpen(stage) ? <div id={`${id}-${stage.id}`} className="grid min-w-0 gap-1.5 px-2 pb-2">{body(stage)}</div> : null}
              </section>
            );
          }
          return (
            <section key={stage.id} data-board-column={stage.id} aria-label={tr(...stage.label)} className="flex max-h-[calc(100dvh-15rem)] min-h-28 w-[272px] shrink-0 flex-col rounded-[var(--r-lg)] bg-[var(--bg-1)]">
              <h3 className="m-0 flex shrink-0 items-center gap-2 px-3 pt-2.5 pb-1.5 text-[13px] leading-5 font-semibold text-[var(--fg)]">
                <StageMark stage={stage} /><span className="min-w-0 truncate">{tr(...stage.label)}</span>{count}
              </h3>
              <div className="flex min-h-0 flex-1 flex-col gap-1.5 overflow-y-auto px-2 pt-1 pb-2 [scrollbar-width:none]">{body(stage)}</div>
            </section>
          );
        })}
      </BoardMotion>
    </div>
  );
}
