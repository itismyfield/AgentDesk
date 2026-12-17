import { z } from "zod";
import { routingDecisionTraceSchema } from "../types/routingDecision";
import { parsePgTimestamp } from "../lib/pgTimestamp";
import type { Agent, AuditLogEntry } from "../types";
import type { AgentDetail, AgentListResponse } from "./generated/dashboardResponses";
import { getDashboardSession } from "./dashboardAuth";
import { generatedResponse, readCachedSnapshot, request, requestUnchecked, type CachedApiSnapshot, type RequestOptions } from "./httpClient";

function normalizeAgent(agent: AgentDetail): Agent {
  return { ...normalizeListedAgent(agent), prompt_path: agent.prompt_path, prompt_content: agent.prompt_content };
}

function normalizeListedAgent(agent: AgentListResponse["agents"][number]): Agent {
  const { cli_provider, status, created_at, ...fields } = agent;
  const provider = cli_provider === "claude" || cli_provider === "codex" ||
    cli_provider === "gemini" || cli_provider === "copilot" ||
    cli_provider === "antigravity" || cli_provider === "api" ? cli_provider : undefined;
  return {
    ...fields,
    name_ko: agent.name_ko ?? agent.name,
    avatar_emoji: agent.avatar_emoji ?? "",
    cli_provider: provider,
    status: status === "idle" || status === "working" || status === "break" ? status : "offline",
    created_at: parsePgTimestamp(created_at) ?? 0,
  };
}

// Auth
export async function getSession(): Promise<{
  ok: boolean;
  csrf_token: string;
}> {
  return getDashboardSession();
}

// ── Agents ──

export function getCachedAgents(): CachedApiSnapshot<Agent[]> | null {
  const cached = readCachedSnapshot<AgentListResponse>("/api/agents");
  if (!cached) return null;
  return {
    data: cached.data.agents.map(normalizeListedAgent),
    fetchedAt: cached.fetchedAt,
  };
}

export async function getAgents(opts?: RequestOptions): Promise<Agent[]> {
  const data = await request("/api/agents", opts, generatedResponse("AgentListResponse"));
  return data.agents.map(normalizeListedAgent);
}

export async function getAgent(id: string): Promise<Agent> {
  const data = await request(`/api/agents/${id}`, undefined, generatedResponse("AgentDetailResponse"));
  return normalizeAgent(data.agent);
}

export async function createAgent(agent: Partial<Agent>): Promise<Agent> {
  const data = await request("/api/agents", {
    method: "POST",
    body: JSON.stringify(agent),
  }, generatedResponse("AgentDetailResponse"));
  return normalizeAgent(data.agent);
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
  }, generatedResponse("AgentUpdateResponse"));
  return normalizeAgent(data.agent);
}

export async function deleteAgent(id: string): Promise<void> {
  await request(`/api/agents/${id}`, { method: "DELETE" }, generatedResponse("DashboardOkResponse"));
}

export interface AgentSetupRequest {
  agent_id: string;
  channel_id: string;
  provider?: string;
  prompt_template_path?: string;
  skills?: string[];
  dry_run?: boolean;
}

export interface AgentSetupResponse {
  ok?: boolean;
  dry_run?: boolean;
  agent_id?: string;
  role_id?: string;
  channel_id?: string;
  provider?: string;
  steps?: Array<{ name?: string; status?: string; detail?: string }>;
  errors?: Array<{ step?: string; message: string; kind?: string }>;
  warnings?: string[];
  rollback?: unknown;
}

export async function setupAgent(
  body: AgentSetupRequest,
): Promise<AgentSetupResponse> {
  return requestUnchecked("/api/agents/setup", {
    method: "POST",
    body: JSON.stringify(body),
    timeoutMs: 60_000,
  });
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
): Promise<AgentSetupResponse & { agent?: Agent }> {
  const data = await requestUnchecked<AgentSetupResponse & { agent?: Agent }>(
    `/api/agents/${id}/duplicate`,
    {
      method: "POST",
      body: JSON.stringify(body),
      timeoutMs: 60_000,
    },
  );
  if (data.agent) {
    return { ...data, agent: { ...data.agent, name_ko: data.agent.name_ko ?? data.agent.name, avatar_emoji: data.agent.avatar_emoji ?? "" } };
  }
  return data;
}

// ── Audit Logs ──

const auditLogsResponse = z.object({
  logs: z.array(z.object({
    id: z.string(),
    actor: z.string(),
    action: z.string(),
    entity_type: z.string(),
    entity_id: z.string(),
    summary: z.string(),
    metadata: z.record(z.string(), z.unknown()).nullish(),
    decision_trace: routingDecisionTraceSchema.nullish(),
    created_at: z.number(),
    card_title: z.string().nullish(),
    card_issue_number: z.number().nullish(),
    card_issue_url: z.string().nullish(),
    card_assigned_agent_id: z.string().nullish(),
  })),
});

export async function getAuditLogs(
  limit = 20,
  filter?: { entityType?: string; entityId?: string; agentId?: string },
): Promise<AuditLogEntry[]> {
  const params = new URLSearchParams();
  params.set("limit", String(limit));
  if (filter?.entityType) params.set("entityType", filter.entityType);
  if (filter?.entityId) params.set("entityId", filter.entityId);
  if (filter?.agentId) params.set("agentId", filter.agentId);
  const data = await request(`/api/audit-logs?${params.toString()}`, undefined, auditLogsResponse);
  return data.logs;
}
