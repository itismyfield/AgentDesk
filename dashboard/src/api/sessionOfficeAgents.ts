import type { Agent, AuditLogEntry } from "../types";
import { getDashboardSession } from "./dashboardAuth";
import { agentDetail, agentResult, agents, duplicateResult, setupResult, type AgentSetupResponse, type DuplicateAgentResponse } from "./agentContracts";
import { ApiRequestError, readCachedSnapshot, request, type CachedApiSnapshot, type RequestOptions } from "./httpClient";

export type { AgentSetupResponse };

// Auth
export async function getSession(): Promise<{
  ok: boolean;
  csrf_token: string;
}> {
  return getDashboardSession();
}

// ── Agents ──

export function getCachedAgents(): CachedApiSnapshot<Agent[]> | null {
  const cached = readCachedSnapshot<{ agents: Agent[] }>("/api/agents");
  if (!cached) return null;
  return {
    data: cached.data.agents,
    fetchedAt: cached.fetchedAt,
  };
}

export async function getAgents(opts?: RequestOptions): Promise<Agent[]> {
  return (await request("/api/agents", opts, agents)).agents;
}

export async function getAgent(id: string): Promise<Agent> {
  const data = await request(`/api/agents/${id}`, undefined, agentDetail);
  if ("error" in data) {
    throw new ApiRequestError(data.error, { status: 200, serverCode: data.code, body: data });
  }
  return data.agent;
}

export async function createAgent(agent: Partial<Agent>): Promise<Agent> {
  const data = await request("/api/agents", {
    method: "POST",
    body: JSON.stringify(agent),
  }, agentResult);
  return data.agent;
}

export async function updateAgent(
  id: string,
  patch: Partial<Agent> & {
    prompt_content?: string;
    auto_commit?: boolean;
    commit_message?: string;
    auth_profile?: string | null;
  },
): Promise<Agent> {
  const data = await request(`/api/agents/${id}`, {
    method: "PATCH",
    body: JSON.stringify(patch),
  }, agentResult);
  return data.agent;
}

export async function deleteAgent(id: string): Promise<void> {
  await request(`/api/agents/${id}`, { method: "DELETE" });
}

export interface AgentSetupRequest {
  agent_id: string;
  channel_id: string;
  provider?: string;
  prompt_template_path?: string;
  skills?: string[];
  dry_run?: boolean;
}

export async function setupAgent(
  body: AgentSetupRequest,
): Promise<AgentSetupResponse> {
  return request("/api/agents/setup", {
    method: "POST",
    body: JSON.stringify(body),
    timeoutMs: 60_000,
  }, setupResult);
}

export interface DuplicateAgentRequest {
  new_agent_id: string;
  channel_id: string;
  provider?: string;
  name?: string;
  name_ko?: string;
  skills?: string[];
  dry_run?: boolean;
}

export async function duplicateAgent(
  id: string,
  body: DuplicateAgentRequest,
): Promise<DuplicateAgentResponse> {
  const data = await request(`/api/agents/${id}/duplicate`, {
    method: "POST",
    body: JSON.stringify(body),
    timeoutMs: 60_000,
  }, duplicateResult);
  return { ...data.setup, agent: data.agent, new_agent_id: data.new_agent_id };
}

// ── Audit Logs ──

export async function getAuditLogs(
  limit = 20,
  filter?: { entityType?: string; entityId?: string; agentId?: string },
): Promise<AuditLogEntry[]> {
  const params = new URLSearchParams();
  params.set("limit", String(limit));
  if (filter?.entityType) params.set("entityType", filter.entityType);
  if (filter?.entityId) params.set("entityId", filter.entityId);
  if (filter?.agentId) params.set("agentId", filter.agentId);
  const data = await request<{ logs: AuditLogEntry[] }>(
    `/api/audit-logs?${params.toString()}`,
  );
  return data.logs;
}
