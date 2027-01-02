import { useDeviceSession } from "../common/personalData";
import { z } from "zod";
import { createContext, createElement, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { getAgentTurn } from "../../api/agentActivity";
import { healthDetailBlocked, noteHealthDetailError } from "../../api/healthDetailAccess";
import type * as Wire from "../../api/generated/dashboardResponses";
import { ApiRequestError, request, type WireInput } from "../../api/httpClient";
import { getAgentAnchors } from "../../api/promptAudit";
import type { RoutineRecord } from "../../api/routines";
import { publicHealth, type RuntimeConfigResponse } from "../../api/settingsRuntime";
import { FAILED_READ_RETRY_MS, onLiveSignal, paced, type Paced } from "../../lib/liveChanges";
import type { Agent, RunningTool } from "../../types";
import { auditAgents, defaultAuditProvider } from "../audit/auditModel";
import { routineOverdueAt } from "../dashboard/routineModel";
import type { HomeHealth, HomeMementoStatus, HomeTurn, RawUsageProvider } from "./homeModel";

export interface Loaded<T> {
  data: T | null;
  failed: boolean;
  at: number | null;
}

const READ_GAP_MS = 120_000;
const TURN_READ_GAP_MS = 30_000;

export const TURN_TOPICS: readonly string[] = ["turn", "agent"];
export const ROUTINE_TOPICS: readonly string[] = [...TURN_TOPICS, "routine"];
export const NO_TOPICS: readonly string[] = [];

export const useStartCardVisit = () => useDeviceSession().showStart;

export function useLiveRead<T>(load: () => Promise<T>, topics: readonly string[], enabled = true, revision = 0, nextRead?: (data: T, now: number) => number): Loaded<T> {
  const [state, setState] = useState<Loaded<T>>({ data: null, failed: false, at: null });
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    let generation = 0;
    let settled = 0;
    let readAt = 0;
    let dueTimer: number | undefined;
    let missed = false;
    const run = () => {
      readAt = Date.now();
      missed = false;
      const requestId = ++generation;
      const finish = (apply: () => void) => {
        if (!active || requestId < settled) return;
        settled = requestId;
        apply();
      };
      load()
        .then((data) => finish(() => {
          const at = Date.now();
          setState({ data, failed: false, at });
          if (nextRead) {
            window.clearTimeout(dueTimer);
            const due = nextRead(data, readAt);
            if (Number.isFinite(due)) dueTimer = window.setTimeout(runIfVisible, Math.min(2_147_483_647, Math.max(0, due - at)));
          }
        }))
        .catch(() => finish(() => {
          setState((previous) => ({ ...previous, failed: true }));
          retry.request(FAILED_READ_RETRY_MS);
        }));
    };
    const runIfVisible = () => { if (document.hidden) missed = true; else run(); };
    const retry = paced(runIfVisible, 0);
    run();
    const reread = paced(runIfVisible, READ_GAP_MS, readAt);
    const recheck = paced(run, 0);
    const stop = onLiveSignal((signal) => {
      if (signal.kind === "recheck") recheck.request();
      else if (signal.kind === "resync" || topics.includes(signal.change.topic) && !(signal.change.hint && "tool" in signal.change.hint)) reread.request();
    });
    const onVisible = () => {
      if (!document.hidden && (missed || Date.now() - readAt >= READ_GAP_MS)) run();
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      active = false;
      window.clearTimeout(dueTimer);
      stop();
      reread.cancel();
      retry.cancel();
      recheck.cancel();
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [load, topics, enabled, revision, nextRead]);
  return state;
}

function toHealth(raw: unknown): HomeHealth {
  const source = (raw ?? {}) as HomeHealth;
  return {
    ...source,
    status: source.status ?? "unhealthy",
    providers: Array.isArray(source.providers) ? source.providers : [],
    degraded_reasons: Array.isArray(source.degraded_reasons) ? source.degraded_reasons : [],
    startup_degraded_reasons: Array.isArray(source.startup_degraded_reasons) ? source.startup_degraded_reasons : [],
  };
}

async function readHealth(path: "/api/health" | "/api/health/detail"): Promise<HomeHealth> {
  const options = { suppressErrorToast: true };
  try {
    const body = path === "/api/health"
      ? await request(path, options, publicHealth)
      : await request(path, options, "DashboardHealthDetail");
    return toHealth(body);
  } catch (error) {
    if (error instanceof ApiRequestError && error.status === 503) {
      if (error.body && typeof error.body === "object" && "status" in error.body && typeof error.body.status === "string") {
        return toHealth(error.body);
      }
    }
    throw error;
  }
}

export async function loadHomeHealth(): Promise<HomeHealth> {
  if (!healthDetailBlocked()) {
    try {
      return await readHealth("/api/health/detail");
    } catch (error) {
      if (noteHealthDetailError(error) === "failed") return { ...(await readHealth("/api/health")), publicOnly: "failed" };
    }
  }
  return { ...(await readHealth("/api/health")), publicOnly: "forbidden" };
}

export async function loadHealthDetailOnDemand(): Promise<HomeHealth> {
  try {
    return await readHealth("/api/health/detail");
  } catch (error) {
    const forbidden = error instanceof ApiRequestError && error.status === 403;
    return { ...(await readHealth("/api/health")), publicOnly: forbidden ? "forbidden" : "failed" };
  }
}

export async function loadHomeRoutines(): Promise<RoutineRecord[]> {
  const data = await request("/api/routines", { suppressErrorToast: true }, "RoutineListResponse");
  return data.routines ?? [];
}

export function nextRoutineRead(rows: RoutineRecord[], now: number): number {
  return rows.reduce((next, row) => {
    const at = routineOverdueAt(row);
    return at !== null && at > now && !row.overdue_reason ? Math.min(next, at) : next;
  }, Infinity);
}

const rateLimitsResponse = z.object({
  providers: z.array(z.object({
    provider: z.string(), profile_id: z.string().optional(), source_profile_id: z.string().nullish(), stale: z.boolean(), fetched_at: z.number().nullish(),
    unsupported: z.boolean().optional(), reason: z.string().nullish(),
    buckets: z.array(z.object({
      name: z.string(), limit: z.number(), used: z.number().nullable(), remaining: z.number().nullable(),
      reset: z.number().nullable(), utilization: z.number().nullish(),
    })),
  })).optional(),
});
export type RateLimitsInput = WireInput<typeof rateLimitsResponse, Wire.RateLimitsResponse>;

export async function loadHomeUsage(): Promise<RawUsageProvider[]> {
  const data = await request("/api/rate-limits", { suppressErrorToast: true }, rateLimitsResponse);
  return data.providers ?? [];
}

const idleCleanupSchema = z.object({
  hosted_terminated: z.boolean().optional(),
  session_row_disconnected: z.boolean().optional(),
  preserved_reason: z.string().optional(),
});

export async function cleanupStaleIdleSession(
  sessionKey: string,
): Promise<{ disconnected: boolean; reason?: string }> {
  if (!sessionKey.trim()) throw new Error("Session key unavailable");
  const res = await request(
    `/api/sessions/${encodeURIComponent(sessionKey)}/idle-cleanup`,
    { method: "POST", body: JSON.stringify({}), maxRetries: 0, suppressErrorToast: true },
    idleCleanupSchema,
  );
  return { disconnected: res.hosted_terminated === true && res.session_row_disconnected === true,
    reason: res.preserved_reason };
}

export { stopAgentTurn, stoppedCommands, type StopAgentTurnResponse } from "../../api/agentActivity";

export async function loadAgentTurns(ids: string[]): Promise<Map<string, HomeTurn>> {
  const reads = await Promise.allSettled(ids.map((id) => getAgentTurn(id, { suppressErrorToast: true })));
  return new Map(reads.flatMap((read, index) => (read.status === "fulfilled" ? [[ids[index], read.value] as const] : [])));
}

interface AgentTurnSource {
  turns: Map<string, HomeTurn>;
  watched: ReadonlySet<string>;
}

const AgentTurnsContext = createContext<AgentTurnSource | null>(null);

export function AgentTurnsProvider({ turns, watched, children }: {
  turns: Map<string, HomeTurn>;
  watched: readonly string[];
  children: ReactNode;
}) {
  const value = useMemo<AgentTurnSource>(() => ({ turns, watched: new Set(watched) }), [turns, watched]);
  return createElement(AgentTurnsContext.Provider, { value }, children);
}

interface HeardTool {
  agentId: string;
  turnId: string;
  tool: RunningTool;
  at: number;
  reread?: boolean;
}

export function useAgentTurns(ids: string[]): Map<string, HomeTurn> {
  const source = useContext(AgentTurnsContext);
  const idsKey = ids.join("|");
  const key = (source ? ids.filter((id) => !source.watched.has(id)) : ids).join("|");
  const [turns, setTurns] = useState<Map<string, HomeTurn>>(() => new Map());
  const wanted = useRef<string[]>([]);
  const generation = useRef(new Map<string, number>());
  const alive = useRef(true);
  const tools = useRef(new Map<string, HeardTool>());
  const heard = useRef(0);
  const rereads = useRef(new Map<string, Paced>());
  const withTool = useRef((id: string, turn: HomeTurn): HomeTurn => {
    if (turn.session_key && turn.status !== "idle") {
      const own = tools.current.get(turn.session_key);
      return { ...turn, live_tool: own?.reread ? turn.live_tool : own?.tool };
    }
    const [latest] = [...tools.current].filter(([, { agentId }]) => agentId === id).sort(([, a], [, b]) => b.at - a.at);
    if (!latest) return { ...turn, live_tool: undefined };
    return { status: "working", started_at: null, updated_at: null, provider: null, current_tool_line: null, session_key: latest[0], live_tool: latest[1].tool };
  });
  const read = useRef((targets: string[]) => {
    if (targets.length === 0) return;
    const heardBefore = heard.current;
    const sent = targets.map((id) => {
      const next = (generation.current.get(id) ?? 0) + 1;
      generation.current.set(id, next);
      return next;
    });
    void loadAgentTurns(targets).then((answer) => {
      const fresh = targets.filter((id, index) => generation.current.get(id) === sent[index]);
      if (!alive.current || fresh.length === 0) return;
      for (const [session, known] of tools.current) {
        const turn = fresh.includes(known.agentId) ? answer.get(known.agentId) : undefined;
        if (!turn || known.at > heardBefore) continue;
        if (turn.status === "idle") tools.current.delete(session);
        else if (turn.session_key === session) known.reread = true;
      }
      setTurns((previous) => {
        const merged = new Map([...previous].filter(([id]) => !fresh.includes(id)));
        for (const id of fresh) if (answer.has(id)) merged.set(id, withTool.current(id, answer.get(id)!));
        return new Map([...merged].filter(([id]) => wanted.current.includes(id)));
      });
    });
  });
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  useEffect(() => {
    const next = key ? key.split("|") : [];
    const started = next.filter((id) => !wanted.current.includes(id));
    wanted.current = next;
    for (const [session, { agentId }] of tools.current) if (!next.includes(agentId)) tools.current.delete(session);
    setTurns((previous) => new Map([...previous].filter(([id]) => next.includes(id))));
    for (const [id, pending] of rereads.current) {
      if (next.includes(id) && !started.includes(id)) continue;
      pending.cancel();
      rereads.current.delete(id);
    }
    read.current(started);
  }, [key]);
  useEffect(() => {
    const pacing = rereads.current;
    const reread = (id: string) => {
      if (!wanted.current.includes(id)) return;
      if (!pacing.has(id)) pacing.set(id, paced(() => { if (wanted.current.includes(id)) read.current([id]); }, TURN_READ_GAP_MS, Date.now()));
      pacing.get(id)!.request();
    };
    const stop = onLiveSignal((signal) => {
      if (signal.kind !== "changed") {
        wanted.current.forEach(reread);
        return;
      }
      const { topic, id, hint } = signal.change;
      if (topic === "agent") {
        reread(id);
        const ended = hint && "working" in hint && hint.session?.active === false ? hint.session.key : null;
        if (!ended) return;
        tools.current.delete(ended);
        setTurns((previous) => {
          const turn = previous.get(id);
          return turn?.session_key === ended ? new Map(previous).set(id, withTool.current(id, { ...turn, status: "idle" })) : previous;
        });
        return;
      }
      if (topic !== "turn" || !hint || !("agent_id" in hint) || !hint.agent_id) return;
      const { agent_id: agentId, session_key: session, tool, running } = hint;
      if (tool && session) {
        if (!wanted.current.includes(agentId)) return;
        tools.current.set(session, { agentId, turnId: id, tool, at: ++heard.current });
      } else {
        reread(agentId);
        if (running) return;
        for (const [key, { turnId }] of tools.current) if (turnId === id) tools.current.delete(key);
      }
      setTurns((previous) => {
        const turn = previous.get(agentId);
        return turn ? new Map(previous).set(agentId, withTool.current(agentId, turn)) : previous;
      });
    });
    return () => {
      stop();
      for (const pending of pacing.values()) pending.cancel();
      pacing.clear();
    };
  }, []);
  return useMemo(() => {
    if (!source) return turns;
    const merged = new Map<string, HomeTurn>();
    for (const id of idsKey ? idsKey.split("|") : []) {
      const turn = source.watched.has(id) ? source.turns.get(id) : turns.get(id);
      if (turn) merged.set(id, turn);
    }
    return merged;
  }, [source, turns, idsKey]);
}

export function loadRuntimeConfig(): Promise<RuntimeConfigResponse> {
  return request("/api/settings/runtime-config", { suppressErrorToast: true }, "RuntimeConfigResponse");
}

export async function loadHomeMemento(agents: ReadonlyArray<Agent> = []): Promise<HomeMementoStatus | null> {
  const targets = auditAgents(agents.filter((agent) => !agent.id.startsWith("dispatched:"))).slice(0, 2);
  for (const target of targets) {
    const provider = defaultAuditProvider(target);
    if (!provider) continue;
    try {
      const data = await getAgentAnchors(target.id, provider);
      const status = data?.memento?.status;
      if (status === "connected") return { connected: true, status: "connected" };
      if (status === "disconnected") return { connected: false, status: "disconnected" };
      if (status === "unconfigured") return { connected: false, status: "unconfigured" };
      if (status === "unknown") return null;
    } catch {
    }
  }
  try {
    const response = await request("/api/settings/operator-connectors", { suppressErrorToast: true }, "OptionalConnectorsResponse");
    const connector = response.connectors?.find((item) => /memento/i.test(item.id ?? ""));
    if (!connector) return null;
    if (connector.state === "ready") return { connected: true, status: "connected" };
    if (connector.state === "skipped" || connector.state === "missing_config") {
      return { connected: false, status: "unconfigured" };
    }
    return { connected: false, status: "disconnected" };
  } catch {
    return null;
  }
}
