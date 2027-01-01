import { useInfiniteQuery, useMutation } from "@tanstack/react-query";
import { useCallback, useEffect, useMemo, useState } from "react";
import { getAgentConversation, getLiveConversation, searchConversations, type ConversationHit, type LiveTurn, type ConversationChannel, type ConversationPage, type ConversationTurn } from "../../api/agentActivity";
import type { DiscordChannelInfo } from "../../api/client";
import type { DashboardChangedPayload, WSEvent, DispatchedSession } from "../../types";
import { STALE_ACTIVE_TURN_MS, recordedStatus } from "../home/homeModel";
import { parseChannelNameFromSessionKey } from "./discord-routing";

type Tr = (ko: string, en: string) => string;

const FIRST_TURNS = 10;
const OLDER_TURNS = 5;
const BUSY = new Set(["turn_active", "working"]);
const THREAD_NAME = /^(.+)-t(\d{17,})$/;

export interface ConversationSpot {
  turnId: string;
  before: string;
  visit?: string;
}

const SEARCH_PAUSE_MS = 250;
const SEARCH_LETTERS = 2;

export function conversationPath(hit: ConversationHit): string {
  return `/agents?${new URLSearchParams({ agent: hit.agent_id, turn: hit.turn_id, at: hit.open_before })}`;
}

export function hitSentence(hit: ConversationHit) {
  const letters = [...hit.sentence];
  const end = hit.match_start + hit.match_length;
  return { before: letters.slice(0, hit.match_start).join(""), match: letters.slice(hit.match_start, end).join(""), after: letters.slice(end).join("") };
}

export function searchMoreText(searchedTo: string | null, tr: Tr): string {
  if (!searchedTo) return tr("더 찾기", "Search further");
  const at = new Date(searchedTo);
  const day = { month: "long", day: "numeric" } as const;
  return tr(`${at.toLocaleDateString("ko-KR", day)}까지 찾았어요. 더 찾기`, `Searched back to ${at.toLocaleDateString("en-US", day)}. Search further`);
}

export function useConversationSearch(typed: string, agentId: string | null, limit: number) {
  const word = typed.trim();
  const [paused, setPaused] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => setPaused(word), SEARCH_PAUSE_MS);
    return () => clearTimeout(timer);
  }, [word]);
  const asked = [...word].length >= SEARCH_LETTERS;
  const settled = asked && paused === word;
  const found = useInfiniteQuery({
    queryKey: ["conversation-search", agentId, word, limit],
    enabled: settled,
    networkMode: "always",
    retry: false,
    refetchOnWindowFocus: false,
    initialPageParam: null as string | null,
    queryFn: ({ pageParam, signal }) => searchConversations({ word, agentId, limit, before: pageParam }, signal),
    getNextPageParam: (page) => page.next_before,
  });
  const pages = settled ? found.data?.pages ?? [] : [];
  return {
    asked,
    hits: pages.flatMap((page) => page.results),
    reading: asked && (!settled || found.isFetching),
    failed: settled && found.isError && !found.isFetching,
    more: settled && found.hasNextPage,
    searchedTo: pages.at(-1)?.searched_to ?? null,
    readMore: () => { void (found.isError && !found.isFetchNextPageError ? found.refetch() : found.fetchNextPage()); },
  };
}

interface Talk {
  turns: ConversationTurn[];
  before: string | null;
}

export function withNewest(talk: Talk | null, page: ConversationPage): Talk {
  const newest = [...page.transcripts].reverse();
  const ids = new Set(newest.map((turn) => turn.turn_id));
  const older = talk?.turns.filter((turn) => !ids.has(turn.turn_id)) ?? [];
  return talk && older.length < talk.turns.length
    ? { turns: [...older, ...newest], before: talk.before }
    : { turns: newest, before: page.next_before };
}

export function withOlder(talk: Talk, page: ConversationPage, before: string): Talk {
  return talk.before === before ? { turns: [...page.transcripts].reverse().concat(talk.turns), before: page.next_before } : talk;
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

function isBusy(session: DispatchedSession, now: number): boolean {
  if (!BUSY.has(recordedStatus(session))) return BUSY.has(session.status);
  return session.last_seen_at === null || now - session.last_seen_at < STALE_ACTIVE_TURN_MS;
}

export function workingSessions(sessions: DispatchedSession[], channel: ConversationChannel | null, now = Date.now()): DispatchedSession[] {
  return sessions.filter((session) => isBusy(session, now) && (!channel || sessionInChannel(session, channel)));
}

function mergeLive(turn: LiveTurn, previous?: LiveTurn): LiveTurn {
  const events = turn.partial && previous ? previous.events.concat(turn.events) : turn.events;
  const event_summary = { tools: 0, errors: 0, thinking: 0 };
  for (const event of events) {
    if (event.kind === "tool_use") event_summary.tools++;
    if (event.kind === "thinking") event_summary.thinking++;
    if (event.kind === "error" || event.is_error) event_summary.errors++;
  }
  return { ...turn, events, event_summary };
}

function useLiveTurns(agentId: string, channelId: string | null, readNewest: () => Promise<ConversationPage>) {
  const [live, setLive] = useState<LiveTurn[]>([]);
  const [unavailable, setUnavailable] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const pending = new Set<string | null>();
    let current: LiveTurn[] = [];
    const failures = new Set<string | null>();
    let reading = false;

    async function refresh(channel: string | null) {
      pending.add(channel);
      if (reading) return;
      reading = true;
      for (const target of pending) {
        pending.delete(target);
        const matches = (turn: LiveTurn) => target === null || turn.channel_id === target;
        const known = current.filter(matches);
        const after = target && known.length === 1 ? known[0].revision : undefined;
        const response = await getLiveConversation(agentId, target, after, signal).catch(() => null);
        if (signal.aborted) return;
        if (target === null) failures.clear();
        if (response?.sources.session_node.status === "ok") failures.delete(target);
        else failures.add(target);
        const turns = response?.turns.map((turn) =>
          mergeLive(turn, known.find((old) => old.turn_id === turn.turn_id))) ?? [];
        current = [...current.filter((turn) => !matches(turn)), ...turns].sort((a, b) =>
          Date.parse(a.created_at) - Date.parse(b.created_at) || a.turn_id.localeCompare(b.turn_id));
        setLive(current);
        setUnavailable(failures.size > 0);
      }
      reading = false;
    }

    function sync() {
      void readNewest().catch(() => undefined);
      void refresh(channelId);
    }
    function onEvent(event: Event) {
      const detail = (event as CustomEvent<WSEvent>).detail;
      if (detail?.type !== "dashboard_changed") return;
      const change = detail.payload as DashboardChangedPayload | null;
      const hint = change?.hint;
      if (change?.topic !== "turn" || !hint || !("running" in hint) || hint.agent_id !== agentId) return;
      if (channelId && hint.channel_id !== channelId) return;
      if (hint.running) {
        void refresh(hint.channel_id);
      } else {
        void readNewest().then(() => {
          if (!signal.aborted) void refresh(hint.channel_id);
        }).catch(() => undefined);
      }
    }
    window.addEventListener("pcd-ws-event", onEvent);
    window.addEventListener("pcd-ws-reconnected", sync);
    sync();
    return () => {
      controller.abort();
      window.removeEventListener("pcd-ws-event", onEvent);
      window.removeEventListener("pcd-ws-reconnected", sync);
    };
  }, [agentId, channelId, readNewest]);
  return { live, unavailable };
}

export function useAgentConversation(
  agentId: string,
  channelId: string | null,
  onPage: (page: ConversationPage) => void,
  from: string | null = null,
) {
  const [talk, setTalk] = useState<Talk | null>(null);
  const newest = useMutation({
    scope: { id: `agent-conversation-${agentId}` },
    networkMode: "always",
    mutationFn: () => getAgentConversation(agentId, { limit: FIRST_TURNS, channelId, before: from }),
    onSuccess: (page) => {
      setTalk((current) => withNewest(current, page));
      onPage(page);
    },
  });
  const older = useMutation({
    networkMode: "always",
    mutationFn: (before: string) => getAgentConversation(agentId, { limit: OLDER_TURNS, channelId, before }),
    onSuccess: (page, before) => {
      setTalk((current) => current && withOlder(current, page, before));
      onPage(page);
    },
  });
  const { mutateAsync: readNewest, mutate: retryNewest } = newest;
  const { mutate: readOlder } = older;
  const before = talk?.before ?? null;

  const { live, unavailable } = useLiveTurns(agentId, channelId, readNewest);
  const turns = useMemo(() => {
    if (!live.length || from !== null) return talk?.turns ?? null;
    const saved = talk?.turns ?? [];
    const ids = new Set(saved.map((turn) => turn.turn_id));
    return [...saved, ...live.filter((turn) => !ids.has(turn.turn_id))];
  }, [from, live, talk]);

  return {
    turns,
    unavailable,
    failed: newest.isError,
    retry: useCallback(() => retryNewest(), [retryNewest]),
    hasOlder: before !== null,
    loadingOlder: older.isPending,
    olderFailed: older.isError,
    loadOlder: useCallback(() => { if (before !== null) readOlder(before); }, [before, readOlder]),
  };
}
