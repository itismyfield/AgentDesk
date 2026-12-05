import { useMemo, useRef, useState, type CSSProperties, type KeyboardEvent, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import { ArrowUpRight, Calendar } from "lucide-react";

// Clean-room implementation from public MIT reference spec (run-window-clean).
// Deterministic 5x5 symmetric pixel mark + >= 44x44px accessible slider controls.

export interface WindowAgent {
  id: string;
  name: string;
}

export interface RunWindowLabels {
  title: string;
  label: string;
  actionLabel: string;
  windowSlider: string;
  startSlider: string;
  endSlider: string;
  runningNow: string;
  startsIn: (duration: string) => string;
  endedAgo: (duration: string) => string;
}

export const runWindowDefaultLabels: RunWindowLabels = {
  title: "Run Window",
  label: "Run",
  actionLabel: "Open",
  windowSlider: "Window",
  startSlider: "Start",
  endSlider: "End",
  runningNow: "Running now",
  startsIn: (duration) => `Starts in ${duration}`,
  endedAgo: (duration) => `Ended ${duration} ago`,
};

export interface RunWindowProps {
  range?: [number, number];
  start?: number;
  end?: number;
  now?: number;
  onChange?: (start: number, end: number) => void;
  step?: number;
  agent?: WindowAgent;
  label?: string;
  title?: string;
  icon?: ReactNode;
  actionLabel?: string;
  onAction?: () => void;
  /** Point-in-time trigger (e.g. cron): hides synthetic end time and span duration. */
  pointInTime?: boolean;
  labels?: Partial<RunWindowLabels>;
  className?: string;
  style?: CSSProperties;
}

export function formatClockMinutes(minutesFromMidnight: number): string {
  const safe = Number.isFinite(minutesFromMidnight) ? Math.round(minutesFromMidnight) : 0;
  const wrapped = ((safe % 1440) + 1440) % 1440;
  const hh = Math.floor(wrapped / 60);
  const mm = wrapped % 60;
  return `${String(hh).padStart(2, "0")}:${String(mm).padStart(2, "0")}`;
}

export function formatMinutesSpan(minutes: number): string {
  const clean = Math.max(0, Math.round(Number.isFinite(minutes) ? minutes : 0));
  if (clean < 60) return `${clean}m`;
  const h = Math.floor(clean / 60);
  const m = clean % 60;
  return m > 0 ? `${h}h ${m}m` : `${h}h`;
}

export function clampRunWindow(
  range: [number, number],
  rawStart: number,
  rawEnd: number,
  rawStep = 5,
): { rangeStart: number; rangeEnd: number; start: number; end: number; step: number; minSpan: number } {
  const step = Math.max(1, Math.round(Number.isFinite(rawStep) && rawStep > 0 ? rawStep : 5));
  const r0 = Number.isFinite(range[0]) ? Math.round(range[0]) : 480;
  const r1Raw = Number.isFinite(range[1]) ? Math.round(range[1]) : r0 + 180;
  const rangeStart = Math.min(r0, r1Raw);
  const rangeEnd = Math.max(rangeStart + step * 2, Math.max(r0, r1Raw));
  const minSpan = Math.min(rangeEnd - rangeStart, step * 2);

  let s = Number.isFinite(rawStart) ? Math.round(rawStart) : rangeStart;
  let e = Number.isFinite(rawEnd) ? Math.round(rawEnd) : s + minSpan;
  if (e < s) {
    const tmp = s;
    s = e;
    e = tmp;
  }
  s = Math.max(rangeStart, Math.min(rangeEnd - minSpan, s));
  e = Math.max(s + minSpan, Math.min(rangeEnd, e));
  return { rangeStart, rangeEnd, start: s, end: e, step, minSpan };
}

function buildWindowPixelGrid(seed: string): boolean[][] {
  const input = seed || "window-agent";
  let hash = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  const grid: boolean[][] = [];
  let bit = 0;
  let lit = 0;
  for (let r = 0; r < 5; r += 1) {
    const a = ((hash >>> (bit++ % 29)) & 1) === 1;
    const b = ((hash >>> (bit++ % 29)) & 1) === 1;
    const c = ((hash >>> (bit++ % 29)) & 1) === 1;
    const row = [a, b, c, b, a];
    lit += row.filter(Boolean).length;
    grid.push(row);
  }
  if (lit < 5) {
    grid[1][1] = true;
    grid[1][3] = true;
    grid[2][2] = true;
    grid[3][1] = true;
    grid[3][3] = true;
  }
  return grid;
}

const STYLES = `
.aui-run-window,
.aui-run-window * {
  box-sizing: border-box;
}

.aui-run-window {
  --aui-run-window-surface: var(--aui-bg-2, #ffffff);
  --aui-run-window-subtle: var(--aui-bg-1, #f4f7fb);
  --aui-run-window-fg: var(--aui-fg, #141c2b);
  --aui-run-window-dim: var(--aui-fg-dim, #3e4c63);
  --aui-run-window-muted: var(--aui-fg-muted, #64748b);
  --aui-run-window-faint: var(--aui-fg-faint, #94a3b8);
  --aui-run-window-line: var(--aui-line, #e2e8f0);
  --aui-run-window-focus: var(--aui-focus, var(--aui-accent, #6366f1));
  --aui-run-window-icon: #ef4444;
  --aui-run-window-from: #6366f1;
  --aui-run-window-to: #ec4899;
  --aui-run-window-now: #0ea5e9;
  container-type: inline-size;
  container-name: aui-run-window;
  display: block;
  width: 100%;
  max-width: 100%;
  min-width: 0;
  height: 100%;
  font-family: var(--aui-font-sans, -apple-system, BlinkMacSystemFont, "Apple SD Gothic Neo", "Noto Sans KR", system-ui, sans-serif);
  font-variant-numeric: tabular-nums;
  word-break: keep-all;
  overflow-wrap: anywhere;
}

:where(.dark, [data-theme="dark"]) .aui-run-window {
  --aui-run-window-surface: var(--aui-bg-2, #181f2c);
  --aui-run-window-subtle: var(--aui-bg-1, #121722);
  --aui-run-window-fg: var(--aui-fg, #f1f5f9);
  --aui-run-window-dim: var(--aui-fg-dim, #cbd5e1);
  --aui-run-window-muted: var(--aui-fg-muted, #94a3b8);
  --aui-run-window-faint: var(--aui-fg-faint, #64748b);
  --aui-run-window-line: var(--aui-line, #2b3548);
  --aui-run-window-focus: var(--aui-focus, var(--aui-accent, #818cf8));
  --aui-run-window-icon: #f87171;
  --aui-run-window-from: #818cf8;
  --aui-run-window-to: #f472b6;
  --aui-run-window-now: #38bdf8;
}

.aui-run-window-frame {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 12px;
  width: 100%;
  height: 100%;
  min-width: 0;
  padding: 16px;
  border: 1px solid var(--aui-run-window-line);
  border-radius: var(--aui-r-lg, 16px);
  background: var(--aui-run-window-surface);
  color: var(--aui-run-window-fg);
  box-shadow: var(--aui-shadow-sm, 0 8px 24px rgb(15 23 42 / 0.04));
}

.aui-run-window-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-run-window-heading {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 auto;
}

.aui-run-window-mark {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 24px;
  height: 24px;
  border-radius: 7px;
  background: color-mix(in srgb, var(--aui-run-window-icon) 14%, transparent);
  color: var(--aui-run-window-icon);
}

.aui-run-window-title {
  margin: 0;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 14px;
  line-height: 20px;
  font-weight: 600;
}

.aui-run-window-action {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  flex: none;
  min-width: 44px;
  min-height: 44px;
  padding: 0 12px;
  border: 1px solid var(--aui-run-window-line);
  border-radius: var(--aui-r-sm, 10px);
  background: var(--aui-run-window-subtle);
  color: var(--aui-run-window-dim);
  font: 500 12.5px/1 var(--aui-font-sans, system-ui, sans-serif);
  cursor: pointer;
}

.aui-run-window-action:focus-visible,
.aui-run-window-slider:focus-visible {
  outline: 2px solid var(--aui-run-window-focus);
  outline-offset: 2px;
}

.aui-run-window-ruler-box {
  position: relative;
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}

.aui-run-window-times-row {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: space-between;
  height: 18px;
  font-size: 11px;
  color: var(--aui-run-window-faint);
}

.aui-run-window-edge-time[data-step-aside="true"] {
  opacity: 0;
}

.aui-run-window-float-time {
  position: absolute;
  top: 0;
  color: var(--aui-run-window-fg);
  font-size: 11.5px;
  font-weight: 600;
  white-space: nowrap;
  transition: left 200ms cubic-bezier(0.22, 1, 0.36, 1);
}

.aui-run-window-ruler {
  position: relative;
  width: 100%;
  height: 54px;
  border-radius: var(--aui-r-md, 12px);
  border: 1px solid var(--aui-run-window-line);
  background: var(--aui-run-window-subtle);
  overflow: hidden;
  user-select: none;
}

.aui-run-window-ruler[data-movable="true"] {
  cursor: grab;
  touch-action: none;
}

.aui-run-window-ticks {
  position: absolute;
  inset: 0;
  pointer-events: none;
}

.aui-run-window-tick {
  position: absolute;
  bottom: 0;
  width: 1px;
  height: 8px;
  background: var(--aui-run-window-line);
}

.aui-run-window-tick[data-major="true"] {
  height: 14px;
  background: color-mix(in srgb, var(--aui-run-window-muted) 45%, transparent);
}

.aui-run-window-block {
  position: absolute;
  top: 6px;
  bottom: 6px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  padding: 0 7px;
  border-radius: 9px;
  background: linear-gradient(
    90deg,
    color-mix(in srgb, var(--aui-run-window-from) 24%, var(--aui-run-window-surface)),
    color-mix(in srgb, var(--aui-run-window-to) 24%, var(--aui-run-window-surface))
  );
  border: 1.5px solid var(--aui-run-window-from);
  overflow: hidden;
  transition: left 200ms cubic-bezier(0.22, 1, 0.36, 1), width 200ms cubic-bezier(0.22, 1, 0.36, 1);
}

.aui-run-window-elapsed {
  position: absolute;
  top: 0;
  bottom: 0;
  left: 0;
  background: linear-gradient(
    90deg,
    color-mix(in srgb, var(--aui-run-window-from) 48%, transparent),
    color-mix(in srgb, var(--aui-run-window-to) 48%, transparent)
  );
  pointer-events: none;
  overflow: hidden;
}

.aui-run-window-sweep {
  position: absolute;
  inset: 0;
  background: linear-gradient(90deg, transparent, rgb(255 255 255 / 0.4), transparent);
  animation: aui-run-window-sweep 1.5s linear infinite;
}

.aui-run-window-grip-bar {
  position: relative;
  z-index: 1;
  width: 3px;
  height: 18px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--aui-run-window-from) 65%, transparent);
  flex: none;
}

.aui-run-window-grip-bar[data-quiet="true"] {
  opacity: 0.25;
}

.aui-run-window-agent {
  position: relative;
  z-index: 1;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  overflow: hidden;
}

.aui-run-window-pixels {
  display: grid;
  grid-template-columns: repeat(5, 2.5px);
  grid-template-rows: repeat(5, 2.5px);
  gap: 1px;
  flex: none;
}

.aui-run-window-px {
  width: 2.5px;
  height: 2.5px;
  border-radius: 0.5px;
}

.aui-run-window-px[data-on="true"] {
  background: var(--aui-run-window-from);
}

.aui-run-window-block[data-running="true"] .aui-run-window-px[data-on="true"] {
  animation: aui-run-window-twinkle 1.2s ease-in-out infinite;
}

.aui-run-window-agent-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12px;
  font-weight: 600;
  color: var(--aui-run-window-fg);
}

.aui-run-window-now {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 2px;
  background: var(--aui-run-window-now);
  box-shadow: 0 0 8px var(--aui-run-window-now);
  pointer-events: none;
  z-index: 2;
  transition: left 220ms linear;
}

.aui-run-window-sliders {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 6px;
  min-width: 0;
}

.aui-run-window-slider {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 2px;
  min-width: 44px;
  min-height: 46px;
  padding: 4px 6px;
  border: 1px solid var(--aui-run-window-line);
  border-radius: var(--aui-r-sm, 10px);
  background: var(--aui-run-window-subtle);
  color: var(--aui-run-window-fg);
  cursor: pointer;
  user-select: none;
  touch-action: manipulation;
  transition: border-color 150ms ease, background 150ms ease;
}

.aui-run-window-slider:hover {
  border-color: var(--aui-run-window-from);
}

.aui-run-window-slider-kind {
  font-size: 10.5px;
  line-height: 13px;
  color: var(--aui-run-window-muted);
}

.aui-run-window-slider-val {
  font-size: 11.5px;
  line-height: 15px;
  font-weight: 600;
  white-space: nowrap;
}

.aui-run-window-footer {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 4px 10px;
  min-width: 0;
  font-size: 12px;
  line-height: 18px;
  color: var(--aui-run-window-muted);
}

.aui-run-window-summary {
  color: var(--aui-run-window-dim);
  font-weight: 500;
}

@keyframes aui-run-window-sweep {
  from {
    transform: translateX(-100%);
  }
  to {
    transform: translateX(100%);
  }
}

@keyframes aui-run-window-twinkle {
  0%, 100% {
    opacity: 1;
  }
  50% {
    opacity: 0.35;
  }
}

@container aui-run-window (max-width: 420px) {
  .aui-run-window-frame {
    padding: 13px;
    gap: 10px;
  }
  .aui-run-window-agent-name {
    display: none;
  }
  .aui-run-window-edge-time {
    display: none;
  }
}

@container aui-run-window (max-width: 320px) {
  .aui-run-window-sliders {
    grid-template-columns: minmax(0, 1fr);
  }
}

@media (prefers-reduced-motion: reduce) {
  .aui-run-window-block,
  .aui-run-window-float-time,
  .aui-run-window-now,
  .aui-run-window-sweep,
  .aui-run-window-px {
    animation: none !important;
    transition: none !important;
  }
}
`;

export function RunWindow({
  range = [480, 720],
  start: startProp = 540,
  end: endProp = 600,
  now,
  onChange,
  step: stepProp = 5,
  agent,
  label: labelProp,
  title: titleProp,
  icon,
  pointInTime = false,
  actionLabel: actionLabelProp,
  onAction,
  labels,
  className = "",
  style,
}: RunWindowProps) {
  const text: RunWindowLabels = { ...runWindowDefaultLabels, ...labels };
  const title = titleProp ?? text.title;
  const label = labelProp ?? text.label;
  const actionLabel = actionLabelProp ?? text.actionLabel;

  const clamped = useMemo(
    () => clampRunWindow(range, startProp, endProp, stepProp),
    [endProp, range, startProp, stepProp],
  );
  const { rangeStart, rangeEnd, start, end, step, minSpan } = clamped;
  const totalSpan = Math.max(1, rangeEnd - rangeStart);
  const durationMins = end - start;

  const leftPct = ((start - rangeStart) / totalSpan) * 100;
  const endPct = ((end - rangeStart) / totalSpan) * 100;
  const widthPct = Math.max(3, endPct - leftPct);

  const isRunning =
    typeof now === "number" && Number.isFinite(now) && now >= start && now <= end;
  const nowPct =
    typeof now === "number" && Number.isFinite(now) && now >= rangeStart && now <= rangeEnd
      ? ((now - rangeStart) / totalSpan) * 100
      : undefined;
  const elapsedInsidePct = isRunning && now !== undefined ? ((now - start) / Math.max(1, durationMins)) * 100 : 0;

  const ticks = useMemo(() => {
    const tickInterval = totalSpan <= 120 ? 15 : totalSpan <= 420 ? 60 : 180;
    const majorInterval = tickInterval === 15 ? 60 : tickInterval === 60 ? 180 : 360;
    const first = Math.ceil(rangeStart / tickInterval) * tickInterval;
    const list: Array<{ minute: number; pct: number; major: boolean }> = [];
    for (let m = first; m <= rangeEnd; m += tickInterval) {
      list.push({
        minute: m,
        pct: ((m - rangeStart) / totalSpan) * 100,
        major: m % majorInterval === 0,
      });
    }
    return list;
  }, [rangeEnd, rangeStart, totalSpan]);

  const pixelGrid = useMemo(() => buildWindowPixelGrid(agent?.id ?? title), [agent?.id, title]);

  const snap = (value: number) => Math.round(value / step) * step;

  const applyWindowMove = (delta: number) => {
    if (!onChange) return;
    const len = end - start;
    const nextStart = Math.max(rangeStart, Math.min(rangeEnd - len, snap(start + delta)));
    onChange(nextStart, nextStart + len);
  };

  const applyStartMove = (delta: number) => {
    if (!onChange) return;
    const nextStart = Math.max(rangeStart, Math.min(end - minSpan, snap(start + delta)));
    onChange(nextStart, end);
  };

  const applyEndMove = (delta: number) => {
    if (!onChange) return;
    const nextEnd = Math.max(start + minSpan, Math.min(rangeEnd, snap(end + delta)));
    onChange(start, nextEnd);
  };

  const rulerRef = useRef<HTMLDivElement>(null);
  const dragState = useRef<{
    mode: "window" | "start" | "end";
    originX: number;
    initStart: number;
    initEnd: number;
  } | null>(null);

  const handleRulerPointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (!onChange || !rulerRef.current) return;
    const rect = rulerRef.current.getBoundingClientRect();
    if (rect.width <= 0) return;
    const relRatio = Math.max(0, Math.min(1, (event.clientX - rect.left) / rect.width));
    const pointerMin = rangeStart + relRatio * totalSpan;
    const edgeThreshold = Math.max(step, totalSpan * 0.04);

    let dragMode: "window" | "start" | "end" = "window";
    if (Math.abs(pointerMin - start) <= edgeThreshold) {
      dragMode = "start";
    } else if (Math.abs(pointerMin - end) <= edgeThreshold) {
      dragMode = "end";
    } else if (pointerMin < start || pointerMin > end) {
      const len = end - start;
      const centeredStart = Math.max(rangeStart, Math.min(rangeEnd - len, snap(pointerMin - len / 2)));
      onChange(centeredStart, centeredStart + len);
      return;
    }

    dragState.current = {
      mode: dragMode,
      originX: event.clientX,
      initStart: start,
      initEnd: end,
    };
    event.currentTarget.setPointerCapture?.(event.pointerId);
  };

  const handleRulerPointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (!onChange || !dragState.current || !rulerRef.current) return;
    const rect = rulerRef.current.getBoundingClientRect();
    if (rect.width <= 0) return;
    const deltaMinutes = ((event.clientX - dragState.current.originX) / rect.width) * totalSpan;
    const { mode: dMode, initStart, initEnd } = dragState.current;
    if (dMode === "window") {
      const len = initEnd - initStart;
      const nextStart = Math.max(rangeStart, Math.min(rangeEnd - len, snap(initStart + deltaMinutes)));
      onChange(nextStart, nextStart + len);
    } else if (dMode === "start") {
      const nextStart = Math.max(rangeStart, Math.min(initEnd - minSpan, snap(initStart + deltaMinutes)));
      onChange(nextStart, initEnd);
    } else {
      const nextEnd = Math.max(initStart + minSpan, Math.min(rangeEnd, snap(initEnd + deltaMinutes)));
      onChange(initStart, nextEnd);
    }
  };

  const handleRulerPointerUp = () => {
    dragState.current = null;
  };

  const makeSliderKeyHandler =
    (applyFn: (delta: number) => void) => (event: KeyboardEvent<HTMLDivElement>) => {
      if (!onChange) return;
      const jump = event.shiftKey ? 30 : step;
      if (event.key === "ArrowLeft" || event.key === "ArrowDown") {
        event.preventDefault();
        applyFn(-jump);
      } else if (event.key === "ArrowRight" || event.key === "ArrowUp") {
        event.preventDefault();
        applyFn(jump);
      } else if (event.key === "Home") {
        event.preventDefault();
        applyFn(-(rangeEnd - rangeStart));
      } else if (event.key === "End") {
        event.preventDefault();
        applyFn(rangeEnd - rangeStart);
      }
    };

  const makeSliderTapHandler =
    (applyFn: (delta: number) => void) => (event: ReactPointerEvent<HTMLDivElement>) => {
      if (!onChange) return;
      const rect = event.currentTarget.getBoundingClientRect();
      const isRightHalf = rect.width > 0 ? event.clientX - rect.left >= rect.width / 2 : true;
      applyFn(isRightHalf ? step : -step);
    };

  const startText = formatClockMinutes(start);
  const endText = formatClockMinutes(end);
  const joinedShort = widthPct < 24;

  const statusNote = useMemo(() => {
    if (typeof now !== "number" || !Number.isFinite(now)) {
      return `${startText}–${endText}`;
    }
    if (now < start) return text.startsIn(formatMinutesSpan(start - now));
    if (now <= end) return text.runningNow;
    return text.endedAgo(formatMinutesSpan(now - end));
  }, [end, endText, now, start, startText, text]);

  const floatPosStyle = (pct: number): CSSProperties => {
    if (pct <= 12) return { left: `${Math.max(0, pct)}%`, transform: "translateX(0)" };
    if (pct >= 88) return { left: `${Math.min(100, pct)}%`, transform: "translateX(-100%)" };
    return { left: `${pct}%`, transform: "translateX(-50%)" };
  };

  return (
    <article className={`aui-run-window ${className}`.trim()} style={style} aria-label={title}>
      <style>{STYLES}</style>
      <div className="aui-run-window-frame">
        <header className="aui-run-window-header">
          <div className="aui-run-window-heading">
            <span className="aui-run-window-mark" aria-hidden="true">
              {icon ?? <Calendar size={14} strokeWidth={2.2} />}
            </span>
            <h3 className="aui-run-window-title" title={title}>
              {title}
            </h3>
          </div>
          {onAction && (
            <button type="button" className="aui-run-window-action" onClick={onAction}>
              <span>{actionLabel}</span>
              <ArrowUpRight size={14} aria-hidden="true" />
            </button>
          )}
        </header>

        <div className="aui-run-window-ruler-box">
          <div className="aui-run-window-times-row" aria-hidden="true">
            <span className="aui-run-window-edge-time" data-step-aside={leftPct < 18 ? "true" : undefined}>
              {formatClockMinutes(rangeStart)}
            </span>
            {pointInTime ? (
              <span className="aui-run-window-float-time" style={floatPosStyle(leftPct)}>
                {startText}
              </span>
            ) : joinedShort ? (
              <span className="aui-run-window-float-time" style={floatPosStyle((leftPct + endPct) / 2)}>
                {startText}–{endText}
              </span>
            ) : (
              <>
                <span className="aui-run-window-float-time" style={floatPosStyle(leftPct)}>
                  {startText}
                </span>
                <span className="aui-run-window-float-time" style={floatPosStyle(endPct)}>
                  {endText}
                </span>
              </>
            )}
            <span className="aui-run-window-edge-time" data-step-aside={endPct > 82 ? "true" : undefined}>
              {formatClockMinutes(rangeEnd)}
            </span>
          </div>

          <div
            ref={rulerRef}
            className="aui-run-window-ruler"
            data-movable={onChange ? "true" : undefined}
            onPointerDown={handleRulerPointerDown}
            onPointerMove={handleRulerPointerMove}
            onPointerUp={handleRulerPointerUp}
            onPointerCancel={handleRulerPointerUp}
          >
            <div className="aui-run-window-ticks" aria-hidden="true">
              {ticks.map((tick) => (
                <span
                  key={tick.minute}
                  className="aui-run-window-tick"
                  data-major={tick.major ? "true" : undefined}
                  style={{ left: `${tick.pct}%` }}
                />
              ))}
            </div>

            <div
              className="aui-run-window-block"
              data-running={isRunning ? "true" : undefined}
              style={{ left: `${leftPct}%`, width: `${widthPct}%` }}
            >
              {isRunning && (
                <span className="aui-run-window-elapsed" style={{ width: `${elapsedInsidePct}%` }} aria-hidden="true">
                  <span className="aui-run-window-sweep" />
                </span>
              )}
              {onChange ? <span className="aui-run-window-grip-bar" aria-hidden="true" /> : null}
              {agent && (
                <span className="aui-run-window-agent" title={agent.name}>
                  <span className="aui-run-window-pixels" aria-hidden="true">
                    {pixelGrid.flatMap((row, rIdx) =>
                      row.map((on, cIdx) => (
                        <span
                          key={`${rIdx}-${cIdx}`}
                          className="aui-run-window-px"
                          data-on={on ? "true" : undefined}
                        />
                      )),
                    )}
                  </span>
                  <span className="aui-run-window-agent-name">{agent.name}</span>
                </span>
              )}
              {onChange ? <span className="aui-run-window-grip-bar" aria-hidden="true" /> : null}
            </div>

            {nowPct !== undefined && (
              <span className="aui-run-window-now" style={{ left: `${nowPct}%` }} aria-hidden="true" />
            )}
          </div>
        </div>

        {onChange && (
          <div className="aui-run-window-sliders">
            <div
              role="slider"
              tabIndex={0}
              className="aui-run-window-slider"
              aria-label={text.windowSlider}
              aria-valuemin={rangeStart}
              aria-valuemax={rangeEnd - durationMins}
              aria-valuenow={start}
              aria-valuetext={`${startText} to ${endText}`}
              onKeyDown={makeSliderKeyHandler(applyWindowMove)}
              onPointerUp={makeSliderTapHandler(applyWindowMove)}
            >
              <span className="aui-run-window-slider-kind">‹ {text.windowSlider} ›</span>
              <span className="aui-run-window-slider-val">
                {startText}–{endText}
              </span>
            </div>

            <div
              role="slider"
              tabIndex={0}
              className="aui-run-window-slider"
              aria-label={text.startSlider}
              aria-valuemin={rangeStart}
              aria-valuemax={end - minSpan}
              aria-valuenow={start}
              aria-valuetext={startText}
              onKeyDown={makeSliderKeyHandler(applyStartMove)}
              onPointerUp={makeSliderTapHandler(applyStartMove)}
            >
              <span className="aui-run-window-slider-kind">‹ {text.startSlider} ›</span>
              <span className="aui-run-window-slider-val">{startText}</span>
            </div>

            <div
              role="slider"
              tabIndex={0}
              className="aui-run-window-slider"
              aria-label={text.endSlider}
              aria-valuemin={start + minSpan}
              aria-valuemax={rangeEnd}
              aria-valuenow={end}
              aria-valuetext={endText}
              onKeyDown={makeSliderKeyHandler(applyEndMove)}
              onPointerUp={makeSliderTapHandler(applyEndMove)}
            >
              <span className="aui-run-window-slider-kind">‹ {text.endSlider} ›</span>
              <span className="aui-run-window-slider-val">{endText}</span>
            </div>
          </div>
        )}

        <div className="aui-run-window-footer">
          <span className="aui-run-window-summary">
            {pointInTime ? label : `${label} · ${formatMinutesSpan(durationMins)}`}
          </span>
          <span>{statusNote}</span>
        </div>
      </div>
    </article>
  );
}

export function RunWindowDemo({ variant, state }: { variant?: string; state?: string }) {
  const mode = variant ?? state ?? "default";
  const [winDefault, setWinDefault] = useState<[number, number]>([9 * 60, 10 * 60]);
  const [winNight, setWinNight] = useState<[number, number]>([23 * 60 + 45, 24 * 60 + 25]);
  const [winLive, setWinLive] = useState<[number, number]>([13 * 60 + 30, 14 * 60 + 45]);

  if (mode === "empty") {
    return (
      <div style={{ width: "100%", maxWidth: 480 }}>
        <RunWindow
          title="예약 실행 창 (잠금)"
          range={[8 * 60, 12 * 60]}
          start={9 * 60 + 30}
          end={10 * 60 + 15}
          label="수동 승인 전용"
          agent={{ id: "readonly-bot", name: "Audit Gate" }}
        />
      </div>
    );
  }

  if (mode === "long") {
    return (
      <div style={{ width: "100%", maxWidth: 560 }}>
        <RunWindow
          title="심야 자정 교차 Memento 그래프 통합 및 백업 유지보수 윈도우"
          range={[22 * 60, 26 * 60]}
          start={winNight[0]}
          end={winNight[1]}
          now={23 * 60 + 10}
          step={5}
          onChange={(s, e) => setWinNight([s, e])}
          agent={{ id: "memento-consolidator", name: "memento-consolidator-nightly-worker" }}
          label="야간 기억 통합 및 스냅샷 압축"
          onAction={() => {}}
        />
      </div>
    );
  }

  if (mode === "live" || mode === "interactive") {
    return (
      <div style={{ width: "100%", maxWidth: 480 }}>
        <RunWindow
          title="실시간 감사 루프 실행 중"
          range={[12 * 60 + 30, 16 * 60]}
          start={winLive[0]}
          end={winLive[1]}
          now={14 * 60 + 5}
          step={5}
          onChange={(s, e) => setWinLive([s, e])}
          agent={{ id: "adk-supervisor", name: "adk-cc" }}
          label="50분 감독 감사"
          onAction={() => {}}
        />
      </div>
    );
  }

  return (
    <div style={{ width: "100%", maxWidth: 480 }}>
      <RunWindow
        title="다음 예약 실행 창"
        range={[8 * 60 + 30, 11 * 60 + 30]}
        start={winDefault[0]}
        end={winDefault[1]}
        now={8 * 60 + 45}
        step={5}
        onChange={(s, e) => setWinDefault([s, e])}
        agent={{ id: "indexer", name: "Indexer" }}
        label="검색 색인 재구축"
        onAction={() => {}}
      />
    </div>
  );
}
