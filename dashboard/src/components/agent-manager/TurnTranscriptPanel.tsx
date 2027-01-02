import { useCallback, useEffect, useId, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent } from "react";
import { Link } from "react-router";
import { PageFrame } from "../../app/PageFrame";
import { useWorkspace } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { startAccessDenied } from "../startActions";
import { useVirtualizer } from "@tanstack/react-virtual";
import { Bot, Brain, ChevronDown, ChevronUp, CircleAlert, Copy, CornerDownRight, RefreshCw, Search, Wrench, X, type LucideIcon } from "lucide-react";
import { formatElapsedCompact } from "../../agent-insights";
import * as api from "../../api";
import {
  analyzeReplyInvitation,
  classifyTranscriptStop,
  detectTurnLoop,
  formatLoopSummary,
  formatStopBadgeLabel,
  searchTranscriptEvents,
  stepsFromTranscriptEvents,
} from "../../lib/agentObservability";
import { getProviderLabel } from "../../app/providerTheme";
import { Badge } from "../../kit/free/badge-clean";
import { IconButton } from "../../kit/free/icon-button-clean";
import { Button } from "../../kit/free/button-clean";
import type { TimingActor, TimingKind, TimingSpan } from "../../kit/pro/agent-timing";
import type { TurnToolCall } from "./TurnToolCallList";
import { CopyWell, DetailHeading, KIT_TOUCH_BUTTON, PropList } from "./CardDetailParts";
import {
  TurnTokenBudgetSection,
  TurnTraceViewsSection,
  isTranscriptTurnSettled,
  pairTranscriptToolEvents,
  resolveTranscriptCallStatus,
  type TranscriptTraceViewMode,
} from "./TurnTranscriptTraceViews";
import {
  formatTranscriptTimestamp,
  normalizeActiveEventIndex,
  parseTranscriptDate,
} from "./turn-transcript-utils";

import {
  TONE_STYLE,
  TRANSCRIPT_TONES,
  buildCopyText,
  copyText,
  eventBody,
  eventBodyLabel,
  eventTitle,
  eventTone,
  formatAxisOffset,
  formatEventStatus,
  orderTicks,
  shouldRefreshAgent,
  timeAxis,
  toneLabel,
  transcriptEvents,
  turnSpans,
  type TranscriptSource,
  type TranscriptTone,
} from "./TurnTranscriptModel";

export function buildTurnTiming(
  transcript: api.SessionTranscript,
  events: api.SessionTranscriptEvent[],
  tr: (ko: string, en: string) => string,
): { actors: TimingActor[]; spans: TimingSpan[]; duration: number } {
  const actorId = transcript.agent_id?.trim() || transcript.provider?.trim() || "agent";
  const actorName = transcript.agent_id?.trim() || (transcript.provider ? transcript.provider.toUpperCase() : tr("에이전트", "Agent"));
  const duration =
    transcript.duration_ms != null && transcript.duration_ms > 0
      ? Math.max(1, transcript.duration_ms / 1000)
      : Math.max(60, events.length * 15);
  const groups: { kind: TimingKind; weight: number; label: string }[] = [];
  for (let i = 0; i < events.length; i += 1) {
    const event = events[i];
    if (event.kind === "tool_use") {
      const next = events[i + 1];
      const paired = next?.kind === "tool_result" && (!next.tool_name || !event.tool_name || next.tool_name === event.tool_name);
      groups.push({ kind: "tool", weight: paired ? 2 : 1, label: eventTitle(event, tr) });
      if (paired) i += 1;
    } else if (event.kind === "tool_result") {
      groups.push({ kind: "tool", weight: 1, label: eventTitle(event, tr) });
    } else if (event.kind === "thinking") {
      groups.push({ kind: "thinking", weight: 1, label: eventTitle(event, tr) });
    } else {
      groups.push({ kind: "waiting", weight: 1, label: eventTitle(event, tr) });
    }
  }
  const totalWeight = groups.reduce((sum, item) => sum + item.weight, 0) || 1;
  let cursor = 0;
  const spans: TimingSpan[] = groups.map((group) => {
    const start = Number(cursor.toFixed(4));
    cursor += (group.weight / totalWeight) * duration;
    return { actor: actorId, kind: group.kind, start, end: Number(cursor.toFixed(4)), label: group.label };
  });
  return { actors: [{ id: actorId, name: actorName, kind: "agent", color: "var(--info)" }], spans, duration };
}

export function buildTurnToolCalls(
  transcript: api.SessionTranscript,
  events: api.SessionTranscriptEvent[],
  tr: (ko: string, en: string) => string,
): TurnToolCall[] {
  const parsed = parseTranscriptDate(transcript.created_at);
  const timePrefix = parsed ? parsed.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit", second: "2-digit" }) : null;
  const { pairedResultForUse, usedResult } = pairTranscriptToolEvents(events);
  const settled = isTranscriptTurnSettled(transcript, events);
  const calls: TurnToolCall[] = [];
  for (let i = 0; i < events.length; i += 1) {
    const event = events[i];
    const standaloneResult = event.kind === "tool_result" && !usedResult[i];
    if (event.kind !== "tool_use" && !standaloneResult) continue;
    const resultIndex = pairedResultForUse[i];
    const paired = resultIndex >= 0 ? events[resultIndex] : null;
    const name = event.tool_name || paired?.tool_name || tr("도구", "Tool");
    const input = (event.summary || event.content || paired?.summary || paired?.content || "—").replace(/\s+/g, " ").trim().slice(0, 600);
    calls.push({
      id: `${transcript.turn_id}-call-${calls.length + 1}`,
      tool: name,
      at: timePrefix ? `${timePrefix} #${calls.length + 1}` : `#${calls.length + 1}`,
      status: resolveTranscriptCallStatus(event, paired, { settled }),
      duration: measuredMs(event.exec_ms),
      tokens: event.tokens ?? undefined,
      input,
    });
  }

  return calls;
}

const measuredMs = (value: number | null | undefined) => value == null ? undefined : `${value} ms`;

interface TurnTranscriptPanelProps {
  source: TranscriptSource;
  tr: (ko: string, en: string) => string;
  isKo: boolean;
  title?: string;
  embedded?: boolean;
  diagnosis?: boolean;
}

const TONE_ICON: Record<TranscriptTone, LucideIcon> = {
  assistant: Bot,
  thinking: Brain,
  tool: Wrench,
  result: CornerDownRight,
  error: CircleAlert,
};

const ROW_GRID = "grid grid-cols-[minmax(0,15rem)_minmax(0,1fr)] gap-x-3 @max-[40rem]/run:grid-cols-[9.5rem_minmax(0,1fr)] @max-[30rem]/run:grid-cols-1";

function ToneTile({ tone, size = 18 }: { tone: TranscriptTone; size?: 18 | 22 }) {
  const Icon = TONE_ICON[tone];
  return (
    <span aria-hidden="true" className="grid shrink-0 place-items-center rounded-[5px]"
      style={{ width: size, height: size, color: TONE_STYLE[tone].text }}>
      <Icon size={size === 22 ? 13 : 11} />
    </span>
  );
}

const PROVIDER_CODE: Record<string, string> = { claude: "CL", codex: "CX", gemini: "GM", copilot: "CP", antigravity: "AG" };

function ProviderTile({ provider }: { provider: string | null }) {
  const key = (provider ?? "").toLowerCase().replace(/[^a-z]/g, "");
  return (
    <span aria-hidden="true" className="grid h-[22px] min-w-[22px] shrink-0 place-items-center rounded-md px-0.5 text-[11px] font-semibold uppercase tracking-tight text-(--fg)"
      style={{ background: `color-mix(in oklch, var(--${key || "api"}, var(--th-text-muted)) 26%, var(--th-card-bg))` }}>
      {PROVIDER_CODE[key] ?? (key.slice(0, 2) || "?")}
    </span>
  );
}

function AxisRow({ ticks, position, label, testId }: { ticks: { at: number; text: string }[]; position: (value: number) => number; label?: string; testId?: string }) {
  return (
    <div aria-hidden="true" className={`${ROW_GRID} h-6 px-2.5`} data-testid={testId}>
      <span className="truncate pt-1 text-[11px] text-(--fg-muted) @max-[30rem]/run:hidden">{label}</span>
      <div className="relative min-w-0">
        {ticks.map((tick, index) => (
          <span key={`${tick.at}-${index}`}
            className={`absolute top-1 whitespace-nowrap text-[11px] leading-4 text-(--fg-muted) ${index === 0 ? "" : index === ticks.length - 1 ? "-translate-x-full" : "-translate-x-1/2"} ${index % 2 === 1 ? "@max-[30rem]/run:invisible" : ""}`}
            style={{ left: `${position(tick.at)}%` }}>
            {tick.text}
          </span>
        ))}
      </div>
    </div>
  );
}

function GridLines({ positions }: { positions: number[] }) {
  return (
    <>
      {positions.map((left, index) => (
        <i key={index} aria-hidden="true" className="pointer-events-none absolute inset-y-0 border-l border-(--line-soft)" style={{ left: `${left}%` }} />
      ))}
    </>
  );
}

function TrackBar({ left, width, tone, label, failed }: { left: number; width: number; tone: TranscriptTone; label: string; failed?: boolean }) {
  const end = left + width;
  const inside = end > 84 && left < 16;
  const flip = end > 84 && !inside;
  const style = TONE_STYLE[tone];
  const labelStyle: CSSProperties = inside ? { left: `calc(${left}% + 4px)` } : flip ? { right: `calc(${100 - left}% + 4px)` } : { left: `calc(${end}% + 4px)` };
  return (
    <>
      <span className="absolute top-1/2 h-3.5 -translate-y-1/2 rounded motion-safe:transition-[left,width] motion-safe:duration-300"
        style={{ left: `${left}%`, width: `max(3px, ${width}%)`, background: style.bar, boxShadow: `inset 0 0 0 0.5px ${style.border}` }} />
      <span className={`absolute top-1/2 h-[18px] -translate-y-1/2 whitespace-nowrap rounded px-1 text-xs leading-[18px] ${failed ? "text-(--err-fg)" : "text-(--fg-dim)"}`}
        style={labelStyle}>
        {label}
      </span>
    </>
  );
}

function moveRowFocus(event: KeyboardEvent<HTMLElement>, selector: string) {
  if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
  const rows = Array.from(event.currentTarget.querySelectorAll<HTMLElement>(selector));
  const index = rows.indexOf(event.target as HTMLElement);
  if (index < 0) return;
  event.preventDefault();
  rows[Math.max(0, Math.min(rows.length - 1, index + (event.key === "ArrowDown" ? 1 : -1)))]?.focus();
}

export default function TurnTranscriptPanel({
  source,
  tr,
  isKo,
  title,
  embedded = false,
  diagnosis = false,
}: TurnTranscriptPanelProps) {
  const id = useId();
  const [transcripts, setTranscripts] = useState<api.SessionTranscript[]>([]);
  const [selectedTurnId, setSelectedTurnId] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [copyState, setCopyState] = useState<"idle" | "done" | "error">("idle");
  const [refreshNonce, setRefreshNonce] = useState(0);
  const [activeEventIndex, setActiveEventIndex] = useState<number | null>(null);
  const [traceView, setTraceView] = useState<TranscriptTraceViewMode>("timing");
  const [stepQuery, setStepQuery] = useState("");
  const [matchCursor, setMatchCursor] = useState(0);
  const requestSeqRef = useRef(0);
  const copyTimer = useRef(0);
  useEffect(() => () => window.clearTimeout(copyTimer.current), []);

  const scheduleSilentRefreshRef = useRef<() => void>(() => {});
  const prevRefreshSeedRef = useRef<{ targetKey: string; seed: string | number | null | undefined } | null>(null);

  useEffect(() => {
    let cancelled = false;
    let wsRefreshTimer: ReturnType<typeof setTimeout> | null = null;

    async function refresh(silent = false) {
      const requestId = requestSeqRef.current + 1;
      requestSeqRef.current = requestId;
      if (!silent) setLoading(true);
      setError(null);

      try {
        const next = await api.getAgentTranscripts(source.id, source.limit ?? 8);
        if (!cancelled && requestSeqRef.current === requestId) {
          setTranscripts(next);
        }
      } catch (fetchError) {
        if (!cancelled && requestSeqRef.current === requestId) {
          setError(
            diagnosis && startAccessDenied(fetchError)
              ? tr("대화 기록을 볼 권한이 없어요. 운영자에게 접근 권한을 확인해 주세요.", "You cannot read this transcript. Check access with the operator.")
              : fetchError instanceof Error
              ? fetchError.message
              : tr("턴 기록을 불러오지 못했어요.", "Failed to load transcripts."),
          );
        }
      } finally {
        if (!cancelled && requestSeqRef.current === requestId) {
          setLoading(false);
        }
      }
    }

    const scheduleSilentRefresh = () => {
      if (cancelled) return;
      if (wsRefreshTimer !== null) clearTimeout(wsRefreshTimer);
      wsRefreshTimer = setTimeout(() => {
        wsRefreshTimer = null;
        if (!cancelled) void refresh(true);
      }, 350);
    };
    scheduleSilentRefreshRef.current = scheduleSilentRefresh;

    const handleWs = (event: Event) => {
      if (shouldRefreshAgent(event, source.id)) {
        scheduleSilentRefresh();
      }
    };

    void refresh();
    window.addEventListener("pcd-ws-event", handleWs as EventListener);
    return () => {
      cancelled = true;
      scheduleSilentRefreshRef.current = () => {};
      if (wsRefreshTimer !== null) {
        clearTimeout(wsRefreshTimer);
        wsRefreshTimer = null;
      }
      window.removeEventListener("pcd-ws-event", handleWs as EventListener);
    };
  }, [refreshNonce, source.id, source.limit, source.type, tr, diagnosis]);

  useEffect(() => {
    const targetKey = `${source.type}:${source.id}:${source.limit ?? ""}`;
    const prev = prevRefreshSeedRef.current;
    if (!prev || prev.targetKey !== targetKey) {
      prevRefreshSeedRef.current = { targetKey, seed: source.refreshSeed };
      return;
    }
    if (source.refreshSeed !== prev.seed) {
      prev.seed = source.refreshSeed;
      scheduleSilentRefreshRef.current();
    }
  }, [source.type, source.id, source.limit, source.refreshSeed]);

  useEffect(() => {
    if (transcripts.length === 0) {
      setSelectedTurnId(null);
      return;
    }
    if (!selectedTurnId || !transcripts.some((item) => item.turn_id === selectedTurnId)) {
      setSelectedTurnId(transcripts[0].turn_id);
    }
  }, [selectedTurnId, transcripts]);

  const selectedTranscript =
    transcripts.find((item) => item.turn_id === selectedTurnId) ?? transcripts[0] ?? null;
  const events = useMemo(() => transcriptEvents(selectedTranscript), [selectedTranscript]);
  const stepListRef = useRef<HTMLDivElement | null>(null);
  const stepVirtualizer = useVirtualizer({
    count: events.length,
    getScrollElement: () => stepListRef.current,
    estimateSize: () => 44,
    overscan: 8,
  });
  const selectedEvent =
    activeEventIndex == null ? null : events[activeEventIndex] ?? null;
  const { toneCounts, toolCount } = useMemo(() => {
    const counts: Record<TranscriptTone, number> = {
      assistant: 0,
      thinking: 0,
      tool: 0,
      result: 0,
      error: 0,
    };
    let tools = 0;
    for (const event of events) {
      counts[eventTone(event)] += 1;
      if (event.kind === "tool_use") tools += 1;
    }
    return { toneCounts: counts, toolCount: tools };
  }, [events]);
  const errorCount = toneCounts.error;
  const timing = useMemo(
    () => (selectedTranscript ? buildTurnTiming(selectedTranscript, events, tr) : null),
    [selectedTranscript, events, tr],
  );
  const toolCalls = useMemo(
    () => (selectedTranscript ? buildTurnToolCalls(selectedTranscript, events, tr) : []),
    [selectedTranscript, events, tr],
  );
  const selectedStop = useMemo(
    () => (selectedTranscript ? classifyTranscriptStop(selectedTranscript, tr) : null),
    [selectedTranscript, tr],
  );
  const selectedLoop = useMemo(
    () => detectTurnLoop(stepsFromTranscriptEvents(events)),
    [events],
  );
  const selectedReply = useMemo(() => {
    if (!selectedTranscript || selectedStop) return null;
    const replyText =
      selectedTranscript.assistant_message?.trim() ||
      [...events].reverse().find((ev) => ev.kind === "assistant" && ev.content?.trim())?.content?.trim() ||
      "";
    return analyzeReplyInvitation(replyText);
  }, [selectedTranscript, selectedStop, events]);
  const matchedIndices = useMemo(
    () => searchTranscriptEvents(events, stepQuery),
    [events, stepQuery],
  );
  const matchedSet = useMemo(() => new Set(matchedIndices), [matchedIndices]);

  const jumpToMatch = (nextCursor: number) => {
    if (matchedIndices.length === 0) return;
    const wrapped = ((nextCursor % matchedIndices.length) + matchedIndices.length) % matchedIndices.length;
    const targetIdx = matchedIndices[wrapped]!;
    setMatchCursor(wrapped);
    setActiveEventIndex(targetIdx);
    (stepVirtualizer as { scrollToIndex?: (index: number, opts?: { align?: string }) => void }).scrollToIndex?.(targetIdx, { align: "center" });
  };

  const hasEvents = events.length > 0;
  useEffect(() => {
    setActiveEventIndex(hasEvents ? 0 : null);
    setMatchCursor(0);
    stepListRef.current?.scrollTo({ top: 0 });
  }, [selectedTranscript?.turn_id, hasEvents]);

  useEffect(() => {
    setMatchCursor(0);
    if (matchedIndices.length > 0) {
      const firstIdx = matchedIndices[0]!;
      setActiveEventIndex(firstIdx);
      (stepVirtualizer as { scrollToIndex?: (index: number, opts?: { align?: string }) => void }).scrollToIndex?.(firstIdx, { align: "center" });
    }
  }, [stepQuery, selectedTranscript?.turn_id]);

  useEffect(() => {
    setActiveEventIndex((prev) => normalizeActiveEventIndex(prev, events.length));
  }, [events.length]);

  const handleCopyAll = async () => {
    if (!selectedTranscript) return;
    try {
      await copyText(buildCopyText(selectedTranscript, events, tr));
      setCopyState("done");
    } catch (copyError) {
      console.error("Transcript copy failed:", copyError);
      setCopyState("error");
    }
    window.clearTimeout(copyTimer.current);
    copyTimer.current = window.setTimeout(() => setCopyState("idle"), 1800);
  };

  const transcriptsWithErrors = useMemo(() => new Set(transcripts.filter((transcript) => transcriptEvents(transcript).some((event) => eventTone(event) === "error"))), [transcripts]);
  const { spans, total } = useMemo(() => turnSpans(transcripts), [transcripts]);
  const axis = useMemo(() => timeAxis(total), [total]);
  const pct = (seconds: number) => (100 * seconds) / axis.range;
  const prompt = selectedTranscript?.user_message.trim() ?? "";
  const stepTicks = useMemo(() => orderTicks(events.length), [events.length]);
  const stepPct = (order: number) => (100 * order) / Math.max(1, events.length);

  return (
    <section
      className={`@container/run flex min-w-0 flex-col gap-5 ${embedded ? "" : "px-4 py-4 sm:px-5"}`}
      aria-labelledby={embedded ? undefined : `${id}-title`}
      aria-label={embedded ? title ?? tr("턴 기록", "Turn transcript") : undefined}
      data-testid="turn-transcript-panel"
    >
      <header className="flex min-w-0 flex-wrap items-start justify-between gap-3">
        {!embedded && (
          <div className="min-w-0 flex-1 @max-[30rem]/run:basis-full">
            <h4 id={`${id}-title`} className="m-0 text-sm font-medium text-(--fg)">
              {title ?? tr("턴 기록", "Turn transcript")}
            </h4>
            <p className="m-0 mt-0.5 text-xs text-(--fg-muted) [word-break:keep-all]">
              {tr("끝난 턴을 다시 살펴봐요.", "Replay completed turns.")}
            </p>
          </div>
        )}
        <div className="ml-auto flex shrink-0 flex-wrap gap-2">
          <Button variant="ghost" size="sm" className={KIT_TOUCH_BUTTON} icon={<RefreshCw />} onClick={() => setRefreshNonce((prev) => prev + 1)}>
            {tr("새로고침", "Refresh")}
          </Button>
          <Button variant="ghost" size="sm" className={KIT_TOUCH_BUTTON} icon={<Copy />} disabled={!selectedTranscript} onClick={() => void handleCopyAll()}>
            {copyState === "done"
              ? tr("복사됨", "Copied")
              : copyState === "error"
                ? tr("복사 실패", "Copy failed")
                : tr("전체 복사", "Copy all")}
          </Button>
        </div>
      </header>

      {loading ? (
        <div role="status" aria-label={tr("불러오는 중...", "Loading...")} className="flex flex-col gap-2">
          <span className="text-sm text-(--fg-muted)">{tr("불러오는 중...", "Loading...")}</span>
          {[72, 54, 88].map((width) => (
            <span key={width} aria-hidden="true" className="h-3 rounded bg-(--bg-3) motion-safe:animate-pulse" style={{ width: `${width}%` }} />
          ))}
        </div>
      ) : error ? (
        <p role="alert" className="m-0 rounded-(--r-md) bg-(--err-soft) px-3 py-2.5 text-sm text-(--err-fg) [overflow-wrap:anywhere]">
          {error}
        </p>
      ) : transcripts.length === 0 ? (
        <p className="m-0 py-4 text-sm text-(--fg-muted)">
          {diagnosis ? tr("아직 볼 수 있는 턴 기록이 없어요. 에이전트 연결 상태를 확인하거나 새로고침해 주세요.", "No accessible turns yet. Check the agent connection or refresh.") : tr("보여 줄 턴 기록이 없어요.", "No transcript available yet.")}
        </p>
      ) : (
        <>
          <section className="flex min-w-0 flex-col gap-1.5" aria-labelledby={`${id}-turns`}>
            <DetailHeading id={`${id}-turns`} aside={<span className="text-xs text-(--fg-muted)">{tr(`${transcripts.length}개 턴 · 공통 시간축`, `${transcripts.length} turns · shared time axis`)}</span>}>
              {tr("턴", "Turns")}
            </DetailHeading>
            <AxisRow ticks={axis.ticks.map((tick) => ({ at: tick, text: formatAxisOffset(tick, isKo) }))} position={pct} label={tr("시작 기준", "From first start")} testId="turn-transcript-time-axis" />
            <ul className="m-0 flex list-none flex-col gap-0.5 p-0" onKeyDown={(event) => moveRowFocus(event, "[data-turn]")} data-testid="turn-transcript-turns">
              {spans.map((span) => {
                const transcript = span.transcript;
                const selected = transcript.turn_id === selectedTranscript?.turn_id;
                const label = formatTranscriptTimestamp(transcript.created_at, isKo);
                const hasError = transcriptsWithErrors.has(transcript);
                const duration = span.duration == null ? tr("소요 미기록", "No duration") : formatElapsedCompact(span.duration * 1000, isKo);
                const meta = `${(transcript.provider ?? "unknown").toUpperCase()} · ${label}`;
                return (
                  <li key={transcript.turn_id} className="min-w-0">
                    <button type="button" data-turn={transcript.turn_id} aria-current={selected ? "true" : undefined}
                      aria-label={`${label}, ${meta}, ${duration}${hasError ? `, ${tr("오류 있음", "has errors")}` : ""}`}
                      onClick={() => setSelectedTurnId(transcript.turn_id)}
                      className={`${ROW_GRID} min-h-11 w-full items-center gap-y-1 rounded-(--r-sm) px-2.5 py-1 text-left transition-colors hover:bg-(--bg-3) focus-visible:-outline-offset-2 ${selected ? "bg-(--accent-soft)" : ""}`}>
                      <span className="flex min-w-0 items-center gap-2 text-[13px] leading-5 text-(--fg)">
                        <ProviderTile provider={transcript.provider} />
                        <span className="truncate" title={`${label} · ${meta}`}>{label}</span>
                      </span>
                      <span className="relative h-5 min-w-0">
                        <GridLines positions={axis.ticks.map(pct)} />
                        <TrackBar left={pct(span.start)} width={pct(span.duration ?? 0)} tone={hasError ? "error" : selected ? "tool" : "result"} label={duration} failed={hasError} />
                      </span>
                    </button>
                  </li>
                );
              })}
            </ul>
          </section>

          <TurnTokenBudgetSection transcripts={transcripts} isKo={isKo} tr={tr} />

          {selectedTranscript && (
            <section className="flex min-w-0 flex-col gap-4" aria-labelledby={`${id}-run`} data-testid="turn-transcript-run">
              <div className="flex min-w-0 flex-wrap items-center justify-between gap-3">
                <div className="flex min-w-0 flex-1 items-center gap-2.5">
                  <ProviderTile provider={selectedTranscript.provider} />
                  <div className="min-w-0">
                    <h5 id={`${id}-run`} className="m-0 truncate text-[13px] font-medium leading-5 text-(--fg) @max-[30rem]/run:whitespace-normal @max-[30rem]/run:[overflow-wrap:anywhere]">
                      {formatTranscriptTimestamp(selectedTranscript.created_at, isKo)}
                    </h5>
                    <p className="m-0 truncate text-xs leading-4 text-(--fg-muted)">
                      {getProviderLabel(selectedTranscript.provider ?? "unknown")}
                    </p>
                  </div>
                </div>
                <div className="flex flex-wrap items-center gap-1.5">
                  {selectedStop ? (
                    <Badge size="md" tone={selectedStop.kind === "quota" ? "warning" : "neutral"} dot>
                      {formatStopBadgeLabel(selectedStop, tr)}
                    </Badge>
                  ) : null}
                  {selectedLoop ? (
                    <Badge size="md" tone={selectedLoop.pattern === "contract" ? "danger" : "warning"} dot>
                      {tr("루프 감지", "Loop detected")}
                    </Badge>
                  ) : null}
                  {selectedReply?.asksUser ? (
                    <Badge size="md" tone="warning" dot>
                      {selectedReply.nudge === "go-ahead" ? tr("진행 확인 대기", "Needs go-ahead") : tr("답변 대기", "Awaiting reply")}
                    </Badge>
                  ) : null}
                </div>
              </div>
              <dl className="m-0 flex flex-wrap gap-x-5 gap-y-1 text-[13px] leading-5" data-testid="turn-transcript-summary">
                {([
                  [tr("소요", "Duration"), selectedTranscript.duration_ms != null ? formatElapsedCompact(selectedTranscript.duration_ms, isKo) : "—", false],
                  [tr("이벤트", "Events"), String(events.length), false],
                  [tr("도구", "Tools"), String(toolCount), false],
                  [tr("오류", "Errors"), String(errorCount), errorCount > 0],
                ] as const).map(([name, value, fail]) => (
                  <div key={name} className="flex items-baseline gap-1.5">
                    <dt className="text-(--fg-muted)">{name}</dt>
                    <dd className={`m-0 font-medium tabular-nums ${fail ? "text-(--err-fg)" : "text-(--fg)"}`}>{value}</dd>
                  </div>
                ))}
              </dl>
              <PropList items={[
                [tr("모델", "Model"), selectedTranscript.model],
                [tr("비용", "Cost"), selectedTranscript.cost_usd == null ? null : `$${selectedTranscript.cost_usd}`],
                [tr("현재 턴", "Current turn"), selectedTranscript.parent_turn_id || selectedTranscript.child_turn_ids?.length ? selectedTranscript.turn_id : null],
                [tr("부모 턴", "Parent turn"), selectedTranscript.parent_turn_id],
                [tr("자식 턴", "Child turns"), selectedTranscript.child_turn_ids?.join(", ")],
              ]} />

              {(selectedStop || selectedLoop || selectedReply) ? (
                <div data-testid="turn-transcript-diagnostics" className="flex min-w-0 flex-col gap-1 text-[13px] leading-5">
                  {selectedStop ? (
                    <p className="m-0 text-(--fg)">
                      <strong className="font-semibold">{formatStopBadgeLabel(selectedStop, tr)}</strong>
                      {" — "}
                      {selectedStop.kind === "quota"
                        ? tr("AI 서비스 사용량 한도로 멈췄어요.", "Stopped due to provider usage limits.")
                        : selectedStop.kind === "silent"
                          ? tr("출력이나 도구 실행 없이 종료된 빈 턴이에요.", "Ended with no output or tool calls.")
                          : tr("도구 호출 직후 마무리 응답 없이 끝난 턴이에요.", "Ended after a tool call without a closing reply.")}
                    </p>
                  ) : null}
                  {selectedLoop ? (
                    <p className="m-0 text-(--fg)">
                      <strong className="font-semibold">{tr("반복 패턴", "Loop pattern")}</strong>
                      {" — "}
                      {formatLoopSummary(selectedLoop, tr)}
                    </p>
                  ) : null}
                  {selectedReply ? (
                    <p className="m-0 text-(--fg) [overflow-wrap:anywhere]">
                      <strong className="font-semibold">
                        {selectedReply.nudge === "go-ahead"
                          ? tr("진행 확인 질문", "Go-ahead question")
                          : selectedReply.asksUser
                            ? tr("사용자 질문", "Question for you")
                            : tr("예고된 다음 단계", "Announced next step")}
                      </strong>
                      {": “"}
                      {selectedReply.quote}
                      {"”"}
                    </p>
                  ) : null}
                </div>
              ) : diagnosis ? <p data-testid="turn-transcript-diagnostics">{tr("이 기록에서 특정 원인을 확인하지 못했어요. 다른 턴이나 연결 상태를 확인해 주세요.", "No specific cause identified in this record. Check another turn or the connection.")}</p> : null}

              {prompt && <CopyWell title={tr("사용자 요청", "Prompt")} value={prompt} tr={tr} testId="turn-transcript-prompt" />}

              <TurnTraceViewsSection
                key={selectedTranscript.turn_id}
                events={events}
                timing={timing}
                toolCalls={toolCalls}
                view={traceView}
                onViewChange={setTraceView}
                tr={tr}
              />

              {traceView === "timing" && (
                <>
                  <section className="flex min-w-0 flex-col gap-1.5" aria-labelledby={`${id}-steps`}>
                <DetailHeading id={`${id}-steps`} aside={
                  <ul aria-hidden="true" className="m-0 flex list-none flex-wrap justify-end gap-x-3 gap-y-1 p-0 text-xs text-(--fg-dim)">
                    {TRANSCRIPT_TONES.map((tone) => (
                      <li key={tone} className="inline-flex items-center gap-1.5">
                        <i className="h-2 w-2.5 rounded-sm" style={{ background: TONE_STYLE[tone].bar, boxShadow: `inset 0 0 0 0.5px ${TONE_STYLE[tone].border}` }} />
                        {toneLabel(tone, tr)} {toneCounts[tone]}
                      </li>
                    ))}
                  </ul>
                }>
                  {tr("실행 단계", "Steps")}
                  {selectedEvent && <span className="ml-2 font-normal text-(--fg-muted)">{activeEventIndex! + 1}/{events.length}</span>}
                </DetailHeading>
                {events.length > 0 && (
                  <div className="flex min-w-0 flex-wrap items-center gap-2 py-1" data-testid="turn-transcript-search">
                    <div className="relative flex min-w-[12rem] flex-1 items-center">
                      <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 text-(--fg-muted)" />
                      <input
                        type="search"
                        value={stepQuery}
                        onChange={(e) => setStepQuery(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" && matchedIndices.length > 0) {
                            e.preventDefault();
                            jumpToMatch(e.shiftKey ? matchCursor - 1 : matchCursor + 1);
                          }
                        }}
                        placeholder={tr("단계·명령어·출력 검색…", "Find in steps, commands, output…")}
                        aria-label={tr("실행 단계 검색", "Search steps")}
                        data-testid="turn-transcript-search-input"
                        className="min-h-11 w-full rounded-(--r-sm) border border-(--line) bg-(--bg-2) pr-12 pl-8 sm:pr-9 text-xs text-(--fg) placeholder:text-(--fg-muted) focus:outline-2 focus:outline-offset-0 focus:outline-(--accent) sm:min-h-8 [&::-webkit-search-cancel-button]:hidden"
                      />
                      {stepQuery ? (
                        <IconButton
                          icon={<X size={13} />}
                          label={tr("검색어 지우기", "Clear search")}
                          onClick={() => setStepQuery("")}
                          className="absolute! right-0 sm:right-1.5"
                        />
                      ) : null}
                    </div>
                    {stepQuery.trim() ? (
                      <div className="flex shrink-0 items-center gap-1 text-xs text-(--fg-dim) tabular-nums" data-testid="turn-transcript-search-nav">
                        <span className="px-1.5">
                          {matchedIndices.length > 0 ? `${matchCursor + 1} / ${matchedIndices.length}` : tr("0건", "0 matches")}
                        </span>
                        <Button
                          variant="secondary"
                          size="sm"
                          className={KIT_TOUCH_BUTTON}
                          icon={<ChevronUp size={14} />}
                          disabled={matchedIndices.length <= 1}
                          aria-label={tr("이전 검색 결과", "Previous match")}
                          onClick={() => jumpToMatch(matchCursor - 1)}
                        />
                        <Button
                          variant="secondary"
                          size="sm"
                          className={KIT_TOUCH_BUTTON}
                          icon={<ChevronDown size={14} />}
                          disabled={matchedIndices.length <= 1}
                          aria-label={tr("다음 검색 결과", "Next match")}
                          onClick={() => jumpToMatch(matchCursor + 1)}
                        />
                      </div>
                    ) : null}
                  </div>
                )}
                {events.length === 0 ? (
                  <p className="m-0 py-3 text-sm text-(--fg-muted)">
                    {tr("이 턴에는 단계별 기록이 없어요.", "No structured events for this turn.")}
                  </p>
                ) : (
                  <div ref={stepListRef} className="max-h-[22rem] min-w-0 overflow-y-auto overscroll-contain" data-testid="turn-transcript-steps"
                    onKeyDown={(event) => moveRowFocus(event, "[data-step]")}>
                    <div className="sticky top-0 z-10 bg-(--bg-2)">
                      <AxisRow ticks={stepTicks.map((order) => ({ at: order, text: `#${order}` }))} position={(order) => stepPct(order - 0.5)} label={tr("이벤트 순서", "Event order")} />
                    </div>
                    <ul className="relative m-0 list-none p-0" style={{ height: stepVirtualizer.getTotalSize() }}>
                      {stepVirtualizer.getVirtualItems().map((item) => {
                        const index = item.index;
                        const event = events[index];
                        const tone = eventTone(event);
                        const name = eventTitle(event, tr);
                        const preview = (event.summary || eventBody(event)).replace(/\s+/g, " ").slice(0, 160);
                        const active = activeEventIndex === index;
                        return (
                          <li key={`${selectedTranscript.turn_id}-${index}`} ref={stepVirtualizer.measureElement} data-index={index}
                            className="absolute inset-x-0 top-0 pb-0.5" style={{ transform: `translateY(${item.start}px)` }}>
                            <button type="button" data-step={index} aria-current={active ? "true" : undefined}
                              aria-label={`${index + 1}. ${name}${preview ? `, ${preview}` : ""}`}
                              onClick={() => setActiveEventIndex(index)}
                              data-matched={matchedSet.has(index) ? "true" : undefined}
                              className={`${ROW_GRID} min-h-11 w-full items-center gap-y-1 rounded-(--r-sm) px-2.5 py-1 text-left transition-colors hover:bg-(--bg-3) focus-visible:-outline-offset-2 ${active ? "bg-(--accent-soft)" : matchedSet.has(index) ? "bg-[color-mix(in_oklch,var(--warn)_14%,transparent)]" : ""}`}>
                              <span className="flex min-w-0 items-center gap-2 text-[13px] leading-5">
                                <ToneTile tone={tone} />
                                <span className="min-w-0 truncate">
                                  <span className="font-medium text-(--fg)">{name}</span>
                                  {preview && <span className="ml-1.5 text-(--fg-muted)">{preview}</span>}
                                </span>
                              </span>
                              <span className="relative h-5 min-w-0">
                                <GridLines positions={stepTicks.map((order) => stepPct(order - 0.5))} />
                                <TrackBar left={stepPct(index)} width={stepPct(1)} tone={tone} label={tone === "error" ? `#${index + 1} · ${tr("오류", "Error")}` : `#${index + 1}`} failed={tone === "error"} />
                              </span>
                            </button>
                          </li>
                        );
                      })}
                    </ul>
                  </div>
                )}
              </section>

              {selectedEvent && (() => {
                const tone = eventTone(selectedEvent);
                const body = eventBody(selectedEvent);
                const name = eventTitle(selectedEvent, tr);
                return (
                  <section className="flex min-w-0 flex-col gap-4 border-t border-(--line-soft) pt-4" aria-labelledby={`${id}-step`} data-testid="turn-transcript-step-detail">
                    <div className="flex min-w-0 items-center gap-2.5">
                      <ToneTile tone={tone} size={22} />
                      <div className="min-w-0 flex-1">
                        <h5 id={`${id}-step`} className="m-0 truncate text-[13px] font-medium leading-5 text-(--fg)">{name}</h5>
                        <p className="m-0 text-xs leading-4 text-(--fg-muted)">{toneLabel(tone, tr)} · #{activeEventIndex! + 1}</p>
                      </div>
                      <Badge tone={tone === "error" ? "danger" : "neutral"} dot>{tone === "error" ? tr("오류", "Error") : toneLabel(tone, tr)}</Badge>
                    </div>
                    <PropList items={[
                      [tr("순서", "Order"), `${activeEventIndex! + 1} / ${events.length}`],
                      [tr("도구", "Tool"), selectedEvent.tool_name],
                      [tr("스팬", "Span"), selectedEvent.span_id],
                      [tr("부모 스팬", "Parent span"), selectedEvent.parent_span_id],
                      [tr("시작 오프셋", "Offset"), measuredMs(selectedEvent.offset_ms)],
                      [tr("실행", "Execution"), measuredMs(selectedEvent.exec_ms)],
                      [tr("큐 대기", "Queued"), measuredMs(selectedEvent.queued_ms)],
                      [tr("기다림", "Waiting"), measuredMs(selectedEvent.waiting_ms)],
                      [tr("토큰", "Tokens"), selectedEvent.tokens],
                      [tr("상태", "Status"), formatEventStatus(selectedEvent.status, tr)],
                      [tr("요약", "Summary"), selectedEvent.summary && selectedEvent.summary !== body ? selectedEvent.summary : null],
                    ]} />
                    {body
                      ? <CopyWell title={eventBodyLabel(selectedEvent, tr)} value={body} tr={tr} testId="turn-transcript-step-body" />
                      : <p className="m-0 text-sm text-(--fg-muted)">{tr("이 단계에는 본문이 없어요.", "This step has no body.")}</p>}
                  </section>
                );
              })()}
                </>
              )}
            </section>
          )}
        </>
      )}
    </section>
  );
}

export function ReplyDiagnosisPage({ isKo }: { isKo: boolean }) {
  const { agents, agentsFailed, refreshAgents } = useWorkspace();
  const tr = useCallback((ko: string, en: string) => isKo ? ko : en, [isKo]);
  const targets = agents.filter((agent) => !agent.id.startsWith("dispatched:"));
  const [choice, setChoice] = useState("");
  const target = !agentsFailed && (targets.length === 1 ? targets[0] : targets.find((agent) => agent.id === choice));
  return (
    <PageFrame testId="reply-diagnosis-page" title={tr("대화 진단", "Diagnose a reply")}>
      {agentsFailed ? <div role="alert">
        <p>{tr("에이전트 목록을 읽지 못했어요. 연결과 접근 권한을 확인해 주세요.", "Could not read the agent list. Check connectivity and access.")}</p>
        <Button onClick={refreshAgents}>{tr("다시 시도", "Retry")}</Button>
      </div> : targets.length === 0 ? <p role="status">{tr("연결된 에이전트가 없어요.", "No agents are connected.")}{" "}<Link to="/agents">{tr("에이전트 연결 확인", "Check agent connections")}</Link></p> : <>
        {targets.length > 1 && <label className="grid gap-2 text-sm">
          {tr("답변을 확인할 에이전트", "Agent to diagnose")}
          <select className="min-h-11 rounded border border-[var(--line)] bg-[var(--bg-1)] px-3" value={target ? target.id : ""} onChange={(event) => setChoice(event.target.value)}>
            <option value="">{tr("선택해 주세요", "Choose an agent")}</option>
            {targets.map((agent) => <option key={agent.id} value={agent.id}>{localeName(isKo ? "ko" : "en", agent)}</option>)}
          </select>
        </label>}
        {target ? <TurnTranscriptPanel key={target.id} source={{ type: "agent", id: target.id }} tr={tr} isKo={isKo} diagnosis /> : null}
      </>}
    </PageFrame>
  );
}
