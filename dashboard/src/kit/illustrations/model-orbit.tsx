// Adapted from affectUI (https://github.com/flohoeller/affectui @ 3b828ea), MIT License, Copyright (c) 2026 Florian Höller (adfects). See ../free/LICENSE.affectui.
// Changes: replaced all company logos with neutral geometric role marks, scoped .aui-model-orbit styles with --aui-* tokens, added 44x44px prev/next/auto-rotate controls and live caption readout, clamped stage geometry for zero horizontal overflow, added empty/long demos, and live prefers-reduced-motion handling.
"use client";

import { ChevronLeft, ChevronRight, Pause, Play } from "lucide-react";
import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
} from "react";

export type OrbitModel = {
  id?: string;
  name: string;
  /** Neutral geometric mark drawn in a 24 × 24 box */
  logo?: ReactNode;
  viewBox?: string;
  color?: string;
  d?: string;
};

export interface ModelOrbitLabels {
  prev: string;
  next: string;
  autoPlay: string;
  pause: string;
  empty: string;
  emptyReadout: string;
  dragHint: string;
  numbers?: boolean;
}

export type ModelOrbitProps = {
  /** Neutral role or model entries placed evenly around the slanted orbit (up to 12) */
  models?: OrbitModel[];
  /** Boolean toggles index numbers on the rim; object overrides accessible UI copy */
  labels?: boolean | Partial<ModelOrbitLabels>;
  /** Drag sideways or use the arrow keys to turn the orbit – on by default */
  draggable?: boolean;
  /** Rotate slowly on its own when motion is allowed */
  autoRotate?: boolean;
  className?: string;
  /** Accessible description of the scene */
  label?: string;
  /** Optional caption shown below the illustration */
  caption?: string;
};

const DEFAULT_LABELS: ModelOrbitLabels = {
  prev: "이전 역할",
  next: "다음 역할",
  autoPlay: "자동 회전 켜기",
  pause: "자동 회전 일시정지",
  empty: "연결된 에이전트 역할이 없습니다",
  emptyReadout: "역할 없음",
  dragHint: "좌우로 끌거나 화살표 키와 아래 버튼으로 궤도를 회전할 수 있습니다",
  numbers: true,
};

const NeutralMark = ({
  d,
  color,
  viewBox = "0 0 24 24",
}: {
  d: string;
  color: string;
  viewBox?: string;
}) => (
  <svg viewBox={viewBox} width="24" height="24" x="-12" y="-12" aria-hidden="true">
    <path fill={color} d={d} />
  </svg>
);

const NEUTRAL_SPECS: Array<{ id: string; name: string; color: string; d: string }> = [
  {
    id: "builder",
    name: "Builder · 구현",
    color: "#d97757",
    d: "M4 4h7v7H4zM13 4h7v7h-7zM4 13h7v7H4zM13 13h7v7h-7z",
  },
  {
    id: "reviewer",
    name: "Reviewer · 리뷰",
    color: "#8e75b2",
    d: "M12 2 22 12 12 22 2 12zM12 7l-5 5 5 5 5-5z",
  },
  {
    id: "planner",
    name: "Planner · 계획",
    color: "#559bc2",
    d: "M3 4h18v4H3zM3 10h13v4H3zM3 16h8v4H3z",
  },
  {
    id: "research",
    name: "Research · 조사",
    color: "#67a18d",
    d: "M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20m0 5a5 5 0 1 1 0 10 5 5 0 0 1 0-10",
  },
  {
    id: "runtime",
    name: "Runtime · 운영",
    color: "#857dc1",
    d: "M11 2h2v8h8v3h-8v9h-3v-9H2v-3h8V2z",
  },
  {
    id: "relay",
    name: "Relay · 연결",
    color: "#c18b57",
    d: "M3 6h7v12H3zm11 0h7v12h-7zM10 10h4v4h-4z",
  },
  {
    id: "verify",
    name: "Verify · 검증",
    color: "#6d9e65",
    d: "M12 2 21 7v10l-9 5-9-5V7zm0 5-5 3v4l5 3 5-3v-4z",
  },
  {
    id: "archive",
    name: "Archive · 기록",
    color: "#6f92bc",
    d: "M3 3h18v5H3zm2 7h14v11H5zm4 3v2h6v-2z",
  },
];

/** Neutral geometric role marks with zero company logos or external assets. */
export const defaultOrbitModels: OrbitModel[] = NEUTRAL_SPECS.map((spec) => ({
  id: spec.id,
  name: spec.name,
  viewBox: "0 0 24 24",
  color: spec.color,
  d: spec.d,
  logo: <NeutralMark d={spec.d} color={spec.color} />,
}));

const W = 960;
const H = 540;
const CX = 480;
const CY = 250;
const R = 376;
const FLAT = 0.5;
const LEAN = 0.62;
const MAX = 12;
const HUB_R = 32;
const HUB_GRID = [
  1, 0, 1, 0, 1,
  0, 1, 1, 1, 0,
  1, 1, 0, 1, 1,
  0, 1, 1, 1, 0,
  1, 0, 1, 0, 1,
];

const spot = (i: number, count: number) => 90 + (i * 360) / count;
const oval = (r: number) =>
  `M${CX - r} ${CY} a${r} ${r * FLAT} 0 1 0 ${2 * r} 0 a${r} ${r * FLAT} 0 1 0 ${-2 * r} 0 Z`;

type Beam = { x0: number; y0: number; cx: number; cy: number; x1: number; y1: number };

const beamFor = (x: number, y: number, near: number): Beam => {
  const cx = (x + CX) / 2;
  const cy = Math.min(y, CY) - 28 - 46 * near;
  const len = Math.hypot(CX - cx, CY - cy) || 1;
  const dx = (CX - cx) / len;
  const dy = (CY - cy) / len;
  const t = 1 / Math.sqrt((dx / HUB_R) ** 2 + (dy / (HUB_R * LEAN)) ** 2);
  return { x0: x, y0: y, cx, cy, x1: CX - dx * t, y1: CY - dy * t };
};

const along = (b: Beam, t: number) => {
  const u = 1 - t;
  return {
    x: u * u * b.x0 + 2 * u * t * b.cx + t * t * b.x1,
    y: u * u * b.y0 + 2 * u * t * b.cy + t * t * b.y1,
  };
};

const pointAt = (deg: number, r = R) => {
  const a = (deg * Math.PI) / 180;
  return { x: CX + r * Math.cos(a), y: CY + r * Math.sin(a) * FLAT, near: (Math.sin(a) + 1) / 2 };
};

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

function Sparks({
  id,
  beams,
  paused,
}: {
  id: string;
  beams: { b: Beam; near: number }[];
  paused: boolean;
}) {
  const POOL = 6;
  const paths = useRef<(SVGPathElement | null)[]>([]);
  const grads = useRef<(SVGLinearGradientElement | null)[]>([]);
  const beamsRef = useRef(beams);
  beamsRef.current = beams;

  useEffect(() => {
    if (paused || !beamsRef.current.length) {
      paths.current.forEach((p) => {
        if (p) p.style.opacity = "0";
      });
      return;
    }
    const sparks = Array.from({ length: POOL }, (_, idx) => ({
      beam: idx % Math.max(1, beamsRef.current.length),
      start: performance.now() + idx * 340,
      dur: 1150 + (idx % 3) * 220,
    }));
    let frame = 0;
    const tick = (now: number) => {
      const list = beamsRef.current;
      sparks.forEach((sp, k) => {
        const path = paths.current[k];
        const grad = grads.current[k];
        if (!path || !grad || !list.length) return;
        if (now < sp.start) {
          path.style.opacity = "0";
          return;
        }
        const p = (now - sp.start) / sp.dur;
        if (p >= 1) {
          sp.beam = (sp.beam + 1 + k) % list.length;
          sp.start = now + 360 + ((k * 290) % 1400);
          sp.dur = 1000 + ((k * 190) % 600);
          path.style.opacity = "0";
          return;
        }
        const { b, near } = list[Math.min(sp.beam, list.length - 1)];
        const head = Math.min(1, p * 1.25);
        const tail = Math.max(0, head - 0.28);
        const pts = Array.from({ length: 9 }, (_, j) => along(b, tail + ((head - tail) * j) / 8));
        path.setAttribute("d", "M" + pts.map((q) => `${q.x.toFixed(1)} ${q.y.toFixed(1)}`).join(" L"));
        const a = pts[0];
        const z = pts[pts.length - 1];
        grad.setAttribute("x1", a.x.toFixed(1));
        grad.setAttribute("y1", a.y.toFixed(1));
        grad.setAttribute("x2", z.x.toFixed(1));
        grad.setAttribute("y2", z.y.toFixed(1));
        const edge = Math.min(1, p / 0.12, (1 - p) / 0.18);
        path.style.opacity = String(Math.max(0, edge) * (0.35 + near * 0.65));
      });
      frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(frame);
  }, [paused, beams.length]);

  return (
    <g aria-hidden="true">
      <defs>
        {Array.from({ length: POOL }, (_, k) => (
          <linearGradient
            key={k}
            id={`${id}-spark${k}`}
            gradientUnits="userSpaceOnUse"
            ref={(el) => {
              grads.current[k] = el;
            }}
          >
            <stop offset="0" className="aui-model-orbit-spark-tail" />
            <stop offset="1" className="aui-model-orbit-spark-head" />
          </linearGradient>
        ))}
      </defs>
      {Array.from({ length: POOL }, (_, k) => (
        <path
          key={k}
          className="aui-model-orbit-spark"
          stroke={`url(#${id}-spark${k})`}
          ref={(el) => {
            paths.current[k] = el;
          }}
          style={{ opacity: 0 }}
        />
      ))}
    </g>
  );
}

function renderModelLogo(model: OrbitModel, index: number) {
  if (model.logo) return model.logo;
  if (model.d) {
    return <NeutralMark d={model.d} color={model.color ?? "#559bc2"} viewBox={model.viewBox ?? "0 0 24 24"} />;
  }
  const fallback = NEUTRAL_SPECS[index % NEUTRAL_SPECS.length];
  return <NeutralMark d={fallback.d} color={model.color ?? fallback.color} />;
}

export function ModelOrbit({
  models = defaultOrbitModels,
  labels = true,
  draggable = true,
  autoRotate = false,
  className,
  label = "중앙 에이전트 허브와 연결된 중립 역할 궤도",
  caption = "AgentDesk · 허브를 중심으로 역할 타일이 연결됩니다",
}: ModelOrbitProps) {
  const id = "aui-mor-" + useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const reduced = useReducedMotion();

  const copy: ModelOrbitLabels = useMemo(() => {
    if (typeof labels === "boolean") {
      return { ...DEFAULT_LABELS, numbers: labels };
    }
    return { ...DEFAULT_LABELS, ...labels, numbers: labels?.numbers ?? true };
  }, [labels]);

  const list = useMemo(
    () => (Array.isArray(models) ? models.filter((m): m is OrbitModel => Boolean(m && typeof m === "object")).slice(0, MAX) : []),
    [models],
  );

  const [turn, setTurn] = useState(0);
  const [dragging, setDragging] = useState(false);
  const [hover, setHover] = useState<number | null>(null);
  const [spinning, setSpinning] = useState(autoRotate);
  const drag = useRef<{ x: number; t: number; v: number } | null>(null);
  const glide = useRef(0);
  const box = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setSpinning(autoRotate);
  }, [autoRotate]);

  useEffect(() => () => cancelAnimationFrame(glide.current), []);

  useEffect(() => {
    if (!spinning || reduced || dragging || list.length < 2) return;
    let raf = 0;
    let last = performance.now();
    const loop = (now: number) => {
      const dt = Math.min(64, now - last);
      last = now;
      setTurn((prev) => prev - dt * 0.016);
      raf = requestAnimationFrame(loop);
    };
    raf = requestAnimationFrame(loop);
    return () => cancelAnimationFrame(raf);
  }, [spinning, reduced, dragging, list.length]);

  const perPx = () => 180 / Math.max(240, box.current?.clientWidth ?? 720);

  const stepOrbit = (direction: 1 | -1) => {
    if (!list.length) return;
    cancelAnimationFrame(glide.current);
    const stepDeg = 360 / list.length;
    setTurn((prev) => prev - direction * stepDeg);
  };

  const onDown = (e: PointerEvent<HTMLDivElement>) => {
    if (!draggable || !list.length || e.button !== 0) return;
    cancelAnimationFrame(glide.current);
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      /* Synthetic pointer events in unit tests may not register an active pointer id */
    }
    drag.current = { x: e.clientX, t: performance.now(), v: 0 };
    setDragging(true);
  };

  const onMove = (e: PointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d) return;
    const now = performance.now();
    const dx = e.clientX - d.x;
    const step = -dx * perPx();
    d.v = step / Math.max(8, now - d.t);
    d.x = e.clientX;
    d.t = now;
    setTurn((t) => t + step);
  };

  const onUp = () => {
    const d = drag.current;
    drag.current = null;
    setDragging(false);
    if (!d || reduced) return;
    let v = d.v * 16;
    let last = performance.now();
    const run = (now: number) => {
      const dt = Math.min(48, now - last) / 16;
      last = now;
      v *= Math.pow(0.91, dt);
      if (Math.abs(v) < 0.02) return;
      setTurn((t) => t + v * dt);
      glide.current = requestAnimationFrame(run);
    };
    glide.current = requestAnimationFrame(run);
  };

  const onKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (!draggable || !list.length) return;
    const step = 360 / Math.max(1, list.length) / 2;
    if (e.key === "ArrowLeft") setTurn((t) => t + step);
    else if (e.key === "ArrowRight") setTurn((t) => t - step);
    else if (e.key === "Home") setTurn(0);
    else return;
    e.preventDefault();
  };

  const nodes = list
    .map((m, i, all) => {
      const deg = spot(i, all.length) + turn;
      return { ...m, i, deg, ...pointAt(deg) };
    })
    .sort((a, b) => a.y - b.y);

  const frontNode = nodes.length ? nodes[nodes.length - 1] : null;
  const activeReadout = frontNode?.name?.trim() || (list.length ? `#${(frontNode?.i ?? 0) + 1}` : copy.emptyReadout);
  const beams = nodes.map((n) => ({ b: beamFor(n.x, n.y, n.near), near: n.near, i: n.i }));

  return (
    <figure className={["aui-model-orbit", className].filter(Boolean).join(" ")}>
      <style href="aui-model-orbit" precedence="default">
        {css}
      </style>

      <div
        ref={box}
        className="aui-model-orbit-stage"
        role="img"
        aria-label={draggable && list.length > 0 ? `${label} — ${copy.dragHint}` : label}
        tabIndex={draggable && list.length > 0 ? 0 : undefined}
        data-draggable={(draggable && list.length > 0) || undefined}
        data-dragging={dragging || undefined}
        onPointerDown={onDown}
        onPointerMove={onMove}
        onPointerUp={onUp}
        onPointerCancel={onUp}
        onKeyDown={onKey}
      >
        <svg className="aui-model-orbit-art" viewBox={`0 0 ${W} ${H}`} aria-hidden="true">
          <defs>
            <filter id={`${id}-lift`} x="-40%" y="-40%" width="180%" height="200%">
              <feDropShadow dx="0" dy="6" stdDeviation="7" className="aui-model-orbit-shadow" floodOpacity="0.08" />
              <feDropShadow dx="0" dy="1" stdDeviation="1" className="aui-model-orbit-shadow" floodOpacity="0.06" />
            </filter>
            <linearGradient id={`${id}-band`} x1="0" y1={CY - R * FLAT} x2="0" y2={CY + R * FLAT} gradientUnits="userSpaceOnUse">
              <stop offset="0" className="aui-model-orbit-band-far" />
              <stop offset="1" className="aui-model-orbit-band-near" />
            </linearGradient>
            <radialGradient id={`${id}-glow`} cx="50%" cy="50%" r="50%">
              <stop offset="0" className="aui-model-orbit-glow-in" />
              <stop offset="1" className="aui-model-orbit-glow-out" />
            </radialGradient>
            {nodes.map((n) => {
              const target = beamFor(n.x, n.y, n.near);
              return (
                <linearGradient
                  key={n.i}
                  id={`${id}-beam${n.i}`}
                  x1={n.x}
                  y1={n.y}
                  x2={target.x1}
                  y2={target.y1}
                  gradientUnits="userSpaceOnUse"
                >
                  <stop offset="0" className="aui-model-orbit-beam-from" />
                  <stop offset="1" className="aui-model-orbit-beam-to" />
                </linearGradient>
              );
            })}
          </defs>

          <ellipse fill={`url(#${id}-glow)`} cx={CX} cy={CY} rx={R * 0.56} ry={R * 0.56 * FLAT} />
          <ellipse className="aui-model-orbit-ripple" cx={CX} cy={CY} rx={R * 0.21} ry={R * 0.21 * FLAT} />
          <ellipse className="aui-model-orbit-ripple" cx={CX} cy={CY} rx={R * 0.37} ry={R * 0.37 * FLAT} />
          <path className="aui-model-orbit-track" fill={`url(#${id}-band)`} fillRule="evenodd" d={`${oval(R + 20)} ${oval(R - 20)}`} />

          <g transform={`translate(${CX} ${CY}) scale(1 ${LEAN})`}>
            <circle className="aui-model-orbit-halo" r="44" />
            <circle className="aui-model-orbit-chip aui-model-orbit-tile" r={HUB_R} filter={`url(#${id}-lift)`} />
            {HUB_GRID.map((on, k) =>
              on ? (
                <rect
                  key={k}
                  className="aui-model-orbit-pixel"
                  x={-11 + (k % 5) * 4.6}
                  y={-11 + Math.floor(k / 5) * 4.6}
                  width="3.6"
                  height="3.6"
                  rx="0.9"
                />
              ) : null,
            )}
          </g>

          {beams.map(({ b, near, i }) => {
            const d = `M${b.x0.toFixed(1)} ${b.y0.toFixed(1)} Q${b.cx.toFixed(1)} ${b.cy.toFixed(1)} ${b.x1.toFixed(1)} ${b.y1.toFixed(1)}`;
            return (
              <g key={`b${i}`} style={{ opacity: 0.3 + near * 0.7 }}>
                <path className="aui-model-orbit-beam-glow" d={d} stroke={`url(#${id}-beam${i})`} />
                <path className="aui-model-orbit-beam" d={d} stroke={`url(#${id}-beam${i})`} />
              </g>
            );
          })}

          <Sparks id={id} beams={beams} paused={reduced || list.length === 0} />

          {nodes.map((n) => {
            const s = 0.62 + n.near * 0.46;
            const fade = 0.36 + n.near * 0.64;
            return (
              <g
                key={`n${n.i}`}
                className="aui-model-orbit-node"
                transform={`translate(${n.x.toFixed(1)} ${n.y.toFixed(1)}) scale(${s.toFixed(3)})`}
                style={{ opacity: fade }}
                onPointerEnter={() => setHover(n.i)}
                onPointerLeave={() => setHover((h) => (h === n.i ? null : h))}
              >
                <g transform={`scale(1 ${LEAN})`}>
                  <rect
                    className="aui-model-orbit-chip aui-model-orbit-tile"
                    x="-28"
                    y="-28"
                    width="56"
                    height="56"
                    rx="16"
                    filter={`url(#${id}-lift)`}
                  />
                  <g transform="scale(1.12)">{renderModelLogo(n, n.i)}</g>
                </g>
                {copy.numbers && (
                  <text className="aui-model-orbit-num" x="35" y="-18">
                    {String(n.i + 1).padStart(2, "0")}
                  </text>
                )}
              </g>
            );
          })}
        </svg>

        {nodes.map((n) => {
          if (n.i !== hover || dragging || !String(n.name ?? "").trim()) return null;
          const pctX = Math.min(84, Math.max(16, (n.x / W) * 100));
          const pctY = Math.min(88, Math.max(14, ((n.y - 28 * LEAN * (0.62 + n.near * 0.46)) / H) * 100));
          return (
            <span
              key={`tip${n.i}`}
              className="aui-model-orbit-tip"
              style={{ left: `${pctX}%`, top: `${pctY}%` }}
            >
              {n.name}
            </span>
          );
        })}

        {list.length === 0 && <p className="aui-model-orbit-empty">{copy.empty}</p>}
      </div>

      {caption && <figcaption className="aui-model-orbit-caption">{caption}</figcaption>}

      <div className="aui-model-orbit-controls">
        <button
          type="button"
          className="aui-model-orbit-btn"
          disabled={!list.length}
          aria-label={copy.prev}
          onClick={() => stepOrbit(-1)}
        >
          <ChevronLeft size={18} aria-hidden="true" />
        </button>

        <button
          type="button"
          className="aui-model-orbit-btn"
          disabled={list.length < 2 || reduced}
          aria-pressed={spinning && !reduced}
          aria-label={spinning && !reduced ? copy.pause : copy.autoPlay}
          onClick={() => setSpinning((s) => !s)}
        >
          {spinning && !reduced ? <Pause size={16} aria-hidden="true" /> : <Play size={16} aria-hidden="true" />}
        </button>

        <output className="aui-model-orbit-readout" aria-live="polite">
          {activeReadout}
        </output>

        <button
          type="button"
          className="aui-model-orbit-btn"
          disabled={!list.length}
          aria-label={copy.next}
          onClick={() => stepOrbit(1)}
        >
          <ChevronRight size={18} aria-hidden="true" />
        </button>
      </div>
    </figure>
  );
}

const css = /* css */ `
.aui-model-orbit {
  --aui-model-orbit-ink: var(--aui-fg, #171717);
  --aui-model-orbit-muted: var(--aui-fg-muted, #64748b);
  --aui-model-orbit-chip: var(--aui-bg-2, #ffffff);
  --aui-model-orbit-halo: var(--aui-line, rgba(15, 23, 42, 0.12));
  --aui-model-orbit-band: rgba(15, 23, 42, 0.045);
  --aui-model-orbit-agent: var(--aui-accent, #2563eb);
  --aui-model-orbit-spark: var(--aui-info, #0090fe);
  --aui-model-orbit-num: var(--aui-fg-faint, rgba(15, 23, 42, 0.42));
  --aui-model-orbit-shadow: #000000;
  --aui-model-orbit-tip: rgba(15, 23, 42, 0.9);
  --aui-model-orbit-tip-ink: #fcfcfc;
  --aui-model-orbit-btn-bg: var(--aui-bg-1, #f8fafc);
  --aui-model-orbit-btn-line: var(--aui-line, #dbe2ec);
  --aui-model-orbit-focus: var(--aui-focus, #2563eb);
  box-sizing: border-box;
  margin: 0 auto;
  width: 100%;
  max-width: 60rem;
  min-width: 0;
  container-type: inline-size;
  font-family: var(--aui-font-sans, "Inter", ui-sans-serif, system-ui, -apple-system, sans-serif);
  color: var(--aui-model-orbit-ink);
}
.aui-model-orbit *, .aui-model-orbit *::before, .aui-model-orbit *::after {
  box-sizing: border-box;
}
.aui-model-orbit-stage {
  position: relative;
  display: block;
  width: 100%;
  min-height: 160px;
  aspect-ratio: 16 / 9;
  overflow: hidden;
  border-radius: var(--aui-r-lg, 16px);
  outline: none;
  touch-action: pan-y;
  -webkit-user-select: none;
  user-select: none;
}
.aui-model-orbit-stage[data-draggable] {
  cursor: grab;
}
.aui-model-orbit-stage[data-dragging] {
  cursor: grabbing;
}
.aui-model-orbit-stage:focus-visible {
  outline: 2px solid var(--aui-model-orbit-focus);
  outline-offset: 2px;
}
.aui-model-orbit-art {
  display: block;
  width: 100%;
  height: 100%;
  overflow: hidden;
}
.aui-model-orbit-node {
  cursor: inherit;
}
.aui-model-orbit-tip {
  position: absolute;
  z-index: 2;
  padding: 4px 9px;
  border-radius: 7px;
  background: var(--aui-model-orbit-tip);
  font-size: 12px;
  font-weight: 500;
  line-height: 16px;
  color: var(--aui-model-orbit-tip-ink);
  max-width: min(220px, calc(100% - 24px));
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  pointer-events: none;
  transform: translate(-50%, calc(-100% - 8px));
  animation: aui-model-orbit-tip 140ms ease-out both;
}
@keyframes aui-model-orbit-tip {
  from {
    opacity: 0;
    transform: translate(-50%, calc(-100% - 4px));
  }
}
.aui-model-orbit-empty {
  position: absolute;
  inset: auto 8% 14%;
  margin: 0;
  padding: 8px 12px;
  border-radius: 10px;
  background: color-mix(in srgb, var(--aui-model-orbit-chip) 88%, transparent);
  border: 1px solid var(--aui-model-orbit-halo);
  text-align: center;
  color: var(--aui-model-orbit-muted);
  font-size: 13px;
  line-height: 1.5;
  word-break: keep-all;
  overflow-wrap: anywhere;
  pointer-events: none;
}
.aui-model-orbit-caption {
  margin: 8px auto 10px;
  max-width: 58ch;
  color: var(--aui-model-orbit-muted);
  text-align: center;
  font-size: 13px;
  line-height: 1.55;
  word-break: keep-all;
  overflow-wrap: anywhere;
}
.aui-model-orbit-controls {
  display: grid;
  grid-template-columns: 44px 44px minmax(0, 1fr) 44px;
  gap: 8px;
  align-items: center;
  max-width: 520px;
  margin: 0 auto;
  min-width: 0;
}
.aui-model-orbit-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 44px;
  min-width: 44px;
  height: 44px;
  min-height: 44px;
  padding: 0;
  border: 1px solid var(--aui-model-orbit-btn-line);
  border-radius: var(--aui-r-md, 12px);
  background: var(--aui-model-orbit-btn-bg);
  color: var(--aui-model-orbit-ink);
  font: inherit;
  cursor: pointer;
  touch-action: manipulation;
  transition: background-color 140ms ease, border-color 140ms ease, opacity 140ms ease;
}
.aui-model-orbit-btn[aria-pressed="true"] {
  border-color: var(--aui-model-orbit-agent);
  color: var(--aui-model-orbit-agent);
}
.aui-model-orbit-btn:focus-visible {
  outline: 2px solid var(--aui-model-orbit-focus);
  outline-offset: 2px;
}
.aui-model-orbit-btn:disabled {
  opacity: 0.45;
  cursor: default;
}
.aui-model-orbit-readout {
  min-width: 0;
  padding: 4px 6px;
  text-align: center;
  color: var(--aui-model-orbit-ink);
  font-size: 13px;
  font-weight: 500;
  line-height: 1.45;
  word-break: keep-all;
  overflow-wrap: anywhere;
}
.aui-model-orbit-pixel {
  fill: var(--aui-model-orbit-agent);
}
.aui-model-orbit-band-far {
  stop-color: var(--aui-model-orbit-band);
  stop-opacity: 0.35;
}
.aui-model-orbit-band-near {
  stop-color: var(--aui-model-orbit-band);
  stop-opacity: 1;
}
.aui-model-orbit-glow-in {
  stop-color: var(--aui-model-orbit-agent);
  stop-opacity: 0.16;
}
.aui-model-orbit-glow-out {
  stop-color: var(--aui-model-orbit-agent);
  stop-opacity: 0;
}
.aui-model-orbit-ripple {
  fill: none;
  stroke: var(--aui-model-orbit-agent);
  stroke-opacity: 0.18;
  stroke-width: 1;
}
.aui-model-orbit-beam-from {
  stop-color: var(--aui-model-orbit-agent);
  stop-opacity: 0.08;
}
.aui-model-orbit-beam-to {
  stop-color: var(--aui-model-orbit-agent);
  stop-opacity: 0.72;
}
.aui-model-orbit-beam {
  fill: none;
  stroke-width: 1.4;
  stroke-linecap: round;
}
.aui-model-orbit-beam-glow {
  fill: none;
  stroke-width: 6;
  stroke-linecap: round;
  opacity: 0.12;
}
.aui-model-orbit-tile {
  stroke: var(--aui-model-orbit-halo);
  stroke-width: 1;
}
.aui-model-orbit-spark-tail {
  stop-color: var(--aui-model-orbit-spark);
  stop-opacity: 0;
}
.aui-model-orbit-spark-head {
  stop-color: var(--aui-model-orbit-spark);
  stop-opacity: 1;
}
.aui-model-orbit-spark {
  fill: none;
  stroke-width: 2;
  stroke-linecap: round;
}
.aui-model-orbit-chip {
  fill: var(--aui-model-orbit-chip);
}
.aui-model-orbit-halo {
  fill: none;
  stroke: var(--aui-model-orbit-halo);
  stroke-width: 1;
}
.aui-model-orbit-shadow {
  flood-color: var(--aui-model-orbit-shadow);
}
.aui-model-orbit-num {
  font-size: 12px;
  font-weight: 500;
  letter-spacing: 0.04em;
  fill: var(--aui-model-orbit-num);
  font-variant-numeric: tabular-nums;
}
@media (prefers-reduced-motion: reduce) {
  .aui-model-orbit-tip,
  .aui-model-orbit-btn {
    animation: none !important;
    transition: none !important;
  }
}
:where(.dark, [data-theme="dark"]) .aui-model-orbit {
  --aui-model-orbit-ink: var(--aui-fg, #f2f5fa);
  --aui-model-orbit-muted: var(--aui-fg-muted, #9aa8bd);
  --aui-model-orbit-chip: var(--aui-bg-2, #232834);
  --aui-model-orbit-halo: var(--aui-line, rgba(255, 255, 255, 0.12));
  --aui-model-orbit-band: rgba(255, 255, 255, 0.06);
  --aui-model-orbit-agent: var(--aui-accent, #7da8ff);
  --aui-model-orbit-spark: var(--aui-info, #6dc6ed);
  --aui-model-orbit-num: var(--aui-fg-faint, rgba(255, 255, 255, 0.45));
  --aui-model-orbit-shadow: #000000;
  --aui-model-orbit-tip: rgba(248, 250, 252, 0.94);
  --aui-model-orbit-tip-ink: #11151e;
  --aui-model-orbit-btn-bg: var(--aui-bg-1, #191e29);
  --aui-model-orbit-btn-line: var(--aui-line, #3a4558);
  --aui-model-orbit-focus: var(--aui-focus, #9692ff);
}
`;

const longOrbitModels: OrbitModel[] = defaultOrbitModels.map((model, index) =>
  index === 0
    ? {
        ...model,
        name: "장기 실행 릴리스 검증 담당 · agentdesk_runtime_release_verification_relay_node_v2",
      }
    : index === 1
      ? {
          ...model,
          name: "다중 채널 감사 리뷰어 · cross_channel_transcript_consistency_reviewer",
        }
      : model,
);

export function ModelOrbitDemo({
  variant,
  state,
}: {
  variant?: string;
  state?: string;
}) {
  const mode = state ?? variant ?? "default";
  if (mode === "empty") {
    return (
      <ModelOrbit
        key="empty"
        models={[]}
        caption="등록된 에이전트 역할이 없으면 빈 상태 안내와 비활성 회전 컨트롤이 표시됩니다."
      />
    );
  }
  if (mode === "long") {
    return (
      <ModelOrbit
        key="long"
        models={longOrbitModels}
        caption="긴 한국어 역할명과 공백 없는 식별자는 툴팁에서 말줄임되고 아래 상태 표시줄에서 전체 이름을 읽을 수 있습니다."
      />
    );
  }
  return <ModelOrbit key={mode} autoRotate={mode === "interactive"} />;
}
