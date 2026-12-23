import { ArrowDown, ChevronRight } from "lucide-react";
import { Suspense, lazy, memo, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ConversationTurn } from "../../api/agentActivity";
import { formatRelativeTime } from "../../app/shellFormatting";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { Select } from "../../kit/free/select-clean";
import { formatDurationSeconds } from "../../lib/formatDuration";
import type { Agent, DispatchedSession } from "../../types";
import AgentPersona from "../AgentPersona";
import { DiscordText } from "../common/DiscordText";
import { Cap, StatusDot, cn } from "../common/KitPrimitives";
import { SectionEmpty, SectionErrorRetry, SectionLoading } from "./AgentInfoCardSections";
import { channelTitle, sessionsActivity, threadParentName, useAgentConversation, workingSessions } from "./agentConversationModel";
import { useAgentSessions, useDiscordChannels } from "./useAgentDetailData";

type Tr = (ko: string, en: string) => string;

const AgentConversationTools = lazy(() => import("./AgentConversationTools"));

const ALL = "all";
const NAMED_THREADS = 12;
const PINNED_PX = 40;
const AWAY_PX = 160;
const LONG_REQUEST = { chars: 420, lines: 8 };

const dayKey = (ms: number) => new Date(ms).toDateString();
const dayText = (ms: number, isKo: boolean) =>
  new Date(ms).toLocaleDateString(isKo ? "ko-KR" : "en-US", { month: "long", day: "numeric", weekday: "long" });
const timeText = (ms: number, isKo: boolean) =>
  new Date(ms).toLocaleTimeString(isKo ? "ko-KR" : "en-US", { hour: "numeric", minute: "2-digit" });
const endedAt = (turn: ConversationTurn) => Date.parse(turn.created_at);
const startedAt = (turn: ConversationTurn) => endedAt(turn) - (turn.duration_ms ?? 0);

function RequestBubble({ text, at, isKo, tr }: { text: string; at: number; isKo: boolean; tr: Tr }) {
  const [open, setOpen] = useState(false);
  const long = text.length > LONG_REQUEST.chars || text.split("\n").length > LONG_REQUEST.lines;
  return (
    <div className="flex min-w-0 flex-col items-end gap-1">
      <div className="max-w-[88%] min-w-0 rounded-(--r-lg) bg-(--bg-3) px-3.5 py-2 text-[13.5px] leading-[1.6] sm:max-w-[80%]">
        <div className={cn("min-w-0", long && !open && "max-h-33 overflow-hidden")}><DiscordText>{text}</DiscordText></div>
        {long ? (
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen(!open)}
            className="-mb-1 min-h-10 border-0 bg-transparent p-0 text-xs font-medium text-(--fg-dim) hover:text-(--fg) sm:min-h-7"
          >
            {open ? tr("접기", "Show less") : tr("더 보기", "Show more")}
          </button>
        ) : null}
      </div>
      <Cap className="tabular-nums">{timeText(at, isKo)}</Cap>
    </div>
  );
}

function ToolGroup({ agentId, turn, isKo, tr }: { agentId: string; turn: ConversationTurn; isKo: boolean; tr: Tr }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const { tools = 0, errors = 0 } = turn.event_summary ?? {};
  const duration = turn.duration_ms ? formatDurationSeconds(turn.duration_ms / 1_000, isKo) : null;
  if (tools === 0 && errors === 0) return null;
  return (
    <div className="min-w-0">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={() => setOpen(!open)}
        className="-ml-2 inline-flex min-h-10 max-w-full items-center gap-1.5 rounded-(--r-sm) border-0 bg-transparent px-2 text-left text-[13px] text-(--fg-dim) hover:bg-(--bg-3) sm:min-h-7"
      >
        <span className="min-w-0 truncate tabular-nums">
          {[tools > 0 ? tr(`도구 ${tools}개`, `${tools} tools`) : null, duration].filter(Boolean).join(" · ")}
        </span>
        {errors > 0 ? (
          <span className="inline-flex shrink-0 items-center gap-1.5 text-(--err-fg)"><StatusDot tone="err" />{tr(`실패 ${errors}`, `${errors} failed`)}</span>
        ) : null}
        <ChevronRight size={13} aria-hidden className={cn("shrink-0 text-(--fg-muted) transition-transform motion-reduce:transition-none", open && "rotate-90")} />
      </button>
      {open ? (
        <div id={id} className="mt-1 min-w-0 border-l border-(--line-soft) pl-3">
          <Suspense fallback={<SectionLoading label={tr("도구 기록을 불러오는 중이에요.", "Loading tool calls…")} />}>
            <AgentConversationTools agentId={agentId} turnId={turn.turn_id} tr={tr} />
          </Suspense>
        </div>
      ) : null}
    </div>
  );
}

const Turn = memo(function Turn({ agent, name, turn, day, place, isKo, tr }: {
  agent: Agent;
  name: string;
  turn: ConversationTurn;
  day: string | null;
  place: string | null;
  isKo: boolean;
  tr: Tr;
}) {
  const request = turn.user_message.trim();
  const answer = turn.assistant_message.trim();
  return (
    <article data-turn={turn.id} aria-label={tr(`${timeText(startedAt(turn), isKo)} 대화`, `Conversation at ${timeText(startedAt(turn), isKo)}`)} className="flex min-w-0 flex-col gap-5">
      {day ? <Cap role="separator" className="block text-center">{day}</Cap> : null}
      {request ? <RequestBubble text={request} at={startedAt(turn)} isKo={isKo} tr={tr} /> : null}
      <div className="flex min-w-0 flex-col gap-1.5">
        <div className="flex min-w-0 items-center gap-2 text-[13px] leading-5">
          <span aria-hidden className="flex shrink-0"><AgentPersona agent={agent} size={20} /></span>
          <strong className="min-w-0 truncate font-medium">{name}</strong>
          <Cap className="min-w-0 truncate tabular-nums">{[place, timeText(endedAt(turn), isKo)].filter(Boolean).join(" · ")}</Cap>
        </div>
        <ToolGroup agentId={agent.id} turn={turn} isKo={isKo} tr={tr} />
        {answer
          ? <DiscordText className="min-w-0 text-[13.5px] leading-[1.65]">{answer}</DiscordText>
          : <SectionEmpty>{tr("남긴 답변이 없어요.", "No answer was left.")}</SectionEmpty>}
      </div>
    </article>
  );
});

function Log({ agent, name, turns, places, working, hasOlder, loadingOlder, olderFailed, onLoadOlder, isKo, tr }: {
  agent: Agent;
  name: string;
  turns: ConversationTurn[];
  places: Map<string, string> | null;
  working: DispatchedSession[];
  hasOlder: boolean;
  loadingOlder: boolean;
  olderFailed: boolean;
  onLoadOlder: () => void;
  isKo: boolean;
  tr: Tr;
}) {
  const scroller = useRef<HTMLDivElement>(null);
  const top = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  const anchor = useRef<{ id: string; top: number } | null>(null);
  const newest = turns.at(-1)?.id ?? null;
  const [leftAt, setLeftAt] = useState<number | null>(null);
  const arrived = leftAt === null ? 0 : Math.max(0, turns.length - 1 - turns.findIndex((turn) => turn.id === leftAt));

  useLayoutEffect(() => {
    const node = scroller.current;
    if (!node) return;
    if (pinned.current) node.scrollTop = node.scrollHeight;
    else if (anchor.current) {
      const kept = node.querySelector<HTMLElement>(`[data-turn="${anchor.current.id}"]`);
      if (kept) node.scrollTop += kept.offsetTop - anchor.current.top;
    }
    const first = node.querySelector<HTMLElement>("[data-turn]");
    anchor.current = first ? { id: first.dataset.turn ?? "", top: first.offsetTop } : null;
  }, [turns, working.length]);

  const canLoad = hasOlder && !loadingOlder && !olderFailed;
  useEffect(() => {
    if (!canLoad || !top.current) return undefined;
    const observer = new IntersectionObserver(
      (entries) => { if (entries.some((entry) => entry.isIntersecting)) onLoadOlder(); },
      { root: scroller.current, rootMargin: "320px 0px 0px" },
    );
    observer.observe(top.current);
    return () => observer.disconnect();
  }, [canLoad, onLoadOlder, turns]);

  const onScroll = () => {
    const node = scroller.current;
    if (!node) return;
    const distance = node.scrollHeight - node.scrollTop - node.clientHeight;
    pinned.current = distance < PINNED_PX;
    setLeftAt((current) => (distance > AWAY_PX ? current ?? newest : null));
  };
  const toLatest = () => {
    const node = scroller.current;
    if (!node) return;
    const near = node.scrollHeight - node.scrollTop < node.clientHeight * 3;
    const smooth = near && !window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    node.scrollTo({ top: node.scrollHeight, behavior: smooth ? "smooth" : "auto" });
  };

  return (
    <div className="relative min-h-0 flex-1">
      <div
        ref={scroller}
        role="region"
        aria-label={tr(`${name}의 대화`, `${name}'s conversation`)}
        tabIndex={0}
        onScroll={onScroll}
        data-testid="agent-conversation-log"
        className="relative h-full overflow-y-auto overscroll-contain [overflow-anchor:none] outline-none focus-visible:-outline-offset-2"
      >
        <div className="mx-auto flex max-w-[728px] flex-col gap-8 px-4 pb-8 sm:px-5">
          <div ref={top} className="flex min-h-12 items-center justify-center">
            {olderFailed ? (
              <SectionErrorRetry
                message={tr("이전 대화를 불러오지 못했어요.", "Could not load earlier turns.")}
                retryLabel={tr("다시 시도", "Retry")}
                onRetry={() => onLoadOlder()}
              />
            ) : (
              <Cap role="status">
                {hasOlder ? tr("이전 대화를 불러오는 중이에요.", "Loading earlier turns…") : tr("여기가 처음이에요. 대화는 90일 동안 남아요.", "This is the start. Conversations are kept for 90 days.")}
              </Cap>
            )}
          </div>
          {turns.map((turn, index) => {
            const at = startedAt(turn);
            const previous = turns[index - 1];
            return (
              <Turn
                key={turn.id}
                agent={agent}
                name={name}
                turn={turn}
                day={previous && dayKey(startedAt(previous)) === dayKey(at) ? null : dayText(at, isKo)}
                place={places?.get(turn.channel_id ?? "") ?? null}
                isKo={isKo}
                tr={tr}
              />
            );
          })}
          {working.length > 0 ? (
            <ul className="m-0 flex list-none flex-col gap-2 p-0" aria-label={tr("작업 중", "Working")}>
              {working.map((session) => (
                <li key={session.id} className="flex min-w-0 items-center gap-2 text-[13px] leading-5 text-(--fg-dim)">
                  <span aria-hidden className="flex shrink-0"><AgentPersona agent={agent} state="working" size={20} animated /></span>
                  <span className="shrink-0">{tr("작업 중", "Working")}</span>
                  {session.session_info ? <Cap className="min-w-0 truncate">{session.session_info.split("\n")[0]}</Cap> : null}
                </li>
              ))}
              <li><Cap>{tr("답변은 끝나면 여기에 나와요.", "The answer appears here when it finishes.")}</Cap></li>
            </ul>
          ) : null}
        </div>
      </div>
      {leftAt !== null ? (
        <Button
          variant="secondary"
          size="md"
          icon={<ArrowDown size={14} aria-hidden />}
          onClick={toLatest}
          className="absolute! bottom-4 left-1/2 min-h-10! -translate-x-1/2 shadow-(--shadow-md)"
        >
          {arrived > 0 ? tr(`새 대화 ${arrived}개`, `${arrived} new`) : tr("최신으로", "Latest")}
        </Button>
      ) : null}
    </div>
  );
}

export default function AgentConversation({ agent, locale, isKo, tr }: { agent: Agent; locale: string; isKo: boolean; tr: Tr }) {
  const [channelId, setChannelId] = useState<string | null>(null);
  const { sessions } = useAgentSessions(agent.id);
  const live = useMemo(() => sessions?.live ?? [], [sessions]);
  const talk = useAgentConversation(agent.id, channelId, sessions ? sessionsActivity(live) : null);
  const { channels, turns } = talk;
  const shown = new Set(turns.map((turn) => turn.channel_id));
  const threads = channels.filter(threadParentName);
  const names = useDiscordChannels(
    threads.filter((channel, index) => index < NAMED_THREADS || shown.has(channel.channel_id)).map((channel) => channel.channel_id),
  );
  const places = new Map(channels.map((channel) => [channel.channel_id, channelTitle(channel, names[channel.channel_id], tr)]));
  const channel = channels.find((entry) => entry.channel_id === channelId) ?? null;
  const name = localeName(locale, agent);

  return (
    <div data-testid="agent-conversation" className="flex h-full min-h-0 min-w-0 flex-col text-(--fg)">
      <div className="flex min-h-14 shrink-0 items-center justify-between gap-3 border-b border-(--line-soft) px-4 py-2 sm:px-5">
        <h2 className="m-0 min-w-0 truncate text-[15px] leading-5 font-semibold">{name}</h2>
        {channels.length > 1 ? (
          <Select
            size="md"
            className="w-[52%] max-w-64 shrink-0"
            aria-label={tr("대화를 볼 채널", "Channel to show")}
            value={channelId ?? ALL}
            onChange={(value) => setChannelId(value === ALL ? null : value)}
            options={[
              { value: ALL, label: tr("모든 채널", "All channels") },
              ...channels.map((entry) => ({
                value: entry.channel_id,
                label: places.get(entry.channel_id) ?? entry.channel_id,
                description: [threadParentName(entry), formatRelativeTime(Date.parse(entry.last_at), isKo)].filter(Boolean).join(" · "),
              })),
            ]}
          />
        ) : null}
      </div>
      {talk.refreshFailed ? (
        <div className="shrink-0 border-b border-(--line-soft) px-4 py-2 sm:px-5">
          <SectionErrorRetry
            message={tr("새 대화를 확인하지 못했어요.", "Could not check for new turns.")}
            retryLabel={tr("다시 시도", "Retry")}
            onRetry={talk.refresh}
          />
        </div>
      ) : null}
      {talk.loading || talk.failed || turns.length === 0 ? (
        <div className="px-4 py-5 sm:px-5">
          {talk.loading ? <SectionLoading label={tr("대화를 불러오는 중이에요.", "Loading the conversation…")} />
            : talk.failed ? (
              <SectionErrorRetry
                message={tr("대화를 불러오지 못했어요.", "Could not load the conversation.")}
                retryLabel={tr("다시 시도", "Retry")}
                onRetry={talk.retry}
              />
            ) : <SectionEmpty>{tr("최근 90일 동안 끝난 대화가 없어요.", "No finished conversations in the last 90 days.")}</SectionEmpty>}
        </div>
      ) : (
        <Log
          key={channelId ?? ALL}
          agent={agent}
          name={name}
          turns={turns}
          places={channelId === null && channels.length > 1 ? places : null}
          working={workingSessions(live, channel)}
          hasOlder={talk.hasOlder}
          loadingOlder={talk.loadingOlder}
          olderFailed={talk.olderFailed}
          onLoadOlder={talk.loadOlder}
          isKo={isKo}
          tr={tr}
        />
      )}
    </div>
  );
}
