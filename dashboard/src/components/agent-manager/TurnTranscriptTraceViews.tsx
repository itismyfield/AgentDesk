import { useId, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { ChevronDown, Clock, Flame, Network, Wrench } from "lucide-react";
import type * as api from "../../api";
import { getProviderAccent, getProviderLabel } from "../../app/providerTheme";
import { Button } from "../../kit/free/button-clean";
import {
  AgentFlameGraph,
  type AgentFlameGraphLabels,
  type FlameNode,
  type FlameNodeKind,
  type FlameNodeStatus,
} from "../../kit/pro/agent-flame-graph";
import {
  AgentTiming,
  type TimingActor,
  type TimingSpan,
} from "../../kit/pro/agent-timing";
import {
  TokenBudget,
  type BudgetModel,
  type BudgetRun,
  type TokenBudgetLabels,
} from "../../kit/pro/token-budget";
import {
  ToolCallsNetwork,
  type NetworkAgent,
  type NetworkCall,
  type NetworkCallKind,
  type NetworkCallStatus,
  type ToolCallsNetworkLabels,
} from "../../kit/pro/tool-calls-network";
import {
  AgentToolCalls,
  type CallStatus,
  type DeskCall,
  type DeskTool,
} from "../../kit/screens/agent-tool-calls";
import { DetailHeading, KIT_TOUCH_BUTTON } from "./CardDetailParts";
import { eventTitle, type TranscriptTranslator } from "./TurnTranscriptModel";
import { parseTranscriptDate, transcriptSelectionLabel } from "./turn-transcript-utils";

export const EST_TURN_TOKEN_BUDGET_LIMIT = 32_000;
export const MAX_TOKEN_BUDGET_TURNS = 16;

export type TranscriptTraceViewMode = "timing" | "calls" | "network" | "flame";

export const TRACE_VIEW_MODES: readonly TranscriptTraceViewMode[] = [
  "timing",
  "calls",
  "network",
  "flame",
];

/** Estimates token count from character length (chars / 4) until server token fields land (#8556). */
export function estimateTextTokens(text: string | null | undefined): number {
  const len = text?.length ?? 0;
  return len > 0 ? Math.ceil(len / 4) : 0;
}

export function estimateEventChars(event: api.SessionTranscriptEvent): number {
  const contentLen = event.content?.length ?? 0;
  const summaryLen =
    event.summary && event.summary !== event.content ? event.summary.length : 0;
  return contentLen + summaryLen;
}

export function estimateTranscriptTokens(transcript: api.SessionTranscript): number {
  const userChars = transcript.user_message?.length ?? 0;
  const assistantChars = transcript.assistant_message?.length ?? 0;
  const eventChars = (transcript.events ?? []).reduce(
    (sum, ev) => sum + estimateEventChars(ev),
    0,
  );
  const totalChars = userChars + assistantChars + eventChars;
  return totalChars > 0 ? Math.ceil(totalChars / 4) : 0;
}

/** Attempts JSON.parse for structured payloads and falls back to the raw string. */
export function parsePayloadOrRaw(content: string | null | undefined): unknown {
  if (content == null || !content.trim()) return undefined;
  try {
    return JSON.parse(content);
  } catch {
    return content;
  }
}

const CALL_ERROR_RE = /\b(fail|failed|error|err|reject|rejected|denied|timeout)\b/;
const CALL_WAIT_RE = /\b(wait|waiting|ask|pending|approval|confirm|queued)\b/;
const CALL_RUN_RE = /\b(running|active|in_progress|working)\b/;

export function isTranscriptTurnSettled(
  transcript: api.SessionTranscript,
  events: api.SessionTranscriptEvent[],
): boolean {
  return (
    Boolean(transcript.assistant_message?.trim()) ||
    events.some((ev) => ev.kind === "result" || ev.kind === "assistant")
  );
}

export function resolveTranscriptCallStatus(
  event: api.SessionTranscriptEvent,
  result?: api.SessionTranscriptEvent | null,
  options?: { settled?: boolean },
): CallStatus {
  if (event.is_error || result?.is_error || event.kind === "error") {
    return "failed";
  }
  if (result) {
    const resRaw = (result.status ?? "").toLowerCase();
    if (CALL_ERROR_RE.test(resRaw)) return "failed";
    if (CALL_WAIT_RE.test(resRaw)) return "waiting";
    if (CALL_RUN_RE.test(resRaw)) return options?.settled ? "done" : "running";
    return "done";
  }
  const evRaw = (event.status ?? "").toLowerCase();
  if (CALL_ERROR_RE.test(evRaw)) return "failed";
  if (CALL_WAIT_RE.test(evRaw)) return "waiting";
  if (CALL_RUN_RE.test(evRaw)) return options?.settled ? "done" : "running";
  return "done";
}

function spanWeightFromChars(chars: number, base = 1): number {
  return base + Math.min(6, Math.floor(Math.log2(Math.max(1, chars) + 1) / 2));
}

function toSpanStatus(status: CallStatus): NetworkCallStatus & FlameNodeStatus {
  return status === "waiting" ? "queued" : status;
}

/** O(N) pairing between tool_use and subsequent matching tool_result events. */
export function pairTranscriptToolEvents(events: api.SessionTranscriptEvent[]): {
  pairedResultForUse: Int32Array;
  usedResult: Uint8Array;
} {
  const n = events.length;
  const pairedResultForUse = new Int32Array(n).fill(-1);
  const usedResult = new Uint8Array(n);
  const prevOpen = new Int32Array(n).fill(-1);
  const nextOpen = new Int32Array(n).fill(-1);
  let openHead = -1;
  let openTail = -1;
  const openByName = new Map<string | null | undefined, number>();

  const appendOpen = (idx: number) => {
    prevOpen[idx] = openTail;
    nextOpen[idx] = -1;
    if (openTail !== -1) nextOpen[openTail] = idx;
    else openHead = idx;
    openTail = idx;
  };

  const removeOpen = (idx: number) => {
    const p = prevOpen[idx];
    const nx = nextOpen[idx];
    if (p !== -1) nextOpen[p] = nx;
    else openHead = nx;
    if (nx !== -1) prevOpen[nx] = p;
    else openTail = p;
    prevOpen[idx] = -1;
    nextOpen[idx] = -1;
  };

  for (let i = 0; i < n; i += 1) {
    const event = events[i];
    if (event.kind === "tool_use") {
      const prevIdx = openByName.get(event.tool_name);
      if (prevIdx !== undefined) removeOpen(prevIdx);
      openByName.set(event.tool_name, i);
      appendOpen(i);
    } else if (event.kind === "tool_result") {
      let matchedIdx = -1;
      if (!event.tool_name) {
        matchedIdx = openHead;
      } else {
        for (const key of [event.tool_name, null, undefined, ""] as const) {
          const candidateIdx = openByName.get(key);
          if (
            candidateIdx !== undefined &&
            (matchedIdx === -1 || candidateIdx < matchedIdx)
          ) {
            matchedIdx = candidateIdx;
          }
        }
      }
      if (matchedIdx !== -1) {
        pairedResultForUse[matchedIdx] = i;
        usedResult[i] = 1;
        openByName.delete(events[matchedIdx].tool_name);
        removeOpen(matchedIdx);
      }
    }
  }

  return { pairedResultForUse, usedResult };
}

function normalizeBudgetProvider(
  provider: string | null | undefined,
): { id: string; name: string; color: string } | null {
  const raw = provider?.trim().toLowerCase() || "";
  if (!raw) return null;
  const themeKey = raw === "agy" ? "antigravity" : raw;
  const accent = getProviderAccent(themeKey);
  const name = raw === "agy" ? "AGY" : getProviderLabel(themeKey);
  const color =
    raw === "agy"
      ? "var(--antigravity, var(--gemini))"
      : accent !== "var(--fg-faint)"
        ? accent
        : "var(--info)";
  return { id: raw, name, color };
}

/** Maps up to 16 recent turns chronologically (oldest -> newest) for TokenBudget. */
export function buildTurnTokenBudget(
  transcripts: api.SessionTranscript[],
  isKo: boolean,
): { runs: BudgetRun[]; models: BudgetModel[]; limit: number } {
  const indexed = transcripts.map((transcript, idx) => ({
    transcript,
    idx,
    timeMs: parseTranscriptDate(transcript.created_at)?.getTime() ?? null,
  }));

  indexed.sort((a, b) => {
    if (a.timeMs != null && b.timeMs != null && a.timeMs !== b.timeMs) {
      return a.timeMs - b.timeMs;
    }
    return b.idx - a.idx;
  });

  const recentChronological = indexed.slice(-MAX_TOKEN_BUDGET_TURNS);
  const modelMap = new Map<string, BudgetModel>();
  const runs: BudgetRun[] = recentChronological.map(({ transcript }) => {
    const providerMeta = normalizeBudgetProvider(transcript.provider);
    if (providerMeta && !modelMap.has(providerMeta.id)) {
      modelMap.set(providerMeta.id, {
        id: providerMeta.id,
        name: providerMeta.name,
        color: providerMeta.color,
      });
    }
    return {
      id: transcript.turn_id,
      tokens: estimateTranscriptTokens(transcript),
      model: providerMeta?.id,
      label: transcriptSelectionLabel(transcript, isKo),
    };
  });

  return {
    runs,
    models: Array.from(modelMap.values()),
    limit: EST_TURN_TOKEN_BUDGET_LIMIT,
  };
}

function resolveTurnDurationMs(
  transcript: api.SessionTranscript,
  itemCount: number,
): number {
  if (transcript.duration_ms != null && transcript.duration_ms > 0) {
    return Math.max(1, Math.round(transcript.duration_ms));
  }
  return itemCount > 0 ? Math.max(1_000, itemCount * 15_000) : 0;
}

/** Allocates contiguous [start, end] ms intervals whose durations sum exactly to durationMs. */
function allocateProportionalSpans(
  weights: number[],
  durationMs: number,
): Array<{ start: number; end: number }> {
  const m = weights.length;
  if (m === 0) return [];
  const safeWeights = weights.map((w) => (w > 0 ? w : 1));
  const totalWeight = safeWeights.reduce((sum, w) => sum + w, 0) || 1;
  const boundaries = new Array<number>(m + 1);
  boundaries[0] = 0;
  boundaries[m] = durationMs;
  let cum = 0;
  for (let i = 0; i < m - 1; i += 1) {
    cum += safeWeights[i];
    boundaries[i + 1] = Math.round((cum / totalWeight) * durationMs);
  }
  return safeWeights.map((_, i) => ({
    start: boundaries[i],
    end: boundaries[i + 1],
  }));
}

function computeProportionalPhases(
  spanMs: number,
  kind: NetworkCallKind,
  status: NetworkCallStatus,
): { queued: number; waiting: number; exec: number } {
  const total = Math.max(0, spanMs);
  if (status === "queued") {
    return { queued: total, waiting: 0, exec: 0 };
  }
  const queued = Math.floor(total * (kind === "llm" ? 0.08 : 0.06));
  const waiting = Math.floor(total * (kind === "llm" ? 0.27 : 0.14));
  return { queued, waiting, exec: Math.max(0, total - queued - waiting) };
}

function concisePreview(value: string | null | undefined, limit = 120): string | undefined {
  const cleaned = (value ?? "").replace(/\s+/g, " ").trim();
  return cleaned ? cleaned.slice(0, limit) : undefined;
}

/** Converts turn events into proportional NetworkCall spans with request/response/error payloads. */
export function buildTurnNetworkTrace(
  transcript: api.SessionTranscript,
  events: api.SessionTranscriptEvent[],
  tr: TranscriptTranslator,
): { calls: NetworkCall[]; agents: NetworkAgent[]; durationMs: number } {
  const providerMeta = normalizeBudgetProvider(transcript.provider);
  const agentId = transcript.agent_id?.trim() || providerMeta?.id || "agent";
  const agentName =
    transcript.agent_id?.trim() || providerMeta?.name || tr("에이전트", "Agent");
  const { pairedResultForUse, usedResult } = pairTranscriptToolEvents(events);
  const settled = isTranscriptTurnSettled(transcript, events);
  const promptText = transcript.user_message?.trim() || "";
  let attachedPrompt = false;

  interface RawNetworkEntry {
    name: string;
    detail?: string;
    kind: NetworkCallKind;
    status: NetworkCallStatus;
    weight: number;
    request?: unknown;
    response?: unknown;
    error?: string;
    tokensIn?: number;
    tokensOut?: number;
    bytes?: number;
  }

  const rawEntries: RawNetworkEntry[] = [];

  for (let i = 0; i < events.length; i += 1) {
    const event = events[i];
    if (event.kind === "tool_use") {
      const resultIdx = pairedResultForUse[i];
      const paired = resultIdx >= 0 ? events[resultIdx] : null;
      const status = toSpanStatus(resolveTranscriptCallStatus(event, paired, { settled }));
      const reqSource = event.content.trim() ? event.content : event.summary;
      const resSource = paired ? (paired.content.trim() ? paired.content : paired.summary) : null;
      const byteCount = (reqSource?.length ?? 0) + (resSource?.length ?? 0);
      const errSource =
        status === "failed"
          ? paired?.content ||
            paired?.summary ||
            event.content ||
            event.summary ||
            tr("도구 실행 오류", "Tool execution failed")
          : undefined;
      rawEntries.push({
        name: event.tool_name || paired?.tool_name || tr("도구", "Tool"),
        detail: concisePreview(event.summary || paired?.summary),
        kind: "tool",
        status,
        weight: spanWeightFromChars(byteCount, paired ? 2 : 1),
        request: parsePayloadOrRaw(reqSource),
        response: parsePayloadOrRaw(resSource),
        error: errSource,
        tokensIn: estimateTextTokens(reqSource),
        tokensOut: paired ? estimateTextTokens(resSource) : undefined,
        bytes: byteCount,
      });
    } else if (event.kind === "tool_result") {
      if (usedResult[i]) continue;
      const status = toSpanStatus(resolveTranscriptCallStatus(event, null, { settled }));
      const resSource = event.content.trim() ? event.content : event.summary;
      const byteCount = resSource?.length ?? 0;
      rawEntries.push({
        name: event.tool_name || tr("도구 결과", "Tool result"),
        detail: concisePreview(event.summary),
        kind: "tool",
        status,
        weight: spanWeightFromChars(byteCount),
        response: parsePayloadOrRaw(resSource),
        error:
          status === "failed"
            ? resSource || tr("도구 실행 오류", "Tool execution failed")
            : undefined,
        tokensOut: estimateTextTokens(resSource),
        bytes: byteCount,
      });
    } else if (
      event.kind === "thinking" ||
      event.kind === "assistant" ||
      event.kind === "result"
    ) {
      const status = toSpanStatus(resolveTranscriptCallStatus(event, null, { settled }));
      const bodySource = event.content.trim() ? event.content : event.summary;
      const includePrompt = !attachedPrompt && promptText.length > 0;
      if (includePrompt) attachedPrompt = true;
      const byteCount = (includePrompt ? promptText.length : 0) + (bodySource?.length ?? 0);
      rawEntries.push({
        name: eventTitle(event, tr),
        detail: concisePreview(event.summary || event.content),
        kind: "llm",
        status,
        weight: spanWeightFromChars(byteCount),
        request: includePrompt ? parsePayloadOrRaw(promptText) : undefined,
        response: parsePayloadOrRaw(bodySource),
        error:
          status === "failed"
            ? bodySource || tr("오류", "Error")
            : undefined,
        tokensIn: includePrompt ? estimateTextTokens(promptText) : undefined,
        tokensOut: estimateTextTokens(bodySource),
        bytes: byteCount,
      });
    } else if (event.kind === "error") {
      const bodySource = event.content.trim() ? event.content : event.summary;
      const byteCount = bodySource?.length ?? 0;
      rawEntries.push({
        name: event.tool_name || eventTitle(event, tr),
        detail: concisePreview(event.summary || event.content),
        kind: event.tool_name ? "tool" : "llm",
        status: "failed",
        weight: spanWeightFromChars(byteCount),
        response: parsePayloadOrRaw(bodySource),
        error: bodySource || tr("오류", "Error"),
        tokensOut: estimateTextTokens(bodySource),
        bytes: byteCount,
      });
    } else {
      const status = toSpanStatus(resolveTranscriptCallStatus(event, null, { settled }));
      const bodySource = event.content.trim() ? event.content : event.summary;
      const byteCount = bodySource?.length ?? 0;
      rawEntries.push({
        name: event.tool_name || eventTitle(event, tr),
        detail: concisePreview(event.summary || event.content),
        kind: "tool",
        status,
        weight: spanWeightFromChars(byteCount),
        response: parsePayloadOrRaw(bodySource),
        error:
          status === "failed"
            ? bodySource || tr("오류", "Error")
            : undefined,
        tokensOut: estimateTextTokens(bodySource),
        bytes: byteCount,
      });
    }
  }

  const durationMs = resolveTurnDurationMs(transcript, rawEntries.length);
  const spans = allocateProportionalSpans(
    rawEntries.map((item) => item.weight),
    durationMs,
  );

  const calls: NetworkCall[] = rawEntries.map((entry, idx) => {
    const { start, end } = spans[idx];
    const phases = computeProportionalPhases(end - start, entry.kind, entry.status);
    return {
      id: `${transcript.turn_id}-net-${idx + 1}`,
      name: entry.name,
      detail: entry.detail,
      kind: entry.kind,
      status: entry.status,
      agent: agentId,
      start,
      end,
      phases: { queued: phases.queued, waiting: phases.waiting },
      tokensIn: entry.tokensIn,
      tokensOut: entry.tokensOut,
      bytes: entry.bytes,
      request: entry.request,
      response: entry.response,
      error: entry.error,
    };
  });

  return {
    calls,
    agents: [{ id: agentId, name: agentName, color: providerMeta?.color }],
    durationMs,
  };
}

/** Builds a hierarchical FlameNode tree (0..durationMs) with character-estimated leaf tokens. */
export function buildTurnFlameRoot(
  transcript: api.SessionTranscript,
  events: api.SessionTranscriptEvent[],
  isKo: boolean,
  tr: TranscriptTranslator,
): { root: FlameNode; durationMs: number } {
  const providerMeta = normalizeBudgetProvider(transcript.provider);
  const modelName = providerMeta?.name;
  const { pairedResultForUse, usedResult } = pairTranscriptToolEvents(events);
  const settled = isTranscriptTurnSettled(transcript, events);

  interface RawFlameLeaf {
    name: string;
    kind: FlameNodeKind;
    status: FlameNodeStatus;
    weight: number;
    tokens: number;
    tool?: string;
    model?: string;
    detail?: string;
    error?: string;
  }

  const rawLeaves: RawFlameLeaf[] = [];

  for (let i = 0; i < events.length; i += 1) {
    const event = events[i];
    if (event.kind === "tool_use") {
      const resultIdx = pairedResultForUse[i];
      const paired = resultIdx >= 0 ? events[resultIdx] : null;
      const status = toSpanStatus(resolveTranscriptCallStatus(event, paired, { settled }));
      const toolName = event.tool_name || paired?.tool_name || tr("도구", "Tool");
      const chars = estimateEventChars(event) + (paired ? estimateEventChars(paired) : 0);
      rawLeaves.push({
        name: toolName,
        kind: "tool",
        tool: toolName,
        status,
        weight: spanWeightFromChars(chars, paired ? 2 : 1),
        tokens: chars > 0 ? Math.ceil(chars / 4) : 0,
        detail: concisePreview(event.summary || paired?.summary || event.content),
        error:
          status === "failed"
            ? paired?.content ||
              paired?.summary ||
              event.content ||
              event.summary ||
              tr("도구 실행 오류", "Tool execution failed")
            : undefined,
      });
    } else if (event.kind === "tool_result") {
      if (usedResult[i]) continue;
      const status = toSpanStatus(resolveTranscriptCallStatus(event, null, { settled }));
      const toolName = event.tool_name || tr("도구 결과", "Tool result");
      const chars = estimateEventChars(event);
      rawLeaves.push({
        name: toolName,
        kind: "tool",
        tool: toolName,
        status,
        weight: spanWeightFromChars(chars),
        tokens: chars > 0 ? Math.ceil(chars / 4) : 0,
        detail: concisePreview(event.summary || event.content),
        error:
          status === "failed"
            ? event.content || event.summary || tr("도구 실행 오류", "Tool execution failed")
            : undefined,
      });
    } else if (
      event.kind === "thinking" ||
      event.kind === "assistant" ||
      event.kind === "result"
    ) {
      const status = toSpanStatus(resolveTranscriptCallStatus(event, null, { settled }));
      const chars = estimateEventChars(event);
      rawLeaves.push({
        name: eventTitle(event, tr),
        kind: "llm",
        model: modelName,
        status,
        weight: spanWeightFromChars(chars),
        tokens: chars > 0 ? Math.ceil(chars / 4) : 0,
        detail: concisePreview(event.summary || event.content),
        error:
          status === "failed"
            ? event.content || event.summary || tr("오류", "Error")
            : undefined,
      });
    } else if (event.kind === "error") {
      const chars = estimateEventChars(event);
      const isToolError = Boolean(event.tool_name);
      rawLeaves.push({
        name: event.tool_name || eventTitle(event, tr),
        kind: isToolError ? "tool" : "llm",
        tool: event.tool_name ?? undefined,
        model: isToolError ? undefined : modelName,
        status: "failed",
        weight: spanWeightFromChars(chars),
        tokens: chars > 0 ? Math.ceil(chars / 4) : 0,
        detail: concisePreview(event.summary || event.content),
        error: event.content || event.summary || tr("오류", "Error"),
      });
    } else {
      const status = toSpanStatus(resolveTranscriptCallStatus(event, null, { settled }));
      const chars = estimateEventChars(event);
      const label = event.tool_name || eventTitle(event, tr);
      rawLeaves.push({
        name: label,
        kind: "tool",
        tool: event.tool_name || event.kind,
        status,
        weight: spanWeightFromChars(chars),
        tokens: chars > 0 ? Math.ceil(chars / 4) : 0,
        detail: concisePreview(event.summary || event.content),
        error:
          status === "failed"
            ? event.content || event.summary || tr("오류", "Error")
            : undefined,
      });
    }
  }

  const durationMs = resolveTurnDurationMs(transcript, rawLeaves.length);
  const spans = allocateProportionalSpans(
    rawLeaves.map((leaf) => leaf.weight),
    durationMs,
  );

  const children: FlameNode[] = rawLeaves.map((leaf, idx) => ({
    id: `${transcript.turn_id}-flame-${idx + 1}`,
    name: leaf.name,
    kind: leaf.kind,
    status: leaf.status,
    start: spans[idx].start,
    end: spans[idx].end,
    tokens: leaf.tokens,
    tool: leaf.tool,
    model: leaf.model,
    detail: leaf.detail,
    error: leaf.error,
  }));

  const rootStatus: FlameNodeStatus =
    children.length > 0 && children.every((child) => child.status === "failed")
      ? "failed"
      : "done";

  const root: FlameNode = {
    id: `${transcript.turn_id}-flame-root`,
    name: transcript.agent_id?.trim() || transcriptSelectionLabel(transcript, isKo),
    kind: "agent",
    model: modelName,
    start: 0,
    end: durationMs,
    status: rootStatus,
    tokens: children.length === 0 ? estimateTranscriptTokens(transcript) : 0,
    children,
  };

  return { root, durationMs };
}

function buildTokenBudgetLabels(tr: TranscriptTranslator): TokenBudgetLabels {
  return {
    title: tr("턴별 추정 토큰 예산", "Per-turn est. token budget"),
    actionLabel: tr("열기", "Open"),
    avgSuffix: tr("턴당 평균 (추정)", "est. avg / turn"),
    limitPrefix: tr("기준 한도", "Ref. limit"),
    withinLimit: tr("모든 턴이 기준 한도 이내 (추정)", "All turns within est. limit"),
    unknownModel: tr("미지정", "Unassigned"),
    empty: tr("집계된 턴 토큰 기록이 없습니다.", "No turn token estimates available."),
    chartAria: tr(
      "턴별 추정 토큰 사용량 막대 차트 (글자수/4 기준)",
      "Per-turn estimated token usage bar chart (chars/4)",
    ),
    overCount: (count) =>
      tr(`${count}개 턴 한도 초과 (추정)`, `${count} over est. limit`),
    moreModels: (count) => tr(`+${count}개 더`, `+${count} more`),
    runDetail: (label, model, tokens, overBy) =>
      overBy
        ? tr(
            `${label} · ${model} · 약 ${tokens} (+${overBy} 초과)`,
            `${label} · ${model} · ~${tokens} (+${overBy} over limit)`,
          )
        : tr(`${label} · ${model} · 약 ${tokens}`, `${label} · ${model} · ~${tokens}`),
  };
}

function buildNetworkLabels(tr: TranscriptTranslator): ToolCallsNetworkLabels {
  return {
    title: tr("모델 · 도구 호출 네트워크", "Model & tool call network"),
    liveBadge: tr("실시간", "Live"),
    searchPlaceholder: tr(
      "도구명, 요약, 페이로드 검색…",
      "Search tools, summary, payload…",
    ),
    searchAria: tr("네트워크 호출 검색", "Search network calls"),
    clearSearch: tr("검색어 지우기", "Clear search"),
    filterGroupAria: tr("호출 종류 및 상태 필터", "Call kind and status filter"),
    filterAll: tr("전체", "All"),
    filterLlm: tr("LLM", "LLM"),
    filterTool: tr("도구", "Tools"),
    filterErrors: tr("오류", "Errors"),
    filterRetries: tr("재시도", "Retries"),
    filterRunning: tr("실행 중", "Running"),
    colName: tr("호출", "Call"),
    colAgent: tr("에이전트", "Agent"),
    colStatus: tr("상태", "Status"),
    colSize: tr("추정 크기", "Est. size"),
    colWaterfall: tr("비례 시간 · 워터폴", "Proportional time · waterfall"),
    phaseQueued: tr("대기열", "Queued"),
    phaseWaiting: tr("응답 대기", "Waiting"),
    phaseExec: tr("실행", "Exec"),
    statusQueued: tr("대기", "Queued"),
    statusRunning: tr("실행 중", "Running"),
    statusDone: tr("완료", "Done"),
    statusFailed: tr("실패", "Failed"),
    kindLlm: tr("LLM", "LLM"),
    kindTool: tr("도구", "Tool"),
    expandRow: tr("하위 호출 펼치기", "Expand subcalls"),
    collapseRow: tr("하위 호출 접기", "Collapse subcalls"),
    emptyTitle: tr("기록된 네트워크 호출이 없습니다", "No network calls recorded"),
    emptyDescription: tr(
      "이 턴에 표시할 LLM 또는 도구 이벤트가 없습니다.",
      "No LLM or tool events were recorded for this turn.",
    ),
    noMatchesTitle: tr("조건에 맞는 호출이 없습니다", "No matching calls"),
    noMatchesDescription: tr(
      "필터 또는 검색어를 변경해 다른 호출을 확인하세요.",
      "Adjust the filter or search query to inspect other calls.",
    ),
    tabRequest: tr("요청 페이로드", "Request"),
    tabResponse: tr("응답 페이로드", "Response"),
    tabError: tr("오류 · 구간", "Error & phases"),
    copyJson: tr("복사", "Copy"),
    copiedJson: tr("복사됨", "Copied"),
    showAll: tr("전체 보기", "Show all"),
    showLess: tr("간략히 접기", "Show less"),
    closeInspector: tr("상세 인스펙터 닫기", "Close inspector"),
    noPayload: tr("기록된 페이로드가 없습니다.", "No payload recorded."),
    noErrors: tr("오류 없이 처리되었습니다.", "Completed without errors."),
    retriesTitle: tr("이전 재시도 이력", "Retry history"),
    phasesTitle: tr("비례 구간 소요 시간", "Proportional phase breakdown"),
    footerCalls: tr("건 호출", "calls"),
    footerTokens: tr("추정 토큰", "est. tokens"),
  };
}

function buildFlameLabels(tr: TranscriptTranslator): AgentFlameGraphLabels {
  return {
    title: tr(
      "에이전트 플레임 그래프 (추정 토큰)",
      "Agent flame graph (est. tokens)",
    ),
    rootLabel: tr("전체 턴", "Full turn"),
    metricGroupAria: tr("플레임 폭 기준 메트릭", "Flame width metric"),
    metricTime: tr("시간", "Time"),
    metricTokens: tr("추정 토큰", "Est. tokens"),
    metricCost: tr("비용", "Cost"),
    searchPlaceholder: tr(
      "스팬, 모델, 도구, 요약 검색…",
      "Search spans, model, tool, detail…",
    ),
    searchAria: tr("플레임 스팬 검색", "Search flame spans"),
    clearSearch: tr("검색어 지우기", "Clear search"),
    breadcrumbAria: tr("플레임 줌 경로", "Flame zoom path"),
    zoomIn: tr("이 스팬 확대", "Zoom into span"),
    zoomOut: tr("상위로 축소", "Zoom out"),
    resetZoom: tr("전체 보기", "Reset zoom"),
    retry: tr("실패 스팬 재시도", "Retry failed span"),
    navParent: tr("상위 스팬", "Parent span"),
    navChild: tr("하위 스팬", "Child span"),
    navPrev: tr("이전 스팬", "Previous span"),
    navNext: tr("다음 스팬", "Next span"),
    explorerTitle: tr("스팬 탐색 목록", "Span explorer"),
    kindAgent: tr("에이전트", "Agent"),
    kindLlm: tr("LLM", "LLM"),
    kindTool: tr("도구", "Tool"),
    statusRunning: tr("실행 중", "Running"),
    statusDone: tr("완료", "Done"),
    statusFailed: tr("실패", "Failed"),
    statusQueued: tr("대기", "Queued"),
    emptyTitle: tr("플레임 그래프 데이터가 없습니다", "No flame graph data"),
    emptyDescription: tr(
      "턴 이벤트가 기록되면 호출 폭이 여기에 표시됩니다.",
      "Span widths will appear here once turn events are recorded.",
    ),
    matchesSuffix: tr("건 일치", "matches"),
    sharePrefix: tr("점유율", "Share"),
    ownLabel: tr("자체", "Own"),
    totalLabel: tr("합산", "Total"),
    modelLabel: tr("모델", "Model"),
    toolLabel: tr("도구", "Tool"),
  };
}

export function TurnTokenBudgetSection({
  transcripts,
  isKo,
  tr,
}: {
  transcripts: api.SessionTranscript[];
  isKo: boolean;
  tr: TranscriptTranslator;
}) {
  const budget = useMemo(
    () => buildTurnTokenBudget(transcripts, isKo),
    [transcripts, isKo],
  );
  const labels = useMemo(() => buildTokenBudgetLabels(tr), [tr]);

  if (budget.runs.length === 0) return null;

  return (
    <div data-testid="turn-transcript-token-budget" className="min-w-0">
      <TokenBudget
        title={labels.title}
        runs={budget.runs}
        models={budget.models}
        limit={budget.limit}
        labels={labels}
      />
    </div>
  );
}

export interface TurnTraceViewsSectionProps {
  transcript: api.SessionTranscript;
  events: api.SessionTranscriptEvent[];
  timing: { actors: TimingActor[]; spans: TimingSpan[]; duration: number } | null;
  toolSummary: { tools: DeskTool[]; calls: DeskCall[] };
  showToolCalls: boolean;
  onToggleToolCalls: () => void;
  isKo: boolean;
  tr: TranscriptTranslator;
  view?: TranscriptTraceViewMode;
  defaultView?: TranscriptTraceViewMode;
  onViewChange?: (next: TranscriptTraceViewMode) => void;
}

export function TurnTraceViewsSection({
  transcript,
  events,
  timing,
  toolSummary,
  showToolCalls,
  onToggleToolCalls,
  isKo,
  tr,
  view: viewProp,
  defaultView = "timing",
  onViewChange,
}: TurnTraceViewsSectionProps) {
  const [innerView, setInnerView] = useState<TranscriptTraceViewMode>(defaultView);
  const view = viewProp ?? innerView;
  const setView = (next: TranscriptTraceViewMode) => {
    if (viewProp === undefined) setInnerView(next);
    onViewChange?.(next);
  };
  const tabRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const baseId = useId();
  const panelId = `${baseId}-panel`;

  const networkTrace = useMemo(
    () => (view === "network" ? buildTurnNetworkTrace(transcript, events, tr) : null),
    [view, transcript, events, tr],
  );
  const flameTrace = useMemo(
    () => (view === "flame" ? buildTurnFlameRoot(transcript, events, isKo, tr) : null),
    [view, transcript, events, isKo, tr],
  );

  const networkLabels = useMemo(() => buildNetworkLabels(tr), [tr]);
  const flameLabels = useMemo(() => buildFlameLabels(tr), [tr]);
  const toolCallLabels = useMemo(
    () => ({
      loading: tr("불러오는 중", "Loading"),
      empty: tr("연결된 도구와 호출이 없습니다.", "No connected tools or calls."),
      callsCount: (n: number) => tr(`${n}회 호출`, `${n} calls`),
      noCalls: tr("호출 없음", "No calls"),
      askFirst: tr("먼저 확인", "Ask first"),
      colTime: tr("시각", "TIME"),
      colTool: tr("도구", "TOOL"),
      colInput: tr("입력", "INPUT"),
      colStatus: tr("상태", "STATUS"),
      colDuration: tr("소요", "DURATION"),
      colTokens: tr("토큰", "TOKENS"),
      colRun: tr("실행", "RUN"),
      colActions: tr("작업", "Actions"),
      tableAria: tr("도구 호출 목록", "Tool calls"),
      status: {
        running: tr("실행 중", "Running"),
        done: tr("완료", "Done"),
        failed: tr("실패", "Failed"),
        waiting: tr("대기", "Waiting"),
      },
      open: tr("열기", "Open"),
      close: tr("닫기", "Close"),
      approve: tr("승인", "Approve"),
      reject: tr("거절", "Reject"),
      failedOnly: (n: number) => tr(`실패만 ${n}`, `Failed only ${n}`),
      detailAria: tr("호출 상세", "Call details"),
    }),
    [tr],
  );

  if (events.length === 0) return null;

  const tabs: Array<{
    mode: TranscriptTraceViewMode;
    label: string;
    count?: number;
    Icon: typeof Clock;
  }> = [
    { mode: "timing", label: tr("타이밍", "Timing"), Icon: Clock },
    {
      mode: "calls",
      label: tr("도구 호출", "Tool calls"),
      count: toolSummary.calls.length,
      Icon: Wrench,
    },
    { mode: "network", label: tr("네트워크 워터폴", "Network"), Icon: Network },
    { mode: "flame", label: tr("플레임 그래프", "Flame graph"), Icon: Flame },
  ];

  const handleTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>, idx: number) => {
    let nextIdx: number | null = null;
    if (event.key === "ArrowRight") nextIdx = (idx + 1) % tabs.length;
    else if (event.key === "ArrowLeft") nextIdx = (idx - 1 + tabs.length) % tabs.length;
    else if (event.key === "Home") nextIdx = 0;
    else if (event.key === "End") nextIdx = tabs.length - 1;
    if (nextIdx !== null) {
      event.preventDefault();
      setView(tabs[nextIdx].mode);
      tabRefs.current[nextIdx]?.focus();
    }
  };

  const renderToolCallsScreen = () => (
    <div data-testid="turn-transcript-tool-calls" className="min-w-0">
      <AgentToolCalls
        embedded
        live={false}
        workspace="AgentDesk"
        agent={transcript.agent_id || transcriptSelectionLabel(transcript, isKo)}
        model={(transcript.provider ?? "unknown").toUpperCase()}
        tools={toolSummary.tools}
        calls={toolSummary.calls}
        labels={toolCallLabels}
      />
    </div>
  );

  return (
    <div className="flex min-w-0 flex-col gap-3" data-testid="turn-transcript-trace-views">
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
        <DetailHeading>{tr("실행 트레이스", "Execution trace")}</DetailHeading>
        <div
          role="tablist"
          aria-label={tr("실행 트레이스 뷰 선택", "Select execution trace view")}
          data-testid="turn-transcript-trace-tabs"
          className="grid min-w-0 grid-cols-2 gap-1 rounded-xl bg-surface-subtle p-1 shadow-[inset_0_0_0_0.5px_var(--th-border-subtle)] sm:inline-flex sm:flex-wrap"
        >
          {tabs.map((tab, idx) => {
            const active = view === tab.mode;
            const Icon = tab.Icon;
            return (
              <button
                key={tab.mode}
                ref={(el) => {
                  tabRefs.current[idx] = el;
                }}
                type="button"
                role="tab"
                id={`${baseId}-${tab.mode}`}
                aria-selected={active}
                aria-controls={panelId}
                tabIndex={active ? 0 : -1}
                data-trace-view={tab.mode}
                data-testid={`turn-transcript-trace-tab-${tab.mode}`}
                onClick={() => setView(tab.mode)}
                onKeyDown={(e) => handleTabKeyDown(e, idx)}
                className={`inline-flex min-h-[44px] min-w-[44px] items-center justify-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--th-focus-ring,var(--accent))] ${
                  active
                    ? "bg-th-card-bg text-th-text-heading shadow-[0_1px_2px_rgb(0_0_0/0.08),inset_0_0_0_0.5px_var(--th-border-subtle)]"
                    : "text-th-text-secondary hover:bg-surface-light hover:text-th-text-primary"
                }`}
              >
                <Icon size={13} aria-hidden="true" className="shrink-0" />
                <span className="truncate">{tab.label}</span>
                {typeof tab.count === "number" && tab.count > 0 ? (
                  <span className="rounded-full bg-surface-medium px-1.5 py-0.5 text-[11px] leading-none tabular-nums text-th-text-secondary">
                    {tab.count}
                  </span>
                ) : null}
              </button>
            );
          })}
        </div>
      </div>

      <div
        role="tabpanel"
        id={panelId}
        aria-labelledby={`${baseId}-${view}`}
        className="flex min-w-0 flex-col gap-3"
      >
        {view === "timing" && (
          <>
            {timing && (
              <div data-testid="turn-transcript-timing" className="min-w-0">
                <AgentTiming
                  title={tr("실행 타이밍", "Execution timing")}
                  labels={{
                    title: tr("실행 타이밍", "Execution timing"),
                    idle: tr("대기", "Idle"),
                    active: tr("진행 중", "Running"),
                  }}
                  actors={timing.actors}
                  spans={timing.spans}
                  duration={timing.duration}
                  className="mt-0!"
                />
              </div>
            )}

            {toolSummary.calls.length > 0 && (
              <section
                className="flex min-w-0 flex-col gap-2"
                data-testid="turn-transcript-tool-calls-section"
              >
                <DetailHeading
                  aside={
                    <Button
                      variant="secondary"
                      size="sm"
                      className={KIT_TOUCH_BUTTON}
                      icon={<Wrench />}
                      iconRight={
                        <ChevronDown
                          className={
                            showToolCalls
                              ? "rotate-180 transition-transform"
                              : "transition-transform"
                          }
                        />
                      }
                      aria-expanded={showToolCalls}
                      data-testid="turn-transcript-tool-calls-toggle"
                      onClick={onToggleToolCalls}
                    >
                      {tr(
                        `도구 호출 요약 (${toolSummary.calls.length})`,
                        `Tool call summary (${toolSummary.calls.length})`,
                      )}
                    </Button>
                  }
                >
                  {tr("도구 호출", "Tool calls")}
                </DetailHeading>
                {showToolCalls && renderToolCallsScreen()}
              </section>
            )}
          </>
        )}

        {view === "calls" && renderToolCallsScreen()}

        {view === "network" && networkTrace && (
          <div data-testid="turn-transcript-network" className="min-w-0">
            <ToolCallsNetwork
              key={transcript.turn_id}
              title={networkLabels.title}
              calls={networkTrace.calls}
              agents={networkTrace.agents}
              now={networkTrace.durationMs}
              live={false}
              labels={networkLabels}
            />
          </div>
        )}

        {view === "flame" && flameTrace && (
          <div data-testid="turn-transcript-flame" className="min-w-0">
            <AgentFlameGraph
              key={transcript.turn_id}
              title={flameLabels.title}
              root={flameTrace.root}
              now={flameTrace.durationMs}
              formatCost={() => "—"}
              labels={flameLabels}
            />
          </div>
        )}
      </div>
    </div>
  );
}
