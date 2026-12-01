import { useEffect, useMemo, useState, type CSSProperties, type KeyboardEvent, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import { Activity, ArrowUpRight } from "lucide-react";

// Clean-room implementation from public MIT reference spec (latency-range-clean).
// No Pro source, bundle, or brand logo was consulted or included.

export interface LatencyPoint {
  label: string;
  p50: number;
  p95: number;
  runs?: number;
}

export interface NormalizedLatencyPoint {
  label: string;
  displayTime: string;
  p50: number;
  p95: number;
  runs?: number;
}

export interface LatencyRangeLabels {
  title: string;
  actionLabel: string;
  latestPrefix: string;
  targetPrefix: string;
  withinTarget: string;
  empty: string;
  chartAria: string;
  overTargetCount: (count: number) => string;
  pointDetail: (time: string, p50: string, p95: string, runs?: number, overTarget?: boolean) => string;
}

export const latencyRangeDefaultLabels: LatencyRangeLabels = {
  title: "Latency Range",
  actionLabel: "Open",
  latestPrefix: "Now p50–p95",
  targetPrefix: "Target",
  withinTarget: "Within p95 target",
  empty: "집계된 응답 지연 데이터가 없습니다.",
  chartAria: "시간대별 p50–p95 응답 지연 차트",
  overTargetCount: (count) => `${count}h above target`,
  pointDetail: (time, p50, p95, runs, overTarget) => {
    const runsPart = typeof runs === "number" && Number.isFinite(runs) ? ` · ${runs} runs` : "";
    const overPart = overTarget ? " · above target" : "";
    return `${time} · p50 ${p50} – p95 ${p95}${runsPart}${overPart}`;
  },
};

export interface LatencyRangeProps {
  points: LatencyPoint[];
  target?: number;
  title?: string;
  icon?: ReactNode;
  actionLabel?: string;
  onAction?: () => void;
  formatMs?: (ms: number) => string;
  labels?: Partial<LatencyRangeLabels>;
  className?: string;
  style?: CSSProperties;
}

export function formatLatencyMs(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "0ms";
  if (ms >= 60_000) {
    const m = Math.floor(ms / 60_000);
    const s = Math.round((ms % 60_000) / 1000);
    return s > 0 ? `${m}m ${s}s` : `${m}m`;
  }
  if (ms >= 1_000) {
    const sec = ms / 1_000;
    return `${sec >= 10 ? sec.toFixed(1).replace(/\.0$/, "") : sec.toFixed(2).replace(/\.?0+$/, "")}s`;
  }
  return `${Math.round(ms)}ms`;
}

export function formatHourLabel(raw: string): string {
  const trimmed = String(raw ?? "").trim();
  if (/^\d{1,2}$/.test(trimmed)) {
    const num = Number(trimmed);
    if (num >= 0 && num <= 23) {
      return `${String(num).padStart(2, "0")}:00`;
    }
  }
  return trimmed;
}

export function normalizeLatencyPoints(points: LatencyPoint[]): NormalizedLatencyPoint[] {
  const out: NormalizedLatencyPoint[] = [];
  for (const pt of points) {
    if (typeof pt.p50 !== "number" || !Number.isFinite(pt.p50) || pt.p50 < 0) continue;
    if (typeof pt.p95 !== "number" || !Number.isFinite(pt.p95) || pt.p95 < 0) continue;
    const low = Math.min(pt.p50, pt.p95);
    const high = Math.max(pt.p50, pt.p95);
    out.push({
      label: pt.label,
      displayTime: formatHourLabel(pt.label),
      p50: low,
      p95: high,
      runs: typeof pt.runs === "number" && Number.isFinite(pt.runs) && pt.runs >= 0 ? Math.round(pt.runs) : undefined,
    });
  }
  return out;
}

const STYLES = `
.aui-latency-range,
.aui-latency-range * {
  box-sizing: border-box;
}

.aui-latency-range {
  --aui-latency-range-surface: var(--aui-bg-2, #ffffff);
  --aui-latency-range-subtle: var(--aui-bg-1, #f4f7fb);
  --aui-latency-range-fg: var(--aui-fg, #141c2b);
  --aui-latency-range-dim: var(--aui-fg-dim, #3e4c63);
  --aui-latency-range-muted: var(--aui-fg-muted, #64748b);
  --aui-latency-range-faint: var(--aui-fg-faint, #94a3b8);
  --aui-latency-range-line: var(--aui-line, #e2e8f0);
  --aui-latency-range-focus: var(--aui-focus, var(--aui-accent, #6366f1));
  --aui-latency-range-pink: #ec4899;
  --aui-latency-range-orange: #f97316;
  --aui-latency-range-blue: #2563eb;
  --aui-latency-range-bar: #06b6d4;
  container-type: inline-size;
  container-name: aui-latency-range;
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

:where(.dark, [data-theme="dark"]) .aui-latency-range {
  --aui-latency-range-surface: var(--aui-bg-2, #181f2c);
  --aui-latency-range-subtle: var(--aui-bg-1, #121722);
  --aui-latency-range-fg: var(--aui-fg, #f1f5f9);
  --aui-latency-range-dim: var(--aui-fg-dim, #cbd5e1);
  --aui-latency-range-muted: var(--aui-fg-muted, #94a3b8);
  --aui-latency-range-faint: var(--aui-fg-faint, #64748b);
  --aui-latency-range-line: var(--aui-line, #2b3548);
  --aui-latency-range-focus: var(--aui-focus, var(--aui-accent, #818cf8));
  --aui-latency-range-pink: #f472b6;
  --aui-latency-range-orange: #fb923c;
  --aui-latency-range-blue: #60a5fa;
  --aui-latency-range-bar: #22d3ee;
}

.aui-latency-range-frame {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 12px;
  width: 100%;
  height: 100%;
  min-width: 0;
  padding: 16px;
  border: 1px solid var(--aui-latency-range-line);
  border-radius: var(--aui-r-lg, 16px);
  background: var(--aui-latency-range-surface);
  color: var(--aui-latency-range-fg);
  box-shadow: var(--aui-shadow-sm, 0 8px 24px rgb(15 23 42 / 0.04));
}

.aui-latency-range-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-latency-range-heading {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 auto;
}

.aui-latency-range-mark {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 24px;
  height: 24px;
  border-radius: 7px;
  background: color-mix(in srgb, var(--aui-latency-range-pink) 14%, transparent);
  color: var(--aui-latency-range-pink);
}

.aui-latency-range-title {
  margin: 0;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 14px;
  line-height: 20px;
  font-weight: 600;
}

.aui-latency-range-action {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  flex: none;
  min-width: 44px;
  min-height: 44px;
  padding: 0 12px;
  border: 1px solid var(--aui-latency-range-line);
  border-radius: var(--aui-r-sm, 10px);
  background: var(--aui-latency-range-subtle);
  color: var(--aui-latency-range-dim);
  font: 500 12.5px/1 var(--aui-font-sans, system-ui, sans-serif);
  cursor: pointer;
}

.aui-latency-range-action:focus-visible,
.aui-latency-range-stage:focus-visible {
  outline: 2px solid var(--aui-latency-range-focus);
  outline-offset: 2px;
}

.aui-latency-range-kpis {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px 10px;
  min-width: 0;
}

.aui-latency-range-latest {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 7px;
  min-width: 0;
}

.aui-latency-range-latest-val {
  color: var(--aui-latency-range-blue);
  font-size: 24px;
  line-height: 28px;
  font-weight: 650;
  letter-spacing: -0.02em;
}

.aui-latency-range-latest-sub {
  color: var(--aui-latency-range-muted);
  font-size: 12px;
}

.aui-latency-range-status-pill {
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11.5px;
  font-weight: 600;
  white-space: nowrap;
}

.aui-latency-range-status-pill[data-over="true"] {
  background: color-mix(in srgb, var(--aui-latency-range-pink) 15%, transparent);
  color: var(--aui-latency-range-pink);
}

.aui-latency-range-status-pill[data-over="false"] {
  background: color-mix(in srgb, var(--aui-latency-range-bar) 14%, transparent);
  color: var(--aui-latency-range-dim);
}

.aui-latency-range-stage {
  display: flex;
  flex-direction: column;
  gap: 6px;
  width: 100%;
  min-width: 0;
  min-height: 120px;
  padding: 12px 8px 8px;
  border-radius: var(--aui-r-md, 12px);
  background: var(--aui-latency-range-subtle);
  cursor: pointer;
  user-select: none;
  overflow-x: auto;
}

.aui-latency-range-plot {
  position: relative;
  width: 100%;
  height: 92px;
  min-width: 0;
}

.aui-latency-range-target-line {
  position: absolute;
  left: 0;
  right: 0;
  border-top: 1.5px dashed var(--aui-latency-range-pink);
  pointer-events: none;
  z-index: 2;
  transition: bottom 240ms cubic-bezier(0.22, 1, 0.36, 1);
}

.aui-latency-range-target-tag {
  position: absolute;
  right: 2px;
  bottom: 3px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--aui-latency-range-surface);
  color: var(--aui-latency-range-pink);
  font-size: 10.5px;
  line-height: 14px;
  font-weight: 600;
}

.aui-latency-range-cols {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(6px, 1fr);
  gap: 4px;
  width: 100%;
  height: 100%;
  min-width: 0;
}

.aui-latency-range-col {
  position: relative;
  height: 100%;
  min-width: 0;
}

.aui-latency-range-bar {
  position: absolute;
  left: 12%;
  right: 12%;
  display: flex;
  flex-direction: column;
  border-radius: 999px;
  overflow: hidden;
  transform-origin: center center;
  animation: aui-latency-range-expand 300ms cubic-bezier(0.22, 1, 0.36, 1) backwards;
  transition: bottom 240ms cubic-bezier(0.22, 1, 0.36, 1), height 240ms cubic-bezier(0.22, 1, 0.36, 1), opacity 150ms ease;
}

.aui-latency-range-col[data-edge-fade="true"] .aui-latency-range-bar {
  opacity: 0.58;
}

.aui-latency-range-col[data-dim="true"] .aui-latency-range-bar {
  opacity: 0.22;
}

.aui-latency-range-col[data-selected="true"] .aui-latency-range-bar {
  opacity: 1;
  box-shadow: 0 0 0 2px var(--aui-latency-range-focus);
}

.aui-latency-range-seg-over {
  width: 100%;
  background: linear-gradient(180deg, var(--aui-latency-range-orange), var(--aui-latency-range-pink));
  flex: none;
}

.aui-latency-range-seg-ok {
  width: 100%;
  background: var(--aui-latency-range-fill, var(--aui-latency-range-bar));
  flex: 1 1 auto;
}

.aui-latency-range-break {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  height: 3px;
  background: repeating-linear-gradient(
    90deg,
    var(--aui-latency-range-surface) 0 2px,
    transparent 2px 4px
  );
}

.aui-latency-range-axis {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(6px, 1fr);
  gap: 4px;
  min-width: 0;
}

.aui-latency-range-tick {
  font-size: 10.5px;
  line-height: 14px;
  color: var(--aui-latency-range-faint);
  text-align: center;
  white-space: nowrap;
}

.aui-latency-range-tick[data-active="true"] {
  color: var(--aui-latency-range-fg);
  font-weight: 600;
}

.aui-latency-range-readout {
  margin: 0;
  min-height: 18px;
  color: var(--aui-latency-range-muted);
  font-size: 12px;
  line-height: 18px;
}

.aui-latency-range-empty {
  display: flex;
  align-items: center;
  justify-content: center;
  min-height: 96px;
  padding: 16px;
  border-radius: var(--aui-r-md, 12px);
  background: var(--aui-latency-range-subtle);
  color: var(--aui-latency-range-muted);
  font-size: 12.5px;
  text-align: center;
}

@keyframes aui-latency-range-expand {
  from {
    opacity: 0;
    transform: scaleY(0.15);
  }
  to {
    opacity: 1;
    transform: scaleY(1);
  }
}

@container aui-latency-range (max-width: 400px) {
  .aui-latency-range-frame {
    padding: 13px;
    gap: 10px;
  }
  .aui-latency-range-cols,
  .aui-latency-range-axis {
    grid-auto-columns: minmax(4px, 1fr);
    gap: 2px;
  }
  .aui-latency-range-latest-val {
    font-size: 20px;
    line-height: 24px;
  }
}

@media (prefers-reduced-motion: reduce) {
  .aui-latency-range-bar,
  .aui-latency-range-target-line {
    animation: none !important;
    transition: none !important;
  }
}
`;

export function LatencyRange({
  points,
  target,
  title: titleProp,
  icon,
  actionLabel: actionLabelProp,
  onAction,
  formatMs = formatLatencyMs,
  labels,
  className = "",
  style,
}: LatencyRangeProps) {
  const text: LatencyRangeLabels = { ...latencyRangeDefaultLabels, ...labels };
  const title = titleProp ?? text.title;
  const actionLabel = actionLabelProp ?? text.actionLabel;

  const cleanPoints = useMemo(() => normalizeLatencyPoints(points), [points]);
  const [selectedIdx, setSelectedIdx] = useState<number | null>(null);

  useEffect(() => {
    if (selectedIdx !== null && selectedIdx >= cleanPoints.length) {
      setSelectedIdx(null);
    }
  }, [cleanPoints.length, selectedIdx]);

  const validTarget = typeof target === "number" && Number.isFinite(target) && target > 0 ? target : undefined;

  const stats = useMemo(() => {
    if (cleanPoints.length === 0) {
      return { scaleMax: Math.max(1, (validTarget ?? 1000) * 1.2), overCount: 0 };
    }
    const sortedHighs = cleanPoints.map((p) => p.p95).sort((a, b) => a - b);
    const p90 = sortedHighs[Math.min(sortedHighs.length - 1, Math.floor((sortedHighs.length - 1) * 0.9))];
    const scaleMax = Math.max(p90, validTarget ?? 0, 1) * 1.18;
    const overCount = validTarget ? cleanPoints.filter((p) => p.p95 > validTarget).length : 0;
    return { scaleMax, overCount };
  }, [cleanPoints, validTarget]);

  const labelStride = useMemo(() => {
    const maxLen = cleanPoints.reduce((acc, p) => Math.max(acc, p.label.length), 0);
    if (cleanPoints.length <= 8 && maxLen <= 4) return 2;
    if (cleanPoints.length <= 16 && maxLen <= 5) return 3;
    return Math.max(4, Math.ceil(cleanPoints.length / 5));
  }, [cleanPoints]);

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (cleanPoints.length === 0) return;
    if (event.key === "Escape") {
      if (selectedIdx !== null) {
        event.preventDefault();
        setSelectedIdx(null);
      }
      return;
    }
    const current = selectedIdx ?? cleanPoints.length - 1;
    if (event.key === "ArrowLeft") {
      event.preventDefault();
      setSelectedIdx(Math.max(0, current - 1));
    } else if (event.key === "ArrowRight") {
      event.preventDefault();
      setSelectedIdx(Math.min(cleanPoints.length - 1, current + 1));
    } else if (event.key === "Home") {
      event.preventDefault();
      setSelectedIdx(0);
    } else if (event.key === "End") {
      event.preventDefault();
      setSelectedIdx(cleanPoints.length - 1);
    }
  };

  const handlePointerUp = (event: ReactPointerEvent<HTMLDivElement>) => {
    const col = (event.target as HTMLElement | null)?.closest<HTMLElement>("[data-point-index]");
    if (!col) {
      setSelectedIdx(null);
      return;
    }
    const idx = Number(col.dataset.pointIndex);
    if (Number.isInteger(idx)) {
      setSelectedIdx((prev) => (prev === idx ? null : idx));
    }
  };

  const latest = cleanPoints[cleanPoints.length - 1];
  const activePoint = selectedIdx !== null ? cleanPoints[selectedIdx] : undefined;
  const activeReadout = activePoint
    ? text.pointDetail(
        activePoint.displayTime,
        formatMs(activePoint.p50),
        formatMs(activePoint.p95),
        activePoint.runs,
        Boolean(validTarget && activePoint.p95 > validTarget),
      )
    : latest
      ? text.pointDetail(
          latest.displayTime,
          formatMs(latest.p50),
          formatMs(latest.p95),
          latest.runs,
          Boolean(validTarget && latest.p95 > validTarget),
        )
      : text.empty;

  const targetPct = validTarget ? Math.min(96, Math.max(6, (validTarget / stats.scaleMax) * 100)) : undefined;

  return (
    <article className={`aui-latency-range ${className}`.trim()} style={style} aria-label={title}>
      <style>{STYLES}</style>
      <div className="aui-latency-range-frame">
        <header className="aui-latency-range-header">
          <div className="aui-latency-range-heading">
            <span className="aui-latency-range-mark" aria-hidden="true">
              {icon ?? <Activity size={14} strokeWidth={2.2} />}
            </span>
            <h3 className="aui-latency-range-title" title={title}>
              {title}
            </h3>
          </div>
          {onAction && (
            <button type="button" className="aui-latency-range-action" onClick={onAction}>
              <span>{actionLabel}</span>
              <ArrowUpRight size={14} aria-hidden="true" />
            </button>
          )}
        </header>

        <div className="aui-latency-range-kpis">
          <div className="aui-latency-range-latest">
            <span className="aui-latency-range-latest-val">
              {latest ? `${formatMs(latest.p50)}–${formatMs(latest.p95)}` : "—"}
            </span>
            <span className="aui-latency-range-latest-sub">{text.latestPrefix}</span>
          </div>
          {validTarget !== undefined && cleanPoints.length > 0 && (
            <span
              className="aui-latency-range-status-pill"
              data-over={stats.overCount > 0 ? "true" : "false"}
            >
              {stats.overCount > 0 ? text.overTargetCount(stats.overCount) : text.withinTarget}
            </span>
          )}
        </div>

        {cleanPoints.length === 0 ? (
          <div className="aui-latency-range-empty" role="status">
            {text.empty}
          </div>
        ) : (
          <div
            className="aui-latency-range-stage"
            tabIndex={0}
            role="group"
            aria-label={`${text.chartAria} — ${activeReadout}`}
            onKeyDown={handleKeyDown}
            onPointerUp={handlePointerUp}
            onFocus={() => {
              if (selectedIdx === null && cleanPoints.length > 0) {
                setSelectedIdx(cleanPoints.length - 1);
              }
            }}
          >
            <div className="aui-latency-range-plot">
              {targetPct !== undefined && validTarget !== undefined && (
                <div className="aui-latency-range-target-line" style={{ bottom: `${targetPct}%` }} aria-hidden="true">
                  <span className="aui-latency-range-target-tag">
                    {text.targetPrefix} {formatMs(validTarget)}
                  </span>
                </div>
              )}

              <div className="aui-latency-range-cols">
                {cleanPoints.map((pt, idx) => {
                  const isNow = idx === cleanPoints.length - 1;
                  const clipped = pt.p95 > stats.scaleMax;
                  const drawnLow = Math.min(pt.p50, stats.scaleMax * 0.94);
                  const drawnHigh = Math.min(pt.p95, stats.scaleMax);
                  const bottomPct = Math.max(0, (drawnLow / stats.scaleMax) * 100);
                  const rawHeightPct = ((drawnHigh - drawnLow) / stats.scaleMax) * 100;
                  const heightPct = Math.min(100 - bottomPct, Math.max(6, rawHeightPct));

                  let overPct = 0;
                  if (validTarget !== undefined && drawnHigh > validTarget) {
                    if (drawnLow >= validTarget) {
                      overPct = 100;
                    } else {
                      overPct = ((drawnHigh - validTarget) / Math.max(1, drawnHigh - drawnLow)) * 100;
                    }
                  }

                  const edgeFade = cleanPoints.length >= 12 && idx < 2 && selectedIdx === null;

                  return (
                    <span
                      key={pt.label}
                      className="aui-latency-range-col"
                      data-point-index={idx}
                      data-selected={selectedIdx === idx ? "true" : undefined}
                      data-dim={selectedIdx !== null && selectedIdx !== idx ? "true" : undefined}
                      data-edge-fade={edgeFade ? "true" : undefined}
                      title={text.pointDetail(
                        pt.displayTime,
                        formatMs(pt.p50),
                        formatMs(pt.p95),
                        pt.runs,
                        Boolean(validTarget && pt.p95 > validTarget),
                      )}
                    >
                      <span
                        className="aui-latency-range-bar"
                        style={
                          {
                            bottom: `${bottomPct}%`,
                            height: `${heightPct}%`,
                            "--aui-latency-range-fill": isNow
                              ? "var(--aui-latency-range-blue)"
                              : "var(--aui-latency-range-bar)",
                          } as CSSProperties
                        }
                      >
                        {clipped && <span className="aui-latency-range-break" aria-hidden="true" />}
                        {overPct > 0 && (
                          <span className="aui-latency-range-seg-over" style={{ height: `${overPct}%` }} />
                        )}
                        {overPct < 100 && <span className="aui-latency-range-seg-ok" />}
                      </span>
                    </span>
                  );
                })}
              </div>
            </div>

            <div className="aui-latency-range-axis" aria-hidden="true">
              {cleanPoints.map((pt, idx) => {
                const dist = cleanPoints.length - 1 - idx;
                const show = selectedIdx === idx || dist % labelStride === 0;
                return (
                  <span
                    key={pt.label}
                    className="aui-latency-range-tick"
                    data-active={selectedIdx === idx ? "true" : undefined}
                  >
                    {show ? pt.label : ""}
                  </span>
                );
              })}
            </div>
          </div>
        )}

        <p className="aui-latency-range-readout" role="status" aria-live="polite">
          {activeReadout}
        </p>
      </div>
    </article>
  );
}

export function LatencyRangeDemo({ variant, state }: { variant?: string; state?: string }) {
  const mode = variant ?? state ?? "default";
  const [tickCount, setTickCount] = useState(0);

  const count = mode === "long" ? 24 : 16;
  const points: LatencyPoint[] =
    mode === "empty"
      ? []
      : Array.from({ length: count + tickCount }, (_, idx) => {
          const hour = (8 + idx) % 24;
          const spike = (mode === "live" || mode === "over-limit") && idx % 5 === 3;
          const extremeOutlier = mode === "long" && idx === 11;
          const p50 = 620 + ((idx * 130) % 580) + (spike ? 420 : 0);
          const p95 = extremeOutlier ? 9_400 : p50 + 780 + ((idx * 190) % 720) + (spike ? 1_150 : 0);
          return {
            label: mode === "long" ? `${String(hour).padStart(2, "0")}시` : String(hour),
            p50,
            p95,
            runs: 18 + ((idx * 7) % 34),
          };
        });

  return (
    <div style={{ width: "100%", maxWidth: mode === "long" ? 560 : 480, display: "flex", flexDirection: "column", minWidth: 0, gap: 10 }}>
      <LatencyRange
        title={
          mode === "long"
            ? "24시간 응답 지연 범위 (p50–p95) 및 슬로우 테일 이상치"
            : mode === "live" || mode === "over-limit"
              ? "실시간 응답 지연 · SLA 감시"
              : "시간별 응답 지연 범위"
        }
        points={points}
        target={2_400}
        onAction={() => {}}
      />
      {(mode === "live" || mode === "over-limit") && (
        <div style={{ display: "flex", gap: 8 }}>
          <button
            type="button"
            onClick={() => setTickCount((n) => n + 1)}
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
            다음 시간대 샘플 추가
          </button>
        </div>
      )}
    </div>
  );
}
