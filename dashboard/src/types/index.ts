import type { UiLanguage } from "../i18n";

export type AgentStatus = "idle" | "working" | "break" | "offline";
export type CliProvider =
  | "claude"
  | "codex"
  | "gemini"
  | "copilot"
  | "antigravity"
  | "api";

export type ActivitySource = "idle" | "agentdesk";

export interface Agent {
  id: string;
  name: string;
  name_ko: string;
  acts_as_planning_leader?: number | null;
  provider?: CliProvider;
  cli_provider?: CliProvider;
  role_id?: string | null;
  session_info?: string | null;
  activity_source?: ActivitySource;
  agentdesk_working_count?: number;
  current_thread_channel_id?: string | null;
  workflow_pack_key?: string | null;
  avatar_emoji: string;
  personality: string | null;
  system_prompt?: string | null;
  status: AgentStatus;
  prompt_path?: string | null;
  prompt_content?: string | null;
  current_task_id?: string | null;
  stats_tasks_done: number;
  stats_tokens: number;
  discord_channel_id?: string | null;
  discord_channel_id_alt?: string | null;
  discord_channel_id_codex?: string | null;
  discord_channel_cc?: string | null;
  discord_channel_cdx?: string | null;
  discord_channel_alt?: string | null;
  created_at: number;
}

export type { AuditLogView as AuditLogEntry } from "../api/generated/dashboardResponses";

export type { SkillCatalogEntry } from "../api/generated/dashboardResponses";

export type WSEventType =
  | "agent_status"
  | "agent_created"
  | "agent_deleted"
  | "dispatched_session_new"
  | "dispatched_session_update"
  | "dispatched_session_disconnect"
  | "dashboard_changed"
  | "dashboard_resync"
  | "connected";

export interface RunningTool {
  name: string | null;
  started_at: string | null;
}

export interface DashboardChangedPayload {
  topic: string;
  id: string;
  project_id: string | null;
  op: "created" | "updated" | "deleted";
  revision: number | null;
  hint:
    | { board_stage: string }
    | { working: boolean; session?: { key: string; active: boolean } }
    | { agent_id: string | null; channel_id: string | null; running: boolean; session_key?: string; tool?: RunningTool }
    | null;
}

export interface WSEvent {
  type: WSEventType;
  payload: unknown;
  ts?: number;
}

export interface CompanySettings {
  companyName: string;
  ceoName: string;
  theme: "dark" | "light" | "auto";
  language: UiLanguage;
}

export const DEFAULT_SETTINGS: CompanySettings = {
  companyName: "AgentDesk Dashboard",
  ceoName: "CEO",
  theme: "dark",
  language: "ko",
};

export type DispatchedSessionStatus =
  | "turn_active"
  | "awaiting_bg"
  | "awaiting_user"
  | "idle"
  | "disconnected"
  | "aborted"
  | "working";

export interface DispatchedSession {
  id: string;
  session_key: string;
  instance_id?: string | null;
  name: string | null;
  linked_agent_id: string | null;
  agent_id?: string | null;
  inferred_linked_agent?: boolean;
  provider: string | null;
  model: string | null;
  status: DispatchedSessionStatus;
  status_raw?: string | null;
  session_info: string | null;
  avatar_emoji: string;
  tokens: number;
  connected_at: number;
  last_seen_at: number | null;
  thread_channel_id?: string | null;
  resolved_thread_channel_id?: string | null;
  guild_id?: string | null;
  channel_web_url?: string | null;
  channel_deeplink_url?: string | null;
  channel_id?: string | null;
  thread_id?: string | null;
  deeplink_url?: string | null;
  thread_deeplink_url?: string | null;
}

export * from "./analytics";
