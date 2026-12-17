import { z } from "zod";
import { routingDecisionTraceSchema } from "../types/routingDecision";
import type { RawSessionInput } from "../contexts/session-overlay";
import type { DispatchedSession, DispatchedSessionStatus } from "../types";
import { parsePgTimestamp } from "../lib/pgTimestamp";
import type { CronJob, AgentSkillsResponse as AgentSkillsWire, AgentSkillView, DashboardOkResponse } from "./generated/dashboardResponses";
import { generatedResponse, readCachedSnapshot, request, requestUnchecked, type CachedApiSnapshot, type RequestOptions } from "./httpClient";

function displaySessionStatus(status: string): DispatchedSessionStatus {
  switch (status) {
    case "turn_active":
    case "awaiting_bg":
    case "awaiting_user":
    case "idle":
    case "disconnected":
    case "aborted":
    case "working":
      return status;
    default:
      return "disconnected";
  }
}

export async function getDispatchedSessions(
  view: boolean | "live" = false,
  opts?: Pick<RequestOptions, "suppressErrorToast" | "maxRetries" | "signal" | "shareInflight">,
): Promise<DispatchedSession[]> {
  const q = view === "live" ? "?view=live" : view ? "?includeMerged=1" : "";
  const data = await request(
    `/api/dispatched-sessions${q}`,
    opts,
    generatedResponse("DispatchedSessionListResponse"),
  );
  return data.sessions.map((session) => ({
    ...session,
    session_key: session.session_key ?? "",
    status: displaySessionStatus(session.status),
    connected_at: session.connected_at ?? 0,
    last_seen_at: parsePgTimestamp(session.last_seen_at),
  }));
}

export async function assignDispatchedSession(
  id: string,
  patch: Partial<DispatchedSession>,
): Promise<DashboardOkResponse> {
  return request(`/api/dispatched-sessions/${id}`, {
    method: "PATCH",
    body: JSON.stringify(patch),
  }, generatedResponse("DashboardOkResponse"));
}

// ── Agent Cron Jobs ──

export type { CronJob };
export type CronSchedule = CronJob["schedule"];
export type CronJobState = CronJob["state"];

export async function getAgentCron(agentId: string): Promise<CronJob[]> {
  const data = await request(
    `/api/agents/${agentId}/cron`, undefined, generatedResponse("CronJobsResponse"),
  );
  return data.jobs;
}

export async function getAgentDispatchedSessions(
  agentId: string,
  opts?: Pick<RequestOptions, "suppressErrorToast" | "maxRetries" | "signal" | "shareInflight">,
): Promise<RawSessionInput[]> {
  const data = await request(
    `/api/agents/${agentId}/dispatched-sessions`,
    opts, generatedResponse("AgentDispatchedSessionsResponse"),
  );
  return data.sessions.map((session) => ({
    ...session,
    id: String(session.id),
    session_key: session.session_key ?? "",
    status: displaySessionStatus(session.status),
  }));
}

const measurement = z.int().nonnegative().nullish().catch(undefined);
const eventSchema = z.object({
  kind: z.enum(["user", "assistant", "thinking", "tool_use", "tool_result", "result", "error", "task", "system"]).catch("system"),
  tool_name: z.string().nullish(),
  summary: z.string().nullish(),
  content: z.string().nullish().transform((value) => value ?? ""),
  status: z.string().nullish(),
  is_error: z.boolean().nullish().transform((value) => value ?? false),
  span_id: z.string().nullish(),
  parent_span_id: z.string().nullish(),
  offset_ms: measurement,
  exec_ms: measurement,
  tokens: measurement,
  queued_ms: measurement,
  waiting_ms: measurement,
});
const transcriptSchema = z.object({
  id: z.number(),
  turn_id: z.string(),
  session_key: z.string().nullable(),
  channel_id: z.string().nullable(),
  agent_id: z.string().nullable(),
  provider: z.string().nullable(),
  dispatch_id: z.string().nullable(),
  kanban_card_id: z.string().nullable(),
  dispatch_title: z.string().nullable(),
  card_title: z.string().nullable(),
  github_issue_number: z.number().nullable(),
  user_message: z.string(),
  assistant_message: z.string(),
  model: z.string().nullish(),
  cost_usd: z.number().nonnegative().nullish(),
  parent_turn_id: z.string().nullish(),
  child_turn_ids: z.array(z.string()).nullish(),
  input_tokens: measurement,
  output_tokens: measurement,
  cache_create_tokens: measurement,
  cache_read_tokens: measurement,
  events: z.array(eventSchema),
  duration_ms: z.number().nullable(),
  created_at: z.string(),
});
const transcriptsResponse = z.object({ transcripts: z.array(transcriptSchema) });
export type SessionTranscriptEvent = z.infer<typeof eventSchema>;
export type SessionTranscriptEventKind = SessionTranscriptEvent["kind"];
export type SessionTranscript = z.infer<typeof transcriptSchema>;

export async function getAgentTranscripts(agentId: string, limit = 8): Promise<SessionTranscript[]> {
  const data = await request(
    `/api/agents/${encodeURIComponent(agentId)}/transcripts?limit=${limit}`, undefined, transcriptsResponse,
  );
  return data.transcripts;
}

export interface AgentTurnToolEvent {
  kind: "thinking" | "tool";
  status: "info" | "running" | "success" | "error";
  tool_name?: string | null;
  summary: string;
  line: string;
}

export interface AgentTurnState {
  agent_id: string;
  status: string;
  started_at: string | null;
  updated_at: string | null;
  recent_output: string | null;
  recent_output_source: string;
  session_key: string | null;
  tmux_session: string | null;
  provider: string | null;
  thread_channel_id: string | null;
  active_dispatch_id: string | null;
  last_heartbeat: string | null;
  current_tool_line: string | null;
  prev_tool_status: string | null;
  tool_events: AgentTurnToolEvent[];
  tool_count: number;
}

export async function getAgentTurn(
  agentId: string,
  opts?: RequestOptions,
): Promise<AgentTurnState> {
  return requestUnchecked(`/api/agents/${encodeURIComponent(agentId)}/turn`, opts);
}

export interface StopAgentTurnResponse {
  ok?: boolean;
  agent_id?: string;
  session_key?: string;
  status?: string;
  error?: string;
}

export function stopAgentTurn(agentId: string): Promise<StopAgentTurnResponse> {
  return requestUnchecked(
    `/api/agents/${encodeURIComponent(agentId)}/turn/stop`,
    { method: "POST", maxRetries: 0, suppressErrorToast: true },
  );
}

export function getAgentAnchors(
  agentId: string,
  provider: "claude" | "codex",
): Promise<{ memento?: { status?: string } }> {
  return requestUnchecked(
    `/api/agents/${encodeURIComponent(agentId)}/anchors?provider=${provider}`,
    { cache: "no-store", suppressErrorToast: true },
  );
}

// ── Agent Skills ──

export interface AgentSkill {
  name: string;
  description: string;
  shared: boolean;
}

export type AgentSkillsResponse = Omit<AgentSkillsWire, "skills" | "sharedSkills"> & {
  skills: AgentSkill[];
  sharedSkills: AgentSkill[];
};

export async function getAgentSkills(
  agentId: string,
): Promise<AgentSkillsResponse> {
  const data = await request(`/api/agents/${agentId}/skills`, undefined, generatedResponse("AgentSkillsResponse"));
  const skill = (row: AgentSkillView, shared: boolean): AgentSkill => ({
    name: row.name ?? row.id,
    description: row.description ?? "",
    shared,
  });
  return { ...data, skills: data.skills.map((row) => skill(row, false)), sharedSkills: data.sharedSkills.map((row) => skill(row, true)) };
}

// ── Agent Timeline ──

const timelineEventSchema = z.object({
  id: z.string(),
  source: z.enum(["session", "dispatch"]),
  type: z.string(),
  title: z.string().nullable(),
  status: z.string().nullable(),
  timestamp: z.number().nullable(),
  duration_ms: z.number().nullable(),
  detail: z.record(z.string(), z.unknown()).nullish(),
  decision_trace: routingDecisionTraceSchema.nullish(),
});
const timelineResponse = z.object({ events: z.array(timelineEventSchema) });
export type TimelineEvent = z.infer<typeof timelineEventSchema>;

export async function getAgentTimeline(agentId: string, limit = 30): Promise<TimelineEvent[]> {
  const data = await request(
    `/api/agents/${encodeURIComponent(agentId)}/timeline?limit=${limit}`, undefined, timelineResponse,
  );
  return data.events;
}

// ── Discord Bindings ──

export interface DiscordBinding {
  agentId: string;
  channelId: string;
  counterModelChannelId?: string;
  provider?: string;
  source?: string;
}

export async function getDiscordBindings(opts?: RequestOptions): Promise<DiscordBinding[]> {
  const data = await requestUnchecked<{ bindings: DiscordBinding[] }>(
    "/api/discord/bindings",
    opts,
  );
  return data.bindings;
}

export interface DiscordChannelInfo {
  id: string;
  guild_id?: string | null;
  name?: string | null;
  parent_id?: string | null;
  type?: number | null;
}

/** Channels outside the role map answer 403; every caller falls back to the raw id, so no toast. */
export async function getDiscordChannelInfo(
  channelId: string,
): Promise<DiscordChannelInfo> {
  return requestUnchecked(`/api/discord/channels/${channelId}`, { suppressErrorToast: true });
}

export interface GitHubRepoOption {
  nameWithOwner: string;
  updatedAt: string;
  isPrivate: boolean;
  viewerPermission?: string;
}

export interface GitHubReposResponse {
  viewer_login: string;
  repos: GitHubRepoOption[];
}

export function getCachedGitHubRepos(): CachedApiSnapshot<GitHubReposResponse> | null {
  return readCachedSnapshot<GitHubReposResponse>("/api/github-repos");
}

export async function getGitHubRepos(opts?: RequestOptions): Promise<GitHubReposResponse> {
  return requestUnchecked("/api/github-repos", opts);
}

// ── Cron Jobs (global) ──

export type CronJobGlobal = CronJob;

export async function getCronJobs(): Promise<CronJobGlobal[]> {
  const data = await request("/api/cron-jobs", undefined, generatedResponse("CronJobsResponse"));
  return data.jobs;
}
