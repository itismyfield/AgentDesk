import { z } from "zod";
import type {
  PatchRoutineResponse, RoutineLifecycleResult, RoutineListItem as RoutineRecord,
  RoutineMetrics, RoutineRunArchiveResponse, RoutineRunRecord,
} from "./generated/dashboardResponses";
import { generatedResponse, request, type RequestOptions } from "./httpClient";

export type { RoutineLifecycleResult, RoutineMetrics, RoutineRecord, RoutineRunRecord };

export type RoutineStatus = "enabled" | "paused" | "detached";
export async function getRoutines(
  filters?: { agentId?: string; status?: RoutineStatus },
  options: RequestOptions = { cache: "no-store", shareInflight: false },
): Promise<RoutineRecord[]> {
  const params = new URLSearchParams();
  if (filters?.agentId) params.set("agent_id", filters.agentId);
  if (filters?.status) params.set("status", filters.status);
  const query = params.toString();
  const data = await request(
    `/api/routines${query ? `?${query}` : ""}`, options, generatedResponse("RoutineListResponse"),
  );
  return data.routines;
}

export async function getRoutineRuns(
  routineId: string,
  limit = 20,
): Promise<RoutineRunRecord[]> {
  const data = await request(
    `/api/routines/${encodeURIComponent(routineId)}/runs?limit=${limit}`,
    undefined, generatedResponse("RoutineRunsResponse"),
  );
  return data.runs;
}

const count = z.int().nonnegative();
const archiveDay = z.object({
  date: z.iso.date(),
  total: count,
  succeeded: count,
  failed: count,
  interrupted: count,
  paused: count,
}).refine((day) => day.succeeded + day.failed + day.interrupted + day.paused <= day.total);

type ArchiveRun = Pick<RoutineRunArchiveResponse["runs"][number],
  "id" | "routine_id" | "name" | "status" | "started_at" | "result_json" | "error"
>;
export type RoutineRunArchive = Omit<RoutineRunArchiveResponse, "runs"> & { runs: ArchiveRun[] };
const archiveRun: z.ZodType<ArchiveRun> = z.object({
  id: z.string().min(1),
  routine_id: z.string().min(1),
  name: z.string(),
  status: z.string().min(1),
  started_at: z.iso.datetime({ offset: true }),
  result_json: z.json(),
  error: z.string().nullable(),
});

const archive: z.ZodType<RoutineRunArchive> = z.object({
  timezone: z.literal("Asia/Seoul"),
  from: z.iso.date(),
  to: z.iso.date(),
  days: z.array(archiveDay).min(1).max(31),
  date: z.iso.date().nullable(),
  limit: z.int().min(1).max(2_000),
  runs: z.array(archiveRun),
});


export function getRoutineRunArchive(from: string, to: string, date: string | null = null, signal?: AbortSignal) {
  const params = new URLSearchParams({ from, to });
  if (date) params.set("date", date);
  const schema = archive.refine((data) => {
    if (data.from !== from || data.to !== to || data.date !== date || data.runs.length > data.limit) return false;
    if (data.days.at(-1)?.date !== to || data.days.some((day, i) => Date.parse(day.date) !== Date.parse(from) + i * 86_400_000)) return false;
    if (!date) return data.runs.length === 0;
    const start = Date.parse(`${date}T00:00:00+09:00`);
    return date >= from && date <= to && data.runs.every(({ started_at }) => {
      const elapsed = Date.parse(started_at) - start;
      return elapsed >= 0 && elapsed < 86_400_000;
    });
  });
  return request(`/api/routines/runs/archive?${params}`, { signal, suppressErrorToast: true }, schema);
}

// The caller reverts its optimistic switch and shows its own toast, so the global API-error toast stays quiet.
const ROUTINE_MUTATION = { method: "POST", maxRetries: 0, suppressErrorToast: true } as const;

/** Stops automatic runs of an enabled routine (404 when it is not enabled). */
export async function pauseRoutine(routineId: string): Promise<RoutineLifecycleResult> {
  return request<RoutineLifecycleResult>(
    `/api/routines/${encodeURIComponent(routineId)}/pause`,
    ROUTINE_MUTATION,
    generatedResponse("RoutineLifecycleResult"),
  );
}

/** Resumes a paused routine; an empty body keeps its stored next_due_at. */
export async function resumeRoutine(routineId: string): Promise<RoutineLifecycleResult> {
  return request<RoutineLifecycleResult>(
    `/api/routines/${encodeURIComponent(routineId)}/resume`,
    { ...ROUTINE_MUTATION, body: "{}" },
    generatedResponse("RoutineLifecycleResult"),
  );
}

type ExecutionNodePatch = {
  routine: Required<Pick<PatchRoutineResponse["routine"], "id" | "execution_node">>;
};
const executionNodePatch: z.ZodType<ExecutionNodePatch> = z.object({
  routine: z.object({ id: z.string().min(1), execution_node: z.string().nullable() }),
});

export async function patchRoutineExecutionNode(routineId: string, executionNode: string | null) {
  const { routine } = await request(
    `/api/routines/${encodeURIComponent(routineId)}`,
    { ...ROUTINE_MUTATION, method: "PATCH", body: JSON.stringify({ execution_node: executionNode }) },
    executionNodePatch.refine((data) => data.routine.id === routineId),
  );
  return routine;
}

export async function getRoutineMetrics(filters?: {
  agentId?: string;
  since?: string;
}): Promise<RoutineMetrics> {
  const params = new URLSearchParams();
  if (filters?.agentId) params.set("agent_id", filters.agentId);
  if (filters?.since) params.set("since", filters.since);
  const query = params.toString();
  const data = await request(
    `/api/routines/metrics${query ? `?${query}` : ""}`,
    undefined, generatedResponse("RoutineMetricsResponse"),
  );
  return data.metrics;
}
