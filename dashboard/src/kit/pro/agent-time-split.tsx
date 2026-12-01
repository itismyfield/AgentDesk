import { useMemo, useState, type CSSProperties, type ReactNode } from "react";
import { ArrowUpRight, Timer } from "lucide-react";

// Clean-room implementation from public MIT reference spec (agent-time-split-clean).
// No Pro source, bundle, or brand logo was consulted or included.

export interface TimeSlice {
  id: string;
  label: string;
  ms: number;
  color?: string;
}

export interface AgentTimeSplitLabels {
  title: string;
  actionLabel: string;
  liveBadge: string;
  empty: string;
  otherLabel: (count: number) => string;
}

export const agentTimeSplitDefaultLabels: AgentTimeSplitLabels = {
  title: "Agent Time Split",
  actionLabel: "Open",
  liveBadge: "Live",
  empty: "집계된 실행 시간이 없습니다.",
  otherLabel: (count) => `Other (${count})`,
};

export interface AgentTimeSplitProps {
  slices: TimeSlice[];
  live?: boolean;
  ticks?: number;
  title?: string;
  icon?: ReactNode;
  actionLabel?: string;
  onAction?: () => void;
  formatDuration?: (ms: number) => string;
  labels?: Partial<AgentTimeSplitLabels>;
  className?: string;
  style?: CSSProperties;
}

export interface NormalizedTimeSlice {
  id: string;
  label: string;
  ms: number;
  color: string;
  shareText: string;
  tickCount: number;
}

const SLICE_COLORS = [
  "var(--aui-agent-time-split-c0)",
  "var(--aui-agent-time-split-c1)",
  "var(--aui-agent-time-split-c2)",
  "var(--aui-agent-time-split-c3)",
  "var(--aui-agent-time-split-c4)",
];

const safeMs = (ms: unknown): number =>
  typeof ms === "number" && Number.isFinite(ms) && ms > 0 ? ms : 0;

export function formatAgentDuration(ms: number): string {
  const clean = safeMs(ms);
  if (clean <= 0) return "0m";
  const totalSeconds = Math.round(clean / 1000);
  if (totalSeconds < 60) return `${Math.max(1, totalSeconds)}s`;
  const totalMinutes = Math.floor(totalSeconds / 60);
  const totalHours = Math.floor(totalMinutes / 60);
  if (totalHours > 100) {
    const days = Math.floor(totalHours / 24);
    const remHours = totalHours % 24;
    return remHours > 0 ? `${days}d ${remHours}h` : `${days}d`;
  }
  if (totalHours >= 1) {
    const remMinutes = totalMinutes % 60;
    return remMinutes > 0 ? `${totalHours}h ${remMinutes}m` : `${totalHours}h`;
  }
  const remSeconds = totalSeconds % 60;
  return remSeconds > 0 && totalMinutes < 10 ? `${totalMinutes}m ${remSeconds}s` : `${totalMinutes}m`;
}

export function normalizeTimeSlices(
  rawSlices: TimeSlice[],
  rawTicks = 60,
  otherLabel: (count: number) => string = agentTimeSplitDefaultLabels.otherLabel,
): { totalMs: number; items: NormalizedTimeSlice[]; clampedTicks: number } {
  const clampedTicks = Math.max(12, Math.min(160, Math.round(Number.isFinite(rawTicks) ? rawTicks : 60)));
  const cleaned = rawSlices
    .map((slice, idx) => ({
      id: slice.id || `slice-${idx}`,
      label: slice.label,
      ms: safeMs(slice.ms),
      color: slice.color,
      order: idx,
    }))
    .filter((slice) => slice.ms > 0);

  if (cleaned.length === 0) {
    return { totalMs: 0, items: [], clampedTicks };
  }

  let grouped: Array<{ id: string; label: string; ms: number; color: string }>;
  if (cleaned.length > 4) {
    const bySize = [...cleaned].sort((a, b) => b.ms - a.ms || a.order - b.order);
    const topThreeIds = new Set(bySize.slice(0, 3).map((item) => item.id));
    const kept = cleaned
      .filter((item) => topThreeIds.has(item.id))
      .map((item, idx) => ({
        id: item.id,
        label: item.label,
        ms: item.ms,
        color: item.color ?? SLICE_COLORS[idx],
      }));
    const rest = cleaned.filter((item) => !topThreeIds.has(item.id));
    const restMs = rest.reduce((acc, item) => acc + item.ms, 0);
    grouped = [
      ...kept,
      {
        id: "__other__",
        label: otherLabel(rest.length),
        ms: restMs,
        color: SLICE_COLORS[4],
      },
    ];
  } else {
    grouped = cleaned.map((item, idx) => ({
      id: item.id,
      label: item.label,
      ms: item.ms,
      color: item.color ?? SLICE_COLORS[Math.min(idx, SLICE_COLORS.length - 1)],
    }));
  }

  const totalMs = grouped.reduce((acc, item) => acc + item.ms, 0);

  // Every positive slice gets at least 1 tick; remaining ticks distributed by largest remainder.
  const baseTicks = grouped.map(() => 1);
  let remainingTicks = Math.max(0, clampedTicks - grouped.length);
  const exactExtras = grouped.map((item) => (item.ms / totalMs) * remainingTicks);
  const floorExtras = exactExtras.map((v) => Math.floor(v));
  let leftover = remainingTicks - floorExtras.reduce((a, b) => a + b, 0);
  const orderByRemainder = exactExtras
    .map((v, idx) => ({ idx, rem: v - floorExtras[idx] }))
    .sort((a, b) => b.rem - a.rem || a.idx - b.idx);
  for (let i = 0; i < leftover; i += 1) {
    floorExtras[orderByRemainder[i % orderByRemainder.length].idx] += 1;
  }

  // Share percentages: tiny (<1%) reads "<1%", others sum cleanly via largest remainder.
  const exactPct = grouped.map((item) => (item.ms / totalMs) * 100);
  const isTiny = exactPct.map((pct) => pct > 0 && pct < 1);
  const nonTinyIndices = grouped.map((_, i) => i).filter((i) => !isTiny[i]);
  const pctValues = grouped.map(() => 0);

  if (nonTinyIndices.length > 0) {
    const targetSum = 100;
    const floors = nonTinyIndices.map((idx) => Math.floor(exactPct[idx]));
    let remPct = targetSum - floors.reduce((a, b) => a + b, 0);
    const remOrder = nonTinyIndices
      .map((origIdx, localIdx) => ({ origIdx, localIdx, rem: exactPct[origIdx] - floors[localIdx] }))
      .sort((a, b) => b.rem - a.rem || a.origIdx - b.origIdx);
    for (let i = 0; i < remPct; i += 1) {
      floors[remOrder[i % remOrder.length].localIdx] += 1;
    }
    nonTinyIndices.forEach((origIdx, localIdx) => {
      pctValues[origIdx] = floors[localIdx];
    });
  }

  const items: NormalizedTimeSlice[] = grouped.map((item, idx) => ({
    id: item.id,
    label: item.label,
    ms: item.ms,
    color: item.color,
    shareText: isTiny[idx] ? "<1%" : `${pctValues[idx]}%`,
    tickCount: baseTicks[idx] + floorExtras[idx],
  }));

  return { totalMs, items, clampedTicks };
}

const STYLES = `
.aui-agent-time-split,
.aui-agent-time-split * {
  box-sizing: border-box;
}

.aui-agent-time-split {
  --aui-agent-time-split-surface: var(--aui-bg-2, #ffffff);
  --aui-agent-time-split-subtle: var(--aui-bg-1, #f4f7fb);
  --aui-agent-time-split-fg: var(--aui-fg, #141c2b);
  --aui-agent-time-split-dim: var(--aui-fg-dim, #3e4c63);
  --aui-agent-time-split-muted: var(--aui-fg-muted, #64748b);
  --aui-agent-time-split-line: var(--aui-line, #e2e8f0);
  --aui-agent-time-split-focus: var(--aui-focus, var(--aui-accent, #6366f1));
  --aui-agent-time-split-icon: #8b5cf6;
  --aui-agent-time-split-c0: #3b82f6;
  --aui-agent-time-split-c1: #8b5cf6;
  --aui-agent-time-split-c2: #ec4899;
  --aui-agent-time-split-c3: #f59e0b;
  --aui-agent-time-split-c4: #94a3b8;
  container-type: inline-size;
  container-name: aui-agent-time-split;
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

:where(.dark, [data-theme="dark"]) .aui-agent-time-split {
  --aui-agent-time-split-surface: var(--aui-bg-2, #181f2c);
  --aui-agent-time-split-subtle: var(--aui-bg-1, #121722);
  --aui-agent-time-split-fg: var(--aui-fg, #f1f5f9);
  --aui-agent-time-split-dim: var(--aui-fg-dim, #cbd5e1);
  --aui-agent-time-split-muted: var(--aui-fg-muted, #94a3b8);
  --aui-agent-time-split-line: var(--aui-line, #2b3548);
  --aui-agent-time-split-focus: var(--aui-focus, var(--aui-accent, #818cf8));
  --aui-agent-time-split-icon: #a78bfa;
  --aui-agent-time-split-c0: #60a5fa;
  --aui-agent-time-split-c1: #a78bfa;
  --aui-agent-time-split-c2: #f472b6;
  --aui-agent-time-split-c3: #fbbf24;
  --aui-agent-time-split-c4: #64748b;
}

.aui-agent-time-split-frame {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 12px;
  width: 100%;
  height: 100%;
  min-width: 0;
  padding: 16px;
  border: 1px solid var(--aui-agent-time-split-line);
  border-radius: var(--aui-r-lg, 16px);
  background: var(--aui-agent-time-split-surface);
  color: var(--aui-agent-time-split-fg);
  box-shadow: var(--aui-shadow-sm, 0 8px 24px rgb(15 23 42 / 0.04));
}

.aui-agent-time-split-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-agent-time-split-heading {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 auto;
}

.aui-agent-time-split-mark {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 24px;
  height: 24px;
  border-radius: 7px;
  background: color-mix(in srgb, var(--aui-agent-time-split-icon) 14%, transparent);
  color: var(--aui-agent-time-split-icon);
}

.aui-agent-time-split-title {
  margin: 0;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 14px;
  line-height: 20px;
  font-weight: 600;
}

.aui-agent-time-split-action {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  flex: none;
  min-width: 44px;
  min-height: 44px;
  padding: 0 12px;
  border: 1px solid var(--aui-agent-time-split-line);
  border-radius: var(--aui-r-sm, 10px);
  background: var(--aui-agent-time-split-subtle);
  color: var(--aui-agent-time-split-dim);
  font: 500 12.5px/1 var(--aui-font-sans, system-ui, sans-serif);
  cursor: pointer;
}

.aui-agent-time-split-action:focus-visible,
.aui-agent-time-split-part:focus-visible {
  outline: 2px solid var(--aui-agent-time-split-focus);
  outline-offset: 2px;
}

.aui-agent-time-split-toprow {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px 12px;
  min-width: 0;
}

.aui-agent-time-split-total-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.aui-agent-time-split-total {
  font-size: 26px;
  line-height: 30px;
  font-weight: 650;
  letter-spacing: -0.02em;
}

.aui-agent-time-split-live {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 8px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--aui-agent-time-split-c0) 15%, transparent);
  color: var(--aui-agent-time-split-c0);
  font-size: 11.5px;
  font-weight: 600;
}

.aui-agent-time-split-live-dot {
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: currentColor;
  animation: aui-agent-time-split-shimmer 1.3s ease-in-out infinite;
}

.aui-agent-time-split-legend {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 10px;
  min-width: 0;
}

.aui-agent-time-split-legend[data-hidden="true"] {
  display: none;
}

.aui-agent-time-split-legend-item {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11.5px;
  color: var(--aui-agent-time-split-muted);
  transition: opacity 150ms ease;
}

.aui-agent-time-split-legend-item[data-dim="true"] {
  opacity: 0.32;
}

.aui-agent-time-split-dot {
  width: 7px;
  height: 7px;
  border-radius: 2px;
  flex: none;
}

.aui-agent-time-split-strip {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(1.5px, 1fr);
  gap: 2px;
  align-items: stretch;
  width: 100%;
  height: 26px;
  padding: 4px;
  border-radius: 10px;
  background: var(--aui-agent-time-split-subtle);
  overflow: hidden;
}

.aui-agent-time-split-tick {
  display: block;
  width: 100%;
  height: 100%;
  border-radius: 2px;
  background: var(--aui-agent-time-split-tick-color);
  transform-origin: bottom center;
  animation: aui-agent-time-split-grow 320ms cubic-bezier(0.22, 1, 0.36, 1) backwards;
  animation-delay: var(--aui-agent-time-split-delay, 0ms);
  transition: opacity 160ms ease, transform 160ms ease;
}

.aui-agent-time-split-tick[data-dim="true"] {
  opacity: 0.2;
}

.aui-agent-time-split-tick[data-shimmer="true"] {
  animation: aui-agent-time-split-shimmer 1.2s ease-in-out infinite;
}

.aui-agent-time-split-parts {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 6px;
  min-width: 0;
}

.aui-agent-time-split-part {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  min-width: 44px;
  min-height: 48px;
  padding: 8px 10px;
  border: 1px solid var(--aui-agent-time-split-line);
  border-radius: var(--aui-r-sm, 10px);
  background: var(--aui-agent-time-split-subtle);
  color: var(--aui-agent-time-split-fg);
  font: inherit;
  text-align: left;
  cursor: pointer;
  transition: opacity 160ms ease, border-color 160ms ease, background 160ms ease;
}

.aui-agent-time-split-part[data-dim="true"] {
  opacity: 0.42;
}

.aui-agent-time-split-part[data-active="true"] {
  border-color: var(--aui-agent-time-split-focus);
  background: color-mix(in srgb, var(--aui-agent-time-split-focus) 8%, var(--aui-agent-time-split-subtle));
}

.aui-agent-time-split-part-name {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  flex: 1 1 auto;
  font-size: 12.5px;
  line-height: 16px;
  color: var(--aui-agent-time-split-dim);
}

.aui-agent-time-split-part-label {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.aui-agent-time-split-part-metrics {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  flex: none;
  gap: 1px;
}

.aui-agent-time-split-part-time {
  font-size: 12.5px;
  line-height: 16px;
  font-weight: 600;
}

.aui-agent-time-split-part-share {
  font-size: 11px;
  line-height: 14px;
  color: var(--aui-agent-time-split-muted);
}

.aui-agent-time-split-empty {
  display: flex;
  align-items: center;
  justify-content: center;
  min-height: 92px;
  padding: 16px;
  border-radius: var(--aui-r-md, 12px);
  background: var(--aui-agent-time-split-subtle);
  color: var(--aui-agent-time-split-muted);
  font-size: 12.5px;
  text-align: center;
}

@keyframes aui-agent-time-split-grow {
  from {
    opacity: 0;
    transform: scaleY(0.2);
  }
  to {
    opacity: 1;
    transform: scaleY(1);
  }
}

@keyframes aui-agent-time-split-shimmer {
  0%, 100% {
    opacity: 1;
    filter: brightness(1);
  }
  50% {
    opacity: 0.45;
    filter: brightness(1.35);
  }
}

@container aui-agent-time-split (max-width: 420px) {
  .aui-agent-time-split-frame {
    padding: 13px;
    gap: 10px;
  }
  .aui-agent-time-split-legend {
    display: none;
  }
  .aui-agent-time-split-parts {
    grid-template-columns: minmax(0, 1fr);
  }
  .aui-agent-time-split-part-label {
    white-space: normal;
  }
  .aui-agent-time-split-total {
    font-size: 22px;
    line-height: 26px;
  }
}

@media (prefers-reduced-motion: reduce) {
  .aui-agent-time-split-tick,
  .aui-agent-time-split-live-dot,
  .aui-agent-time-split-part,
  .aui-agent-time-split-legend-item {
    animation: none !important;
    transition: none !important;
  }
}
`;

export function AgentTimeSplit({
  slices,
  live = false,
  ticks = 60,
  title: titleProp,
  icon,
  actionLabel: actionLabelProp,
  onAction,
  formatDuration = formatAgentDuration,
  labels,
  className = "",
  style,
}: AgentTimeSplitProps) {
  const text: AgentTimeSplitLabels = { ...agentTimeSplitDefaultLabels, ...labels };
  const title = titleProp ?? text.title;
  const actionLabel = actionLabelProp ?? text.actionLabel;

  const [focusedId, setFocusedId] = useState<string | null>(null);
  const [pinnedId, setPinnedId] = useState<string | null>(null);

  const normalized = useMemo(
    () => normalizeTimeSlices(slices, ticks, text.otherLabel),
    [slices, text.otherLabel, ticks],
  );

  const hasLongNames = useMemo(
    () => normalized.items.some((item) => item.label.length > 16),
    [normalized.items],
  );

  const activeId =
    (focusedId && normalized.items.some((i) => i.id === focusedId) ? focusedId : null) ??
    (pinnedId && normalized.items.some((i) => i.id === pinnedId) ? pinnedId : null);

  const tickCells = useMemo(() => {
    const out: Array<{ key: string; sliceId: string; color: string; shimmer: boolean; idx: number }> = [];
    normalized.items.forEach((item, sliceIdx) => {
      for (let i = 0; i < item.tickCount; i += 1) {
        const isLastOfFirst = live && sliceIdx === 0 && i === item.tickCount - 1;
        out.push({
          key: `${item.id}-${i}`,
          sliceId: item.id,
          color: item.color,
          shimmer: isLastOfFirst,
          idx: out.length,
        });
      }
    });
    return out;
  }, [live, normalized.items]);

  return (
    <article className={`aui-agent-time-split ${className}`.trim()} style={style} aria-label={title}>
      <style>{STYLES}</style>
      <div className="aui-agent-time-split-frame">
        <header className="aui-agent-time-split-header">
          <div className="aui-agent-time-split-heading">
            <span className="aui-agent-time-split-mark" aria-hidden="true">
              {icon ?? <Timer size={14} strokeWidth={2.2} />}
            </span>
            <h3 className="aui-agent-time-split-title" title={title}>
              {title}
            </h3>
          </div>
          {onAction && (
            <button type="button" className="aui-agent-time-split-action" onClick={onAction}>
              <span>{actionLabel}</span>
              <ArrowUpRight size={14} aria-hidden="true" />
            </button>
          )}
        </header>

        <div className="aui-agent-time-split-toprow">
          <div className="aui-agent-time-split-total-wrap">
            <span className="aui-agent-time-split-total">{formatDuration(normalized.totalMs)}</span>
            {live && normalized.items.length > 0 && (
              <span className="aui-agent-time-split-live">
                <span className="aui-agent-time-split-live-dot" aria-hidden="true" />
                <span>{text.liveBadge}</span>
              </span>
            )}
          </div>

          {normalized.items.length > 0 && (
            <div className="aui-agent-time-split-legend" data-hidden={hasLongNames ? "true" : undefined} aria-hidden="true">
              {normalized.items.map((item) => (
                <span
                  key={item.id}
                  className="aui-agent-time-split-legend-item"
                  data-dim={activeId && activeId !== item.id ? "true" : undefined}
                >
                  <span className="aui-agent-time-split-dot" style={{ background: item.color }} />
                  <span>{item.label}</span>
                </span>
              ))}
            </div>
          )}
        </div>

        {normalized.items.length === 0 ? (
          <div className="aui-agent-time-split-empty" role="status">
            {text.empty}
          </div>
        ) : (
          <>
            <div className="aui-agent-time-split-strip" aria-hidden="true">
              {tickCells.map((tick) => (
                <span
                  key={tick.key}
                  className="aui-agent-time-split-tick"
                  data-dim={activeId && activeId !== tick.sliceId ? "true" : undefined}
                  data-shimmer={tick.shimmer ? "true" : undefined}
                  style={
                    {
                      "--aui-agent-time-split-tick-color": tick.color,
                      "--aui-agent-time-split-delay": `${tick.idx * 5}ms`,
                    } as CSSProperties
                  }
                />
              ))}
            </div>

            <div className="aui-agent-time-split-parts">
              {normalized.items.map((item) => {
                const formatted = formatDuration(item.ms);
                const isActive = activeId === item.id;
                const isDim = Boolean(activeId && activeId !== item.id);
                return (
                  <button
                    key={item.id}
                    type="button"
                    className="aui-agent-time-split-part"
                    data-active={isActive ? "true" : undefined}
                    data-dim={isDim ? "true" : undefined}
                    aria-pressed={pinnedId === item.id}
                    aria-label={`${item.label}, ${formatted}, ${item.shareText}`}
                    title={`${item.label} · ${formatted} (${item.shareText})`}
                    onFocus={() => setFocusedId(item.id)}
                    onBlur={() => setFocusedId((cur) => (cur === item.id ? null : cur))}
                    onPointerEnter={() => setFocusedId(item.id)}
                    onPointerLeave={() => setFocusedId((cur) => (cur === item.id ? null : cur))}
                    onClick={() => setPinnedId((cur) => (cur === item.id ? null : item.id))}
                  >
                    <span className="aui-agent-time-split-part-name">
                      <span className="aui-agent-time-split-dot" style={{ background: item.color }} aria-hidden="true" />
                      <span className="aui-agent-time-split-part-label">{item.label}</span>
                    </span>
                    <span className="aui-agent-time-split-part-metrics">
                      <span className="aui-agent-time-split-part-time">{formatted}</span>
                      <span className="aui-agent-time-split-part-share">{item.shareText}</span>
                    </span>
                  </button>
                );
              })}
            </div>
          </>
        )}
      </div>
    </article>
  );
}

export function AgentTimeSplitDemo({ variant, state }: { variant?: string; state?: string }) {
  const mode = variant ?? state ?? "default";
  const [liveActive, setLiveActive] = useState(true);

  const slices: TimeSlice[] =
    mode === "empty"
      ? []
      : mode === "long"
        ? [
            { id: "work", label: "코드 추론 및 멀티파일 패치 작성 (Working)", ms: 108 * 3_600_000 },
            { id: "tool", label: "원격 빌드·테스트 도구 실행 (Tool calls)", ms: 46 * 3_600_000 },
            { id: "wait", label: "사용자 승인 및 PR 리뷰 대기 (Waiting on you)", ms: 28 * 3_600_000 },
            { id: "sync", label: "워크트리 동기화", ms: 4 * 3_600_000 },
            { id: "audit", label: "감사 원장 기록", ms: 40 * 60_000 },
            { id: "tiny", label: "콜드 부트 워밍업", ms: 25 * 60_000 },
          ]
        : [
            { id: "work", label: "Working", ms: 14 * 3_600_000 + 24 * 60_000 },
            { id: "tool", label: "Tool calls", ms: 6 * 3_600_000 + 18 * 60_000 },
            { id: "wait", label: "Waiting on you", ms: 3 * 3_600_000 + 12 * 60_000 },
            { id: "idle", label: "Idle", ms: 8 * 60_000 },
          ];

  return (
    <div style={{ width: "100%", maxWidth: mode === "long" ? 560 : 480, display: "flex", flexDirection: "column", minWidth: 0, gap: 10 }}>
      <AgentTimeSplit
        title={
          mode === "long"
            ? "장기 캠페인 시간 배분 · 100시간 초과 집계"
            : mode === "live"
              ? "실시간 작업 점유율 · adk-cc"
              : "이번 주 시간 배분"
        }
        live={mode === "live" ? liveActive : mode === "default"}
        slices={slices}
        onAction={() => {}}
      />
      {mode === "live" && (
        <div style={{ display: "flex", gap: 8 }}>
          <button
            type="button"
            onClick={() => setLiveActive((v) => !v)}
            style={{
              minWidth: 44,
              minHeight: 44,
              padding: "0 14px",
              borderRadius: 10,
              border: "1px solid var(--aui-line, #cbd5e1)",
              background: "var(--aui-bg-2, #fff)",
              color: "var(--aui-fg, #0f172a)",
              cursor: "pointer",
              fontWeight: 500,
            }}
          >
            {liveActive ? "실시간 작업 일시중지" : "실시간 작업 재개"}
          </button>
        </div>
      )}
    </div>
  );
}
