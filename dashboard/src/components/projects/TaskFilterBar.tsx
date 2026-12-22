import { Search } from "lucide-react";
import { useMemo, useState } from "react";
import { Select } from "../../kit/free/select-clean";
import { TextField } from "../../kit/free/text-field-clean";
import { findTasks, type TaskView } from "../campaigns/campaignOverviewModel";
import type { Tr } from "../campaigns/campaignPresentation";
import { StatusDot } from "../common/KitPrimitives";

const UNGROUPED = "__ungrouped__";
const ALL = "all";

export const needsAttention = (task: TaskView) => Boolean(task.attention || task.gate || task.status === "failed");

export function useTaskFilter(tasks: TaskView[]) {
  const [query, setQuery] = useState("");
  const [group, setGroup] = useState(ALL);
  const [attention, setAttention] = useState(false);
  const groups = useMemo(() => [...new Set(tasks.flatMap((task) => task.group?.trim() || []))].sort((a, b) => a.localeCompare(b)), [tasks]);
  const matching = useMemo(() => {
    const found = query.trim() ? findTasks(tasks, query) : tasks;
    return found.filter((task) => (group === ALL || (task.group?.trim() || UNGROUPED) === group) && (!attention || needsAttention(task)));
  }, [tasks, query, group, attention]);
  const waiting = useMemo(() => tasks.filter(needsAttention).length, [tasks]);
  return {
    query, setQuery, group, setGroup, attention, setAttention, groups, matching, waiting,
    filtered: Boolean(query.trim() || group !== ALL || attention),
    key: JSON.stringify([query, group, attention]),
  };
}

export function TaskFilterBar({ filter, tr }: { filter: ReturnType<typeof useTaskFilter>; tr: Tr }) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2">
      <div className="min-w-0 flex-[1_1_12rem] sm:max-w-64">
        <TextField type="search" size="sm" value={filter.query} onChange={(event) => filter.setQuery(event.target.value)} aria-label={tr("작업 찾기", "Find a task")} placeholder={tr("제목, #번호, 담당", "Title, #number, assignee")} prefix={<Search aria-hidden />} />
      </div>
      {filter.groups.length > 0 ? (
        <div className="w-36 shrink-0">
          <Select
            aria-label={tr("묶음으로 거르기", "Filter by group")}
            size="sm"
            value={filter.group}
            onChange={filter.setGroup}
            options={[{ value: ALL, label: tr("모든 묶음", "All groups") }, ...filter.groups.map((value) => ({ value, label: value })), { value: UNGROUPED, label: tr("묶음 없음", "No group") }]}
          />
        </div>
      ) : null}
      <button
        type="button"
        aria-pressed={filter.attention}
        onClick={() => filter.setAttention((value) => !value)}
        className="flex h-8 min-h-0! shrink-0 items-center gap-1.5 rounded-[var(--r-sm)] border border-[var(--line-soft)] bg-transparent px-2.5 text-[13px] text-[var(--fg-dim)] hover:border-[var(--line)] aria-pressed:border-[var(--accent)] aria-pressed:text-[var(--fg)] pointer-coarse:h-11"
      >
        <StatusDot tone={filter.waiting ? "warn" : "neutral"} />{tr("확인 필요", "Needs attention")}<span className="tabular-nums">{filter.waiting}</span>
      </button>
    </div>
  );
}
