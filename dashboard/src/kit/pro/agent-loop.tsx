"use client";
// Clean-room Agent Loop pipeline & rework-arc component from public agent-loop-clean specification.
// Single-file zero-external-dep implementation (react + lucide-react only). No affectUI Pro source, registry, or brand logos used.

import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react";
import {
  AlertCircle,
  CheckCircle2,
  ChevronRight,
  Clock,
  Cpu,
  FileTerminal,
  Image as ImageIcon,
  Loader2,
  RotateCcw,
  Sparkles,
  Wrench,
  X,
} from "lucide-react";

export type LoopStepStatus = "queued" | "running" | "done" | "failed";

export interface LoopTool {
  name: string;
  logo?: ReactNode;
}

export interface LoopAgent {
  id?: string;
  name?: string;
  color?: string;
}

export interface LoopStep {
  id: string;
  label: string;
  status: LoopStepStatus;
  agent?: LoopAgent;
  model?: string;
  logo?: ReactNode;
  summary?: string;
  time?: number;
  tokens?: number;
  runs?: number | null;
  /** 0..1 progress on a running step; omitted sweeps continuously. */
  progress?: number;
  tools?: LoopTool[];
}

export interface LoopBack {
  id?: string;
  from: string;
  to: string;
  count: number;
  label?: string;
  reasons?: string[];
}

export type LoopArtifactKind = "screenshot" | "log";
export type LoopArtifactStatus = "pass" | "fail" | "info";

export interface LoopArtifact {
  id: string;
  title: string;
  kind: LoopArtifactKind;
  step?: string;
  status?: LoopArtifactStatus;
  src?: string;
  preview?: ReactNode;
  lines?: string[];
  meta?: string;
  logo?: ReactNode;
}

export type LoopSelection =
  | { step: LoopStep }
  | { loop: LoopBack }
  | { artifact: LoopArtifact }
  | null;

export interface NormalizedLoopBack {
  key: string;
  loop: LoopBack;
  fromIndex: number;
  toIndex: number;
  fromStep: LoopStep;
  toStep: LoopStep;
  count: number;
  reasons: string[];
}

export interface AgentLoopLabels {
  title: string;
  emptyTitle: string;
  emptyDescription: string;
  iterationPrefix: string;
  reworkTotalSuffix: string;
  statusQueued: string;
  statusRunning: string;
  statusDone: string;
  statusFailed: string;
  backTo: string;
  timesSuffix: string;
  possiblePath: string;
  reasonsTitle: string;
  noReasons: string;
  toolsTitle: string;
  artifactsTitle: string;
  closeDetail: string;
  stepTime: string;
  stepTokens: string;
  stepModel: string;
  stepRuns: string;
  kindScreenshot: string;
  kindLog: string;
  statusPass: string;
  statusFail: string;
  reworkListTitle: string;
}

export interface AgentLoopProps {
  steps?: LoopStep[];
  loops?: LoopBack[];
  artifacts?: LoopArtifact[];
  title?: string;
  subtitle?: string;
  logo?: ReactNode;
  iteration?: number;
  defaultSelectedId?: string | null;
  onSelect?: (selection: LoopSelection) => void;
  formatTime?: (ms: number) => string;
  labels?: Partial<AgentLoopLabels>;
  /** Force narrow stacked layout regardless of container width. */
  stacked?: boolean;
  children?: ReactNode;
  className?: string;
  style?: CSSProperties;
}

export interface AgentLoopDemoProps {
  variant?: string;
  state?: string;
}

const DEFAULT_LABELS: AgentLoopLabels = {
  title: "에이전트 실행 루프",
  emptyTitle: "등록된 파이프라인 단계가 없습니다",
  emptyDescription: "단계가 시작되면 진행 상태와 역방향 재작업 경로가 여기에 표시됩니다.",
  iterationPrefix: "회차",
  reworkTotalSuffix: "회 회귀",
  statusQueued: "대기",
  statusRunning: "실행 중",
  statusDone: "완료",
  statusFailed: "실패",
  backTo: "→",
  timesSuffix: "회",
  possiblePath: "예비 경로",
  reasonsTitle: "재작업 사유",
  noReasons: "기록된 상세 사유가 없습니다.",
  toolsTitle: "연결 도구",
  artifactsTitle: "단계별 산출물",
  closeDetail: "상세 닫기",
  stepTime: "소요 시간",
  stepTokens: "토큰",
  stepModel: "모델",
  stepRuns: "실행 횟수",
  kindScreenshot: "화면 캡처",
  kindLog: "실행 로그",
  statusPass: "통과",
  statusFail: "실패",
  reworkListTitle: "역방향 재작업 경로",
};

const AGENT_PALETTE = [
  "#6366f1",
  "#0ea5e9",
  "#14b8a6",
  "#f59e0b",
  "#ec4899",
  "#8b5cf6",
  "#10b981",
];

const isFiniteNum = (val: unknown): val is number =>
  typeof val === "number" && Number.isFinite(val);

export function formatLoopTime(ms: number): string {
  if (!isFiniteNum(ms) || ms < 0) return "";
  const totalSec = Math.round(ms / 1000);
  if (totalSec < 60) return `${Math.max(1, totalSec)}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  if (mins < 60) {
    return `${mins}m ${String(secs).padStart(2, "0")}s`;
  }
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return `${hours}h ${String(remMins).padStart(2, "0")}m`;
}

export function formatLoopTokens(tokens?: number): string {
  if (!isFiniteNum(tokens) || tokens < 0) return "";
  if (tokens < 1000) return String(Math.round(tokens));
  if (tokens < 10_000) return `${(tokens / 1000).toFixed(1).replace(/\.0$/, "")}K`;
  if (tokens < 1_000_000) return `${Math.round(tokens / 1000)}K`;
  return `${(tokens / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
}

export function normalizeLoopBacks(
  steps: LoopStep[],
  loops: LoopBack[] = [],
): NormalizedLoopBack[] {
  const indexById = new Map<string, number>();
  steps.forEach((step, idx) => {
    if (!indexById.has(step.id)) {
      indexById.set(step.id, idx);
    }
  });

  const seenKeys = new Set<string>();
  const result: NormalizedLoopBack[] = [];

  for (let i = 0; i < loops.length; i += 1) {
    const raw = loops[i];
    const fromIndex = indexById.get(raw.from);
    const toIndex = indexById.get(raw.to);
    if (fromIndex === undefined || toIndex === undefined) continue;
    // Only backward or self loops are valid rework transitions
    if (fromIndex < toIndex) continue;

    const explicitId = raw.id?.trim();
    const dedupKey = explicitId || `${raw.from}->${raw.to}::${raw.label ?? i}`;
    if (explicitId && seenKeys.has(explicitId)) continue;
    if (seenKeys.has(dedupKey)) continue;
    if (explicitId) seenKeys.add(explicitId);
    seenKeys.add(dedupKey);

    const count = isFiniteNum(raw.count) && raw.count > 0 ? Math.floor(raw.count) : 0;
    const reasons = Array.isArray(raw.reasons)
      ? raw.reasons.filter((r): r is string => typeof r === "string" && r.trim().length > 0)
      : [];

    result.push({
      key: explicitId ? `loop:${explicitId}` : `loop:${raw.from}->${raw.to}:${result.length}`,
      loop: { ...raw, count, reasons },
      fromIndex,
      toIndex,
      fromStep: steps[fromIndex],
      toStep: steps[toIndex],
      count,
      reasons,
    });
  }

  return result;
}

function hashSeed(seed: string): number {
  let h = 2166136261;
  for (let i = 0; i < seed.length; i += 1) {
    h ^= seed.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

/** Deterministic 5x5 symmetric pixel avatar mark (no external brand logos). */
function AgentPixelMark({
  seed,
  color,
  twinkle = false,
}: {
  seed: string;
  color: string;
  twinkle?: boolean;
}) {
  const bits = useMemo(() => {
    let h = hashSeed(seed || "agent");
    const grid: boolean[] = new Array(25).fill(false);
    let lit = 0;
    for (let row = 0; row < 5; row += 1) {
      for (let col = 0; col < 3; col += 1) {
        const on = ((h >>> (row * 3 + col)) & 1) === 1;
        grid[row * 5 + col] = on;
        grid[row * 5 + (4 - col)] = on;
        if (on) lit += col === 2 ? 1 : 2;
      }
    }
    if (lit < 5) {
      grid[2 * 5 + 2] = true;
      grid[1 * 5 + 2] = true;
      grid[3 * 5 + 2] = true;
      grid[2 * 5 + 1] = true;
      grid[2 * 5 + 3] = true;
    }
    return grid;
  }, [seed]);

  return (
    <svg
      className={`aui-agent-loop-pixel${twinkle ? " is-twinkle" : ""}`}
      width="16"
      height="16"
      viewBox="0 0 5 5"
      aria-hidden="true"
      style={{ color }}
    >
      {bits.map((on, idx) =>
        on ? (
          <rect
            key={idx}
            x={idx % 5}
            y={Math.floor(idx / 5)}
            width="0.9"
            height="0.9"
            rx="0.18"
            fill="currentColor"
          />
        ) : null,
      )}
    </svg>
  );
}

const STYLES = `
.aui-agent-loop {
  --_bg: var(--aui-bg-2, #ffffff);
  --_surface: var(--aui-bg-1, #f8fafc);
  --_surface-2: var(--aui-bg-3, #eef2f7);
  --_fg: var(--aui-fg, #0f172a);
  --_fg-dim: var(--aui-fg-dim, #334155);
  --_muted: var(--aui-fg-muted, #64748b);
  --_faint: var(--aui-fg-faint, #94a3b8);
  --_line: var(--aui-line, #e2e8f0);
  --_line-soft: var(--aui-line-soft, #f1f5f9);
  --_accent: var(--aui-accent, #4f46e5);
  --_accent-soft: var(--aui-accent-soft, #eef2ff);
  --_ok: var(--aui-ok, #15803d);
  --_warn: var(--aui-warn, #b45309);
  --_err: var(--aui-err, #dc2626);
  --_info: var(--aui-info, #0284c7);
  --_radius: var(--aui-r-lg, 14px);
  --_radius-sm: var(--aui-r-sm, 9px);
  --_font: var(--aui-font-sans, -apple-system, BlinkMacSystemFont, "Apple SD Gothic Neo", "Noto Sans KR", "Segoe UI", sans-serif);
  --_mono: var(--aui-font-mono, "SFMono-Regular", Menlo, Consolas, monospace);

  container-type: inline-size;
  width: 100%;
  max-width: 100%;
  min-width: 0;
  box-sizing: border-box;
  font-family: var(--_font);
  color: var(--_fg);
  background: var(--_bg);
  border: 1px solid var(--_line);
  border-radius: var(--_radius);
  padding: 16px;
  display: flex;
  flex-direction: column;
  gap: 14px;
  word-break: keep-all;
  overflow-wrap: anywhere;
}

:where(.dark, [data-theme="dark"]) .aui-agent-loop {
  --_bg: var(--aui-bg-2, #181f2c);
  --_surface: var(--aui-bg-1, #121823);
  --_surface-2: var(--aui-bg-3, #232c3d);
  --_fg: var(--aui-fg, #f1f5f9);
  --_fg-dim: var(--aui-fg-dim, #cbd5e1);
  --_muted: var(--aui-fg-muted, #94a3b8);
  --_faint: var(--aui-fg-faint, #64748b);
  --_line: var(--aui-line, #2d384c);
  --_line-soft: var(--aui-line-soft, #20293a);
  --_accent: var(--aui-accent, #818cf8);
  --_accent-soft: var(--aui-accent-soft, #26294a);
  --_ok: var(--aui-ok, #34d399);
  --_warn: var(--aui-warn, #fbbf24);
  --_err: var(--aui-err, #f87171);
  --_info: var(--aui-info, #38bdf8);
}

.aui-agent-loop *,
.aui-agent-loop *::before,
.aui-agent-loop *::after {
  box-sizing: border-box;
}

.aui-agent-loop-sr {
  position: absolute;
  width: 1px;
  height: 1px;
  padding: 0;
  margin: -1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
  border: 0;
}

.aui-agent-loop-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px 12px;
  min-width: 0;
}

.aui-agent-loop-heading {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.aui-agent-loop-logo {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  border-radius: 6px;
  background: var(--_surface);
  border: 1px solid var(--_line);
  color: var(--_accent);
  flex-shrink: 0;
}

.aui-agent-loop-title {
  margin: 0;
  font-size: 15px;
  font-weight: 650;
  line-height: 1.3;
  color: var(--_fg);
}

.aui-agent-loop-subtitle {
  font-size: 13px;
  color: var(--_muted);
}

.aui-agent-loop-badges {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.aui-agent-loop-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 4px 9px;
  border-radius: 999px;
  font-size: 12px;
  font-weight: 600;
  background: var(--_surface);
  border: 1px solid var(--_line);
  color: var(--_fg-dim);
  white-space: nowrap;
}

.aui-agent-loop-pill.is-running {
  color: var(--_accent);
  background: var(--_accent-soft);
  border-color: color-mix(in srgb, var(--_accent) 35%, var(--_line));
}

.aui-agent-loop-pill.is-failed {
  color: var(--_err);
  background: color-mix(in srgb, var(--_err) 12%, var(--_bg));
  border-color: color-mix(in srgb, var(--_err) 38%, var(--_line));
}

.aui-agent-loop-pill.is-done {
  color: var(--_ok);
  background: color-mix(in srgb, var(--_ok) 12%, var(--_bg));
  border-color: color-mix(in srgb, var(--_ok) 35%, var(--_line));
}

/* Pipeline Stage Layout */
.aui-agent-loop-stage {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
  width: 100%;
}

.aui-agent-loop-row {
  display: grid;
  grid-template-columns: repeat(var(--_step-count, 1), minmax(84px, 1fr));
  gap: 8px;
  align-items: stretch;
  min-width: 0;
  width: 100%;
}

.aui-agent-loop-step-wrap {
  position: relative;
  min-width: 0;
  display: flex;
}

.aui-agent-loop-step-arrow {
  position: absolute;
  right: -8px;
  top: 50%;
  transform: translate(50%, -50%);
  z-index: 2;
  color: var(--_faint);
  pointer-events: none;
  display: inline-flex;
}

.aui-agent-loop-step {
  position: relative;
  width: 100%;
  min-width: 44px;
  min-height: 92px;
  padding: 10px 11px;
  border-radius: var(--_radius-sm);
  border: 1px solid var(--_line);
  background: var(--_surface);
  color: var(--_fg);
  font-family: inherit;
  text-align: left;
  cursor: pointer;
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 6px;
  overflow: hidden;
  transition: border-color 160ms ease, background-color 160ms ease, opacity 160ms ease, transform 160ms ease;
}

.aui-agent-loop-step:hover {
  border-color: color-mix(in srgb, var(--_accent) 50%, var(--_line));
}

.aui-agent-loop-step:focus-visible,
.aui-agent-loop-arc-btn:focus-visible,
.aui-agent-loop-artifact:focus-visible,
.aui-agent-loop-close:focus-visible {
  outline: 2px solid var(--_accent);
  outline-offset: 2px;
}

.aui-agent-loop-step.is-running {
  background: color-mix(in srgb, var(--_accent) 9%, var(--_surface));
  border-color: color-mix(in srgb, var(--_accent) 48%, var(--_line));
}

.aui-agent-loop-step.is-failed {
  background: color-mix(in srgb, var(--_err) 8%, var(--_surface));
  border-color: color-mix(in srgb, var(--_err) 55%, var(--_line));
}

.aui-agent-loop-step.is-selected {
  border-color: var(--_accent);
  box-shadow: 0 0 0 1px var(--_accent);
}

.aui-agent-loop-step.is-dimmed,
.aui-agent-loop-arc-btn.is-dimmed,
.aui-agent-loop-artifact.is-dimmed {
  opacity: 0.48;
}

.aui-agent-loop-step-line1 {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  min-width: 0;
}

.aui-agent-loop-step-name {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 13px;
  font-weight: 650;
  color: var(--_fg);
  min-width: 0;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.aui-agent-loop-step-status {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
  font-size: 11px;
  font-weight: 600;
  color: var(--_muted);
}

.aui-agent-loop-step-status.is-done { color: var(--_ok); }
.aui-agent-loop-step-status.is-running { color: var(--_accent); }
.aui-agent-loop-step-status.is-failed { color: var(--_err); }

.aui-agent-loop-step-line2 {
  font-size: 12px;
  line-height: 1.35;
  color: var(--_muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  min-height: 16px;
}

.aui-agent-loop-step-line3 {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  min-width: 0;
  min-height: 18px;
}

.aui-agent-loop-step-meta {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-family: var(--_mono);
  font-size: 11px;
  color: var(--_fg-dim);
  flex-shrink: 0;
  white-space: nowrap;
}

.aui-agent-loop-step-tools {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  min-width: 0;
  overflow: hidden;
}

.aui-agent-loop-tool-chip {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--_bg);
  border: 1px solid var(--_line);
  font-size: 10px;
  color: var(--_muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  max-width: 78px;
}

.aui-agent-loop-progress {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 0;
  height: 3px;
  background: color-mix(in srgb, var(--_accent) 18%, transparent);
  overflow: hidden;
}

.aui-agent-loop-progress-bar {
  height: 100%;
  background: var(--_accent);
  border-radius: 999px;
  transition: width 240ms ease;
}

.aui-agent-loop-progress-bar.is-indeterminate {
  width: 42%;
  animation: aui-agent-loop-sweep 1.6s ease-in-out infinite;
}

/* Backward Rework Arcs */
.aui-agent-loop-arcs-wrap {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}

.aui-agent-loop-arcs-svg {
  width: 100%;
  height: var(--_arc-h, 54px);
  display: block;
  overflow: visible;
}

.aui-agent-loop-arc-path {
  fill: none;
  stroke: var(--_line);
  stroke-width: 1.75;
  transition: stroke 160ms ease, opacity 160ms ease;
}

.aui-agent-loop-arc-path.is-fired {
  stroke: color-mix(in srgb, var(--_warn) 72%, var(--_accent));
}

.aui-agent-loop-arc-path.is-possible {
  stroke-dasharray: 5 5;
  stroke: var(--_faint);
}

.aui-agent-loop-arc-path.is-active {
  stroke: var(--_accent);
  stroke-width: 2.4;
}

@media (prefers-reduced-motion: reduce) { .aui-agent-loop-arc-spark { display: none; } }
.aui-agent-loop-arc-spark {
  fill: none;
  stroke: var(--_accent);
  stroke-width: 2.4;
  stroke-linecap: round;
  stroke-dasharray: 26 240;
  animation: aui-agent-loop-spark 2.8s linear infinite;
}

.aui-agent-loop-arc-list {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.aui-agent-loop-arc-btn {
  min-width: 44px;
  min-height: 44px;
  padding: 8px 12px;
  border-radius: var(--_radius-sm);
  border: 1px solid var(--_line);
  background: var(--_surface);
  color: var(--_fg);
  font-family: inherit;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  text-align: left;
  transition: border-color 150ms ease, background-color 150ms ease, opacity 150ms ease;
}

.aui-agent-loop-arc-btn:hover {
  border-color: var(--_accent);
}

.aui-agent-loop-arc-btn.is-possible {
  border-style: dashed;
  color: var(--_muted);
}

.aui-agent-loop-arc-btn.is-selected {
  border-color: var(--_accent);
  background: var(--_accent-soft);
}

.aui-agent-loop-arc-count {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 2px 7px;
  border-radius: 999px;
  font-family: var(--_mono);
  font-size: 11px;
  font-weight: 700;
  background: color-mix(in srgb, var(--_warn) 16%, var(--_bg));
  color: var(--_warn);
}

.aui-agent-loop-arc-btn.is-possible .aui-agent-loop-arc-count {
  background: var(--_surface-2);
  color: var(--_muted);
}

/* Detail Inspector Card */
.aui-agent-loop-detail {
  border: 1px solid var(--_line);
  border-radius: var(--_radius-sm);
  background: var(--_surface);
  padding: 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}

.aui-agent-loop-detail-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 10px;
  min-width: 0;
}

.aui-agent-loop-detail-title {
  margin: 0;
  font-size: 14px;
  font-weight: 650;
  color: var(--_fg);
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 7px;
}

.aui-agent-loop-close {
  min-width: 44px;
  min-height: 44px;
  width: 44px;
  height: 44px;
  border-radius: var(--_radius-sm);
  border: 1px solid var(--_line);
  background: var(--_bg);
  color: var(--_muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.aui-agent-loop-close:hover {
  color: var(--_fg);
  border-color: var(--_accent);
}

.aui-agent-loop-kv {
  display: flex;
  flex-wrap: wrap;
  gap: 8px 16px;
  font-size: 12px;
  color: var(--_muted);
}

.aui-agent-loop-kv strong {
  color: var(--_fg);
  font-weight: 600;
}

.aui-agent-loop-reasons {
  margin: 0;
  padding-left: 18px;
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 12.5px;
  color: var(--_fg-dim);
}

.aui-agent-loop-log {
  margin: 0;
  padding: 10px 12px;
  border-radius: 8px;
  background: var(--_bg);
  border: 1px solid var(--_line);
  font-family: var(--_mono);
  font-size: 12px;
  line-height: 1.45;
  color: var(--_fg-dim);
  overflow-x: auto;
  max-width: 100%;
}

/* Artifacts Grid */
.aui-agent-loop-artifacts-section {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
}

.aui-agent-loop-section-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--_muted);
}

.aui-agent-loop-artifacts {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
  gap: 8px;
  min-width: 0;
}

.aui-agent-loop-artifact {
  min-width: 44px;
  min-height: 58px;
  padding: 9px 11px;
  border-radius: var(--_radius-sm);
  border: 1px solid var(--_line);
  background: var(--_surface);
  color: var(--_fg);
  font-family: inherit;
  text-align: left;
  cursor: pointer;
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  gap: 5px;
  min-width: 0;
  transition: border-color 150ms ease, opacity 150ms ease;
}

.aui-agent-loop-artifact:hover {
  border-color: var(--_accent);
}

.aui-agent-loop-artifact.is-selected {
  border-color: var(--_accent);
  background: var(--_accent-soft);
}

.aui-agent-loop-artifact-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  min-width: 0;
}

.aui-agent-loop-artifact-title {
  font-size: 12px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.aui-agent-loop-artifact-sub {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 11px;
  color: var(--_muted);
}

.aui-agent-loop-empty {
  padding: 24px 16px;
  text-align: center;
  border-radius: var(--_radius-sm);
  border: 1px dashed var(--_line);
  background: var(--_surface);
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
}

.aui-agent-loop-empty-title {
  font-size: 14px;
  font-weight: 650;
  color: var(--_fg);
}

.aui-agent-loop-empty-desc {
  font-size: 12.5px;
  color: var(--_muted);
  max-width: 420px;
}

.aui-agent-loop-spin {
  animation: aui-agent-loop-spin 1.1s linear infinite;
}

.aui-agent-loop-pixel.is-twinkle {
  animation: aui-agent-loop-twinkle 1.6s ease-in-out infinite;
}

/* Narrow (<560px) container transition: vertical step cards + rework badge list */
@container (max-width: 559px) {
  .aui-agent-loop-row {
    grid-template-columns: minmax(0, 1fr);
    gap: 8px;
  }
  .aui-agent-loop-step-arrow {
    display: none;
  }
  .aui-agent-loop-arcs-svg {
    display: none;
  }
  .aui-agent-loop-arc-list {
    flex-direction: column;
    align-items: stretch;
  }
  .aui-agent-loop-arc-btn {
    width: 100%;
    justify-content: space-between;
  }
  .aui-agent-loop-artifacts {
    grid-template-columns: minmax(0, 1fr);
  }
}

.aui-agent-loop.is-stacked .aui-agent-loop-row {
  grid-template-columns: minmax(0, 1fr);
}
.aui-agent-loop.is-stacked .aui-agent-loop-step-arrow,
.aui-agent-loop.is-stacked .aui-agent-loop-arcs-svg {
  display: none;
}
.aui-agent-loop.is-stacked .aui-agent-loop-arc-list {
  flex-direction: column;
  align-items: stretch;
}
.aui-agent-loop.is-stacked .aui-agent-loop-arc-btn {
  width: 100%;
  justify-content: space-between;
}

@keyframes aui-agent-loop-sweep {
  0% { transform: translateX(-90%); }
  50% { transform: translateX(140%); }
  100% { transform: translateX(-90%); }
}

@keyframes aui-agent-loop-spark {
  0% { stroke-dashoffset: 266; }
  100% { stroke-dashoffset: 0; }
}

@keyframes aui-agent-loop-spin {
  to { transform: rotate(360deg); }
}

@keyframes aui-agent-loop-twinkle {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.52; }
}

@media (prefers-reduced-motion: reduce) {
  .aui-agent-loop *,
  .aui-agent-loop *::before,
  .aui-agent-loop *::after {
    animation: none !important;
    transition: none !important;
  }
}
`;

export function AgentLoop({
  steps = [],
  loops = [],
  artifacts = [],
  title,
  subtitle,
  logo,
  iteration,
  defaultSelectedId = null,
  onSelect,
  formatTime = formatLoopTime,
  labels: labelOverrides,
  stacked = false,
  children,
  className,
  style,
}: AgentLoopProps) {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const text = useMemo(() => ({ ...DEFAULT_LABELS, ...labelOverrides }), [labelOverrides]);

  const normalizedLoops = useMemo(() => normalizeLoopBacks(steps, loops), [steps, loops]);
  const totalReworks = useMemo(
    () => normalizedLoops.reduce((acc, item) => acc + item.count, 0),
    [normalizedLoops],
  );
  const resolvedIteration = isFiniteNum(iteration) && iteration >= 1 ? Math.floor(iteration) : 1 + totalReworks;

  // Compute how many times each step executed
  const stepRunCounts = useMemo(() => {
    const counts = new Map<string, number>();
    steps.forEach((step, idx) => {
      let base = step.status === "queued" ? 0 : 1;
      for (const item of normalizedLoops) {
        if (item.count > 0 && idx >= item.toIndex && idx <= item.fromIndex) {
          base += item.count;
        }
      }
      counts.set(step.id, step.runs === undefined ? base : step.runs ?? 0);
    });
    return counts;
  }, [steps, normalizedLoops]);

  const [selectedKey, setSelectedKey] = useState<string | null>(() => {
    if (!defaultSelectedId) return null;
    if (steps.some((s) => s.id === defaultSelectedId)) return `step:${defaultSelectedId}`;
    const foundLoop = normalizedLoops.find((l) => l.loop.id === defaultSelectedId || l.key === defaultSelectedId);
    if (foundLoop) return foundLoop.key;
    if (artifacts.some((a) => a.id === defaultSelectedId)) return `artifact:${defaultSelectedId}`;
    return null;
  });

  const [hoveredKey, setHoveredKey] = useState<string | null>(null);
  const triggerRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const stepRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const arcsWrapRef = useRef<HTMLDivElement | null>(null);
  const [arcSvgWidth, setArcSvgWidth] = useState(760);
  useEffect(() => {
    const el = arcsWrapRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const measure = () => {
      if (el.clientWidth > 40) setArcSvgWidth(Math.round(el.clientWidth));
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [normalizedLoops.length]);
  const anyStepRunning = steps.some((s) => s.status === "running");
  const closeBtnRef = useRef<HTMLButtonElement | null>(null);

  const registerTrigger = (key: string, el: HTMLButtonElement | null) => {
    if (el) triggerRefs.current.set(key, el);
    else triggerRefs.current.delete(key);
  };

  const selectByKey = (nextKey: string | null, focusDetail = false) => {
    const resolved = selectedKey === nextKey ? null : nextKey;
    setSelectedKey(resolved);
    if (!onSelect) return;
    if (!resolved) {
      onSelect(null);
      return;
    }
    if (resolved.startsWith("step:")) {
      const id = resolved.slice(5);
      const step = steps.find((s) => s.id === id);
      onSelect(step ? { step } : null);
    } else if (resolved.startsWith("loop:")) {
      const found = normalizedLoops.find((l) => l.key === resolved);
      onSelect(found ? { loop: found.loop } : null);
    } else if (resolved.startsWith("artifact:")) {
      const id = resolved.slice(9);
      const artifact = artifacts.find((a) => a.id === id);
      onSelect(artifact ? { artifact } : null);
    }
    if (resolved && focusDetail) {
      queueMicrotask(() => closeBtnRef.current?.focus());
    }
  };

  const closeSelection = () => {
    const prev = selectedKey;
    setSelectedKey(null);
    onSelect?.(null);
    if (prev) {
      queueMicrotask(() => triggerRefs.current.get(prev)?.focus());
    }
  };

  useEffect(() => {
    if (!selectedKey) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        closeSelection();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  // Overall run status for header & polite live announcement
  const overallStatus = useMemo(() => {
    const failedStep = steps.find((s) => s.status === "failed");
    if (failedStep) return { tone: "failed" as const, label: `${text.statusFailed} · ${failedStep.label}` };
    const runningStep = steps.find((s) => s.status === "running");
    if (runningStep) return { tone: "running" as const, label: `${text.statusRunning} · ${runningStep.label}` };
    if (steps.length > 0 && steps.every((s) => s.status === "done")) {
      return { tone: "done" as const, label: text.statusDone };
    }
    return { tone: "queued" as const, label: text.statusQueued };
  }, [steps, text]);

  // Active highlight relationships (step <-> connected loops/artifacts)
  const focusKey = hoveredKey ?? selectedKey;
  const activeStepIds = useMemo(() => {
    if (!focusKey) return null;
    if (focusKey.startsWith("step:")) {
      return new Set([focusKey.slice(5)]);
    }
    if (focusKey.startsWith("loop:")) {
      const l = normalizedLoops.find((item) => item.key === focusKey);
      return l ? new Set([l.fromStep.id, l.toStep.id]) : null;
    }
    if (focusKey.startsWith("artifact:")) {
      const a = artifacts.find((item) => item.id === focusKey.slice(9));
      return a?.step ? new Set([a.step]) : null;
    }
    return null;
  }, [focusKey, normalizedLoops, artifacts]);

  const handleStepKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>, idx: number) => {
    if (steps.length === 0) return;
    let targetIdx: number | null = null;
    if (e.key === "ArrowRight" || e.key === "ArrowDown") {
      targetIdx = (idx + 1) % steps.length;
    } else if (e.key === "ArrowLeft" || e.key === "ArrowUp") {
      targetIdx = (idx - 1 + steps.length) % steps.length;
    } else if (e.key === "Home") {
      targetIdx = 0;
    } else if (e.key === "End") {
      targetIdx = steps.length - 1;
    }
    if (targetIdx !== null) {
      e.preventDefault();
      stepRefs.current[targetIdx]?.focus();
    }
  };

  const statusTextOf = (status: LoopStepStatus) => {
    if (status === "done") return text.statusDone;
    if (status === "running") return text.statusRunning;
    if (status === "failed") return text.statusFailed;
    return text.statusQueued;
  };

  const statusIconOf = (status: LoopStepStatus) => {
    if (status === "done") return <CheckCircle2 size={13} aria-hidden="true" />;
    if (status === "running") return <Loader2 size={13} className="aui-agent-loop-spin" aria-hidden="true" />;
    if (status === "failed") return <AlertCircle size={13} aria-hidden="true" />;
    return <Clock size={13} aria-hidden="true" />;
  };

  // Resolve currently selected entity
  const selectedStep = selectedKey?.startsWith("step:")
    ? steps.find((s) => s.id === selectedKey.slice(5)) ?? null
    : null;
  const selectedLoop = selectedKey?.startsWith("loop:")
    ? normalizedLoops.find((l) => l.key === selectedKey) ?? null
    : null;
  const selectedArtifact = selectedKey?.startsWith("artifact:")
    ? artifacts.find((a) => a.id === selectedKey.slice(9)) ?? null
    : null;

  const arcSvgHeight = Math.max(46, 26 + normalizedLoops.length * 16);

  return (
    <section
      className={`aui-agent-loop${stacked ? " is-stacked" : ""}${className ? ` ${className}` : ""}`}
      style={style}
      aria-label={title ?? text.title}
    >
      <style>{STYLES}</style>
      <div className="aui-agent-loop-sr" role="status" aria-live="polite">
        {overallStatus.label}
      </div>

      <header className="aui-agent-loop-header">
        <div className="aui-agent-loop-heading">
          <span className="aui-agent-loop-logo" aria-hidden="true">
            {logo ?? <Sparkles size={14} />}
          </span>
          <h3 className="aui-agent-loop-title">{title ?? text.title}</h3>
          {subtitle ? <span className="aui-agent-loop-subtitle">{subtitle}</span> : null}
        </div>

        <div className="aui-agent-loop-badges">
          <span className={`aui-agent-loop-pill is-${overallStatus.tone}`}>
            {statusIconOf(overallStatus.tone)}
            <span>{overallStatus.label}</span>
          </span>
          <span className="aui-agent-loop-pill">
            {text.iterationPrefix} #{resolvedIteration}
          </span>
          {totalReworks > 0 ? (
            <span className="aui-agent-loop-pill">
              <RotateCcw size={12} aria-hidden="true" />
              <span>
                {totalReworks}
                {text.reworkTotalSuffix}
              </span>
            </span>
          ) : null}
        </div>
      </header>

      {steps.length === 0 ? (
        <div className="aui-agent-loop-empty">
          <RotateCcw size={20} aria-hidden="true" />
          <div className="aui-agent-loop-empty-title">{text.emptyTitle}</div>
          <div className="aui-agent-loop-empty-desc">{text.emptyDescription}</div>
        </div>
      ) : (
        <div
          className="aui-agent-loop-stage"
          style={{ "--_step-count": steps.length } as CSSProperties}
        >
          {/* Fixed Pipeline Step Cards */}
          <div className="aui-agent-loop-row" role="list" style={steps.length > 6 ? { gridTemplateColumns: "repeat(auto-fit, minmax(112px, 1fr))" } : undefined}>
            {steps.map((step, idx) => {
              const key = `step:${step.id}`;
              const isSelected = selectedKey === key;
              const isDimmed = activeStepIds !== null && !activeStepIds.has(step.id);
              const agentColor =
                step.agent?.color ?? AGENT_PALETTE[idx % AGENT_PALETTE.length];
              const tokenStr = formatLoopTokens(step.tokens);
              const timeStr = isFiniteNum(step.time) ? formatTime(step.time) : "";
              const runs = stepRunCounts.get(step.id) ?? 0;
              const ariaParts = [
                `${idx + 1}/${steps.length} ${step.label}`,
                statusTextOf(step.status),
                step.model,
                step.summary,
                timeStr,
                tokenStr ? `${tokenStr} tokens` : "",
                runs > 1 ? `${runs}${text.timesSuffix}` : "",
              ].filter(Boolean);

              const validProgress =
                step.status === "running" && isFiniteNum(step.progress)
                  ? Math.max(0, Math.min(1, step.progress))
                  : null;

              return (
                <div key={step.id} className="aui-agent-loop-step-wrap" role="listitem">
                  <button
                    ref={(el) => {
                      stepRefs.current[idx] = el;
                      registerTrigger(key, el);
                    }}
                    type="button"
                    className={`aui-agent-loop-step is-${step.status}${isSelected ? " is-selected" : ""}${isDimmed ? " is-dimmed" : ""}`}
                    aria-expanded={isSelected}
                    aria-label={ariaParts.join(", ")}
                    onClick={(e) => selectByKey(key, e.detail === 0)}
                    onKeyDown={(e) => handleStepKeyDown(e, idx)}
                    onMouseEnter={() => setHoveredKey(key)}
                    onMouseLeave={() => setHoveredKey((prev) => (prev === key ? null : prev))}
                  >
                    <div className="aui-agent-loop-step-line1">
                      <span className="aui-agent-loop-step-name">
                        <AgentPixelMark
                          seed={step.agent?.id || step.id}
                          color={agentColor}
                          twinkle={step.status === "running"}
                        />
                        <span>{step.label}</span>
                      </span>
                      <span className={`aui-agent-loop-step-status is-${step.status}`}>
                        {step.logo ? step.logo : null}
                        {statusIconOf(step.status)}
                      </span>
                    </div>

                    <div className="aui-agent-loop-step-line2" title={step.summary || step.model || ""}>
                      {step.summary || step.model || statusTextOf(step.status)}
                    </div>

                    {(tokenStr || timeStr || isFiniteNum(step.runs) || (step.tools && step.tools.length > 0)) ? (
                      <div className="aui-agent-loop-step-line3">
                        <span className="aui-agent-loop-step-meta">
                          {tokenStr ? <span>{tokenStr}</span> : timeStr ? <span>{timeStr}</span> : null}
                          {(isFiniteNum(step.runs) ? runs > 1 : Boolean(tokenStr || timeStr) && runs > 1) ? (
                            <span>{(tokenStr || timeStr) ? `· ${runs}×` : `${runs}×`}</span>
                          ) : null}
                        </span>
                        {step.tools && step.tools.length > 0 ? (
                          <span className="aui-agent-loop-step-tools">
                            {step.tools.slice(0, 2).map((tool) => (
                              <span key={tool.name} className="aui-agent-loop-tool-chip" title={tool.name}>
                                {tool.logo ?? <Wrench size={9} aria-hidden="true" />}
                                <span>{tool.name}</span>
                              </span>
                            ))}
                          </span>
                        ) : null}
                      </div>
                    ) : null}

                    {step.status === "running" ? (
                      <div className="aui-agent-loop-progress" aria-hidden="true">
                        <div
                          className={`aui-agent-loop-progress-bar${validProgress === null ? " is-indeterminate" : ""}`}
                          style={validProgress !== null ? { width: `${Math.round(validProgress * 100)}%` } : undefined}
                        />
                      </div>
                    ) : null}
                  </button>

                  {idx < steps.length - 1 ? (
                    <span className="aui-agent-loop-step-arrow" aria-hidden="true">
                      <ChevronRight size={14} />
                    </span>
                  ) : null}
                </div>
              );
            })}
          </div>

          {/* Backward Rework Arcs SVG + Count Badges */}
          {normalizedLoops.length > 0 ? (
            <div ref={arcsWrapRef} className="aui-agent-loop-arcs-wrap">
              <svg
                className="aui-agent-loop-arcs-svg"
                viewBox={`0 0 ${arcSvgWidth} ${arcSvgHeight}`}
                aria-hidden="true"
                style={{ "--_arc-h": `${arcSvgHeight}px` } as CSSProperties}
              >
                <defs>
                  <marker
                    id={`aui-loop-arrow-${uid}`}
                    viewBox="0 0 10 10"
                    refX="6"
                    refY="5"
                    markerWidth="6"
                    markerHeight="6"
                    orient="auto"
                  >
                    <path d="M 0 1.5 L 8 5 L 0 8.5 z" fill="currentColor" />
                  </marker>
                </defs>
                {normalizedLoops.map((item, idx) => {
                  const n = Math.max(1, steps.length);
                  const xFrom = ((item.fromIndex + 0.5) / n) * arcSvgWidth;
                  const xTo = ((item.toIndex + 0.5) / n) * arcSvgWidth;
                  const peakY = Math.min(arcSvgHeight - 6, 22 + idx * 15);
                  const d =
                    item.fromIndex === item.toIndex
                      ? `M ${xFrom + 18} 6 C ${xFrom + 44} ${peakY}, ${xTo - 44} ${peakY}, ${xTo - 18} 6`
                      : `M ${xFrom} 5 C ${xFrom} ${peakY}, ${xTo} ${peakY}, ${xTo} 6`;
                  const isActive =
                    focusKey === item.key ||
                    (focusKey?.startsWith("step:") &&
                      (focusKey.slice(5) === item.fromStep.id || focusKey.slice(5) === item.toStep.id));

                  return (
                    <g key={item.key} style={{ color: "var(--_accent)" }}>
                      <path
                        d={d}
                        className={`aui-agent-loop-arc-path ${item.count > 0 ? "is-fired" : "is-possible"}${isActive ? " is-active" : ""}`}
                        markerEnd={`url(#aui-loop-arrow-${uid})`}
                      />
                      {item.count > 0 && anyStepRunning ? <path d={d} className="aui-agent-loop-arc-spark" /> : null}
                    </g>
                  );
                })}
              </svg>

              <div className="aui-agent-loop-arc-list" role="group" aria-label={text.reworkListTitle}>
                {normalizedLoops.map((item) => {
                  const isSelected = selectedKey === item.key;
                  const isDimmed =
                    focusKey !== null &&
                    focusKey !== item.key &&
                    !(
                      focusKey.startsWith("step:") &&
                      (focusKey.slice(5) === item.fromStep.id || focusKey.slice(5) === item.toStep.id)
                    );
                  const routeText = `${item.fromStep.label} ${text.backTo} ${item.toStep.label}`;
                  const countBadge = item.count > 0 ? `${item.count}×` : text.possiblePath;
                  const ariaLabel = `${item.loop.label ? `${item.loop.label}: ` : ""}${item.fromStep.label} ${text.backTo} ${item.toStep.label}, ${item.count}${text.timesSuffix}`;

                  return (
                    <button
                      key={item.key}
                      ref={(el) => registerTrigger(item.key, el)}
                      type="button"
                      className={`aui-agent-loop-arc-btn${item.count === 0 ? " is-possible" : ""}${isSelected ? " is-selected" : ""}${isDimmed ? " is-dimmed" : ""}`}
                      aria-expanded={isSelected}
                      aria-label={ariaLabel}
                      onClick={(e) => selectByKey(item.key, e.detail === 0)}
                      onMouseEnter={() => setHoveredKey(item.key)}
                      onMouseLeave={() => setHoveredKey((prev) => (prev === item.key ? null : prev))}
                    >
                      <RotateCcw size={13} aria-hidden="true" />
                      <span>{routeText}</span>
                      {item.loop.label ? (
                        <span style={{ color: "var(--_muted)", fontWeight: 500 }}>
                          ({item.loop.label})
                        </span>
                      ) : null}
                      <span className="aui-agent-loop-arc-count">{countBadge}</span>
                    </button>
                  );
                })}
              </div>
            </div>
          ) : null}
        </div>
      )}

      {/* Detail Card for Selected Step / Loop / Artifact */}
      {selectedStep ? (
        <div className="aui-agent-loop-detail" role="region" aria-label={selectedStep.label}>
          <div className="aui-agent-loop-detail-head">
            <div>
              <h4 className="aui-agent-loop-detail-title">
                <Cpu size={15} aria-hidden="true" />
                <span>{selectedStep.label}</span>
                <span className={`aui-agent-loop-pill is-${selectedStep.status}`}>
                  {statusTextOf(selectedStep.status)}
                </span>
              </h4>
              {selectedStep.summary ? (
                <p style={{ margin: "6px 0 0", fontSize: 13, color: "var(--_fg-dim)" }}>
                  {selectedStep.summary}
                </p>
              ) : null}
            </div>
            <button
              ref={closeBtnRef}
              type="button"
              className="aui-agent-loop-close"
              aria-label={text.closeDetail}
              onClick={closeSelection}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </div>

          <div className="aui-agent-loop-kv">
            {selectedStep.model ? (
              <span>
                {text.stepModel}: <strong>{selectedStep.model}</strong>
              </span>
            ) : null}
            {isFiniteNum(selectedStep.time) ? (
              <span>
                {text.stepTime}: <strong>{formatTime(selectedStep.time)}</strong>
              </span>
            ) : null}
            {formatLoopTokens(selectedStep.tokens) ? (
              <span>
                {text.stepTokens}: <strong>{formatLoopTokens(selectedStep.tokens)}</strong>
              </span>
            ) : null}
            {selectedStep.runs !== null && <span>
              {text.stepRuns}: <strong>{stepRunCounts.get(selectedStep.id) ?? 1}×</strong>
            </span>}
          </div>

          {selectedStep.tools && selectedStep.tools.length > 0 ? (
            <div className="aui-agent-loop-kv">
              <span>{text.toolsTitle}:</span>
              {selectedStep.tools.map((tool) => (
                <strong key={tool.name}>{tool.name}</strong>
              ))}
            </div>
          ) : null}
        </div>
      ) : null}

      {selectedLoop ? (
        <div className="aui-agent-loop-detail" role="region" aria-label={text.reasonsTitle}>
          <div className="aui-agent-loop-detail-head">
            <div>
              <h4 className="aui-agent-loop-detail-title">
                <RotateCcw size={15} aria-hidden="true" />
                <span>
                  {selectedLoop.fromStep.label} {text.backTo} {selectedLoop.toStep.label} · {selectedLoop.count}×
                </span>
                {selectedLoop.loop.label ? (
                  <span className="aui-agent-loop-pill">{selectedLoop.loop.label}</span>
                ) : null}
              </h4>
            </div>
            <button
              ref={closeBtnRef}
              type="button"
              className="aui-agent-loop-close"
              aria-label={text.closeDetail}
              onClick={closeSelection}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </div>

          <div className="aui-agent-loop-section-label">{text.reasonsTitle}</div>
          {selectedLoop.reasons.length > 0 ? (
            <ul className="aui-agent-loop-reasons">
              {selectedLoop.reasons.map((reason, idx) => (
                <li key={idx}>{reason}</li>
              ))}
            </ul>
          ) : (
            <div style={{ fontSize: 12.5, color: "var(--_muted)" }}>{text.noReasons}</div>
          )}
        </div>
      ) : null}

      {selectedArtifact ? (
        <div className="aui-agent-loop-detail" role="region" aria-label={selectedArtifact.title}>
          <div className="aui-agent-loop-detail-head">
            <div>
              <h4 className="aui-agent-loop-detail-title">
                {selectedArtifact.kind === "screenshot" ? (
                  <ImageIcon size={15} aria-hidden="true" />
                ) : (
                  <FileTerminal size={15} aria-hidden="true" />
                )}
                <span>{selectedArtifact.title}</span>
                {selectedArtifact.status ? (
                  <span
                    className={`aui-agent-loop-pill ${selectedArtifact.status === "fail" ? "is-failed" : selectedArtifact.status === "pass" ? "is-done" : ""}`}
                  >
                    {selectedArtifact.status === "fail"
                      ? text.statusFail
                      : selectedArtifact.status === "pass"
                        ? text.statusPass
                        : selectedArtifact.status}
                  </span>
                ) : null}
              </h4>
              {selectedArtifact.meta ? (
                <div style={{ marginTop: 4, fontSize: 12, color: "var(--_muted)" }}>
                  {selectedArtifact.meta}
                </div>
              ) : null}
            </div>
            <button
              ref={closeBtnRef}
              type="button"
              className="aui-agent-loop-close"
              aria-label={text.closeDetail}
              onClick={closeSelection}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </div>

          {selectedArtifact.preview ? <div>{selectedArtifact.preview}</div> : null}
          {selectedArtifact.lines && selectedArtifact.lines.length > 0 ? (
            <pre className="aui-agent-loop-log">{selectedArtifact.lines.join("\n")}</pre>
          ) : null}
        </div>
      ) : null}

      {/* Step Artifacts */}
      {artifacts.length > 0 ? (
        <div className="aui-agent-loop-artifacts-section">
          <div className="aui-agent-loop-section-label">{text.artifactsTitle}</div>
          <div className="aui-agent-loop-artifacts">
            {artifacts.map((art) => {
              const key = `artifact:${art.id}`;
              const isSelected = selectedKey === key;
              const isDimmed =
                activeStepIds !== null && art.step !== undefined && !activeStepIds.has(art.step);
              const linkedStep = steps.find((s) => s.id === art.step);

              return (
                <button
                  key={art.id}
                  ref={(el) => registerTrigger(key, el)}
                  type="button"
                  className={`aui-agent-loop-artifact${isSelected ? " is-selected" : ""}${isDimmed ? " is-dimmed" : ""}`}
                  aria-expanded={isSelected}
                  onClick={(e) => selectByKey(key, e.detail === 0)}
                  onMouseEnter={() => setHoveredKey(key)}
                  onMouseLeave={() => setHoveredKey((prev) => (prev === key ? null : prev))}
                >
                  <div className="aui-agent-loop-artifact-top">
                    <span className="aui-agent-loop-artifact-title" style={{ display: "inline-flex", alignItems: "center", gap: 5, minWidth: 0 }}>
                      {art.logo ??
                        (art.kind === "screenshot" ? (
                          <ImageIcon size={13} aria-hidden="true" />
                        ) : (
                          <FileTerminal size={13} aria-hidden="true" />
                        ))}
                      <span style={{ overflow: "hidden", textOverflow: "ellipsis" }}>{art.title}</span>
                    </span>
                  </div>
                  <div className="aui-agent-loop-artifact-sub">
                    <span>
                      {linkedStep ? linkedStep.label : art.kind === "screenshot" ? text.kindScreenshot : text.kindLog}
                    </span>
                    {art.status ? (
                      <span
                        style={{
                          fontWeight: 600,
                          color:
                            art.status === "fail"
                              ? "var(--_err)"
                              : art.status === "pass"
                                ? "var(--_ok)"
                                : "var(--_muted)",
                        }}
                      >
                        {art.status === "fail" ? text.statusFail : art.status === "pass" ? text.statusPass : art.status}
                      </span>
                    ) : null}
                  </div>
                </button>
              );
            })}
          </div>
        </div>
      ) : null}

      {children ? <div>{children}</div> : null}
    </section>
  );
}

const DEFAULT_DEMO_STEPS: LoopStep[] = [
  {
    id: "plan",
    label: "Plan",
    status: "done",
    model: "claude-opus-4-6",
    summary: "결제 쿠폰 검증을 4개 패치 단위로 분해",
    time: 48_000,
    tokens: 14_800,
    tools: [{ name: "issue-tracker" }, { name: "repo-map" }],
  },
  {
    id: "build",
    label: "Build",
    status: "running",
    model: "gpt-5.2-codex",
    summary: "모바일 하단 결제 버튼 겹침 및 반올림 오차 수정",
    time: 184_000,
    tokens: 62_400,
    progress: 0.68,
    tools: [{ name: "worktree" }, { name: "vitest" }],
  },
  {
    id: "qa",
    label: "QA",
    status: "queued",
    model: "gemini-3-pro",
    summary: "4개 뷰포트 레이아웃·터치 타깃 스모크 검증",
    time: 95_000,
    tokens: 28_100,
    tools: [{ name: "viewport-audit" }],
  },
  {
    id: "review",
    label: "Review",
    status: "queued",
    model: "claude-sonnet-4-6",
    summary: "교차 모델 코드 리뷰 및 계약 준수 확인",
    time: 41_000,
    tokens: 19_200,
  },
  {
    id: "security",
    label: "Security",
    status: "queued",
    model: "claude-haiku-4-5",
    summary: "시크릿 노출 및 의존성 경계 정적 검사",
  },
];

const DEFAULT_DEMO_LOOPS: LoopBack[] = [
  {
    id: "loop-qa-build",
    from: "qa",
    to: "build",
    count: 2,
    label: "뷰포트 검증 실패",
    reasons: [
      "375px 모바일 화면에서 하단 결제 요약 바가 푸터와 6px 겹침",
      "할인 쿠폰 중복 적용 시 합계 반올림 1원 오차 발생",
    ],
  },
  {
    id: "loop-review-build",
    from: "review",
    to: "build",
    count: 1,
    label: "코드 리뷰 보완",
    reasons: ["외부 입력 경계 검증을 컨트롤러 진입점 한 곳으로 통합 요청"],
  },
  {
    id: "loop-sec-build",
    from: "security",
    to: "build",
    count: 0,
    label: "보안 게이트",
  },
];

const DEFAULT_DEMO_ARTIFACTS: LoopArtifact[] = [
  {
    id: "art-shot-mobile",
    kind: "screenshot",
    step: "qa",
    title: "Checkout · 402px",
    status: "fail",
    meta: "phone 프로필 · 다크 테마 레이아웃 스냅샷",
    lines: ["[viewport-audit] phone 402×874: footer overlap detected (-6px)", "action: routed back to Build"],
  },
  {
    id: "art-log-build",
    kind: "log",
    step: "build",
    title: "Build & Vitest 로그",
    status: "pass",
    meta: "worktree clean · 38 tests passed",
    lines: [
      "$ npm run typecheck && npx vitest run",
      "✓ tests/checkout-rounding.test.ts (14 tests) 29ms",
      "✓ built in 2.41s",
    ],
  },
  {
    id: "art-log-review",
    kind: "log",
    step: "review",
    title: "교차 리뷰 요약",
    status: "info",
    meta: "Review → Build · 1회 반영 완료",
    lines: ["verdict: approve after boundary validation cleanup"],
  },
];

export function AgentLoopDemo({ variant, state }: AgentLoopDemoProps = {}) {
  const mode = state ?? variant ?? "default";

  if (mode === "empty") {
    return <AgentLoop title="신규 실행 대기 루프" subtitle="agentdesk · lane-idle" steps={[]} />;
  }

  if (mode === "error") {
    const errorSteps: LoopStep[] = [
      {
        id: "plan",
        label: "Plan",
        status: "done",
        model: "claude-opus-4-6",
        summary: "마이그레이션 실행 계획 수립 완료",
        time: 32_000,
        tokens: 11_200,
      },
      {
        id: "build",
        label: "Build",
        status: "done",
        model: "gpt-5.2-codex",
        summary: "배치 워커 쿼리 인덱스 패치 작성",
        time: 210_000,
        tokens: 84_500,
        tools: [{ name: "sql-check" }],
      },
      {
        id: "qa",
        label: "QA",
        status: "done",
        model: "gemini-3-pro",
        summary: "통합 테스트 통과",
        time: 74_000,
        tokens: 22_000,
      },
      {
        id: "security",
        label: "Security",
        status: "failed",
        model: "claude-sonnet-4-6",
        summary: "읽기 전용 트랜잭션 경계 위반 감지 (재시도 한도 도달)",
        time: 29_000,
        tokens: 15_900,
        tools: [{ name: "policy-gate" }],
      },
    ];
    const errorLoops: LoopBack[] = [
      {
        id: "err-sec-build",
        from: "security",
        to: "build",
        count: 3,
        label: "권한 경계 위반",
        reasons: [
          "리포트 전용 커넥션에서 쓰기 락 요청 감지",
          "환경 변수 직접 참조 대신 시크릿 브리지 주입 필요",
          "최대 자동 재작업 한도(3회) 도달로 수동 승인 대기 전환",
        ],
      },
    ];
    const errorArtifacts: LoopArtifact[] = [
      {
        id: "err-log-gate",
        kind: "log",
        step: "security",
        title: "Policy Gate 위반 리포트",
        status: "fail",
        meta: "exit code 2 · readonly_tx_guard",
        lines: [
          "ERROR [policy-gate]: write statement found in reporting transaction",
          "  at worker/report_sync.ts:88:13",
          "HALT: max rework count (3) reached.",
        ],
      },
    ];
    return (
      <AgentLoop
        title="보안 게이트 중단 루프"
        subtitle="adk-core · fix/report-tx"
        steps={errorSteps}
        loops={errorLoops}
        artifacts={errorArtifacts}
        defaultSelectedId="err-sec-build"
      />
    );
  }

  if (mode === "long") {
    const longSteps: LoopStep[] = [
      {
        id: "spec",
        label: "Spec",
        status: "done",
        model: "claude-opus-4-6",
        summary: "공개 MIT 명세 대조 및 다국어/긴식별자(super_long_identifier_token_boundary_v2) 경계 확정",
        time: 54_000,
        tokens: 19_400,
        tools: [{ name: "spec-reader" }],
      },
      {
        id: "build",
        label: "Build",
        status: "done",
        model: "gpt-5.2-codex",
        summary: "클린룸 단일 파일 컴포넌트 3종 및 컨테이너 반응형 구현",
        time: 312_000,
        tokens: 148_200,
        tools: [{ name: "worktree" }, { name: "tsc" }, { name: "vitest" }],
      },
      {
        id: "qa",
        label: "QA",
        status: "done",
        model: "gemini-3-pro",
        summary: "402px 모바일 뷰포트 및 44×44px 터치 타깃 전수 측정",
        time: 128_000,
        tokens: 44_600,
        tools: [{ name: "audit" }],
      },
      {
        id: "review",
        label: "Review",
        status: "running",
        model: "claude-sonnet-4-6",
        summary: "다크 테마 대비율 및 키보드 접근성 최종 교차 점검 진행 중",
        time: 67_000,
        tokens: 31_500,
        progress: 0.82,
        tools: [{ name: "a11y-check" }],
      },
      {
        id: "security",
        label: "Security",
        status: "queued",
        model: "claude-haiku-4-5",
        summary: "클린룸 라이선스·외부 에셋 참조 0건 검증",
      },
      {
        id: "ship",
        label: "Ship",
        status: "queued",
        model: "gpt-5.2-codex",
        summary: "메인 레지스트리 병합 준비",
      },
    ];
    const longLoops: LoopBack[] = [
      {
        id: "l-qa-build",
        from: "qa",
        to: "build",
        count: 2,
        label: "터치 영역 보정",
        reasons: [
          "필터 칩 높이를 36px에서 44px로 상향 조정",
          "좁은 컨테이너(<560px)에서 세로 스택 전환 임계값 정밀화",
        ],
      },
      {
        id: "l-review-build",
        from: "review",
        to: "build",
        count: 2,
        label: "토큰 폴백 보완",
        reasons: [
          "브리지 미적용 환경에서 다크 모드 로컬 변수 폴백 우선순위 정리",
          "Esc 입력 시 원래 트리거 버튼으로 초점 복귀 추가",
        ],
      },
      {
        id: "l-review-qa",
        from: "review",
        to: "qa",
        count: 1,
        label: "재측정 요청",
        reasons: ["바텀시트 safe-area 패딩 재검증"],
      },
    ];
    return (
      <AgentLoop
        title="대규모 릴리스 검증 파이프라인"
        subtitle="agentdesk-ui-kit · release/r3-cleanroom-execution-traces"
        steps={longSteps}
        loops={longLoops}
        artifacts={DEFAULT_DEMO_ARTIFACTS}
      />
    );
  }

  return (
    <AgentLoop
      title="에이전트 실행 루프"
      subtitle="shop-web · feat/coupon-checkout"
      steps={DEFAULT_DEMO_STEPS}
      loops={DEFAULT_DEMO_LOOPS}
      artifacts={DEFAULT_DEMO_ARTIFACTS}
    />
  );
}

export default AgentLoop;
