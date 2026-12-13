import { z } from "zod";
import { request } from "./httpClient";
import { machineResourcesSchema } from "./machineResources";
import { sessionList } from "./sessionContracts";
import type { DispatchedSession } from "../types";

const readinessReport = z.object({ eligible: z.boolean(), reasons: z.array(z.string()) });
const nodeSchema = z.object({
  instance_id: z.string(), status: z.string().nullish(), effective_role: z.string().nullish(),
  hostname: z.string().nullish(),
  role: z.string().nullish(), process_id: z.number().int().nullish(),
  labels: z.array(z.string()).nullish(), api_base_url: z.string().nullish(),
  last_heartbeat_at: z.string().nullish(), started_at: z.string().nullish(),
  active_session_count: z.number().nullish(), active_dispatch_count: z.number().nullish(),
  execution_active: z.number().nullish(), execution_occupied: z.number().nullish(),
  capabilities: z.object({
    machine_resources: machineResourcesSchema.nullish().catch(null),
    execution_capacity: z.object({ version: z.literal(1), slots: z.number().int().positive() }).nullish(),
    execution_readiness: z.object({
      os: z.string(), arch: z.string(), runtime_profile: z.string(),
      observed_at_ms: z.number(), expires_at_ms: z.number(), backends: z.array(z.string()),
      providers: z.record(z.string(), z.object({
        cli_installed: z.boolean().optional(), cli_usable: z.boolean(),
        version: z.string().nullish(), failure: z.string().nullish(),
      })).optional(),
    }).nullish(),
  }).passthrough(),
  execution_readiness: z.object({ providers: z.record(z.string(), readinessReport) }).nullish(),
  forwarding_diagnostics: z.object({
    advertised: z.boolean(), configured: z.boolean(), reachability_verified: z.boolean(),
    trust_validated: z.boolean().optional(), reachability_status: z.string().optional(),
    expires_at_ms: z.number().optional(),
  }).nullish(),
});
const nodesSchema = z.object({
  cluster: z.object({
    enabled: z.boolean(), local_instance_id: z.string().nullish(),
    configured_role: z.string().nullish(),
    lease_ttl_secs: z.number().positive().nullish(),
    heartbeat_interval_secs: z.number().positive().nullish(),
  }),
  nodes: z.array(nodeSchema),
  session_owner_error: z.object({ code: z.string(), message: z.string() }).nullish(),
});
const outputSchema = z.object({
  recent_output: z.string(), backend: z.string(), available: z.boolean(),
  unavailable_reason: z.string().nullish(), output_format: z.string(), captured_at_ms: z.number(),
});
export type ClusterNode = z.infer<typeof nodeSchema>;
export type ClusterNodesResponse = z.infer<typeof nodesSchema>;
export type NodeSession = Pick<DispatchedSession, "id" | "session_key" | "instance_id" | "name" | "provider" | "status">;
export const getClusterNodes = (signal?: AbortSignal) => request("/api/cluster/nodes", {
  signal, cache: "no-store", suppressErrorToast: true, maxRetries: 0,
}, nodesSchema);
export async function getNodeSessions(signal?: AbortSignal): Promise<{ sessions: NodeSession[] }> {
  const data = await request("/api/dispatched-sessions", {
    signal, cache: "no-store", suppressErrorToast: true, maxRetries: 0,
  }, sessionList);
  return { sessions: data.sessions.filter((row) => row.session_key).map(
    ({ id, session_key, instance_id, name, provider, status }) => ({ id, session_key, instance_id, name, provider, status }),
  ) };
}
export const getNodeSessionOutput = (id: number | string, signal?: AbortSignal) => request(
  `/api/sessions/${encodeURIComponent(id)}/output?lines=100`,
  { signal, cache: "no-store", suppressErrorToast: true, maxRetries: 0 }, outputSchema,
);
export const stopNodeSession = (sessionKey: string) => request(
  `/api/sessions/${encodeURIComponent(sessionKey)}/force-kill`,
  { method: "POST", body: JSON.stringify({ retry: false, reason: "Stopped from cluster node panel" }), maxRetries: 0 },
);

export function nodeControlUnavailable(node: ClusterNode, localId: string | null | undefined, stale: boolean): string | null {
  if (stale) return "stale";
  if (node.status !== "online") return "offline";
  if (node.instance_id !== localId && !node.forwarding_diagnostics?.configured) return "forwarding";
  if (node.instance_id !== localId && (!node.forwarding_diagnostics?.reachability_verified
    || (node.forwarding_diagnostics.expires_at_ms ?? 0) <= Date.now())) return "unreachable";
  return null;
}
