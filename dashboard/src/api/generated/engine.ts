export type AgentDispatchedSessionsResponse = { sessions: Array<DispatchedSessionView>, };

export type AgentSkillView = { id: string, name: string | null, description: string | null, source_path: string | null, trigger_patterns: string | null, updated_at: string | null, };

export type AgentSkillsResponse = { skills: Array<AgentSkillView>, sharedSkills: Array<AgentSkillView>, totalCount: number, };

export type ChannelResolutionKind = "provided_id" | "existing_channel" | "created_channel" | "checkpoint";

export type DispatchedSessionView = { id: number, session_key: string | null, agent_id: string | null, provider: string | null, status: string, active_dispatch_id: string | null, model: string | null, tokens: number, cwd: string | null, last_heartbeat: string | null, thread_channel_id: string | null, channel_id: string | null, thread_id: string | null, guild_id: string | null, channel_web_url: string | null, channel_deeplink_url: string | null, deeplink_url: string | null, thread_deeplink_url: string | null, kanban_card_id: string | null, };

export type ExecutionProjection = { execution_mode: string | null, effective_execution_mode: string | null, execution_compatibility: string, runner: JsonValue, headless_failure_notice_limit: number, execution_node: string | null, };

type JsonValue = number | string | boolean | Array<JsonValue> | { [key in string]: JsonValue } | null;

export type OnboardingCompletionChannelState = { role_id: string, requested_channel_name: string, channel_id: string, channel_name: string, created: boolean, resolution: ChannelResolutionKind, };

export type OnboardingCompletionStage = "channels_resolved" | "artifacts_persisted" | "completed";

export type OnboardingCompletionState = { request_fingerprint: string, guild_id: string, provider: string, rerun_policy: string, stage: OnboardingCompletionStage, partial_apply: boolean, retry_recommended: boolean, updated_at_ms: number, last_error: string | null, channels: Array<OnboardingCompletionChannelState>, };

export type OnboardingRerunPolicy = "reuse_existing" | "replace_existing";

export type OnboardingResumeState = "none" | "draft_available" | "partial_apply";

export type OnboardingSetupMode = "fresh" | "rerun";

export type OnboardingStatusAgent = { agent_id: string, name: string | null, channel_id: string | null, };

export type OnboardingStatusBotProviders = { provider: string | null, provider2: string | null, };

export type OnboardingStatusBotTokens = { provider: null, announce: null, notify: null, provider2: null, };

export type OnboardingStatusRerunPolicy = { applied: OnboardingRerunPolicy, explicit: boolean, supported: [OnboardingRerunPolicy, OnboardingRerunPolicy], };

export type OnboardingStatusResponse = { completed: boolean, agent_count: number, bot_tokens: OnboardingStatusBotTokens, bot_providers: OnboardingStatusBotProviders, guild_id: string | null, owner_id: string | null, agents: Array<OnboardingStatusAgent>, draft_available: boolean, setup_mode: OnboardingSetupMode, resume_state: OnboardingResumeState, completion_state: OnboardingCompletionState | null, partial_apply: boolean, retry_recommended: boolean, rerun_policy: OnboardingStatusRerunPolicy, };

export type OptionalConnectorState = "ready" | "skipped" | "missing_config" | "missing_path" | "missing_provider" | "invalid_config";

export type OptionalConnectorStatus = { id: string, name: string, state: OptionalConnectorState, optional: boolean, env_var: string, source: string | null, reason: string | null, detail: string, setup_actions: Array<string>, capabilities: Array<string>, };

export type OptionalConnectorSummary = { ready: number, skipped: number, missing_config: number, missing_path: number, missing_provider: number, invalid_config: number, invalid: number, total: number, core_runtime_blocking: boolean, };

export type OptionalConnectorsResponse = { connectors: Array<OptionalConnectorStatus>, summary: OptionalConnectorSummary, };

export type PatchRoutineResponse = { routine: RoutineView, };

export type RoutineDiscordLogStatus = { status: string, warning_code?: string, warning?: string, };

export type RoutineLifecycleResult = { ok: boolean, routine_id: string, discord_log: RoutineDiscordLogStatus, };

export type RoutineListItem = { last_run: RoutineRunRecord | null, id: string, agent_id: string | null, fallback_agent_id: string | null, max_retries: number, script_ref: string | null, name: string, status: string, execution_strategy: string, schedule: string | null, next_due_at: string | null, last_run_at: string | null, last_result: string | null, checkpoint: JsonValue | null, discord_thread_id: string | null, timeout_secs: number | null, in_flight_run_id: string | null, pause_reason: string | null, created_at: string, updated_at: string, } & Partial<ExecutionProjection> & { provider: string | null, model: string | null, effective_provider: string | null, provider_source: string, model_source: string, };

export type RoutineListResponse = { routines: Array<RoutineListItem>, default_timeout_secs: number, };

export type RoutineMetrics = { routines_total: number, routines_enabled: number, routines_paused: number, routines_detached: number, runs_total: number, runs_running: number, runs_succeeded: number, runs_failed: number, runs_skipped: number, runs_paused: number, runs_interrupted: number, runs_error: number, avg_latency_ms: number | null, };

export type RoutineMetricsFilters = { agent_id: string | null, since: string | null, };

export type RoutineMetricsResponse = { metrics: RoutineMetrics, filters: RoutineMetricsFilters, };

export type RoutineRecord = { id: string, agent_id: string | null, fallback_agent_id: string | null, max_retries: number, script_ref: string | null, name: string, status: string, execution_strategy: string, schedule: string | null, next_due_at: string | null, last_run_at: string | null, last_result: string | null, checkpoint: JsonValue | null, discord_thread_id: string | null, timeout_secs: number | null, in_flight_run_id: string | null, pause_reason: string | null, created_at: string, updated_at: string, };

export type RoutineRunArchiveResponse = { timezone: "Asia/Seoul", from: string, to: string, days: Array<RoutineRunDayCounts>, date: string | null, limit: number, runs: Array<RoutineRunSearchRecord>, };

export type RoutineRunDayCounts = { date: string, total: number, succeeded: number, failed: number, interrupted: number, paused: number, };

export type RoutineRunNowResponse = { outcome: RoutineRunOutcome, discord_log: RoutineDiscordLogStatus, };

export type RoutineRunOutcome = { run_id: string, routine_id: string, script_ref: string, action: string, status: string, result_json: JsonValue | null, error: string | null, fresh_context_guaranteed: boolean, };

export type RoutineRunRecord = { id: string, routine_id: string, status: string, action: string | null, turn_id: string | null, lease_expires_at: string | null, retry_count: number, next_retry_at: string | null, attempts: JsonValue, result_json: JsonValue | null, error: string | null, discord_log_status: string | null, discord_log_error: string | null, discord_message_id: string | null, discord_log_sections: JsonValue, run_spec: JsonValue | null, started_at: string, finished_at: string | null, created_at: string, updated_at: string, failure_incident: string | null, };

export type RoutineRunSearchRecord = { id: string, routine_id: string, agent_id: string | null, script_ref: string | null, name: string, status: string, action: string | null, result_json: JsonValue | null, error: string | null, started_at: string, finished_at: string | null, created_at: string, updated_at: string, };

export type RoutineRunsResponse = { runs: Array<RoutineRunRecord>, };

export type RoutineView = { id: string, agent_id: string | null, fallback_agent_id: string | null, max_retries: number, script_ref: string | null, name: string, status: string, execution_strategy: string, schedule: string | null, next_due_at: string | null, last_run_at: string | null, last_result: string | null, checkpoint: JsonValue | null, discord_thread_id: string | null, timeout_secs: number | null, in_flight_run_id: string | null, pause_reason: string | null, created_at: string, updated_at: string, } & Partial<ExecutionProjection> & { provider: string | null, model: string | null, effective_provider: string | null, provider_source: string, model_source: string, };

export type EngineResponseContract = {
  AgentDispatchedSessionsResponse: AgentDispatchedSessionsResponse;
  AgentSkillsResponse: AgentSkillsResponse;
  OnboardingStatusResponse: OnboardingStatusResponse;
  OptionalConnectorsResponse: OptionalConnectorsResponse;
  PatchRoutineResponse: PatchRoutineResponse;
  RoutineLifecycleResult: RoutineLifecycleResult;
  RoutineListResponse: RoutineListResponse;
  RoutineMetricsResponse: RoutineMetricsResponse;
  RoutineRunArchiveResponse: RoutineRunArchiveResponse;
  RoutineRunNowResponse: RoutineRunNowResponse;
  RoutineRunsResponse: RoutineRunsResponse;
};
