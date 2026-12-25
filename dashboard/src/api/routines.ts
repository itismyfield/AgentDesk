import { z } from "zod";
import type { RoutineRunArchive, RoutineListItem as RoutineRecord, RoutineRunRecord, RoutineMetrics, RoutineLifecycleResult } from "./generated/dashboardResponses";
export type { RoutineRecord, RoutineRunRecord, RoutineMetrics, RoutineLifecycleResult };
export type { RoutineRunArchive } from "./generated/dashboardResponses";
import { request } from "./httpClient";

export const runNowResponse = z.object({ outcome: z.object({ status: z.string(), action: z.string().optional(), result_json: z.json().optional(), error: z.string().nullish() }) });

export type RoutineStatus = "enabled" | "paused" | "detached";
export type RoutineRunStatus =
  | "running"
  | "succeeded"
  | "failed"
  | "skipped"
  | "paused"
  | "interrupted";

export async function getRoutines(filters?: {
  agentId?: string;
  status?: RoutineStatus;
}): Promise<RoutineRecord[]> {
  const params = new URLSearchParams();
  if (filters?.agentId) params.set("agent_id", filters.agentId);
  if (filters?.status) params.set("status", filters.status);
  const query = params.toString();
  const data = await request(`/api/routines${query ? `?${query}` : ""}`, { cache: "no-store", shareInflight: false }, "RoutineListResponse");
  return data.routines;
}

export async function getRoutineRuns(
  routineId: string,
  limit = 20,
): Promise<RoutineRunRecord[]> {
  const data = await request(`/api/routines/${encodeURIComponent(routineId)}/runs?limit=${limit}`, undefined, "RoutineRunsResponse");
  return data.runs;
}

export async function getRoutineRunArchive(from: string, to: string, date: string | null = null, signal?: AbortSignal) {
  const params = new URLSearchParams({ from, to });
  if (date) params.set("date", date);
  return request(`/api/routines/runs/archive?${params}`, { signal, suppressErrorToast: true }, {
    parse(data: RoutineRunArchive) {
      if (!matchesQuery(data)) throw new Error("Routine archive does not match the requested KST range");
      return data;
    },
  });
  function matchesQuery(data: RoutineRunArchive) {
    if (data.timezone !== "Asia/Seoul" || data.days.length < 1 || data.days.length > 31 || !Number.isInteger(data.limit) || data.limit < 1 || data.limit > 2000) return false;
    if (data.days.some(day => {
      const counts = [day.succeeded, day.failed, day.interrupted, day.paused];
      return ![day.total, ...counts].every(n => Number.isInteger(n) && n >= 0) || counts.reduce((sum, n) => sum + n, 0) > day.total;
    })) return false;
    if (data.from !== from || data.to !== to || data.date !== date || data.runs.length > data.limit) return false;
    if (data.days.at(-1)?.date !== to || data.days.some((day, i) => Date.parse(day.date) !== Date.parse(from) + i * 86_400_000)) return false;
    if (!date) return data.runs.length === 0;
    const start = Date.parse(`${date}T00:00:00+09:00`);
    return date >= from && date <= to && data.runs.every(({ started_at }) => {
      const elapsed = Date.parse(started_at) - start;
      return elapsed >= 0 && elapsed < 86_400_000;
    });
  }
}

const ROUTINE_MUTATION = { method: "POST", maxRetries: 0, suppressErrorToast: true } as const;

const executionMode = z.enum(["channel", "thread", "script"]);
export type RoutineExecutionMode = z.infer<typeof executionMode>;
const patchRoutineResponse = z.object({ routine: z.object({
  id: z.string(), execution_mode: executionMode, effective_execution_mode: executionMode, execution_compatibility: z.string(),
}) });

export async function patchRoutine(routineId: string, patch: { execution_mode: RoutineExecutionMode }) {
  const data = await request(`/api/routines/${encodeURIComponent(routineId)}`, {
    ...ROUTINE_MUTATION, method: "PATCH", body: JSON.stringify(patch),
  }, patchRoutineResponse);
  if (data.routine.id !== routineId) throw new Error("Routine update returned a different routine");
  return data.routine;
}

/** Stops automatic runs of an enabled routine (404 when it is not enabled). */
export async function pauseRoutine(routineId: string): Promise<RoutineLifecycleResult> {
  return request(`/api/routines/${encodeURIComponent(routineId)}/pause`, ROUTINE_MUTATION, "RoutineLifecycleResult");
}

/** Resumes a paused routine; an empty body keeps its stored next_due_at. */
export async function resumeRoutine(routineId: string): Promise<RoutineLifecycleResult> {
  return request(`/api/routines/${encodeURIComponent(routineId)}/resume`, { ...ROUTINE_MUTATION, body: "{}" }, "RoutineLifecycleResult");
}

export async function getRoutineMetrics(filters?: {
  agentId?: string;
  since?: string;
}): Promise<RoutineMetrics> {
  const params = new URLSearchParams();
  if (filters?.agentId) params.set("agent_id", filters.agentId);
  if (filters?.since) params.set("since", filters.since);
  const query = params.toString();
  const data = await request(`/api/routines/metrics${query ? `?${query}` : ""}`, undefined, "RoutineMetricsResponse");
  return data.metrics;
}
