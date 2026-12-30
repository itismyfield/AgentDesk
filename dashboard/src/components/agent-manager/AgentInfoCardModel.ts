import { stopAgentTurn as stopTurn, stoppedCommands } from "../../api/agentActivity";
import type { SkillRankingByAgentRow } from "../../api";
import type { DiscordBinding } from "../../api/client";
import { ApiRequestError } from "../../api/httpClient";
import type { AgentMonitorStep, AgentMonitorStepKind, AgentMonitorStepStatus } from "../../kit/pro/agent-monitor";
import type { DispatchedSession } from "../../types";
import type { HomeTurn } from "../home/homeModel";
import type { Translator } from "./types";

export const LIVE_SESSION_STATUSES = new Set(["turn_active", "working", "awaiting_bg", "awaiting_user", "idle"]);
const TURN_STATUSES = new Set(["turn_active", "working"]);

const STEP_KINDS: Array<[RegExp, AgentMonitorStepKind]> = [
  [/^(Read|NotebookRead|read_file)$/i, "read"],
  [/^(Grep|Glob|LS|WebSearch|search_web|rg|find)$/i, "search"],
  [/^(Edit|MultiEdit|Write|NotebookEdit|edit_file|write_file)$/i, "edit"],
  [/^(Bash|exec_command|run_command)$/i, "run"],
  [/^(WebFetch|curl)$/i, "web"],
];

export const isTurnSession = (session: DispatchedSession) => TURN_STATUSES.has(session.status);

export const sessionChannelId = (session: DispatchedSession) =>
  session.thread_channel_id ?? session.resolved_thread_channel_id ?? session.thread_id ?? session.channel_id ?? null;

export function turnMonitorSteps(turn: HomeTurn | undefined, tr: Translator): AgentMonitorStep[] {
  const raw = turn?.tool_events;
  if (!Array.isArray(raw) || raw.length === 0) return [];
  return raw.map((entry, index) => {
    const ev = entry as { kind?: string; status?: string; tool_name?: string | null; summary?: string; line?: string };
    const tool = ev.tool_name?.trim() || undefined;
    const label = ev.summary?.trim() || ev.line?.trim() || tool || tr("도구 실행", "Tool step");
    const kind: AgentMonitorStepKind = tool ? (STEP_KINDS.find(([re]) => re.test(tool))?.[1] ?? "think") : "think";
    const isLast = index === raw.length - 1 && turn?.status !== "idle";
    const status: AgentMonitorStepStatus =
      ev.status === "failed" || ev.status === "error"
        ? "failed"
        : ev.status === "running" || (isLast && ev.status !== "done" && ev.status !== "completed")
          ? "running"
          : "done";
    return {
      id: `${index}-${tool ?? ev.kind ?? "step"}`,
      label,
      kind,
      status,
      tool,
      output: ev.line && ev.line.trim() !== label ? ev.line.trim() : undefined,
    };
  });
}

export async function stopAgentTurn(agentId: string, tr: Translator): Promise<{ ok: boolean; message: string }> {
  try {
    const response = await stopTurn(agentId);
    return { ok: true, message: stoppedCommands(response, tr) };
  } catch (error) {
    const detail = error instanceof ApiRequestError ? error.message : "stop failed";
    return { ok: false, message: detail };
  }
}

export function splitLinkedSessions(sessions: DispatchedSession[]): { live: DispatchedSession[]; finished: DispatchedSession[]; closed: number } {
  const live = sessions.filter((session) => LIVE_SESSION_STATUSES.has(session.status));
  const finished = sessions.filter((session) => !LIVE_SESSION_STATUSES.has(session.status));
  return { live, finished, closed: finished.length };
}

export function agentSkillCalls(rows: SkillRankingByAgentRow[], agentId: string) {
  return rows
    .filter((row) => row.agent_role_id === agentId)
    .sort((left, right) => right.calls - left.calls)
    .map((row) => ({ id: row.skill_name, label: row.skill_name, value: row.calls }));
}

export function timeAgo(ms: number, isKo: boolean): string {
  const diff = Date.now() - ms;
  const mins = Math.floor(diff / 60000);
  if (mins < 1) return isKo ? "방금" : "just now";
  if (mins < 60) return isKo ? `${mins}분 전` : `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return isKo ? `${hrs}시간 전` : `${hrs}h ago`;
  const days = Math.floor(hrs / 24);
  return isKo ? `${days}일 전` : `${days}d ago`;
}

export function inferBindingSource(binding: DiscordBinding): string {
  if (binding.channelId?.startsWith("dm:")) return "dm";
  if (binding.source) return binding.source;
  return "channel";
}

export function bindingSourceLabel(source: string): string {
  switch (source) {
    case "role-map":
      return "RoleMap";
    case "primary":
      return "Primary";
    case "alt":
      return "Alt";
    case "codex":
      return "Codex";
    case "dm":
      return "DM";
    default:
      return "Channel";
  }
}
