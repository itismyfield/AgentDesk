import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useMemo, useRef } from "react";
import { getAgentConversation, type ConversationChannel, type ConversationTurn } from "../../api/agentActivity";
import type { DiscordChannelInfo } from "../../api/client";
import type { DispatchedSession } from "../../types";
import { STALE_ACTIVE_TURN_MS, recordedStatus } from "../home/homeModel";
import { parseChannelNameFromSessionKey } from "./discord-routing";

type Tr = (ko: string, en: string) => string;

const FIRST_TURNS = 10;
const OLDER_TURNS = 5;
const SETTLE_MS = 2_000;
const THREAD_NAME = /^(.+)-t(\d{17,})$/;

export function mergeTurns(latest: ConversationTurn[], history: ConversationTurn[]): ConversationTurn[] {
  const seen = new Set(latest.map((turn) => turn.turn_id));
  return [...latest, ...history.filter((turn) => !seen.has(turn.turn_id))].reverse();
}

export function missesTurns(latest: ConversationTurn[], history: ConversationTurn[]): boolean {
  if (latest.length === 0 || history.length === 0) return false;
  const known = new Set(history.map((turn) => turn.turn_id));
  return !latest.some((turn) => known.has(turn.turn_id));
}

export function threadParentName(channel: ConversationChannel): string | null {
  return channel.name?.match(THREAD_NAME)?.[1] ?? null;
}

export function channelTitle(channel: ConversationChannel, info: DiscordChannelInfo | undefined, tr: Tr): string {
  const parent = threadParentName(channel);
  if (parent) return info?.name ?? tr(`${parent} 스레드`, `${parent} thread`);
  return channel.name ?? info?.name ?? tr(`채널 …${channel.channel_id.slice(-4)}`, `Channel …${channel.channel_id.slice(-4)}`);
}

function sessionInChannel(session: DispatchedSession, channel: ConversationChannel): boolean {
  const thread = session.thread_channel_id ?? session.resolved_thread_channel_id ?? session.thread_id;
  return thread ? thread === channel.channel_id : parseChannelNameFromSessionKey(session.session_key.replace(/^.*\//, "")) === channel.name;
}

export function workingSessions(sessions: DispatchedSession[], channel: ConversationChannel | null, now = Date.now()): DispatchedSession[] {
  return sessions.filter((session) => {
    const status = recordedStatus(session);
    if (status !== "turn_active" && status !== "working") return false;
    if (session.last_seen_at !== null && now - session.last_seen_at >= STALE_ACTIVE_TURN_MS) return false;
    return !channel || sessionInChannel(session, channel);
  });
}

export function sessionsActivity(sessions: DispatchedSession[]): string {
  return sessions.map((session) => `${session.session_key}|${recordedStatus(session)}|${session.last_seen_at ?? ""}`).sort().join("\n");
}

const historyOptions = (agentId: string, channelId: string | null) => ({
  queryKey: ["agent-conversation", agentId, channelId],
  queryFn: ({ pageParam, signal }: { pageParam: string | null; signal: AbortSignal }) =>
    getAgentConversation(agentId, { limit: pageParam === null ? FIRST_TURNS : OLDER_TURNS, channelId, before: pageParam }, signal),
  initialPageParam: null as string | null,
  getNextPageParam: (page: Awaited<ReturnType<typeof getAgentConversation>>) => page.next_before,
  staleTime: Infinity,
});

export function useAgentConversation(agentId: string, channelId: string | null, activity: string | null) {
  const client = useQueryClient();
  const all = useInfiniteQuery(historyOptions(agentId, null));
  const history = useInfiniteQuery(historyOptions(agentId, channelId));
  const latest = useQuery({
    queryKey: ["agent-conversation-latest", agentId, channelId],
    queryFn: ({ signal }) => getAgentConversation(agentId, { limit: FIRST_TURNS, channelId, before: null }, signal),
    enabled: false,
  });
  const { refetch } = latest;

  const loaded = useMemo(() => history.data?.pages.flatMap((page) => page.transcripts) ?? [], [history.data]);
  const fresh = useMemo(() => latest.data?.transcripts ?? [], [latest.data]);
  const gap = missesTurns(fresh, loaded);
  const turns = useMemo(() => (gap ? [...loaded].reverse() : mergeTurns(fresh, loaded)), [fresh, gap, loaded]);

  useEffect(() => {
    if (gap) void client.resetQueries({ queryKey: ["agent-conversation", agentId, channelId], exact: true });
  }, [agentId, channelId, client, gap]);

  const ready = history.isSuccess;
  const openedFresh = history.isFetchedAfterMount;
  const followed = useRef<{ target: string; activity: string } | null>(null);
  const target = `${agentId}|${channelId ?? ""}`;
  useEffect(() => {
    if (!ready || activity === null) return undefined;
    const previous = followed.current?.target === target ? followed.current.activity : null;
    if (previous === activity) return undefined;
    followed.current = { target, activity };
    if (previous === null && openedFresh) return undefined;
    const timer = window.setTimeout(() => void refetch(), previous === null ? 0 : SETTLE_MS);
    return () => window.clearTimeout(timer);
  }, [activity, openedFresh, ready, refetch, target]);

  return {
    turns,
    channels: latest.data?.channels ?? all.data?.pages[0]?.channels ?? [],
    loading: history.isPending,
    failed: history.isError && !history.data,
    retry: () => void history.refetch(),
    hasOlder: history.hasNextPage,
    loadingOlder: history.isFetchingNextPage,
    olderFailed: history.isFetchNextPageError,
    loadOlder: history.fetchNextPage,
    refreshFailed: latest.isError,
    refresh: () => void refetch(),
  };
}
