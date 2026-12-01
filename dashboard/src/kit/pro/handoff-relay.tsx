// Clean-room implementation from public specification (handoff-relay-clean.md).
// No affectUI Pro source, registry, bundle, or proprietary assets were accessed or used.
"use client";

import {
  ArrowRight,
  CheckCircle2,
  CornerDownRight,
  Pause,
  Play,
  RotateCcw,
  X,
  XCircle,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type ReactNode,
} from "react";

export type RelayEndStatus = "approved" | "failed";

export interface RelayAgent {
  id: string;
  name: string;
  role?: string;
  model?: string;
  doing?: string;
  color?: string;
}

export interface RelayEvent {
  /** Milliseconds from the start of the run */
  at: number;
  agent: string;
  text: string;
  to?: string;
  end?: RelayEndStatus;
  note?: string;
  logo?: ReactNode;
  logoFill?: boolean;
  cost?: number;
}

export interface HandoffRelayLabels {
  title: string;
  empty: string;
  emptyLog: string;
  waitingLog: string;
  restart: string;
  pause: string;
  resume: string;
  replay: string;
  close: string;
  jumpTo: string;
  toWord: string;
  approved: string;
  failed: string;
  stateActive: string;
  stateDone: string;
  stateWaiting: string;
  stateFailed: string;
  holdingBaton: (name: string, doing?: string) => string;
  finishedStatus: (status: RelayEndStatus, text: string) => string;
  logLabel: string;
  agentsLabel: string;
}

export interface HandoffRelayProps {
  agents?: RelayAgent[];
  events?: RelayEvent[];
  task?: string;
  title?: string;
  /** External clock in ms – disables internal timer and playback buttons */
  time?: number;
  autoPlay?: boolean;
  speed?: number;
  formatCost?: (amount: number) => string;
  onHandoff?: (from: string, to: string) => void;
  onFinish?: () => void;
  labels?: Partial<HandoffRelayLabels>;
  className?: string;
  style?: CSSProperties;
}

const DEFAULT_PALETTE = [
  "#2563eb",
  "#8b5cf6",
  "#d97706",
  "#059669",
  "#db2777",
  "#0891b2",
  "#4f46e5",
  "#65a30d",
];

const DEFAULT_LABELS: HandoffRelayLabels = {
  title: "Handoff Relay",
  empty: "연결된 릴레이 에이전트가 없습니다.",
  emptyLog: "아직 기록된 실행 이벤트가 없습니다.",
  waitingLog: "실행 시작 대기 중…",
  restart: "처음부터 다시 보기",
  pause: "일시정지",
  resume: "재생",
  replay: "다시 재생",
  close: "카드 닫기",
  jumpTo: "바통 수신 시점으로 이동",
  toWord: "to",
  approved: "승인 완료",
  failed: "실패",
  stateActive: "작업 중",
  stateDone: "전달 완료",
  stateWaiting: "대기 중",
  stateFailed: "실패",
  holdingBaton: (name, doing) => (doing ? `${name} · ${doing}` : `${name} 작업 진행 중`),
  finishedStatus: (status, text) =>
    status === "approved" ? `실행 승인 완료: ${text}` : `실행 중단: ${text}`,
  logLabel: "릴레이 실행 로그",
  agentsLabel: "릴레이 에이전트 체인",
};

export function formatRelayCost(amount: number): string {
  if (!Number.isFinite(amount) || amount <= 0) return "$0.00";
  if (amount < 0.01) return `$${amount.toFixed(4)}`;
  return `$${amount.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}

export function formatRelayElapsed(ms: number): string {
  const safe = Number.isFinite(ms) ? Math.max(0, ms) : 0;
  if (safe < 60_000) return `${(safe / 1000).toFixed(1)}s`;
  const sec = Math.floor(safe / 1000);
  return `${Math.floor(sec / 60)}m ${String(sec % 60).padStart(2, "0")}s`;
}

/** Deterministic symmetric 5x5 pixel mark derived from stable agent id */
export function relayPixelMatrix(seed: string): boolean[] {
  const key = String(seed || "agent");
  let hash = 2166136261;
  for (let i = 0; i < key.length; i += 1) {
    hash ^= key.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  const half: boolean[] = [];
  let lit = 0;
  for (let i = 0; i < 15; i += 1) {
    const bit = ((hash >>> (i % 24)) ^ (hash >>> ((i * 3) % 19))) & 1;
    const on = bit === 1;
    half.push(on);
    if (on) lit += 1;
  }
  if (lit < 5) {
    half[0] = true;
    half[4] = true;
    half[7] = true;
    half[12] = true;
  }
  const grid: boolean[] = [];
  for (let r = 0; r < 5; r += 1) {
    const c0 = half[r * 3];
    const c1 = half[r * 3 + 1];
    const c2 = half[r * 3 + 2];
    grid.push(c0, c1, c2, c1, c0);
  }
  return grid;
}

function PixelMark({
  id,
  color,
  twinkle,
  size = "md",
}: {
  id: string;
  color: string;
  twinkle?: boolean;
  size?: "sm" | "md";
}) {
  const cells = useMemo(() => relayPixelMatrix(id), [id]);
  return (
    <span
      className="aui-handoff-relay-mark"
      data-size={size}
      data-twinkle={twinkle || undefined}
      style={{ "--aui-handoff-relay-mark-color": color } as CSSProperties}
      aria-hidden="true"
    >
      {cells.map((on, idx) => {
        const row = Math.floor(idx / 5);
        const col = idx % 5;
        return (
          <i
            key={idx}
            data-on={on || undefined}
            style={on && twinkle ? { animationDelay: `${(row + col) * 85}ms` } : undefined}
          />
        );
      })}
    </span>
  );
}

function useReducedMotion() {
  const [reduced, setReduced] = useState(
    () => typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches === true,
  );
  useEffect(() => {
    const mq = window.matchMedia?.("(prefers-reduced-motion: reduce)");
    if (!mq) return;
    const sync = () => setReduced(mq.matches);
    sync();
    mq.addEventListener("change", sync);
    return () => mq.removeEventListener("change", sync);
  }, []);
  return reduced;
}

export function HandoffRelay({
  agents: rawAgents = [],
  events: rawEvents = [],
  task,
  title,
  time,
  autoPlay = true,
  speed = 1,
  formatCost = formatRelayCost,
  onHandoff,
  onFinish,
  labels: labelOverrides,
  className,
  style,
}: HandoffRelayProps) {
  const uid = useId();
  const copy = useMemo(() => ({ ...DEFAULT_LABELS, ...labelOverrides }), [labelOverrides]);
  const heading = title ?? copy.title;
  const reduced = useReducedMotion();
  const controlledTime = typeof time === "number" && Number.isFinite(time) ? Math.max(0, time) : undefined;
  const safeSpeed = typeof speed === "number" && Number.isFinite(speed) && speed > 0 ? Math.min(20, Math.max(0.1, speed)) : 1;

  const agents = useMemo(
    () =>
      (Array.isArray(rawAgents) ? rawAgents : [])
        .filter((a): a is RelayAgent => Boolean(a && typeof a === "object" && a.id))
        .map((a, idx) => ({
          ...a,
          id: String(a.id),
          name: String(a.name || a.id),
          color: a.color || DEFAULT_PALETTE[idx % DEFAULT_PALETTE.length],
        })),
    [rawAgents],
  );

  const agentById = useMemo(() => new Map(agents.map((a) => [a.id, a])), [agents]);

  const sortedEvents = useMemo(
    () =>
      (Array.isArray(rawEvents) ? rawEvents : [])
        .filter((e): e is RelayEvent => Boolean(e && typeof e === "object"))
        .map((e, idx) => ({
          ...e,
          _idx: idx,
          at: typeof e.at === "number" && Number.isFinite(e.at) ? Math.max(0, e.at) : 0,
          agent: String(e.agent ?? ""),
          text: String(e.text ?? ""),
          to: e.to ? String(e.to) : undefined,
        }))
        .sort((a, b) => (a.at !== b.at ? a.at - b.at : a._idx - b._idx)),
    [rawEvents],
  );

  const totalDuration = sortedEvents.length ? sortedEvents[sortedEvents.length - 1].at : 0;

  const [internalMs, setInternalMs] = useState<number>(() => {
    if (controlledTime !== undefined) return controlledTime;
    if (autoPlay && reduced) return totalDuration;
    return 0;
  });
  const [playing, setPlaying] = useState<boolean>(() =>
    controlledTime === undefined && autoPlay && !reduced && totalDuration > 0,
  );
  const [focusedIdx, setFocusedIdx] = useState(0);
  const [openAgentId, setOpenAgentId] = useState<string | null>(null);

  const agentBtnRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const closeBtnRef = useRef<HTMLButtonElement | null>(null);
  const logListRef = useRef<HTMLOListElement | null>(null);
  const callbacksRef = useRef({ onHandoff, onFinish });
  callbacksRef.current = { onHandoff, onFinish };

  const prevMsRef = useRef<number>(controlledTime ?? internalMs);
  const finishedNotifiedRef = useRef<boolean>(false);

  const nowMs = controlledTime !== undefined ? controlledTime : Math.min(internalMs, totalDuration);
  const isFinished = sortedEvents.length > 0 && nowMs >= totalDuration;

  useEffect(() => {
    if (controlledTime !== undefined) return;
    if (reduced && playing) {
      setInternalMs(totalDuration);
      setPlaying(false);
    }
  }, [reduced, playing, controlledTime, totalDuration]);

  useEffect(() => {
    if (controlledTime !== undefined || !playing || reduced || totalDuration <= 0) return;
    let frame = 0;
    let last = performance.now();
    const step = (now: number) => {
      const delta = Math.max(0, now - last) * safeSpeed;
      last = now;
      setInternalMs((prev) => {
        const next = Math.min(totalDuration, prev + delta);
        if (next >= totalDuration) {
          setPlaying(false);
        }
        return next;
      });
      frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
    return () => cancelAnimationFrame(frame);
  }, [controlledTime, playing, reduced, totalDuration, safeSpeed]);

  // Fire onHandoff and onFinish when advancing forward across event timestamps
  useEffect(() => {
    const prev = prevMsRef.current;
    if (nowMs > prev) {
      for (const ev of sortedEvents) {
        if (ev.at > prev && ev.at <= nowMs && ev.to) {
          callbacksRef.current.onHandoff?.(ev.agent, ev.to);
        }
      }
      if (totalDuration > 0 && prev < totalDuration && nowMs >= totalDuration && !finishedNotifiedRef.current) {
        finishedNotifiedRef.current = true;
        callbacksRef.current.onFinish?.();
      }
    } else if (nowMs < prev) {
      finishedNotifiedRef.current = false;
    }
    prevMsRef.current = nowMs;
  }, [nowMs, sortedEvents, totalDuration]);

  const visibleEvents = useMemo(
    () => sortedEvents.filter((ev) => ev.at <= nowMs),
    [sortedEvents, nowMs],
  );

  // Scroll log smoothly to newest entry
  useEffect(() => {
    const el = logListRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
  }, [visibleEvents.length]);

  // Focus Close button when opening an agent detail card
  useEffect(() => {
    if (openAgentId) {
      closeBtnRef.current?.focus();
    }
  }, [openAgentId]);

  // Compute baton trajectory, active holder, passed links, and arrival times per agent
  const relayState = useMemo(() => {
    const arrivalAt = new Map<string, number>();
    const passedEdges = new Set<number>();
    if (!agents.length) {
      return {
        holderId: null as string | null,
        holderIndex: -1,
        endEvent: undefined as (RelayEvent & { _idx: number }) | undefined,
        totalCost: 0,
        arrivalAt,
        passedEdges,
      };
    }

    let holderId = agents[0].id;
    arrivalAt.set(holderId, 0);
    for (const ev of sortedEvents) {
      if (ev.to && !arrivalAt.has(ev.to)) {
        arrivalAt.set(ev.to, ev.at);
      }
    }

    let totalCost = 0;
    let endEvent: (RelayEvent & { _idx: number }) | undefined;

    for (const ev of visibleEvents) {
      if (typeof ev.cost === "number" && Number.isFinite(ev.cost) && ev.cost > 0) {
        totalCost += ev.cost;
      }
      if (ev.to && agentById.has(ev.to)) {
        const fromIdx = agents.findIndex((a) => a.id === holderId);
        const toIdx = agents.findIndex((a) => a.id === ev.to);
        if (fromIdx >= 0 && toIdx > fromIdx) {
          for (let k = fromIdx; k < toIdx; k += 1) passedEdges.add(k);
        }
        holderId = ev.to;
      }
      if (ev.end) {
        endEvent = ev;
      }
    }

    const holderIndex = agents.findIndex((a) => a.id === holderId);
    return { holderId, holderIndex, endEvent, totalCost, arrivalAt, passedEdges };
  }, [agents, agentById, sortedEvents, visibleEvents]);

  const statusOfAgent = useCallback(
    (agent: RelayAgent, idx: number): "active" | "done" | "waiting" | "failed" => {
      if (relayState.endEvent) {
        if (agent.id === relayState.holderId) {
          return relayState.endEvent.end === "failed" ? "failed" : "done";
        }
        return idx < relayState.holderIndex || relayState.passedEdges.has(idx) ? "done" : "waiting";
      }
      if (agent.id === relayState.holderId) return "active";
      if (idx < relayState.holderIndex || relayState.passedEdges.has(idx)) return "done";
      return "waiting";
    },
    [relayState],
  );

  const stateWord = (st: "active" | "done" | "waiting" | "failed") =>
    st === "active"
      ? copy.stateActive
      : st === "done"
        ? copy.stateDone
        : st === "failed"
          ? copy.stateFailed
          : copy.stateWaiting;

  const closeCard = (restoreFocus = true) => {
    const currentId = openAgentId;
    setOpenAgentId(null);
    if (restoreFocus && currentId) {
      const idx = agents.findIndex((a) => a.id === currentId);
      if (idx >= 0) {
        requestAnimationFrame(() => agentBtnRefs.current[idx]?.focus());
      }
    }
  };

  const onAgentKeyDown = (e: KeyboardEvent<HTMLButtonElement>, index: number) => {
    if (!agents.length) return;
    let next = index;
    if (e.key === "ArrowRight") next = Math.min(agents.length - 1, index + 1);
    else if (e.key === "ArrowLeft") next = Math.max(0, index - 1);
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = agents.length - 1;
    else return;
    e.preventDefault();
    setFocusedIdx(next);
    agentBtnRefs.current[next]?.focus();
  };

  const restartRun = () => {
    finishedNotifiedRef.current = false;
    prevMsRef.current = 0;
    if (reduced) {
      setInternalMs(totalDuration);
      setPlaying(false);
    } else {
      setInternalMs(0);
      setPlaying(totalDuration > 0);
    }
  };

  const togglePlay = () => {
    if (isFinished) {
      restartRun();
      return;
    }
    if (reduced) {
      setInternalMs(totalDuration);
      setPlaying(false);
      return;
    }
    setPlaying((p) => !p);
  };

  const jumpToAgent = (agentId: string) => {
    const targetMs = relayState.arrivalAt.get(agentId) ?? 0;
    setPlaying(false);
    finishedNotifiedRef.current = targetMs >= totalDuration && totalDuration > 0;
    prevMsRef.current = targetMs;
    setInternalMs(targetMs);
    closeCard(true);
  };

  const activeHolder = relayState.holderId ? agentById.get(relayState.holderId) : undefined;
  const latestHolderEvent = [...visibleEvents].reverse().find((ev) => ev.agent === relayState.holderId);
  const footerText = relayState.endEvent
    ? copy.finishedStatus(relayState.endEvent.end!, relayState.endEvent.text)
    : activeHolder
      ? copy.holdingBaton(activeHolder.name, activeHolder.doing || latestHolderEvent?.text)
      : copy.empty;

  const openAgent = openAgentId ? agentById.get(openAgentId) : undefined;
  const openAgentEvents = useMemo(
    () => (openAgent ? sortedEvents.filter((ev) => ev.agent === openAgent.id || ev.to === openAgent.id) : []),
    [openAgent, sortedEvents],
  );

  return (
    <section
      className={["aui-handoff-relay", className].filter(Boolean).join(" ")}
      style={style}
      aria-label={heading}
    >
      <style href="aui-handoff-relay" precedence="default">
        {css}
      </style>

      <div className="aui-handoff-relay-sr" role="status" aria-live="polite">
        {footerText}
      </div>

      {/* Header */}
      <header className="aui-handoff-relay-head">
        <div className="aui-handoff-relay-titles">
          <h3 className="aui-handoff-relay-title">{heading}</h3>
          {task && (
            <p className="aui-handoff-relay-task" title={task}>
              {task}
            </p>
          )}
        </div>
        <div className="aui-handoff-relay-metrics" aria-label="실행 비용 및 시간">
          <span className="aui-handoff-relay-cost">{formatCost(relayState.totalCost)}</span>
          <span className="aui-handoff-relay-sep" aria-hidden="true">
            ·
          </span>
          <span className="aui-handoff-relay-clock">
            {formatRelayElapsed(nowMs)}
            {totalDuration > 0 ? ` / ${formatRelayElapsed(totalDuration)}` : ""}
          </span>
        </div>
      </header>

      {/* Relay Chain */}
      {agents.length === 0 ? (
        <div className="aui-handoff-relay-empty">{copy.empty}</div>
      ) : (
        <div className="aui-handoff-relay-lane-scroll">
          <div className="aui-handoff-relay-lane" role="toolbar" aria-label={copy.agentsLabel}>
            {agents.map((agent, idx) => {
              const st = statusOfAgent(agent, idx);
              const isOpen = openAgentId === agent.id;
              const edgePassed = relayState.passedEdges.has(idx);
              return (
                <div key={agent.id} className="aui-handoff-relay-step">
                  <button
                    ref={(el) => {
                      agentBtnRefs.current[idx] = el;
                    }}
                    type="button"
                    className="aui-handoff-relay-agent"
                    data-state={st}
                    tabIndex={Math.min(focusedIdx, agents.length - 1) === idx ? 0 : -1}
                    aria-expanded={isOpen}
                    aria-controls={isOpen ? `${uid}-card` : undefined}
                    aria-label={`${agent.name}${agent.role ? `, ${agent.role}` : ""} — ${stateWord(st)}`}
                    onFocus={() => setFocusedIdx(idx)}
                    onKeyDown={(e) => onAgentKeyDown(e, idx)}
                    onClick={() => {
                      setFocusedIdx(idx);
                      setOpenAgentId((cur) => (cur === agent.id ? null : agent.id));
                    }}
                  >
                    <span
                      className="aui-handoff-relay-tile"
                      style={{ "--aui-handoff-relay-tint": agent.color } as CSSProperties}
                    >
                      <PixelMark
                        id={agent.id}
                        color={agent.color ?? DEFAULT_PALETTE[0]}
                        twinkle={st === "active" && !reduced}
                      />
                    </span>
                    <span className="aui-handoff-relay-name" title={agent.name}>
                      {agent.name}
                    </span>
                    {agent.role && (
                      <span className="aui-handoff-relay-role" title={agent.role}>
                        {agent.role}
                      </span>
                    )}
                  </button>

                  {idx < agents.length - 1 && (
                    <div
                      className="aui-handoff-relay-connector"
                      data-passed={edgePassed || undefined}
                      data-sparking={(edgePassed && playing && !reduced) || undefined}
                      aria-hidden="true"
                    >
                      <span className="aui-handoff-relay-line" />
                      <span
                        className="aui-handoff-relay-spark"
                        style={{ animationDelay: `${idx * 260}ms` }}
                      />
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </div>
      )}

      {/* Agent Detail Dialog Card */}
      {openAgent && (
        <div
          id={`${uid}-card`}
          role="dialog"
          aria-modal="false"
          aria-label={`${openAgent.name} 상세 정보`}
          className="aui-handoff-relay-dialog"
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.stopPropagation();
              closeCard(true);
            }
          }}
        >
          <div className="aui-handoff-relay-dialog-head">
            <div className="aui-handoff-relay-dialog-who">
              <PixelMark id={openAgent.id} color={openAgent.color ?? DEFAULT_PALETTE[0]} />
              <div className="aui-handoff-relay-dialog-meta">
                <strong>{openAgent.name}</strong>
                <span>{[openAgent.role, openAgent.model].filter(Boolean).join(" · ") || openAgent.id}</span>
              </div>
            </div>
            <button
              ref={closeBtnRef}
              type="button"
              className="aui-handoff-relay-icon-btn"
              aria-label={copy.close}
              onClick={() => closeCard(true)}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </div>

          {openAgent.doing && <p className="aui-handoff-relay-dialog-doing">{openAgent.doing}</p>}

          {openAgentEvents.length > 0 && (
            <ul className="aui-handoff-relay-dialog-events">
              {openAgentEvents.slice(0, 4).map((ev) => (
                <li key={`${ev._idx}-${ev.at}`}>
                  <span className="aui-handoff-relay-dialog-at">{formatRelayElapsed(ev.at)}</span>
                  <span>{ev.text}</span>
                </li>
              ))}
            </ul>
          )}

          {controlledTime === undefined && relayState.arrivalAt.has(openAgent.id) && (
            <div className="aui-handoff-relay-dialog-actions">
              <button
                type="button"
                className="aui-handoff-relay-jump-btn"
                onClick={() => jumpToAgent(openAgent.id)}
              >
                <CornerDownRight size={14} aria-hidden="true" />
                <span>
                  {copy.jumpTo} ({formatRelayElapsed(relayState.arrivalAt.get(openAgent.id) ?? 0)})
                </span>
              </button>
            </div>
          )}
        </div>
      )}

      {/* Event Log (fixed 5-line frame) */}
      <ol ref={logListRef} className="aui-handoff-relay-log" aria-label={copy.logLabel}>
        {sortedEvents.length === 0 ? (
          <li className="aui-handoff-relay-log-empty">{copy.emptyLog}</li>
        ) : visibleEvents.length === 0 ? (
          <li className="aui-handoff-relay-log-empty">{copy.waitingLog}</li>
        ) : (
          visibleEvents.map((ev) => {
            const fromAgent = agentById.get(ev.agent);
            const toAgent = ev.to ? agentById.get(ev.to) : undefined;
            return (
              <li
                key={`${ev._idx}-${ev.at}`}
                className="aui-handoff-relay-log-item"
                data-end={ev.end || undefined}
              >
                <span
                  className="aui-handoff-relay-log-logo"
                  data-fill={ev.logoFill || undefined}
                  aria-hidden="true"
                >
                  {ev.logo ?? (
                    <PixelMark
                      id={fromAgent?.id ?? ev.agent}
                      color={fromAgent?.color ?? DEFAULT_PALETTE[0]}
                      size="sm"
                    />
                  )}
                </span>

                <div className="aui-handoff-relay-log-body">
                  <span className="aui-handoff-relay-log-actors">
                    <strong>{fromAgent?.name ?? ev.agent}</strong>
                    {toAgent && (
                      <>
                        <span className="aui-handoff-relay-sr"> {copy.toWord} </span>
                        <ArrowRight size={12} aria-hidden="true" className="aui-handoff-relay-arrow" />
                        <strong>{toAgent.name}</strong>
                      </>
                    )}
                  </span>

                  <span className="aui-handoff-relay-log-text">{ev.text}</span>
                  {ev.note && <span className="aui-handoff-relay-log-note">· {ev.note}</span>}

                  {ev.end && (
                    <span className="aui-handoff-relay-badge" data-end={ev.end}>
                      {ev.end === "approved" ? (
                        <CheckCircle2 size={12} aria-hidden="true" />
                      ) : (
                        <XCircle size={12} aria-hidden="true" />
                      )}
                      {ev.end === "approved" ? copy.approved : copy.failed}
                    </span>
                  )}
                </div>

                <span className="aui-handoff-relay-log-time">{formatRelayElapsed(ev.at)}</span>
              </li>
            );
          })
        )}
      </ol>

      {/* Footer */}
      <footer className="aui-handoff-relay-foot">
        <div
          className="aui-handoff-relay-status"
          data-end={relayState.endEvent?.end || undefined}
          title={footerText}
        >
          <span className="aui-handoff-relay-dot" aria-hidden="true" />
          <span className="aui-handoff-relay-status-text">{footerText}</span>
        </div>

        {controlledTime === undefined && agents.length > 0 && sortedEvents.length > 0 && (
          <div className="aui-handoff-relay-controls">
            <button
              type="button"
              className="aui-handoff-relay-ctrl-btn"
              aria-label={copy.restart}
              title={copy.restart}
              onClick={restartRun}
            >
              <RotateCcw size={16} aria-hidden="true" />
            </button>

            <button
              type="button"
              className="aui-handoff-relay-ctrl-btn aui-handoff-relay-ctrl-primary"
              aria-label={isFinished ? copy.replay : playing ? copy.pause : copy.resume}
              onClick={togglePlay}
            >
              {isFinished ? (
                <>
                  <RotateCcw size={15} aria-hidden="true" />
                  <span>{copy.replay}</span>
                </>
              ) : playing ? (
                <>
                  <Pause size={15} aria-hidden="true" />
                  <span>{copy.pause}</span>
                </>
              ) : (
                <>
                  <Play size={15} aria-hidden="true" />
                  <span>{copy.resume}</span>
                </>
              )}
            </button>
          </div>
        )}
      </footer>
    </section>
  );
}

const css = /* css */ `
.aui-handoff-relay {
  --aui-handoff-relay-bg: var(--aui-bg-2, #ffffff);
  --aui-handoff-relay-subtle: var(--aui-bg-1, #f8fafc);
  --aui-handoff-relay-ink: var(--aui-fg, #182235);
  --aui-handoff-relay-dim: var(--aui-fg-dim, #465269);
  --aui-handoff-relay-muted: var(--aui-fg-muted, #64748b);
  --aui-handoff-relay-faint: var(--aui-fg-faint, #8693a5);
  --aui-handoff-relay-line: var(--aui-line, #e2e8f0);
  --aui-handoff-relay-line-soft: var(--aui-line-soft, #eef2f6);
  --aui-handoff-relay-link: var(--aui-accent, #2563eb);
  --aui-handoff-relay-ok: var(--aui-ok, #15803d);
  --aui-handoff-relay-ok-bg: rgba(21, 128, 61, 0.1);
  --aui-handoff-relay-err: var(--aui-err, #dc2626);
  --aui-handoff-relay-err-bg: rgba(220, 38, 38, 0.1);
  --aui-handoff-relay-focus: var(--aui-focus, #2563eb);
  box-sizing: border-box;
  container-type: inline-size;
  width: 100%;
  min-width: 0;
  border: 1px solid var(--aui-handoff-relay-line);
  border-radius: var(--aui-r-xl, 18px);
  background: var(--aui-handoff-relay-bg);
  color: var(--aui-handoff-relay-ink);
  box-shadow: var(--aui-shadow-sm, 0 8px 24px rgba(15, 23, 42, 0.05));
  font: 13px/1.5 var(--aui-font-sans, "Inter", ui-sans-serif, system-ui, sans-serif);
  word-break: keep-all;
  overflow-wrap: anywhere;
}
.aui-handoff-relay *, .aui-handoff-relay *::before, .aui-handoff-relay *::after {
  box-sizing: border-box;
}
.aui-handoff-relay-sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}
.aui-handoff-relay-head {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px 12px;
  padding: 14px 16px 12px;
  border-bottom: 1px solid var(--aui-handoff-relay-line-soft);
}
.aui-handoff-relay-titles {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 4px 10px;
  min-width: 0;
  flex: 1 1 200px;
}
.aui-handoff-relay-title {
  margin: 0;
  font-size: 14px;
  font-weight: 600;
  line-height: 1.4;
}
.aui-handoff-relay-task {
  margin: 0;
  min-width: 0;
  color: var(--aui-handoff-relay-muted);
  font-size: 12.5px;
  line-height: 1.4;
}
@container (max-width: 420px) {
  .aui-handoff-relay-titles {
    flex-direction: column;
    gap: 2px;
  }
}
.aui-handoff-relay-metrics {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--aui-handoff-relay-muted);
  font-size: 12px;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.aui-handoff-relay-cost {
  color: var(--aui-handoff-relay-ink);
  font-weight: 600;
}
.aui-handoff-relay-empty {
  padding: 20px 16px;
  text-align: center;
  color: var(--aui-handoff-relay-muted);
}
.aui-handoff-relay-lane-scroll {
  width: 100%;
  overflow-x: auto;
  overscroll-behavior-x: contain;
  padding: 14px 16px;
}
.aui-handoff-relay-lane {
  display: inline-flex;
  align-items: flex-start;
  min-width: 100%;
}
.aui-handoff-relay-step {
  display: flex;
  align-items: center;
  flex: 1 0 auto;
}
.aui-handoff-relay-step:last-child {
  flex: 0 0 auto;
}
.aui-handoff-relay-agent {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 5px;
  min-width: 78px;
  max-width: 124px;
  min-height: 64px;
  padding: 6px 8px;
  border: 1px solid transparent;
  border-radius: var(--aui-r-md, 12px);
  background: transparent;
  color: inherit;
  font: inherit;
  cursor: pointer;
  touch-action: manipulation;
  transition: transform 180ms ease, opacity 180ms ease, background-color 160ms ease, border-color 160ms ease;
}
.aui-handoff-relay-agent:hover {
  background: var(--aui-handoff-relay-subtle);
}
.aui-handoff-relay-agent:focus-visible {
  outline: 2px solid var(--aui-handoff-relay-focus);
  outline-offset: 2px;
}
.aui-handoff-relay-agent[data-state="waiting"] {
  opacity: 0.56;
}
.aui-handoff-relay-agent[data-state="active"] {
  border-color: color-mix(in srgb, var(--aui-handoff-relay-link) 32%, transparent);
  background: color-mix(in srgb, var(--aui-handoff-relay-link) 6%, transparent);
  animation: aui-handoff-relay-bounce 340ms cubic-bezier(0.22, 1, 0.36, 1);
}
.aui-handoff-relay-tile {
  display: grid;
  place-items: center;
  width: 38px;
  height: 38px;
  border-radius: 11px;
  background: color-mix(in srgb, var(--aui-handoff-relay-tint, #2563eb) 12%, var(--aui-handoff-relay-bg));
  border: 1px solid color-mix(in srgb, var(--aui-handoff-relay-tint, #2563eb) 26%, var(--aui-handoff-relay-line));
}
.aui-handoff-relay-mark {
  display: grid;
  grid-template-columns: repeat(5, 3.2px);
  gap: 1.6px;
}
.aui-handoff-relay-mark[data-size="sm"] {
  grid-template-columns: repeat(5, 2.2px);
  gap: 1.1px;
}
.aui-handoff-relay-mark > i {
  display: block;
  width: 100%;
  aspect-ratio: 1;
  border-radius: 0.8px;
  background: var(--aui-handoff-relay-mark-color, #2563eb);
  opacity: 0.08;
}
.aui-handoff-relay-mark > i[data-on] {
  opacity: 0.92;
}
.aui-handoff-relay-mark[data-twinkle] > i[data-on] {
  animation: aui-handoff-relay-twinkle 1100ms ease-in-out infinite;
}
.aui-handoff-relay-name {
  max-width: 108px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12.5px;
  font-weight: 600;
  line-height: 1.3;
}
.aui-handoff-relay-role {
  max-width: 108px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--aui-handoff-relay-muted);
  font-size: 11px;
  line-height: 1.25;
}
.aui-handoff-relay-connector {
  position: relative;
  flex: 1 1 28px;
  min-width: 24px;
  height: 2px;
  margin: -18px 4px 0;
  overflow: hidden;
  border-radius: 999px;
  background: var(--aui-handoff-relay-line);
}
.aui-handoff-relay-line {
  position: absolute;
  inset: 0;
  background: color-mix(in srgb, var(--aui-handoff-relay-link) 55%, transparent);
  transform: scaleX(0);
  transform-origin: left center;
  transition: transform 280ms ease;
}
.aui-handoff-relay-connector[data-passed] .aui-handoff-relay-line {
  transform: scaleX(1);
}
.aui-handoff-relay-spark {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 42%;
  background: linear-gradient(90deg, transparent, var(--aui-handoff-relay-link));
  opacity: 0;
}
.aui-handoff-relay-connector[data-sparking] .aui-handoff-relay-spark {
  opacity: 1;
  animation: aui-handoff-relay-spark 1400ms cubic-bezier(0.4, 0, 0.2, 1) infinite;
}
.aui-handoff-relay-dialog {
  margin: 0 16px 12px;
  padding: 12px 14px;
  border: 1px solid var(--aui-handoff-relay-line);
  border-radius: var(--aui-r-lg, 14px);
  background: var(--aui-handoff-relay-subtle);
  animation: aui-handoff-relay-rise 180ms ease both;
}
.aui-handoff-relay-dialog-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}
.aui-handoff-relay-dialog-who {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}
.aui-handoff-relay-dialog-meta {
  display: grid;
  min-width: 0;
}
.aui-handoff-relay-dialog-meta strong {
  font-size: 13.5px;
  line-height: 1.35;
}
.aui-handoff-relay-dialog-meta span {
  color: var(--aui-handoff-relay-muted);
  font-size: 12px;
}
.aui-handoff-relay-icon-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 44px;
  min-width: 44px;
  height: 44px;
  min-height: 44px;
  padding: 0;
  border: 1px solid var(--aui-handoff-relay-line);
  border-radius: 10px;
  background: var(--aui-handoff-relay-bg);
  color: var(--aui-handoff-relay-dim);
  cursor: pointer;
  touch-action: manipulation;
}
.aui-handoff-relay-icon-btn:focus-visible,
.aui-handoff-relay-jump-btn:focus-visible,
.aui-handoff-relay-ctrl-btn:focus-visible {
  outline: 2px solid var(--aui-handoff-relay-focus);
  outline-offset: 2px;
}
.aui-handoff-relay-dialog-doing {
  margin: 8px 0 0;
  color: var(--aui-handoff-relay-dim);
  font-size: 12.5px;
}
.aui-handoff-relay-dialog-events {
  list-style: none;
  margin: 10px 0 0;
  padding: 0;
  display: grid;
  gap: 4px;
  font-size: 12px;
}
.aui-handoff-relay-dialog-events li {
  display: flex;
  gap: 8px;
  color: var(--aui-handoff-relay-dim);
}
.aui-handoff-relay-dialog-at {
  flex: none;
  color: var(--aui-handoff-relay-muted);
  font-variant-numeric: tabular-nums;
}
.aui-handoff-relay-dialog-actions {
  margin-top: 10px;
}
.aui-handoff-relay-jump-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 44px;
  min-height: 44px;
  padding: 0 12px;
  border: 1px solid var(--aui-handoff-relay-line);
  border-radius: 10px;
  background: var(--aui-handoff-relay-bg);
  color: var(--aui-handoff-relay-ink);
  font: 500 12.5px/1.3 inherit;
  cursor: pointer;
  touch-action: manipulation;
}
.aui-handoff-relay-log {
  list-style: none;
  margin: 0;
  padding: 10px 16px;
  min-height: 152px;
  max-height: 176px;
  overflow-y: auto;
  border-top: 1px solid var(--aui-handoff-relay-line-soft);
  border-bottom: 1px solid var(--aui-handoff-relay-line-soft);
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.aui-handoff-relay-log-empty {
  margin: auto 0;
  text-align: center;
  color: var(--aui-handoff-relay-muted);
  font-size: 12.5px;
}
.aui-handoff-relay-log-item {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  min-width: 0;
  font-size: 12.5px;
  line-height: 1.45;
  animation: aui-handoff-relay-rise 200ms ease both;
}
.aui-handoff-relay-log-logo {
  flex: none;
  display: grid;
  place-items: center;
  width: 22px;
  height: 22px;
  border-radius: 6px;
  background: var(--aui-handoff-relay-subtle);
  border: 1px solid var(--aui-handoff-relay-line-soft);
  overflow: hidden;
}
.aui-handoff-relay-log-logo[data-fill] {
  padding: 0;
  border: 0;
}
.aui-handoff-relay-log-body {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 6px;
}
.aui-handoff-relay-log-actors {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.aui-handoff-relay-arrow {
  color: var(--aui-handoff-relay-muted);
}
.aui-handoff-relay-log-text {
  color: var(--aui-handoff-relay-dim);
}
.aui-handoff-relay-log-item[data-end="approved"] .aui-handoff-relay-log-text {
  color: var(--aui-handoff-relay-ok);
  font-weight: 500;
}
.aui-handoff-relay-log-item[data-end="failed"] .aui-handoff-relay-log-text {
  color: var(--aui-handoff-relay-err);
  font-weight: 500;
}
.aui-handoff-relay-log-note {
  color: var(--aui-handoff-relay-muted);
  font-size: 12px;
}
.aui-handoff-relay-badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 7px;
  border-radius: 999px;
  font-size: 11.5px;
  font-weight: 600;
}
.aui-handoff-relay-badge[data-end="approved"] {
  color: var(--aui-handoff-relay-ok);
  background: var(--aui-handoff-relay-ok-bg);
}
.aui-handoff-relay-badge[data-end="failed"] {
  color: var(--aui-handoff-relay-err);
  background: var(--aui-handoff-relay-err-bg);
}
.aui-handoff-relay-log-time {
  flex: none;
  color: var(--aui-handoff-relay-faint);
  font-size: 11.5px;
  font-variant-numeric: tabular-nums;
}
.aui-handoff-relay-foot {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px 12px;
  padding: 10px 16px;
}
.aui-handoff-relay-status {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 180px;
}
.aui-handoff-relay-dot {
  flex: none;
  width: 8px;
  height: 8px;
  border-radius: 999px;
  background: var(--aui-handoff-relay-link);
}
.aui-handoff-relay-status[data-end="approved"] .aui-handoff-relay-dot {
  background: var(--aui-handoff-relay-ok);
}
.aui-handoff-relay-status[data-end="failed"] .aui-handoff-relay-dot {
  background: var(--aui-handoff-relay-err);
}
.aui-handoff-relay-status-text {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--aui-handoff-relay-dim);
  font-size: 12.5px;
}
.aui-handoff-relay-status[data-end="approved"] .aui-handoff-relay-status-text {
  color: var(--aui-handoff-relay-ok);
  font-weight: 600;
}
.aui-handoff-relay-status[data-end="failed"] .aui-handoff-relay-status-text {
  color: var(--aui-handoff-relay-err);
  font-weight: 600;
}
.aui-handoff-relay-controls {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}
.aui-handoff-relay-ctrl-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  min-width: 44px;
  min-height: 44px;
  padding: 0 12px;
  border: 1px solid var(--aui-handoff-relay-line);
  border-radius: var(--aui-r-md, 10px);
  background: var(--aui-handoff-relay-subtle);
  color: var(--aui-handoff-relay-ink);
  font: 500 12.5px/1.2 inherit;
  cursor: pointer;
  touch-action: manipulation;
}
.aui-handoff-relay-ctrl-primary {
  background: var(--aui-handoff-relay-ink);
  border-color: var(--aui-handoff-relay-ink);
  color: var(--aui-handoff-relay-bg);
}
@keyframes aui-handoff-relay-twinkle {
  0%, 100% { opacity: 0.95; transform: scale(1); }
  50% { opacity: 0.3; transform: scale(0.82); }
}
@keyframes aui-handoff-relay-spark {
  0% { transform: translateX(-110%); }
  100% { transform: translateX(260%); }
}
@keyframes aui-handoff-relay-bounce {
  0% { transform: translateY(0); }
  45% { transform: translateY(-2px); }
  100% { transform: translateY(0); }
}
@keyframes aui-handoff-relay-rise {
  from { opacity: 0; transform: translateY(4px); }
  to { opacity: 1; transform: none; }
}
@media (prefers-reduced-motion: reduce) {
  .aui-handoff-relay *, .aui-handoff-relay *::before, .aui-handoff-relay *::after {
    animation: none !important;
    transition: none !important;
  }
}
:where(.dark, [data-theme="dark"]) .aui-handoff-relay {
  --aui-handoff-relay-bg: var(--aui-bg-2, #191e29);
  --aui-handoff-relay-subtle: var(--aui-bg-1, #222936);
  --aui-handoff-relay-ink: var(--aui-fg, #f2f5fa);
  --aui-handoff-relay-dim: var(--aui-fg-dim, #c4cddd);
  --aui-handoff-relay-muted: var(--aui-fg-muted, #9aa8bd);
  --aui-handoff-relay-faint: var(--aui-fg-faint, #738198);
  --aui-handoff-relay-line: var(--aui-line, #333d50);
  --aui-handoff-relay-line-soft: var(--aui-line-soft, #283141);
  --aui-handoff-relay-link: var(--aui-accent, #7da8ff);
  --aui-handoff-relay-ok: var(--aui-ok, #62d697);
  --aui-handoff-relay-ok-bg: rgba(98, 214, 151, 0.14);
  --aui-handoff-relay-err: var(--aui-err, #f77987);
  --aui-handoff-relay-err-bg: rgba(247, 121, 135, 0.15);
  --aui-handoff-relay-focus: var(--aui-focus, #9692ff);
  box-shadow: none;
}
`;

const DEMO_AGENTS: RelayAgent[] = [
  { id: "triage", name: "분류기", role: "Router", model: "fast-tier", doing: "Discord 인입 이슈 분류 중" },
  { id: "researcher", name: "조사기", role: "Analyst", model: "deep-tier", doing: "세션 로그 6건 대조 중" },
  { id: "coder", name: "구현기", role: "Builder", model: "code-tier", doing: "재시도 백오프 패치 작성 중" },
  { id: "verifier", name: "검증기", role: "Reviewer", model: "verify-tier", doing: "통합 테스트 확인 중" },
];

const DEMO_EVENTS: RelayEvent[] = [
  { at: 0, agent: "triage", text: "릴레이 실행 시작", cost: 0.002 },
  { at: 1100, agent: "triage", to: "researcher", text: "큐 지연 재현 조사로 인계", cost: 0.004 },
  { at: 2400, agent: "researcher", text: "관련 세션 로그 6건 추출", note: "channel #runtime", cost: 0.018 },
  { at: 3200, agent: "researcher", to: "coder", text: "원인 지점 첨부 후 구현 인계", cost: 0.006 },
  { at: 4800, agent: "coder", to: "verifier", text: "백오프 상한 30초 패치 전달", cost: 0.032 },
  { at: 6200, agent: "verifier", text: "전체 회귀 검증 통과", note: "24/24 green", end: "approved", cost: 0.014 },
];

export function HandoffRelayDemo({
  variant,
  state,
}: {
  variant?: string;
  state?: string;
}) {
  const mode = state ?? variant ?? "default";
  if (mode === "empty") {
    return <HandoffRelay key="empty" title="AgentDesk 릴레이" agents={[]} events={[]} />;
  }
  if (mode === "error") {
    const failedEvents: RelayEvent[] = [
      ...DEMO_EVENTS.slice(0, 5),
      {
        at: 5900,
        agent: "verifier",
        text: "스키마 정합성 검사 실패",
        note: "RELAY_PAYLOAD_MISMATCH",
        end: "failed",
        cost: 0.011,
      },
    ];
    return (
      <HandoffRelay
        key="error"
        title="AgentDesk 릴레이 · 오류 종료"
        task="릴레이 메시지 큐 복구 검증"
        agents={DEMO_AGENTS}
        events={failedEvents}
        time={5900}
      />
    );
  }
  if (mode === "long") {
    const manyAgents: RelayAgent[] = [
      ...DEMO_AGENTS,
      { id: "sec", name: "보안감사기", role: "Security", doing: "권한 경계 점검" },
      { id: "perf", name: "성능측정기", role: "Bench", doing: "p95 지연 비교" },
      {
        id: "release",
        name: "릴리스담당_장기식별자_agentdesk_release_coordinator",
        role: "Coordinator",
        doing: "최종 배포 승인 정리",
      },
    ];
    const longEvents: RelayEvent[] = [
      { at: 0, agent: "triage", text: "장문 한국어 요청과 긴 식별자 agentdesk_relay_trace_correlation_20261201 수신", cost: 0.01 },
      { at: 1200, agent: "triage", to: "researcher", text: "다중 워크스페이스 로그 분석 전달", cost: 0.02 },
      { at: 2600, agent: "researcher", to: "coder", text: "패치 범위 확정", cost: 0.04 },
      { at: 3800, agent: "coder", to: "verifier", text: "단위 테스트 통과본 전달", cost: 0.08 },
      { at: 4900, agent: "verifier", to: "sec", text: "보안 정책 대조 요청", cost: 0.03 },
      { at: 5800, agent: "sec", to: "perf", text: "성능 회귀 측정 인계", cost: 0.02 },
      { at: 6900, agent: "perf", to: "release", text: "릴리스 노트 반영", cost: 0.02 },
      { at: 7800, agent: "release", text: "배포 준비 승인 완료", end: "approved", cost: 0.03 },
    ];
    return (
      <HandoffRelay
        key="long"
        title="다단계 에이전트 핸드오프 릴레이"
        task="공백 없는 긴 식별자 agentdesk_multi_hop_handoff_verification_pipeline_v3 처리"
        agents={manyAgents}
        events={longEvents}
        time={7800}
      />
    );
  }
  return (
    <HandoffRelay
      key={mode}
      title="AgentDesk 릴레이"
      task="Discord 턴 지연 원인 분석 및 패치 검증"
      agents={DEMO_AGENTS}
      events={DEMO_EVENTS}
      autoPlay={mode !== "interactive"}
    />
  );
}
