import { z } from "zod";
import { request } from "./httpClient";
import { machineResourcesSchema } from "./machineResources";

const providerCheck = z.strictObject({
  cli_installed: z.boolean(), cli_usable: z.boolean(),
  version: z.string().max(32).regex(/^\d+\.\d+\.\d+$/).nullable(),
  credential_present: z.boolean().nullable(),
  failure: z.enum(["cli_missing", "cli_unavailable", "cli_timeout", "credentials_missing"]).nullable(),
});
const providerObservation = z.strictObject({
  observed_at_ms: z.number().int().positive(), expires_at_ms: z.number().int().positive(),
  providers: z.partialRecord(z.enum(["claude", "codex", "antigravity"]), providerCheck),
}).refine(value => value.expires_at_ms - value.observed_at_ms === 120_000 && Object.keys(value.providers).length > 0);
export type ProviderObservation = z.infer<typeof providerObservation>;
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
    running_build: z.object({ boot_id: z.string().nullish() }).passthrough().nullish().catch(null),
    machine_resources: machineResourcesSchema.nullish().catch(null),
    execution_capacity: z.object({ version: z.literal(1), slots: z.number().int().positive() }).nullish(),
    execution_readiness: z.object({
      boot_id: z.string().nullish(), os: z.string(), arch: z.string(), runtime_profile: z.string(),
      observed_at_ms: z.number(), expires_at_ms: z.number(), backends: z.array(z.string()),
      providers: z.record(z.string(), z.object({
        cli_installed: z.boolean().optional(), cli_usable: z.boolean(),
        version: z.string().nullish(), failure: z.string().nullish(),
      })).optional(),
    }).nullish(),
  }).passthrough(),
  provider_readiness: providerObservation.nullish().catch(null),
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
export const clusterJoinId = z.string().regex(/^[a-zA-Z0-9._-]{1,255}$/);
export const clusterJoinOrigin = z.string().regex(/^https?:\/\/(?:[a-z0-9.-]+|\[[a-f0-9:]+\])(?::[0-9]+)?$/).refine(value => {
  try {
    const url = new URL(value);
    if (url.origin !== value) return false;
    const host = url.hostname;
    const v4 = /^100\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/.exec(host);
    const mapped = /^\[::ffff:([a-f0-9]{1,4}):[a-f0-9]{1,4}\]$/.exec(host);
    const subnet = mapped ? Number.parseInt(mapped[1], 16) - 0x6400 : Number(v4?.[1]);
    return /^[a-z0-9-]{1,63}\.[a-z0-9-]{1,63}\.ts\.net$/.test(host)
      || host.startsWith("[fd7a:115c:a1e0:")
      || (subnet >= 64 && subnet <= 127);
  } catch { return false; }
});
const joinInstructions = z.discriminatedUnion("status", [
  z.strictObject({
    status: z.literal("ready"),
    hub_instance_id: clusterJoinId,
    hub_tailnet_origin: clusterJoinOrigin,
    postgres: z.strictObject({
      host: z.string().regex(/^[a-zA-Z0-9._:-]{1,255}$/),
      port: z.number().int().min(1).max(65_535), database: clusterJoinId,
    }),
    trusted_forward_origin: clusterJoinOrigin,
  }),
  z.strictObject({ status: z.literal("cluster_disabled") }),
  z.strictObject({ status: z.literal("hub_unavailable") }),
  z.strictObject({ status: z.literal("tailnet_origin_unavailable") }),
  z.strictObject({ status: z.literal("postgres_target_unavailable") }),
]).refine(value => value.status !== "ready" || value.hub_tailnet_origin === value.trusted_forward_origin);
const sessionSchema = z.object({
  id: z.union([z.number(), z.string()]), session_key: z.string(),
  instance_id: z.string().nullish(), name: z.string().nullish(), provider: z.string(), status: z.string(),
});
const outputSchema = z.object({
  recent_output: z.string(), backend: z.string(), available: z.boolean(),
  unavailable_reason: z.string().nullish(), output_format: z.string(), captured_at_ms: z.number(),
});
export type ClusterJoinInstructions = z.infer<typeof joinInstructions>;
export type ClusterNode = z.infer<typeof nodeSchema>;
export type ClusterNodesResponse = z.infer<typeof nodesSchema>;
export type NodeSession = z.infer<typeof sessionSchema>;
export const getClusterNodes = (signal?: AbortSignal) => request("/api/cluster/nodes", {
  signal, cache: "no-store", suppressErrorToast: true, maxRetries: 0,
}, nodesSchema);
export const getClusterJoinInstructions = (signal?: AbortSignal) => request("/api/cluster/join-instructions", {
  signal, cache: "no-store", suppressErrorToast: true, maxRetries: 0,
}, joinInstructions);
export const probeNodeBoot = (node: ClusterNode) =>
  node.capabilities.running_build?.boot_id ?? node.capabilities.execution_readiness?.boot_id;
export const probeClusterNode = (node: ClusterNode, signal: AbortSignal) => {
  const boot = probeNodeBoot(node);
  return request(`/api/cluster/nodes/${encodeURIComponent(node.instance_id)}/probe`, {
    method: "POST", signal, cache: "no-store", suppressErrorToast: true, maxRetries: 0,
    headers: boot ? { "x-agentdesk-probe-boot": boot } : undefined,
  }, providerObservation.refine(value => value.expires_at_ms > Date.now() && value.observed_at_ms <= Date.now() + 5_000));
};
export const getNodeSessions = (signal?: AbortSignal) => request("/api/dispatched-sessions", {
  signal, cache: "no-store", suppressErrorToast: true, maxRetries: 0,
}, z.object({ sessions: z.array(sessionSchema) }));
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
