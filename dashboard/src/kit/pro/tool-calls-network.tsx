"use client";
// Clean-room Tool Calls Network inspector from public tool-calls-network-clean specification.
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
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  ArrowUpDown,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Cpu,
  Loader2,
  Network,
  RotateCcw,
  Search,
  Wrench,
  X,
} from "lucide-react";

export type NetworkCallKind = "llm" | "tool";
export type NetworkCallStatus = "queued" | "running" | "done" | "failed";

export interface NetworkCallPhases {
  queued?: number;
  waiting?: number;
}

export interface NetworkAttempt {
  start: number;
  duration: number;
  code?: number;
  error?: string;
}

export interface NetworkAgent {
  id: string;
  name: string;
  color?: string;
}

export interface NetworkCall {
  id: string;
  /** Optional parent call ID for flat hierarchical traces. */
  parentId?: string;
  /** Optional nested child calls for tree traces. */
  children?: NetworkCall[];
  name: string;
  detail?: string;
  kind: NetworkCallKind;
  status: NetworkCallStatus;
  agent: string;
  start: number;
  end?: number;
  phases?: NetworkCallPhases;
  tokensIn?: number;
  tokensOut?: number;
  bytes?: number;
  code?: number;
  icon?: ReactNode;
  request?: unknown;
  response?: unknown;
  error?: string;
  retries?: NetworkAttempt[];
}

export type NetworkFilter = "all" | "llm" | "tool" | "errors" | "retries" | "running";
export type NetworkSortField = "start" | "name" | "status" | "size" | "duration";
export type NetworkSortDirection = "asc" | "desc";
export type NetworkInspectorTab = "request" | "response" | "error";

export interface ComputedCallTiming {
  start: number;
  end: number;
  total: number;
  queued: number;
  waiting: number;
  exec: number;
}

export interface ToolCallsNetworkLabels {
  title: string;
  liveBadge: string;
  searchPlaceholder: string;
  searchAria: string;
  clearSearch: string;
  filterGroupAria: string;
  filterAll: string;
  filterLlm: string;
  filterTool: string;
  filterErrors: string;
  filterRetries: string;
  filterRunning: string;
  colName: string;
  colAgent: string;
  colStatus: string;
  colSize: string;
  colWaterfall: string;
  phaseQueued: string;
  phaseWaiting: string;
  phaseExec: string;
  statusQueued: string;
  statusRunning: string;
  statusDone: string;
  statusFailed: string;
  kindLlm: string;
  kindTool: string;
  expandRow: string;
  collapseRow: string;
  emptyTitle: string;
  emptyDescription: string;
  noMatchesTitle: string;
  noMatchesDescription: string;
  tabRequest: string;
  tabResponse: string;
  tabError: string;
  copyJson: string;
  copiedJson: string;
  showAll: string;
  showLess: string;
  closeInspector: string;
  noPayload: string;
  noErrors: string;
  retriesTitle: string;
  phasesTitle: string;
  footerCalls: string;
  footerTokens: string;
}

export interface ToolCallsNetworkProps {
  calls?: NetworkCall[];
  agents?: NetworkAgent[];
  title?: string;
  now?: number;
  startedAt?: number;
  live?: boolean;
  openId?: string | null;
  defaultOpenId?: string | null;
  onOpenChange?: (id: string | null, call?: NetworkCall) => void;
  collapsedIds?: string[];
  defaultCollapsedIds?: string[];
  onCollapsedChange?: (ids: string[]) => void;
  filter?: NetworkFilter;
  defaultFilter?: NetworkFilter;
  onFilterChange?: (filter: NetworkFilter) => void;
  sortBy?: NetworkSortField;
  defaultSortBy?: NetworkSortField;
  sortDir?: NetworkSortDirection;
  defaultSortDir?: NetworkSortDirection;
  onSortChange?: (field: NetworkSortField, dir: NetworkSortDirection) => void;
  query?: string;
  defaultQuery?: string;
  onQueryChange?: (query: string) => void;
  rows?: number;
  labels?: Partial<ToolCallsNetworkLabels>;
  className?: string;
  style?: CSSProperties;
}

export interface ToolCallsNetworkDemoProps {
  variant?: string;
  state?: string;
}

const DEFAULT_LABELS: ToolCallsNetworkLabels = {
  title: "모델 · 도구 호출 네트워크",
  liveBadge: "실시간",
  searchPlaceholder: "모델, 도구명, 상세, 상태코드 검색…",
  searchAria: "호출 검색",
  clearSearch: "검색어 지우기",
  filterGroupAria: "호출 종류 및 상태 필터",
  filterAll: "전체",
  filterLlm: "LLM",
  filterTool: "도구",
  filterErrors: "오류",
  filterRetries: "재시도",
  filterRunning: "실행 중",
  colName: "호출",
  colAgent: "에이전트",
  colStatus: "상태",
  colSize: "크기",
  colWaterfall: "시간 · 워터폴",
  phaseQueued: "대기열",
  phaseWaiting: "첫 토큰 대기",
  phaseExec: "실행",
  statusQueued: "대기",
  statusRunning: "실행 중",
  statusDone: "완료",
  statusFailed: "실패",
  kindLlm: "LLM",
  kindTool: "도구",
  expandRow: "하위 호출 펼치기",
  collapseRow: "하위 호출 접기",
  emptyTitle: "기록된 네트워크 호출이 없습니다",
  emptyDescription: "에이전트가 LLM 또는 도구를 호출하면 요청·응답과 워터폴이 여기에 스트리밍됩니다.",
  noMatchesTitle: "조건에 맞는 호출이 없습니다",
  noMatchesDescription: "필터 또는 검색어를 변경해 다른 호출을 확인하세요.",
  tabRequest: "요청 JSON",
  tabResponse: "응답 JSON",
  tabError: "오류 · 타이밍",
  copyJson: "복사",
  copiedJson: "복사됨",
  showAll: "전체 보기",
  showLess: "간략히 접기",
  closeInspector: "상세 인스펙터 닫기",
  noPayload: "기록된 페이로드가 없습니다.",
  noErrors: "오류 없이 정상 처리되었습니다.",
  retriesTitle: "이전 재시도 이력",
  phasesTitle: "구간별 소요 시간",
  footerCalls: "건 호출",
  footerTokens: "토큰",
};

const AGENT_PALETTE = [
  "#3b82f6",
  "#6366f1",
  "#14b8a6",
  "#f59e0b",
  "#ec4899",
  "#8b5cf6",
];

const isFiniteNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);

function useMedia(query: string): boolean {
  const [matches, setMatches] = useState(
    () => typeof window !== "undefined" && window.matchMedia?.(query).matches === true,
  );
  useEffect(() => {
    const media = window.matchMedia?.(query);
    if (!media) return;
    const sync = () => setMatches(media.matches);
    sync();
    media.addEventListener("change", sync);
    return () => media.removeEventListener("change", sync);
  }, [query]);
  return matches;
}

export function formatNetworkDuration(ms: number): string {
  if (!isFiniteNum(ms) || ms < 0) return "0ms";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(ms < 10_000 ? 2 : 1).replace(/\.0+$/, "")}s`;
  const mins = Math.floor(ms / 60_000);
  const secs = Math.round((ms % 60_000) / 1000);
  return `${mins}m ${String(secs).padStart(2, "0")}s`;
}

export function formatCompactCount(val: number): string {
  if (!isFiniteNum(val) || val < 0) return "0";
  if (val < 1000) return String(Math.round(val));
  if (val < 1_000_000) return `${(val / 1000).toFixed(val < 10_000 ? 1 : 0).replace(/\.0$/, "")}K`;
  if (val < 1_000_000_000) return `${(val / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
  return `${(val / 1_000_000_000).toFixed(1).replace(/\.0$/, "")}B`;
}

export function formatNetworkSize(call: NetworkCall): { raw: number; text: string } {
  const tokIn = isFiniteNum(call.tokensIn) && call.tokensIn > 0 ? call.tokensIn : 0;
  const tokOut = isFiniteNum(call.tokensOut) && call.tokensOut > 0 ? call.tokensOut : 0;
  const tokTotal = tokIn + tokOut;

  if (tokTotal > 0) {
    return { raw: tokTotal, text: `${formatCompactCount(tokTotal)} tok` };
  }
  if (isFiniteNum(call.bytes) && call.bytes > 0) {
    const b = call.bytes;
    if (b < 1024) return { raw: b, text: `${Math.round(b)} B` };
    if (b < 1024 * 1024) return { raw: b, text: `${(b / 1024).toFixed(1).replace(/\.0$/, "")} KB` };
    return { raw: b, text: `${(b / (1024 * 1024)).toFixed(1).replace(/\.0$/, "")} MB` };
  }
  return { raw: 0, text: "—" };
}

export function computeCallPhases(call: NetworkCall, now: number): ComputedCallTiming {
  const start = isFiniteNum(call.start) ? Math.max(0, call.start) : 0;
  const end = isFiniteNum(call.end)
    ? Math.max(start, call.end)
    : call.status === "running"
      ? Math.max(start, isFiniteNum(now) ? now : start)
      : start;
  const total = Math.max(0, end - start);
  const rawQueued = isFiniteNum(call.phases?.queued) && call.phases.queued > 0 ? call.phases.queued : 0;
  const rawWaiting = isFiniteNum(call.phases?.waiting) && call.phases.waiting > 0 ? call.phases.waiting : 0;
  const queued = Math.min(total, rawQueued);
  const waiting = Math.min(Math.max(0, total - queued), rawWaiting);
  const exec = Math.max(0, total - queued - waiting);
  return { start, end, total, queued, waiting, exec };
}

export function formatPrettyPayload(
  payload: unknown,
  previewLimit = 680,
): { formatted: string; truncated: boolean; preview: string } {
  if (payload === undefined || payload === null) {
    return { formatted: "", truncated: false, preview: "" };
  }
  let formatted = "";
  if (typeof payload === "string") {
    const trimmed = payload.trim();
    if (
      (trimmed.startsWith("{") && trimmed.endsWith("}")) ||
      (trimmed.startsWith("[") && trimmed.endsWith("]"))
    ) {
      try {
        formatted = JSON.stringify(JSON.parse(trimmed), null, 2);
      } catch {
        formatted = payload;
      }
    } else {
      formatted = payload;
    }
  } else {
    try {
      formatted = JSON.stringify(payload, null, 2);
    } catch {
      formatted = String(payload);
    }
  }

  if (formatted.length <= previewLimit) {
    return { formatted, truncated: false, preview: formatted };
  }
  return {
    formatted,
    truncated: true,
    preview: `${formatted.slice(0, previewLimit)}\n…`,
  };
}

interface HierarchyEntry {
  call: NetworkCall;
  depth: number;
  parentId: string | null;
  childIds: string[];
}

function normalizeCallHierarchy(calls: NetworkCall[]): {
  byId: Map<string, HierarchyEntry>;
  roots: string[];
  allIds: string[];
} {
  const byId = new Map<string, HierarchyEntry>();
  const allIds: string[] = [];

  const ingest = (items: NetworkCall[], implicitParent: string | null) => {
    for (const item of items) {
      if (!item || !item.id || byId.has(item.id)) continue;
      const parentId = item.parentId ?? implicitParent;
      byId.set(item.id, {
        call: item,
        depth: 0,
        parentId: parentId ?? null,
        childIds: [],
      });
      allIds.push(item.id);
      if (Array.isArray(item.children) && item.children.length > 0) {
        ingest(item.children, item.id);
      }
    }
  };
  ingest(calls, null);

  const roots: string[] = [];
  for (const id of allIds) {
    const entry = byId.get(id)!;
    if (entry.parentId && byId.has(entry.parentId) && entry.parentId !== id) {
      byId.get(entry.parentId)!.childIds.push(id);
    } else {
      entry.parentId = null;
      roots.push(id);
    }
  }

  const assignDepth = (id: string, depth: number, visited: Set<string>) => {
    if (visited.has(id)) return;
    visited.add(id);
    const entry = byId.get(id);
    if (!entry) return;
    entry.depth = depth;
    for (const childId of entry.childIds) {
      assignDepth(childId, depth + 1, visited);
    }
  };
  const visited = new Set<string>();
  for (const rootId of roots) assignDepth(rootId, 0, visited);

  return { byId, roots, allIds };
}

function hashSeed(seed: string): number {
  let h = 2166136261;
  for (let i = 0; i < seed.length; i += 1) {
    h ^= seed.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function NetworkPixelMark({
  seed,
  color,
  twinkle = false,
}: {
  seed: string;
  color: string;
  twinkle?: boolean;
}) {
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
      className={`aui-tool-calls-network-pixel${twinkle ? " is-twinkle" : ""}`}
      width="14"
      height="14"
      viewBox="0 0 5 5"
      aria-hidden="true"
      style={{ color, flexShrink: 0 }}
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
.aui-tool-calls-network {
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
  --_info: var(--aui-info, #0d9488);
  --_llm: #6366f1;
  --_tool: #0d9488;
  --_queued: #94a3b8;
  --_waiting: #f59e0b;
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
  overflow: hidden;
  display: flex;
  flex-direction: column;
  word-break: keep-all;
  overflow-wrap: anywhere;
}

:where(.dark, [data-theme="dark"]) .aui-tool-calls-network {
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
  --_info: var(--aui-info, #2dd4bf);
  --_llm: #818cf8;
  --_tool: #2dd4bf;
  --_queued: #64748b;
  --_waiting: #fbbf24;
}

.aui-tool-calls-network *,
.aui-tool-calls-network *::before,
.aui-tool-calls-network *::after {
  box-sizing: border-box;
}

/* Header & Toolbar */
.aui-tool-calls-network-top {
  padding: 12px 14px;
  border-bottom: 1px solid var(--_line);
  background: var(--_surface);
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
}

.aui-tool-calls-network-title-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-tool-calls-network-title-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.aui-tool-calls-network-title {
  margin: 0;
  font-size: 15px;
  font-weight: 650;
  color: var(--_fg);
}

.aui-tool-calls-network-live {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 9px;
  border-radius: 999px;
  font-size: 11.5px;
  font-weight: 600;
  background: color-mix(in srgb, var(--_ok) 14%, var(--_bg));
  color: var(--_ok);
  border: 1px solid color-mix(in srgb, var(--_ok) 35%, var(--_line));
}

.aui-tool-calls-network-live-dot {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  background: currentColor;
  animation: aui-tool-calls-network-pulse 1.5s ease-in-out infinite;
}

.aui-tool-calls-network-legend {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
  font-size: 11.5px;
  color: var(--_muted);
}

.aui-tool-calls-network-legend-item {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}

.aui-tool-calls-network-swatch {
  width: 9px;
  height: 9px;
  border-radius: 2px;
  display: inline-block;
}

.aui-tool-calls-network-controls {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-tool-calls-network-filters {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.aui-tool-calls-network-chip {
  min-width: 44px;
  min-height: 44px;
  padding: 6px 11px;
  border-radius: var(--_radius-sm);
  border: 1px solid var(--_line);
  background: var(--_bg);
  color: var(--_fg-dim);
  font-family: inherit;
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  flex-shrink: 0;
  transition: border-color 140ms ease, background-color 140ms ease, color 140ms ease;
}

.aui-tool-calls-network-chip:hover {
  border-color: var(--_accent);
}

.aui-tool-calls-network-chip[aria-checked="true"] {
  background: var(--_accent-soft);
  border-color: var(--_accent);
  color: var(--_accent);
}

.aui-tool-calls-network-chip-count {
  font-family: var(--_mono);
  font-size: 11px;
  opacity: 0.82;
}

.aui-tool-calls-network-search-wrap {
  position: relative;
  display: flex;
  align-items: center;
  flex: 1 1 210px;
  min-width: 0;
}

.aui-tool-calls-network-search-icon {
  position: absolute;
  left: 12px;
  color: var(--_muted);
  pointer-events: none;
}

.aui-tool-calls-network-search {
  width: 100%;
  min-width: 44px;
  min-height: 44px;
  padding: 8px 44px 8px 36px;
  border-radius: var(--_radius-sm);
  border: 1px solid var(--_line);
  background: var(--_bg);
  color: var(--_fg);
  font-family: inherit;
  font-size: 16px;
  line-height: 1.25;
}

.aui-tool-calls-network-search:focus {
  outline: none;
  border-color: var(--_accent);
}

.aui-tool-calls-network-clear {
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

/* Main Split Workspace */
.aui-tool-calls-network-workspace {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  min-width: 0;
  width: 100%;
}

.aui-tool-calls-network-workspace.has-side-inspector {
  grid-template-columns: minmax(0, 1.35fr) minmax(290px, 0.95fr);
}

.aui-tool-calls-network-grid-pane {
  min-width: 0;
  display: flex;
  flex-direction: column;
}

/* Column Headers & Row Grid */
.aui-tool-calls-network-cols {
  display: grid;
  grid-template-columns: minmax(160px, 1.6fr) 104px 76px 84px minmax(120px, 1.15fr);
  align-items: stretch;
  border-bottom: 1px solid var(--_line);
  background: var(--_surface);
  min-width: 0;
}

.aui-tool-calls-network-col-header {
  display: flex;
  align-items: stretch;
  min-width: 0;
  border-right: 1px solid var(--_line-soft);
}

.aui-tool-calls-network-col-header:last-child {
  border-right: 0;
}

.aui-tool-calls-network-col-btn {
  width: 100%;
  min-width: 44px;
  min-height: 44px;
  padding: 6px 8px;
  border: 0;
  background: transparent;
  color: var(--_muted);
  font-family: inherit;
  font-size: 11.5px;
  font-weight: 650;
  text-align: left;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: space-between;
  gap: 4px;
}

.aui-tool-calls-network-col-btn:hover {
  color: var(--_fg);
  background: var(--_line-soft);
}

.aui-tool-calls-network-col-static {
  min-height: 44px;
  padding: 6px 8px;
  border-right: 1px solid var(--_line-soft);
  color: var(--_muted);
  font-size: 11.5px;
  font-weight: 650;
  display: flex;
  align-items: center;
}

.aui-tool-calls-network-rows {
  max-height: var(--_list-max-h, 540px);
  overflow-y: auto;
  overflow-x: hidden;
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.aui-tool-calls-network-row {
  display: flex;
  align-items: stretch;
  border-bottom: 1px solid var(--_line-soft);
  min-width: 0;
  background: var(--_bg);
}

.aui-tool-calls-network-row:hover {
  background: var(--_surface);
}

.aui-tool-calls-network-row.is-open {
  background: var(--_accent-soft);
}

.aui-tool-calls-network-row.is-failed {
  background: color-mix(in srgb, var(--_err) 6%, var(--_bg));
}

.aui-tool-calls-network-fold {
  width: 44px;
  min-width: 44px;
  min-height: 48px;
  border: 0;
  background: transparent;
  color: var(--_muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
}

.aui-tool-calls-network-fold:hover {
  color: var(--_fg);
}

.aui-tool-calls-network-row-btn {
  flex: 1 1 auto;
  min-width: 44px;
  min-height: 48px;
  padding: 0;
  border: 0;
  background: transparent;
  color: inherit;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
  display: grid;
  grid-template-columns: minmax(160px, 1.6fr) 104px 76px 84px minmax(120px, 1.15fr);
  align-items: center;
}

.aui-tool-calls-network-row.has-fold .aui-tool-calls-network-row-btn {
  grid-template-columns: minmax(116px, 1.6fr) 104px 76px 84px minmax(120px, 1.15fr);
}

.aui-tool-calls-network-cell {
  padding: 6px 8px;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 6px;
}

.aui-tool-calls-network-name-stack {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.aui-tool-calls-network-name-line {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}

.aui-tool-calls-network-kind-tag {
  display: inline-flex;
  align-items: center;
  padding: 1px 5px;
  border-radius: 4px;
  font-family: var(--_mono);
  font-size: 10px;
  font-weight: 700;
  flex-shrink: 0;
}

.aui-tool-calls-network-kind-tag.is-llm {
  background: color-mix(in srgb, var(--_llm) 15%, var(--_bg));
  color: var(--_llm);
}

.aui-tool-calls-network-kind-tag.is-tool {
  background: color-mix(in srgb, var(--_tool) 15%, var(--_bg));
  color: var(--_tool);
}

.aui-tool-calls-network-call-name {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--_fg);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.aui-tool-calls-network-call-detail {
  font-size: 11px;
  color: var(--_muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.aui-tool-calls-network-retry-badge {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 1px 5px;
  border-radius: 999px;
  font-family: var(--_mono);
  font-size: 10px;
  font-weight: 700;
  background: color-mix(in srgb, var(--_warn) 18%, var(--_bg));
  color: var(--_warn);
  flex-shrink: 0;
}

.aui-tool-calls-network-status-pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-family: var(--_mono);
  font-size: 11px;
  font-weight: 650;
  color: var(--_fg-dim);
  white-space: nowrap;
}

.aui-tool-calls-network-status-pill.is-done { color: var(--_ok); }
.aui-tool-calls-network-status-pill.is-running { color: var(--_accent); }
.aui-tool-calls-network-status-pill.is-failed { color: var(--_err); }

.aui-tool-calls-network-mono {
  font-family: var(--_mono);
  font-size: 11.5px;
  color: var(--_fg-dim);
  white-space: nowrap;
}

/* 3-Color Mini Waterfall Cell */
.aui-tool-calls-network-wf-cell {
  flex-direction: column;
  align-items: stretch;
  justify-content: center;
  gap: 4px;
}

.aui-tool-calls-network-wf-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-family: var(--_mono);
  font-size: 11px;
  color: var(--_fg-dim);
}

.aui-tool-calls-network-wf-track {
  position: relative;
  width: 100%;
  height: 8px;
  border-radius: 999px;
  background: var(--_surface-2);
  overflow: hidden;
}

.aui-tool-calls-network-wf-bar {
  position: absolute;
  top: 0;
  bottom: 0;
  min-width: 4px;
  border-radius: 999px;
  display: flex;
  overflow: hidden;
}

.aui-tool-calls-network-seg-queued {
  height: 100%;
  background: var(--_queued);
}

.aui-tool-calls-network-seg-waiting {
  height: 100%;
  background: var(--_waiting);
}

.aui-tool-calls-network-seg-exec {
  height: 100%;
  background: var(--_llm);
}

.aui-tool-calls-network-seg-exec.is-tool {
  background: var(--_tool);
}

.aui-tool-calls-network-seg-exec.is-failed {
  background: var(--_err);
}

/* Detail Inspector (Side Panel or <900px / Narrow Safe-Area Sheet) */
.aui-tool-calls-network-inspector {
  border-left: 1px solid var(--_line);
  background: var(--_surface);
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.aui-tool-calls-network-inspector.is-sheet {
  border-left: 0;
  border-top: 2px solid var(--_accent);
  padding-bottom: calc(12px + env(safe-area-inset-bottom, 0px));
}

.aui-tool-calls-network-inspector-head {
  padding: 10px 12px;
  border-bottom: 1px solid var(--_line);
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.aui-tool-calls-network-inspector-title {
  margin: 0;
  font-size: 13.5px;
  font-weight: 650;
  color: var(--_fg);
}

.aui-tool-calls-network-close {
  width: 44px;
  height: 44px;
  min-width: 44px;
  min-height: 44px;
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

.aui-tool-calls-network-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  padding: 6px 10px;
  border-bottom: 1px solid var(--_line);
  background: var(--_bg);
}

.aui-tool-calls-network-tab {
  min-width: 44px;
  min-height: 44px;
  padding: 6px 12px;
  border-radius: var(--_radius-sm);
  border: 1px solid transparent;
  background: transparent;
  color: var(--_muted);
  font-family: inherit;
  font-size: 12.5px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  gap: 5px;
}

.aui-tool-calls-network-tab[aria-selected="true"] {
  background: var(--_accent-soft);
  border-color: var(--_accent);
  color: var(--_accent);
}

.aui-tool-calls-network-panel {
  padding: 12px;
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  max-height: 360px;
  overflow-y: auto;
}

.aui-tool-calls-network-json-toolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.aui-tool-calls-network-action-btn {
  min-width: 44px;
  min-height: 44px;
  padding: 6px 12px;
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
  gap: 6px;
}

.aui-tool-calls-network-action-btn:hover {
  border-color: var(--_accent);
  color: var(--_fg);
}

.aui-tool-calls-network-pre {
  margin: 0;
  padding: 10px 12px;
  border-radius: 8px;
  border: 1px solid var(--_line);
  background: var(--_bg);
  color: var(--_fg-dim);
  font-family: var(--_mono);
  font-size: 12px;
  line-height: 1.45;
  overflow-x: auto;
  max-width: 100%;
  white-space: pre;
}

.aui-tool-calls-network-error-box {
  padding: 10px 12px;
  border-radius: 8px;
  border: 1px solid color-mix(in srgb, var(--_err) 45%, var(--_line));
  background: color-mix(in srgb, var(--_err) 10%, var(--_bg));
  color: var(--_err);
  font-size: 12.5px;
  display: flex;
  align-items: flex-start;
  gap: 8px;
}

.aui-tool-calls-network-phase-list {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(110px, 1fr));
  gap: 8px;
}

.aui-tool-calls-network-phase-card {
  padding: 8px 10px;
  border-radius: 8px;
  border: 1px solid var(--_line);
  background: var(--_bg);
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.aui-tool-calls-network-retry-list {
  margin: 0;
  padding: 0;
  list-style: none;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.aui-tool-calls-network-retry-item {
  padding: 8px 10px;
  border-radius: 8px;
  border: 1px solid var(--_line);
  background: var(--_bg);
  font-size: 12px;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.aui-tool-calls-network-footer {
  padding: 9px 14px;
  border-top: 1px solid var(--_line);
  background: var(--_surface);
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px 14px;
  font-size: 12px;
  color: var(--_muted);
}

.aui-tool-calls-network-agents {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
}

.aui-tool-calls-network-empty {
  padding: 28px 16px;
  text-align: center;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
  color: var(--_muted);
}

.aui-tool-calls-network-chip:focus-visible,
.aui-tool-calls-network-col-btn:focus-visible,
.aui-tool-calls-network-fold:focus-visible,
.aui-tool-calls-network-row-btn:focus-visible,
.aui-tool-calls-network-tab:focus-visible,
.aui-tool-calls-network-action-btn:focus-visible,
.aui-tool-calls-network-close:focus-visible,
.aui-tool-calls-network-clear:focus-visible {
  outline: 2px solid var(--_accent);
  outline-offset: -2px;
}

.aui-tool-calls-network-spin {
  animation: aui-tool-calls-network-spin 1.1s linear infinite;
}

.aui-tool-calls-network-pixel.is-twinkle {
  animation: aui-tool-calls-network-pulse 1.5s ease-in-out infinite;
}

/* Container responsiveness for narrow viewports (including 370px phone stage) */
@container (max-width: 760px) {
  .aui-tool-calls-network-workspace.has-side-inspector {
    grid-template-columns: minmax(0, 1fr);
  }
  .aui-tool-calls-network-inspector {
    border-left: 0;
    border-top: 2px solid var(--_accent);
    padding-bottom: calc(12px + env(safe-area-inset-bottom, 0px));
  }
}

@container (max-width: 699px) {
  .aui-tool-calls-network-col-agent,
  .aui-tool-calls-network-cell-agent {
    display: none;
  }
  .aui-tool-calls-network-cols,
  .aui-tool-calls-network-row-btn {
    grid-template-columns: minmax(130px, 1.5fr) 72px 78px minmax(100px, 1fr);
  }
  .aui-tool-calls-network-row.has-fold .aui-tool-calls-network-row-btn {
    grid-template-columns: minmax(90px, 1.5fr) 72px 78px minmax(100px, 1fr);
  }
}

@container (max-width: 519px) {
  .aui-tool-calls-network-col-size,
  .aui-tool-calls-network-cell-size {
    display: none;
  }
  .aui-tool-calls-network-cols,
  .aui-tool-calls-network-row-btn {
    grid-template-columns: minmax(0, 1fr) 64px 92px;
  }
  .aui-tool-calls-network-row.has-fold .aui-tool-calls-network-row-btn {
    grid-template-columns: minmax(0, 1fr) 64px 92px;
  }
}

@keyframes aui-tool-calls-network-spin {
  to { transform: rotate(360deg); }
}

@keyframes aui-tool-calls-network-pulse {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.45; }
}

@media (prefers-reduced-motion: reduce) {
  .aui-tool-calls-network *,
  .aui-tool-calls-network *::before,
  .aui-tool-calls-network *::after {
    animation: none !important;
    transition: none !important;
  }
}
`;

export function ToolCallsNetwork({
  calls = [],
  agents = [],
  title,
  now: nowProp,
  startedAt,
  live: liveProp,
  openId: openIdProp,
  defaultOpenId = null,
  onOpenChange,
  collapsedIds: collapsedProp,
  defaultCollapsedIds = [],
  onCollapsedChange,
  filter: filterProp,
  defaultFilter = "all",
  onFilterChange,
  sortBy: sortByProp,
  defaultSortBy = "start",
  sortDir: sortDirProp,
  defaultSortDir = "asc",
  onSortChange,
  query: queryProp,
  defaultQuery = "",
  onQueryChange,
  rows = 12,
  labels: labelOverrides,
  className,
  style,
}: ToolCallsNetworkProps) {
  const text = useMemo(() => ({ ...DEFAULT_LABELS, ...labelOverrides }), [labelOverrides]);
  const isSheetViewport = useMedia("(max-width: 899px)");

  const hierarchy = useMemo(() => normalizeCallHierarchy(calls), [calls]);
  const allCalls = useMemo(
    () => hierarchy.allIds.map((id) => hierarchy.byId.get(id)!.call),
    [hierarchy],
  );

  // Agent lookup & deterministic color map
  const agentMap = useMemo(() => {
    const map = new Map<string, { id: string; name: string; color: string }>();
    agents.forEach((ag, idx) => {
      map.set(ag.id, {
        id: ag.id,
        name: ag.name,
        color: ag.color ?? AGENT_PALETTE[idx % AGENT_PALETTE.length],
      });
    });
    for (const c of allCalls) {
      if (c.agent && !map.has(c.agent)) {
        map.set(c.agent, {
          id: c.agent,
          name: c.agent,
          color: AGENT_PALETTE[map.size % AGENT_PALETTE.length],
        });
      }
    }
    return map;
  }, [agents, allCalls]);

  const anyActive = useMemo(
    () => allCalls.some((c) => c.status === "running" || c.status === "queued"),
    [allCalls],
  );
  const isLive = liveProp ?? anyActive;

  // Optional live clock when startedAt is given without explicit `now`
  const [tickNow, setTickNow] = useState(() => Date.now());
  useEffect(() => {
    if (isFiniteNum(nowProp) || !isFiniteNum(startedAt) || !isLive) return;
    const timer = window.setInterval(() => setTickNow(Date.now()), 200);
    return () => window.clearInterval(timer);
  }, [nowProp, startedAt, isLive]);

  const resolvedNow = useMemo(() => {
    if (isFiniteNum(nowProp)) return Math.max(0, nowProp);
    if (isFiniteNum(startedAt)) return Math.max(0, tickNow - startedAt);
    let maxEnd = 0;
    for (const c of allCalls) {
      maxEnd = Math.max(maxEnd, isFiniteNum(c.start) ? c.start : 0, isFiniteNum(c.end) ? c.end : 0);
    }
    return maxEnd || 1000;
  }, [nowProp, startedAt, tickNow, allCalls]);

  // Controlled / uncontrolled states
  const [innerFilter, setInnerFilter] = useState<NetworkFilter>(defaultFilter);
  const activeFilter = filterProp ?? innerFilter;
  const setFilter = (next: NetworkFilter) => {
    if (filterProp === undefined) setInnerFilter(next);
    onFilterChange?.(next);
  };

  const [innerQuery, setInnerQuery] = useState(defaultQuery);
  const activeQuery = queryProp ?? innerQuery;
  const setQuery = (next: string) => {
    if (queryProp === undefined) setInnerQuery(next);
    onQueryChange?.(next);
  };

  const [innerSortBy, setInnerSortBy] = useState<NetworkSortField>(defaultSortBy);
  const [innerSortDir, setInnerSortDir] = useState<NetworkSortDirection>(defaultSortDir);
  const activeSortBy = sortByProp ?? innerSortBy;
  const activeSortDir = sortDirProp ?? innerSortDir;

  const toggleSort = (field: NetworkSortField) => {
    const nextDir: NetworkSortDirection =
      activeSortBy === field ? (activeSortDir === "asc" ? "desc" : "asc") : field === "duration" || field === "size" ? "desc" : "asc";
    if (sortByProp === undefined) setInnerSortBy(field);
    if (sortDirProp === undefined) setInnerSortDir(nextDir);
    onSortChange?.(field, nextDir);
  };

  const [innerCollapsed, setInnerCollapsed] = useState<string[]>(defaultCollapsedIds);
  const collapsedSet = useMemo(
    () => new Set(collapsedProp ?? innerCollapsed),
    [collapsedProp, innerCollapsed],
  );
  const toggleCollapse = (id: string) => {
    const next = new Set(collapsedSet);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    const arr = [...next];
    if (collapsedProp === undefined) setInnerCollapsed(arr);
    onCollapsedChange?.(arr);
  };

  const [innerOpenId, setInnerOpenId] = useState<string | null>(defaultOpenId);
  const activeOpenId = openIdProp !== undefined ? openIdProp : innerOpenId;
  const setOpenId = (nextId: string | null) => {
    if (openIdProp === undefined) setInnerOpenId(nextId);
    const call = nextId ? hierarchy.byId.get(nextId)?.call : undefined;
    onOpenChange?.(nextId, call);
  };

  const [inspectorTab, setInspectorTab] = useState<NetworkInspectorTab>("request");
  const [showFullJson, setShowFullJson] = useState(false);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const rowBtnRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const filterBtnRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const tabBtnRefs = useRef<(HTMLButtonElement | null)[]>([]);

  // Timings & axis extent across all calls
  const timingsById = useMemo(() => {
    const map = new Map<string, ComputedCallTiming>();
    for (const c of allCalls) {
      map.set(c.id, computeCallPhases(c, resolvedNow));
    }
    return map;
  }, [allCalls, resolvedNow]);

  const axisMax = useMemo(() => {
    let m = 100;
    for (const t of timingsById.values()) {
      m = Math.max(m, t.end);
    }
    return m;
  }, [timingsById]);

  // Filter & search matching predicate
  const normalizedQuery = activeQuery.trim().toLowerCase();
  const matchesCall = (call: NetworkCall): boolean => {
    if (activeFilter === "llm" && call.kind !== "llm") return false;
    if (activeFilter === "tool" && call.kind !== "tool") return false;
    if (activeFilter === "errors" && call.status !== "failed") return false;
    if (activeFilter === "retries" && (!call.retries || call.retries.length === 0)) return false;
    if (activeFilter === "running" && call.status !== "running" && call.status !== "queued") return false;

    if (!normalizedQuery) return true;
    const agentName = agentMap.get(call.agent)?.name ?? call.agent;
    const haystack = [
      call.name,
      call.detail ?? "",
      agentName,
      call.error ?? "",
      call.code !== undefined ? String(call.code) : "",
    ]
      .join(" ")
      .toLowerCase();
    return haystack.includes(normalizedQuery);
  };

  const compareIds = (aId: string, bId: string): number => {
    const a = hierarchy.byId.get(aId)!.call;
    const b = hierarchy.byId.get(bId)!.call;
    let cmp = 0;
    if (activeSortBy === "start") {
      cmp = a.start - b.start;
    } else if (activeSortBy === "name") {
      cmp = a.name.localeCompare(b.name);
    } else if (activeSortBy === "status") {
      const rank: Record<NetworkCallStatus, number> = { failed: 0, running: 1, queued: 2, done: 3 };
      cmp = rank[a.status] - rank[b.status] || (a.code ?? 0) - (b.code ?? 0);
    } else if (activeSortBy === "size") {
      cmp = formatNetworkSize(a).raw - formatNetworkSize(b).raw;
    } else if (activeSortBy === "duration") {
      cmp = (timingsById.get(aId)?.total ?? 0) - (timingsById.get(bId)?.total ?? 0);
    }
    return activeSortDir === "asc" ? cmp : -cmp;
  };

  // Build visible ordered rows (hierarchical tree when default start-asc & no filter, or preserving matching subtrees)
  const visibleRows = useMemo(() => {
    const isFiltering = activeFilter !== "all" || normalizedQuery.length > 0;
    const subtreeHasMatch = new Map<string, boolean>();
    const checkSubtree = (id: string): boolean => {
      const entry = hierarchy.byId.get(id)!;
      let hit = matchesCall(entry.call);
      for (const cId of entry.childIds) {
        if (checkSubtree(cId)) hit = true;
      }
      subtreeHasMatch.set(id, hit);
      return hit;
    };
    for (const rId of hierarchy.roots) checkSubtree(rId);

    // If sorting by non-start metric (duration, size, name, status), flatten matching calls for accurate global rank
    if (activeSortBy !== "start") {
      return hierarchy.allIds
        .filter((id) => matchesCall(hierarchy.byId.get(id)!.call))
        .sort(compareIds)
        .map((id) => ({
          entry: hierarchy.byId.get(id)!,
          effectiveDepth: 0,
          hasChildren: false,
        }));
    }

    const out: { entry: HierarchyEntry; effectiveDepth: number; hasChildren: boolean }[] = [];
    const walk = (ids: string[], depth: number) => {
      const sorted = [...ids].sort(compareIds);
      for (const id of sorted) {
        const entry = hierarchy.byId.get(id)!;
        if (isFiltering && !subtreeHasMatch.get(id)) continue;
        const hasChildren = entry.childIds.length > 0;
        out.push({ entry, effectiveDepth: depth, hasChildren });
        if (hasChildren && (isFiltering || !collapsedSet.has(id))) {
          walk(entry.childIds, depth + 1);
        }
      }
    };
    walk(hierarchy.roots, 0);
    return out;
  }, [
    hierarchy,
    activeFilter,
    normalizedQuery,
    activeSortBy,
    activeSortDir,
    collapsedSet,
    timingsById,
    agentMap,
  ]);

  // Filter counts
  const counts = useMemo(() => {
    let llm = 0;
    let tool = 0;
    let errors = 0;
    let retries = 0;
    let running = 0;
    let totalTokens = 0;
    for (const c of allCalls) {
      if (c.kind === "llm") llm += 1;
      if (c.kind === "tool") tool += 1;
      if (c.status === "failed") errors += 1;
      if (c.retries && c.retries.length > 0) retries += 1;
      if (c.status === "running" || c.status === "queued") running += 1;
      totalTokens +=
        (isFiniteNum(c.tokensIn) && c.tokensIn > 0 ? c.tokensIn : 0) +
        (isFiniteNum(c.tokensOut) && c.tokensOut > 0 ? c.tokensOut : 0);
    }
    return { all: allCalls.length, llm, tool, errors, retries, running, totalTokens };
  }, [allCalls]);

  const filterOptions: { key: NetworkFilter; label: string; count: number }[] = [
    { key: "all", label: text.filterAll, count: counts.all },
    { key: "llm", label: text.filterLlm, count: counts.llm },
    { key: "tool", label: text.filterTool, count: counts.tool },
    { key: "errors", label: text.filterErrors, count: counts.errors },
    { key: "retries", label: text.filterRetries, count: counts.retries },
    { key: "running", label: text.filterRunning, count: counts.running },
  ];

  const openEntry = activeOpenId ? hierarchy.byId.get(activeOpenId) ?? null : null;
  const openCall = openEntry?.call ?? null;
  const openTiming = openCall ? timingsById.get(openCall.id) ?? computeCallPhases(openCall, resolvedNow) : null;

  useEffect(() => {
    setShowFullJson(false);
    if (openCall?.status === "failed" && openCall.error) {
      setInspectorTab("error");
    }
  }, [activeOpenId]);

  const closeInspector = () => {
    const prevId = activeOpenId;
    setOpenId(null);
    if (prevId) {
      queueMicrotask(() => rowBtnRefs.current.get(prevId)?.focus());
    }
  };

  const handleRowKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>, idx: number, entry: HierarchyEntry, hasChildren: boolean) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      const next = visibleRows[Math.min(visibleRows.length - 1, idx + 1)];
      if (next) {
        rowBtnRefs.current.get(next.entry.call.id)?.focus();
        if (activeOpenId) setOpenId(next.entry.call.id);
      }
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      const prev = visibleRows[Math.max(0, idx - 1)];
      if (prev) {
        rowBtnRefs.current.get(prev.entry.call.id)?.focus();
        if (activeOpenId) setOpenId(prev.entry.call.id);
      }
    } else if (e.key === "Home") {
      e.preventDefault();
      const first = visibleRows[0];
      if (first) rowBtnRefs.current.get(first.entry.call.id)?.focus();
    } else if (e.key === "End") {
      e.preventDefault();
      const last = visibleRows[visibleRows.length - 1];
      if (last) rowBtnRefs.current.get(last.entry.call.id)?.focus();
    } else if (e.key === "ArrowRight" && hasChildren && collapsedSet.has(entry.call.id)) {
      e.preventDefault();
      toggleCollapse(entry.call.id);
    } else if (e.key === "ArrowLeft" && hasChildren && !collapsedSet.has(entry.call.id)) {
      e.preventDefault();
      toggleCollapse(entry.call.id);
    } else if (e.key === "Escape" && activeOpenId) {
      e.preventDefault();
      closeInspector();
    }
  };

  const handleCopy = async (key: string, content: string) => {
    try {
      await navigator.clipboard?.writeText(content);
    } catch {
      // Clipboard API may be unavailable in test sandboxes
    }
    setCopiedKey(key);
    window.setTimeout(() => {
      setCopiedKey((curr) => (curr === key ? null : curr));
    }, 1400);
  };

  const ariaSortOf = (field: NetworkSortField): "ascending" | "descending" | "none" => {
    if (activeSortBy !== field) return "none";
    return activeSortDir === "asc" ? "ascending" : "descending";
  };

  const sortIconOf = (field: NetworkSortField) => {
    if (activeSortBy !== field) return <ArrowUpDown size={12} aria-hidden="true" />;
    return activeSortDir === "asc" ? (
      <ArrowUp size={12} aria-hidden="true" />
    ) : (
      <ArrowDown size={12} aria-hidden="true" />
    );
  };

  const statusTextOf = (status: NetworkCallStatus) => {
    if (status === "done") return text.statusDone;
    if (status === "running") return text.statusRunning;
    if (status === "failed") return text.statusFailed;
    return text.statusQueued;
  };

  const reqPayload = useMemo(() => formatPrettyPayload(openCall?.request), [openCall?.request]);
  const resPayload = useMemo(() => formatPrettyPayload(openCall?.response), [openCall?.response]);

  const tabOrder: NetworkInspectorTab[] = ["request", "response", "error"];

  return (
    <section
      className={`aui-tool-calls-network${className ? ` ${className}` : ""}`}
      style={style}
      aria-label={title ?? text.title}
    >
      <style>{STYLES}</style>

      {/* Top Header & Filter/Search Controls */}
      <header className="aui-tool-calls-network-top">
        <div className="aui-tool-calls-network-title-row">
          <div className="aui-tool-calls-network-title-wrap">
            <Network size={16} aria-hidden="true" style={{ color: "var(--_accent)", flexShrink: 0 }} />
            <h3 className="aui-tool-calls-network-title">{title ?? text.title}</h3>
            {isLive ? (
              <span className="aui-tool-calls-network-live">
                <span className="aui-tool-calls-network-live-dot" aria-hidden="true" />
                <span>{text.liveBadge}</span>
              </span>
            ) : null}
          </div>

          <div className="aui-tool-calls-network-legend" aria-label={text.phasesTitle}>
            <span className="aui-tool-calls-network-legend-item">
              <span className="aui-tool-calls-network-swatch" style={{ background: "var(--_queued)" }} />
              <span>{text.phaseQueued}</span>
            </span>
            <span className="aui-tool-calls-network-legend-item">
              <span className="aui-tool-calls-network-swatch" style={{ background: "var(--_waiting)" }} />
              <span>{text.phaseWaiting}</span>
            </span>
            <span className="aui-tool-calls-network-legend-item">
              <span className="aui-tool-calls-network-swatch" style={{ background: "var(--_llm)" }} />
              <span>{text.phaseExec}</span>
            </span>
          </div>
        </div>

        <div className="aui-tool-calls-network-controls">
          <div
            className="aui-tool-calls-network-filters"
            role="radiogroup"
            aria-label={text.filterGroupAria}
          >
            {filterOptions.map((opt, idx) => {
              const checked = activeFilter === opt.key;
              return (
                <button
                  key={opt.key}
                  ref={(el) => {
                    filterBtnRefs.current[idx] = el;
                  }}
                  type="button"
                  role="radio"
                  aria-checked={checked}
                  tabIndex={checked ? 0 : -1}
                  className="aui-tool-calls-network-chip"
                  onClick={() => setFilter(opt.key)}
                  onKeyDown={(e) => {
                    let nextIdx: number | null = null;
                    if (e.key === "ArrowRight" || e.key === "ArrowDown") {
                      nextIdx = (idx + 1) % filterOptions.length;
                    } else if (e.key === "ArrowLeft" || e.key === "ArrowUp") {
                      nextIdx = (idx - 1 + filterOptions.length) % filterOptions.length;
                    } else if (e.key === "Home") {
                      nextIdx = 0;
                    } else if (e.key === "End") {
                      nextIdx = filterOptions.length - 1;
                    }
                    if (nextIdx !== null) {
                      e.preventDefault();
                      setFilter(filterOptions[nextIdx].key);
                      filterBtnRefs.current[nextIdx]?.focus();
                    }
                  }}
                >
                  <span>{opt.label}</span>
                  <span className="aui-tool-calls-network-chip-count">{opt.count}</span>
                </button>
              );
            })}
          </div>

          <div className="aui-tool-calls-network-search-wrap">
            <Search size={15} className="aui-tool-calls-network-search-icon" aria-hidden="true" />
            <input
              type="search"
              className="aui-tool-calls-network-search"
              value={activeQuery}
              placeholder={text.searchPlaceholder}
              aria-label={text.searchAria}
              onChange={(e) => setQuery(e.target.value)}
            />
            {activeQuery ? (
              <button
                type="button"
                className="aui-tool-calls-network-clear"
                aria-label={text.clearSearch}
                onClick={() => setQuery("")}
              >
                <X size={15} aria-hidden="true" />
              </button>
            ) : null}
          </div>
        </div>
      </header>

      {/* Main Split Body */}
      <div
        className={`aui-tool-calls-network-workspace${openCall && !isSheetViewport ? " has-side-inspector" : ""}`}
      >
        <div className="aui-tool-calls-network-grid-pane" role="treegrid" aria-label={title ?? text.title}>
          {/* Sortable Column Headers */}
          <div className="aui-tool-calls-network-cols" role="row">
            <div role="columnheader" aria-sort={ariaSortOf("name")} className="aui-tool-calls-network-col-header">
              <button
                type="button"
                className="aui-tool-calls-network-col-btn"
                onClick={() => toggleSort("name")}
              >
                <span>{text.colName}</span>
                {sortIconOf("name")}
              </button>
            </div>
            <div role="columnheader" className="aui-tool-calls-network-col-static aui-tool-calls-network-col-agent">
              {text.colAgent}
            </div>
            <div role="columnheader" aria-sort={ariaSortOf("status")} className="aui-tool-calls-network-col-header">
              <button
                type="button"
                className="aui-tool-calls-network-col-btn"
                onClick={() => toggleSort("status")}
              >
                <span>{text.colStatus}</span>
                {sortIconOf("status")}
              </button>
            </div>
            <div
              role="columnheader"
              aria-sort={ariaSortOf("size")}
              className="aui-tool-calls-network-col-header aui-tool-calls-network-col-size"
            >
              <button
                type="button"
                className="aui-tool-calls-network-col-btn"
                onClick={() => toggleSort("size")}
              >
                <span>{text.colSize}</span>
                {sortIconOf("size")}
              </button>
            </div>
            <div role="columnheader" aria-sort={ariaSortOf("duration")} className="aui-tool-calls-network-col-header">
              <button
                type="button"
                className="aui-tool-calls-network-col-btn"
                onClick={() => toggleSort("duration")}
              >
                <span>{text.colWaterfall}</span>
                {sortIconOf("duration")}
              </button>
            </div>
          </div>

          {/* Call Rows */}
          {allCalls.length === 0 ? (
            <div className="aui-tool-calls-network-empty">
              <Network size={22} aria-hidden="true" />
              <strong style={{ color: "var(--_fg)", fontSize: 14 }}>{text.emptyTitle}</strong>
              <span style={{ fontSize: 12.5, maxWidth: 420 }}>{text.emptyDescription}</span>
            </div>
          ) : visibleRows.length === 0 ? (
            <div className="aui-tool-calls-network-empty">
              <Search size={20} aria-hidden="true" />
              <strong style={{ color: "var(--_fg)", fontSize: 14 }}>{text.noMatchesTitle}</strong>
              <span style={{ fontSize: 12.5, maxWidth: 420 }}>{text.noMatchesDescription}</span>
            </div>
          ) : (
            <div
              className="aui-tool-calls-network-rows"
              style={{ "--_list-max-h": `${Math.max(4, rows) * 49}px` } as CSSProperties}
            >
              {visibleRows.map(({ entry, effectiveDepth, hasChildren }, idx) => {
                const { call } = entry;
                const timing = timingsById.get(call.id) ?? computeCallPhases(call, resolvedNow);
                const sizeInfo = formatNetworkSize(call);
                const ag = agentMap.get(call.agent) ?? {
                  id: call.agent,
                  name: call.agent,
                  color: AGENT_PALETTE[0],
                };
                const isOpen = activeOpenId === call.id;
                const isCollapsed = collapsedSet.has(call.id);

                const leftPct = Math.min(96, Math.max(0, (timing.start / axisMax) * 100));
                const widthPct = Math.min(
                  100 - leftPct,
                  Math.max(3, (timing.total / axisMax) * 100),
                );
                const totalSafe = Math.max(1, timing.total);
                const qPct = (timing.queued / totalSafe) * 100;
                const wPct = (timing.waiting / totalSafe) * 100;
                const ePct = Math.max(0, 100 - qPct - wPct);

                const statusDisplay =
                  call.code !== undefined
                    ? `${call.code}`
                    : statusTextOf(call.status);
                const rowAria = [
                  call.name,
                  call.detail,
                  `${call.kind === "llm" ? text.kindLlm : text.kindTool} · ${ag.name}`,
                  `${statusTextOf(call.status)}${call.code ? ` ${call.code}` : ""}`,
                  formatNetworkDuration(timing.total),
                ]
                  .filter(Boolean)
                  .join(", ");

                const indentPx = Math.min(28, effectiveDepth * 12);

                return (
                  <div
                    key={call.id}
                    role="row"
                    aria-level={effectiveDepth + 1}
                    aria-selected={isOpen}
                    className={`aui-tool-calls-network-row${hasChildren ? " has-fold" : ""}${isOpen ? " is-open" : ""}${call.status === "failed" ? " is-failed" : ""}`}
                  >
                    {hasChildren ? (
                      <button
                        type="button"
                        className="aui-tool-calls-network-fold"
                        aria-expanded={!isCollapsed}
                        aria-label={`${call.name} ${isCollapsed ? text.expandRow : text.collapseRow}`}
                        onClick={() => toggleCollapse(call.id)}
                      >
                        {isCollapsed ? (
                          <ChevronRight size={15} aria-hidden="true" />
                        ) : (
                          <ChevronDown size={15} aria-hidden="true" />
                        )}
                      </button>
                    ) : null}

                    <button
                      ref={(el) => {
                        if (el) rowBtnRefs.current.set(call.id, el);
                        else rowBtnRefs.current.delete(call.id);
                      }}
                      type="button"
                      className="aui-tool-calls-network-row-btn"
                      aria-label={rowAria}
                      aria-expanded={isOpen}
                      tabIndex={idx === 0 || isOpen ? 0 : -1}
                      onClick={() => setOpenId(isOpen ? null : call.id)}
                      onKeyDown={(e) => handleRowKeyDown(e, idx, entry, hasChildren)}
                    >
                      {/* Name + Kind + Detail */}
                      <span
                        className="aui-tool-calls-network-cell"
                        style={indentPx > 0 ? { paddingLeft: `${8 + indentPx}px` } : undefined}
                      >
                        {call.icon ? (
                          <span aria-hidden="true" style={{ display: "inline-flex", flexShrink: 0 }}>
                            {call.icon}
                          </span>
                        ) : call.kind === "llm" ? (
                          <Cpu size={13} aria-hidden="true" style={{ color: "var(--_llm)", flexShrink: 0 }} />
                        ) : (
                          <Wrench size={13} aria-hidden="true" style={{ color: "var(--_tool)", flexShrink: 0 }} />
                        )}

                        <span className="aui-tool-calls-network-name-stack">
                          <span className="aui-tool-calls-network-name-line">
                            <span className={`aui-tool-calls-network-kind-tag is-${call.kind}`}>
                              {call.kind === "llm" ? text.kindLlm : text.kindTool}
                            </span>
                            <span className="aui-tool-calls-network-call-name" title={call.name}>
                              {call.name}
                            </span>
                            {call.retries && call.retries.length > 0 ? (
                              <span className="aui-tool-calls-network-retry-badge">
                                <RotateCcw size={9} aria-hidden="true" />
                                {call.retries.length}
                              </span>
                            ) : null}
                          </span>
                          {call.detail ? (
                            <span className="aui-tool-calls-network-call-detail" title={call.detail}>
                              {call.detail}
                            </span>
                          ) : null}
                        </span>
                      </span>

                      {/* Agent */}
                      <span className="aui-tool-calls-network-cell aui-tool-calls-network-cell-agent">
                        <NetworkPixelMark
                          seed={ag.id}
                          color={ag.color}
                          twinkle={call.status === "running"}
                        />
                        <span
                          style={{
                            fontSize: 12,
                            color: "var(--_fg-dim)",
                            whiteSpace: "nowrap",
                            overflow: "hidden",
                            textOverflow: "ellipsis",
                          }}
                        >
                          {ag.name}
                        </span>
                      </span>

                      {/* Status / Code */}
                      <span className="aui-tool-calls-network-cell">
                        <span className={`aui-tool-calls-network-status-pill is-${call.status}`}>
                          {call.status === "running" ? (
                            <Loader2 size={11} className="aui-tool-calls-network-spin" aria-hidden="true" />
                          ) : null}
                          <span>{statusDisplay}</span>
                        </span>
                      </span>

                      {/* Size / Tokens */}
                      <span className="aui-tool-calls-network-cell aui-tool-calls-network-cell-size">
                        <span className="aui-tool-calls-network-mono">{sizeInfo.text}</span>
                      </span>

                      {/* Duration + 3-Phase Waterfall */}
                      <span className="aui-tool-calls-network-cell aui-tool-calls-network-wf-cell">
                        <span className="aui-tool-calls-network-wf-top">
                          <span>{formatNetworkDuration(timing.total)}</span>
                        </span>
                        <span className="aui-tool-calls-network-wf-track" aria-hidden="true">
                          <span
                            className="aui-tool-calls-network-wf-bar"
                            style={{ left: `${leftPct}%`, width: `${widthPct}%` }}
                          >
                            {qPct > 0 ? (
                              <span
                                className="aui-tool-calls-network-seg-queued"
                                style={{ width: `${qPct}%` }}
                              />
                            ) : null}
                            {wPct > 0 ? (
                              <span
                                className="aui-tool-calls-network-seg-waiting"
                                style={{ width: `${wPct}%` }}
                              />
                            ) : null}
                            <span
                              className={`aui-tool-calls-network-seg-exec is-${call.kind}${call.status === "failed" ? " is-failed" : ""}`}
                              style={{ width: `${ePct}%` }}
                            />
                          </span>
                        </span>
                      </span>
                    </button>
                  </div>
                );
              })}
            </div>
          )}
        </div>

        {/* Detail Inspector (Side Panel on Desktop, Safe-Area Bottom Sheet / Card on <900px or Narrow Container) */}
        {openCall && openTiming ? (
          <aside
            className={`aui-tool-calls-network-inspector${isSheetViewport ? " is-sheet" : ""}`}
            data-inspector-mode={isSheetViewport ? "sheet" : "panel"}
            aria-label={openCall.name}
          >
            <div className="aui-tool-calls-network-inspector-head">
              <div style={{ minWidth: 0 }}>
                <h4 className="aui-tool-calls-network-inspector-title">{openCall.name}</h4>
                <div style={{ fontSize: 12, color: "var(--_muted)", marginTop: 3 }}>
                  {openCall.detail ? `${openCall.detail} · ` : ""}
                  {statusTextOf(openCall.status)}
                  {openCall.code !== undefined ? ` (${openCall.code})` : ""} ·{" "}
                  {formatNetworkDuration(openTiming.total)}
                </div>
              </div>
              <button
                type="button"
                className="aui-tool-calls-network-close"
                aria-label={text.closeInspector}
                onClick={closeInspector}
              >
                <X size={16} aria-hidden="true" />
              </button>
            </div>

            <div className="aui-tool-calls-network-tabs" role="tablist">
              {tabOrder.map((tabKey, idx) => {
                const selected = inspectorTab === tabKey;
                const tabLabel =
                  tabKey === "request"
                    ? text.tabRequest
                    : tabKey === "response"
                      ? text.tabResponse
                      : text.tabError;
                return (
                  <button
                    key={tabKey}
                    ref={(el) => {
                      tabBtnRefs.current[idx] = el;
                    }}
                    type="button"
                    role="tab"
                    aria-selected={selected}
                    tabIndex={selected ? 0 : -1}
                    className="aui-tool-calls-network-tab"
                    onClick={() => setInspectorTab(tabKey)}
                    onKeyDown={(e) => {
                      let nextIdx: number | null = null;
                      if (e.key === "ArrowRight") nextIdx = (idx + 1) % tabOrder.length;
                      else if (e.key === "ArrowLeft") nextIdx = (idx - 1 + tabOrder.length) % tabOrder.length;
                      else if (e.key === "Home") nextIdx = 0;
                      else if (e.key === "End") nextIdx = tabOrder.length - 1;
                      if (nextIdx !== null) {
                        e.preventDefault();
                        setInspectorTab(tabOrder[nextIdx]);
                        tabBtnRefs.current[nextIdx]?.focus();
                      }
                    }}
                  >
                    <span>{tabLabel}</span>
                    {tabKey === "error" && (openCall.error || (openCall.retries && openCall.retries.length > 0)) ? (
                      <AlertTriangle size={13} aria-hidden="true" style={{ color: "var(--_err)" }} />
                    ) : null}
                  </button>
                );
              })}
            </div>

            <div className="aui-tool-calls-network-panel" role="tabpanel">
              {inspectorTab === "request" ? (
                reqPayload.formatted ? (
                  <>
                    <div className="aui-tool-calls-network-json-toolbar">
                      <span style={{ fontSize: 12, color: "var(--_muted)" }}>
                        {openCall.tokensIn ? `입력 ${formatCompactCount(openCall.tokensIn)} tok` : "Payload"}
                      </span>
                      <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                        {reqPayload.truncated ? (
                          <button
                            type="button"
                            className="aui-tool-calls-network-action-btn"
                            onClick={() => setShowFullJson((v) => !v)}
                          >
                            {showFullJson ? text.showLess : text.showAll}
                          </button>
                        ) : null}
                        <button
                          type="button"
                          className="aui-tool-calls-network-action-btn"
                          onClick={() => handleCopy("req", reqPayload.formatted)}
                        >
                          {copiedKey === "req" ? (
                            <Check size={13} aria-hidden="true" />
                          ) : (
                            <Copy size={13} aria-hidden="true" />
                          )}
                          <span>{copiedKey === "req" ? text.copiedJson : text.copyJson}</span>
                        </button>
                      </div>
                    </div>
                    <pre className="aui-tool-calls-network-pre">
                      {showFullJson ? reqPayload.formatted : reqPayload.preview}
                    </pre>
                  </>
                ) : (
                  <div style={{ fontSize: 12.5, color: "var(--_muted)" }}>{text.noPayload}</div>
                )
              ) : null}

              {inspectorTab === "response" ? (
                resPayload.formatted ? (
                  <>
                    <div className="aui-tool-calls-network-json-toolbar">
                      <span style={{ fontSize: 12, color: "var(--_muted)" }}>
                        {openCall.tokensOut
                          ? `출력 ${formatCompactCount(openCall.tokensOut)} tok`
                          : formatNetworkSize(openCall).text}
                      </span>
                      <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                        {resPayload.truncated ? (
                          <button
                            type="button"
                            className="aui-tool-calls-network-action-btn"
                            onClick={() => setShowFullJson((v) => !v)}
                          >
                            {showFullJson ? text.showLess : text.showAll}
                          </button>
                        ) : null}
                        <button
                          type="button"
                          className="aui-tool-calls-network-action-btn"
                          onClick={() => handleCopy("res", resPayload.formatted)}
                        >
                          {copiedKey === "res" ? (
                            <Check size={13} aria-hidden="true" />
                          ) : (
                            <Copy size={13} aria-hidden="true" />
                          )}
                          <span>{copiedKey === "res" ? text.copiedJson : text.copyJson}</span>
                        </button>
                      </div>
                    </div>
                    <pre className="aui-tool-calls-network-pre">
                      {showFullJson ? resPayload.formatted : resPayload.preview}
                    </pre>
                  </>
                ) : (
                  <div style={{ fontSize: 12.5, color: "var(--_muted)" }}>{text.noPayload}</div>
                )
              ) : null}

              {inspectorTab === "error" ? (
                <>
                  {openCall.error ? (
                    <div className="aui-tool-calls-network-error-box" role="alert">
                      <AlertTriangle size={15} aria-hidden="true" style={{ flexShrink: 0, marginTop: 1 }} />
                      <span>{openCall.error}</span>
                    </div>
                  ) : (
                    <div style={{ fontSize: 12.5, color: "var(--_muted)" }}>{text.noErrors}</div>
                  )}

                  <div style={{ fontSize: 12, fontWeight: 650, color: "var(--_fg)" }}>
                    {text.phasesTitle}
                  </div>
                  <div className="aui-tool-calls-network-phase-list">
                    <div className="aui-tool-calls-network-phase-card">
                      <span style={{ fontSize: 11, color: "var(--_muted)" }}>{text.phaseQueued}</span>
                      <strong className="aui-tool-calls-network-mono">
                        {formatNetworkDuration(openTiming.queued)}
                      </strong>
                    </div>
                    <div className="aui-tool-calls-network-phase-card">
                      <span style={{ fontSize: 11, color: "var(--_muted)" }}>{text.phaseWaiting}</span>
                      <strong className="aui-tool-calls-network-mono">
                        {formatNetworkDuration(openTiming.waiting)}
                      </strong>
                    </div>
                    <div className="aui-tool-calls-network-phase-card">
                      <span style={{ fontSize: 11, color: "var(--_muted)" }}>{text.phaseExec}</span>
                      <strong className="aui-tool-calls-network-mono">
                        {formatNetworkDuration(openTiming.exec)}
                      </strong>
                    </div>
                  </div>

                  {openCall.retries && openCall.retries.length > 0 ? (
                    <>
                      <div style={{ fontSize: 12, fontWeight: 650, color: "var(--_fg)" }}>
                        {text.retriesTitle} ({openCall.retries.length})
                      </div>
                      <ul className="aui-tool-calls-network-retry-list">
                        {openCall.retries.map((attempt, i) => (
                          <li key={i} className="aui-tool-calls-network-retry-item">
                            <div style={{ display: "flex", justifyContent: "space-between", gap: 8 }}>
                              <strong>
                                #{i + 1} · +{formatNetworkDuration(attempt.start)}
                              </strong>
                              <span className="aui-tool-calls-network-mono">
                                {attempt.code ? `${attempt.code} · ` : ""}
                                {formatNetworkDuration(attempt.duration)}
                              </span>
                            </div>
                            {attempt.error ? (
                              <span style={{ color: "var(--_err)" }}>{attempt.error}</span>
                            ) : null}
                          </li>
                        ))}
                      </ul>
                    </>
                  ) : null}
                </>
              ) : null}
            </div>
          </aside>
        ) : null}
      </div>

      {/* Footer Summary */}
      <footer className="aui-tool-calls-network-footer">
        <div style={{ display: "flex", flexWrap: "wrap", gap: "6px 12px" }}>
          <span>
            <strong style={{ color: "var(--_fg)" }}>{visibleRows.length}</strong> / {counts.all}{" "}
            {text.footerCalls}
          </span>
          {counts.totalTokens > 0 ? (
            <span>
              <strong style={{ color: "var(--_fg)" }}>{formatCompactCount(counts.totalTokens)}</strong>{" "}
              {text.footerTokens}
            </span>
          ) : null}
          <span>{formatNetworkDuration(axisMax)}</span>
        </div>

        <div className="aui-tool-calls-network-agents">
          {[...agentMap.values()].map((ag) => (
            <span
              key={ag.id}
              style={{ display: "inline-flex", alignItems: "center", gap: 5, fontSize: 11.5 }}
            >
              <NetworkPixelMark seed={ag.id} color={ag.color} />
              <span>{ag.name}</span>
            </span>
          ))}
        </div>
      </footer>
    </section>
  );
}

const DEMO_AGENTS: NetworkAgent[] = [
  { id: "planner", name: "Planner" },
  { id: "coder", name: "Coder" },
  { id: "verifier", name: "Verifier" },
];

const DEFAULT_DEMO_CALLS: NetworkCall[] = [
  {
    id: "c-plan-1",
    agent: "planner",
    kind: "llm",
    name: "claude-opus-4-6",
    detail: "릴리스 변경 범위 및 회귀 검증 계획 수립",
    status: "done",
    start: 0,
    end: 6800,
    phases: { queued: 140, waiting: 1520 },
    tokensIn: 4820,
    tokensOut: 1640,
    code: 200,
    request: {
      model: "claude-opus-4-6",
      temperature: 0.2,
      messages: [{ role: "user", content: "결제 쿠폰 반올림 이슈 원인과 수정 단계를 도출하세요." }],
    },
    response: {
      stop_reason: "tool_use",
      plan_steps: ["billing/coupon.ts 정밀도 수정", "모바일 푸터 여백 보정", "단위 테스트 추가"],
    },
    children: [
      {
        id: "c-tool-search",
        agent: "planner",
        kind: "tool",
        name: "repo.search_code",
        detail: "Math.round in src/billing/",
        status: "done",
        start: 2100,
        end: 3450,
        phases: { queued: 60, waiting: 190 },
        bytes: 14_820,
        code: 200,
        request: { query: "Math.round path:src/billing/", limit: 20 },
        response: { matches: 3, files: ["src/billing/coupon.ts", "src/billing/summary.ts"] },
      },
      {
        id: "c-tool-read",
        agent: "planner",
        kind: "tool",
        name: "repo.read_file",
        detail: "src/billing/coupon.ts#L40-L110",
        status: "done",
        start: 3600,
        end: 4300,
        phases: { queued: 35, waiting: 95 },
        bytes: 6_240,
        code: 200,
        request: { path: "src/billing/coupon.ts", startLine: 40, endLine: 110 },
        response: { lines: 71, encoding: "utf-8" },
      },
    ],
  },
  {
    id: "c-code-1",
    agent: "coder",
    kind: "llm",
    name: "gpt-5.2-codex",
    detail: "정수 센트 기반 합산 패치 생성",
    status: "done",
    start: 7100,
    end: 16_400,
    phases: { queued: 210, waiting: 2400 },
    tokensIn: 12_300,
    tokensOut: 3_420,
    code: 200,
    retries: [{ start: 7100, duration: 1200, code: 429, error: "Rate limit exceeded on tier bucket" }],
    request: { model: "gpt-5.2-codex", reasoning_effort: "high", files: ["src/billing/coupon.ts"] },
    response: { stop_reason: "end_turn", patched_files: 2 },
    children: [
      {
        id: "c-tool-edit",
        agent: "coder",
        kind: "tool",
        name: "workspace.apply_patch",
        detail: "src/billing/coupon.ts (+18 -9)",
        status: "done",
        start: 14_200,
        end: 15_900,
        phases: { queued: 40, waiting: 120 },
        bytes: 3_180,
        code: 200,
        request: { file: "src/billing/coupon.ts", hunks: 2 },
        response: { applied: true },
      },
    ],
  },
  {
    id: "c-verify-1",
    agent: "verifier",
    kind: "tool",
    name: "vitest.run_suite",
    detail: "tests/billing-coupon.test.ts",
    status: "running",
    start: 16_800,
    phases: { queued: 90, waiting: 420 },
    bytes: 8_920,
    request: { target: "tests/billing-coupon.test.ts", reporter: "json" },
  },
];

export function ToolCallsNetworkDemo({ variant, state }: ToolCallsNetworkDemoProps = {}) {
  const mode = state ?? variant ?? "default";

  if (mode === "empty") {
    return <ToolCallsNetwork title="실행 대기 중 — 호출 네트워크" calls={[]} agents={DEMO_AGENTS} />;
  }

  if (mode === "error") {
    const errorCalls: NetworkCall[] = [
      ...DEFAULT_DEMO_CALLS.slice(0, 2),
      {
        id: "c-err-gateway",
        agent: "verifier",
        kind: "tool",
        name: "staging.verify_webhook",
        detail: "POST /api/webhooks/stripe-signature-verify",
        status: "failed",
        start: 16_900,
        end: 24_300,
        phases: { queued: 180, waiting: 4900 },
        bytes: 2_048,
        code: 502,
        error: "Upstream gateway timeout (502 Bad Gateway): 서명 검증 워커 응답 지연 5000ms 초과",
        retries: [
          { start: 16_900, duration: 2100, code: 503, error: "Service temporarily unavailable" },
          { start: 19_200, duration: 2400, code: 502, error: "Bad gateway from edge worker" },
        ],
        request: { endpoint: "/api/webhooks/stripe-signature-verify", timeoutMs: 5000 },
        response: { error: "bad_gateway", trace_id: "tr_99481a7f" },
      },
    ];
    return (
      <ToolCallsNetwork
        title="스테이징 검증 오류 트레이스"
        calls={errorCalls}
        agents={DEMO_AGENTS}
        now={25_000}
        defaultOpenId="c-err-gateway"
      />
    );
  }

  if (mode === "long") {
    const bigPayload = {
      suite: "agentdesk-ui-kit/r3-cleanroom-execution-traces",
      environment: "remote-runner",
      assertions: Array.from({ length: 18 }, (_, i) => ({
        index: i + 1,
        check: `viewport_touch_target_check_${i + 1}_minimum_44x44_pixels`,
        passed: true,
        measuredMinEdgePx: 44 + (i % 6),
      })),
    };
    const longCalls: NetworkCall[] = Array.from({ length: 16 }, (_, idx) => ({
      id: `long-${idx + 1}`,
      agent: DEMO_AGENTS[idx % DEMO_AGENTS.length].id,
      kind: idx % 3 === 0 ? "llm" : "tool",
      name:
        idx % 3 === 0
          ? "claude-sonnet-4-6"
          : `mcp.inspector.verify_module_${idx + 1}_long_identifier`,
      detail: `배치 모듈 #${idx + 1} 스키마 및 응답 무결성 점검`,
      status: idx === 15 ? "running" : idx === 11 ? "failed" : "done",
      start: idx * 1800,
      end: idx === 15 ? undefined : idx * 1800 + 1450,
      phases: { queued: 80 + (idx % 4) * 30, waiting: 260 + (idx % 5) * 140 },
      tokensIn: idx % 3 === 0 ? 6400 + idx * 310 : undefined,
      tokensOut: idx % 3 === 0 ? 1920 + idx * 115 : undefined,
      bytes: idx % 3 !== 0 ? 9400 + idx * 1250 : undefined,
      code: idx === 11 ? 422 : 200,
      error: idx === 11 ? "스키마 필드 타입 불일치: expected number, got string" : undefined,
      request: bigPayload,
      response: bigPayload,
    }));
    return (
      <ToolCallsNetwork
        title="대량 스트리밍 호출 네트워크 (16건)"
        calls={longCalls}
        agents={DEMO_AGENTS}
        now={30_200}
        defaultOpenId="long-1"
      />
    );
  }

  return (
    <ToolCallsNetwork
      title="릴리스 v2.4 — 모델 · 도구 호출 네트워크"
      calls={DEFAULT_DEMO_CALLS}
      agents={DEMO_AGENTS}
      now={21_500}
    />
  );
}

export default ToolCallsNetwork;
