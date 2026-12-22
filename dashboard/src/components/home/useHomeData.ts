import { z } from "zod";
import { createContext, createElement, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { getAgentTurn } from "../../api/agentActivity";
import { getCampaigns } from "../../api/campaigns";
import { healthDetailBlocked, noteHealthDetailError } from "../../api/healthDetailAccess";
import type { RateLimitProviderPayload, ReconcileStaleTurnResponse } from "../../api/generated/dashboardResponses";
import { ApiRequestError, request } from "../../api/httpClient";
import type { WireInput } from "../../api/wireInput";
import type { RoutineRecord } from "../../api/routines";
import { publicHealth, type RuntimeConfigResponse } from "../../api/settingsRuntime";
import { isTestAgent } from "../../lib/agentHelpers";
import { pollWhileVisible } from "../../lib/pollWhileVisible";
import type { Agent } from "../../types";
import {
  summarizeCampaign,
  type HomeHealth,
  type HomeLegacySummary,
  type HomeMementoStatus,
  type HomeTurn,
  type RawUsageProvider,
  type SourceState,
} from "./homeModel";

export interface Loaded<T> {
  data: T | null;
  /** The latest read failed; `data` still holds the last answer, if any. */
  failed: boolean;
  /** Wall-clock ms of the last successful read. */
  at: number | null;
}

/** Reads on mount and again every `intervalMs` while the page is visible. `load` must be stable.
 * Once a newer read settles, an older one cannot overwrite it. `enabled` skips the read when a parent already supplies the value. */
export function usePolled<T>(load: () => Promise<T>, intervalMs: number, enabled = true): Loaded<T> {
  const [state, setState] = useState<Loaded<T>>({ data: null, failed: false, at: null });
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    let generation = 0;
    // The newest read that has settled wins. An older read can still paint until that happens,
    // so a retry that finishes first is kept, and a late failure cannot wipe a newer success.
    let settled = 0;
    const run = () => {
      const requestId = ++generation;
      const finish = (apply: () => void) => {
        if (!active || requestId < settled) return;
        settled = requestId;
        apply();
      };
      load()
        .then((data) => finish(() => setState({ data, failed: false, at: Date.now() })))
        .catch(() => finish(() => setState((previous) => ({ ...previous, failed: true }))));
    };
    run();
    const stop = pollWhileVisible(run, intervalMs);
    return () => { active = false; stop(); };
  }, [load, intervalMs, enabled]);
  return state;
}

export interface HomeCampaigns {
  legacy: HomeLegacySummary[];
}

export async function loadHomeCampaigns(): Promise<HomeCampaigns> {
  const { campaigns } = await getCampaigns();
  return { legacy: campaigns.map(summarizeCampaign) };
}

export function campaignTodoSource({ data, failed }: Loaded<HomeCampaigns>): SourceState {
  return failed ? "failed" : data ? "ok" : "loading";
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

/** Explicit fresh read of `GET /api/health/detail` when the operator expands degraded server reasons. */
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

const usageBucket = z.object({
  name: z.string(), limit: z.number(), used: z.number().nullable(), remaining: z.number().nullable(),
  reset: z.number().nullable(), utilization: z.number().nullish(),
});
const usageResponse = z.object({
  providers: z.array(z.object({
    provider: z.string(), profile_id: z.string().optional(), stale: z.boolean(), fetched_at: z.number().nullish(),
    unsupported: z.boolean().optional(), reason: z.string().nullish(),
    buckets: z.array(usageBucket),
  })).optional(),
});
type StoredUsageProvider = Omit<RateLimitProviderPayload, "buckets"> & { buckets: z.input<typeof usageBucket>[] };
export type RateLimitsInput = WireInput<typeof usageResponse, { providers: StoredUsageProvider[] }>;

export async function loadHomeUsage(): Promise<RawUsageProvider[]> {
  const data = await request("/api/rate-limits", { suppressErrorToast: true }, usageResponse);
  return data.providers ?? [];
}

export type { ReconcileStaleTurnResponse };

export function reconcileStaleSessionTurn(sessionKey: string): Promise<ReconcileStaleTurnResponse> {
  if (!sessionKey.trim()) return Promise.reject(new Error("Session key unavailable"));
  return request(
    `/api/sessions/${encodeURIComponent(sessionKey)}/reconcile-stale-turn`,
    { method: "POST", maxRetries: 0, suppressErrorToast: true },
    "ReconcileStaleTurnResponse",
  );
}

const killTmuxSchema = z.object({
  ok: z.boolean().optional(),
  tmux_killed: z.boolean().optional(),
  tmux_was_alive: z.boolean().nullable().optional(),
  session_row_disconnected: z.boolean().optional(),
  preserved_reason: z.string().optional(),
  reason: z.string().optional(),
});

export type KillTmuxSessionResponse = z.infer<typeof killTmuxSchema>;

/** Disconnects an idle session whose tmux is gone (or kills an idle tmux first), preserving resume selectors. */
export async function cleanupStaleIdleSession(
  sessionKey: string,
): Promise<{ disconnected: boolean; reason?: string }> {
  if (!sessionKey.trim()) throw new Error("Session key unavailable");
  const path = `/api/sessions/${encodeURIComponent(sessionKey)}/kill-tmux`;
  const opts = {
    method: "POST",
    body: JSON.stringify({ reason: "manual: dashboard stale session cleanup" }),
    maxRetries: 0,
    suppressErrorToast: true,
  };
  let res = await request(path, opts, killTmuxSchema);
  if (res.ok && res.tmux_killed && !res.session_row_disconnected) {
    res = await request(path, opts, killTmuxSchema);
  }
  return {
    disconnected: Boolean(res.session_row_disconnected),
    reason: res.preserved_reason ?? res.reason,
  };
}

export { stopAgentTurn, type StopAgentTurnResponse } from "../../api/agentActivity";

/** Live turns of the given agents; an agent whose read fails is left out and keeps its plain cell. */
export async function loadAgentTurns(ids: string[]): Promise<Map<string, HomeTurn>> {
  const reads = await Promise.allSettled(ids.map((id) => getAgentTurn(id, { suppressErrorToast: true })));
  return new Map(reads.flatMap((read, index) => (read.status === "fulfilled" ? [[ids[index], read.value] as const] : [])));
}

interface AgentTurnSource {
  turns: Map<string, HomeTurn>;
  watched: ReadonlySet<string>;
}

const AgentTurnsContext = createContext<AgentTurnSource | null>(null);

/** Shell-level turn poll. Descendants reuse it instead of reading the same agents again. */
export function AgentTurnsProvider({ turns, watched, children }: {
  turns: Map<string, HomeTurn>;
  watched: readonly string[];
  children: ReactNode;
}) {
  const value = useMemo<AgentTurnSource>(() => ({ turns, watched: new Set(watched) }), [turns, watched]);
  return createElement(AgentTurnsContext.Provider, { value }, children);
}

/** Turns of the working agents, cached per agent: one that starts working is read at once and the rest keep the polling cycle.
 * Inside `AgentTurnsProvider`, ids the provider already watches are not read again. */
export function useAgentTurns(ids: string[], intervalMs = 30_000): Map<string, HomeTurn> {
  const source = useContext(AgentTurnsContext);
  const idsKey = ids.join("|");
  const key = (source ? ids.filter((id) => !source.watched.has(id)) : ids).join("|");
  const [turns, setTurns] = useState<Map<string, HomeTurn>>(() => new Map());
  const wanted = useRef<string[]>([]);
  const generation = useRef(new Map<string, number>());
  const alive = useRef(true);
  const read = useRef((targets: string[]) => {
    if (targets.length === 0) return;
    const sent = targets.map((id) => {
      const next = (generation.current.get(id) ?? 0) + 1;
      generation.current.set(id, next);
      return next;
    });
    void loadAgentTurns(targets).then((answer) => {
      const fresh = targets.filter((id, index) => generation.current.get(id) === sent[index]);
      if (!alive.current || fresh.length === 0) return;
      setTurns((previous) => {
        const merged = new Map([...previous].filter(([id]) => !fresh.includes(id)));
        for (const id of fresh) if (answer.has(id)) merged.set(id, answer.get(id)!);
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
    setTurns((previous) => new Map([...previous].filter(([id]) => next.includes(id))));
    read.current(started);
  }, [key]);
  useEffect(() => pollWhileVisible(() => read.current(wanted.current), intervalMs), [intervalMs]);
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

function pickBoundAuditTargets(agents: ReadonlyArray<Agent>): Array<{ id: string; provider: "claude" | "codex" }> {
  const real = agents.filter((agent) => !agent.id.startsWith("dispatched:"));
  const ordered = [...real.filter((agent) => !isTestAgent(agent)), ...real.filter(isTestAgent)];
  const targets: Array<{ id: string; provider: "claude" | "codex" }> = [];
  for (const agent of ordered) {
    if (agent.discord_channel_cc?.trim()) targets.push({ id: agent.id, provider: "claude" });
    else if (agent.discord_channel_cdx?.trim() || agent.discord_channel_alt?.trim()) targets.push({ id: agent.id, provider: "codex" });
    else if (agent.discord_channel_id?.trim()) targets.push({ id: agent.id, provider: agent.cli_provider === "codex" ? "codex" : "claude" });
  }
  return targets;
}

/** Reads live Memento backend status via anchor audit snapshot or operator connectors. */
export async function loadHomeMemento(agents: ReadonlyArray<Agent> = []): Promise<HomeMementoStatus | null> {
  for (const target of pickBoundAuditTargets(agents).slice(0, 2)) {
    try {
      const data = await request(
        `/api/agents/${encodeURIComponent(target.id)}/anchors?provider=${target.provider}`,
        { cache: "no-store", suppressErrorToast: true }, "AgentAnchorsResponse",
      );
      const status = data.memento.status;
      if (status === "connected") return { connected: true, status: "connected" };
      if (status === "disconnected") return { connected: false, status: "disconnected" };
      if (status === "unconfigured") return { connected: false, status: "unconfigured" };
      if (status === "unknown") return null;
    } catch {
      // Try next bound target or fall back to operator connectors.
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
