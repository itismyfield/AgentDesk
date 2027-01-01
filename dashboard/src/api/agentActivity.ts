import { z } from "zod";
import type * as Wire from "./generated/dashboardResponses";
import type { AgentTimelineEvent, AgentTurnResponse, AgentTurnStopResponse } from "./generated/dashboardResponses";
import type { DispatchedSession, DispatchedSessionStatus } from "../types";
import { parsePgTimestamp } from "../lib/pgTimestamp";
import { request, type RequestOptions, type WireInput } from "./httpClient";

export type { AgentTurnStopResponse as StopAgentTurnResponse };

export function stoppedCommands(response: AgentTurnStopResponse, tr: (ko: string, en: string) => string): string {
  const n = response && "stopped_commands" in response ? response.stopped_commands : 0;
  return typeof n === "number" && Number.isSafeInteger(n) && n > 0
    ? tr(` 이 대화에서 돌던 명령 ${n}개도 함께 멈췄어요.`, ` Also stopped ${n} running command${n === 1 ? "" : "s"} in this conversation.`)
    : "";
}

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
const eventSchema = z.preprocess((value) => value, z.object({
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
}));
const utcTimestamp = z.string().transform((value) =>
  /(?:Z|[+-]\d{2}(?::?\d{2})?)$/i.test(value) ? value : `${value.replace(" ", "T")}Z`);
const transcriptSchema = z.object({
  id: z.number(),
  turn_id: z.string(),
  session_key: z.string().nullable(),
  channel_id: z.string().nullable(),
  agent_id: z.string().nullable(),
  provider: z.string().nullable(),
  dispatch_id: z.string().nullable(),
  user_message: z.string(),
  assistant_message: z.string(),
  model: z.string().nullish(),
  cost_usd: z.number().nonnegative().nullish(),
  parent_turn_id: z.string().nullish(),
  child_turn_ids: z.array(z.string()).nullish(),
  origin: z.enum(["human", "routine", "agent", "decision"]).nullish().catch(undefined),
  routine_name: z.string().nullish(),
  input_tokens: measurement,
  output_tokens: measurement,
  cache_create_tokens: measurement,
  cache_read_tokens: measurement,
  events: z.array(eventSchema),
  duration_ms: z.number().nullable(),
  created_at: utcTimestamp,
});
const transcriptsResponse = z.object({ transcripts: z.array(transcriptSchema) });
export type AgentTranscriptsInput = WireInput<typeof transcriptsResponse, Wire.AgentTranscriptsResponse>;
export type SessionTranscriptEvent = z.infer<typeof eventSchema>;
export type SessionTranscript = z.infer<typeof transcriptSchema>;

export async function getAgentTranscripts(agentId: string, limit = 8): Promise<SessionTranscript[]> {
  const data = await request(
    `/api/agents/${encodeURIComponent(agentId)}/transcripts?limit=${limit}`, undefined, transcriptsResponse,
  );
  return data.transcripts;
}

const conversationTurnSchema = transcriptSchema.extend({
  event_summary: z.object({ tools: z.number(), errors: z.number(), thinking: z.number() }).optional(),
});
const conversationResponse = z.object({
  transcripts: z.array(conversationTurnSchema),
  next_before: z.string().nullable(),
  channels: z.array(z.object({ channel_id: z.string(), name: z.string().nullable(), last_at: z.string() })).optional(),
});
export type AgentConversationInput = WireInput<typeof conversationResponse, Wire.AgentTranscriptsResponse>;
export type AgentTurnRecordInput = WireInput<typeof transcriptSchema, Wire.TranscriptView>;
export type ConversationTurn = z.infer<typeof conversationTurnSchema>;
export type ConversationPage = z.infer<typeof conversationResponse>;
export type ConversationChannel = NonNullable<ConversationPage["channels"]>[number];

const liveResponse = z.object({
  turns: z.array(conversationTurnSchema.extend({
    status: z.literal("running"),
    revision: z.int().nonnegative(),
    partial: z.boolean(),
  })),
  sources: z.object({ session_node: z.object({ status: z.enum(["ok", "unavailable"]) }) }),
});
export type LiveTurn = z.infer<typeof liveResponse>["turns"][number];

export function getLiveConversation(agentId: string, channelId: string | null, after: number | undefined, signal: AbortSignal) {
  const query = new URLSearchParams();
  if (channelId) query.set("channel_id", channelId);
  if (after !== undefined) query.set("after", String(after));
  return request(
    `/api/agents/${encodeURIComponent(agentId)}/transcripts/live${query.size ? `?${query}` : ""}`,
    { signal, suppressErrorToast: true, maxRetries: 0 }, liveResponse,
  );
}

export function getAgentConversation(
  agentId: string,
  page: { limit: number; channelId: string | null; before: string | null },
  signal?: AbortSignal,
): Promise<ConversationPage> {
  const query = new URLSearchParams({ limit: String(page.limit), events: "summary" });
  if (page.channelId) query.set("channel_id", page.channelId);
  if (page.before) query.set("before", page.before);
  return request(
    `/api/agents/${encodeURIComponent(agentId)}/transcripts?${query}`, { signal, suppressErrorToast: true, maxRetries: 0 }, conversationResponse,
  );
}

export type { TranscriptHit as ConversationHit, TranscriptSearchPage as ConversationSearchPage } from "./generated/dashboardResponses";

export function searchConversations(
  search: { word: string; agentId: string | null; limit: number; before: string | null },
  signal?: AbortSignal,
): Promise<Wire.TranscriptSearchPage> {
  const query = new URLSearchParams({ q: search.word, limit: String(search.limit) });
  if (search.agentId) query.set("agent_id", search.agentId);
  if (search.before) query.set("before", search.before);
  return request(`/api/transcripts?${query}`, { signal, suppressErrorToast: true, maxRetries: 0 }, "TranscriptSearchPage");
}

export function getAgentTurnRecord(agentId: string, turnId: string, signal?: AbortSignal): Promise<SessionTranscript> {
  return request(
    `/api/agents/${encodeURIComponent(agentId)}/transcripts/${encodeURIComponent(turnId)}`,
    { signal, suppressErrorToast: true, maxRetries: 0 },
    transcriptSchema,
  );
}

export function getAgentTurn(agentId: string, options?: RequestOptions): Promise<AgentTurnResponse> {
  return request(`/api/agents/${encodeURIComponent(agentId)}/turn`, options, "AgentTurnResponse");
}

export type { AgentSkillView as AgentSkill } from "./generated/dashboardResponses";

export function getAgentSkills(agentId: string) {
  return request(`/api/agents/${agentId}/skills`, undefined, "AgentSkillsResponse");
}

export type { AgentTimelineEvent as TimelineEvent };

export async function getAgentTimeline(agentId: string, limit = 30): Promise<AgentTimelineEvent[]> {
  const data = await request(
    `/api/agents/${encodeURIComponent(agentId)}/timeline?limit=${limit}`, undefined, "AgentTimelineResponse",
  );
  return data.events;
}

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

export async function getDiscordChannelInfo(
  channelId: string,
): Promise<DiscordChannelInfo> {
  return request(`/api/discord/channels/${channelId}`, { suppressErrorToast: true }, "DiscordChannelInfo");
}

