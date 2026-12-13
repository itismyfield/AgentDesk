import { z } from "zod";
import { agentSessions, sessionAck, sessionList } from "./sessionContracts";
import type { DispatchedSession, DispatchDeliveryEvent, TaskDispatch } from "../types";
import { readCachedSnapshot, request, type CachedApiSnapshot, type RequestOptions } from "./httpClient";

export async function getCardTranscripts(
  cardId: string,
  limit = 10,
): Promise<SessionTranscript[]> {
  const data = await request<{ transcripts: SessionTranscript[] }>(
    `/api/pipeline/cards/${cardId}/transcripts?limit=${limit}`,
  );
  return data.transcripts;
}

export async function getTaskDispatches(filters?: {
  status?: string;
  from_agent_id?: string;
  to_agent_id?: string;
  limit?: number;
}, opts?: RequestOptions): Promise<TaskDispatch[]> {
  const params = new URLSearchParams();
  if (filters?.status) params.set("status", filters.status);
  if (filters?.from_agent_id)
    params.set("from_agent_id", filters.from_agent_id);
  if (filters?.to_agent_id) params.set("to_agent_id", filters.to_agent_id);
  if (filters?.limit) params.set("limit", String(filters.limit));
  const q = params.toString();
  const data = await request<{ dispatches: TaskDispatch[] }>(
    `/api/dispatches${q ? `?${q}` : ""}`,
    opts,
  );
  return data.dispatches;
}

export interface DispatchDeliveryEventsResponse {
  dispatch_id: string;
  events: DispatchDeliveryEvent[];
}

export async function getDispatchDeliveryEvents(
  dispatchId: string,
): Promise<DispatchDeliveryEventsResponse> {
  return request(`/api/dispatches/${encodeURIComponent(dispatchId)}/events`);
}

// ── Dispatched Sessions ──

export async function getDispatchedSessions(
  view: boolean | "live" = false,
  opts?: Pick<RequestOptions, "suppressErrorToast" | "maxRetries" | "signal" | "shareInflight">,
): Promise<DispatchedSession[]> {
  const q = view === "live" ? "?view=live" : view ? "?includeMerged=1" : "";
  const data = await request(`/api/dispatched-sessions${q}`, opts, sessionList);
  return data.sessions;
}

export async function assignDispatchedSession(
  id: string,
  patch: Partial<DispatchedSession>,
): Promise<z.output<typeof sessionAck>> {
  return request(`/api/dispatched-sessions/${id}`, {
    method: "PATCH",
    body: JSON.stringify(patch),
  }, sessionAck);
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
  const data = await request(`/api/agents/${agentId}/dispatched-sessions`, opts, agentSessions);
  return data.sessions;
}

export type SessionTranscriptEventKind =
  | "user"
  | "assistant"
  | "thinking"
  | "tool_use"
  | "tool_result"
  | "result"
  | "error"
  | "task"
  | "system";

export interface SessionTranscriptEvent {
  kind: SessionTranscriptEventKind;
  tool_name?: string | null;
  summary?: string | null;
  content: string;
  status?: string | null;
  is_error: boolean;
}

export interface SessionTranscript {
  id: number;
  turn_id: string;
  session_key: string | null;
  channel_id: string | null;
  agent_id: string | null;
  provider: string | null;
  dispatch_id: string | null;
  kanban_card_id: string | null;
  dispatch_title: string | null;
  card_title: string | null;
  github_issue_number: number | null;
  user_message: string;
  assistant_message: string;
  input_tokens?: number;
  output_tokens?: number;
  events: SessionTranscriptEvent[];
  duration_ms: number | null;
  created_at: string;
}

export async function getAgentTranscripts(
  agentId: string,
  limit = 8,
): Promise<SessionTranscript[]> {
  const data = await request<{ transcripts: SessionTranscript[] }>(
    `/api/agents/${agentId}/transcripts?limit=${limit}`,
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

const skillWire = z.object({ id: z.string(), name: z.string().nullable(), description: z.string().nullable() });
const skillsWire = z.object({ skills: z.array(skillWire), sharedSkills: z.array(skillWire), totalCount: z.number() });

export async function getAgentSkills(
  agentId: string,
): Promise<AgentSkillsResponse> {
  const data = await request(`/api/agents/${agentId}/skills`, undefined, skillsWire);
  const skill = (row: z.output<typeof skillWire>, shared: boolean): AgentSkill =>
    ({ name: row.name ?? row.id, description: row.description ?? "", shared });
  return { skills: data.skills.map((row) => skill(row, false)),
    sharedSkills: data.sharedSkills.map((row) => skill(row, true)), totalCount: data.totalCount };
}

// ── Agent Timeline ──

const timeline = z.object({ events: z.array(z.object({
  id: z.string(), source: z.enum(["dispatch", "session", "kanban"]), type: z.string(),
  title: z.string().nullable(), status: z.string().nullable(), timestamp: z.number().nullable(),
  duration_ms: z.number().nullable(), detail: z.record(z.string(), z.unknown()).optional(),
})) });
export type TimelineEvent = z.output<typeof timeline>["events"][number];

export async function getAgentTimeline(agentId: string, limit = 30): Promise<TimelineEvent[]> {
  const data = await request(`/api/agents/${agentId}/timeline?limit=${limit}`, undefined, timeline);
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
