import type { Project, TimelineItem } from "../../api/projects";
import type { Tr } from "./projectView";

const minute = 60_000;
export const periods = { "6h": 360 * minute, "24h": 1440 * minute, "3d": 4320 * minute, "7d": 10080 * minute };
export type Period = keyof typeof periods;
export type Window = { from: number; to: number };
export type RunState = "needs-you" | "stopped" | "failed" | "running" | "scheduled" | "done";
export type PhaseKind = "agent" | "retry" | "check" | "approval" | "wait" | "two" | "many";
type Span = { start: number; end: number };
export type Phase = Span & { id: string; kind: PhaseKind; title: string; failed?: boolean; usual?: number };
export type Row = Span & { id: string; label: string; number?: number | null; note: string; state: RunState; phases: Phase[]; usual?: number; stages?: Row[] };

export function duration(ms: number, tr: Tr) {
  if (ms <= 0) return tr("0분", "0m");
  if (ms < minute) return tr("1분 미만", "<1m");
  const h = Math.floor(ms / (60 * minute));
  const m = Math.floor(ms / minute) % 60;
  return [h && tr(`${h}시간`, `${h}h`), m && tr(`${m}분`, `${m}m`)].filter(Boolean).join(" ");
}

function union(spans: Span[]) {
  const merged: Span[] = [];
  for (const { start, end } of spans) {
    const previous = merged.at(-1);
    if (previous && previous.end >= start) previous.end = Math.max(previous.end, end);
    else merged.push({ start, end });
  }
  return merged;
}

const elapsed = (spans: Span[]) => spans.reduce((sum, span) => sum + span.end - span.start, 0);
const working = (phase: Phase) => phase.kind !== "wait" && phase.kind !== "approval";
const clean = (name: string) => name.replace(/^(?:\[[^\]]+\]\s*)+/, "").replace(/\s*\(이슈 #?\d+\)$/, "") || name;
const wait = (start: number, end: number, title: string): Phase => ({ id: `gap-${start}`, kind: "wait", start, end, title });

export const stateText = (state: RunState, tr: Tr) => ({
  done: tr("끝남", "Done"), scheduled: tr("대기", "Waiting"), running: tr("진행 중", "Running"),
  stopped: tr("사용자가 멈춤", "Stopped by user"), failed: tr("실패", "Failed"), "needs-you": tr("결정 대기", "Decision needed"),
})[state];

export function ticks({ from, to }: Window) {
  const step = [5, 10, 15, 30, 60, 120, 180, 360, 720, 1440, 2880].map((minutes) => minutes * minute).find((size) => (to - from) / size <= 8) ?? 2880 * minute;
  const zone = new Date(from).getTimezoneOffset() * minute;
  const first = Math.ceil((from - zone) / step) * step + zone;
  return Array.from({ length: Math.max(0, Math.floor((to - first) / step) + 1) }, (_, index) => first + index * step);
}

export type Usual = Map<string, number>;
export function usualTimes(items: TimelineItem[]): Usual {
  const times = new Map<string, number[]>();
  for (const { stage_id, start, end } of items.flatMap(({ runs }) => runs)) {
    if (end) times.set(stage_id, [...times.get(stage_id) ?? [], Date.parse(end) - Date.parse(start)]);
  }
  return new Map([...times].filter(([, all]) => all.length >= 3)
    .map(([id, all]) => [id, all.sort((a, b) => a - b)[Math.floor(all.length / 2)]]));
}

export function itemTimeline(item: TimelineItem, window: Window, tr: Tr, usual: Usual = new Map(), reason?: string) {
  const { from, to } = window;
  const first = Date.parse(item.first_at ?? "");
  const lastAt = item.last_at ? Date.parse(item.last_at) : to;
  const closed = lastAt <= to && ["done", "cancelled", "failed"].includes(item.status);
  const last = closed ? lastAt : to;
  if (!Number.isFinite(first) || first >= to || last <= from && first < from) return null;
  if (!item.runs.length && first < from) return null;

  const stages: Row[] = [];
  const phases: Phase[] = [];
  let live: Phase | undefined;
  let activeState: "needs-you" | "running" | undefined;
  let cursor = Math.max(first, from);
  for (const run of item.runs) {
    const start = Date.parse(run.start);
    const settled = run.end ? Date.parse(run.end) : Infinity;
    const end = Math.min(settled, to);
    const ongoing = settled > to ? (run.decision ? "needs-you" : "running") : undefined;
    if (ongoing === "needs-you" || !activeState) activeState = ongoing;
    const failed = run.outcome === "failed" || run.outcome === "errored" || run.outcome === "rejected";
    const kind = run.decision ? "approval" : run.automatic ? "check" : run.round > 1 ? "retry" : "agent";
    const round = run.repeats && run.round ? tr(` ${run.round}번째`, ` · attempt ${run.round}`) : "";
    const title = run.name + round;
    const own: Phase[] = [];
    const gap = start - cursor;
    if (gap > 0) own.push(wait(cursor, start, tr(`${run.name} 기다림`, `Waiting for ${run.name}`)));
    const normal = usual.get(run.stage_id) ?? Infinity;
    const phase: Phase = { id: run.id, title, kind, start, end, failed,
      usual: ongoing === "running" && end - start > Math.max(5 * normal, 10 * minute) ? normal : undefined };
    if (ongoing) live = phase;
    own.push(phase);
    phases.push(...own);
    cursor = Math.max(cursor, end);
    const previous = stages.at(-1);
    if (previous && !ongoing && run.automatic && !run.had_failure && run.outcome === "passed" && end - start < minute && gap >= 0 && gap < minute) {
      previous.phases.push(...own);
      continue;
    }
    const state = ongoing ?? (failed ? "failed" : "done");
    const note = [
      duration(end - start, tr),
      ongoing && tr(ongoing === "running" ? "진행 중" : "결정 대기", ongoing === "running" ? "Running" : "Decision needed"),
      !ongoing && run.returned && tr("돌려보냄", "Sent back"),
      gap > 5 * minute && tr(`앞서 대기 ${duration(gap, tr)}`, `Waited ${duration(gap, tr)}`),
    ].filter(Boolean).join(" · ");
    stages.push({ id: run.id, label: title, note, phases: [...own], state, start: own[0].start, end, usual: phase.usual });
  }
  if (cursor < last) {
    const waiting = wait(cursor, last, tr("대기", "Waiting"));
    phases.push(waiting);
    stages.at(-1)?.phases.push(waiting);
  }
  if (!phases.length) return null;
  const state = activeState === "running" && reason ? "scheduled" : activeState ?? (item.status === "needs_decision" ? "needs-you"
    : !closed ? "scheduled" : item.user_stopped ? "stopped" : item.status === "failed" ? "failed" : "done");
  const total = last - Math.max(first, from);
  const time = duration(state !== "scheduled" ? total : live ? live.end - live.start : last - cursor, tr);
  const normal = live?.usual && tr(`보통 ${duration(live.usual, tr)}`, `usually ${duration(live.usual, tr)}`);
  const note = live && state === "running"
    ? [live.end - live.start < minute ? tr(`${live.title} 방금 시작`, `${live.title} just started`) : tr(`${live.title} ${duration(live.end - live.start, tr)}째`, `${live.title} · ${duration(live.end - live.start, tr)}`), normal].filter(Boolean).join(" · ")
    : state === "scheduled" ? (reason ? [reason, time, normal].filter(Boolean).join(" · ") : tr(`${time}째 대기`, `Waiting · ${time}`))
    : `${item.status === "cancelled" ? tr("취소됨", "Cancelled") : stateText(state, tr)} · ${time}`;
  const active = phases.filter(working).map(({ start, end, kind }) => ({ start: Math.max(start, from), end, kind }));
  const moving = union(active);
  const busy = elapsed(moving);
  const work = elapsed(union(active.filter((p) => p.kind !== "check")));
  const summary = [total, work, busy - work, total - busy];
  const row: Row = { id: item.id, label: clean(item.title), number: item.issue_number, note, phases, state, stages,
    start: phases[0].start, end: Math.max(...phases.map(({ end }) => end)), usual: live?.usual };
  return { row, stages, moving, summary };
}

type Item = NonNullable<ReturnType<typeof itemTimeline>>;
const byTime = (a: Row, b: Row) => a.state === "done" || a.state === "stopped" ? b.end - a.end : b.start - a.start;
const order = (rank: Record<RunState, number>) => (a: Row, b: Row) => rank[a.state] - rank[b.state] || byTime(a, b);

export function projectRows(items: Item[]) {
  return items.map((item) => item.row).sort(order({ "needs-you": 0, failed: 1, scheduled: 2, running: 2, stopped: 3, done: 3 }));
}

export function projectSummary(items: TimelineItem[], { from, to }: Window, board: Project["board"]) {
  const groups = new Map<string, { name: string; spans: Span[] }>();
  let completed = 0;
  for (const item of items) {
    const last = Date.parse(item.last_at ?? "");
    if (item.status === "done" && last > from && last <= to) completed++;
    for (const run of item.runs.filter((run) => !run.decision)) {
      const start = Math.max(from, Date.parse(run.start));
      const end = run.end ? Math.min(to, Date.parse(run.end)) : to;
      if (end <= start) continue;
      const group = groups.get(run.stage_id);
      if (group) group.spans.push({ start, end });
      else groups.set(run.stage_id, { name: run.name, spans: [{ start, end }] });
    }
  }
  const stages = Array.from(groups, ([id, { name, spans }]) => ({
    id, name: board?.find((stage) => stage.id === id)?.name ?? name,
    ms: elapsed(union(spans.sort((a, b) => a.start - b.start))),
  })).sort((a, b) => b.ms - a.ms);
  return { completed, stages };
}

export function stageMinutes(ms: number, tr: Tr) {
  const minutes = Math.floor(ms / minute);
  return minutes && ms <= 60 * minute ? tr(`${minutes}분`, `${minutes}m`) : duration(ms, tr);
}

function projectRow(project: Project, items: Item[], window: Window, tr: Tr, live: boolean): Row {
  const changes = new Map<number, { busy: number; open: number }>();
  function add(time: number, busy: number, open: number) {
    const at = changes.get(time) ?? { busy: 0, open: 0 };
    changes.set(time, { busy: at.busy + busy, open: at.open + open });
  }
  for (const { row, moving } of items) {
    add(Math.max(window.from, row.start), 0, 1);
    add(Math.min(window.to, row.end), 0, -1);
    for (const { start, end } of moving) {
      add(start, 1, 0);
      add(end, -1, 0);
    }
  }
  const phases: Phase[] = [];
  let busy = 0, open = 0, moving = 0, cursor = window.from;
  for (const [time, delta] of [...changes].sort(([a], [b]) => a - b)) {
    if (time > cursor && open) {
      if (busy) moving += time - cursor;
      const kind = busy >= 3 ? "many" : busy === 2 ? "two" : busy ? "agent" : "wait";
      const previous = phases.at(-1);
      if (previous?.end === cursor && previous.kind === kind) previous.end = time;
      else phases.push({
        id: String(cursor), start: cursor, end: time, kind,
        title: busy ? tr(`동시에 ${busy}개`, `${busy} concurrent items`) : tr("도는 일감 없음", "No items running"),
      });
    }
    busy += delta.busy;
    open += delta.open;
    cursor = time;
  }
  const running = live ? project.counts.active : items.filter(({ row }) => row.state === "running").length;
  const state = items.some(({ row }) => row.state === "needs-you") ? "needs-you"
    : items.some(({ row }) => row.state === "failed") ? "failed"
    : running ? "running" : items.some(({ row }) => row.state === "scheduled") ? "scheduled" : "done";
  const active = tr(`움직인 시간 ${duration(moving, tr)}`, `Active ${duration(moving, tr)}`);
  const note = running ? tr(`지금 ${running}개 작업 중 · ${active}`, `${running} running · ${active}`) : active;
  if (!phases.length) phases.push(...items[0].row.phases);
  return { id: project.id, label: project.name, note, phases, state, start: phases[0].start, end: phases[phases.length - 1].end };
}

const workspaceOrder = order({ "needs-you": 0, failed: 1, scheduled: 2, running: 3, stopped: 4, done: 4 });
export function workspaceRows(projects: Project[], items: TimelineItem[], window: Window, tr: Tr, live: boolean) {
  const groups = new Map<string, Item[]>();
  for (const item of items) {
    const timeline = itemTimeline(item, window, tr);
    if (!timeline) continue;
    const group = groups.get(item.project_id) ?? [];
    group.push(timeline);
    groups.set(item.project_id, group);
  }
  return projects.flatMap((project) => {
    const group = groups.get(project.id);
    return group ? [projectRow(project, group, window, tr, live)] : [];
  }).sort(workspaceOrder);
}
