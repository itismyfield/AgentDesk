"use client";
// Clean-room Agent Flame Graph component from public agent-flame-graph-clean specification.
// Single-file zero-external-dep implementation (react + lucide-react only). No affectUI Pro source, registry, or brand logos used.

import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react";
import {
  AlertCircle,
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  ChevronRight,
  Cpu,
  Flame,
  Maximize2,
  Minimize2,
  RotateCcw,
  Search,
  Wrench,
  X,
} from "lucide-react";

export type FlameNodeKind = "agent" | "llm" | "tool";
export type FlameNodeStatus = "queued" | "running" | "done" | "failed";
export type FlameMetric = "time" | "tokens" | "cost";

export interface FlameNode {
  id: string;
  name: string;
  kind: FlameNodeKind;
  start: number;
  end?: number;
  status?: FlameNodeStatus;
  tokens?: number;
  cost?: number;
  model?: string;
  tool?: string;
  detail?: string;
  error?: string;
  icon?: ReactNode;
  color?: string;
  children?: FlameNode[];
}

export interface ComputedFlameSpan {
  id: string;
  node: FlameNode;
  depth: number;
  parentId: string | null;
  ancestors: string[];
  childIds: string[];
  start: number;
  end: number;
  duration: number;
  ownTokens: number;
  totalTokens: number;
  ownCost: number;
  totalCost: number;
}

export interface FlameHierarchy {
  byId: Map<string, ComputedFlameSpan>;
  order: string[];
  maxDepth: number;
  rootId: string;
}

export interface FlameLayoutBox {
  id: string;
  row: number;
  leftPct: number;
  widthPct: number;
  shareOfRoot: number;
  isContextAncestor: boolean;
}

export interface AgentFlameGraphLabels {
  title: string;
  rootLabel: string;
  metricGroupAria: string;
  metricTime: string;
  metricTokens: string;
  metricCost: string;
  searchPlaceholder: string;
  searchAria: string;
  clearSearch: string;
  breadcrumbAria: string;
  zoomIn: string;
  zoomOut: string;
  resetZoom: string;
  retry: string;
  navParent: string;
  navChild: string;
  navPrev: string;
  navNext: string;
  explorerTitle: string;
  kindAgent: string;
  kindLlm: string;
  kindTool: string;
  statusRunning: string;
  statusDone: string;
  statusFailed: string;
  statusQueued: string;
  emptyTitle: string;
  emptyDescription: string;
  matchesSuffix: string;
  sharePrefix: string;
  ownLabel: string;
  totalLabel: string;
  modelLabel: string;
  toolLabel: string;
}

export interface AgentFlameGraphProps {
  root?: FlameNode | null;
  title?: string;
  rootLabel?: string;
  now?: number;
  startedAt?: number;
  metric?: FlameMetric;
  defaultMetric?: FlameMetric;
  onMetricChange?: (metric: FlameMetric) => void;
  zoomId?: string | null;
  defaultZoomId?: string | null;
  onZoomChange?: (id: string | null) => void;
  selectedId?: string | null;
  defaultSelectedId?: string | null;
  onSelectedChange?: (id: string | null, node?: FlameNode) => void;
  query?: string;
  defaultQuery?: string;
  onQueryChange?: (query: string) => void;
  onRetry?: (block: FlameNode) => void;
  formatCost?: (amount: number) => string;
  labels?: Partial<AgentFlameGraphLabels>;
  className?: string;
  style?: CSSProperties;
}

export interface AgentFlameGraphDemoProps {
  variant?: string;
  state?: string;
}

const DEFAULT_LABELS: AgentFlameGraphLabels = {
  title: "에이전트 플레임 그래프",
  rootLabel: "전체 실행",
  metricGroupAria: "플레임 폭 기준 메트릭",
  metricTime: "시간",
  metricTokens: "토큰",
  metricCost: "비용",
  searchPlaceholder: "스팬, 모델, 도구, 상세 검색…",
  searchAria: "플레임 스팬 검색",
  clearSearch: "검색어 지우기",
  breadcrumbAria: "플레임 줌 경로",
  zoomIn: "이 스팬 확대",
  zoomOut: "상위로 축소",
  resetZoom: "전체 보기",
  retry: "실패 스팬 재시도",
  navParent: "상위 스팬",
  navChild: "하위 스팬",
  navPrev: "이전 스팬",
  navNext: "다음 스팬",
  explorerTitle: "스팬 탐색 목록",
  kindAgent: "에이전트",
  kindLlm: "LLM",
  kindTool: "도구",
  statusRunning: "실행 중",
  statusDone: "완료",
  statusFailed: "실패",
  statusQueued: "대기",
  emptyTitle: "플레임 그래프 데이터가 없습니다",
  emptyDescription: "오케스트레이터와 서브에이전트 실행이 기록되면 호출 스택 폭이 여기에 그려집니다.",
  matchesSuffix: "건 일치",
  sharePrefix: "점유율",
  ownLabel: "자체",
  totalLabel: "합산",
  modelLabel: "모델",
  toolLabel: "도구",
};

const AGENT_COLORS = ["#64748b", "#475569", "#52525b", "#4b5563"];

const isFiniteNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const safeNonNeg = (v: unknown): number => (isFiniteNum(v) && v > 0 ? v : 0);

export function defaultFormatFlameCost(amount: number): string {
  const v = safeNonNeg(amount);
  if (v === 0) return "$0.00";
  if (v < 0.01) return `$${v.toFixed(4)}`;
  return `$${v.toFixed(2)}`;
}

export function formatFlameTime(ms: number): string {
  const v = safeNonNeg(ms);
  if (v < 1000) return `${Math.round(v)}ms`;
  if (v < 60_000) return `${(v / 1000).toFixed(v < 10_000 ? 2 : 1).replace(/\.0+$/, "")}s`;
  const mins = Math.floor(v / 60_000);
  const secs = Math.round((v % 60_000) / 1000);
  return `${mins}m ${String(secs).padStart(2, "0")}s`;
}

export function formatFlameTokens(tokens: number): string {
  const v = safeNonNeg(tokens);
  if (v === 0) return "0";
  if (v < 1000) return String(Math.round(v));
  if (v < 1_000_000) return `${(v / 1000).toFixed(v < 10_000 ? 1 : 0).replace(/\.0$/, "")}K`;
  return `${(v / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
}

export function metricValueOf(span: ComputedFlameSpan, metric: FlameMetric): number {
  if (metric === "tokens") return span.totalTokens;
  if (metric === "cost") return span.totalCost;
  return span.duration;
}

export function buildFlameHierarchy(root: FlameNode, now?: number): FlameHierarchy {
  const byId = new Map<string, ComputedFlameSpan>();
  const order: string[] = [];
  let maxDepth = 0;

  const walk = (node: FlameNode, depth: number, ancestors: string[]): ComputedFlameSpan => {
    maxDepth = Math.max(maxDepth, depth);
    const id = node.id;
    order.push(id);

    const start = safeNonNeg(node.start);
    const ownTokens = safeNonNeg(node.tokens);
    const ownCost = safeNonNeg(node.cost);

    const span: ComputedFlameSpan = {
      id,
      node,
      depth,
      parentId: ancestors.length > 0 ? ancestors[ancestors.length - 1] : null,
      ancestors,
      childIds: [],
      start,
      end: start,
      duration: 0,
      ownTokens,
      totalTokens: ownTokens,
      ownCost,
      totalCost: ownCost,
    };
    byId.set(id, span);

    let maxChildEnd = start;
    for (const child of node.children ?? []) {
      if (!child || !child.id || byId.has(child.id)) continue;
      const sub = walk(child, depth + 1, [...ancestors, id]);
      span.childIds.push(child.id);
      span.totalTokens += sub.totalTokens;
      span.totalCost += sub.totalCost;
      maxChildEnd = Math.max(maxChildEnd, sub.end);
    }

    let end = start;
    if (isFiniteNum(node.end)) {
      end = Math.max(start, node.end);
    } else if (node.status === "running" && isFiniteNum(now)) {
      end = Math.max(start, maxChildEnd, now);
    } else {
      end = Math.max(start, maxChildEnd);
    }
    span.end = end;
    span.duration = Math.max(0, end - start);
    return span;
  };

  walk(root, 0, []);
  return { byId, order, maxDepth, rootId: root.id };
}

export function computeFlameSearchSummary(
  hierarchy: FlameHierarchy,
  query: string,
  metric: FlameMetric,
): {
  matchIds: Set<string>;
  count: number;
  shareRatio: number;
  totalMatchedValue: number;
} {
  const q = query.trim().toLowerCase();
  const matchIds = new Set<string>();
  if (!q) {
    return { matchIds, count: 0, shareRatio: 0, totalMatchedValue: 0 };
  }

  for (const id of hierarchy.order) {
    const { node } = hierarchy.byId.get(id)!;
    const fields =
      node.kind === "agent"
        ? [node.name, node.model ?? "", node.detail ?? "", node.error ?? ""]
        : [node.name, node.model ?? "", node.tool ?? "", node.detail ?? "", node.error ?? ""];
    if (fields.some((f) => f.toLowerCase().includes(q))) {
      matchIds.add(id);
    }
  }

  // Avoid double-counting descendants whose ancestor already matched
  let totalMatchedValue = 0;
  for (const id of matchIds) {
    const span = hierarchy.byId.get(id)!;
    const hasMatchingAncestor = span.ancestors.some((ancId) => matchIds.has(ancId));
    if (!hasMatchingAncestor) {
      totalMatchedValue += metricValueOf(span, metric);
    }
  }

  const rootSpan = hierarchy.byId.get(hierarchy.rootId);
  const rootVal = rootSpan ? metricValueOf(rootSpan, metric) : 0;
  const shareRatio = rootVal > 0 ? Math.min(1, Math.max(0, totalMatchedValue / rootVal)) : 0;

  return {
    matchIds,
    count: matchIds.size,
    shareRatio,
    totalMatchedValue,
  };
}

export function computeFlameLayout(
  hierarchy: FlameHierarchy,
  zoomId: string | null,
  metric: FlameMetric,
): Map<string, FlameLayoutBox> {
  const boxes = new Map<string, FlameLayoutBox>();
  const rootSpan = hierarchy.byId.get(hierarchy.rootId);
  if (!rootSpan) return boxes;

  const zoomSpan = (zoomId && hierarchy.byId.get(zoomId)) || rootSpan;
  const rootTotal = Math.max(0, metricValueOf(rootSpan, metric));

  // Context ancestors from root up to parent of zoomSpan occupy 100% width
  for (const ancId of zoomSpan.ancestors) {
    const anc = hierarchy.byId.get(ancId);
    if (!anc) continue;
    const val = metricValueOf(anc, metric);
    boxes.set(ancId, {
      id: ancId,
      row: anc.depth,
      leftPct: 0,
      widthPct: 100,
      shareOfRoot: rootTotal > 0 ? Math.min(1, val / rootTotal) : 1,
      isContextAncestor: true,
    });
  }

  // Zoomed root itself fills 100% width on its row
  const zoomVal = metricValueOf(zoomSpan, metric);
  boxes.set(zoomSpan.id, {
    id: zoomSpan.id,
    row: zoomSpan.depth,
    leftPct: 0,
    widthPct: 100,
    shareOfRoot: rootTotal > 0 ? Math.min(1, zoomVal / rootTotal) : 1,
    isContextAncestor: false,
  });

  if (metric === "time") {
    const rangeStart = zoomSpan.start;
    const rangeDuration = Math.max(1, zoomSpan.duration);

    const placeTimeChildren = (parent: ComputedFlameSpan) => {
      for (const childId of parent.childIds) {
        const child = hierarchy.byId.get(childId)!;
        const rawLeft = ((child.start - rangeStart) / rangeDuration) * 100;
        const leftPct = Math.min(99, Math.max(0, rawLeft));
        const rawWidth = (child.duration / rangeDuration) * 100;
        const widthPct = Math.min(100 - leftPct, Math.max(0.8, rawWidth));
        const val = metricValueOf(child, metric);
        boxes.set(childId, {
          id: childId,
          row: child.depth,
          leftPct,
          widthPct,
          shareOfRoot: rootTotal > 0 ? Math.min(1, val / rootTotal) : 0,
          isContextAncestor: false,
        });
        placeTimeChildren(child);
      }
    };
    placeTimeChildren(zoomSpan);
  } else {
    // Proportional stacked layout for tokens / cost
    const placeValueChildren = (
      parent: ComputedFlameSpan,
      parentLeft: number,
      parentWidth: number,
    ) => {
      if (parent.childIds.length === 0) return;
      const parentVal = metricValueOf(parent, metric);
      const childrenSum = parent.childIds.reduce(
        (acc, cid) => acc + metricValueOf(hierarchy.byId.get(cid)!, metric),
        0,
      );
      const denom = Math.max(parentVal, childrenSum);

      let cursor = parentLeft;
      parent.childIds.forEach((childId) => {
        const child = hierarchy.byId.get(childId)!;
        const cVal = metricValueOf(child, metric);
        const widthPct =
          denom > 0
            ? Math.max(0.8, (cVal / denom) * parentWidth)
            : parentWidth / Math.max(1, parent.childIds.length);
        const clampedLeft = Math.min(99.2, cursor);
        const clampedWidth = Math.min(100 - clampedLeft, widthPct);
        boxes.set(childId, {
          id: childId,
          row: child.depth,
          leftPct: clampedLeft,
          widthPct: clampedWidth,
          shareOfRoot: rootTotal > 0 ? Math.min(1, cVal / rootTotal) : 0,
          isContextAncestor: false,
        });
        placeValueChildren(child, clampedLeft, clampedWidth);
        cursor += clampedWidth;
      });
    };
    placeValueChildren(zoomSpan, 0, 100);
  }

  return boxes;
}

function hashSeed(seed: string): number {
  let h = 2166136261;
  for (let i = 0; i < seed.length; i += 1) {
    h ^= seed.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function FlamePixelMark({ seed, twinkle = false }: { seed: string; twinkle?: boolean }) {
  const bits = useMemo(() => {
    const h = hashSeed(seed || "agent");
    const grid: boolean[] = new Array(25).fill(false);
    let lit = 0;
    for (let r = 0; r < 5; r += 1) {
      for (let c = 0; c < 3; c += 1) {
        const on = ((h >>> (r * 3 + c)) & 1) === 1;
        grid[r * 5 + c] = on;
        grid[r * 5 + (4 - c)] = on;
        if (on) lit += c === 2 ? 1 : 2;
      }
    }
    if (lit < 5) {
      grid[12] = true;
      grid[7] = true;
      grid[17] = true;
      grid[11] = true;
      grid[13] = true;
    }
    return grid;
  }, [seed]);

  return (
    <svg
      className={`aui-agent-flame-graph-pixel${twinkle ? " is-twinkle" : ""}`}
      width="12"
      height="12"
      viewBox="0 0 5 5"
      aria-hidden="true"
      style={{ flexShrink: 0 }}
    >
      {bits.map((on, idx) =>
        on ? (
          <rect
            key={idx}
            x={idx % 5}
            y={Math.floor(idx / 5)}
            width="0.9"
            height="0.9"
            rx="0.16"
            fill="currentColor"
          />
        ) : null,
      )}
    </svg>
  );
}

const STYLES = `
.aui-agent-flame-graph {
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
  --_warn: var(--aui-warn, #d97706);
  --_err: var(--aui-err, #dc2626);
  --_agent-bar: #64748b;
  --_llm-bar: #4f46e5;
  --_tool-bar: #0d9488;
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
  padding: 14px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  word-break: keep-all;
  overflow-wrap: anywhere;
}

:where(.dark, [data-theme="dark"]) .aui-agent-flame-graph {
  --_bg: var(--aui-bg-2, #181f2c);
  --_surface: var(--aui-bg-1, #121823);
  --_surface-2: var(--aui-bg-3, #232c3d);
  --_fg: var(--aui-fg, #f1f5f9);
  --_fg-dim: var(--aui-fg-dim, #cbd5e1);
  --_muted: var(--aui-fg-muted, #94a3b8);
  --_faint: var(--aui-fg-faint, #64748b);
  --_line: var(--aui-line, #2d384c);
  --_line-soft: var(--aui-line-soft, #1f2838);
  --_accent: var(--aui-accent, #818cf8);
  --_accent-soft: var(--aui-accent-soft, #26294a);
  --_ok: var(--aui-ok, #34d399);
  --_warn: var(--aui-warn, #fbbf24);
  --_err: var(--aui-err, #f87171);
  --_agent-bar: #475569;
  --_llm-bar: #6366f1;
  --_tool-bar: #14b8a6;
}

.aui-agent-flame-graph *,
.aui-agent-flame-graph *::before,
.aui-agent-flame-graph *::after {
  box-sizing: border-box;
}

/* Header */
.aui-agent-flame-graph-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px 12px;
  min-width: 0;
}

.aui-agent-flame-graph-title-wrap {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.aui-agent-flame-graph-title {
  margin: 0;
  font-size: 15px;
  font-weight: 650;
  color: var(--_fg);
}

.aui-agent-flame-graph-totals {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.aui-agent-flame-graph-stat {
  display: inline-flex;
  align-items: center;
  padding: 3px 8px;
  border-radius: 999px;
  background: var(--_surface);
  border: 1px solid var(--_line);
  font-family: var(--_mono);
  font-size: 11.5px;
  color: var(--_fg-dim);
  white-space: nowrap;
}

/* Toolbar: Metric Radio Switch + 16px Search */
.aui-agent-flame-graph-toolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-agent-flame-graph-radios {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.aui-agent-flame-graph-radio {
  min-width: 56px;
  min-height: 44px;
  padding: 6px 12px;
  border-radius: var(--_radius-sm);
  border: 1px solid var(--_line);
  background: var(--_surface);
  color: var(--_fg-dim);
  font-family: inherit;
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  transition: border-color 140ms ease, background-color 140ms ease, color 140ms ease;
}

.aui-agent-flame-graph-radio[aria-checked="true"] {
  background: var(--_accent-soft);
  border-color: var(--_accent);
  color: var(--_accent);
}

.aui-agent-flame-graph-search-box {
  position: relative;
  display: flex;
  align-items: center;
  flex: 1 1 210px;
  min-width: 0;
}

.aui-agent-flame-graph-search-icon {
  position: absolute;
  left: 12px;
  color: var(--_muted);
  pointer-events: none;
}

.aui-agent-flame-graph-search {
  width: 100%;
  min-width: 44px;
  min-height: 44px;
  padding: 8px 44px 8px 36px;
  border-radius: var(--_radius-sm);
  border: 1px solid var(--_line);
  background: var(--_surface);
  color: var(--_fg);
  font-family: inherit;
  font-size: 16px;
}

.aui-agent-flame-graph-search:focus {
  outline: none;
  border-color: var(--_accent);
}

.aui-agent-flame-graph-clear {
  position: absolute;
  right: 0;
  top: 0;
  width: 44px;
  height: 44px;
  min-width: 44px;
  min-height: 44px;
  border: 0;
  background: transparent;
  color: var(--_muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.aui-agent-flame-graph-match-status {
  font-size: 12px;
  font-weight: 600;
  color: var(--_accent);
  padding: 4px 10px;
  border-radius: 8px;
  background: var(--_accent-soft);
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

/* Breadcrumb Bar (All Crumb Buttons >= 44x44px) */
.aui-agent-flame-graph-crumbs-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  min-width: 0;
}

.aui-agent-flame-graph-crumbs {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  min-width: 0;
}

.aui-agent-flame-graph-crumb {
  min-width: 44px;
  min-height: 44px;
  padding: 6px 10px;
  border-radius: var(--_radius-sm);
  border: 1px solid var(--_line);
  background: var(--_surface);
  color: var(--_fg-dim);
  font-family: inherit;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  max-width: 180px;
}

.aui-agent-flame-graph-crumb[aria-current="step"] {
  border-color: var(--_accent);
  background: var(--_accent-soft);
  color: var(--_accent);
}

.aui-agent-flame-graph-crumb-text {
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

/* Visual Flame Canvas (Non-button visual bars so narrow <44px spans never violate touch target rules) */
.aui-agent-flame-graph-canvas {
  border: 1px solid var(--_line);
  border-radius: var(--_radius-sm);
  background: var(--_surface);
  padding: 8px;
  max-height: 316px;
  overflow-y: auto;
  overflow-x: hidden;
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}

.aui-agent-flame-graph-row {
  position: relative;
  width: 100%;
  height: 28px;
  min-width: 0;
}

.aui-agent-flame-graph-bar {
  position: absolute;
  top: 0;
  bottom: 0;
  border-radius: 5px;
  padding: 0 6px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 4px;
  overflow: hidden;
  cursor: pointer;
  user-select: none;
  color: #ffffff;
  font-size: 11px;
  font-weight: 600;
  border: 1px solid rgb(255 255 255 / 16%);
  transition: left 200ms ease, width 200ms ease, opacity 150ms ease;
}

.aui-agent-flame-graph-bar.is-agent {
  background: var(--_agent-bar);
}

.aui-agent-flame-graph-bar.is-llm {
  background: var(--_llm-bar);
}

.aui-agent-flame-graph-bar.is-tool {
  background: var(--_tool-bar);
}

.aui-agent-flame-graph-bar.is-failed {
  background: var(--_err);
}

.aui-agent-flame-graph-bar.is-context {
  opacity: 0.62;
}

.aui-agent-flame-graph-bar.is-dimmed {
  opacity: 0.28;
}

.aui-agent-flame-graph-bar.is-matched {
  box-shadow: inset 0 0 0 2px #fde047;
}

.aui-agent-flame-graph-bar.is-selected {
  box-shadow: 0 0 0 2px var(--_fg);
  z-index: 2;
}

.aui-agent-flame-graph-bar.is-running::after {
  content: "";
  position: absolute;
  inset: 0;
  background: linear-gradient(90deg, transparent, rgb(255 255 255 / 22%), transparent);
  animation: aui-agent-flame-graph-sheen 1.8s linear infinite;
  pointer-events: none;
}

.aui-agent-flame-graph-bar-label {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  min-width: 0;
}

.aui-agent-flame-graph-bar-val {
  font-family: var(--_mono);
  font-size: 10px;
  opacity: 0.9;
  white-space: nowrap;
  flex-shrink: 0;
}

/* Selected Span Detail Card & >=44x44px Navigation / Zoom / Retry Controls */
.aui-agent-flame-graph-card {
  border: 1px solid var(--_line);
  border-radius: var(--_radius-sm);
  background: var(--_surface);
  padding: 12px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}

.aui-agent-flame-graph-card-top {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-agent-flame-graph-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.aui-agent-flame-graph-btn {
  min-width: 44px;
  min-height: 44px;
  padding: 6px 11px;
  border-radius: var(--_radius-sm);
  border: 1px solid var(--_line);
  background: var(--_bg);
  color: var(--_fg-dim);
  font-family: inherit;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  flex-shrink: 0;
}

.aui-agent-flame-graph-btn:hover:not(:disabled) {
  border-color: var(--_accent);
  color: var(--_fg);
}

.aui-agent-flame-graph-btn:disabled {
  opacity: 0.42;
  cursor: not-allowed;
}

.aui-agent-flame-graph-btn.is-retry {
  border-color: color-mix(in srgb, var(--_err) 55%, var(--_line));
  background: color-mix(in srgb, var(--_err) 12%, var(--_bg));
  color: var(--_err);
}

.aui-agent-flame-graph-metrics-row {
  display: flex;
  flex-wrap: wrap;
  gap: 8px 16px;
  font-size: 12px;
  color: var(--_muted);
}

.aui-agent-flame-graph-metrics-row strong {
  color: var(--_fg);
  font-family: var(--_mono);
}

.aui-agent-flame-graph-error {
  padding: 8px 10px;
  border-radius: 8px;
  background: color-mix(in srgb, var(--_err) 10%, var(--_bg));
  border: 1px solid color-mix(in srgb, var(--_err) 42%, var(--_line));
  color: var(--_err);
  font-size: 12px;
  display: flex;
  align-items: center;
  gap: 7px;
}

/* >=44x44px Accessible Span Explorer List */
.aui-agent-flame-graph-explorer {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}

.aui-agent-flame-graph-explorer-list {
  max-height: 228px;
  overflow-y: auto;
  border: 1px solid var(--_line);
  border-radius: var(--_radius-sm);
  background: var(--_bg);
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.aui-agent-flame-graph-span-btn {
  width: 100%;
  min-width: 44px;
  min-height: 44px;
  padding: 6px 10px;
  border: 0;
  border-bottom: 1px solid var(--_line-soft);
  background: transparent;
  color: var(--_fg);
  font-family: inherit;
  font-size: 12.5px;
  text-align: left;
  cursor: pointer;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-agent-flame-graph-span-btn:last-child {
  border-bottom: 0;
}

.aui-agent-flame-graph-span-btn:hover {
  background: var(--_surface);
}

.aui-agent-flame-graph-span-btn.is-selected {
  background: var(--_accent-soft);
}

.aui-agent-flame-graph-span-left {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  overflow: hidden;
}

.aui-agent-flame-graph-span-right {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-family: var(--_mono);
  font-size: 11.5px;
  color: var(--_fg-dim);
  flex-shrink: 0;
}

.aui-agent-flame-graph-empty {
  padding: 28px 16px;
  border-radius: var(--_radius-sm);
  border: 1px dashed var(--_line);
  background: var(--_surface);
  text-align: center;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
}

.aui-agent-flame-graph-radio:focus-visible,
.aui-agent-flame-graph-crumb:focus-visible,
.aui-agent-flame-graph-btn:focus-visible,
.aui-agent-flame-graph-span-btn:focus-visible,
.aui-agent-flame-graph-clear:focus-visible {
  outline: 2px solid var(--_accent);
  outline-offset: -2px;
}

.aui-agent-flame-graph-pixel.is-twinkle {
  animation: aui-agent-flame-graph-twinkle 1.5s ease-in-out infinite;
}

@container (max-width: 520px) {
  .aui-agent-flame-graph-radios {
    width: 100%;
  }
  .aui-agent-flame-graph-radio {
    flex: 1 1 0;
  }
}

@keyframes aui-agent-flame-graph-sheen {
  0% { transform: translateX(-100%); }
  100% { transform: translateX(100%); }
}

@keyframes aui-agent-flame-graph-twinkle {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.45; }
}

@media (prefers-reduced-motion: reduce) {
  .aui-agent-flame-graph *,
  .aui-agent-flame-graph *::before,
  .aui-agent-flame-graph *::after {
    animation: none !important;
    transition: none !important;
  }
}
`;

export function AgentFlameGraph({
  root,
  title,
  rootLabel,
  now: nowProp,
  startedAt,
  metric: metricProp,
  defaultMetric = "time",
  onMetricChange,
  zoomId: zoomIdProp,
  defaultZoomId = null,
  onZoomChange,
  selectedId: selectedIdProp,
  defaultSelectedId = null,
  onSelectedChange,
  query: queryProp,
  defaultQuery = "",
  onQueryChange,
  onRetry,
  formatCost = defaultFormatFlameCost,
  labels: labelOverrides,
  className,
  style,
}: AgentFlameGraphProps) {
  const text = useMemo(() => ({ ...DEFAULT_LABELS, ...labelOverrides }), [labelOverrides]);

  const [tickNow, setTickNow] = useState(() => Date.now());
  const hasRunning = useMemo(() => {
    const check = (n?: FlameNode | null): boolean => {
      if (!n) return false;
      if (n.status === "running") return true;
      return (n.children ?? []).some((c) => check(c));
    };
    return check(root);
  }, [root]);

  useEffect(() => {
    if (isFiniteNum(nowProp) || !isFiniteNum(startedAt) || !hasRunning) return;
    const timer = window.setInterval(() => setTickNow(Date.now()), 200);
    return () => window.clearInterval(timer);
  }, [nowProp, startedAt, hasRunning]);

  const resolvedNow = isFiniteNum(nowProp)
    ? Math.max(0, nowProp)
    : isFiniteNum(startedAt)
      ? Math.max(0, tickNow - startedAt)
      : undefined;

  const hierarchy = useMemo(
    () => (root ? buildFlameHierarchy(root, resolvedNow) : null),
    [root, resolvedNow],
  );

  // Metric state
  const [innerMetric, setInnerMetric] = useState<FlameMetric>(defaultMetric);
  const activeMetric = metricProp ?? innerMetric;
  const setMetric = (m: FlameMetric) => {
    if (metricProp === undefined) setInnerMetric(m);
    onMetricChange?.(m);
  };

  // Zoom state
  const [innerZoomId, setInnerZoomId] = useState<string | null>(defaultZoomId);
  const rawZoomId = zoomIdProp !== undefined ? zoomIdProp : innerZoomId;
  const activeZoomId =
    rawZoomId && hierarchy?.byId.has(rawZoomId) && rawZoomId !== hierarchy.rootId
      ? rawZoomId
      : null;

  const setZoomId = (nextId: string | null) => {
    const normalized =
      nextId && hierarchy?.byId.has(nextId) && nextId !== hierarchy.rootId ? nextId : null;
    if (zoomIdProp === undefined) setInnerZoomId(normalized);
    onZoomChange?.(normalized);
  };

  // Query state
  const [innerQuery, setInnerQuery] = useState(defaultQuery);
  const activeQuery = queryProp ?? innerQuery;
  const setQuery = (q: string) => {
    if (queryProp === undefined) setInnerQuery(q);
    onQueryChange?.(q);
  };

  // Selected span state
  const [innerSelectedId, setInnerSelectedId] = useState<string | null>(defaultSelectedId);
  const rawSelected = selectedIdProp !== undefined ? selectedIdProp : innerSelectedId;
  const effectiveSelectedId =
    (rawSelected && hierarchy?.byId.has(rawSelected) ? rawSelected : null) ??
    activeZoomId ??
    hierarchy?.rootId ??
    null;

  const selectSpan = (id: string | null) => {
    if (selectedIdProp === undefined) setInnerSelectedId(id);
    const span = id && hierarchy ? hierarchy.byId.get(id)?.node : undefined;
    onSelectedChange?.(id, span);
  };

  const metricBtnRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const spanBtnRefs = useRef<Map<string, HTMLButtonElement>>(new Map());

  const layoutBoxes = useMemo(
    () => (hierarchy ? computeFlameLayout(hierarchy, activeZoomId, activeMetric) : new Map<string, FlameLayoutBox>()),
    [hierarchy, activeZoomId, activeMetric],
  );

  const searchSummary = useMemo(
    () =>
      hierarchy
        ? computeFlameSearchSummary(hierarchy, activeQuery, activeMetric)
        : { matchIds: new Set<string>(), count: 0, shareRatio: 0, totalMatchedValue: 0 },
    [hierarchy, activeQuery, activeMetric],
  );

  // Group laid-out boxes by depth row
  const rowsData = useMemo(() => {
    if (!hierarchy) return [];
    const byRow = new Map<number, FlameLayoutBox[]>();
    for (const box of layoutBoxes.values()) {
      const list = byRow.get(box.row) ?? [];
      list.push(box);
      byRow.set(box.row, list);
    }
    return [...byRow.entries()]
      .sort((a, b) => a[0] - b[0])
      .map(([rowIdx, boxes]) => ({
        rowIdx,
        boxes: boxes.sort((a, b) => a.leftPct - b.leftPct),
      }));
  }, [hierarchy, layoutBoxes]);

  const visibleSpanOrder = useMemo(() => {
    if (!hierarchy) return [];
    return hierarchy.order.filter((id) => layoutBoxes.has(id));
  }, [hierarchy, layoutBoxes]);

  const formatMetricText = (span: ComputedFlameSpan, metric: FlameMetric): string => {
    if (metric === "tokens") return `${formatFlameTokens(span.totalTokens)} tok`;
    if (metric === "cost") return formatCost(span.totalCost);
    return formatFlameTime(span.duration);
  };

  // Breadcrumb path from root to activeZoomId
  const breadcrumbs = useMemo(() => {
    if (!hierarchy) return [];
    const targetId = activeZoomId ?? hierarchy.rootId;
    const target = hierarchy.byId.get(targetId);
    if (!target) return [];
    return [...target.ancestors, target.id].map((id, idx) => {
      const sp = hierarchy.byId.get(id)!;
      return {
        id: idx === 0 ? null : id,
        nodeId: id,
        label: idx === 0 ? rootLabel ?? text.rootLabel : sp.node.name,
        icon: sp.node.icon,
      };
    });
  }, [hierarchy, activeZoomId, rootLabel, text.rootLabel]);

  // Directional navigation helpers relative to effectiveSelectedId
  const navTargets = useMemo(() => {
    if (!hierarchy || !effectiveSelectedId) {
      return { parentId: null, childId: null, prevId: null, nextId: null };
    }
    const curr = hierarchy.byId.get(effectiveSelectedId);
    if (!curr) return { parentId: null, childId: null, prevId: null, nextId: null };
    const sameRowBoxes = rowsData.find((r) => r.rowIdx === curr.depth)?.boxes ?? [];
    const pos = sameRowBoxes.findIndex((b) => b.id === curr.node.id);
    const prevId = pos > 0 ? sameRowBoxes[pos - 1].id : null;
    const nextId = pos >= 0 && pos < sameRowBoxes.length - 1 ? sameRowBoxes[pos + 1].id : null;
    const parentId = curr.parentId && layoutBoxes.has(curr.parentId) ? curr.parentId : null;
    const childId = curr.childIds.find((cid) => layoutBoxes.has(cid)) ?? null;
    return { parentId, childId, prevId, nextId };
  }, [hierarchy, effectiveSelectedId, rowsData, layoutBoxes]);

  const moveFocusToSpan = (targetId: string | null) => {
    if (!targetId) return;
    selectSpan(targetId);
    queueMicrotask(() => spanBtnRefs.current.get(targetId)?.focus());
  };

  const toggleZoomOnSpan = (spanId: string) => {
    if (!hierarchy) return;
    if (spanId === hierarchy.rootId) {
      setZoomId(null);
      return;
    }
    if (activeZoomId === spanId) {
      const parentId = hierarchy.byId.get(spanId)?.parentId ?? null;
      setZoomId(parentId === hierarchy.rootId ? null : parentId);
    } else {
      setZoomId(spanId);
    }
  };

  const zoomOutOneLevel = () => {
    if (!hierarchy || !activeZoomId) return;
    const currZoom = hierarchy.byId.get(activeZoomId);
    const parentId = currZoom?.parentId ?? null;
    setZoomId(parentId === hierarchy.rootId ? null : parentId);
  };

  const handleExplorerKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>, span: ComputedFlameSpan) => {
    if (e.key === "ArrowLeft" && navTargets.prevId) {
      e.preventDefault();
      moveFocusToSpan(navTargets.prevId);
    } else if (e.key === "ArrowRight" && navTargets.nextId) {
      e.preventDefault();
      moveFocusToSpan(navTargets.nextId);
    } else if (e.key === "ArrowUp" && navTargets.parentId) {
      e.preventDefault();
      moveFocusToSpan(navTargets.parentId);
    } else if (e.key === "ArrowDown" && navTargets.childId) {
      e.preventDefault();
      moveFocusToSpan(navTargets.childId);
    } else if (e.key === "Home") {
      e.preventDefault();
      moveFocusToSpan(activeZoomId ?? hierarchy?.rootId ?? null);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      toggleZoomOnSpan(span.node.id);
    } else if (e.key === "Escape" || e.key === "Backspace") {
      if (activeZoomId) {
        e.preventDefault();
        zoomOutOneLevel();
      }
    } else if ((e.key === "r" || e.key === "R") && span.node.status === "failed" && onRetry) {
      e.preventDefault();
      onRetry(span.node);
    }
  };

  const metricOptions: { key: FlameMetric; label: string }[] = [
    { key: "time", label: text.metricTime },
    { key: "tokens", label: text.metricTokens },
    { key: "cost", label: text.metricCost },
  ];

  const rootSpan = hierarchy ? hierarchy.byId.get(hierarchy.rootId) ?? null : null;
  const selectedSpan =
    hierarchy && effectiveSelectedId ? hierarchy.byId.get(effectiveSelectedId) ?? null : null;
  const selectedBox =
    effectiveSelectedId ? layoutBoxes.get(effectiveSelectedId) ?? null : null;

  const kindLabelOf = (kind: FlameNodeKind) => {
    if (kind === "agent") return text.kindAgent;
    if (kind === "llm") return text.kindLlm;
    return text.kindTool;
  };

  const statusLabelOf = (status?: FlameNodeStatus) => {
    if (status === "running") return text.statusRunning;
    if (status === "failed") return text.statusFailed;
    if (status === "queued") return text.statusQueued;
    return text.statusDone;
  };

  return (
    <section
      className={`aui-agent-flame-graph${className ? ` ${className}` : ""}`}
      style={style}
      aria-label={title ?? text.title}
    >
      <style>{STYLES}</style>

      {/* Header */}
      <header className="aui-agent-flame-graph-header">
        <div className="aui-agent-flame-graph-title-wrap">
          <Flame size={16} aria-hidden="true" style={{ color: "var(--_accent)", flexShrink: 0 }} />
          <h3 className="aui-agent-flame-graph-title">{title ?? text.title}</h3>
        </div>

        {rootSpan ? (
          <div className="aui-agent-flame-graph-totals">
            <span className="aui-agent-flame-graph-stat">
              {formatFlameTime(rootSpan.duration)}
            </span>
            <span className="aui-agent-flame-graph-stat">
              {formatFlameTokens(rootSpan.totalTokens)} tok
            </span>
            <span className="aui-agent-flame-graph-stat">
              {formatCost(rootSpan.totalCost)}
            </span>
          </div>
        ) : null}
      </header>

      {!hierarchy || !rootSpan ? (
        <div className="aui-agent-flame-graph-empty">
          <Flame size={22} aria-hidden="true" />
          <strong style={{ fontSize: 14 }}>{text.emptyTitle}</strong>
          <span style={{ fontSize: 12.5, color: "var(--_muted)", maxWidth: 420 }}>
            {text.emptyDescription}
          </span>
        </div>
      ) : (
        <>
          {/* Metric Radio Group + 16px Search */}
          <div className="aui-agent-flame-graph-toolbar">
            <div
              className="aui-agent-flame-graph-radios"
              role="radiogroup"
              aria-label={text.metricGroupAria}
            >
              {metricOptions.map((opt, idx) => {
                const checked = activeMetric === opt.key;
                return (
                  <button
                    key={opt.key}
                    ref={(el) => {
                      metricBtnRefs.current[idx] = el;
                    }}
                    type="button"
                    role="radio"
                    aria-checked={checked}
                    tabIndex={checked ? 0 : -1}
                    className="aui-agent-flame-graph-radio"
                    onClick={() => setMetric(opt.key)}
                    onKeyDown={(e) => {
                      let nextIdx: number | null = null;
                      if (e.key === "ArrowRight" || e.key === "ArrowDown") {
                        nextIdx = (idx + 1) % metricOptions.length;
                      } else if (e.key === "ArrowLeft" || e.key === "ArrowUp") {
                        nextIdx = (idx - 1 + metricOptions.length) % metricOptions.length;
                      }
                      if (nextIdx !== null) {
                        e.preventDefault();
                        setMetric(metricOptions[nextIdx].key);
                        metricBtnRefs.current[nextIdx]?.focus();
                      }
                    }}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>

            <div className="aui-agent-flame-graph-search-box">
              <Search size={15} className="aui-agent-flame-graph-search-icon" aria-hidden="true" />
              <input
                type="search"
                className="aui-agent-flame-graph-search"
                value={activeQuery}
                placeholder={text.searchPlaceholder}
                aria-label={text.searchAria}
                onChange={(e) => setQuery(e.target.value)}
              />
              {activeQuery ? (
                <button
                  type="button"
                  className="aui-agent-flame-graph-clear"
                  aria-label={text.clearSearch}
                  onClick={() => setQuery("")}
                >
                  <X size={15} aria-hidden="true" />
                </button>
              ) : null}
            </div>
          </div>

          {/* Live Search Match & Share Status */}
          {activeQuery.trim() ? (
            <div className="aui-agent-flame-graph-match-status" role="status" aria-live="polite">
              <span>
                {searchSummary.count}
                {text.matchesSuffix}
              </span>
              <span>·</span>
              <span>
                {text.sharePrefix} {(searchSummary.shareRatio * 100).toFixed(1)}%
              </span>
            </div>
          ) : null}

          {/* Breadcrumb Navigation */}
          <div className="aui-agent-flame-graph-crumbs-bar">
            <nav className="aui-agent-flame-graph-crumbs" aria-label={text.breadcrumbAria}>
              {breadcrumbs.map((crumb, idx) => {
                const isCurrent = idx === breadcrumbs.length - 1;
                return (
                  <span
                    key={crumb.nodeId}
                    style={{ display: "inline-flex", alignItems: "center", gap: 4 }}
                  >
                    {idx > 0 ? (
                      <ChevronRight size={13} aria-hidden="true" style={{ color: "var(--_faint)" }} />
                    ) : null}
                    <button
                      type="button"
                      className="aui-agent-flame-graph-crumb"
                      aria-current={isCurrent ? "step" : undefined}
                      onClick={() => {
                        setZoomId(crumb.id);
                        selectSpan(crumb.nodeId);
                      }}
                    >
                      {crumb.icon ? <span aria-hidden="true">{crumb.icon}</span> : null}
                      <span className="aui-agent-flame-graph-crumb-text">{crumb.label}</span>
                    </button>
                  </span>
                );
              })}
            </nav>

            {activeZoomId ? (
              <button
                type="button"
                className="aui-agent-flame-graph-btn"
                onClick={() => setZoomId(null)}
              >
                <Minimize2 size={13} aria-hidden="true" />
                <span>{text.resetZoom}</span>
              </button>
            ) : null}
          </div>

          {/* Visual Flame Bars Canvas */}
          <div className="aui-agent-flame-graph-canvas" aria-hidden="true">
            {rowsData.map(({ rowIdx, boxes }) => (
              <div key={rowIdx} className="aui-agent-flame-graph-row">
                {boxes.map((box) => {
                  const span = hierarchy.byId.get(box.id)!;
                  const { node } = span;
                  const isSelected = effectiveSelectedId === box.id;
                  const hasQuery = activeQuery.trim().length > 0;
                  const isMatched = hasQuery && searchSummary.matchIds.has(box.id);
                  const isDimmed = hasQuery && !isMatched;
                  const showLabel = box.widthPct >= 9;
                  const showVal = box.widthPct >= 24;
                  const bgStyle: CSSProperties = {
                    left: `${box.leftPct}%`,
                    width: `${box.widthPct}%`,
                  };
                  if (node.color && node.status !== "failed") {
                    bgStyle.background = node.color;
                  } else if (node.kind === "agent" && node.status !== "failed") {
                    bgStyle.background =
                      AGENT_COLORS[hashSeed(node.id) % AGENT_COLORS.length];
                  }

                  return (
                    <div
                      key={box.id}
                      data-flame-span={box.id}
                      className={`aui-agent-flame-graph-bar is-${node.kind}${node.status === "failed" ? " is-failed" : ""}${node.status === "running" ? " is-running" : ""}${box.isContextAncestor ? " is-context" : ""}${isSelected ? " is-selected" : ""}${isMatched ? " is-matched" : ""}${isDimmed ? " is-dimmed" : ""}`}
                      style={bgStyle}
                      title={`${node.name} (${formatMetricText(span, activeMetric)})`}
                      onClick={() => {
                        selectSpan(box.id);
                        toggleZoomOnSpan(box.id);
                      }}
                    >
                      {showLabel ? (
                        <span className="aui-agent-flame-graph-bar-label">
                          {node.kind === "agent" ? (
                            <FlamePixelMark seed={node.id} twinkle={node.status === "running"} />
                          ) : null}
                          <span style={{ overflow: "hidden", textOverflow: "ellipsis" }}>
                            {node.name}
                          </span>
                        </span>
                      ) : null}
                      {showVal ? (
                        <span className="aui-agent-flame-graph-bar-val">
                          {formatMetricText(span, activeMetric)}
                        </span>
                      ) : null}
                    </div>
                  );
                })}
              </div>
            ))}
          </div>

          {/* Selected Span Inspector Card + >=44x44px Navigation & Retry Controls */}
          {selectedSpan ? (
            <div
              className="aui-agent-flame-graph-card"
              role="region"
              aria-label={selectedSpan.node.name}
            >
              <div className="aui-agent-flame-graph-card-top">
                <div style={{ minWidth: 0 }}>
                  <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 7 }}>
                    {selectedSpan.node.kind === "agent" ? (
                      <FlamePixelMark
                        seed={selectedSpan.node.id}
                        twinkle={selectedSpan.node.status === "running"}
                      />
                    ) : selectedSpan.node.kind === "llm" ? (
                      <Cpu size={14} aria-hidden="true" style={{ color: "var(--_llm-bar)" }} />
                    ) : (
                      <Wrench size={14} aria-hidden="true" style={{ color: "var(--_tool-bar)" }} />
                    )}
                    <strong style={{ fontSize: 14 }}>{selectedSpan.node.name}</strong>
                    <span className="aui-agent-flame-graph-stat">
                      {kindLabelOf(selectedSpan.node.kind)} · {statusLabelOf(selectedSpan.node.status)}
                    </span>
                    {selectedBox ? (
                      <span className="aui-agent-flame-graph-stat">
                        {(selectedBox.shareOfRoot * 100).toFixed(1)}%
                      </span>
                    ) : null}
                  </div>
                  {selectedSpan.node.detail ? (
                    <div style={{ marginTop: 4, fontSize: 12.5, color: "var(--_fg-dim)" }}>
                      {selectedSpan.node.detail}
                    </div>
                  ) : null}
                </div>

                <div className="aui-agent-flame-graph-actions">
                  <button
                    type="button"
                    className="aui-agent-flame-graph-btn"
                    aria-label={text.navParent}
                    disabled={!navTargets.parentId}
                    onClick={() => moveFocusToSpan(navTargets.parentId)}
                  >
                    <ArrowUp size={14} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    className="aui-agent-flame-graph-btn"
                    aria-label={text.navChild}
                    disabled={!navTargets.childId}
                    onClick={() => moveFocusToSpan(navTargets.childId)}
                  >
                    <ArrowDown size={14} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    className="aui-agent-flame-graph-btn"
                    aria-label={text.navPrev}
                    disabled={!navTargets.prevId}
                    onClick={() => moveFocusToSpan(navTargets.prevId)}
                  >
                    <ArrowLeft size={14} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    className="aui-agent-flame-graph-btn"
                    aria-label={text.navNext}
                    disabled={!navTargets.nextId}
                    onClick={() => moveFocusToSpan(navTargets.nextId)}
                  >
                    <ArrowRight size={14} aria-hidden="true" />
                  </button>

                  {selectedSpan.node.id !== hierarchy.rootId ? (
                    <button
                      type="button"
                      className="aui-agent-flame-graph-btn"
                      onClick={() => toggleZoomOnSpan(selectedSpan.node.id)}
                    >
                      {activeZoomId === selectedSpan.node.id ? (
                        <>
                          <Minimize2 size={13} aria-hidden="true" />
                          <span>{text.zoomOut}</span>
                        </>
                      ) : (
                        <>
                          <Maximize2 size={13} aria-hidden="true" />
                          <span>{text.zoomIn}</span>
                        </>
                      )}
                    </button>
                  ) : null}

                  {selectedSpan.node.status === "failed" && onRetry ? (
                    <button
                      type="button"
                      className="aui-agent-flame-graph-btn is-retry"
                      onClick={() => onRetry(selectedSpan.node)}
                    >
                      <RotateCcw size={13} aria-hidden="true" />
                      <span>{text.retry}</span>
                    </button>
                  ) : null}
                </div>
              </div>

              <div className="aui-agent-flame-graph-metrics-row">
                <span>
                  {text.metricTime}: <strong>{formatFlameTime(selectedSpan.duration)}</strong>
                </span>
                <span>
                  {text.metricTokens}:{" "}
                  <strong>{formatFlameTokens(selectedSpan.totalTokens)}</strong>
                  {selectedSpan.childIds.length > 0
                    ? ` (${text.ownLabel} ${formatFlameTokens(selectedSpan.ownTokens)})`
                    : ""}
                </span>
                <span>
                  {text.metricCost}: <strong>{formatCost(selectedSpan.totalCost)}</strong>
                </span>
                {selectedSpan.node.model ? (
                  <span>
                    {text.modelLabel}: <strong>{selectedSpan.node.model}</strong>
                  </span>
                ) : null}
                {selectedSpan.node.tool ? (
                  <span>
                    {text.toolLabel}: <strong>{selectedSpan.node.tool}</strong>
                  </span>
                ) : null}
              </div>

              {selectedSpan.node.error ? (
                <div className="aui-agent-flame-graph-error" role="alert">
                  <AlertCircle size={15} aria-hidden="true" style={{ flexShrink: 0 }} />
                  <span>{selectedSpan.node.error}</span>
                </div>
              ) : null}
            </div>
          ) : null}

          {/* Accessible >=44x44px Span Explorer Rows */}
          <div className="aui-agent-flame-graph-explorer">
            <div style={{ fontSize: 12, fontWeight: 600, color: "var(--_muted)" }}>
              {text.explorerTitle}
            </div>
            <div
              className="aui-agent-flame-graph-explorer-list"
              role="tree"
              aria-label={text.explorerTitle}
            >
              {visibleSpanOrder.map((spanId) => {
                const span = hierarchy.byId.get(spanId)!;
                const box = layoutBoxes.get(spanId)!;
                const isSelected = effectiveSelectedId === spanId;
                const isMatched = searchSummary.matchIds.has(spanId);
                const indent = Math.min(36, span.depth * 10);
                const ariaDesc = [
                  span.node.name,
                  kindLabelOf(span.node.kind),
                  statusLabelOf(span.node.status),
                  formatFlameTime(span.duration),
                  `${formatFlameTokens(span.totalTokens)} tokens`,
                  formatCost(span.totalCost),
                ].join(", ");

                return (
                  <button
                    key={spanId}
                    ref={(el) => {
                      if (el) spanBtnRefs.current.set(spanId, el);
                      else spanBtnRefs.current.delete(spanId);
                    }}
                    type="button"
                    role="treeitem"
                    aria-level={span.depth + 1}
                    aria-selected={isSelected}
                    tabIndex={isSelected ? 0 : -1}
                    aria-label={ariaDesc}
                    className={`aui-agent-flame-graph-span-btn${isSelected ? " is-selected" : ""}`}
                    style={{ paddingLeft: `${10 + indent}px` }}
                    onClick={() => selectSpan(spanId)}
                    onDoubleClick={() => toggleZoomOnSpan(spanId)}
                    onKeyDown={(e) => handleExplorerKeyDown(e, span)}
                  >
                    <span className="aui-agent-flame-graph-span-left">
                      {span.node.kind === "agent" ? (
                        <FlamePixelMark
                          seed={span.node.id}
                          twinkle={span.node.status === "running"}
                        />
                      ) : span.node.kind === "llm" ? (
                        <Cpu size={13} aria-hidden="true" style={{ color: "var(--_llm-bar)", flexShrink: 0 }} />
                      ) : (
                        <Wrench size={13} aria-hidden="true" style={{ color: "var(--_tool-bar)", flexShrink: 0 }} />
                      )}
                      <span
                        style={{
                          fontWeight: isMatched ? 700 : 600,
                          whiteSpace: "nowrap",
                          overflow: "hidden",
                          textOverflow: "ellipsis",
                          color: span.node.status === "failed" ? "var(--_err)" : "inherit",
                        }}
                      >
                        {span.node.name}
                      </span>
                    </span>

                    <span className="aui-agent-flame-graph-span-right">
                      <span>{formatMetricText(span, activeMetric)}</span>
                      <span>{(box.shareOfRoot * 100).toFixed(0)}%</span>
                    </span>
                  </button>
                );
              })}
            </div>
          </div>
        </>
      )}
    </section>
  );
}

const DEFAULT_FLAME_ROOT: FlameNode = {
  id: "orchestrator",
  name: "Orchestrator",
  kind: "agent",
  model: "claude-opus-4-6",
  start: 0,
  end: 134_000,
  detail: "멀티에이전트 릴리스 파이프라인 총괄 실행",
  children: [
    {
      id: "planner",
      name: "Planner",
      kind: "agent",
      start: 1000,
      end: 38_000,
      detail: "이슈 의존성 분석 및 레인 작업 분할",
      children: [
        {
          id: "plan-llm-1",
          name: "claude-opus-4-6",
          kind: "llm",
          model: "claude-opus-4-6",
          start: 1500,
          end: 24_000,
          tokens: 24_800,
          cost: 0.42,
          detail: "아키텍처 경계 및 파일 영향도 추론",
          children: [
            {
              id: "plan-tool-1",
              name: "repo.list_symbols",
              kind: "tool",
              tool: "repo",
              start: 6000,
              end: 11_200,
              tokens: 1_200,
              cost: 0.01,
            },
          ],
        },
        {
          id: "plan-llm-2",
          name: "claude-sonnet-4-6",
          kind: "llm",
          model: "claude-sonnet-4-6",
          start: 25_000,
          end: 37_200,
          tokens: 14_100,
          cost: 0.16,
          detail: "체크리스트 및 검증 계약 확정",
        },
      ],
    },
    {
      id: "coder",
      name: "Coder",
      kind: "agent",
      start: 39_500,
      end: 108_000,
      detail: "클린룸 컴포넌트 패치 작성 및 타입 점검",
      children: [
        {
          id: "code-llm-1",
          name: "gpt-5.2-codex",
          kind: "llm",
          model: "gpt-5.2-codex",
          start: 40_200,
          end: 82_000,
          tokens: 68_400,
          cost: 0.89,
          detail: "단일 파일 컴포넌트 3종 구현",
          children: [
            {
              id: "code-tool-write",
              name: "workspace.write_patch",
              kind: "tool",
              tool: "workspace",
              start: 68_000,
              end: 74_500,
              tokens: 2_400,
              cost: 0.02,
            },
          ],
        },
        {
          id: "code-tool-test",
          name: "vitest.run",
          kind: "tool",
          tool: "vitest",
          status: "failed",
          error: "1 assertion failed: expected retry callback count to be 1",
          start: 84_000,
          end: 96_000,
          tokens: 900,
          cost: 0.01,
        },
        {
          id: "code-llm-fix",
          name: "claude-sonnet-4-6",
          kind: "llm",
          model: "claude-sonnet-4-6",
          start: 96_500,
          end: 107_500,
          tokens: 18_200,
          cost: 0.21,
          detail: "재시도 핸들러 경계 보정",
        },
      ],
    },
    {
      id: "qa-agent",
      name: "QA Verifier",
      kind: "agent",
      status: "running",
      start: 109_000,
      end: 134_000,
      detail: "최종 단위 테스트 및 번들 검증 실행 중",
      children: [
        {
          id: "qa-llm-1",
          name: "gemini-3-pro",
          kind: "llm",
          model: "gemini-3-pro",
          status: "running",
          start: 110_000,
          end: 134_000,
          tokens: 21_500,
          cost: 0.19,
          detail: "회귀 시나리오 대조 중",
        },
      ],
    },
  ],
};

export function AgentFlameGraphDemo({ variant, state }: AgentFlameGraphDemoProps = {}) {
  const mode = state ?? variant ?? "default";
  const [retriedIds, setRetriedIds] = useState<string[]>([]);

  if (mode === "empty") {
    return <AgentFlameGraph title="신규 멀티에이전트 실행 대기" root={null} />;
  }

  if (mode === "error") {
    const errorRoot: FlameNode = {
      id: "err-orch",
      name: "Orchestrator",
      kind: "agent",
      status: "failed",
      start: 0,
      end: 62_000,
      error: "하위 마이그레이션 에이전트에서 복구 불가능한 스키마 충돌 발생",
      children: [
        {
          id: "err-mig",
          name: "DB Migrator",
          kind: "agent",
          status: "failed",
          start: 2_000,
          end: 61_000,
          children: [
            {
              id: "err-llm",
              name: "claude-opus-4-6",
              kind: "llm",
              start: 2_500,
              end: 29_000,
              tokens: 41_200,
              cost: 0.74,
              detail: "무중단 컬럼 타입 변환 DDL 생성",
            },
            {
              id: "err-sql",
              name: "postgres.exec_ddl",
              kind: "tool",
              tool: "postgres",
              status: retriedIds.includes("err-sql") ? "done" : "failed",
              error: retriedIds.includes("err-sql")
                ? undefined
                : "lock timeout (55P03): relation ledger_events busy",
              start: 30_000,
              end: 60_500,
              tokens: 1_500,
              cost: 0.02,
            },
          ],
        },
      ],
    };
    return (
      <AgentFlameGraph
        title="마이그레이션 장애 플레임 그래프"
        root={errorRoot}
        defaultSelectedId="err-sql"
        onRetry={(block) => setRetriedIds((prev) => [...prev, block.id])}
      />
    );
  }

  if (mode === "long") {
    const longRoot: FlameNode = {
      id: "long-root",
      name: "Campaign Coordinator",
      kind: "agent",
      start: 0,
      end: 240_000,
      children: Array.from({ length: 4 }, (_, laneIdx) => ({
        id: `lane-${laneIdx + 1}`,
        name: `Lane-${laneIdx + 1} Worker`,
        kind: "agent" as const,
        start: laneIdx * 55_000,
        end: (laneIdx + 1) * 58_000,
        children: [
          {
            id: `lane-${laneIdx + 1}-llm`,
            name: laneIdx % 2 === 0 ? "claude-sonnet-4-6" : "gpt-5.2-codex",
            kind: "llm" as const,
            start: laneIdx * 55_000 + 1500,
            end: (laneIdx + 1) * 58_000 - 4000,
            tokens: 34_000 + laneIdx * 11_500,
            cost: 0.38 + laneIdx * 0.14,
            detail: `레인 ${laneIdx + 1} 장기 검증 및 아티팩트 정합성 점검`,
            children: [
              {
                id: `lane-${laneIdx + 1}-tool-a`,
                name: `mcp.verifier.deep_tree_audit_lane_${laneIdx + 1}_module`,
                kind: "tool" as const,
                tool: "mcp.verifier",
                start: laneIdx * 55_000 + 8000,
                end: laneIdx * 55_000 + 26_000,
                tokens: 3_200,
                cost: 0.03,
              },
              {
                id: `lane-${laneIdx + 1}-tool-b`,
                name: `git.worktree.check_${laneIdx + 1}`,
                kind: "tool" as const,
                tool: "git",
                start: laneIdx * 55_000 + 28_000,
                end: laneIdx * 55_000 + 44_000,
                tokens: 1_800,
                cost: 0.01,
              },
            ],
          },
        ],
      })),
    };
    return <AgentFlameGraph title="4-레인 캠페인 전체 플레임 그래프" root={longRoot} defaultMetric="tokens" />;
  }

  return (
    <AgentFlameGraph
      title="릴리스 v2.4 멀티에이전트 플레임 그래프"
      root={DEFAULT_FLAME_ROOT}
      defaultSelectedId="code-tool-test"
      onRetry={(block) => setRetriedIds((prev) => [...prev, block.id])}
    />
  );
}

export default AgentFlameGraph;
