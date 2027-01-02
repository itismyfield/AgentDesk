import { ArrowDown, ChevronRight, Search } from "lucide-react";
import { Fragment, Suspense, lazy, memo, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import type { ConversationChannel, ConversationPage, ConversationTurn, LiveTurn } from "../../api/agentActivity";
import { formatRelativeTime } from "../../app/shellFormatting";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { Select } from "../../kit/free/select-clean";
import { TextField } from "../../kit/free/text-field-clean";
import { formatDurationSeconds } from "../../lib/formatDuration";
import type { Agent, DispatchedSession } from "../../types";
import AgentPersona from "../AgentPersona";
import { DiscordText } from "../common/DiscordText";
import { Cap, RowButton, StatusDot, cn } from "../common/KitPrimitives";
import { SectionEmpty, SectionErrorRetry, SectionLoading } from "./AgentInfoCardSections";
import { channelTitle, hitSentence, searchMoreText, threadParentName, useAgentConversation, useConversationSearch, workingSessions, type ConversationSpot } from "./agentConversationModel";
import { useDiscordChannels } from "./useAgentDetailData";

type Tr = (ko: string, en: string) => string;

const AgentConversationTools = lazy(() => import("./AgentConversationTools"));

const ALL = "all";
const NAMED_THREADS = 12;
const PINNED_PX = 40;
const FOUND_TURNS = 20;
const AWAY_PX = 160;
const LONG_REQUEST = { chars: 420, lines: 8 };

const dayKey = (ms: number) => new Date(ms).toDateString();
const dayText = (ms: number, isKo: boolean) =>
  new Date(ms).toLocaleDateString(isKo ? "ko-KR" : "en-US", { month: "long", day: "numeric", weekday: "long" });
const timeText = (ms: number, isKo: boolean) =>
  new Date(ms).toLocaleTimeString(isKo ? "ko-KR" : "en-US", { hour: "numeric", minute: "2-digit" });
type DisplayTurn = ConversationTurn | LiveTurn;
const running = (turn: DisplayTurn): turn is LiveTurn => "status" in turn && turn.status === "running";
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
          <Button
            variant="ghost"
            aria-expanded={open}
            onClick={() => setOpen(!open)}
            className="-mb-1 px-0! text-xs! text-(--fg-dim)! hover:text-(--fg)!"
          >
            {open ? tr("접기", "Show less") : tr("더 보기", "Show more")}
          </Button>
        ) : null}
      </div>
      <Cap className="tabular-nums">{timeText(at, isKo)}</Cap>
    </div>
  );
}

function startedBy(turn: DisplayTurn, tr: Tr): string | null {
  switch (turn.origin) {
    case "routine":
      return [tr("예약", "Scheduled"), turn.routine_name].filter(Boolean).join(" · ");
    case "agent":
      return tr("다른 에이전트", "Another agent");
    case "decision":
      return tr("결정 답", "Decision answer");
    default:
      return null;
  }
}

function FoldedRequest({ label, text, at, isKo }: { label: string; text: string; at: number; isKo: boolean }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  return (
    <div className="min-w-0">
      <div className="flex min-w-0 items-center gap-2">
        <RowButton
          aria-expanded={open}
          aria-controls={open ? id : undefined}
          onClick={() => setOpen(!open)}
          className="-ml-2 w-fit max-w-full gap-1.5 rounded-(--r-sm) px-2 py-0 text-[13px] text-(--fg-dim) sm:min-h-7 sm:px-2"
        >
          <span className="min-w-0 truncate">{label}</span>
          <ChevronRight size={13} aria-hidden className={cn("shrink-0 text-(--fg-muted) transition-transform motion-reduce:transition-none", open && "rotate-90")} />
        </RowButton>
        <Cap className="shrink-0 tabular-nums">{timeText(at, isKo)}</Cap>
      </div>
      {open ? (
        <div id={id} className="mt-1 min-w-0 border-l border-(--line-soft) pl-3 text-[13.5px] leading-[1.6] text-(--fg-dim)">
          <DiscordText>{text}</DiscordText>
        </div>
      ) : null}
    </div>
  );
}

function ToolGroup({ agentId, turn, isKo, tr }: { agentId: string; turn: DisplayTurn; isKo: boolean; tr: Tr }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const { tools = 0, errors = 0 } = turn.event_summary ?? {};
  const duration = turn.duration_ms ? formatDurationSeconds(turn.duration_ms / 1_000, isKo) : null;
  if (tools === 0 && errors === 0) return null;
  return (
    <div className="min-w-0">
      <RowButton
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={() => setOpen(!open)}
        className="-ml-2 w-fit max-w-full gap-1.5 rounded-(--r-sm) px-2 py-0 text-[13px] text-(--fg-dim) sm:min-h-7 sm:px-2"
      >
        <span className="min-w-0 truncate tabular-nums">
          {[tools > 0 ? tr(`도구 ${tools}개`, `${tools} ${tools === 1 ? "tool" : "tools"}`) : null, duration].filter(Boolean).join(" · ")}
        </span>
        {errors > 0 ? (
          <span className="inline-flex shrink-0 items-center gap-1.5 text-(--err-fg)"><StatusDot tone="err" />{tr(`실패 ${errors}`, `${errors} failed`)}</span>
        ) : null}
        <ChevronRight size={13} aria-hidden className={cn("shrink-0 text-(--fg-muted) transition-transform motion-reduce:transition-none", open && "rotate-90")} />
      </RowButton>
      {open ? (
        <div id={id} className="mt-1 min-w-0 border-l border-(--line-soft) pl-3">
          <Suspense fallback={<SectionLoading label={tr("도구 기록을 불러오는 중이에요.", "Loading tool calls…")} />}>
            <AgentConversationTools agentId={agentId} turnId={turn.turn_id} live={running(turn) ? turn : undefined} tr={tr} />
          </Suspense>
        </div>
      ) : null}
    </div>
  );
}

const Turn = memo(function Turn({ agent, name, turn, place, isKo, tr }: {
  agent: Agent;
  name: string;
  turn: DisplayTurn;
  place: string | null;
  isKo: boolean;
  tr: Tr;
}) {
  const request = turn.user_message.trim();
  const answer = turn.assistant_message.trim();
  const starter = startedBy(turn, tr);
  return (
    <article data-turn={turn.turn_id} tabIndex={-1} aria-label={tr(`${timeText(startedAt(turn), isKo)} 대화`, `Conversation at ${timeText(startedAt(turn), isKo)}`)} className="flex min-w-0 flex-col gap-5 focus-visible:outline-2 focus-visible:outline-(--accent-fg)">
      {!request ? null : starter
        ? <FoldedRequest label={starter} text={request} at={startedAt(turn)} isKo={isKo} />
        : <RequestBubble text={request} at={startedAt(turn)} isKo={isKo} tr={tr} />}
      <div className="flex min-w-0 flex-col gap-1.5">
        <div className="flex min-w-0 items-center gap-2 text-[13px] leading-5">
          <span aria-hidden className="flex shrink-0"><AgentPersona agent={agent} size={20} state={running(turn) ? "working" : undefined} animated={running(turn)} /></span>
          <strong className="min-w-0 truncate font-medium">{name}</strong>
          <Cap className="min-w-0 truncate tabular-nums">{[place, timeText(endedAt(turn), isKo)].filter(Boolean).join(" · ")}</Cap>
        </div>
        {running(turn) ? <Cap>{tr("작업 중", "Working")}</Cap> : null}
        <ToolGroup agentId={agent.id} turn={turn} isKo={isKo} tr={tr} />
        {answer
          ? <DiscordText className="min-w-0 text-[13.5px] leading-[1.65]">{answer}</DiscordText>
          : running(turn) ? null : <SectionEmpty>{tr("남긴 답변이 없어요.", "No answer was left.")}</SectionEmpty>}
      </div>
    </article>
  );
});

function Log({ agent, name, turns, places, working, hasOlder, loadingOlder, olderFailed, loadOlder, spot, onLatest, focusLatest, isKo, tr }: {
  agent: Agent;
  name: string;
  turns: DisplayTurn[];
  places: Map<string, string> | null;
  working: DispatchedSession[];
  hasOlder: boolean;
  loadingOlder: boolean;
  olderFailed: boolean;
  loadOlder: () => void;
  spot: ConversationSpot | null;
  onLatest: () => void;
  focusLatest: RefObject<boolean>;
  isKo: boolean;
  tr: Tr;
}) {
  const scroller = useRef<HTMLDivElement>(null);
  const top = useRef<HTMLDivElement>(null);
  const pinned = useRef(spot === null);
  const unseen = useRef(spot?.turnId ?? null);
  const anchor = useRef<{ id: string; top: number } | null>(null);
  const newest = turns.at(-1)?.turn_id ?? null;
  const [leftAt, setLeftAt] = useState<string | null>(null);
  const arrived = leftAt === null ? 0 : Math.max(0, turns.length - 1 - turns.findIndex((turn) => turn.turn_id === leftAt));

  useLayoutEffect(() => {
    const node = scroller.current;
    if (!node) return;
    if (pinned.current) node.scrollTop = node.scrollHeight;
    else if (anchor.current) {
      const kept = node.querySelector<HTMLElement>(`[data-turn="${CSS.escape(anchor.current.id)}"]`);
      if (kept) node.scrollTop += kept.offsetTop - anchor.current.top;
    }
    if (unseen.current) {
      const found = node.querySelector<HTMLElement>(`[data-turn="${CSS.escape(unseen.current)}"]`);
      if (found) node.scrollTop = found.offsetTop;
      (found ?? node).focus({ preventScroll: true });
      unseen.current = null;
    }
    if (focusLatest.current) {
      focusLatest.current = false;
      (node.querySelectorAll<HTMLElement>("[data-turn]").item(turns.length - 1) ?? node).focus({ preventScroll: true });
    }
    const first = node.querySelector<HTMLElement>("[data-turn]");
    anchor.current = first ? { id: first.dataset.turn ?? "", top: first.offsetTop } : null;
  }, [turns, working.length, focusLatest]);

  const canLoad = hasOlder && !loadingOlder && !olderFailed;
  useEffect(() => {
    if (!canLoad || !top.current) return undefined;
    const observer = new IntersectionObserver(
      (entries) => { if (entries.some((entry) => entry.isIntersecting)) loadOlder(); },
      { root: scroller.current, rootMargin: "320px 0px 0px" },
    );
    observer.observe(top.current);
    return () => observer.disconnect();
  }, [canLoad, loadOlder, turns]);

  const onScroll = () => {
    const node = scroller.current;
    if (!node) return;
    const distance = node.scrollHeight - node.scrollTop - node.clientHeight;
    pinned.current = spot === null && distance < PINNED_PX;
    setLeftAt((current) => (distance > AWAY_PX ? current ?? newest : null));
  };
  const toLatest = () => {
    if (spot) {
      onLatest();
      return;
    }
    const node = scroller.current;
    if (!node) return;
    const near = node.scrollHeight - node.scrollTop < node.clientHeight * 3;
    const smooth = near && !window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    node.scrollTo({ top: node.scrollHeight, behavior: smooth ? "smooth" : "auto" });
    (node.querySelectorAll<HTMLElement>("[data-turn]").item(turns.length - 1) ?? node).focus({ preventScroll: true });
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
                onRetry={loadOlder}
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
            const newDay = !previous || dayKey(startedAt(previous)) !== dayKey(at);
            return (
              <Fragment key={turn.turn_id}>
                {newDay ? <Cap role="separator" aria-label={dayText(at, isKo)} className="block text-center">{dayText(at, isKo)}</Cap> : null}
                <Turn agent={agent} name={name} turn={turn} place={places?.get(turn.channel_id ?? "") ?? null} isKo={isKo} tr={tr} />
              </Fragment>
            );
          })}
          {working.length > 0 ? (
            <ul className="m-0 flex list-none flex-col gap-2 p-0" aria-label={tr("작업 중", "Working")}>
              {working.map((session) => (
                <li key={session.id} className="flex min-w-0 items-center gap-2 text-[13px] leading-5 text-(--fg-dim)">
                  <span aria-hidden className="flex shrink-0"><AgentPersona agent={agent} state="working" size={20} animated /></span>
                  <span className="shrink-0">{tr("작업 중", "Working")}</span>
                </li>
              ))}
            </ul>
          ) : null}
        </div>
      </div>
      {leftAt !== null || spot ? (
        <Button
          variant="secondary"
          size="md"
          icon={<ArrowDown size={14} aria-hidden />}
          onClick={toLatest}
          className="absolute! bottom-4 left-1/2 min-h-10! -translate-x-1/2 shadow-(--shadow-md)"
        >
          {arrived > 0 && !spot ? tr(`새 대화 ${arrived}개`, `${arrived} new`) : tr("최신으로", "Latest")}
        </Button>
      ) : null}
    </div>
  );
}

function FoundConversations({ search, onOpen, isKo, tr }: {
  search: ReturnType<typeof useConversationSearch>;
  onOpen: (spot: ConversationSpot) => void;
  isKo: boolean;
  tr: Tr;
}) {
  const { hits, reading, failed, more, searchedTo, readMore } = search;
  return (
    <div data-testid="agent-conversation-found" className="min-h-0 flex-1 overflow-y-auto px-2 py-3 sm:px-3">
      <ul className="m-0 flex list-none flex-col gap-1 p-0" aria-label={tr("찾은 대화", "Found conversations")}>
        {hits.map((hit) => {
          const { before, match, after } = hitSentence(hit);
          const at = Date.parse(hit.created_at);
          return (
            <li key={hit.turn_id} className="min-w-0">
              <RowButton onClick={() => onOpen({ turnId: hit.turn_id, before: hit.open_before })} className="w-full flex-col items-start gap-1 rounded-(--r-sm) px-2 py-2 text-left text-[13px]">
                <Cap className="tabular-nums">{`${dayText(at, isKo)} ${timeText(at, isKo)}`}</Cap>
                <span className="line-clamp-3 min-w-0 break-words">{before}<mark>{match}</mark>{after}</span>
              </RowButton>
              {hit.discord_url ? (
                <a href={hit.discord_url} target="_blank" rel="noreferrer" className="ml-2 inline-flex min-h-8 items-center text-xs text-(--fg-dim) underline">
                  {tr("Discord의 원래 글", "Original Discord message")}
                </a>
              ) : null}
            </li>
          );
        })}
      </ul>
      <div className="px-2 py-2" role="status">
        {failed ? (
          <SectionErrorRetry message={tr("대화를 찾지 못했어요.", "Could not search conversations.")} retryLabel={tr("다시 시도", "Retry")} onRetry={readMore} />
        ) : reading ? (
          <SectionLoading label={tr("대화를 찾는 중이에요.", "Searching conversations…")} />
        ) : more ? (
          <Button variant="secondary" size="md" onClick={readMore}>{searchMoreText(searchedTo, tr)}</Button>
        ) : hits.length === 0 ? (
          <SectionEmpty>{tr("최근 90일 대화에 맞는 낱말이 없어요.", "No match in the last 90 days.")}</SectionEmpty>
        ) : null}
      </div>
    </div>
  );
}

function ChannelConversation({ agent, name, channelId, channels, places, sessions, onPage, spot, onLatest, focusLatest, isKo, tr }: {
  agent: Agent;
  name: string;
  channelId: string | null;
  channels: ConversationChannel[];
  places: Map<string, string>;
  sessions: DispatchedSession[] | null;
  onPage: (page: ConversationPage) => void;
  spot: ConversationSpot | null;
  onLatest: () => void;
  focusLatest: RefObject<boolean>;
  isKo: boolean;
  tr: Tr;
}) {
  const { turns, failed, retry, unavailable, ...older } = useAgentConversation(agent.id, channelId, onPage, spot?.before);
  const channel = channels.find((entry) => entry.channel_id === channelId) ?? null;
  const working = unavailable && !spot ? workingSessions(sessions ?? [], channel).filter((session) =>
    !turns?.some((turn) => running(turn) && turn.session_key === session.session_key)) : [];
  const problem = failed ? (
    <SectionErrorRetry
      message={turns ? tr("새 대화를 확인하지 못했어요.", "Could not check for new turns.") : tr("대화를 불러오지 못했어요.", "Could not load the conversation.")}
      retryLabel={tr("다시 시도", "Retry")}
      onRetry={retry}
    />
  ) : null;
  if (!turns || (turns.length === 0 && working.length === 0)) {
    return (
      <div className="px-4 py-5 sm:px-5">
        {problem ?? (turns
          ? <SectionEmpty>{tr("최근 90일 동안 끝난 대화가 없어요.", "No finished conversations in the last 90 days.")}</SectionEmpty>
          : <SectionLoading label={tr("대화를 불러오는 중이에요.", "Loading the conversation…")} />)}
      </div>
    );
  }
  return (
    <>
      {problem ? <div className="shrink-0 border-b border-(--line-soft) px-4 py-2 sm:px-5">{problem}</div> : null}
      <Log
        agent={agent}
        name={name}
        turns={turns}
        places={channelId === null && channels.length > 1 ? places : null}
        working={working}
        {...older}
        spot={spot}
        onLatest={onLatest}
        focusLatest={focusLatest}
        isKo={isKo}
        tr={tr}
      />
    </>
  );
}

export default function AgentConversation({ agent, sessions, spot, onSpot, locale, isKo, tr }: {
  agent: Agent;
  sessions: DispatchedSession[] | null;
  spot: ConversationSpot | null;
  onSpot: (spot: ConversationSpot | null) => void;
  locale: string;
  isKo: boolean;
  tr: Tr;
}) {
  const [chosenChannel, setChannelId] = useState<string | null>(null);
  const focusLatest = useRef(false);
  const channelId = spot ? null : chosenChannel;
  const [word, setWord] = useState("");
  const [seenSpot, setSeenSpot] = useState(spot);
  if (spot !== seenSpot) {
    setSeenSpot(spot);
    if (spot) {
      setChannelId(null);
      setWord("");
    }
  }
  const search = useConversationSearch(word, agent.id, FOUND_TURNS);
  const [channels, setChannels] = useState<ConversationChannel[]>([]);
  const [read, setRead] = useState<ReadonlySet<string | null>>(new Set());
  const onPage = useCallback((page: ConversationPage) => {
    if (page.channels) setChannels(page.channels);
    setRead((current) => new Set([...current, ...page.transcripts.map((turn) => turn.channel_id)]));
  }, []);
  const names = useDiscordChannels(
    channels.filter(threadParentName).map((channel) => channel.channel_id).filter((id, index) => index < NAMED_THREADS || read.has(id)),
  );
  const places = useMemo(
    () => new Map(channels.map((channel) => [channel.channel_id, channelTitle(channel, names[channel.channel_id], tr)])),
    [channels, names, tr],
  );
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
            onChange={(value) => { onSpot(null); setChannelId(value === ALL ? null : value); }}
            options={[
              { value: ALL, label: tr("모든 채널", "All channels") },
              ...channels.map((channel) => ({
                value: channel.channel_id,
                label: places.get(channel.channel_id) ?? channel.channel_id,
                description: [threadParentName(channel), formatRelativeTime(Date.parse(channel.last_at), isKo)].filter(Boolean).join(" · "),
              })),
            ]}
          />
        ) : null}
      </div>
      <div className="shrink-0 border-b border-(--line-soft) px-4 py-2 sm:px-5">
        <TextField
          type="search"
          size="sm"
          aria-label={tr("이 에이전트의 대화 찾기", "Search this agent's conversations")}
          placeholder={tr("최근 90일 대화에서 낱말 찾기", "Search the last 90 days")}
          prefix={<Search size={14} aria-hidden />}
          value={word}
          onChange={(event) => setWord(event.target.value)}
          clearable
          onClear={() => setWord("")}
        />
      </div>
      {search.asked ? <FoundConversations search={search} onOpen={onSpot} isKo={isKo} tr={tr} /> : <ChannelConversation
        key={`${agent.id}:${channelId ?? ALL}:${spot?.turnId ?? ""}`}
        agent={agent}
        name={name}
        channelId={channelId}
        channels={channels}
        places={places}
        sessions={sessions}
        onPage={onPage}
        spot={spot}
        onLatest={() => { focusLatest.current = true; onSpot(null); }}
        focusLatest={focusLatest}
        isKo={isKo}
        tr={tr}
      />}
    </div>
  );
}
