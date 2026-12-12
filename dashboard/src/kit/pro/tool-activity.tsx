import { useEffect, useMemo, useState, type CSSProperties, type KeyboardEvent, type PointerEvent as ReactPointerEvent, type ReactNode } from "react";
import { ArrowUpRight, Zap } from "lucide-react";

// Clean-room implementation from public MIT reference spec (tool-activity-clean).
// No Pro source, bundle, or brand logo was consulted or included.

export interface ActivityTool {
  id: string;
  name: string;
  color?: string;
}

export interface ActivityDay {
  label: string;
  counts: Record<string, number>;
}

export interface ToolActivityLabels {
  title: string;
  unit: string;
  actionLabel: string;
  todayPrefix: string;
  empty: string;
  matrixAria: string;
  summary: (days: number, tools: number) => string;
  cellDetail: (tool: string, day: string, count: number, unit: string) => string;
}

export const toolActivityDefaultLabels: ToolActivityLabels = {
  title: "Tool Activity",
  unit: "calls",
  actionLabel: "Open",
  todayPrefix: "today",
  empty: "기록된 도구 호출이 없습니다.",
  matrixAria: "일별 도구 호출 매트릭스",
  summary: (days, tools) => `${days}d · ${tools} tools`,
  cellDetail: (tool, day, count, unit) => `${tool} · ${day}: ${count.toLocaleString("en-US")} ${unit}`,
};

export interface ToolActivityProps {
  tools: ActivityTool[];
  days: ActivityDay[];
  unit?: string;
  title?: string;
  icon?: ReactNode;
  actionLabel?: string;
  onAction?: () => void;
  labels?: Partial<ToolActivityLabels>;
  className?: string;
  style?: CSSProperties;
}

const COLOR_VARS = [
  "var(--aui-tool-activity-c0)",
  "var(--aui-tool-activity-c1)",
  "var(--aui-tool-activity-c2)",
  "var(--aui-tool-activity-c3)",
  "var(--aui-tool-activity-c4)",
  "var(--aui-tool-activity-c5)",
  "var(--aui-tool-activity-c6)",
  "var(--aui-tool-activity-c7)",
];

const safeCount = (value: unknown): number =>
  typeof value === "number" && Number.isFinite(value) && value > 0 ? Math.round(value) : 0;

export function formatToolActivityCount(value: number): string {
  const n = safeCount(value);
  if (n >= 1_000_000) {
    const m = n / 1_000_000;
    return `${m >= 10 ? m.toFixed(1) : m.toFixed(2).replace(/\.?0+$/, "")}M`;
  }
  if (n >= 10_000) {
    return `${Math.round(n / 1_000)}k`;
  }
  if (n >= 1_000) {
    return `${(n / 1_000).toFixed(1).replace(/\.0$/, "")}k`;
  }
  return n.toLocaleString("en-US");
}

const STYLES = `
.aui-tool-activity,
.aui-tool-activity * {
  box-sizing: border-box;
}

.aui-tool-activity {
  --aui-tool-activity-surface: var(--aui-bg-2, #ffffff);
  --aui-tool-activity-subtle: var(--aui-bg-1, #f4f7fb);
  --aui-tool-activity-fg: var(--aui-fg, #141c2b);
  --aui-tool-activity-dim: var(--aui-fg-dim, #3e4c63);
  --aui-tool-activity-muted: var(--aui-fg-muted, #64748b);
  --aui-tool-activity-faint: var(--aui-fg-faint, #94a3b8);
  --aui-tool-activity-line: var(--aui-line, #e2e8f0);
  --aui-tool-activity-line-soft: var(--aui-line-soft, #eef2f7);
  --aui-tool-activity-focus: var(--aui-focus, var(--aui-accent, #6366f1));
  --aui-tool-activity-icon: #f97316;
  --aui-tool-activity-off: rgb(148 163 184 / 0.22);
  --aui-tool-activity-c0: #3b82f6;
  --aui-tool-activity-c1: #ec4899;
  --aui-tool-activity-c2: #8b5cf6;
  --aui-tool-activity-c3: #06b6d4;
  --aui-tool-activity-c4: #f97316;
  --aui-tool-activity-c5: #22c55e;
  --aui-tool-activity-c6: #14b8a6;
  --aui-tool-activity-c7: #f59e0b;
  container-type: inline-size;
  container-name: aui-tool-activity;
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

:where(.dark, [data-theme="dark"]) .aui-tool-activity {
  --aui-tool-activity-surface: var(--aui-bg-2, #181f2c);
  --aui-tool-activity-subtle: var(--aui-bg-1, #121722);
  --aui-tool-activity-fg: var(--aui-fg, #f1f5f9);
  --aui-tool-activity-dim: var(--aui-fg-dim, #cbd5e1);
  --aui-tool-activity-muted: var(--aui-fg-muted, #94a3b8);
  --aui-tool-activity-faint: var(--aui-fg-faint, #64748b);
  --aui-tool-activity-line: var(--aui-line, #2b3548);
  --aui-tool-activity-line-soft: var(--aui-line-soft, #212a3a);
  --aui-tool-activity-focus: var(--aui-focus, var(--aui-accent, #818cf8));
  --aui-tool-activity-icon: #fb923c;
  --aui-tool-activity-off: rgb(148 163 184 / 0.18);
  --aui-tool-activity-c0: #60a5fa;
  --aui-tool-activity-c1: #f472b6;
  --aui-tool-activity-c2: #a78bfa;
  --aui-tool-activity-c3: #22d3ee;
  --aui-tool-activity-c4: #fb923c;
  --aui-tool-activity-c5: #4ade80;
  --aui-tool-activity-c6: #2dd4bf;
  --aui-tool-activity-c7: #fbbf24;
}

.aui-tool-activity-frame {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 12px;
  width: 100%;
  height: 100%;
  min-width: 0;
  padding: 16px;
  border: 1px solid var(--aui-tool-activity-line);
  border-radius: var(--aui-r-lg, 16px);
  background: var(--aui-tool-activity-surface);
  color: var(--aui-tool-activity-fg);
  box-shadow: var(--aui-shadow-sm, 0 8px 24px rgb(15 23 42 / 0.04));
}

.aui-tool-activity-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-tool-activity-heading {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 auto;
}

.aui-tool-activity-mark {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 24px;
  height: 24px;
  border-radius: 7px;
  background: color-mix(in srgb, var(--aui-tool-activity-icon) 14%, transparent);
  color: var(--aui-tool-activity-icon);
}

.aui-tool-activity-title {
  margin: 0;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 14px;
  line-height: 20px;
  font-weight: 600;
}

.aui-tool-activity-action {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  flex: none;
  min-width: 44px;
  min-height: 44px;
  padding: 0 12px;
  border: 1px solid var(--aui-tool-activity-line);
  border-radius: var(--aui-r-sm, 10px);
  background: var(--aui-tool-activity-subtle);
  color: var(--aui-tool-activity-dim);
  font: 500 12.5px/1 var(--aui-font-sans, system-ui, sans-serif);
  cursor: pointer;
  transition: background 150ms ease, color 150ms ease, border-color 150ms ease;
}

.aui-tool-activity-action:hover {
  color: var(--aui-tool-activity-fg);
  border-color: var(--aui-tool-activity-muted);
}

.aui-tool-activity-action:focus-visible,
.aui-tool-activity-stage:focus-visible {
  outline: 2px solid var(--aui-tool-activity-focus);
  outline-offset: 2px;
}

.aui-tool-activity-kpis {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px 12px;
  min-width: 0;
}

.aui-tool-activity-kpi-main {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
}

.aui-tool-activity-total {
  font-size: 26px;
  line-height: 30px;
  font-weight: 650;
  letter-spacing: -0.02em;
}

.aui-tool-activity-unit {
  color: var(--aui-tool-activity-muted);
  font-size: 12.5px;
  font-weight: 500;
}

.aui-tool-activity-today {
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--aui-tool-activity-icon) 14%, transparent);
  color: var(--aui-tool-activity-icon);
  font-size: 12px;
  line-height: 18px;
  font-weight: 600;
  white-space: nowrap;
}

.aui-tool-activity-meta {
  color: var(--aui-tool-activity-muted);
  font-size: 12px;
  line-height: 18px;
}

.aui-tool-activity-scroll {
  width: 100%;
  max-width: 100%;
  min-width: 0;
  overflow-x: auto;
  padding-bottom: 2px;
}

.aui-tool-activity-stage {
  display: flex;
  flex-direction: column;
  gap: 6px;
  width: 100%;
  min-width: max-content;
  min-height: 92px;
  padding: 8px 6px;
  border-radius: var(--aui-r-md, 12px);
  background: var(--aui-tool-activity-subtle);
  cursor: pointer;
  user-select: none;
  touch-action: pan-x pan-y;
}

.aui-tool-activity-row,
.aui-tool-activity-axis {
  display: grid;
  grid-template-columns: minmax(84px, 118px) minmax(0, 1fr);
  align-items: center;
  gap: 10px;
  min-width: 0;
}

.aui-tool-activity-tool {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  font-size: 12px;
  line-height: 16px;
  color: var(--aui-tool-activity-dim);
  transition: opacity 160ms ease, color 160ms ease;
}

.aui-tool-activity-tool[data-dim="true"] {
  opacity: 0.38;
}

.aui-tool-activity-tool[data-active="true"] {
  color: var(--aui-tool-activity-fg);
  font-weight: 600;
}

.aui-tool-activity-swatch {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  flex: none;
}

.aui-tool-activity-tool-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.aui-tool-activity-dots,
.aui-tool-activity-day-labels {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(11px, 1fr);
  align-items: center;
  justify-items: center;
  gap: 4px;
  min-width: 0;
}

.aui-tool-activity-cell {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 14px;
  height: 14px;
  border-radius: 999px;
}

.aui-tool-activity-dot {
  width: 9px;
  height: 9px;
  border-radius: 999px;
  background: var(--aui-tool-activity-dot-bg, var(--aui-tool-activity-off));
  opacity: var(--aui-tool-activity-dot-alpha, 1);
  transform: scale(var(--aui-tool-activity-dot-scale, 1));
  animation: aui-tool-activity-wave 320ms cubic-bezier(0.22, 1, 0.36, 1) backwards;
  animation-delay: var(--aui-tool-activity-delay, 0ms);
  transition: opacity 150ms ease, transform 150ms ease, box-shadow 150ms ease;
}

.aui-tool-activity-cell[data-edge-fade="true"] .aui-tool-activity-dot {
  opacity: calc(var(--aui-tool-activity-dot-alpha, 1) * 0.62);
}

.aui-tool-activity-cell[data-dim="true"] .aui-tool-activity-dot {
  opacity: 0.16;
}

.aui-tool-activity-cell[data-selected="true"] .aui-tool-activity-dot {
  transform: scale(1.32);
  box-shadow: 0 0 0 2px var(--aui-tool-activity-surface), 0 0 0 3.5px var(--aui-tool-activity-focus);
  opacity: 1;
}

.aui-tool-activity-day {
  font-size: 10.5px;
  line-height: 14px;
  color: var(--aui-tool-activity-faint);
  white-space: nowrap;
  transition: color 150ms ease, opacity 150ms ease;
}

.aui-tool-activity-day[data-active="true"] {
  color: var(--aui-tool-activity-fg);
  font-weight: 600;
}

.aui-tool-activity-readout {
  margin: 0;
  min-height: 18px;
  color: var(--aui-tool-activity-muted);
  font-size: 12px;
  line-height: 18px;
}

.aui-tool-activity-empty {
  display: flex;
  align-items: center;
  justify-content: center;
  min-height: 92px;
  padding: 16px;
  border-radius: var(--aui-r-md, 12px);
  background: var(--aui-tool-activity-subtle);
  color: var(--aui-tool-activity-muted);
  font-size: 12.5px;
  text-align: center;
}

@keyframes aui-tool-activity-wave {
  from {
    opacity: 0;
    transform: scale(0.45);
  }
  to {
    opacity: var(--aui-tool-activity-dot-alpha, 1);
    transform: scale(var(--aui-tool-activity-dot-scale, 1));
  }
}

@container aui-tool-activity (max-width: 400px) {
  .aui-tool-activity-frame {
    padding: 13px;
    gap: 10px;
  }
  .aui-tool-activity-row,
  .aui-tool-activity-axis {
    grid-template-columns: minmax(68px, 88px) minmax(0, 1fr);
    gap: 6px;
  }
  .aui-tool-activity-dots,
  .aui-tool-activity-day-labels {
    grid-auto-columns: minmax(9px, 1fr);
    gap: 3px;
  }
  .aui-tool-activity-cell {
    width: 11px;
    height: 12px;
  }
  .aui-tool-activity-dot {
    width: 7.5px;
    height: 7.5px;
  }
  .aui-tool-activity-total {
    font-size: 22px;
    line-height: 26px;
  }
}

@media (prefers-reduced-motion: reduce) {
  .aui-tool-activity-dot,
  .aui-tool-activity-tool,
  .aui-tool-activity-day,
  .aui-tool-activity-action {
    animation: none !important;
    transition: none !important;
  }
}
`;

export function ToolActivity({
  tools,
  days,
  unit: unitProp,
  title: titleProp,
  icon,
  actionLabel: actionLabelProp,
  onAction,
  labels,
  className = "",
  style,
}: ToolActivityProps) {
  const text: ToolActivityLabels = { ...toolActivityDefaultLabels, ...labels };
  const title = titleProp ?? text.title;
  const unit = unitProp ?? text.unit;
  const actionLabel = actionLabelProp ?? text.actionLabel;

  const [selected, setSelected] = useState<{ toolIdx: number; dayIdx: number } | null>(null);

  const hasData = tools.length > 0 && days.length > 0;

  useEffect(() => {
    if (!selected) return;
    if (selected.toolIdx >= tools.length || selected.dayIdx >= days.length) {
      setSelected(null);
    }
  }, [days.length, selected, tools.length]);

  const stats = useMemo(() => {
    let total = 0;
    let today = 0;
    const maxByTool = tools.map((tool) => {
      let max = 0;
      days.forEach((day, idx) => {
        const count = safeCount(day.counts?.[tool.id]);
        total += count;
        if (idx === days.length - 1) today += count;
        if (count > max) max = count;
      });
      return max;
    });
    return { total, today, maxByTool };
  }, [days, tools]);

  const maxLabelLen = useMemo(
    () => days.reduce((acc, d) => Math.max(acc, String(d.label ?? "").length), 0),
    [days],
  );
  const labelStride = useMemo(() => {
    if (days.length <= 7 && maxLabelLen <= 3) return 1;
    if (days.length <= 16 && maxLabelLen <= 4) return 2;
    if (days.length <= 24) return 3;
    return Math.max(4, Math.ceil(days.length / 6));
  }, [days.length, maxLabelLen]);

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!hasData) return;
    if (event.key === "Escape") {
      if (selected) {
        event.preventDefault();
        setSelected(null);
      }
      return;
    }
    const current = selected ?? { toolIdx: 0, dayIdx: days.length - 1 };
    if (event.key === "ArrowLeft") {
      event.preventDefault();
      setSelected({ toolIdx: current.toolIdx, dayIdx: Math.max(0, current.dayIdx - 1) });
    } else if (event.key === "ArrowRight") {
      event.preventDefault();
      setSelected({ toolIdx: current.toolIdx, dayIdx: Math.min(days.length - 1, current.dayIdx + 1) });
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setSelected({ toolIdx: Math.max(0, current.toolIdx - 1), dayIdx: current.dayIdx });
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      setSelected({ toolIdx: Math.min(tools.length - 1, current.toolIdx + 1), dayIdx: current.dayIdx });
    } else if (event.key === "Home") {
      event.preventDefault();
      setSelected({ toolIdx: current.toolIdx, dayIdx: 0 });
    } else if (event.key === "End") {
      event.preventDefault();
      setSelected({ toolIdx: current.toolIdx, dayIdx: days.length - 1 });
    }
  };

  const handleStageClick = (event: ReactPointerEvent<HTMLDivElement>) => {
    const target = (event.target as HTMLElement | null)?.closest<HTMLElement>("[data-cell]");
    if (!target) {
      setSelected(null);
      return;
    }
    const tIdx = Number(target.dataset.toolIndex);
    const dIdx = Number(target.dataset.dayIndex);
    if (Number.isInteger(tIdx) && Number.isInteger(dIdx)) {
      setSelected((prev) =>
        prev && prev.toolIdx === tIdx && prev.dayIdx === dIdx ? null : { toolIdx: tIdx, dayIdx: dIdx },
      );
    }
  };

  const activeSelection =
    selected && tools[selected.toolIdx] && days[selected.dayIdx]
      ? {
          tool: tools[selected.toolIdx],
          day: days[selected.dayIdx],
          count: safeCount(days[selected.dayIdx].counts?.[tools[selected.toolIdx].id]),
        }
      : null;

  const readoutText = activeSelection
    ? text.cellDetail(activeSelection.tool.name, activeSelection.day.label, activeSelection.count, unit)
    : text.summary(days.length, tools.length);

  return (
    <article className={`aui-tool-activity ${className}`.trim()} style={style} aria-label={title}>
      <style>{STYLES}</style>
      <div className="aui-tool-activity-frame">
        <header className="aui-tool-activity-header">
          <div className="aui-tool-activity-heading">
            <span className="aui-tool-activity-mark" aria-hidden="true">
              {icon ?? <Zap size={14} strokeWidth={2.2} />}
            </span>
            <h3 className="aui-tool-activity-title" title={title}>
              {title}
            </h3>
          </div>
          {onAction && (
            <button type="button" className="aui-tool-activity-action" onClick={onAction}>
              <span>{actionLabel}</span>
              <ArrowUpRight size={14} aria-hidden="true" />
            </button>
          )}
        </header>

        <div className="aui-tool-activity-kpis">
          <div className="aui-tool-activity-kpi-main">
            <span className="aui-tool-activity-total">{formatToolActivityCount(stats.total)}</span>
            <span className="aui-tool-activity-unit">{unit}</span>
            {hasData && (
              <span className="aui-tool-activity-today">
                +{formatToolActivityCount(stats.today)} {text.todayPrefix}
              </span>
            )}
          </div>
          <span className="aui-tool-activity-meta">{text.summary(days.length, tools.length)}</span>
        </div>

        {!hasData ? (
          <div className="aui-tool-activity-empty" role="status">
            {text.empty}
          </div>
        ) : (
          <div className="aui-tool-activity-scroll">
            <div
              className="aui-tool-activity-stage"
              tabIndex={0}
              role="group"
              aria-label={activeSelection ? `${text.matrixAria} — ${readoutText}` : text.matrixAria}
              onKeyDown={handleKeyDown}
              onPointerUp={handleStageClick}
              onFocus={() => {
                if (!selected && hasData) {
                  setSelected({ toolIdx: 0, dayIdx: days.length - 1 });
                }
              }}
            >
              {tools.map((tool, toolIdx) => {
                const color = tool.color ?? COLOR_VARS[toolIdx % COLOR_VARS.length];
                const rowMax = stats.maxByTool[toolIdx] || 0;
                const rowDim = Boolean(selected && selected.toolIdx !== toolIdx);
                const rowActive = Boolean(selected && selected.toolIdx === toolIdx);
                return (
                  <div className="aui-tool-activity-row" key={tool.id}>
                    <div
                      className="aui-tool-activity-tool"
                      data-dim={rowDim ? "true" : undefined}
                      data-active={rowActive ? "true" : undefined}
                      title={tool.name}
                    >
                      <span className="aui-tool-activity-swatch" style={{ background: color }} aria-hidden="true" />
                      <span className="aui-tool-activity-tool-name">{tool.name}</span>
                    </div>
                    <div className="aui-tool-activity-dots">
                      {days.map((day, dayIdx) => {
                        const count = safeCount(day.counts?.[tool.id]);
                        const ratio = count > 0 && rowMax > 0 ? count / rowMax : 0;
                        const alpha = count === 0 ? 1 : 0.34 + ratio * 0.66;
                        const scale = count === 0 ? 0.84 : 0.88 + ratio * 0.24;
                        const isSelected = Boolean(
                          selected && selected.toolIdx === toolIdx && selected.dayIdx === dayIdx,
                        );
                        const isDim = Boolean(
                          selected && selected.toolIdx !== toolIdx && selected.dayIdx !== dayIdx,
                        );
                        const edgeFade = days.length >= 10 && dayIdx < 2 && !selected;
                        return (
                          <span
                            key={day.label}
                            className="aui-tool-activity-cell"
                            data-cell="true"
                            data-tool-index={toolIdx}
                            data-day-index={dayIdx}
                            data-selected={isSelected ? "true" : undefined}
                            data-dim={isDim ? "true" : undefined}
                            data-edge-fade={edgeFade ? "true" : undefined}
                            title={text.cellDetail(tool.name, day.label, count, unit)}
                          >
                            <span
                              className="aui-tool-activity-dot"
                              style={
                                {
                                  "--aui-tool-activity-dot-bg":
                                    count > 0 ? color : "var(--aui-tool-activity-off)",
                                  "--aui-tool-activity-dot-alpha": String(Number(alpha.toFixed(2))),
                                  "--aui-tool-activity-dot-scale": String(Number(scale.toFixed(2))),
                                  "--aui-tool-activity-delay": `${(toolIdx * 2 + dayIdx) * 12}ms`,
                                } as CSSProperties
                              }
                            />
                          </span>
                        );
                      })}
                    </div>
                  </div>
                );
              })}

              <div className="aui-tool-activity-axis" aria-hidden="true">
                <span />
                <div className="aui-tool-activity-day-labels">
                  {days.map((day, dayIdx) => {
                    const distanceFromToday = days.length - 1 - dayIdx;
                    const showLabel =
                      selected?.dayIdx === dayIdx || distanceFromToday % labelStride === 0;
                    return (
                      <span
                        key={day.label}
                        className="aui-tool-activity-day"
                        data-active={selected?.dayIdx === dayIdx ? "true" : undefined}
                      >
                        {showLabel ? day.label : ""}
                      </span>
                    );
                  })}
                </div>
              </div>
            </div>
          </div>
        )}

        <p className="aui-tool-activity-readout" role="status" aria-live="polite">
          {hasData ? readoutText : text.empty}
        </p>
      </div>
    </article>
  );
}

export function ToolActivityDemo({ variant, state }: { variant?: string; state?: string }) {
  const mode = variant ?? state ?? "default";
  const [liveBoost, setLiveBoost] = useState(0);
  const [opened, setOpened] = useState(0);

  const baseTools: ActivityTool[] =
    mode === "long"
      ? [
          { id: "bash", name: "원격 셸 실행 · run_command (mac-runner)" },
          { id: "memento", name: "Memento 기억 회수 · recall/remember" },
          { id: "git", name: "Git 워크트리 검증 · diff/status" },
          { id: "search", name: "코드베이스 탐색 · ripgrep" },
          { id: "discord", name: "Discord 채널 브리지 알림" },
          { id: "review", name: "교차 코드 리뷰 게이트" },
        ]
      : [
          { id: "bash", name: "Shell runner" },
          { id: "search", name: "Code search" },
          { id: "memento", name: "Memento recall" },
          { id: "discord", name: "Discord relay" },
        ];

  const dayCount = mode === "long" ? 21 : 14;
  const days: ActivityDay[] =
    mode === "empty"
      ? []
      : Array.from({ length: dayCount }, (_, idx) => {
          const dayNum = idx + 10;
          const isToday = idx === dayCount - 1;
          const boost = isToday && mode === "live" ? liveBoost * 7 : 0;
          return {
            label: mode === "long" ? `11/${String((idx % 30) + 1).padStart(2, "0")}` : String(dayNum),
            counts: {
              bash: ((idx * 17 + 11) % 42) + (isToday ? 28 + boost : 0),
              search: ((idx * 13 + 5) % 34) + (isToday ? 19 + boost : 0),
              memento: idx % 3 === 0 ? 0 : ((idx * 7 + 3) % 16) + (isToday ? 9 + Math.floor(boost / 2) : 0),
              discord: ((idx * 5 + 2) % 12) + (isToday ? 6 : 0),
              git: mode === "long" ? ((idx * 11 + 4) % 25) * 380 : 0,
              review: mode === "long" ? (idx % 2 === 0 ? (idx + 3) * 140 : 0) : 0,
            },
          };
        });

  return (
    <div style={{ width: "100%", maxWidth: mode === "long" ? 560 : 480, display: "flex", flexDirection: "column", minWidth: 0, gap: 10 }}>
      <ToolActivity
        title={
          mode === "long"
            ? "adk-cc 감독 에이전트 일별 도구 호출 분포 (장기 집계)"
            : mode === "live"
              ? "실시간 도구 호출 · Live"
              : "adk-cc 도구 활동"
        }
        tools={mode === "empty" ? [] : baseTools}
        days={days}
        unit="calls"
        onAction={() => setOpened((n) => n + 1)}
      />
      {mode === "live" && (
        <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
          <button
            type="button"
            onClick={() => setLiveBoost((n) => n + 1)}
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
            오늘 호출 +14 수신
          </button>
          {opened > 0 && <span style={{ fontSize: 12, opacity: 0.75 }}>상세 열기 {opened}회</span>}
        </div>
      )}
    </div>
  );
}
