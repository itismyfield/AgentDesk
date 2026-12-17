export type AgentDetail = { prompt_path: string | null, prompt_content: string | null, id: string, name: string, name_ko: string | null, provider: string | null, cli_provider: string | null, identity: AgentIdentityResponse, avatar_emoji: string | null, discord_channel_id: string | null, discord_channel_alt: string | null, discord_channel_cc: string | null, discord_channel_cdx: string | null, discord_channel_id_codex: string | null, status: string | null, visual_status: string, visual_status_emoji: string, visual_status_code: string, stats_tasks_done: number, stats_tokens: number, sprite_number: number | null, created_at: string | null, alias: null, role_id: string | null, personality: null, current_task_id: string | null, current_thread_channel_id: string | null, };

export type AgentDetailResponse = { agent: AgentDetail, };

export type AgentIdentityResponse = { agent_id: string, provider: string, model: string | null, model_short: string, auth_profile: string, label: string, short: string, };

export type AgentListItem = { id: string, name: string, name_ko: string | null, provider: string | null, cli_provider: string | null, identity: AgentIdentityResponse, avatar_emoji: string | null, discord_channel_id: string | null, discord_channel_alt: string | null, discord_channel_cc: string | null, discord_channel_cdx: string | null, discord_channel_id_codex: string | null, status: string | null, visual_status: string, visual_status_emoji: string, visual_status_code: string, stats_tasks_done: number, stats_tokens: number, sprite_number: number | null, created_at: string | null, alias: null, role_id: string | null, personality: null, current_task_id: string | null, current_thread_channel_id: string | null, };

export type AgentListResponse = { agents: Array<AgentListItem>, };

export type AgentUpdateResponse = { agent: AgentDetail, prompt: JsonValue | null, };

export type AutoClosedFrom = { status: NodeStatus, stage: string, updated_at: string, to_status: NodeStatus, to_stage: string, issue_url: string, issue_closed_at: string | null, synced_at: string, manually_changed: boolean, wait: NodeWait | null, due_at: string | null, };

export type Campaign = { id: string, title: string, description: string, status: CampaignStatus, round: number, revision: number, auto_queue: boolean, nodes: Array<Node>, created_at: string, updated_at: string, };

export type CampaignDetailResponse = { campaign: Campaign, live: { [key in string]: NodeLiveStatus }, issue_drift: Array<DriftEntry>, stale: Array<StaleNode>, launch_order: Array<LaunchEntry>, priority_stall: Array<StallEntry>, };

export type CampaignDigestListResponse = { campaigns: Array<JsonValue>, limit: number, offset: number, };

export type CampaignListResponse = { campaigns: Array<Campaign>, live: { [key in string]: { [key in string]: NodeLiveStatus } }, issue_drift: { [key in string]: Array<DriftEntry> }, stale: CampaignStaleResponse, limit: number, offset: number, };

export type CampaignStaleResponse = { nodes: { [key in string]: Array<StaleNode> }, open_issues_without_node: Array<OpenIssueWithoutNode>, open_issues_refreshed_at: { [key in string]: string }, };

export type CampaignStatus = "planned" | "active" | "paused" | "completed" | "cancelled";

export type Check = { probe: Probe, due_h: number, deadline: string | null, receipt: CheckReceipt | null, };

export type CheckKind = "ci" | "log" | "api" | "e2e" | "human";

export type CheckReceipt = { verdict: Verdict, evidence_ref: string, };

export type Claim = { id: string, expires_at: string, };

export type DashboardDispatchedSession = { active_dispatch_id: string | null, agent_id: string | null, avatar_emoji: string, connected_at: number | null, cwd: string | null, delivery_state: string, dispatch_created_at: string | null, dispatch_row_status: string | null, dispatch_sent_at: string | null, dispatch_thread_id: string | null, dispatch_type: string | null, id: string, instance_id: string | null, last_heartbeat: string | null, last_seen_at: string | null, linked_agent_id: string | null, model: string | null, name: string | null, owner?: SessionOwnerResponse, provider: string | null, recovery_identifiers: DashboardRecoveryIdentifiers, resolved_thread_channel_id: string | null, session_info: string | null, session_info_raw: string | null, session_key: string | null, sprite_number: number | null, status: string, thread_channel_id: string | null, tmux_session: string | null, tokens: number, };

export type DashboardOkResponse = { ok: boolean, };

export type DashboardRecoveryIdentifiers = { active_dispatch_id: string | null, session_key: string | null, thread_channel_id: string | null, tmux_session: string | null, };

export type DeployCheck = { kind: CheckKind, cmd: string, due_h: number, probe?: string, };

export type DispatchedSessionListResponse = { sessions: Array<DashboardDispatchedSession>, };

export type DriftEntry = { node_id: string, issue_url: string, node_status: NodeStatus, reason: DriftReason, observed_at: string, };

export type DriftReason = "open_issue" | "changed_after_auto_close";

export type EvidenceRecord = { summary: string, command: string | null, result: string | null, head_sha: string | null, recorded_at: string | null, references: Array<string>, };

export type Field<T> = T | null;

export type HostEvidence = { boot: string, boot_started_at_ms: number, binary_digest: string, };

export type HostRollout = { previous_boot: string, boot: string, binary_digest: string, checks: { [key in Probe]?: CheckReceipt }, };

export type IssueDrift = { issue_url: string, reason: DriftReason, observed_at: string, };

type JsonValue = number | string | boolean | Array<JsonValue> | { [key in string]: JsonValue } | null;

export type LaunchEntry = { node_id: string, priority: Slot | null, roi: number | null, newly_unblocked: number, };

export type Node = { updated_at: string, phase_entered_at: string | null, attempts: number | null, auto_closed_from?: AutoClosedFrom, issue_drift?: IssueDrift, deploy_verification?: Verification, id: string, title: string, status: NodeStatus, stage: string, phase: NodePhase | null, group: string | null, round: number, assignee: string | null, session_id: string | null, provider: string | null, dependencies: Array<string>, issue_url: string | null, pr_url: string | null, head_sha: string | null, evidence: Array<string>, next_action: string | null, blocker: string | null, summary: string | null, benefit: string | null, post_merge_hold: string | null, details: string, acceptance: Array<string>, findings: Array<string>, evidence_records: Array<EvidenceRecord>, wait: NodeWait | null, due_at: string | null, checks: Array<DeployCheck>, deploy_target?: string, priority?: Field<Slot>, roi?: Field<number>, };

export type NodeLiveStatus = { card_id: string, card_status: string, dispatch_id: string | null, dispatch_type: string | null, dispatch_status: string | null, session_status: string | null, session_seen_at: string | null, running: boolean, working_dispatch_id: string | null, working_dispatch_type: string | null, working_session_id: string | null, working_session_status: string | null, working_session_seen_at: string | null, queue_status: string | null, };

export type NodePhase = "design" | "implement" | "review" | "repair" | "landing_prep" | "ci" | "deploy_check";

export type NodeStatus = "pending" | "running" | "blocked" | "completed" | "failed" | "skipped";

export type NodeWait = { kind: WaitKind, ref: string, };

export type Observation = { rollout: Rollout, verified_at: string, hosts: { [key in string]: HostEvidence }, };

export type OpenIssueWithoutNode = { repo: string, number: number, url: string, title: string, observed_at: string, finished_nodes: Array<string>, };

export type Probe = "main_ci" | "health_detail" | "fail_closed_warn_rate" | "relay_round_trip" | "human";

export type PromptManifestStorageStats = { total_stored_bytes: number, total_original_bytes: number, truncated_count: number, manifest_count: number, layer_count: number, oldest_full_content_at: string | null, retention_horizon_at: string | null, retention_days: number, per_layer_max_bytes_adk_provided: number, per_layer_max_bytes_user_derived: number, enabled: boolean, restart_required_for_config_changes: boolean, config_applied_at: string, config_source: string, hot_reload: boolean, };

export type Rollout = { rollout_id: string, release_sha: string, deploy_target: string, started_at: string, hosts: { [key in string]: HostRollout }, };

export type SessionListItem = { id: number, session_key: string | null, instance_id: string | null, agent_id: string | null, provider: string | null, status: string | null, active_dispatch_id: string | null, model: string | null, tokens: number, cwd: string | null, last_heartbeat: string | null, owner: SessionOwnerResponse, channel_id?: string | null, restart_gate_local_tmux?: boolean, };

export type SessionListResponse = { sessions: Array<SessionListItem>, };

export type SessionOwnerResponse = { instance_id: string | null, scope: string, is_local: boolean, node_status: string | null, api_base_url: string | null, routable: boolean, reason: string | null, };

export type SettingsConfigEntriesResponse = { entries: Array<SettingsConfigEntry>, };

export type SettingsConfigEntry = { key: string, value: string | null, category: string, label_ko: string, label_en: string, description_ko: string, default: string | null, baseline: string | null, baseline_source: string | null, override_active: boolean, editable: boolean, restart_behavior: string, };

export type SettingsConfigPatchResponse = { ok: boolean, updated: number, rejected: Array<string>, };

export type Slot = "0" | "0'" | "1" | "2";

export type Stage = "armed" | "observed" | "passed" | "repair" | "expired";

export type StaleNode = { node_id: string, issue_url: string | null, status: NodeStatus, phase: NodePhase | null, due_at: string | null, wait: NodeWait | null, reasons: Array<StaleReason>, };

export type StaleReason = "wait_satisfied" | "overdue" | "blocked_without_wait";

export type StallEntry = { node_id: string, issue_url: string | null, status: NodeStatus, phase: NodePhase | null, due_at: string | null, wait: NodeWait | null, reasons: Array<StaleReason>, priority: Slot | null, roi: number | null, newly_unblocked: number, };

export type Verdict = "passed" | "failed";

export type Verification = { attempt_id: string, stage: Stage, merge_sha: string, deploy_target: string, targets: Array<string>, armed_at: string, deployment_deadline: string, checks: Array<Check>, observation: Observation | null, claim: Claim | null, last_claimed_at: string | null, };

export type WaitKind = "node" | "issue" | "deploy" | "decision" | "time" | "human";

export type RuntimeResponseContract = {
  AgentDetailResponse: AgentDetailResponse;
  AgentListResponse: AgentListResponse;
  AgentUpdateResponse: AgentUpdateResponse;
  CampaignDetailResponse: CampaignDetailResponse;
  CampaignDigestListResponse: CampaignDigestListResponse;
  CampaignListResponse: CampaignListResponse;
  DashboardOkResponse: DashboardOkResponse;
  DispatchedSessionListResponse: DispatchedSessionListResponse;
  PromptManifestStorageStats: PromptManifestStorageStats;
  SessionListResponse: SessionListResponse;
  SettingsConfigEntriesResponse: SettingsConfigEntriesResponse;
  SettingsConfigPatchResponse: SettingsConfigPatchResponse;
};
