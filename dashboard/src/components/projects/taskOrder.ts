import type { TaskState } from "../../api/projects";

export type OrderedTask = { task: TaskState; needs: TaskState[]; ahead: Set<string>; behind: Set<string> };

// Project snapshots replace the tasks array when dependencies change.
const orders = new WeakMap<TaskState[], ReturnType<typeof buildTaskOrder>>();

export function taskOrder(tasks: TaskState[]) {
  const cached = orders.get(tasks);
  if (cached) return cached;
  const order = buildTaskOrder(tasks);
  orders.set(tasks, order);
  return order;
}

function buildTaskOrder(tasks: TaskState[]) {
  const left = new Map(tasks.filter(({ status }) => status !== "done" && status !== "cancelled").map((task) => [task.id, task]));
  const needs = new Map<string, string[]>();
  const waiting = new Map<string, string[]>([...left.keys()].map((id) => [id, []]));
  for (const task of left.values()) {
    const open = task.depends_on.filter((id) => left.has(id));
    needs.set(task.id, open);
    for (const id of open) waiting.get(id)!.push(task.id);
  }
  const reach = (links: Map<string, string[]>, id: string, seen = new Set<string>()) => {
    for (const next of links.get(id)!) if (!seen.has(next)) reach(links, next, seen.add(next));
    return seen;
  };
  const depths = new Map<string, number>();
  const depth = (id: string): number => {
    const known = depths.get(id) ?? Math.max(0, ...needs.get(id)!.map((need) => depth(need) + 1));
    depths.set(id, known);
    return known;
  };
  const linked = new Map<string, OrderedTask>();
  const columns: OrderedTask[][] = [];
  for (const [id, task] of left) {
    if (!needs.get(id)!.length && !waiting.get(id)!.length) continue;
    const ordered = { task, needs: needs.get(id)!.map((need) => left.get(need)!), ahead: reach(needs, id), behind: reach(waiting, id) };
    linked.set(id, ordered);
    (columns[depth(id)] ??= []).push(ordered);
  }
  for (const column of columns) column.sort((a, b) => b.behind.size - a.behind.size || (a.task.number ?? 0) - (b.task.number ?? 0));
  const links = [...linked].flatMap(([to, { needs: direct }]) => direct
    .filter(({ id: from }) => !direct.some(({ id }) => linked.get(from)!.behind.has(id)))
    .map(({ id: from }) => [from, to] as const));
  return { columns, linked, links, alone: left.size - linked.size };
}
