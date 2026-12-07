import { useEffect, useMemo, useState, type CSSProperties, type KeyboardEvent, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import { ArrowUpRight, Coins } from "lucide-react";

// Clean-room implementation from public MIT reference spec (token-budget-clean).
// No Pro source, bundle, or brand logo was consulted or included.

export interface BudgetRun {
  id: string;
  tokens: number;
  model?: string;
  label?: string;
}

export interface BudgetModel {
  id: string;
  name: string;
  color?: string;
}

export interface TokenBudgetLabels {
  title: string;
  actionLabel: string;
  avgSuffix: string;
  limitPrefix: string;
  withinLimit: string;
  unknownModel: string;
  empty: string;
  chartAria: string;
  overCount: (count: number) => string;
  moreModels: (count: number) => string;
  runDetail: (label: string, model: string, tokens: string, overBy?: string) => string;
}

export const tokenBudgetDefaultLabels: TokenBudgetLabels = {
  title: "Token Budget",
  actionLabel: "Open",
  avgSuffix: "avg / run",
  limitPrefix: "Limit",
  withinLimit: "All runs within limit",
  unknownModel: "Unassigned",
  empty: "집계된 실행 토큰 기록이 없습니다.",
  chartAria: "실행별 토큰 사용량 막대 차트",
  overCount: (count) => `${count} over limit`,
  moreModels: (count) => `+${count} more`,
  runDetail: (label, model, tokens, overBy) =>
    overBy ? `${label} · ${model} · ${tokens} (+${overBy} over limit)` : `${label} · ${model} · ${tokens}`,
};

export interface TokenBudgetProps {
  runs: BudgetRun[];
  limit?: number;
  models?: BudgetModel[];
  title?: string;
  icon?: ReactNode;
  actionLabel?: string;
  onAction?: () => void;
  formatTokens?: (n: number) => string;
  labels?: Partial<TokenBudgetLabels>;
  className?: string;
  style?: CSSProperties;
}

const MODEL_COLORS = [
  "var(--aui-token-budget-c0)",
  "var(--aui-token-budget-c1)",
  "var(--aui-token-budget-c2)",
  "var(--aui-token-budget-c3)",
  "var(--aui-token-budget-c4)",
];

export function formatTokenCount(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return "0";
  if (n >= 1_000_000) {
    const m = n / 1_000_000;
    return `${m >= 10 ? m.toFixed(1) : m.toFixed(2).replace(/\.?0+$/, "")}M`;
  }
  if (n >= 1_000) {
    const k = n / 1_000;
    return `${k >= 10 ? Math.round(k) : k.toFixed(1).replace(/\.0$/, "")}k`;
  }
  return Math.round(n).toLocaleString("en-US");
}

export function computeTokenBudgetScale(tokensList: number[], limit?: number): number {
  const valid = tokensList.filter((n) => Number.isFinite(n) && n >= 0).sort((a, b) => a - b);
  const validLimit = typeof limit === "number" && Number.isFinite(limit) && limit > 0 ? limit : 0;
  if (valid.length === 0) return Math.max(1, validLimit * 1.18);
  const p90Idx = Math.min(valid.length - 1, Math.floor((valid.length - 1) * 0.9));
  const p90 = valid[p90Idx];
  const anchor = Math.max(p90, validLimit, 1);
  return anchor * 1.18;
}

const STYLES = `
.aui-token-budget,
.aui-token-budget * {
  box-sizing: border-box;
}

.aui-token-budget {
  --aui-token-budget-surface: var(--aui-bg-2, #ffffff);
  --aui-token-budget-subtle: var(--aui-bg-1, #f4f7fb);
  --aui-token-budget-fg: var(--aui-fg, #141c2b);
  --aui-token-budget-dim: var(--aui-fg-dim, #3e4c63);
  --aui-token-budget-muted: var(--aui-fg-muted, #64748b);
  --aui-token-budget-faint: var(--aui-fg-faint, #94a3b8);
  --aui-token-budget-line: var(--aui-line, #e2e8f0);
  --aui-token-budget-focus: var(--aui-focus, var(--aui-accent, #6366f1));
  --aui-token-budget-icon: #16a34a;
  --aui-token-budget-pink: #ec4899;
  --aui-token-budget-unknown: #94a3b8;
  --aui-token-budget-c0: #22c55e;
  --aui-token-budget-c1: #06b6d4;
  --aui-token-budget-c2: #8b5cf6;
  --aui-token-budget-c3: #f59e0b;
  --aui-token-budget-c4: #3b82f6;
  container-type: inline-size;
  container-name: aui-token-budget;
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

:where(.dark, [data-theme="dark"]) .aui-token-budget {
  --aui-token-budget-surface: var(--aui-bg-2, #181f2c);
  --aui-token-budget-subtle: var(--aui-bg-1, #121722);
  --aui-token-budget-fg: var(--aui-fg, #f1f5f9);
  --aui-token-budget-dim: var(--aui-fg-dim, #cbd5e1);
  --aui-token-budget-muted: var(--aui-fg-muted, #94a3b8);
  --aui-token-budget-faint: var(--aui-fg-faint, #64748b);
  --aui-token-budget-line: var(--aui-line, #2b3548);
  --aui-token-budget-focus: var(--aui-focus, var(--aui-accent, #818cf8));
  --aui-token-budget-icon: #4ade80;
  --aui-token-budget-pink: #f472b6;
  --aui-token-budget-unknown: #64748b;
  --aui-token-budget-c0: #4ade80;
  --aui-token-budget-c1: #22d3ee;
  --aui-token-budget-c2: #a78bfa;
  --aui-token-budget-c3: #fbbf24;
  --aui-token-budget-c4: #60a5fa;
}

.aui-token-budget-frame {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 12px;
  width: 100%;
  height: 100%;
  min-width: 0;
  padding: 16px;
  border: 1px solid var(--aui-token-budget-line);
  border-radius: var(--aui-r-lg, 16px);
  background: var(--aui-token-budget-surface);
  color: var(--aui-token-budget-fg);
  box-shadow: var(--aui-shadow-sm, 0 8px 24px rgb(15 23 42 / 0.04));
}

.aui-token-budget-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-token-budget-heading {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 auto;
}

.aui-token-budget-mark {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 24px;
  height: 24px;
  border-radius: 7px;
  background: color-mix(in srgb, var(--aui-token-budget-icon) 14%, transparent);
  color: var(--aui-token-budget-icon);
}

.aui-token-budget-title {
  margin: 0;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 14px;
  line-height: 20px;
  font-weight: 600;
}

.aui-token-budget-action {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  flex: none;
  min-width: 44px;
  min-height: 44px;
  padding: 0 12px;
  border: 1px solid var(--aui-token-budget-line);
  border-radius: var(--aui-r-sm, 10px);
  background: var(--aui-token-budget-subtle);
  color: var(--aui-token-budget-dim);
  font: 500 12.5px/1 var(--aui-font-sans, system-ui, sans-serif);
  cursor: pointer;
}

.aui-token-budget-action:focus-visible,
.aui-token-budget-stage:focus-visible {
  outline: 2px solid var(--aui-token-budget-focus);
  outline-offset: 2px;
}

.aui-token-budget-summary {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px 10px;
  min-width: 0;
}

.aui-token-budget-avg-wrap {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 7px;
  min-width: 0;
}

.aui-token-budget-avg {
  font-size: 26px;
  line-height: 30px;
  font-weight: 650;
  letter-spacing: -0.02em;
}

.aui-token-budget-avg-label {
  color: var(--aui-token-budget-muted);
  font-size: 12.5px;
}

.aui-token-budget-badges {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.aui-token-budget-over-badge {
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--aui-token-budget-pink) 15%, transparent);
  color: var(--aui-token-budget-pink);
  font-size: 11.5px;
  font-weight: 600;
  white-space: nowrap;
}

.aui-token-budget-ok-badge {
  color: var(--aui-token-budget-muted);
  font-size: 12px;
}

.aui-token-budget-limit-pill {
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: 999px;
  border: 1px solid color-mix(in srgb, var(--aui-token-budget-pink) 38%, transparent);
  color: var(--aui-token-budget-pink);
  font-size: 11.5px;
  font-weight: 500;
  white-space: nowrap;
}

.aui-token-budget-stage {
  position: relative;
  display: flex;
  align-items: flex-end;
  width: 100%;
  min-width: 0;
  height: 116px;
  min-height: 96px;
  padding: 16px 8px 8px;
  border-radius: var(--aui-r-md, 12px);
  background: var(--aui-token-budget-subtle);
  cursor: pointer;
  user-select: none;
  overflow-x: auto;
  overflow-y: hidden;
}

.aui-token-budget-limit-line {
  position: absolute;
  left: 6px;
  right: 6px;
  border-top: 1.5px dashed var(--aui-token-budget-pink);
  pointer-events: none;
  z-index: 2;
  transition: bottom 240ms cubic-bezier(0.22, 1, 0.36, 1);
}

.aui-token-budget-limit-tag {
  position: absolute;
  left: 2px;
  bottom: 3px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--aui-token-budget-surface);
  color: var(--aui-token-budget-pink);
  font-size: 10.5px;
  line-height: 14px;
  font-weight: 600;
}

.aui-token-budget-bars {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(4px, 1fr);
  align-items: end;
  gap: 3px;
  width: 100%;
  height: 100%;
  min-width: 0;
}

.aui-token-budget-bar-slot {
  position: relative;
  display: flex;
  flex-direction: column;
  justify-content: flex-end;
  height: 100%;
  min-width: 0;
}

.aui-token-budget-bar {
  position: relative;
  display: flex;
  flex-direction: column;
  justify-content: flex-end;
  width: 100%;
  border-radius: 4px 4px 2px 2px;
  overflow: hidden;
  transform-origin: bottom center;
  animation: aui-token-budget-rise 300ms cubic-bezier(0.22, 1, 0.36, 1) backwards;
  transition: height 240ms cubic-bezier(0.22, 1, 0.36, 1), opacity 150ms ease;
}

.aui-token-budget-bar-slot[data-edge-fade="true"] .aui-token-budget-bar {
  opacity: 0.62;
}

.aui-token-budget-bar-slot[data-dim="true"] .aui-token-budget-bar {
  opacity: 0.24;
}

.aui-token-budget-bar-slot[data-selected="true"] .aui-token-budget-bar {
  opacity: 1;
  box-shadow: 0 0 0 1.5px var(--aui-token-budget-focus);
}

.aui-token-budget-over-seg {
  width: 100%;
  background: var(--aui-token-budget-pink);
  flex: none;
}

.aui-token-budget-base-seg {
  width: 100%;
  background: var(--aui-token-budget-bar-color);
  flex: 1 1 auto;
}

.aui-token-budget-clipped {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  height: 3px;
  background: repeating-linear-gradient(
    90deg,
    var(--aui-token-budget-surface) 0 3px,
    transparent 3px 6px
  );
}

.aui-token-budget-footer {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px 12px;
  min-width: 0;
}

.aui-token-budget-legend {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 10px;
  min-width: 0;
}

.aui-token-budget-legend-item {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11.5px;
  color: var(--aui-token-budget-muted);
  white-space: nowrap;
}

.aui-token-budget-swatch {
  width: 7px;
  height: 7px;
  border-radius: 2px;
  flex: none;
}

.aui-token-budget-readout {
  margin: 0;
  color: var(--aui-token-budget-muted);
  font-size: 12px;
  line-height: 18px;
}

.aui-token-budget-empty {
  display: flex;
  align-items: center;
  justify-content: center;
  min-height: 96px;
  padding: 16px;
  border-radius: var(--aui-r-md, 12px);
  background: var(--aui-token-budget-subtle);
  color: var(--aui-token-budget-muted);
  font-size: 12.5px;
  text-align: center;
}

@keyframes aui-token-budget-rise {
  from {
    transform: scaleY(0.12);
    opacity: 0;
  }
  to {
    transform: scaleY(1);
    opacity: 1;
  }
}

@container aui-token-budget (max-width: 420px) {
  .aui-token-budget-frame {
    padding: 13px;
    gap: 10px;
  }
  .aui-token-budget-limit-pill {
    display: none;
  }
  .aui-token-budget-bars {
    grid-auto-columns: minmax(3px, 1fr);
    gap: 2px;
  }
  .aui-token-budget-avg {
    font-size: 22px;
    line-height: 26px;
  }
}

@media (prefers-reduced-motion: reduce) {
  .aui-token-budget-bar,
  .aui-token-budget-limit-line {
    animation: none !important;
    transition: none !important;
  }
}
`;

export function TokenBudget({
  runs,
  limit,
  models = [],
  title: titleProp,
  icon,
  actionLabel: actionLabelProp,
  onAction,
  formatTokens = formatTokenCount,
  labels,
  className = "",
  style,
}: TokenBudgetProps) {
  const text: TokenBudgetLabels = { ...tokenBudgetDefaultLabels, ...labels };
  const title = titleProp ?? text.title;
  const actionLabel = actionLabelProp ?? text.actionLabel;

  const validRuns = useMemo(
    () => runs.filter((r) => typeof r.tokens === "number" && Number.isFinite(r.tokens) && r.tokens >= 0),
    [runs],
  );

  const [selectedIdx, setSelectedIdx] = useState<number | null>(null);

  useEffect(() => {
    if (selectedIdx !== null && selectedIdx >= validRuns.length) {
      setSelectedIdx(null);
    }
  }, [selectedIdx, validRuns.length]);

  const modelMap = useMemo(() => {
    const map = new Map<string, { name: string; color: string }>();
    models.forEach((model, idx) => {
      map.set(model.id, {
        name: model.name,
        color: model.color ?? MODEL_COLORS[idx % MODEL_COLORS.length],
      });
    });
    return map;
  }, [models]);

  const validLimit = typeof limit === "number" && Number.isFinite(limit) && limit > 0 ? limit : undefined;

  const stats = useMemo(() => {
    if (validRuns.length === 0) {
      return { avg: 0, overCount: 0, scaleMax: computeTokenBudgetScale([], validLimit) };
    }
    const sum = validRuns.reduce((acc, r) => acc + r.tokens, 0);
    const overCount = validLimit ? validRuns.filter((r) => r.tokens > validLimit).length : 0;
    const scaleMax = computeTokenBudgetScale(
      validRuns.map((r) => r.tokens),
      validLimit,
    );
    return { avg: sum / validRuns.length, overCount, scaleMax };
  }, [validLimit, validRuns]);

  const legendEntries = useMemo(() => {
    if (models.length <= 4) {
      return {
        shown: models.map((m, i) => ({
          id: m.id,
          name: m.name,
          color: m.color ?? MODEL_COLORS[i % MODEL_COLORS.length],
        })),
        extra: 0,
      };
    }
    return {
      shown: models.slice(0, 3).map((m, i) => ({
        id: m.id,
        name: m.name,
        color: m.color ?? MODEL_COLORS[i % MODEL_COLORS.length],
      })),
      extra: models.length - 3,
    };
  }, [models]);

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (validRuns.length === 0) return;
    if (event.key === "Escape") {
      if (selectedIdx !== null) {
        event.preventDefault();
        setSelectedIdx(null);
      }
      return;
    }
    const current = selectedIdx ?? validRuns.length - 1;
    if (event.key === "ArrowLeft") {
      event.preventDefault();
      setSelectedIdx(Math.max(0, current - 1));
    } else if (event.key === "ArrowRight") {
      event.preventDefault();
      setSelectedIdx(Math.min(validRuns.length - 1, current + 1));
    } else if (event.key === "Home") {
      event.preventDefault();
      setSelectedIdx(0);
    } else if (event.key === "End") {
      event.preventDefault();
      setSelectedIdx(validRuns.length - 1);
    }
  };

  const handlePointerUp = (event: ReactPointerEvent<HTMLDivElement>) => {
    const slot = (event.target as HTMLElement | null)?.closest<HTMLElement>("[data-run-index]");
    if (!slot) {
      setSelectedIdx(null);
      return;
    }
    const idx = Number(slot.dataset.runIndex);
    if (Number.isInteger(idx)) {
      setSelectedIdx((prev) => (prev === idx ? null : idx));
    }
  };

  const selectedRun = selectedIdx !== null ? validRuns[selectedIdx] : undefined;
  const selectedReadout = useMemo(() => {
    if (!selectedRun) return null;
    const label = selectedRun.label ?? `#${(selectedIdx ?? 0) + 1}`;
    const modelInfo = selectedRun.model ? modelMap.get(selectedRun.model) : undefined;
    const modelName = modelInfo?.name ?? selectedRun.model ?? text.unknownModel;
    const overBy =
      validLimit && selectedRun.tokens > validLimit
        ? formatTokens(selectedRun.tokens - validLimit)
        : undefined;
    return text.runDetail(label, modelName, formatTokens(selectedRun.tokens), overBy);
  }, [formatTokens, modelMap, selectedIdx, selectedRun, text, validLimit]);

  const limitPct = validLimit ? Math.min(96, Math.max(6, (validLimit / stats.scaleMax) * 100)) : undefined;

  return (
    <article className={`aui-token-budget ${className}`.trim()} style={style} aria-label={title}>
      <style>{STYLES}</style>
      <div className="aui-token-budget-frame">
        <header className="aui-token-budget-header">
          <div className="aui-token-budget-heading">
            <span className="aui-token-budget-mark" aria-hidden="true">
              {icon ?? <Coins size={14} strokeWidth={2.2} />}
            </span>
            <h3 className="aui-token-budget-title" title={title}>
              {title}
            </h3>
          </div>
          {onAction && (
            <button type="button" className="aui-token-budget-action" onClick={onAction}>
              <span>{actionLabel}</span>
              <ArrowUpRight size={14} aria-hidden="true" />
            </button>
          )}
        </header>

        <div className="aui-token-budget-summary">
          <div className="aui-token-budget-avg-wrap">
            <span className="aui-token-budget-avg">{formatTokens(stats.avg)}</span>
            <span className="aui-token-budget-avg-label">{text.avgSuffix}</span>
          </div>
          <div className="aui-token-budget-badges">
            {validLimit !== undefined && validRuns.length > 0 && (
              stats.overCount > 0 ? (
                <span className="aui-token-budget-over-badge">{text.overCount(stats.overCount)}</span>
              ) : (
                <span className="aui-token-budget-ok-badge">{text.withinLimit}</span>
              )
            )}
            {validLimit !== undefined && (
              <span className="aui-token-budget-limit-pill">
                {text.limitPrefix} {formatTokens(validLimit)}
              </span>
            )}
          </div>
        </div>

        {validRuns.length === 0 ? (
          <div className="aui-token-budget-empty" role="status">
            {text.empty}
          </div>
        ) : (
          <div
            className="aui-token-budget-stage"
            tabIndex={0}
            role="group"
            aria-label={selectedReadout ? `${text.chartAria} — ${selectedReadout}` : text.chartAria}
            onKeyDown={handleKeyDown}
            onPointerUp={handlePointerUp}
            onFocus={() => {
              if (selectedIdx === null && validRuns.length > 0) {
                setSelectedIdx(validRuns.length - 1);
              }
            }}
          >
            {limitPct !== undefined && validLimit !== undefined && (
              <div className="aui-token-budget-limit-line" style={{ bottom: `${limitPct}%` }} aria-hidden="true">
                <span className="aui-token-budget-limit-tag">{formatTokens(validLimit)}</span>
              </div>
            )}

            <div className="aui-token-budget-bars">
              {validRuns.map((run, idx) => {
                const modelInfo = run.model ? modelMap.get(run.model) : undefined;
                const barColor = modelInfo?.color ?? "var(--aui-token-budget-unknown)";
                const isClipped = run.tokens > stats.scaleMax;
                const drawnTokens = Math.min(run.tokens, stats.scaleMax);
                const heightPct = Math.max(4, (drawnTokens / stats.scaleMax) * 100);
                const overRatio =
                  validLimit && drawnTokens > validLimit
                    ? ((drawnTokens - validLimit) / drawnTokens) * 100
                    : 0;
                const edgeFade = validRuns.length >= 12 && idx < 2 && selectedIdx === null;
                return (
                  <span
                    key={run.id}
                    className="aui-token-budget-bar-slot"
                    data-run-index={idx}
                    data-selected={selectedIdx === idx ? "true" : undefined}
                    data-dim={selectedIdx !== null && selectedIdx !== idx ? "true" : undefined}
                    data-edge-fade={edgeFade ? "true" : undefined}
                    title={`${run.label ?? run.id}: ${formatTokens(run.tokens)}`}
                  >
                    <span
                      className="aui-token-budget-bar"
                      style={
                        {
                          height: `${heightPct}%`,
                          "--aui-token-budget-bar-color": barColor,
                        } as CSSProperties
                      }
                    >
                      {isClipped && <span className="aui-token-budget-clipped" aria-hidden="true" />}
                      {overRatio > 0 && (
                        <span className="aui-token-budget-over-seg" style={{ height: `${overRatio}%` }} />
                      )}
                      <span className="aui-token-budget-base-seg" />
                    </span>
                  </span>
                );
              })}
            </div>
          </div>
        )}

        <div className="aui-token-budget-footer">
          {legendEntries.shown.length > 0 && (
            <div className="aui-token-budget-legend">
              {legendEntries.shown.map((item) => (
                <span key={item.id} className="aui-token-budget-legend-item">
                  <span className="aui-token-budget-swatch" style={{ background: item.color }} aria-hidden="true" />
                  <span>{item.name}</span>
                </span>
              ))}
              {legendEntries.extra > 0 && (
                <span className="aui-token-budget-legend-item">{text.moreModels(legendEntries.extra)}</span>
              )}
            </div>
          )}
          <p className="aui-token-budget-readout" role="status" aria-live="polite">
            {validRuns.length === 0
              ? text.empty
              : selectedReadout ??
                (validLimit && stats.overCount > 0 ? text.overCount(stats.overCount) : text.withinLimit)}
          </p>
        </div>
      </div>
    </article>
  );
}

export function TokenBudgetDemo({ variant, state }: { variant?: string; state?: string }) {
  const mode = variant ?? state ?? "default";
  const [extraRuns, setExtraRuns] = useState<BudgetRun[]>([]);

  const models: BudgetModel[] =
    mode === "long"
      ? [
          { id: "opus", name: "Claude Opus 4.6 · 감독" },
          { id: "sonnet", name: "Claude Sonnet 4.6 · 구현" },
          { id: "codex", name: "Codex Worker · 패치" },
          { id: "gemini", name: "Gemini Pro · 검색" },
          { id: "antigravity", name: "Antigravity · 보조" },
          { id: "flash", name: "Flash Lite · 분류" },
        ]
      : [
          { id: "sonnet", name: "Sonnet 4.6" },
          { id: "codex", name: "Codex" },
          { id: "gemini", name: "Gemini Pro" },
        ];

  const baseRuns: BudgetRun[] =
    mode === "empty"
      ? []
      : Array.from({ length: mode === "long" ? 32 : 22 }, (_, i) => {
          const overMode = mode === "over-limit" || mode === "live";
          const modelIds = models.map((m) => m.id);
          const model = i === 4 && mode === "long" ? undefined : modelIds[i % modelIds.length];
          const outlier = i === 14 && overMode ? 880_000 : 0;
          const tokens =
            outlier ||
            115_000 +
              ((i * 37_000) % 145_000) +
              (overMode && i % 4 === 0 ? 92_000 : 0);
          return {
            id: `run-${101 + i}`,
            label: `Run #${101 + i}`,
            model,
            tokens,
          };
        });

  const allRuns = mode === "empty" ? [] : [...baseRuns, ...extraRuns];

  return (
    <div style={{ width: "100%", maxWidth: mode === "long" ? 560 : 480, display: "flex", flexDirection: "column", minWidth: 0, gap: 10 }}>
      <TokenBudget
        title={
          mode === "long"
            ? "멀티 프로바이더 레인 실행당 토큰 예산 및 이상치 감시"
            : mode === "over-limit" || mode === "live"
              ? "실행당 토큰 한도 초과 경보"
              : "실행당 토큰 예산"
        }
        runs={allRuns}
        limit={240_000}
        models={models}
        onAction={() => {}}
      />
      {(mode === "live" || mode === "over-limit") && (
        <div style={{ display: "flex", gap: 8 }}>
          <button
            type="button"
            onClick={() =>
              setExtraRuns((prev) => [
                ...prev,
                {
                  id: `run-live-${prev.length + 1}`,
                  label: `Live #${200 + prev.length + 1}`,
                  model: prev.length % 2 === 0 ? "sonnet" : "codex",
                  tokens: prev.length % 2 === 0 ? 278_000 : 186_000,
                },
              ])
            }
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
            새 실행 기록 추가
          </button>
        </div>
      )}
    </div>
  );
}
