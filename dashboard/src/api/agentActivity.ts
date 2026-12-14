import { z } from "zod";
import { routingDecisionTraceSchema, type RoutingDecisionTrace } from "../types/routingDecision";
import type { DispatchedSession } from "../types";
import { readCachedSnapshot, request, type CachedApiSnapshot, type RequestOptions } from "./httpClient";

export async function getDispatchedSessions(
  view: boolean | "live" = false,
  opts?: Pick<RequestOptions, "suppressErrorToast" | "maxRetries" | "signal" | "shareInflight">,
): Promise<DispatchedSession[]> {
  const q = view === "live" ? "?view=live" : view ? "?includeMerged=1" : "";
  const data = await request<{ sessions: DispatchedSession[] }>(
    `/api/dispatched-sessions${q}`,
    opts,
  );
  return data.sessions;
}

export async function assignDispatchedSession(
  id: string,
  patch: Partial<DispatchedSession>,
): Promise<DispatchedSession> {
  return request(`/api/dispatched-sessions/${id}`, {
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
  const data = await request<{ jobs: CronJob[] }>(
    `/api/agents/${agentId}/cron`,
  );
  return data.jobs;
}

export async function getAgentDispatchedSessions(
  agentId: string,
  opts?: Pick<RequestOptions, "suppressErrorToast" | "maxRetries" | "signal" | "shareInflight">,
): Promise<DispatchedSession[]> {
  const data = await request<{ sessions: DispatchedSession[] }>(
    `/api/agents/${agentId}/dispatched-sessions`,
    opts,
  );
  return data.sessions;
}

const transcriptEventKindSchema = z.enum([
  "user", "assistant", "thinking", "tool_use", "tool_result", "result", "error", "task", "system",
]);
const measuredCountSchema = z.number().int().nonnegative().nullish().catch(undefined);
const transcriptEventSchema = z.object({
  kind: transcriptEventKindSchema.catch("system"),
  tool_name: z.string().nullish(),
  summary: z.string().nullish(),
  content: z.string().nullish().transform((value) => value ?? ""),
  status: z.string().nullish(),
  is_error: z.boolean().nullish().transform((value) => value ?? false),
  span_id: z.string().nullish().catch(undefined),
  parent_span_id: z.string().nullish().catch(undefined),
  offset_ms: measuredCountSchema,
  queued_ms: measuredCountSchema,
  waiting_ms: measuredCountSchema,
  exec_ms: measuredCountSchema,
  tokens: measuredCountSchema,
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
  input_tokens: measuredCountSchema,
  output_tokens: measuredCountSchema,
  cache_create_tokens: measuredCountSchema,
  cache_read_tokens: measuredCountSchema,
  cost_usd: z.number().nonnegative().nullish(),
  parent_turn_id: z.string().nullish(),
  child_turn_ids: z.array(z.string()).nullish(),
  events: z.array(transcriptEventSchema),
  duration_ms: z.number().nullable(),
  created_at: z.string(),
});

export type SessionTranscriptEventKind = z.infer<typeof transcriptEventKindSchema>;
export type SessionTranscriptEvent = z.infer<typeof transcriptEventSchema>;
export type SessionTranscript = z.infer<typeof transcriptSchema>;
export type { RoutingDecisionTrace } from "../types/routingDecision";

const transcriptsSchema = z.object({ transcripts: z.array(transcriptSchema) });

async function getTranscripts(path: string, limit: number): Promise<SessionTranscript[]> {
  const { transcripts } = await request(
    `${path}?limit=${limit}`, undefined, transcriptsSchema,
  );
  return transcripts;
}

export function getAgentTranscripts(agentId: string, limit = 8): Promise<SessionTranscript[]> {
  return getTranscripts(`/api/agents/${encodeURIComponent(agentId)}/transcripts`, limit);
}

export function getCardTranscripts(cardId: string, limit = 10): Promise<SessionTranscript[]> {
  return getTranscripts(`/api/pipeline/cards/${encodeURIComponent(cardId)}/transcripts`, limit);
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
): Promise<AgentTurnState> {
  return request(`/api/agents/${agentId}/turn`);
}

// ── Agent Skills ──

export interface AgentSkill {
  name: string;
  description: string;
  shared: boolean;
}

export interface AgentSkillsResponse {
  skills: AgentSkill[];
  sharedSkills: AgentSkill[];
  totalCount: number;
}

export async function getAgentSkills(
  agentId: string,
): Promise<AgentSkillsResponse> {
  return request(`/api/agents/${agentId}/skills`);
}

// ── Agent Timeline ──

export interface TimelineEvent {
  id: string;
  source: "session" | "dispatch";
  type: string;
  title: string;
  status: string;
  timestamp: number | null;
  duration_ms: number | null;
  detail?: Record<string, unknown>;
  decision_trace?: RoutingDecisionTrace | null;
}

const timelineSchema = z.object({
  events: z.array(z.object({
    id: z.string(),
    source: z.enum(["session", "dispatch"]),
    type: z.string(),
    title: z.string().nullable().transform((value) => value ?? ""),
    status: z.string().nullable().transform((value) => value ?? ""),
    timestamp: z.number().nullable(),
    duration_ms: z.number().nullable(),
    detail: z.record(z.string(), z.unknown()).optional(),
    decision_trace: routingDecisionTraceSchema.nullish(),
  })),
});

export async function getAgentTimeline(
  agentId: string,
  limit = 30,
): Promise<TimelineEvent[]> {
  const data = await request<{ events: TimelineEvent[] }>(
    `/api/agents/${encodeURIComponent(agentId)}/timeline?limit=${limit}`,
    undefined, timelineSchema,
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
  const data = await request<{ bindings: DiscordBinding[] }>(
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
  return request(`/api/discord/channels/${channelId}`, { suppressErrorToast: true });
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
  return request("/api/github-repos", opts);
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
  const data = await request<{ jobs: CronJobGlobal[] }>("/api/cron-jobs");
  return data.jobs;
}
