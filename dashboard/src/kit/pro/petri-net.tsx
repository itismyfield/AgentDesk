// Clean-room implementation from public specification (petri-net-clean.md).
// No affectUI Pro source, registry, bundle, or proprietary assets were accessed or used.
"use client";

import { Check, Pause, Play, RotateCcw, ShieldCheck, UserCheck, X, Zap } from "lucide-react";
import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
} from "react";

export interface PetriPlace {
  id: string;
  label: string;
  col: number;
  row: number;
  tokens?: number;
  kind?: "end";
}

export interface PetriAgent {
  id: string;
  name: string;
  color?: string;
}

export interface PetriPerson {
  name: string;
  photo?: string;
}

export interface PetriTransition {
  id: string;
  label: string;
  col: number;
  row: number;
  inputs: string[];
  outputs: string[];
  agent?: PetriAgent;
  person?: PetriPerson;
}

export type PetriRunStep = string | string[];

export type PetriTransitionState =
  | "waiting"
  | "ready"
  | "approval"
  | "working"
  | "fired";

export interface PetriNetLabels {
  defaultName: string;
  empty: string;
  pause: string;
  resume: string;
  reset: string;
  fire: string;
  approve: string;
  close: string;
  inputsHeading: string;
  outputsHeading: string;
  tokensUnit: (count: number) => string;
  inputsReady: (ready: number, total: number) => string;
  state: Record<PetriTransitionState, string>;
}

export interface PetriNetProps {
  name?: string;
  places?: PetriPlace[];
  transitions?: PetriTransition[];
  run?: PetriRunStep[];
  loop?: boolean;
  pace?: number;
  onFire?: (transitionId: string) => void;
  /** Show the net without fire, pause or reset controls, for data the viewer cannot change. */
  readOnly?: boolean;
  labels?: Partial<PetriNetLabels>;
  className?: string;
  style?: CSSProperties;
}

const DEFAULT_LABELS: PetriNetLabels = {
  defaultName: "Petri Net",
  empty: "표시할 페트리 넷 장소와 전이가 없습니다.",
  pause: "일시정지",
  resume: "재생",
  reset: "초기화",
  fire: "발화 실행",
  approve: "승인 및 발화",
  close: "상세 닫기",
  inputsHeading: "필요 입력 장소",
  outputsHeading: "생성 출력 장소",
  tokensUnit: (count) => `토큰 ${count}개`,
  inputsReady: (ready, total) => `${ready}/${total} 준비`,
  state: {
    waiting: "입력 대기",
    ready: "발화 가능",
    approval: "승인 대기",
    working: "작업 중",
    fired: "발화 완료",
  },
};

const PALETTE = ["#0d9488", "#db2777", "#2563eb", "#d97706", "#7c3aed", "#059669"];

export function canFireTransition(
  transition: Pick<PetriTransition, "inputs">,
  tokensByPlace: Record<string, number>,
): boolean {
  if (!transition.inputs.length) return true;
  return transition.inputs.every((placeId) => (tokensByPlace[placeId] ?? 0) >= 1);
}

export function consumeTransitionInputs(
  transition: Pick<PetriTransition, "inputs">,
  tokensByPlace: Record<string, number>,
): Record<string, number> {
  const next = { ...tokensByPlace };
  for (const inputId of transition.inputs) {
    next[inputId] = Math.max(0, (next[inputId] ?? 0) - 1);
  }
  return next;
}

export function produceTransitionOutputs(
  transition: Pick<PetriTransition, "outputs">,
  tokensByPlace: Record<string, number>,
): Record<string, number> {
  const next = { ...tokensByPlace };
  for (const outputId of transition.outputs) {
    next[outputId] = (next[outputId] ?? 0) + 1;
  }
  return next;
}

export function fireTransitionTokens(
  transition: Pick<PetriTransition, "inputs" | "outputs">,
  tokensByPlace: Record<string, number>,
): Record<string, number> {
  if (!canFireTransition(transition, tokensByPlace)) return tokensByPlace;
  return produceTransitionOutputs(transition, consumeTransitionInputs(transition, tokensByPlace));
}

function petriPixelMatrix(seed: string): boolean[] {
  const s = String(seed || "agent");
  let h = 2166136261;
  for (let i = 0; i < s.length; i += 1) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  const half: boolean[] = [];
  let lit = 0;
  for (let i = 0; i < 15; i += 1) {
    const on = (((h >>> (i % 23)) ^ (h >>> ((i * 7) % 19))) & 1) === 1;
    half.push(on);
    if (on) lit += 1;
  }
  if (lit < 5) {
    half[0] = true;
    half[4] = true;
    half[7] = true;
    half[13] = true;
  }
  const out: boolean[] = [];
  for (let r = 0; r < 5; r += 1) {
    out.push(half[r * 3], half[r * 3 + 1], half[r * 3 + 2], half[r * 3 + 1], half[r * 3]);
  }
  return out;
}

function AgentMark({
  id,
  color,
  twinkle,
}: {
  id: string;
  color: string;
  twinkle?: boolean;
}) {
  const cells = useMemo(() => petriPixelMatrix(id), [id]);
  return (
    <span
      className="aui-petri-net-mark"
      data-twinkle={twinkle || undefined}
      style={{ "--aui-petri-net-mark-c": color } as CSSProperties}
      aria-hidden="true"
    >
      {cells.map((on, i) => (
        <i
          key={i}
          data-on={on || undefined}
          style={on && twinkle ? { animationDelay: `${(Math.floor(i / 5) + (i % 5)) * 75}ms` } : undefined}
        />
      ))}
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

function buildInitialTokens(places: PetriPlace[]): Record<string, number> {
  const map: Record<string, number> = {};
  for (const p of places) {
    const raw = typeof p.tokens === "number" && Number.isFinite(p.tokens) ? Math.max(0, Math.floor(p.tokens)) : 0;
    map[p.id] = raw;
  }
  return map;
}

const COL_W = 166;
const ROW_H = 104;
const PAD_X = 24;
const PAD_Y = 24;
const PLACE_R = 22;
const TRANS_W = 152;
const TRANS_H = 66;

export function PetriNet({
  name,
  places: rawPlaces = [],
  transitions: rawTransitions = [],
  run,
  loop = true,
  pace = 650,
  onFire,
  readOnly = false,
  labels: labelOverrides,
  className,
  style,
}: PetriNetProps) {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const copy = useMemo(
    () => ({
      ...DEFAULT_LABELS,
      ...labelOverrides,
      state: { ...DEFAULT_LABELS.state, ...labelOverrides?.state },
    }),
    [labelOverrides],
  );
  const heading = name ?? copy.defaultName;
  const reduced = useReducedMotion();

  const places = useMemo(
    () =>
      (Array.isArray(rawPlaces) ? rawPlaces : [])
        .filter((p): p is PetriPlace => Boolean(p && typeof p === "object" && p.id))
        .map((p) => ({
          ...p,
          col: Number.isFinite(p.col) ? Math.max(0, p.col) : 0,
          row: Number.isFinite(p.row) ? Math.max(0, p.row) : 0,
        })),
    [rawPlaces],
  );

  const transitions = useMemo(
    () =>
      (Array.isArray(rawTransitions) ? rawTransitions : [])
        .filter((t): t is PetriTransition => Boolean(t && typeof t === "object" && t.id))
        .map((t, idx) => ({
          ...t,
          col: Number.isFinite(t.col) ? Math.max(0, t.col) : 0,
          row: Number.isFinite(t.row) ? Math.max(0, t.row) : 0,
          inputs: Array.isArray(t.inputs) ? t.inputs.map(String) : [],
          outputs: Array.isArray(t.outputs) ? t.outputs.map(String) : [],
          agent: t.agent
            ? {
                ...t.agent,
                color: t.agent.color || PALETTE[idx % PALETTE.length],
              }
            : undefined,
        })),
    [rawTransitions],
  );

  const safePace = typeof pace === "number" && Number.isFinite(pace) && pace > 0 ? Math.max(60, pace) : 650;

  const [tokens, setTokens] = useState<Record<string, number>>(() => buildInitialTokens(places));
  const [workingIds, setWorkingIds] = useState<Set<string>>(() => new Set());
  const [firedIds, setFiredIds] = useState<Set<string>>(() => new Set());
  const [paused, setPaused] = useState<boolean>(false);
  const [runCursor, setRunCursor] = useState<number>(0);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [liveNote, setLiveNote] = useState<string>("");

  const tokensRef = useRef(tokens);
  tokensRef.current = tokens;
  const workingRef = useRef(workingIds);
  workingRef.current = workingIds;
  const onFireRef = useRef(onFire);
  onFireRef.current = onFire;
  const timersRef = useRef<number[]>([]);

  const clearTimers = useCallback(() => {
    timersRef.current.forEach((t) => window.clearTimeout(t));
    timersRef.current = [];
  }, []);

  useEffect(() => () => clearTimers(), [clearTimers]);

  // Reset tokens if places list structurally changes
  const placesSignature = useMemo(
    () => places.map((p) => `${p.id}:${p.tokens ?? 0}`).join("|"),
    [places],
  );
  useEffect(() => {
    clearTimers();
    setTokens(buildInitialTokens(places));
    setWorkingIds(new Set());
    setFiredIds(new Set());
    setRunCursor(0);
  }, [placesSignature, clearTimers]);

  const placeById = useMemo(() => new Map(places.map((p) => [p.id, p])), [places]);
  const transitionById = useMemo(() => new Map(transitions.map((t) => [t.id, t])), [transitions]);

  const resetNet = useCallback(() => {
    clearTimers();
    setTokens(buildInitialTokens(places));
    setWorkingIds(new Set());
    setFiredIds(new Set());
    setRunCursor(0);
    setLiveNote(`${heading} 초기 상태로 복원됨`);
  }, [clearTimers, places, heading]);

  const triggerFire = useCallback(
    (transition: PetriTransition, instant = false) => {
      if (workingRef.current.has(transition.id)) return false;
      if (!canFireTransition(transition, tokensRef.current)) return false;

      if (instant || reduced) {
        const updated = fireTransitionTokens(transition, tokensRef.current);
        tokensRef.current = updated;
        setTokens(updated);
        setFiredIds((prev) => new Set(prev).add(transition.id));
        setLiveNote(`${transition.label} 발화 완료`);
        onFireRef.current?.(transition.id);
        return true;
      }

      const afterConsume = consumeTransitionInputs(transition, tokensRef.current);
      tokensRef.current = afterConsume;
      setTokens(afterConsume);
      setWorkingIds((prev) => {
        const next = new Set(prev);
        next.add(transition.id);
        return next;
      });
      setLiveNote(`${transition.label} 실행 중`);

      const timer = window.setTimeout(() => {
        setWorkingIds((prev) => {
          const next = new Set(prev);
          next.delete(transition.id);
          return next;
        });
        setTokens((curr) => {
          const next = produceTransitionOutputs(transition, curr);
          tokensRef.current = next;
          return next;
        });
        setFiredIds((prev) => new Set(prev).add(transition.id));
        setLiveNote(`${transition.label} 발화 완료`);
        onFireRef.current?.(transition.id);
      }, safePace);
      timersRef.current.push(timer);
      return true;
    },
    [reduced, safePace],
  );

  // Automated `run` playback when provided and motion is permitted
  const hasRun = Array.isArray(run) && run.length > 0;
  useEffect(() => {
    if (!hasRun || readOnly || paused || reduced || workingIds.size > 0) return;

    if (runCursor >= run!.length) {
      if (!loop) return;
      const loopTimer = window.setTimeout(() => {
        setTokens(buildInitialTokens(places));
        setFiredIds(new Set());
        setRunCursor(0);
      }, safePace * 1.5);
      timersRef.current.push(loopTimer);
      return;
    }

    const stepSpec = run![runCursor];
    const stepIds = (Array.isArray(stepSpec) ? stepSpec : [stepSpec]).filter((id) =>
      transitionById.has(id),
    );
    if (!stepIds.length) {
      setRunCursor((c) => c + 1);
      return;
    }

    const stepTransitions = stepIds.map((id) => transitionById.get(id)!);
    const allReady = stepTransitions.every((t) => canFireTransition(t, tokens));
    if (!allReady) return;

    const hasPerson = stepTransitions.some((t) => Boolean(t.person));
    const waitDelay = hasPerson ? Math.round(safePace * 1.35) : Math.round(safePace * 0.45);

    const stepTimer = window.setTimeout(() => {
      for (const t of stepTransitions) {
        triggerFire(t, false);
      }
      setRunCursor((c) => c + 1);
    }, waitDelay);
    timersRef.current.push(stepTimer);
  }, [hasRun, readOnly, paused, reduced, workingIds.size, runCursor, run, loop, places, safePace, tokens, transitionById, triggerFire]);

  const getTransitionState = useCallback(
    (t: PetriTransition): PetriTransitionState => {
      if (workingIds.has(t.id)) return "working";
      if (canFireTransition(t, tokens)) {
        return t.person ? "approval" : "ready";
      }
      if (firedIds.has(t.id)) return "fired";
      return "waiting";
    },
    [workingIds, tokens, firedIds],
  );

  // Layout coordinates on deterministic grid
  const layout = useMemo(() => {
    const allCols = [...places.map((p) => p.col), ...transitions.map((t) => t.col), 0];
    const allRows = [...places.map((p) => p.row), ...transitions.map((t) => t.row), 0];
    const maxCol = Math.max(...allCols);
    const maxRow = Math.max(...allRows);

    const centerX = (col: number) => PAD_X + col * COL_W + TRANS_W / 2;
    const centerY = (row: number) => PAD_Y + row * ROW_H + TRANS_H / 2;

    const width = Math.max(320, PAD_X * 2 + maxCol * COL_W + TRANS_W);
    const height = Math.max(128, PAD_Y * 2 + maxRow * ROW_H + TRANS_H);

    const placePos = new Map<string, { x: number; y: number }>();
    for (const p of places) {
      placePos.set(p.id, { x: centerX(p.col), y: centerY(p.row) });
    }
    const transPos = new Map<string, { x: number; y: number }>();
    for (const t of transitions) {
      transPos.set(t.id, { x: centerX(t.col), y: centerY(t.row) });
    }

    type Arc = { key: string; d: string; active: boolean; kind: "in" | "out" };
    const arcs: Arc[] = [];

    for (const t of transitions) {
      const tp = transPos.get(t.id)!;
      const isWorking = workingIds.has(t.id);
      for (const inId of t.inputs) {
        const pp = placePos.get(inId);
        if (!pp) continue;
        const x0 = pp.x + PLACE_R;
        const y0 = pp.y;
        const x1 = tp.x - TRANS_W / 2;
        const y1 = tp.y;
        const mx = (x0 + x1) / 2;
        arcs.push({
          key: `in-${inId}-${t.id}`,
          d: `M${x0.toFixed(1)} ${y0.toFixed(1)} C${mx.toFixed(1)} ${y0.toFixed(1)}, ${mx.toFixed(1)} ${y1.toFixed(1)}, ${x1.toFixed(1)} ${y1.toFixed(1)}`,
          active: isWorking,
          kind: "in",
        });
      }
      for (const outId of t.outputs) {
        const pp = placePos.get(outId);
        if (!pp) continue;
        const x0 = tp.x + TRANS_W / 2;
        const y0 = tp.y;
        const x1 = pp.x - PLACE_R;
        const y1 = pp.y;
        const mx = (x0 + x1) / 2;
        arcs.push({
          key: `out-${t.id}-${outId}`,
          d: `M${x0.toFixed(1)} ${y0.toFixed(1)} C${mx.toFixed(1)} ${y0.toFixed(1)}, ${mx.toFixed(1)} ${y1.toFixed(1)}, ${x1.toFixed(1)} ${y1.toFixed(1)}`,
          active: isWorking,
          kind: "out",
        });
      }
    }

    return { width, height, placePos, transPos, arcs };
  }, [places, transitions, workingIds]);

  const totalTokens = Object.values(tokens).reduce((acc, v) => acc + v, 0);
  const selectedTransition = selectedId ? transitionById.get(selectedId) : undefined;
  const selectedCanFire = selectedTransition ? canFireTransition(selectedTransition, tokens) && !workingIds.has(selectedTransition.id) : false;

  return (
    <section
      className={["aui-petri-net", className].filter(Boolean).join(" ")}
      style={style}
      aria-label={heading}
      onKeyDown={(e) => {
        if (e.key === "Escape" && selectedId) {
          e.stopPropagation();
          setSelectedId(null);
        }
      }}
    >
      <style href="aui-petri-net" precedence="default">
        {css}
      </style>

      <div className="aui-petri-net-sr" role="status" aria-live="polite">
        {liveNote}
      </div>

      {/* Header */}
      <header className="aui-petri-net-head">
        <div className="aui-petri-net-title-wrap">
          <h3 className="aui-petri-net-title">{heading}</h3>
          <span className="aui-petri-net-summary">{copy.tokensUnit(totalTokens)}</span>
        </div>

        {!readOnly && (hasRun || firedIds.size > 0 || workingIds.size > 0) && (
          <div className="aui-petri-net-controls">
            {hasRun && (
              <button
                type="button"
                className="aui-petri-net-ctrl-btn"
                disabled={reduced}
                aria-pressed={!paused && !reduced}
                aria-label={paused || reduced ? copy.resume : copy.pause}
                onClick={() => setPaused((p) => !p)}
              >
                {paused || reduced ? <Play size={15} aria-hidden="true" /> : <Pause size={15} aria-hidden="true" />}
                <span>{paused || reduced ? copy.resume : copy.pause}</span>
              </button>
            )}

            <button
              type="button"
              className="aui-petri-net-ctrl-btn"
              aria-label={copy.reset}
              onClick={resetNet}
            >
              <RotateCcw size={15} aria-hidden="true" />
              <span>{copy.reset}</span>
            </button>
          </div>
        )}
      </header>

      {/* Net Canvas */}
      {places.length === 0 && transitions.length === 0 ? (
        <div className="aui-petri-net-empty">{copy.empty}</div>
      ) : (
        <div className="aui-petri-net-scroller">
          <div
            className="aui-petri-net-board"
            style={{ width: `${layout.width}px`, height: `${layout.height}px` }}
          >
            <svg
              className="aui-petri-net-svg"
              viewBox={`0 0 ${layout.width} ${layout.height}`}
              aria-hidden="true"
            >
              <defs>
                <marker
                  id={`${uid}-arrow`}
                  viewBox="0 0 8 8"
                  refX="7"
                  refY="4"
                  markerWidth="6"
                  markerHeight="6"
                  orient="auto-start-reverse"
                >
                  <path d="M1 1.5 L7 4 L1 6.5" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" />
                </marker>
              </defs>

              {layout.arcs.map((arc) => (
                <g key={arc.key} className="aui-petri-net-arc-group" data-active={(arc.active && !reduced) || undefined}>
                  <path
                    className="aui-petri-net-arc"
                    d={arc.d}
                    markerEnd={`url(#${uid}-arrow)`}
                  />
                  {arc.active && !reduced && (
                    <path className="aui-petri-net-arc-light" d={arc.d} pathLength={100} />
                  )}
                </g>
              ))}
            </svg>

            {/* Places */}
            {places.map((place) => {
              const pos = layout.placePos.get(place.id)!;
              const count = tokens[place.id] ?? 0;
              const isEndDone = place.kind === "end" && count > 0;
              return (
                <div
                  key={place.id}
                  className="aui-petri-net-place-wrap"
                  style={{ left: `${pos.x}px`, top: `${pos.y}px` }}
                  title={`${place.label} (${copy.tokensUnit(count)})`}
                >
                  <div
                    className="aui-petri-net-place"
                    data-end={place.kind === "end" || undefined}
                    data-has-tokens={count > 0 || undefined}
                  >
                    {isEndDone ? (
                      <Check size={16} aria-hidden="true" className="aui-petri-net-end-check" />
                    ) : count > 4 ? (
                      <span className="aui-petri-net-token-num">{count}</span>
                    ) : (
                      <span className="aui-petri-net-tokens" data-count={count}>
                        {Array.from({ length: count }, (_, idx) => (
                          <i key={idx} />
                        ))}
                      </span>
                    )}
                  </div>
                  <span className="aui-petri-net-place-label">{place.label}</span>
                </div>
              );
            })}

            {/* Transitions (>=44x44px buttons) */}
            {transitions.map((t) => {
              const pos = layout.transPos.get(t.id)!;
              const st = getTransitionState(t);
              const readyCount = t.inputs.filter((id) => (tokens[id] ?? 0) >= 1).length;
              const totalInputs = t.inputs.length;
              const actorName = t.person?.name ?? t.agent?.name ?? "시스템";
              const ratio = totalInputs > 0 ? readyCount / totalInputs : 1;
              const isSelected = selectedId === t.id;

              return (
                <button
                  key={t.id}
                  type="button"
                  className="aui-petri-net-step"
                  data-state={st}
                  data-selected={isSelected || undefined}
                  style={
                    {
                      left: `${pos.x - TRANS_W / 2}px`,
                      top: `${pos.y - TRANS_H / 2}px`,
                      width: `${TRANS_W}px`,
                      minHeight: `${TRANS_H}px`,
                      "--aui-petri-net-tint": t.agent?.color ?? "#6366f1",
                    } as CSSProperties
                  }
                  aria-expanded={isSelected}
                  aria-label={`${t.label}, ${actorName}, ${copy.inputsReady(readyCount, totalInputs)}, ${copy.state[st]}`}
                  onClick={() => setSelectedId((cur) => (cur === t.id ? null : t.id))}
                >
                  <div className="aui-petri-net-step-top">
                    <span className="aui-petri-net-actor-tile" data-person={Boolean(t.person) || undefined}>
                      {t.person ? (
                        <UserCheck size={13} aria-hidden="true" />
                      ) : (
                        <AgentMark
                          id={t.agent?.id ?? t.id}
                          color={t.agent?.color ?? "#6366f1"}
                          twinkle={st === "working" && !reduced}
                        />
                      )}
                    </span>

                    <span className="aui-petri-net-step-label" title={t.label}>
                      {t.label}
                    </span>

                    <svg className="aui-petri-net-ring" viewBox="0 0 18 18" aria-hidden="true">
                      <circle cx="9" cy="9" r="6.5" className="aui-petri-net-ring-bg" />
                      <circle
                        cx="9"
                        cy="9"
                        r="6.5"
                        pathLength={1}
                        strokeDasharray="1"
                        strokeDashoffset={1 - ratio}
                        className="aui-petri-net-ring-fg"
                      />
                    </svg>
                  </div>

                  <div className="aui-petri-net-step-foot">
                    <span className="aui-petri-net-step-inputs">
                      {copy.inputsReady(readyCount, totalInputs)}
                    </span>
                    <span className="aui-petri-net-step-state">{copy.state[st]}</span>
                  </div>
                </button>
              );
            })}
          </div>
        </div>
      )}

      {/* Selected Transition Detail Card */}
      {selectedTransition && (
        <div
          role="dialog"
          aria-modal="false"
          aria-label={`${selectedTransition.label} 전이 상세`}
          className="aui-petri-net-detail"
        >
          <div className="aui-petri-net-detail-head">
            <div>
              <strong>{selectedTransition.label}</strong>
              <span className="aui-petri-net-detail-who">
                {selectedTransition.person
                  ? `담당 승인자: ${selectedTransition.person.name}`
                  : selectedTransition.agent
                    ? `담당 에이전트: ${selectedTransition.agent.name}`
                    : "자동 전이"}
              </span>
            </div>
            <button
              type="button"
              className="aui-petri-net-icon-btn"
              aria-label={copy.close}
              onClick={() => setSelectedId(null)}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </div>

          <div className="aui-petri-net-detail-cols">
            <div>
              <span className="aui-petri-net-detail-sub">{copy.inputsHeading}</span>
              <ul className="aui-petri-net-detail-list">
                {selectedTransition.inputs.map((inId) => {
                  const p = placeById.get(inId);
                  const c = tokens[inId] ?? 0;
                  return (
                    <li key={inId} data-ready={c > 0 || undefined}>
                      <span>{p?.label ?? inId}</span>
                      <span>{copy.tokensUnit(c)}</span>
                    </li>
                  );
                })}
              </ul>
            </div>

            <div>
              <span className="aui-petri-net-detail-sub">{copy.outputsHeading}</span>
              <ul className="aui-petri-net-detail-list">
                {selectedTransition.outputs.map((outId) => {
                  const p = placeById.get(outId);
                  const c = tokens[outId] ?? 0;
                  return (
                    <li key={outId}>
                      <span>{p?.label ?? outId}</span>
                      <span>{copy.tokensUnit(c)}</span>
                    </li>
                  );
                })}
              </ul>
            </div>
          </div>

          {selectedCanFire && !readOnly && (
            <div className="aui-petri-net-detail-actions">
              <button
                type="button"
                className="aui-petri-net-fire-btn"
                data-person={Boolean(selectedTransition.person) || undefined}
                onClick={() => triggerFire(selectedTransition, false)}
              >
                {selectedTransition.person ? (
                  <>
                    <ShieldCheck size={15} aria-hidden="true" />
                    <span>{copy.approve}</span>
                  </>
                ) : (
                  <>
                    <Zap size={15} aria-hidden="true" />
                    <span>{copy.fire}</span>
                  </>
                )}
              </button>
            </div>
          )}
        </div>
      )}
    </section>
  );
}

const css = /* css */ `
.aui-petri-net {
  --aui-petri-net-bg: var(--aui-bg-2, #ffffff);
  --aui-petri-net-subtle: var(--aui-bg-1, #f8fafc);
  --aui-petri-net-ink: var(--aui-fg, #182235);
  --aui-petri-net-dim: var(--aui-fg-dim, #465269);
  --aui-petri-net-muted: var(--aui-fg-muted, #64748b);
  --aui-petri-net-line: var(--aui-line, #dbe2ec);
  --aui-petri-net-arc: #cbd5e1;
  --aui-petri-net-token: var(--aui-fg, #182235);
  --aui-petri-net-accent: var(--aui-accent, #2563eb);
  --aui-petri-net-amber: var(--aui-warn, #d97706);
  --aui-petri-net-ok: var(--aui-ok, #16a34a);
  --aui-petri-net-focus: var(--aui-focus, #2563eb);
  box-sizing: border-box;
  container-type: inline-size;
  width: 100%;
  min-width: 0;
  border: 1px solid var(--aui-petri-net-line);
  border-radius: var(--aui-r-xl, 18px);
  background: var(--aui-petri-net-bg);
  color: var(--aui-petri-net-ink);
  box-shadow: var(--aui-shadow-sm, 0 8px 24px rgba(15, 23, 42, 0.05));
  font: 13px/1.45 var(--aui-font-sans, "Inter", ui-sans-serif, system-ui, sans-serif);
  word-break: keep-all;
  overflow-wrap: anywhere;
}
.aui-petri-net *, .aui-petri-net *::before, .aui-petri-net *::after {
  box-sizing: border-box;
}
.aui-petri-net-sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}
.aui-petri-net-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px 12px;
  padding: 14px 16px;
  border-bottom: 1px solid var(--aui-petri-net-line);
}
.aui-petri-net-title-wrap {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
}
.aui-petri-net-title {
  margin: 0;
  font-size: 14.5px;
  font-weight: 600;
}
.aui-petri-net-summary {
  color: var(--aui-petri-net-muted);
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}
.aui-petri-net-controls {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}
.aui-petri-net-ctrl-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  min-width: 44px;
  min-height: 44px;
  padding: 0 12px;
  border: 1px solid var(--aui-petri-net-line);
  border-radius: 10px;
  background: var(--aui-petri-net-subtle);
  color: var(--aui-petri-net-ink);
  font: 500 12.5px/1.2 inherit;
  cursor: pointer;
  touch-action: manipulation;
}
.aui-petri-net-ctrl-btn:disabled {
  opacity: 0.45;
  cursor: default;
}
.aui-petri-net-ctrl-btn:focus-visible,
.aui-petri-net-step:focus-visible,
.aui-petri-net-icon-btn:focus-visible,
.aui-petri-net-fire-btn:focus-visible {
  outline: 2px solid var(--aui-petri-net-focus);
  outline-offset: 2px;
}
.aui-petri-net-empty {
  padding: 24px 16px;
  text-align: center;
  color: var(--aui-petri-net-muted);
}
.aui-petri-net-scroller {
  width: 100%;
  overflow-x: auto;
  overscroll-behavior-x: contain;
  padding: 8px 4px 16px;
}
.aui-petri-net-board {
  position: relative;
  margin: 0 auto;
}
.aui-petri-net-svg {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  pointer-events: none;
  color: var(--aui-petri-net-arc);
}
.aui-petri-net-arc {
  fill: none;
  stroke: var(--aui-petri-net-arc);
  stroke-width: 1.5;
}
.aui-petri-net-arc-light {
  fill: none;
  stroke: var(--aui-petri-net-accent);
  stroke-width: 2.4;
  stroke-linecap: round;
  stroke-dasharray: 26 74;
  animation: aui-petri-net-arc-run 820ms linear infinite;
}
.aui-petri-net-place-wrap {
  position: absolute;
  transform: translate(-50%, -50%);
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 5px;
  width: 96px;
  pointer-events: auto;
}
.aui-petri-net-place {
  display: grid;
  place-items: center;
  width: 44px;
  height: 44px;
  border-radius: 999px;
  border: 1.5px solid var(--aui-petri-net-line);
  background: var(--aui-petri-net-bg);
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.05);
}
.aui-petri-net-place[data-end] {
  box-shadow: inset 0 0 0 2px var(--aui-petri-net-line);
}
.aui-petri-net-end-check {
  color: var(--aui-petri-net-ok);
}
.aui-petri-net-tokens {
  display: grid;
  grid-template-columns: repeat(2, 6px);
  gap: 3px;
  place-items: center;
}
.aui-petri-net-tokens[data-count="1"] {
  grid-template-columns: 7px;
}
.aui-petri-net-tokens > i {
  width: 6px;
  height: 6px;
  border-radius: 2px;
  background: var(--aui-petri-net-token);
}
.aui-petri-net-token-num {
  font-size: 12px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}
.aui-petri-net-place-label {
  max-width: 94px;
  text-align: center;
  color: var(--aui-petri-net-muted);
  font-size: 11px;
  line-height: 1.25;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.aui-petri-net-step {
  position: absolute;
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 8px;
  padding: 9px 10px;
  border: 1px solid var(--aui-petri-net-line);
  border-radius: 13px;
  background: var(--aui-petri-net-bg);
  color: var(--aui-petri-net-ink);
  font: inherit;
  text-align: left;
  cursor: pointer;
  touch-action: manipulation;
  box-shadow: 0 2px 6px rgba(15, 23, 42, 0.04);
  overflow: hidden;
}
.aui-petri-net-step[data-selected] {
  border-color: var(--aui-petri-net-accent);
}
.aui-petri-net-step[data-state="working"]::after,
.aui-petri-net-step[data-state="approval"]::after {
  content: "";
  position: absolute;
  inset: 0;
  pointer-events: none;
  background: linear-gradient(
    110deg,
    transparent 20%,
    color-mix(in srgb, var(--aui-petri-net-accent) 12%, transparent) 50%,
    transparent 80%
  );
  background-size: 200% 100%;
  animation: aui-petri-net-sweep 1400ms linear infinite;
}
.aui-petri-net-step[data-state="approval"]::after {
  background: linear-gradient(
    110deg,
    transparent 20%,
    color-mix(in srgb, var(--aui-petri-net-amber) 18%, transparent) 50%,
    transparent 80%
  );
  background-size: 200% 100%;
  animation-duration: 2100ms;
}
.aui-petri-net-step-top {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
}
.aui-petri-net-actor-tile {
  flex: none;
  display: grid;
  place-items: center;
  width: 24px;
  height: 24px;
  border-radius: 7px;
  background: color-mix(in srgb, var(--aui-petri-net-tint, #6366f1) 14%, transparent);
  color: var(--aui-petri-net-tint, #6366f1);
}
.aui-petri-net-actor-tile[data-person] {
  background: color-mix(in srgb, var(--aui-petri-net-amber) 16%, transparent);
  color: var(--aui-petri-net-amber);
}
.aui-petri-net-mark {
  display: grid;
  grid-template-columns: repeat(5, 2.2px);
  gap: 1.1px;
}
.aui-petri-net-mark > i {
  width: 2.2px;
  height: 2.2px;
  border-radius: 0.6px;
  background: var(--aui-petri-net-mark-c, #6366f1);
  opacity: 0.12;
}
.aui-petri-net-mark > i[data-on] {
  opacity: 0.95;
}
.aui-petri-net-mark[data-twinkle] > i[data-on] {
  animation: aui-petri-net-twinkle 900ms ease-in-out infinite;
}
.aui-petri-net-step-label {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12.5px;
  font-weight: 600;
}
.aui-petri-net-ring {
  flex: none;
  width: 16px;
  height: 16px;
  transform: rotate(-90deg);
}
.aui-petri-net-ring-bg {
  fill: none;
  stroke: var(--aui-petri-net-line);
  stroke-width: 2.2;
}
.aui-petri-net-ring-fg {
  fill: none;
  stroke: var(--aui-petri-net-accent);
  stroke-width: 2.2;
  stroke-linecap: round;
}
.aui-petri-net-step-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 11px;
  color: var(--aui-petri-net-muted);
}
.aui-petri-net-step[data-state="approval"] .aui-petri-net-step-state {
  color: var(--aui-petri-net-amber);
  font-weight: 600;
}
.aui-petri-net-step[data-state="ready"] .aui-petri-net-step-state,
.aui-petri-net-step[data-state="working"] .aui-petri-net-step-state {
  color: var(--aui-petri-net-accent);
  font-weight: 600;
}
.aui-petri-net-step[data-state="fired"] .aui-petri-net-step-state {
  color: var(--aui-petri-net-ok);
}
.aui-petri-net-detail {
  margin: 0 16px 16px;
  padding: 12px 14px;
  border: 1px solid var(--aui-petri-net-line);
  border-radius: 14px;
  background: var(--aui-petri-net-subtle);
}
.aui-petri-net-detail-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}
.aui-petri-net-detail-head strong {
  display: block;
  font-size: 13.5px;
}
.aui-petri-net-detail-who {
  color: var(--aui-petri-net-muted);
  font-size: 12px;
}
.aui-petri-net-icon-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 44px;
  min-width: 44px;
  height: 44px;
  min-height: 44px;
  padding: 0;
  border: 1px solid var(--aui-petri-net-line);
  border-radius: 10px;
  background: var(--aui-petri-net-bg);
  color: var(--aui-petri-net-dim);
  cursor: pointer;
  touch-action: manipulation;
}
.aui-petri-net-detail-cols {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(140px, 1fr));
  gap: 12px;
  margin-top: 10px;
}
.aui-petri-net-detail-sub {
  display: block;
  margin-bottom: 4px;
  color: var(--aui-petri-net-muted);
  font-size: 11.5px;
  font-weight: 600;
}
.aui-petri-net-detail-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  gap: 4px;
  font-size: 12px;
}
.aui-petri-net-detail-list li {
  display: flex;
  justify-content: space-between;
  gap: 8px;
  padding: 4px 8px;
  border-radius: 7px;
  background: var(--aui-petri-net-bg);
  color: var(--aui-petri-net-dim);
}
.aui-petri-net-detail-list li[data-ready] {
  color: var(--aui-petri-net-ink);
  font-weight: 500;
}
.aui-petri-net-detail-actions {
  margin-top: 12px;
}
.aui-petri-net-fire-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 44px;
  min-height: 44px;
  padding: 0 14px;
  border: 0;
  border-radius: 10px;
  background: var(--aui-petri-net-accent);
  color: #ffffff;
  font: 600 12.5px/1.2 inherit;
  cursor: pointer;
  touch-action: manipulation;
}
.aui-petri-net-fire-btn[data-person] {
  background: var(--aui-petri-net-amber);
}
@keyframes aui-petri-net-arc-run {
  from { stroke-dashoffset: 100; }
  to { stroke-dashoffset: 0; }
}
@keyframes aui-petri-net-sweep {
  from { background-position: 200% 0; }
  to { background-position: -200% 0; }
}
@keyframes aui-petri-net-twinkle {
  0%, 100% { opacity: 0.95; }
  50% { opacity: 0.25; }
}
@media (prefers-reduced-motion: reduce) {
  .aui-petri-net *, .aui-petri-net *::before, .aui-petri-net *::after {
    animation: none !important;
    transition: none !important;
  }
}
:where(.dark, [data-theme="dark"]) .aui-petri-net {
  --aui-petri-net-bg: var(--aui-bg-2, #191e29);
  --aui-petri-net-subtle: var(--aui-bg-1, #222936);
  --aui-petri-net-ink: var(--aui-fg, #f2f5fa);
  --aui-petri-net-dim: var(--aui-fg-dim, #c4cddd);
  --aui-petri-net-muted: var(--aui-fg-muted, #9aa8bd);
  --aui-petri-net-line: var(--aui-line, #333d50);
  --aui-petri-net-arc: #475569;
  --aui-petri-net-token: var(--aui-fg, #f2f5fa);
  --aui-petri-net-accent: var(--aui-accent, #7da8ff);
  --aui-petri-net-amber: var(--aui-warn, #f59e0b);
  --aui-petri-net-ok: var(--aui-ok, #62d697);
  --aui-petri-net-focus: var(--aui-focus, #9692ff);
  box-shadow: none;
}
`;

const DEMO_PLACES: PetriPlace[] = [
  { id: "api-todo", label: "API 스펙", col: 0, row: 0, tokens: 1 },
  { id: "ui-todo", label: "UI 작업", col: 0, row: 1, tokens: 1 },
  { id: "api-ready", label: "API 완료", col: 2, row: 0 },
  { id: "ui-ready", label: "UI 완료", col: 2, row: 1 },
  { id: "reviewed", label: "승인됨", col: 4, row: 0.5 },
  { id: "shipped", label: "배포 완료", col: 6, row: 0.5, kind: "end" },
];

const DEMO_TRANSITIONS: PetriTransition[] = [
  {
    id: "build-api",
    label: "API 구현",
    col: 1,
    row: 0,
    inputs: ["api-todo"],
    outputs: ["api-ready"],
    agent: { id: "backend", name: "Backend 에이전트", color: "#0d9488" },
  },
  {
    id: "build-ui",
    label: "UI 구현",
    col: 1,
    row: 1,
    inputs: ["ui-todo"],
    outputs: ["ui-ready"],
    agent: { id: "frontend", name: "Frontend 에이전트", color: "#db2777" },
  },
  {
    id: "gate-approve",
    label: "릴리스 승인",
    col: 3,
    row: 0.5,
    inputs: ["api-ready", "ui-ready"],
    outputs: ["reviewed"],
    person: { name: "오부장" },
  },
  {
    id: "deploy",
    label: "카나리 배포",
    col: 5,
    row: 0.5,
    inputs: ["reviewed"],
    outputs: ["shipped"],
    agent: { id: "runtime", name: "Runtime 에이전트", color: "#2563eb" },
  },
];

export function PetriNetDemo({
  variant,
  state,
}: {
  variant?: string;
  state?: string;
}) {
  const mode = state ?? variant ?? "default";
  if (mode === "empty") {
    return <PetriNet key="empty" name="빈 페트리 넷" places={[]} transitions={[]} />;
  }
  if (mode === "error") {
    const blockedPlaces: PetriPlace[] = [
      { id: "api-ready", label: "API 완료", col: 0, row: 0, tokens: 1 },
      { id: "sec-audit", label: "보안 토큰 누락", col: 0, row: 1, tokens: 0 },
      { id: "done", label: "병합됨", col: 2, row: 0.5, kind: "end" },
    ];
    const blockedTransitions: PetriTransition[] = [
      {
        id: "merge-join",
        label: "병합 게이트 (대기)",
        col: 1,
        row: 0.5,
        inputs: ["api-ready", "sec-audit"],
        outputs: ["done"],
        agent: { id: "verifier", name: "Verify 에이전트", color: "#dc2626" },
      },
    ];
    return (
      <PetriNet
        key="error"
        name="입력 부족 대기 상태 (1/2 준비)"
        places={blockedPlaces}
        transitions={blockedTransitions}
      />
    );
  }
  if (mode === "long") {
    const longTransitions = DEMO_TRANSITIONS.map((t, idx) =>
      idx === 0
        ? {
            ...t,
            label: "장문 한국어 단계명 agentdesk_parallel_token_join_pipeline",
          }
        : t,
    );
    return (
      <PetriNet
        key="long"
        name="AgentDesk v2.4 병렬 릴리스 파이프라인 (장문 식별자 검증)"
        places={DEMO_PLACES}
        transitions={longTransitions}
      />
    );
  }
  if (mode === "interactive") {
    return (
      <PetriNet
        key="interactive"
        name="수동 발화 모드 · 카드를 눌러 실행"
        places={DEMO_PLACES}
        transitions={DEMO_TRANSITIONS}
      />
    );
  }
  return (
    <PetriNet
      key={mode}
      name="AgentDesk v2.4 병렬 배포"
      places={DEMO_PLACES}
      transitions={DEMO_TRANSITIONS}
      run={[["build-api", "build-ui"], "gate-approve", "deploy"]}
    />
  );
}
