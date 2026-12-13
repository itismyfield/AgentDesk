import { z } from "zod";
import { request } from "./httpClient";

export type RoutineStatus = "enabled" | "paused" | "detached";
export type RoutineRunStatus =
  | "running"
  | "succeeded"
  | "failed"
  | "skipped"
  | "paused"
  | "interrupted";

export interface RoutineRecord {
  id: string;
  agent_id: string | null;
  fallback_agent_id?: string | null;
  max_retries?: number;
  script_ref: string | null;
  name: string;
  status: RoutineStatus | string;
  execution_strategy: "fresh" | "persistent" | string;
  execution_node?: string | null;
  schedule: string | null;
  next_due_at: string | null;
  last_run_at: string | null;
  last_result: string | null;
  checkpoint: unknown | null;
  discord_thread_id: string | null;
  timeout_secs: number | null;
  in_flight_run_id: string | null;
  pause_reason?: string | null;
  /** Newest run, embedded by the list endpoint so rows need no per-routine fetch. */
  last_run?: RoutineRunRecord | null;
  created_at: string;
  updated_at: string;
}

export interface RoutineRunPlacement {
  requested_node?: string | null;
  execution_instance_id?: string | null;
  fallback_reason?: string | null;
}

export interface RoutineRunRecord {
  id: string;
  routine_id: string;
  status: RoutineRunStatus | string;
  action: string | null;
  turn_id: string | null;
  lease_expires_at: string | null;
  result_json: unknown | null;
  run_spec?: { placement?: RoutineRunPlacement | null } | null;
  error: string | null;
  discord_log_status: string | null;
  discord_log_error: string | null;
  discord_message_id: string | null;
  discord_log_sections: unknown;
  started_at: string;
  finished_at: string | null;
  created_at: string;
  updated_at: string;
}

export interface RoutineMetrics {
  routines_total: number;
  routines_enabled: number;
  routines_paused: number;
  routines_detached: number;
  runs_total: number;
  runs_running: number;
  runs_succeeded: number;
  runs_failed: number;
  runs_skipped: number;
  runs_paused: number;
  runs_interrupted: number;
  runs_error: number;
  avg_latency_ms: number | null;
}

const routineText = z.string().nullable();
const runPlacement = z.object({
  requested_node: routineText.optional(), execution_instance_id: routineText.optional(),
  fallback_reason: routineText.optional(),
});
const runSchema = z.object({
  id: z.string(), routine_id: z.string(), status: z.string(), action: routineText, turn_id: routineText,
  lease_expires_at: routineText, result_json: z.unknown(), error: routineText,
  discord_log_status: routineText, discord_log_error: routineText, discord_message_id: routineText,
  discord_log_sections: z.unknown(), run_spec: z.object({ placement: runPlacement.nullish() }).nullish(),
  started_at: z.string(), finished_at: routineText, created_at: z.string(), updated_at: z.string(),
}).passthrough();
export const routinesList = z.object({ routines: z.array(z.object({
  id: z.string(), agent_id: routineText, fallback_agent_id: routineText.optional(),
  max_retries: z.number().optional(), script_ref: routineText, name: z.string(), status: z.string(),
  execution_strategy: z.string(), execution_node: routineText.optional(), schedule: routineText,
  next_due_at: routineText, last_run_at: routineText, last_result: routineText, checkpoint: z.unknown(),
  discord_thread_id: routineText, timeout_secs: z.number().nullable(), in_flight_run_id: routineText,
  pause_reason: routineText.optional(), last_run: runSchema.nullish(), created_at: z.string(), updated_at: z.string(),
}).passthrough()) });

export async function getRoutines(filters?: {
  agentId?: string;
  status?: RoutineStatus;
}): Promise<RoutineRecord[]> {
  const params = new URLSearchParams();
  if (filters?.agentId) params.set("agent_id", filters.agentId);
  if (filters?.status) params.set("status", filters.status);
  const query = params.toString();
  const data = await request(
    `/api/routines${query ? `?${query}` : ""}`,
    { cache: "no-store", shareInflight: false },
    routinesList,
  );
  return data.routines;
}

export async function getRoutineRuns(
  routineId: string,
  limit = 20,
): Promise<RoutineRunRecord[]> {
  const data = await request<{ runs: RoutineRunRecord[] }>(
    `/api/routines/${encodeURIComponent(routineId)}/runs?limit=${limit}`,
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

type ArchiveRun = Pick<RoutineRunRecord, "id" | "routine_id" | "status" | "started_at" | "result_json" | "error"> & { name: string };
const archiveRun: z.ZodType<ArchiveRun> = z.object({
  id: z.string().min(1),
  routine_id: z.string().min(1),
  name: z.string(),
  status: z.string().min(1),
  started_at: z.iso.datetime({ offset: true }),
  result_json: z.unknown(),
  error: z.string().nullable(),
});

const archive = z.object({
  timezone: z.literal("Asia/Seoul"),
  from: z.iso.date(),
  to: z.iso.date(),
  days: z.array(archiveDay).min(1).max(31),
  date: z.iso.date().nullable(),
  limit: z.int().min(1).max(2_000),
  runs: z.array(archiveRun),
});

export type RoutineRunArchive = z.infer<typeof archive>;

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

export interface RoutineLifecycleResult {
  ok: boolean;
  routine_id: string;
  discord_log?: unknown;
}

// The caller reverts its optimistic switch and shows its own toast, so the global API-error toast stays quiet.
const ROUTINE_MUTATION = { method: "POST", maxRetries: 0, suppressErrorToast: true } as const;

/** Stops automatic runs of an enabled routine (404 when it is not enabled). */
export async function pauseRoutine(routineId: string): Promise<RoutineLifecycleResult> {
  return request<RoutineLifecycleResult>(
    `/api/routines/${encodeURIComponent(routineId)}/pause`,
    ROUTINE_MUTATION,
  );
}

/** Resumes a paused routine; an empty body keeps its stored next_due_at. */
export async function resumeRoutine(routineId: string): Promise<RoutineLifecycleResult> {
  return request<RoutineLifecycleResult>(
    `/api/routines/${encodeURIComponent(routineId)}/resume`,
    { ...ROUTINE_MUTATION, body: "{}" },
  );
}

const executionNodePatch = z.object({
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
  const data = await request<{ metrics: RoutineMetrics }>(
    `/api/routines/metrics${query ? `?${query}` : ""}`,
  );
  return data.metrics;
}
