export type AgentExecutionNodeResponse = { default_node_id: string | null, routing_enforced: boolean, };

export type AgentExecutionNodeUpdateResponse = { default_node_id: string | null, };

export type CronJob = { "source": "cron" } & CronTickJob | { "source": "maintenance" } & MaintenanceJobStatus;

export type CronJobsResponse = { jobs: Array<CronJob>, };

export type CronTickJob = { id: string, name: string, enabled: boolean, schedule: CronTickSchedule, state: CronTickState, };

export type CronTickSchedule = { kind: string, everyMs: number, };

export type CronTickState = { status: string, lastStatus: string, lastRunAtMs: number | null, nextRunAtMs: number | null, };

type JsonValue = number | string | boolean | Array<JsonValue> | { [key in string]: JsonValue } | null;

export type MaintenanceJobState = { status: string, lastStatus: string, lastRunAtMs: number | null, lastRunAt: string | null, nextRunAtMs: number | null, nextRunAt: string | null, lastDurationMs: number | null, lastError: string | null, runCount: number, failureCount: number, };

export type MaintenanceJobStatus = { id: string, name: string, enabled: boolean, schedule: MaintenanceScheduleStatus, state: MaintenanceJobState, };

export type MaintenanceScheduleStatus = { kind: string, everyMs: number, startupStaggerMs: number, };

export type PublicE2eCells = { alarm_count: number, alarm_kinds: { [key in string]: number }, gateway_only_channel_count: number, };

export type PublicHealthResponse = { startup_status: string, startup_degraded: boolean, startup_degraded_reasons: Array<JsonValue>, latest_startup_doctor: JsonValue, ok: boolean, status: string, version: string, db: boolean, dashboard: boolean, server_up: boolean, fully_recovered: boolean, cluster_standby: boolean, runtime_profile: string | null, modules: JsonValue, dashboard_required: boolean | null, degraded: boolean, degraded_reasons: Array<JsonValue>, expired_relay_ledgers: Array<string>, idle_unobserved_relays: Array<string>, delivery_record_rollout?: JsonValue, release_source?: JsonValue, intake_routing?: JsonValue, tui_output_gateway_channels?: Array<string>, e2e_cells?: PublicE2eCells, standby_expected?: boolean, role_expected_reasons?: Array<JsonValue>, test_instance?: PublicTestInstance, };

export type PublicTestIdentity = { name: string, application_id: string, device: number, inode: number, size: number, mtime_ns: number, ctime_ns: number, };

export type PublicTestInstance = { schema: number, instance_id: string, head: string, pid: number, binary_sha256: string, nonce: string, port: number, identities: Array<PublicTestIdentity>, live_ready: boolean, };

export type ReleaseNoteDetail = { messages: JsonValue, data_model: JsonValue, id: number, period_start: string, period_end: string, title: string, created_at: string, updated_at: string, };

export type ReleaseNoteListResponse = { notes: Array<ReleaseNoteSummary>, };

export type ReleaseNoteSummary = { id: number, period_start: string, period_end: string, title: string, created_at: string, updated_at: string, };

export type SkillCatalogEntry = { name: string, description: string, description_ko: string, total_calls: number, last_used_at: number | null, disk_present: boolean, };

export type SkillCatalogResponse = { catalog: Array<SkillCatalogEntry>, include_stale: boolean, };

export type SkillRankingByAgentRow = { agent_role_id: string, agent_name: string, skill_name: string, skill_desc_ko: string, calls: number, last_used_at: number | null, disk_present: boolean, };

export type SkillRankingOverallRow = { skill_name: string, skill_desc_ko: string, calls: number, last_used_at: number | null, disk_present: boolean, };

export type SkillRankingResponse = { window: string, include_stale: boolean, overall: Array<SkillRankingOverallRow>, byAgent: Array<SkillRankingByAgentRow>, };

export type ServerResponseContract = {
  AgentExecutionNodeResponse: AgentExecutionNodeResponse;
  AgentExecutionNodeUpdateResponse: AgentExecutionNodeUpdateResponse;
  CronJobsResponse: CronJobsResponse;
  PublicHealthResponse: PublicHealthResponse;
  ReleaseNoteDetail: ReleaseNoteDetail;
  ReleaseNoteListResponse: ReleaseNoteListResponse;
  SkillCatalogResponse: SkillCatalogResponse;
  SkillRankingResponse: SkillRankingResponse;
};
