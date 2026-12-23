import { useMutation } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useState } from "react";
import { getAgentConversation, type ConversationChannel, type ConversationPage, type ConversationTurn } from "../../api/agentActivity";
import type { DiscordChannelInfo } from "../../api/client";
import type { DispatchedSession } from "../../types";
import { STALE_ACTIVE_TURN_MS, recordedStatus } from "../home/homeModel";
import { parseChannelNameFromSessionKey } from "./discord-routing";

type Tr = (ko: string, en: string) => string;

const FIRST_TURNS = 10;
const OLDER_TURNS = 5;
const SAVED_AFTER_MS = [2_000, 12_000];
const BUSY = new Set(["turn_active", "working"]);
const THREAD_NAME = /^(.+)-t(\d{17,})$/;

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
  if (BUSY.has(session.status)) return true;
  return BUSY.has(recordedStatus(session)) && (session.last_seen_at === null || now - session.last_seen_at < STALE_ACTIVE_TURN_MS);
}

export function workingSessions(sessions: DispatchedSession[], channel: ConversationChannel | null, now = Date.now()): DispatchedSession[] {
  return sessions.filter((session) => isBusy(session, now) && (!channel || sessionInChannel(session, channel)));
}

export function sessionsActivity(sessions: DispatchedSession[], now = Date.now()): string {
  return sessions.map((session) => (
    isBusy(session, now) ? `${session.session_key}|busy|${session.session_info}` : `${session.session_key}|${session.status}|${session.last_seen_at}`
  )).sort().join("\n");
}

export function useAgentConversation(
  agentId: string,
  channelId: string | null,
  activity: string | null,
  onPage: (page: ConversationPage) => void,
) {
  const [talk, setTalk] = useState<Talk | null>(null);
  const newest = useMutation({
    scope: { id: `agent-conversation-${agentId}` },
    networkMode: "always",
    mutationFn: () => getAgentConversation(agentId, { limit: FIRST_TURNS, channelId, before: null }),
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
  const { mutate: readNewest } = newest;
  const { mutate: readOlder } = older;
  const before = talk?.before ?? null;

  useEffect(() => readNewest(), [readNewest]);

  const followed = useRef<string | null>(null);
  useEffect(() => {
    if (activity === null || followed.current === activity) return undefined;
    followed.current = activity;
    const timers = SAVED_AFTER_MS.map((ms) => window.setTimeout(readNewest, ms));
    return () => timers.forEach((timer) => window.clearTimeout(timer));
  }, [activity, readNewest]);

  return {
    turns: talk?.turns ?? null,
    failed: newest.isError,
    retry: useCallback(() => readNewest(), [readNewest]),
    hasOlder: before !== null,
    loadingOlder: older.isPending,
    olderFailed: older.isError,
    loadOlder: useCallback(() => { if (before !== null) readOlder(before); }, [before, readOlder]),
  };
}
