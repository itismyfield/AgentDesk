import { z } from "zod";
import { routingDecisionTraceSchema } from "../types/routingDecision";
import type { DispatchedSession, DispatchedSessionStatus } from "../types";
import { parsePgTimestamp } from "../lib/pgTimestamp";
import { readCachedSnapshot, request, requestUnchecked, type CachedApiSnapshot, type RequestOptions } from "./httpClient";

const stoppedTurn = z.object({
  ok: z.boolean(), agent_id: z.string().optional(), session_key: z.string().optional(),
  status: z.string().optional(), error: z.string().optional(),
});
export type StopAgentTurnResponse = z.infer<typeof stoppedTurn>;

export function stopAgentTurn(agentId: string): Promise<StopAgentTurnResponse> {
  return request(
    `/api/agents/${encodeURIComponent(agentId)}/turn/stop`,
    { method: "POST", maxRetries: 0, suppressErrorToast: true }, stoppedTurn,
  );
}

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
    "DispatchedSessionListResponse",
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
): Promise<DispatchedSession> {
  return requestUnchecked(`/api/dispatched-sessions/${id}`, {
    method: "PATCH",
    body: JSON.stringify(patch),
  });
}

// ── Agent Cron Jobs ──

export interface CronSchedule {
  kind: "every" | "cron" | "at";
  everyMs?: number;
  cron?: string;
  atMs?: number;
}

export interface CronJobState {
  lastStatus?: string;
  lastRunAtMs?: number;
  lastDurationMs?: number;
  nextRunAtMs?: number;
}

export interface CronJob {
  id: string;
  name: string;
  description_ko?: string;
  enabled: boolean;
  schedule: CronSchedule;
  state?: CronJobState;
}

export async function getAgentCron(agentId: string): Promise<CronJob[]> {
  const data = await requestUnchecked<{ jobs: CronJob[] }>(
    `/api/agents/${agentId}/cron`,
  );
  return data.jobs;
}

export async function getAgentDispatchedSessions(
  agentId: string,
  opts?: Pick<RequestOptions, "suppressErrorToast" | "maxRetries" | "signal" | "shareInflight">,
): Promise<DispatchedSession[]> {
  const data = await requestUnchecked<{ sessions: DispatchedSession[] }>(
    `/api/agents/${agentId}/dispatched-sessions`,
    opts,
  );
  return data.sessions;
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

const turnToolEvent = z.object({
  kind: z.enum(["thinking", "tool"]), status: z.enum(["info", "running", "success", "error"]),
  tool_name: z.string().nullish(), summary: z.string(), line: z.string(),
});
const nullableText = z.string().nullable();
const agentTurn = z.object({
  agent_id: z.string(), status: z.string(), started_at: nullableText, updated_at: nullableText,
  recent_output: nullableText, recent_output_source: z.string(), session_key: nullableText,
  tmux_session: nullableText, provider: nullableText, thread_channel_id: nullableText,
  active_dispatch_id: nullableText, last_heartbeat: nullableText, current_tool_line: nullableText,
  prev_tool_status: nullableText, tool_events: z.array(turnToolEvent), tool_count: z.number(),
});
export type AgentTurnToolEvent = z.infer<typeof turnToolEvent>;
export type AgentTurnState = z.infer<typeof agentTurn>;

export function getAgentTurn(agentId: string, options?: RequestOptions): Promise<AgentTurnState> {
  return request(`/api/agents/${encodeURIComponent(agentId)}/turn`, options, agentTurn);
}

// ── Agent Skills ──

export type { AgentSkillView as AgentSkill, AgentSkillsResponse } from "./generated/dashboardResponses";

export function getAgentSkills(agentId: string) {
  return request(`/api/agents/${agentId}/skills`, undefined, "AgentSkillsResponse");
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

export interface CronJobGlobal {
  id: string;
  name: string;
  agentId?: string;
  enabled: boolean;
  schedule: CronSchedule;
  state?: CronJobState;
  discordChannelId?: string;
  description_ko?: string;
}

export async function getCronJobs(): Promise<CronJobGlobal[]> {
  const data = await requestUnchecked<{ jobs: CronJobGlobal[] }>("/api/cron-jobs");
  return data.jobs;
}
