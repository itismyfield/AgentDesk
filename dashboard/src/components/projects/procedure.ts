import type { TaskView } from "../campaigns/campaignOverviewModel";

export interface ProcedureStage {
  id: string;
  label: [string, string];
  /** Finished work folds away until asked for. */
  final?: boolean;
  /** Drawn only while a task sits in it. */
  onlyWhenUsed?: boolean;
}

export const WAITING_STAGE = "waiting";
export const DONE_STAGE = "done";
export const UNRECORDED_STAGE = "unrecorded";

export const DEFAULT_PROCEDURE: readonly ProcedureStage[] = [
  { id: WAITING_STAGE, label: ["대기", "Waiting"] },
  { id: UNRECORDED_STAGE, label: ["단계 미기록", "No stage recorded"], onlyWhenUsed: true },
  { id: "plan", label: ["설계", "Design"], onlyWhenUsed: true },
  { id: "build", label: ["구현", "Build"] },
  { id: "review", label: ["리뷰", "Review"] },
  { id: "repair", label: ["수리", "Repair"] },
  { id: "merge", label: ["착지·배포", "Land & deploy"] },
  { id: DONE_STAGE, label: ["완료", "Done"], final: true },
];

export function stageOf(task: Pick<TaskView, "status" | "ledger">): string {
  if (task.status === "completed" || task.status === "skipped") return DONE_STAGE;
  if (task.ledger?.bucket) return task.ledger.bucket;
  return task.status === "pending" ? WAITING_STAGE : UNRECORDED_STAGE;
}

export interface BoardStage extends ProcedureStage {
  tasks: TaskView[];
}

const time = (task: TaskView) => Date.parse(task.updatedAt ?? "") || 0;
const rank = (task: TaskView) =>
  task.gate ? 0 : task.status === "failed" ? 1 : task.attention ? 2 : task.status === "running" ? 3 : 4;

/** One column per procedure stage. A task whose stage the procedure does not know falls back to 단계 미기록 instead of disappearing. */
export function boardStages(tasks: readonly TaskView[], procedure: readonly ProcedureStage[] = DEFAULT_PROCEDURE): BoardStage[] {
  const known = new Set(procedure.map((stage) => stage.id));
  const byStage = new Map<string, TaskView[]>();
  for (const task of tasks) {
    const own = stageOf(task);
    const id = known.has(own) ? own : UNRECORDED_STAGE;
    byStage.set(id, [...(byStage.get(id) ?? []), task]);
  }
  const stages = known.has(UNRECORDED_STAGE) || !byStage.has(UNRECORDED_STAGE)
    ? procedure
    : [...procedure, { id: UNRECORDED_STAGE, label: ["단계 미기록", "No stage recorded"] as [string, string] }];
  return stages
    .map((stage) => ({ ...stage, tasks: (byStage.get(stage.id) ?? []).sort((a, b) => rank(a) - rank(b) || time(b) - time(a)) }))
    .filter((stage) => !stage.onlyWhenUsed || stage.tasks.length > 0);
}
