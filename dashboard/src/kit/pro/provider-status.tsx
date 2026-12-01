"use client";
// Clean-room implementation from the public provider-status specification and reference screenshots.
// No external Pro source, bundle, or original personal sample copy is used.

import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import {
  AlertTriangle,
  ArrowUpRight,
  CheckCircle2,
  CircleHelp,
  ChevronDown,
  ChevronUp,
  Loader2,
  RotateCw,
  XCircle,
} from "lucide-react";

/** `unknown` means the host cannot tell, which must not look healthy. */
export type ProviderHealth = "operational" | "degraded" | "outage" | "unknown";
export type IncidentStage = "investigating" | "identified" | "monitoring" | "resolved";

export interface ProviderDay {
  date: string;
  uptime: number | null;
  status?: ProviderHealth | "nodata";
  note?: string;
}

export interface IncidentUpdate {
  stage: IncidentStage;
  at: string | Date;
  message: string;
}

export interface ProviderIncident {
  id: string;
  title: string;
  startedAt?: string;
  updates: IncidentUpdate[];
  url?: string;
}

export interface ProviderStatusItem {
  id: string;
  name: string;
  mark?: ReactNode;
  detail?: string;
  status: ProviderHealth;
  /** Omit when latency is not measured; the cell shows a dash. */
  latencyMs?: number;
  days: ProviderDay[];
  incident?: ProviderIncident;
}

export interface ProviderStatusLabels {
  status: Record<ProviderHealth, string>;
  count: (status: ProviderHealth, count: number) => string;
  provider: string;
  statusHeading: string;
  latency: string;
  last30Days: string;
  refreshNow: string;
  checking: string;
  refreshIn: (seconds: number) => string;
  refreshed: string;
  refreshFailed: (message: string) => string;
  today: string;
  noData: string;
  dayTip: (label: string, status: string, uptime: string | null, note: string | undefined) => string;
  uptimeLabel: (name: string, percent: string, outageDays: number, degradedDays: number) => string;
  incidentToggle: (name: string, status: string, open: boolean, title: string) => string;
  statusPage: string;
  stage: Record<IncidentStage, string>;
}

const DEFAULT_LABELS: ProviderStatusLabels = {
  status: { operational: "Operational", degraded: "Degraded", outage: "Outage", unknown: "Unknown" },
  count: (status, count) => `${count} ${status}`,
  provider: "Provider",
  statusHeading: "Status",
  latency: "p50",
  last30Days: "Last 30 days",
  refreshNow: "Refresh now",
  checking: "Checking…",
  refreshIn: (seconds) => `Refresh in ${seconds}s`,
  refreshed: "Provider status refreshed.",
  refreshFailed: (message) => `Refresh failed: ${message}`,
  today: "Today",
  noData: "No data",
  dayTip: (label, status, uptime, note) => `${label} · ${status}${uptime ? ` (${uptime}%)` : ""}${note ? ` — ${note}` : ""}`,
  uptimeLabel: (name, percent, outageDays, degradedDays) => {
    const parts = [`${percent}%`];
    if (outageDays > 0) parts.push(`${outageDays} ${outageDays === 1 ? "day" : "days"} with an outage`);
    if (degradedDays > 0) parts.push(`${degradedDays} degraded`);
    return `${name} uptime over the last 30 days: ${parts.join(", ")}. Use the arrow keys to inspect each day.`;
  },
  incidentToggle: (name, status, open, title) => `${name}, ${status}. ${open ? "Hide" : "Show"} incident: ${title}`,
  statusPage: "Status page",
  stage: { investigating: "Investigating", identified: "Identified", monitoring: "Monitoring", resolved: "Resolved" },
};

export interface ProviderStatusProps {
  providers?: ProviderStatusItem[];
  onRefresh?: (signal: AbortSignal) => Promise<ProviderStatusItem[] | void>;
  refreshInterval?: number | null;
  loading?: boolean;
  error?: string | null;
  title?: string;
  expandedId?: string | null;
  defaultExpandedId?: string | null;
  onExpandedChange?: (id: string | null) => void;
  onOpenIncident?: (provider: ProviderStatusItem, incident: ProviderIncident) => void;
  footnote?: ReactNode;
  notice?: string;
  /** Set false when no uptime history exists: hides the 30-day bar, uptime percentage and column heads. */
  history?: boolean;
  labels?: Partial<ProviderStatusLabels>;
  className?: string;
  style?: CSSProperties;
}

export function AnthropicMark({ title }: { title?: string }) {
  return (
    <svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden={!title}>
      {title ? <title>{title}</title> : null}
      <path
        d="M6.4 3.5L2.6 14.5H4.7L5.5 12H9.1L9.9 14.5H12L8.2 3.5H6.4ZM6.1 10.2L7.3 6.3L8.5 10.2H6.1ZM11.7 3.5L15.3 14.5H13.3L9.7 3.5H11.7Z"
        fill="currentColor"
      />
    </svg>
  );
}

export function OpenaiMark({ title }: { title?: string }) {
  return (
    <svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden={!title}>
      {title ? <title>{title}</title> : null}
      <circle cx="9" cy="9" r="6.2" stroke="currentColor" strokeWidth="1.4" />
      <polygon
        points="9,4.5 12.9,6.8 12.9,11.2 9,13.5 5.1,11.2 5.1,6.8"
        stroke="currentColor"
        strokeWidth="1.2"
      />
    </svg>
  );
}

export function GeminiColorMark({ title }: { title?: string }) {
  return (
    <svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden={!title}>
      {title ? <title>{title}</title> : null}
      <defs>
        <linearGradient id="aui-ps-gem" x1="2" y1="2" x2="16" y2="16" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#4285F4" />
          <stop offset="50%" stopColor="#9B72CB" />
          <stop offset="100%" stopColor="#34A853" />
        </linearGradient>
      </defs>
      <path
        d="M9 2C9.5 6.1 11.9 8.5 16 9C11.9 9.5 9.5 11.9 9 16C8.5 11.9 6.1 9.5 2 9C6.1 8.5 8.5 6.1 9 2Z"
        fill="url(#aui-ps-gem)"
      />
    </svg>
  );
}

export function MistralColorMark({ title }: { title?: string }) {
  return (
    <svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden={!title}>
      {title ? <title>{title}</title> : null}
      <rect x="3" y="4" width="3" height="2.5" fill="#F7D046" />
      <rect x="12" y="4" width="3" height="2.5" fill="#F7D046" />
      <rect x="3" y="6.5" width="5" height="2.5" fill="#F2A73B" />
      <rect x="10" y="6.5" width="5" height="2.5" fill="#F2A73B" />
      <rect x="3" y="9" width="12" height="2.5" fill="#EE792F" />
      <rect x="3" y="11.5" width="3" height="2.5" fill="#E53935" />
      <rect x="7.5" y="11.5" width="3" height="2.5" fill="#E53935" />
      <rect x="12" y="11.5" width="3" height="2.5" fill="#E53935" />
    </svg>
  );
}

export function XaiMark({ title }: { title?: string }) {
  return (
    <svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden={!title}>
      {title ? <title>{title}</title> : null}
      <path
        d="M3.2 5.2L8.8 14H6.7L2.2 6.8L3.2 5.2ZM2.8 14L11.6 4H13.7L4.9 14H2.8ZM13.2 6.8H15V14H13.2V6.8Z"
        fill="currentColor"
      />
    </svg>
  );
}

export function AwsMark({ title }: { title?: string }) {
  return (
    <svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden={!title}>
      {title ? <title>{title}</title> : null}
      <text
        x="9"
        y="9.8"
        textAnchor="middle"
        fill="currentColor"
        fontSize="6.4"
        fontWeight="700"
        fontFamily="ui-sans-serif, system-ui, sans-serif"
      >
        aws
      </text>
      <path
        d="M3.5 12.2C6.8 14.3 11.2 14.3 14.5 12.2M13.2 11.6L14.7 12.1L14.1 13.5"
        stroke="currentColor"
        strokeWidth="1.2"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function make30Days(
  degradedIndices: number[],
  outageIndices: number[],
  targetAvgUptime: number
): ProviderDay[] {
  const baseDate = Date.UTC(2025, 10, 1);
  const days: ProviderDay[] = [];
  for (let i = 0; i < 30; i += 1) {
    const dt = new Date(baseDate + i * 86_400_000);
    const iso = `${dt.getUTCFullYear()}-${String(dt.getUTCMonth() + 1).padStart(
      2,
      "0"
    )}-${String(dt.getUTCDate()).padStart(2, "0")}`;
    if (outageIndices.includes(i)) {
      days.push({
        date: iso,
        uptime: 94.6,
        status: "outage",
        note: "Elevated 5xx error rates",
      });
    } else if (degradedIndices.includes(i)) {
      days.push({
        date: iso,
        uptime: 99.35,
        status: "degraded",
        note: "Increased tail latency",
      });
    } else {
      days.push({ date: iso, uptime: 100, status: "operational" });
    }
  }
  // Calibrate healthy days slightly so average matches exact displayed percentage
  const currentSum = days.reduce((s, d) => s + (d.uptime ?? 100), 0);
  const desiredSum = targetAvgUptime * 30;
  const diff = desiredSum - currentSum;
  const firstHealthy = days.find((d) => d.status === "operational");
  if (firstHealthy && Math.abs(diff) < 8) {
    firstHealthy.uptime = Math.min(100, Math.max(99.9, 100 + diff));
  }
  return days;
}

export function sampleProviders(check = 0): ProviderStatusItem[] {
  const resolved = check % 11 >= 4;
  return [
    {
      id: "anthropic",
      name: "Anthropic",
      mark: <AnthropicMark />,
      detail: "Claude Opus 5.5, Sonnet 5.5",
      status: "operational",
      latencyMs: 412,
      days: make30Days([11, 23], [], 99.96),
    },
    {
      id: "openai",
      name: "OpenAI",
      mark: <OpenaiMark />,
      detail: "GPT-6.1 Sol, GPT-6 Luna",
      status: resolved ? "operational" : "outage",
      latencyMs: resolved ? 490 : 2140,
      days: make30Days([19], resolved ? [5] : [5, 29], 99.61),
      incident: {
        id: "inc-openai-sol",
        title: "Elevated error rates on GPT-6.1 Sol",
        startedAt: "Started 14:02 UTC",
        url: "#openai-status",
        updates: resolved
          ? [
              {
                stage: "resolved",
                at: "14:38 UTC",
                message: "Traffic rebalanced across backup clusters; error rates are back to baseline.",
              },
              {
                stage: "investigating",
                at: "14:02 UTC",
                message:
                  "We are seeing elevated 5xx errors on the Responses API for GPT-6.1 Sol. GPT-6 Luna is not affected.",
              },
            ]
          : [
              {
                stage: "investigating",
                at: "14:02 UTC",
                message:
                  "We are seeing elevated 5xx errors on the Responses API for GPT-6.1 Sol. GPT-6 Luna is not affected.",
              },
            ],
      },
    },
    {
      id: "gemini",
      name: "Google Gemini",
      mark: <GeminiColorMark />,
      detail: "Gemini 4 Argon, 3.8 Flash",
      status: resolved ? "operational" : "degraded",
      latencyMs: resolved ? 430 : 1380,
      days: make30Days(resolved ? [14] : [14, 29], [], 99.93),
      incident: {
        id: "inc-gemini-argon",
        title: "Increased latency for Gemini 4 Argon",
        startedAt: "Started 13:40 UTC",
        url: "#gemini-status",
        updates: [
          {
            stage: "monitoring",
            at: "14:05 UTC",
            message: "Additional TPU capacity is online; p50 latency is trending down.",
          },
          {
            stage: "identified",
            at: "13:40 UTC",
            message: "Queue queuing observed on long-context requests in us-central1.",
          },
        ],
      },
    },
    {
      id: "mistral",
      name: "Mistral AI",
      mark: <MistralColorMark />,
      detail: "Mistral Large 4",
      status: "operational",
      latencyMs: 367,
      days: make30Days([], [8], 99.81),
    },
    {
      id: "xai",
      name: "xAI",
      mark: <XaiMark />,
      detail: "Grok 4.7",
      status: "operational",
      latencyMs: 448,
      days: make30Days([2, 26], [], 99.98),
    },
    {
      id: "bedrock",
      name: "Amazon Bedrock",
      mark: <AwsMark />,
      detail: "Claude Sonnet 5.5 in us-east-1",
      status: "operational",
      latencyMs: 543,
      days: make30Days([17], [], 99.97),
    },
  ];
}

function formatLatency(ms: number): string {
  if (ms >= 1000) return `${(ms / 1000).toFixed(2)} s`;
  return `${Math.round(ms)} ms`;
}

function deriveDayStatus(day: ProviderDay): ProviderHealth | "nodata" {
  if (day.status) return day.status;
  if (day.uptime === null || day.uptime === undefined) return "nodata";
  if (day.uptime < 99) return "outage";
  if (day.uptime < 99.9) return "degraded";
  return "operational";
}

const STYLES = `
.aui-provider-status-root {
  --aui-ps-bg: #ffffff;
  --aui-ps-fg: #171717;
  --aui-ps-muted: #6e6e6e;
  --aui-ps-faint: #8a8a8a;
  --aui-ps-border: #e6e6e6;
  --aui-ps-inc-bg: #f9f9f9;
  --aui-ps-ok-icon: #117651;
  --aui-ps-warn-icon: #945706;
  --aui-ps-err-icon: #b3274a;
  --aui-ps-tick-ok: #3e8f6b;
  --aui-ps-tick-warn: #945706;
  --aui-ps-tick-err: #b3274a;
  --aui-ps-tick-none: #d4d4d4;
  --aui-ps-tooltip-bg: #171717;
  --aui-ps-tooltip-fg: #fafafa;
  --aui-ps-focus: rgba(0, 96, 226, 0.75);
  position: relative;
  box-sizing: border-box;
  width: 100%;
  max-width: 744px;
  padding: 20px 20px 18px;
  border: 1px solid var(--aui-ps-border);
  border-radius: 20px;
  background: var(--aui-ps-bg);
  color: var(--aui-ps-fg);
  font-family: var(--aui-font-sans, Inter, ui-sans-serif, system-ui, -apple-system, sans-serif);
  font-size: 13px;
  line-height: 18px;
  font-variant-numeric: tabular-nums;
  container-type: inline-size;
  container-name: aui-ps;
  word-break: keep-all;
}
:where(.dark, [data-theme="dark"]) .aui-provider-status-root {
  --aui-ps-bg: #181818;
  --aui-ps-fg: #ededed;
  --aui-ps-muted: #9a9a9a;
  --aui-ps-faint: #7c7c7c;
  --aui-ps-border: #262626;
  --aui-ps-inc-bg: #1e1e1e;
  --aui-ps-ok-icon: #47c48c;
  --aui-ps-warn-icon: #f0b55d;
  --aui-ps-err-icon: #ee6884;
  --aui-ps-tick-ok: #4cb184;
  --aui-ps-tick-warn: #f0b55d;
  --aui-ps-tick-err: #ee6884;
  --aui-ps-tick-none: #363636;
  --aui-ps-tooltip-bg: #262626;
  --aui-ps-tooltip-fg: #f5f5f5;
  --aui-ps-focus: rgba(92, 154, 255, 0.85);
}
:where(.aui-provider-status-root) button {
  appearance: none;
  margin: 0;
  border: 0;
  background: none;
  color: inherit;
  font: inherit;
  cursor: pointer;
}
.aui-provider-status-sr {
  position: absolute;
  width: 1px;
  height: 1px;
  padding: 0;
  margin: -1px;
  overflow: hidden;
  clip: rect(0, 0, 0, 0);
  white-space: nowrap;
  border: 0;
}
.aui-provider-status-header {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}
.aui-provider-status-title {
  margin: 0;
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
}
.aui-provider-status-summary {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  margin-top: 2px;
  color: var(--aui-ps-muted);
  font-size: 12.5px;
  line-height: 18px;
}
.aui-provider-status-refresh-wrap {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  color: var(--aui-ps-faint);
  font-size: 12px;
  flex-shrink: 0;
}
.aui-provider-status-refresh-btn {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  padding: 0;
  border-radius: 7px;
  color: var(--aui-ps-muted);
}
.aui-provider-status-refresh-btn::before {
  content: "";
  position: absolute;
  inset: -8px;
}
.aui-provider-status-refresh-btn:hover {
  color: var(--aui-ps-fg);
}
.aui-provider-status-refresh-btn:focus-visible {
  outline: 2px solid var(--aui-ps-focus);
}
.aui-provider-status-col-head {
  display: grid;
  grid-template-columns: var(--aui-ps-cols, minmax(170px, 1fr) 110px 66px 176px 52px 20px);
  align-items: center;
  column-gap: 8px;
  margin-top: 8px;
  padding: 0 4px 4px;
  color: var(--aui-ps-faint);
  font-size: 11.5px;
  line-height: 16px;
}
.aui-provider-status-list {
  margin: 0;
  padding: 0;
  list-style: none;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.aui-provider-status-item {
  position: relative;
  border-radius: 14px;
  transition: background-color 150ms ease;
}
.aui-provider-status-item[data-expanded="true"] {
  background: var(--aui-ps-inc-bg);
  margin: 2px -8px;
  padding: 0 8px 10px;
}
.aui-provider-status-row {
  position: relative;
  display: grid;
  grid-template-columns: var(--aui-ps-cols, minmax(170px, 1fr) 110px 66px 176px 52px 20px);
  align-items: center;
  column-gap: 8px;
  min-height: 54px;
  padding: 6px 4px;
  box-sizing: border-box;
}
.aui-provider-status-row-btn {
  position: absolute;
  inset: 0;
  z-index: 1;
  border-radius: 12px;
}
.aui-provider-status-row-btn:focus {
  outline: none;
}
.aui-provider-status-row-btn:focus-visible {
  outline: 2px solid var(--aui-ps-focus);
  outline-offset: -2px;
}
.aui-provider-status-ident {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}
.aui-provider-status-mark {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  flex-shrink: 0;
}
.aui-provider-status-names {
  display: flex;
  flex-direction: column;
  min-width: 0;
}
.aui-provider-status-name {
  font-size: 13.5px;
  font-weight: 550;
  line-height: 18px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.aui-provider-status-detail {
  color: var(--aui-ps-faint);
  font-size: 12px;
  line-height: 16px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.aui-provider-status-badge {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
  color: var(--aui-ps-muted);
}
.aui-provider-status-badge[data-alert="true"] {
  color: var(--aui-ps-fg);
  font-weight: 500;
}
.aui-provider-status-latency {
  text-align: right;
  color: var(--aui-ps-muted);
  font-size: 12.5px;
}
.aui-provider-status-bar {
  position: relative;
  z-index: 2;
  display: grid;
  grid-template-columns: repeat(30, minmax(0, 1fr));
  column-gap: 2px;
  align-items: center;
  height: 28px;
  border-radius: 4px;
  cursor: pointer;
}
.aui-provider-status-bar::before {
  content: "";
  position: absolute;
  inset: -8px 0;
}
.aui-provider-status-bar:focus {
  outline: none;
}
.aui-provider-status-bar:focus-visible {
  outline: 2px solid var(--aui-ps-focus);
  outline-offset: 2px;
}
.aui-provider-status-tick {
  width: 100%;
  height: 24px;
  border-radius: 1.5px;
  background: var(--aui-ps-tick-ok);
  transition: transform 110ms ease, background-color 220ms ease;
}
.aui-provider-status-tick[data-status="degraded"] { background: var(--aui-ps-tick-warn); }
.aui-provider-status-tick[data-status="outage"] { background: var(--aui-ps-tick-err); }
.aui-provider-status-tick[data-status="nodata"],
.aui-provider-status-tick[data-status="unknown"] { background: var(--aui-ps-tick-none); }
.aui-provider-status-tick[data-active="true"] {
  transform: scaleY(1.18);
}
.aui-provider-status-pct {
  text-align: right;
  color: var(--aui-ps-muted);
  font-size: 12.5px;
}
.aui-provider-status-chevron {
  display: inline-flex;
  justify-content: flex-end;
  color: var(--aui-ps-faint);
}
.aui-provider-status-incident {
  padding: 4px 8px 0 32px;
}
.aui-provider-status-inc-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}
.aui-provider-status-inc-title {
  font-size: 13px;
  font-weight: 560;
  line-height: 18px;
}
.aui-provider-status-inc-started {
  color: var(--aui-ps-faint);
  font-size: 11.5px;
  line-height: 16px;
  margin-top: 1px;
}
.aui-provider-status-inc-link {
  position: relative;
  z-index: 2;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  min-width: 88px;
  height: 28px;
  padding: 0 4px;
  border-radius: 6px;
  color: var(--aui-ps-muted);
  font-size: 12.5px;
  font-weight: 500;
  white-space: nowrap;
}
.aui-provider-status-inc-link::before {
  content: "";
  position: absolute;
  inset: -8px 0;
}
.aui-provider-status-inc-link:hover {
  color: var(--aui-ps-fg);
}
.aui-provider-status-inc-link:focus-visible {
  outline: 2px solid var(--aui-ps-focus);
}
.aui-provider-status-updates {
  margin: 10px 0 0;
  padding: 0;
  list-style: none;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.aui-provider-status-update {
  position: relative;
  padding-left: 15px;
}
.aui-provider-status-update::before {
  content: "";
  position: absolute;
  left: 0;
  top: 6px;
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--aui-ps-fg);
}
.aui-provider-status-update-head {
  display: flex;
  align-items: baseline;
  gap: 8px;
  font-size: 12.5px;
}
.aui-provider-status-update-head strong {
  font-weight: 560;
}
.aui-provider-status-update-head span {
  color: var(--aui-ps-faint);
  font-size: 12px;
}
.aui-provider-status-update-msg {
  margin: 2px 0 0;
  color: var(--aui-ps-muted);
  font-size: 12.5px;
  line-height: 18px;
}
.aui-provider-status-footnote {
  margin: 10px 4px 0;
  color: var(--aui-ps-faint);
  font-size: 11.5px;
  line-height: 16px;
}
.aui-provider-status-tooltip {
  position: absolute;
  z-index: 20;
  pointer-events: none;
  padding: 5px 9px;
  border-radius: 7px;
  background: var(--aui-ps-tooltip-bg);
  color: var(--aui-ps-tooltip-fg);
  font-size: 11.5px;
  line-height: 15px;
  white-space: nowrap;
  transform: translate(-50%, -100%);
  margin-top: -6px;
  box-shadow: 0 4px 12px rgba(0, 0, 0, 0.18);
}
.aui-provider-status-bone {
  height: 14px;
  border-radius: 5px;
  background: var(--aui-ps-inc-bg);
}
.aui-provider-status-spin {
  animation: aui-provider-status-rotate 800ms linear infinite;
}
@keyframes aui-provider-status-rotate {
  to { transform: rotate(360deg); }
}
@container aui-ps (max-width: 560px) {
  .aui-provider-status-col-head {
    display: none;
  }
  .aui-provider-status-detail {
    display: none;
  }
  .aui-provider-status-row {
    grid-template-columns: minmax(0, 1fr) auto 20px;
    row-gap: 4px;
    padding: 10px 4px;
  }
  .aui-provider-status-ident {
    grid-column: 1 / 3;
    grid-row: 1;
  }
  .aui-provider-status-chevron {
    grid-column: 3;
    grid-row: 1;
  }
  .aui-provider-status-badge {
    grid-column: 1;
    grid-row: 2;
    padding-left: 28px;
  }
  .aui-provider-status-latency {
    grid-column: 2 / 4;
    grid-row: 2;
  }
  .aui-provider-status-bar {
    grid-column: 1 / 2;
    grid-row: 3;
    margin-left: 28px;
  }
  .aui-provider-status-pct {
    grid-column: 2 / 4;
    grid-row: 3;
  }
  .aui-provider-status-inc-top {
    flex-direction: column;
    gap: 6px;
  }
  .aui-provider-status-bone-desk {
    display: none;
  }
}
@media (max-width: 460px) {
  .aui-provider-status-root {
    border: 0;
    border-radius: 0;
    padding: 8px 0;
    background: transparent;
    overflow-x: clip;
  }
  .aui-provider-status-item[data-expanded="true"] {
    margin: 4px 0;
    padding: 4px 12px 12px;
  }
}
@media (prefers-reduced-motion: reduce) {
  .aui-provider-status-tick,
  .aui-provider-status-spin {
    transition: none !important;
    animation: none !important;
  }
}
`;

export function ProviderStatus({
  providers: controlledProviders,
  onRefresh,
  refreshInterval = 30000,
  loading = false,
  error: externalError = null,
  title = "AI providers",
  expandedId: controlledExpandedId,
  defaultExpandedId,
  onExpandedChange,
  onOpenIncident,
  footnote,
  notice,
  history = true,
  labels,
  className = "",
  style,
}: ProviderStatusProps) {
  const copy: ProviderStatusLabels = {
    ...DEFAULT_LABELS,
    ...labels,
    status: { ...DEFAULT_LABELS.status, ...labels?.status },
    stage: { ...DEFAULT_LABELS.stage, ...labels?.stage },
  };
  const uid = useId().replace(/:/g, "");
  const rootRef = useRef<HTMLElement | null>(null);
  const abortRef = useRef<AbortController | null>(null);

  const isBuiltInSample = controlledProviders === undefined;
  const [sampleStep, setSampleStep] = useState<number>(0);
  const [fetchedProviders, setFetchedProviders] = useState<ProviderStatusItem[] | null>(null);

  const items = useMemo(() => {
    if (controlledProviders) return controlledProviders;
    if (fetchedProviders) return fetchedProviders;
    return sampleProviders(sampleStep);
  }, [controlledProviders, fetchedProviders, sampleStep]);

  const initialOpen =
    defaultExpandedId !== undefined
      ? defaultExpandedId
      : isBuiltInSample
      ? "openai"
      : null;
  const [uncontrolledExpanded, setUncontrolledExpanded] = useState<string | null>(initialOpen);
  const expandedId =
    controlledExpandedId !== undefined ? controlledExpandedId : uncontrolledExpanded;

  const effectiveInterval = isBuiltInSample && refreshInterval === 30000 ? 8000 : refreshInterval;
  const totalSec = effectiveInterval ? Math.max(1, Math.round(effectiveInterval / 1000)) : 8;
  const [secondsLeft, setSecondsLeft] = useState<number>(totalSec);
  const [checking, setChecking] = useState<boolean>(false);
  const [refreshError, setRefreshError] = useState<string | null>(null);
  const [liveStatus, setLiveStatus] = useState<string>("");
  const [activeTip, setActiveTip] = useState<{
    providerId: string;
    dayIdx: number;
    text: string;
    x: number;
    y: number;
  } | null>(null);

  const hasRefresh = Boolean(onRefresh || isBuiltInSample);
  const showLatency = items.some((item) => item.latencyMs !== undefined);
  const columns = `minmax(170px, 1fr) 110px ${showLatency ? "66px " : ""}${history ? "176px 52px " : ""}20px`;

  const triggerRefresh = async () => {
    abortRef.current?.abort();
    const ctrl = new AbortController();
    abortRef.current = ctrl;
    setChecking(true);
    setRefreshError(null);

    try {
      if (onRefresh) {
        const res = await onRefresh(ctrl.signal);
        if (ctrl.signal.aborted) return;
        if (res) setFetchedProviders(res);
        setLiveStatus(copy.refreshed);
      } else {
        await new Promise((r) => setTimeout(r, 260));
        if (ctrl.signal.aborted) return;
        setSampleStep((s) => s + 1);
        setLiveStatus("Provider status refreshed. Simulated, no requests were sent.");
      }
      setSecondsLeft(totalSec);
    } catch (err) {
      if (ctrl.signal.aborted) return;
      const msg = err instanceof Error ? err.message : "Failed to refresh";
      setRefreshError(msg);
      setSecondsLeft(Math.min(10, totalSec));
      setLiveStatus(copy.refreshFailed(msg));
    } finally {
      setChecking(false);
    }
  };

  useEffect(() => {
    if (!hasRefresh || effectiveInterval === null || loading) return;
    const id = setInterval(() => {
      if (typeof document !== "undefined" && document.hidden) return;
      setSecondsLeft((prev) => {
        if (prev <= 1) {
          void triggerRefresh();
          return totalSec;
        }
        return prev - 1;
      });
    }, 1000);
    return () => clearInterval(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hasRefresh, effectiveInterval, totalSec, loading]);

  const counts = useMemo(() => {
    let outage = 0;
    let degraded = 0;
    let unknown = 0;
    let operational = 0;
    for (const p of items) {
      if (p.status === "outage") outage += 1;
      else if (p.status === "degraded") degraded += 1;
      else if (p.status === "unknown") unknown += 1;
      else operational += 1;
    }
    return { outage, degraded, unknown, operational };
  }, [items]);

  const summaryText = [
    ...(counts.outage > 0 ? [copy.count("outage", counts.outage)] : []),
    ...(counts.degraded > 0 ? [copy.count("degraded", counts.degraded)] : []),
    ...(counts.unknown > 0 ? [copy.count("unknown", counts.unknown)] : []),
    ...(counts.operational > 0 || items.length === counts.operational ? [copy.count("operational", counts.operational)] : []),
  ].join(" · ");

  const toggleRow = (id: string) => {
    const next = expandedId === id ? null : id;
    if (controlledExpandedId === undefined) setUncontrolledExpanded(next);
    onExpandedChange?.(next);
  };

  const showDayTip = (barEl: HTMLElement, provider: ProviderStatusItem, idx: number) => {
    const root = rootRef.current;
    const padded = padDays(provider.days);
    const day = padded[idx];
    if (!root || !day) return;
    const tickEl = barEl.children[idx] as HTMLElement | undefined;
    const targetRect = (tickEl ?? barEl).getBoundingClientRect();
    const rootRect = root.getBoundingClientRect();
    const status = deriveDayStatus(day);
    const dayLabel =
      idx === 29
        ? copy.today
        : new Intl.DateTimeFormat("en-US", {
            month: "short",
            day: "numeric",
            timeZone: "UTC",
          }).format(new Date(`${day.date}T00:00:00Z`));
    const labelText =
      status === "nodata"
        ? `${dayLabel} · ${copy.noData}`
        : copy.dayTip(dayLabel, copy.status[status], day.uptime !== null ? day.uptime.toFixed(2) : null, day.note);

    setActiveTip({
      providerId: provider.id,
      dayIdx: idx,
      text: labelText,
      x: Math.min(
        Math.max(80, targetRect.left - rootRect.left + targetRect.width / 2),
        rootRect.width - 80
      ),
      y: targetRect.top - rootRect.top,
    });
    setLiveStatus(`${provider.name}, ${labelText}`);
  };

  const handleBarKeyDown = (
    e: KeyboardEvent<HTMLDivElement>,
    provider: ProviderStatusItem
  ) => {
    const currentIdx =
      activeTip?.providerId === provider.id ? activeTip.dayIdx : 29;
    let nextIdx: number | null = null;
    if (e.key === "ArrowLeft") nextIdx = Math.max(0, currentIdx - 1);
    else if (e.key === "ArrowRight") nextIdx = Math.min(29, currentIdx + 1);
    else if (e.key === "Home") nextIdx = 0;
    else if (e.key === "End") nextIdx = 29;
    else if (e.key === "Escape") {
      setActiveTip(null);
      return;
    }
    if (nextIdx !== null) {
      e.preventDefault();
      showDayTip(e.currentTarget, provider, nextIdx);
    }
  };

  const shownError = externalError ?? refreshError;
  const resolvedFootnote =
    footnote !== undefined
      ? footnote
      : isBuiltInSample
      ? "Sample data. Latency is the median over the last 5 minutes; uptime counts degraded time at 30%."
      : null;

  const ringRadius = 5.5;
  const ringCircumference = 2 * Math.PI * ringRadius;
  const ringOffset = ringCircumference * (1 - secondsLeft / totalSec);

  return (
    <section
      ref={rootRef}
      aria-labelledby={`${uid}-heading`}
      className={`aui-provider-status-root ${className}`.trim()}
      style={{ "--aui-ps-cols": columns, ...style } as CSSProperties}
      onPointerLeave={() => setActiveTip(null)}
    >
      <style>{STYLES}</style>

      <header className="aui-provider-status-header">
        <div>
          <h3 id={`${uid}-heading`} className="aui-provider-status-title">
            {title}
          </h3>
          <div className="aui-provider-status-summary">
            {shownError ? (
              <>
                <AlertTriangle
                  size={13}
                  strokeWidth={2}
                  style={{ color: "var(--aui-ps-warn-icon)" }}
                  aria-hidden="true"
                />
                <span>{shownError}</span>
              </>
            ) : counts.outage > 0 ? (
              <>
                <XCircle
                  size={13}
                  strokeWidth={2}
                  style={{ color: "var(--aui-ps-err-icon)" }}
                  aria-hidden="true"
                />
                <span>{summaryText}</span>
              </>
            ) : counts.degraded > 0 ? (
              <>
                <AlertTriangle
                  size={13}
                  strokeWidth={2}
                  style={{ color: "var(--aui-ps-warn-icon)" }}
                  aria-hidden="true"
                />
                <span>{summaryText}</span>
              </>
            ) : counts.unknown > 0 ? (
              <>
                <CircleHelp
                  size={13}
                  strokeWidth={2}
                  style={{ color: "var(--aui-ps-faint)" }}
                  aria-hidden="true"
                />
                <span>{summaryText}</span>
              </>
            ) : (
              <>
                <CheckCircle2
                  size={13}
                  strokeWidth={2}
                  style={{ color: "var(--aui-ps-ok-icon)" }}
                  aria-hidden="true"
                />
                <span>{summaryText}</span>
              </>
            )}
          </div>
        </div>

        {hasRefresh ? (
          <div className="aui-provider-status-refresh-wrap">
            {checking ? (
              <>
                <span>{copy.checking}</span>
                <Loader2 size={14} className="aui-provider-status-spin" aria-hidden="true" />
              </>
            ) : effectiveInterval !== null ? (
              <>
                <span>{copy.refreshIn(secondsLeft)}</span>
                <svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true">
                  <circle
                    cx="7"
                    cy="7"
                    r={ringRadius}
                    fill="none"
                    stroke="var(--aui-ps-border)"
                    strokeWidth="1.5"
                  />
                  <circle
                    cx="7"
                    cy="7"
                    r={ringRadius}
                    fill="none"
                    stroke="var(--aui-ps-faint)"
                    strokeWidth="1.5"
                    strokeDasharray={ringCircumference}
                    strokeDashoffset={ringOffset}
                    transform="rotate(-90 7 7)"
                  />
                </svg>
              </>
            ) : null}

            <button
              type="button"
              data-hit-slop="8"
              aria-label={copy.refreshNow}
              className="aui-provider-status-refresh-btn"
              onClick={() => void triggerRefresh()}
            >
              <RotateCw size={14} strokeWidth={1.8} aria-hidden="true" />
            </button>
          </div>
        ) : null}
      </header>

      <div aria-hidden="true" className="aui-provider-status-col-head">
        <span>{copy.provider}</span>
        <span>{copy.statusHeading}</span>
        {showLatency ? <span style={{ textAlign: "right" }}>{copy.latency}</span> : null}
        {history ? <span>{copy.last30Days}</span> : null}
        {history ? <span /> : null}
        <span />
      </div>

      <ul className="aui-provider-status-list">
        {loading
          ? Array.from({ length: 6 }, (_, i) => (
              <li key={`sk-${i}`} className="aui-provider-status-item">
                <div className="aui-provider-status-row">
                  <div className="aui-provider-status-bone" style={{ width: 120, maxWidth: "100%" }} />
                  <div className="aui-provider-status-bone aui-provider-status-bone-desk" style={{ width: 80 }} />
                  {showLatency ? <div className="aui-provider-status-bone aui-provider-status-bone-desk" style={{ width: 48 }} /> : null}
                  {history ? <div className="aui-provider-status-bone aui-provider-status-bone-desk" style={{ width: "100%" }} /> : null}
                  {history ? <div className="aui-provider-status-bone" style={{ width: 46 }} /> : null}
                  <span />
                </div>
              </li>
            ))
          : items.map((provider) => {
              const padded = padDays(provider.days);
              const avgPct = computeUptimePct(padded);
              const outageDays = padded.filter((d) => deriveDayStatus(d) === "outage").length;
              const degradedDays = padded.filter((d) => deriveDayStatus(d) === "degraded").length;
              const hasInc = Boolean(provider.incident);
              const isOpen = hasInc && expandedId === provider.id;

              return (
                <li
                  key={provider.id}
                  data-expanded={isOpen ? "true" : undefined}
                  className="aui-provider-status-item"
                >
                  <div className="aui-provider-status-row">
                    {hasInc && provider.incident ? (
                      <button
                        type="button"
                        aria-expanded={isOpen}
                        aria-controls={`${uid}-inc-${provider.id}`}
                        aria-label={copy.incidentToggle(provider.name, copy.status[provider.status], isOpen, provider.incident.title)}
                        className="aui-provider-status-row-btn"
                        onClick={() => toggleRow(provider.id)}
                      />
                    ) : null}

                    <div className="aui-provider-status-ident">
                      <span className="aui-provider-status-mark">{provider.mark}</span>
                      <div className="aui-provider-status-names">
                        <span className="aui-provider-status-name">{provider.name}</span>
                        {provider.detail ? (
                          <span className="aui-provider-status-detail">{provider.detail}</span>
                        ) : null}
                      </div>
                    </div>

                    <div
                      data-alert={provider.status !== "operational" ? "true" : undefined}
                      className="aui-provider-status-badge"
                    >
                      {provider.status === "operational" ? (
                        <CheckCircle2
                          size={14}
                          strokeWidth={1.9}
                          style={{ color: "var(--aui-ps-ok-icon)", flexShrink: 0 }}
                          aria-hidden="true"
                        />
                      ) : provider.status === "degraded" ? (
                        <AlertTriangle
                          size={14}
                          strokeWidth={1.9}
                          style={{ color: "var(--aui-ps-warn-icon)", flexShrink: 0 }}
                          aria-hidden="true"
                        />
                      ) : provider.status === "unknown" ? (
                        <CircleHelp
                          size={14}
                          strokeWidth={1.9}
                          style={{ color: "var(--aui-ps-faint)", flexShrink: 0 }}
                          aria-hidden="true"
                        />
                      ) : (
                        <XCircle
                          size={14}
                          strokeWidth={1.9}
                          style={{ color: "var(--aui-ps-err-icon)", flexShrink: 0 }}
                          aria-hidden="true"
                        />
                      )}
                      <span>{copy.status[provider.status]}</span>
                    </div>

                    {showLatency ? (
                      <div className="aui-provider-status-latency">
                        {provider.latencyMs !== undefined ? formatLatency(provider.latencyMs) : "—"}
                      </div>
                    ) : null}

                    {history ? (
                    <>
                    <div
                      role="group"
                      tabIndex={0}
                      data-hit-slop="8"
                      aria-label={copy.uptimeLabel(provider.name, avgPct, outageDays, degradedDays)}
                      className="aui-provider-status-bar"
                      onKeyDown={(e) => handleBarKeyDown(e, provider)}
                      onBlur={() => setActiveTip(null)}
                    >
                      {padded.map((day, idx) => {
                        const st = deriveDayStatus(day);
                        const isHovered =
                          activeTip?.providerId === provider.id && activeTip.dayIdx === idx;
                        return (
                          <span
                            key={`${provider.id}-${idx}`}
                            aria-hidden="true"
                            data-status={st}
                            data-active={isHovered ? "true" : undefined}
                            className="aui-provider-status-tick"
                            onPointerEnter={(e) => {
                              const barEl = e.currentTarget.parentElement;
                              if (barEl) showDayTip(barEl, provider, idx);
                            }}
                            onClick={(e) => {
                              e.stopPropagation();
                              const barEl = e.currentTarget.parentElement;
                              if (barEl) showDayTip(barEl, provider, idx);
                            }}
                          />
                        );
                      })}
                    </div>

                    <div className="aui-provider-status-pct">{avgPct}%</div>
                    </>
                    ) : null}

                    <div className="aui-provider-status-chevron" aria-hidden="true">
                      {hasInc ? (
                        isOpen ? (
                          <ChevronUp size={14} strokeWidth={1.8} />
                        ) : (
                          <ChevronDown size={14} strokeWidth={1.8} />
                        )
                      ) : null}
                    </div>
                  </div>

                  {isOpen && provider.incident ? (
                    <div
                      id={`${uid}-inc-${provider.id}`}
                      role="region"
                      aria-label={provider.incident.title}
                      className="aui-provider-status-incident"
                    >
                      <div className="aui-provider-status-inc-top">
                        <div>
                          <div className="aui-provider-status-inc-title">
                            {provider.incident.title}
                          </div>
                          {provider.incident.startedAt ? (
                            <div className="aui-provider-status-inc-started">
                              {provider.incident.startedAt}
                            </div>
                          ) : null}
                        </div>

                        {onOpenIncident || provider.incident.url ? (
                          <button
                            type="button"
                            data-hit-slop="8"
                            className="aui-provider-status-inc-link"
                            onClick={() => {
                              if (onOpenIncident && provider.incident) {
                                onOpenIncident(provider, provider.incident);
                              } else if (
                                provider.incident?.url &&
                                provider.incident.url.startsWith("http")
                              ) {
                                window.open(
                                  provider.incident.url,
                                  "_blank",
                                  "noopener,noreferrer"
                                );
                              }
                            }}
                          >
                            <span>{copy.statusPage}</span>
                            <ArrowUpRight size={13} strokeWidth={1.9} aria-hidden="true" />
                          </button>
                        ) : null}
                      </div>

                      <ul className="aui-provider-status-updates">
                        {provider.incident.updates.map((upd, uIdx) => {
                          const atText =
                            upd.at instanceof Date
                              ? `${String(upd.at.getUTCHours()).padStart(2, "0")}:${String(
                                  upd.at.getUTCMinutes()
                                ).padStart(2, "0")} UTC`
                              : upd.at;
                          return (
                            <li key={uIdx} className="aui-provider-status-update">
                              <div className="aui-provider-status-update-head">
                                <strong>{copy.stage[upd.stage]}</strong>
                                <span>{atText}</span>
                              </div>
                              <p className="aui-provider-status-update-msg">{upd.message}</p>
                            </li>
                          );
                        })}
                      </ul>
                    </div>
                  ) : null}
                </li>
              );
            })}
      </ul>

      {resolvedFootnote ? (
        <p className="aui-provider-status-footnote">{resolvedFootnote}</p>
      ) : null}

      {activeTip ? (
        <div
          aria-hidden="true"
          className="aui-provider-status-tooltip"
          style={{ left: activeTip.x, top: activeTip.y }}
        >
          {activeTip.text}
        </div>
      ) : null}

      <span className="aui-provider-status-sr" role="status" aria-live="polite">
        {notice ?? liveStatus}
      </span>
    </section>
  );
}

function padDays(days: ProviderDay[]): ProviderDay[] {
  const slice = days.slice(-30);
  if (slice.length === 30) return slice;
  const padCount = 30 - slice.length;
  const pads: ProviderDay[] = Array.from({ length: padCount }, (_, i) => ({
    date: `2025-10-${String(i + 1).padStart(2, "0")}`,
    uptime: null,
    status: "nodata",
  }));
  return [...pads, ...slice];
}

function computeUptimePct(days: ProviderDay[]): string {
  const valid = days.filter((d) => d.uptime !== null && d.uptime !== undefined);
  if (!valid.length) return "—";
  const avg = valid.reduce((s, d) => s + (d.uptime ?? 0), 0) / valid.length;
  return avg.toFixed(2);
}

export function ProviderStatusDemo({
  state = "default",
}: {
  state?: "default" | "loading" | "empty" | "long";
}) {
  if (state === "empty") {
    return (
      <div style={{ width: "100%", maxWidth: 744 }}>
        <ProviderStatus providers={[]} footnote="No upstream model providers configured yet." />
      </div>
    );
  }
  if (state === "long") {
    const extended = sampleProviders(0).map((item, idx) =>
      idx === 1
        ? {
            ...item,
            name: "OpenAI (Harbor Primary Fallback Route — #gateway-ops)",
            detail: "GPT-6.1 Sol, GPT-6 Luna, o4-mini-high in ap-northeast-2 and us-east-1",
          }
        : item
    );
    return (
      <div style={{ width: "100%", maxWidth: 744 }}>
        <ProviderStatus
          title="Harbor Upstream Model Provider Health"
          providers={extended}
          defaultExpandedId="openai"
          footnote="Monitored by AgentDesk #incident-room every 30s; degraded windows weight 30%."
        />
      </div>
    );
  }
  return (
    <div style={{ width: "100%", maxWidth: 744 }}>
      <ProviderStatus loading={state === "loading"} />
    </div>
  );
}

export default ProviderStatus;
