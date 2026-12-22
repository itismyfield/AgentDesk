import { z } from "zod";
import type * as Wire from "./generated/dashboardResponses";
import type { AgentTimelineEvent, AgentTurnResponse, AgentTurnStopResponse } from "./generated/dashboardResponses";
import type { DispatchedSession, DispatchedSessionStatus } from "../types";
import { parsePgTimestamp } from "../lib/pgTimestamp";
import { readCachedSnapshot, request, type CachedApiSnapshot, type RequestOptions, type WireInput } from "./httpClient";

export type { AgentTurnStopResponse as StopAgentTurnResponse };

export function stopAgentTurn(agentId: string): Promise<AgentTurnStopResponse> {
  return request(
    `/api/agents/${encodeURIComponent(agentId)}/turn/stop`,
    { method: "POST", maxRetries: 0, suppressErrorToast: true }, "AgentTurnStopResponse",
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

// ── Agent Cron Jobs ──

export type CronJob = import("./generated/dashboardResponses").CronJob;
export type CronSchedule = CronJob["schedule"];
export type CronJobState = CronJob["state"];

export async function getAgentCron(agentId: string): Promise<CronJob[]> {
  const data = await request(
    `/api/agents/${agentId}/cron`,
    undefined,
    "CronJobsResponse",
  );
  return data.jobs;
}

export type AgentDispatchedSession = Omit<DispatchedSession, "connected_at" | "name" | "session_info" | "linked_agent_id" | "avatar_emoji">;

export async function getAgentDispatchedSessions(
  agentId: string,
  opts?: Pick<RequestOptions, "suppressErrorToast" | "maxRetries" | "signal" | "shareInflight">,
): Promise<AgentDispatchedSession[]> {
  const data = await request(
    `/api/agents/${agentId}/dispatched-sessions`,
    opts,
    "AgentDispatchedSessionsResponse",
  );
  return data.sessions.map((session) => ({
    ...session,
    id: String(session.id),
    session_key: session.session_key ?? "",
    status: displaySessionStatus(session.status),
    last_seen_at: parsePgTimestamp(session.last_heartbeat),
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
export type AgentTranscriptsInput = WireInput<typeof transcriptsResponse, Wire.AgentTranscriptsResponse>;
export type SessionTranscriptEvent = z.infer<typeof eventSchema>;
export type SessionTranscriptEventKind = SessionTranscriptEvent["kind"];
export type SessionTranscript = z.infer<typeof transcriptSchema>;

export async function getAgentTranscripts(agentId: string, limit = 8): Promise<SessionTranscript[]> {
  const data = await request(
    `/api/agents/${encodeURIComponent(agentId)}/transcripts?limit=${limit}`, undefined, transcriptsResponse,
  );
  return data.transcripts;
}

export type { AgentTurnResponse as AgentTurnState, TurnToolEvent as AgentTurnToolEvent } from "./generated/dashboardResponses";

export function getAgentTurn(agentId: string, options?: RequestOptions): Promise<AgentTurnResponse> {
  return request(`/api/agents/${encodeURIComponent(agentId)}/turn`, options, "AgentTurnResponse");
}

// ── Agent Skills ──

export type { AgentSkillView as AgentSkill, AgentSkillsResponse } from "./generated/dashboardResponses";

export function getAgentSkills(agentId: string) {
  return request(`/api/agents/${agentId}/skills`, undefined, "AgentSkillsResponse");
}

// ── Agent Timeline ──

export type { AgentTimelineEvent as TimelineEvent };

export async function getAgentTimeline(agentId: string, limit = 30): Promise<AgentTimelineEvent[]> {
  const data = await request(
    `/api/agents/${encodeURIComponent(agentId)}/timeline?limit=${limit}`, undefined, "AgentTimelineResponse",
  );
  return data.events;
}

// ── Discord Bindings ──

import type { DiscordBinding, DiscordChannelInfo } from "./generated/dashboardResponses";
export type { DiscordBinding, DiscordChannelInfo };

export async function getDiscordBindings(opts?: RequestOptions): Promise<DiscordBinding[]> {
  const data = await request(
    "/api/discord/bindings",
    opts,
    "DiscordBindingsResponse",
  );
  return data.bindings;
}

/** Channels outside the role map answer 403; every caller falls back to the raw id, so no toast. */
export async function getDiscordChannelInfo(
  channelId: string,
): Promise<DiscordChannelInfo> {
  return request(`/api/discord/channels/${channelId}`, { suppressErrorToast: true }, "DiscordChannelInfo");
}

