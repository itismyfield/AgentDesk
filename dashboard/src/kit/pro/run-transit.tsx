import { useMemo, useState, type CSSProperties, type ReactNode } from "react";
import { AlertTriangle, ArrowUpRight, CheckCircle2, PauseCircle, Route } from "lucide-react";

// Clean-room implementation from public MIT reference spec (run-transit-clean).
// Deterministic 5x5 symmetric pixel mark derived from agent.id hash; zero brand logos.

export interface TransitEndpoint {
  code: string;
  label?: string;
}

export interface TransitAgent {
  id: string;
  name: string;
}

export type TransitStatus = "running" | "paused" | "done" | "failed";

export interface RunTransitLabels {
  title: string;
  actionLabel: string;
  etaSuffix: string;
  tookPrefix: string;
  paused: string;
  done: string;
  failed: string;
  running: string;
  empty: string;
  defaultAgent: string;
  progressAria: (agent: string, from: string, to: string, pct: number, statusText: string) => string;
}

export const runTransitDefaultLabels: RunTransitLabels = {
  title: "Run Transit",
  actionLabel: "Open",
  etaSuffix: "left",
  tookPrefix: "Took",
  paused: "Paused",
  done: "Landed",
  failed: "Failed",
  running: "In transit",
  empty: "현재 이동 중인 장기 실행 작업이 없습니다.",
  defaultAgent: "Agent",
  progressAria: (agent, from, to, pct, statusText) =>
    `${agent}: ${from} → ${to}, ${pct}% (${statusText})`,
};

export interface RunTransitProps {
  from?: TransitEndpoint;
  to?: TransitEndpoint;
  progress?: number;
  eta?: number;
  took?: number;
  status?: TransitStatus;
  agent?: TransitAgent;
  title?: string;
  icon?: ReactNode;
  actionLabel?: string;
  onAction?: () => void;
  labels?: Partial<RunTransitLabels>;
  className?: string;
  style?: CSSProperties;
}

export function clampTransitProgress(progress: number | undefined, status: TransitStatus = "running"): number {
  if (status === "done") return 1;
  if (typeof progress !== "number" || !Number.isFinite(progress)) return 0;
  return Math.max(0, Math.min(1, progress));
}

export function formatTransitTime(ms: number | undefined): string | null {
  if (typeof ms !== "number" || !Number.isFinite(ms) || ms < 0) return null;
  const totalSeconds = Math.round(ms / 1000);
  if (totalSeconds < 60) return `${totalSeconds}s`;
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  if (minutes < 60) {
    return seconds > 0 && minutes < 10 ? `${minutes}m ${seconds}s` : `${minutes}m`;
  }
  const hours = Math.floor(minutes / 60);
  const remMin = minutes % 60;
  return remMin > 0 ? `${hours}h ${remMin}m` : `${hours}h`;
}

export function buildAgentPixelGrid(seed: string): boolean[][] {
  const input = seed || "agent";
  let hash = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  const grid: boolean[][] = [];
  let bitIndex = 0;
  let activeCount = 0;
  for (let r = 0; r < 5; r += 1) {
    const c0 = ((hash >>> (bitIndex++ % 29)) & 1) === 1;
    const c1 = ((hash >>> (bitIndex++ % 29)) & 1) === 1;
    const c2 = ((hash >>> (bitIndex++ % 29)) & 1) === 1;
    const row = [c0, c1, c2, c1, c0];
    activeCount += row.filter(Boolean).length;
    grid.push(row);
  }
  if (activeCount < 5) {
    grid[1][2] = true;
    grid[2][1] = true;
    grid[2][2] = true;
    grid[2][3] = true;
    grid[3][2] = true;
  }
  return grid;
}

const STYLES = `
.aui-run-transit,
.aui-run-transit * {
  box-sizing: border-box;
}

.aui-run-transit {
  --aui-run-transit-surface: var(--aui-bg-2, #ffffff);
  --aui-run-transit-subtle: var(--aui-bg-1, #f4f7fb);
  --aui-run-transit-fg: var(--aui-fg, #141c2b);
  --aui-run-transit-dim: var(--aui-fg-dim, #3e4c63);
  --aui-run-transit-muted: var(--aui-fg-muted, #64748b);
  --aui-run-transit-line: var(--aui-line, #e2e8f0);
  --aui-run-transit-focus: var(--aui-focus, var(--aui-accent, #6366f1));
  --aui-run-transit-icon: #06b6d4;
  --aui-run-transit-from: #3b82f6;
  --aui-run-transit-to: #06b6d4;
  --aui-run-transit-end: #10b981;
  --aui-run-transit-pink: #ec4899;
  container-type: inline-size;
  container-name: aui-run-transit;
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

:where(.dark, [data-theme="dark"]) .aui-run-transit {
  --aui-run-transit-surface: var(--aui-bg-2, #181f2c);
  --aui-run-transit-subtle: var(--aui-bg-1, #121722);
  --aui-run-transit-fg: var(--aui-fg, #f1f5f9);
  --aui-run-transit-dim: var(--aui-fg-dim, #cbd5e1);
  --aui-run-transit-muted: var(--aui-fg-muted, #94a3b8);
  --aui-run-transit-line: var(--aui-line, #2b3548);
  --aui-run-transit-focus: var(--aui-focus, var(--aui-accent, #818cf8));
  --aui-run-transit-icon: #22d3ee;
  --aui-run-transit-from: #60a5fa;
  --aui-run-transit-to: #22d3ee;
  --aui-run-transit-end: #34d399;
  --aui-run-transit-pink: #f472b6;
}

.aui-run-transit-frame {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 14px;
  width: 100%;
  height: 100%;
  min-width: 0;
  padding: 16px;
  border: 1px solid var(--aui-run-transit-line);
  border-radius: var(--aui-r-lg, 16px);
  background: var(--aui-run-transit-surface);
  color: var(--aui-run-transit-fg);
  box-shadow: var(--aui-shadow-sm, 0 8px 24px rgb(15 23 42 / 0.04));
}

.aui-run-transit-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-run-transit-heading {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 auto;
}

.aui-run-transit-mark {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
  width: 24px;
  height: 24px;
  border-radius: 7px;
  background: color-mix(in srgb, var(--aui-run-transit-icon) 14%, transparent);
  color: var(--aui-run-transit-icon);
}

.aui-run-transit-title {
  margin: 0;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 14px;
  line-height: 20px;
  font-weight: 600;
}

.aui-run-transit-action {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  flex: none;
  min-width: 44px;
  min-height: 44px;
  padding: 0 12px;
  border: 1px solid var(--aui-run-transit-line);
  border-radius: var(--aui-r-sm, 10px);
  background: var(--aui-run-transit-subtle);
  color: var(--aui-run-transit-dim);
  font: 500 12.5px/1 var(--aui-font-sans, system-ui, sans-serif);
  cursor: pointer;
}

.aui-run-transit-action:focus-visible {
  outline: 2px solid var(--aui-run-transit-focus);
  outline-offset: 2px;
}

.aui-run-transit-route {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr);
  align-items: center;
  gap: 10px;
  min-width: 0;
}

.aui-run-transit-endpoint {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.aui-run-transit-endpoint[data-side="to"] {
  text-align: right;
  align-items: flex-end;
}

.aui-run-transit-code {
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 21px;
  line-height: 26px;
  font-weight: 650;
  letter-spacing: -0.02em;
}

.aui-run-transit-sub {
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--aui-run-transit-muted);
  font-size: 12px;
  line-height: 16px;
}

.aui-run-transit-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  flex: none;
  padding: 4px 10px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--aui-run-transit-pink) 13%, var(--aui-run-transit-subtle));
  color: var(--aui-run-transit-pink);
  font-size: 12px;
  line-height: 16px;
  font-weight: 600;
  white-space: nowrap;
  animation: aui-run-transit-pill-in 220ms cubic-bezier(0.22, 1, 0.36, 1);
}

.aui-run-transit-pill[data-status="done"] {
  background: color-mix(in srgb, var(--aui-run-transit-end) 15%, var(--aui-run-transit-subtle));
  color: var(--aui-run-transit-end);
}

.aui-run-transit-pill[data-status="paused"] {
  background: var(--aui-run-transit-subtle);
  color: var(--aui-run-transit-muted);
}

.aui-run-transit-track-wrap {
  position: relative;
  padding: 16px 2px 6px;
  min-width: 0;
}

.aui-run-transit-track {
  position: relative;
  width: 100%;
  height: 12px;
  border-radius: 999px;
  background: var(--aui-run-transit-subtle);
  border: 1px solid var(--aui-run-transit-line);
  overflow: hidden;
}

.aui-run-transit-fill {
  position: relative;
  height: 100%;
  border-radius: 999px;
  background: linear-gradient(
    90deg,
    var(--aui-run-transit-from),
    var(--aui-run-transit-to),
    var(--aui-run-transit-end)
  );
  transition: width 280ms cubic-bezier(0.22, 1, 0.36, 1);
  overflow: hidden;
}

.aui-run-transit-fill[data-status="failed"] {
  background: var(--aui-run-transit-pink);
}

.aui-run-transit-fill[data-status="paused"] {
  opacity: 0.62;
}

.aui-run-transit-sweep {
  position: absolute;
  inset: 0;
  pointer-events: none;
  background: linear-gradient(
    90deg,
    transparent 0%,
    rgb(255 255 255 / 0.45) 50%,
    transparent 100%
  );
  background-size: 200% 100%;
  animation: aui-run-transit-sweep 1.6s linear infinite;
}

.aui-run-transit-rider {
  position: absolute;
  top: 2px;
  transform: translateX(-50%);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  padding: 3px;
  border-radius: 7px;
  border: 1.5px solid var(--aui-run-transit-line);
  background: var(--aui-run-transit-surface);
  box-shadow: 0 3px 10px rgb(15 23 42 / 0.14);
  transition: left 280ms cubic-bezier(0.22, 1, 0.36, 1);
  pointer-events: none;
}

.aui-run-transit-rider[data-status="running"] {
  border-color: var(--aui-run-transit-to);
  box-shadow: 0 0 12px color-mix(in srgb, var(--aui-run-transit-to) 40%, transparent);
}

.aui-run-transit-rider[data-status="failed"] {
  border-color: var(--aui-run-transit-pink);
}

.aui-run-transit-pixels {
  display: grid;
  grid-template-columns: repeat(5, 3px);
  grid-template-rows: repeat(5, 3px);
  gap: 1px;
}

.aui-run-transit-px {
  width: 3px;
  height: 3px;
  border-radius: 0.7px;
  background: transparent;
}

.aui-run-transit-px[data-on="true"] {
  background: var(--aui-run-transit-to);
}

.aui-run-transit-rider[data-status="failed"] .aui-run-transit-px[data-on="true"] {
  background: var(--aui-run-transit-pink);
}

.aui-run-transit-rider[data-status="done"] .aui-run-transit-px[data-on="true"] {
  background: var(--aui-run-transit-end);
}

.aui-run-transit-rider[data-status="running"] .aui-run-transit-px[data-on="true"] {
  animation: aui-run-transit-twinkle 1.25s ease-in-out infinite;
  animation-delay: var(--aui-run-transit-px-delay, 0ms);
}

.aui-run-transit-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 4px 10px;
  min-width: 0;
  color: var(--aui-run-transit-muted);
  font-size: 12px;
  line-height: 17px;
}

.aui-run-transit-agent-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--aui-run-transit-dim);
  font-weight: 500;
}

.aui-run-transit-full-route {
  min-width: 0;
  font-size: 11.5px;
  color: var(--aui-run-transit-muted);
}

.aui-run-transit-empty {
  display: flex;
  align-items: center;
  justify-content: center;
  min-height: 96px;
  padding: 16px;
  border-radius: var(--aui-r-md, 12px);
  background: var(--aui-run-transit-subtle);
  color: var(--aui-run-transit-muted);
  font-size: 12.5px;
  text-align: center;
}

@keyframes aui-run-transit-sweep {
  from {
    background-position: 200% 0;
  }
  to {
    background-position: -200% 0;
  }
}

@keyframes aui-run-transit-twinkle {
  0%, 100% {
    opacity: 1;
  }
  50% {
    opacity: 0.35;
  }
}

@keyframes aui-run-transit-pill-in {
  from {
    opacity: 0.5;
    transform: translateY(3px);
  }
  to {
    opacity: 1;
    transform: translateY(0);
  }
}

@container aui-run-transit (max-width: 360px) {
  .aui-run-transit-frame {
    padding: 12px;
    gap: 10px;
  }
  .aui-run-transit-code {
    font-size: 17px;
    line-height: 22px;
  }
  .aui-run-transit-route {
    gap: 6px;
  }
}

@media (prefers-reduced-motion: reduce) {
  .aui-run-transit-fill,
  .aui-run-transit-sweep,
  .aui-run-transit-rider,
  .aui-run-transit-px,
  .aui-run-transit-pill {
    animation: none !important;
    transition: none !important;
  }
}
`;

export function RunTransit({
  from,
  to,
  progress = 0,
  eta,
  took,
  status = "running",
  agent,
  title: titleProp,
  icon,
  actionLabel: actionLabelProp,
  onAction,
  labels,
  className = "",
  style,
}: RunTransitProps) {
  const text: RunTransitLabels = { ...runTransitDefaultLabels, ...labels };
  const title = titleProp ?? text.title;
  const actionLabel = actionLabelProp ?? text.actionLabel;

  const clamped = clampTransitProgress(progress, status);
  const pct = Math.round(clamped * 100);
  const riderPct = Math.min(96, Math.max(4, pct));

  const pixelGrid = useMemo(() => buildAgentPixelGrid(agent?.id ?? title), [agent?.id, title]);

  const etaFormatted = formatTransitTime(eta);
  const tookFormatted = formatTransitTime(took);

  const pillText = useMemo(() => {
    if (status === "done") {
      return tookFormatted ? `${text.tookPrefix} ${tookFormatted}` : text.done;
    }
    if (status === "failed") return text.failed;
    if (status === "paused") return text.paused;
    return etaFormatted ? `${etaFormatted} ${text.etaSuffix}` : `${pct}%`;
  }, [etaFormatted, pct, status, text, tookFormatted]);

  const agentName = agent?.name ?? text.defaultAgent;
  const hasEndpoints = Boolean(from?.code && to?.code);

  const ariaDescription = hasEndpoints
    ? text.progressAria(
        agentName,
        `${from!.code}${from!.label ? ` (${from!.label})` : ""}`,
        `${to!.code}${to!.label ? ` (${to!.label})` : ""}`,
        pct,
        pillText,
      )
    : text.empty;

  return (
    <article className={`aui-run-transit ${className}`.trim()} style={style} aria-label={title}>
      <style>{STYLES}</style>
      <div className="aui-run-transit-frame">
        <header className="aui-run-transit-header">
          <div className="aui-run-transit-heading">
            <span className="aui-run-transit-mark" aria-hidden="true">
              {icon ?? <Route size={14} strokeWidth={2.2} />}
            </span>
            <h3 className="aui-run-transit-title" title={title}>
              {title}
            </h3>
          </div>
          {onAction && (
            <button type="button" className="aui-run-transit-action" onClick={onAction}>
              <span>{actionLabel}</span>
              <ArrowUpRight size={14} aria-hidden="true" />
            </button>
          )}
        </header>

        {!hasEndpoints ? (
          <div className="aui-run-transit-empty" role="status">
            {text.empty}
          </div>
        ) : (
          <>
            <div className="aui-run-transit-route">
              <div className="aui-run-transit-endpoint" data-side="from" title={`${from!.code} ${from!.label ?? ""}`.trim()}>
                <span className="aui-run-transit-code">{from!.code}</span>
                {from!.label && <span className="aui-run-transit-sub">{from!.label}</span>}
              </div>

              <span key={status} className="aui-run-transit-pill" data-status={status}>
                {status === "done" && <CheckCircle2 size={13} aria-hidden="true" />}
                {status === "paused" && <PauseCircle size={13} aria-hidden="true" />}
                {status === "failed" && <AlertTriangle size={13} aria-hidden="true" />}
                <span>{pillText}</span>
              </span>

              <div className="aui-run-transit-endpoint" data-side="to" title={`${to!.code} ${to!.label ?? ""}`.trim()}>
                <span className="aui-run-transit-code">{to!.code}</span>
                {to!.label && <span className="aui-run-transit-sub">{to!.label}</span>}
              </div>
            </div>

            <div className="aui-run-transit-track-wrap">
              <div
                className="aui-run-transit-track"
                role="progressbar"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={pct}
                aria-label={ariaDescription}
              >
                <div
                  className="aui-run-transit-fill"
                  data-status={status}
                  style={{ width: `${pct}%` }}
                >
                  {status === "running" && <span className="aui-run-transit-sweep" aria-hidden="true" />}
                </div>
              </div>

              <span
                className="aui-run-transit-rider"
                data-status={status}
                style={{ left: `${riderPct}%` }}
                aria-hidden="true"
              >
                <span className="aui-run-transit-pixels">
                  {pixelGrid.flatMap((row, rIdx) =>
                    row.map((on, cIdx) => (
                      <span
                        key={`${rIdx}-${cIdx}`}
                        className="aui-run-transit-px"
                        data-on={on ? "true" : undefined}
                        style={
                          {
                            "--aui-run-transit-px-delay": `${(rIdx + cIdx) * 85}ms`,
                          } as CSSProperties
                        }
                      />
                    )),
                  )}
                </span>
              </span>
            </div>

            <div className="aui-run-transit-meta">
              <span className="aui-run-transit-agent-name" title={agentName}>
                {agentName} · {pct}%
              </span>
              <span className="aui-run-transit-full-route">
                {from!.code} → {to!.code}
              </span>
            </div>
          </>
        )}
      </div>
    </article>
  );
}

export function RunTransitDemo({ variant, state }: { variant?: string; state?: string }) {
  const mode = variant ?? state ?? "default";
  const [status, setStatus] = useState<TransitStatus>("running");
  const [progress, setProgress] = useState(0.64);

  if (mode === "empty") {
    return (
      <div style={{ width: "100%", maxWidth: 480 }}>
        <RunTransit title="아티팩트 이관 대기" onAction={() => {}} />
      </div>
    );
  }

  const isLong = mode === "long";

  return (
    <div style={{ width: "100%", maxWidth: isLong ? 560 : 480, display: "flex", flexDirection: "column", minWidth: 0, gap: 10 }}>
      <RunTransit
        title={
          isLong
            ? "원격 워크트리 스냅샷 및 Memento 벡터 인덱스 무중단 마이그레이션"
            : mode === "live"
              ? "실시간 릴리즈 동기화 · Live"
              : "스냅샷 마이그레이션"
        }
        from={
          isLong
            ? { code: "WSL-Ubuntu-24.04-Primary", label: "win-wsl:2222 / worktree-lane-main" }
            : { code: "win-wsl", label: "worktree-r3" }
        }
        to={
          isLong
            ? { code: "Mac-Mini-M4-Cleanroom-Host", label: "mac-mini / private/tmp/adk-ui-kit" }
            : { code: "mac-mini", label: "cleanroom-stage" }
        }
        progress={mode === "live" ? progress : 0.68}
        eta={4 * 60_000 + 20_000}
        took={11 * 60_000 + 45_000}
        status={mode === "live" ? status : "running"}
        agent={
          isLong
            ? { id: "adk-migrator-v3", name: "adk-migrator-worker-extended-identifier" }
            : { id: "adk-sync", name: "adk-sync" }
        }
        onAction={() => {}}
      />
      {mode === "live" && (
        <div style={{ display: "flex", flexWrap: "wrap", gap: 8 }}>
          {(["running", "paused", "done", "failed"] as const).map((nextStatus) => (
            <button
              key={nextStatus}
              type="button"
              onClick={() => {
                setStatus(nextStatus);
                if (nextStatus === "running" && progress >= 1) setProgress(0.55);
              }}
              style={{
                minWidth: 52,
                minHeight: 44,
                padding: "0 12px",
                borderRadius: 10,
                border: "1px solid var(--aui-line, #cbd5e1)",
                background: status === nextStatus ? "var(--aui-accent, #6366f1)" : "var(--aui-bg-2, #fff)",
                color: status === nextStatus ? "#fff" : "var(--aui-fg, #0f172a)",
                cursor: "pointer",
                fontWeight: 500,
              }}
            >
              {nextStatus}
            </button>
          ))}
          <button
            type="button"
            onClick={() => setProgress((p) => Math.min(1, Number((p + 0.12).toFixed(2))))}
            style={{
              minWidth: 44,
              minHeight: 44,
              padding: "0 12px",
              borderRadius: 10,
              border: "1px solid var(--aui-line, #cbd5e1)",
              background: "var(--aui-bg-2, #fff)",
              color: "var(--aui-fg, #0f172a)",
              cursor: "pointer",
              fontWeight: 500,
            }}
          >
            +12% 진행
          </button>
        </div>
      )}
    </div>
  );
}
