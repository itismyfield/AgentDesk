import { Search } from "lucide-react";
import { useMemo, useState, type ReactNode } from "react";
import type { ProjectItem } from "../../api/projects";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { TextField } from "../../kit/free/text-field-clean";
import { StatusDot } from "../common/KitPrimitives";
import { findItems, needsAttention, type Tr } from "./projectView";

export function useTaskFilter(items: ProjectItem[]) {
  const [query, setQuery] = useState("");
  const [attention, setAttention] = useState(false);
  const agents = useWorkspaceAgents();
  const matching = useMemo(() => findItems(items, query, agents).filter((item) => !attention || needsAttention(item)), [items, query, agents, attention]);
  const waiting = useMemo(() => items.filter(needsAttention).length, [items]);
  return { query, setQuery, attention, setAttention, matching, waiting, filtered: Boolean(query.trim() || attention), key: JSON.stringify([query, attention]) };
}

export const TASK_TOGGLE = "flex h-8 min-h-0! shrink-0 items-center gap-1.5 rounded-[var(--r-sm)] border border-[var(--line-soft)] bg-transparent px-2.5 text-[13px] text-[var(--fg-dim)] hover:border-[var(--line)] aria-pressed:border-[var(--accent)] aria-pressed:text-[var(--fg)] pointer-coarse:h-11";

export function TaskFilterBar({ filter, tr, children }: { filter: ReturnType<typeof useTaskFilter>; tr: Tr; children?: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2">
      <div className="min-w-0 flex-[1_1_10rem] sm:max-w-64">
        <TextField type="search" size="sm" value={filter.query} onChange={(event) => filter.setQuery(event.target.value)} aria-label={tr("일감 찾기", "Find an item")} placeholder={tr("제목, #번호, 담당", "Title, #number, assignee")} prefix={<Search aria-hidden />} />
      </div>
      <button
        type="button"
        aria-pressed={filter.attention}
        onClick={() => filter.setAttention((value) => !value)}
        className={TASK_TOGGLE}
      >
        <StatusDot tone={filter.waiting ? "warn" : "neutral"} />{tr("확인 필요", "Needs attention")}<span className="tabular-nums">{filter.waiting}</span>
      </button>
      {children}
    </div>
  );
}
