import { z } from "zod";
import { knownProvider } from "./agentContracts";
import { coerceTimestampMs } from "../components/agent-manager/kanban-utils";
import type { DispatchedSession } from "../types";

const text = z.string().nullable();
const instant = z.union([z.string(), z.number()]).nullable();
const statusName = z.enum(["turn_active", "awaiting_bg", "awaiting_user", "idle", "disconnected", "aborted", "working"]);
const statusOf = (value: string | null) => statusName.safeParse(value).data ?? "idle";
const identity = z.object({
  session_key: text, instance_id: text.optional(), name: text,
  agent_id: text.optional(), linked_agent_id: text, provider: text, status: text,
  active_dispatch_id: text.optional(), model: text, tokens: z.number(), session_info: text,
  avatar_emoji: z.string(), connected_at: instant, last_seen_at: instant,
  thread_channel_id: text.optional(), resolved_thread_channel_id: text.optional(),
  guild_id: text.optional(), channel_web_url: text.optional(), channel_deeplink_url: text.optional(),
  channel_id: text.optional(), thread_id: text.optional(), deeplink_url: text.optional(),
  thread_deeplink_url: text.optional(), kanban_card_id: text.optional(),
});

export const sessionWire = identity.extend({ id: z.string().min(1) }).passthrough();
export type SessionWire = z.input<typeof sessionWire>;

export function sessionFromWire(row: SessionWire): DispatchedSession {
  return {
    ...row, session_key: row.session_key ?? "", provider: knownProvider(row.provider) ?? null,
    agent_id: row.linked_agent_id,
    status: statusOf(row.status), connected_at: coerceTimestampMs(row.connected_at),
    last_seen_at: coerceTimestampMs(row.last_seen_at),
  };
}

export const sessionList = z.object({ sessions: z.array(sessionWire) })
  .transform(({ sessions }) => ({ sessions: sessions.map(sessionFromWire) }));

const agentViewWire = identity.omit({
  name: true, linked_agent_id: true, avatar_emoji: true, connected_at: true,
  last_seen_at: true, session_info: true,
}).extend({ id: z.int().nonnegative(), agent_id: text, last_heartbeat: instant });
export const agentSessions = z.object({ sessions: z.array(agentViewWire) }).transform(({ sessions }) => ({
  sessions: sessions.map((row): DispatchedSession => ({
    ...row, id: String(row.id), session_key: row.session_key ?? "", name: row.session_key,
    linked_agent_id: row.agent_id, avatar_emoji: "", session_info: null,
    provider: knownProvider(row.provider) ?? null, status: statusOf(row.status),
    connected_at: null, last_seen_at: coerceTimestampMs(row.last_heartbeat),
  })),
}));
export const sessionAck = z.object({ ok: z.literal(true) });
export const sessionDisconnect = z.object({ id: z.string().min(1), session_key: text.optional() });
export const sessionPatchWire = identity.partial().extend({
  id: z.string().min(1), last_heartbeat: instant.optional(),
}).refine((row) => Object.keys(row).length > 1);

export type SessionPatch = Partial<DispatchedSession> & Pick<DispatchedSession, "id">;

export function sessionPatch(raw: unknown): SessionPatch | null {
  const parsed = sessionPatchWire.safeParse(raw);
  if (!parsed.success) return null;
  const { session_key, provider, status, last_seen_at, last_heartbeat, connected_at, ...row } = parsed.data;
  const seen = last_seen_at === undefined ? last_heartbeat : last_seen_at;
  const owner = row.linked_agent_id === undefined ? row.agent_id : row.linked_agent_id;
  return {
    ...row,
    ...(owner !== undefined ? { linked_agent_id: owner, agent_id: owner, inferred_linked_agent: false } : {}),
    ...(session_key !== undefined ? { session_key: session_key ?? "" } : {}),
    ...(provider !== undefined ? { provider: knownProvider(provider) ?? null } : {}),
    ...(status !== undefined ? { status: statusOf(status) } : {}),
    ...(connected_at !== undefined ? { connected_at: coerceTimestampMs(connected_at) } : {}),
    ...(seen !== undefined ? { last_seen_at: coerceTimestampMs(seen) } : {}),
  };
}

export function applySessionPatch(sessions: DispatchedSession[], patch: SessionPatch): DispatchedSession[] {
  return sessions.map((session) => session.id === patch.id ? { ...session, ...patch } : session);
}
