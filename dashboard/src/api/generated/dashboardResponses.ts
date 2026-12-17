import { z } from "zod";

export const publicE2eCellsSchema = z.looseObject({
  "alarm_count": z.number(),
  "alarm_kinds": z.record(z.string(), z.number()),
  "gateway_only_channel_count": z.number(),
});
export type PublicE2eCells = z.infer<typeof publicE2eCellsSchema>;

export const publicTestIdentitySchema = z.looseObject({
  "name": z.string(),
  "application_id": z.string(),
  "device": z.number(),
  "inode": z.number(),
  "size": z.number(),
  "mtime_ns": z.number(),
  "ctime_ns": z.number(),
});
export type PublicTestIdentity = z.infer<typeof publicTestIdentitySchema>;

export const publicTestInstanceSchema = z.looseObject({
  "schema": z.number(),
  "instance_id": z.string(),
  "head": z.string(),
  "pid": z.number(),
  "binary_sha256": z.string(),
  "nonce": z.string(),
  "port": z.number(),
  "identities": z.array(publicTestIdentitySchema),
  "live_ready": z.boolean(),
});
export type PublicTestInstance = z.infer<typeof publicTestInstanceSchema>;

export const publicHealthSummarySchema = z.looseObject({
  "ok": z.boolean(),
  "status": z.string(),
  "version": z.string(),
  "db": z.boolean(),
  "dashboard": z.boolean(),
  "server_up": z.boolean(),
  "fully_recovered": z.boolean(),
  "cluster_standby": z.boolean(),
  "runtime_profile": z.string().nullable(),
  "modules": z.json(),
  "dashboard_required": z.boolean().nullable(),
  "degraded": z.boolean(),
  "degraded_reasons": z.array(z.json()),
  "expired_relay_ledgers": z.array(z.string()),
  "idle_unobserved_relays": z.array(z.string()),
  "delivery_record_rollout": z.json().optional(),
  "release_source": z.json().optional(),
  "intake_routing": z.json().optional(),
  "tui_output_gateway_channels": z.array(z.string()).optional(),
  "e2e_cells": publicE2eCellsSchema.optional(),
  "standby_expected": z.boolean().optional(),
  "role_expected_reasons": z.array(z.json()).optional(),
  "test_instance": publicTestInstanceSchema.optional(),
});
export type PublicHealthSummary = z.infer<typeof publicHealthSummarySchema>;

export const publicHealthResponseSchema = z.looseObject({
  ...publicHealthSummarySchema.shape,
  "startup_status": z.string(),
  "startup_degraded": z.boolean(),
  "startup_degraded_reasons": z.array(z.json()),
  "latest_startup_doctor": z.json(),
});
export type PublicHealthResponse = z.infer<typeof publicHealthResponseSchema>;

export const agentIdentityResponseSchema = z.looseObject({
  "agent_id": z.string(),
  "provider": z.string(),
  "model": z.string().nullable(),
  "model_short": z.string(),
  "auth_profile": z.string(),
  "label": z.string(),
  "short": z.string(),
});
export type AgentIdentityResponse = z.infer<typeof agentIdentityResponseSchema>;

export const agentListItemSchema = z.looseObject({
  "id": z.string(),
  "name": z.string(),
  "name_ko": z.string().nullable(),
  "provider": z.string().nullable(),
  "cli_provider": z.string().nullable(),
  "identity": agentIdentityResponseSchema,
  "avatar_emoji": z.string().nullable(),
  "discord_channel_id": z.string().nullable(),
  "discord_channel_alt": z.string().nullable(),
  "discord_channel_cc": z.string().nullable(),
  "discord_channel_cdx": z.string().nullable(),
  "discord_channel_id_codex": z.string().nullable(),
  "status": z.string().nullable(),
  "visual_status": z.string(),
  "visual_status_emoji": z.string(),
  "visual_status_code": z.string(),
  "stats_tasks_done": z.number(),
  "stats_tokens": z.number(),
  "sprite_number": z.number().nullable(),
  "created_at": z.string().nullable(),
  "alias": z.null(),
  "role_id": z.string().nullable(),
  "personality": z.null(),
  "current_task_id": z.string().nullable(),
  "current_thread_channel_id": z.string().nullable(),
});
export type AgentListItem = z.infer<typeof agentListItemSchema>;

export const agentListResponseSchema = z.looseObject({
  "agents": z.array(agentListItemSchema),
});
export type AgentListResponse = z.infer<typeof agentListResponseSchema>;

export const sessionOwnerResponseSchema = z.looseObject({
  "instance_id": z.string().nullable(),
  "scope": z.string(),
  "is_local": z.boolean(),
  "node_status": z.string().nullable(),
  "api_base_url": z.string().nullable(),
  "routable": z.boolean(),
  "reason": z.string().nullable(),
});
export type SessionOwnerResponse = z.infer<typeof sessionOwnerResponseSchema>;

export const sessionRestartGateSchema = z.looseObject({
  "channel_id": z.string().nullable(),
  "restart_gate_local_tmux": z.boolean(),
});
export type SessionRestartGate = z.infer<typeof sessionRestartGateSchema>;

export const sessionListItemSchema = z.looseObject({
  "id": z.number(),
  "session_key": z.string().nullable(),
  "instance_id": z.string().nullable(),
  "agent_id": z.string().nullable(),
  "provider": z.string().nullable(),
  "status": z.string().nullable(),
  "active_dispatch_id": z.string().nullable(),
  "model": z.string().nullable(),
  "tokens": z.number(),
  "cwd": z.string().nullable(),
  "last_heartbeat": z.string().nullable(),
  "owner": sessionOwnerResponseSchema,
  ...sessionRestartGateSchema.partial().shape,
});
export type SessionListItem = z.infer<typeof sessionListItemSchema>;

export const sessionListResponseSchema = z.looseObject({
  "sessions": z.array(sessionListItemSchema),
});
export type SessionListResponse = z.infer<typeof sessionListResponseSchema>;

export const dashboardRecoveryIdentifiersSchema = z.looseObject({
  "active_dispatch_id": z.string().nullable(),
  "session_key": z.string().nullable(),
  "thread_channel_id": z.string().nullable(),
  "tmux_session": z.string().nullable(),
});
export type DashboardRecoveryIdentifiers = z.infer<typeof dashboardRecoveryIdentifiersSchema>;

export const dashboardDispatchedSessionSchema = z.looseObject({
  "active_dispatch_id": z.string().nullable(),
  "agent_id": z.string().nullable(),
  "avatar_emoji": z.string(),
  "connected_at": z.number().nullable(),
  "cwd": z.string().nullable(),
  "delivery_state": z.string(),
  "dispatch_created_at": z.string().nullable(),
  "dispatch_row_status": z.string().nullable(),
  "dispatch_sent_at": z.string().nullable(),
  "dispatch_thread_id": z.string().nullable(),
  "dispatch_type": z.string().nullable(),
  "id": z.string(),
  "instance_id": z.string().nullable(),
  "last_heartbeat": z.string().nullable(),
  "last_seen_at": z.string().nullable(),
  "linked_agent_id": z.string().nullable(),
  "model": z.string().nullable(),
  "name": z.string().nullable(),
  "owner": sessionOwnerResponseSchema.optional(),
  "provider": z.string().nullable(),
  "recovery_identifiers": dashboardRecoveryIdentifiersSchema,
  "resolved_thread_channel_id": z.string().nullable(),
  "session_info": z.string().nullable(),
  "session_info_raw": z.string().nullable(),
  "session_key": z.string().nullable(),
  "sprite_number": z.number().nullable(),
  "status": z.string(),
  "thread_channel_id": z.string().nullable(),
  "tmux_session": z.string().nullable(),
  "tokens": z.number(),
});
export type DashboardDispatchedSession = z.infer<typeof dashboardDispatchedSessionSchema>;

export const dispatchedSessionListResponseSchema = z.looseObject({
  "sessions": z.array(dashboardDispatchedSessionSchema),
});
export type DispatchedSessionListResponse = z.infer<typeof dispatchedSessionListResponseSchema>;

export const campaignStatusSchema = z.enum(["planned", "active", "paused", "completed", "cancelled"]);
export type CampaignStatus = z.infer<typeof campaignStatusSchema>;

export const nodeStatusSchema = z.enum(["pending", "running", "blocked", "completed", "failed", "skipped"]);
export type NodeStatus = z.infer<typeof nodeStatusSchema>;

export const nodePhaseSchema = z.enum(["design", "implement", "review", "repair", "landing_prep", "ci", "deploy_check"]);
export type NodePhase = z.infer<typeof nodePhaseSchema>;

export const evidenceRecordSchema = z.looseObject({
  "summary": z.string(),
  "command": z.string().nullable(),
  "result": z.string().nullable(),
  "head_sha": z.string().nullable(),
  "recorded_at": z.string().nullable(),
  "references": z.array(z.string()),
});
export type EvidenceRecord = z.infer<typeof evidenceRecordSchema>;

export const waitKindSchema = z.enum(["node", "issue", "deploy", "decision", "time", "human"]);
export type WaitKind = z.infer<typeof waitKindSchema>;

export const nodeWaitSchema = z.looseObject({
  "kind": waitKindSchema,
  "ref": z.string(),
});
export type NodeWait = z.infer<typeof nodeWaitSchema>;

export const checkKindSchema = z.enum(["ci", "log", "api", "e2e", "human"]);
export type CheckKind = z.infer<typeof checkKindSchema>;

export const deployCheckSchema = z.looseObject({
  "kind": checkKindSchema,
  "cmd": z.string(),
  "due_h": z.number(),
  "probe": z.string().optional(),
});
export type DeployCheck = z.infer<typeof deployCheckSchema>;

export const slotSchema = z.enum(["0", "0'", "1", "2"]);
export type Slot = z.infer<typeof slotSchema>;

export const nodeInputSchema = z.looseObject({
  "id": z.string(),
  "title": z.string(),
  "status": nodeStatusSchema,
  "stage": z.string(),
  "phase": nodePhaseSchema.nullable(),
  "group": z.string().nullable(),
  "round": z.number(),
  "assignee": z.string().nullable(),
  "session_id": z.string().nullable(),
  "provider": z.string().nullable(),
  "dependencies": z.array(z.string()),
  "issue_url": z.string().nullable(),
  "pr_url": z.string().nullable(),
  "head_sha": z.string().nullable(),
  "evidence": z.array(z.string()),
  "next_action": z.string().nullable(),
  "blocker": z.string().nullable(),
  "summary": z.string().nullable(),
  "benefit": z.string().nullable(),
  "post_merge_hold": z.string().nullable(),
  "details": z.string(),
  "acceptance": z.array(z.string()),
  "findings": z.array(z.string()),
  "evidence_records": z.array(evidenceRecordSchema),
  "wait": nodeWaitSchema.nullable(),
  "due_at": z.string().nullable(),
  "checks": z.array(deployCheckSchema),
  "deploy_target": z.string().optional(),
  "priority": slotSchema.nullable().optional(),
  "roi": z.number().nullable().optional(),
});
export type NodeInput = z.infer<typeof nodeInputSchema>;

export const autoClosedFromSchema = z.looseObject({
  "status": nodeStatusSchema,
  "stage": z.string(),
  "updated_at": z.string(),
  "to_status": nodeStatusSchema,
  "to_stage": z.string(),
  "issue_url": z.string(),
  "issue_closed_at": z.string().nullable(),
  "synced_at": z.string(),
  "manually_changed": z.boolean(),
  "wait": nodeWaitSchema.nullable(),
  "due_at": z.string().nullable(),
});
export type AutoClosedFrom = z.infer<typeof autoClosedFromSchema>;

export const driftReasonSchema = z.enum(["open_issue", "changed_after_auto_close"]);
export type DriftReason = z.infer<typeof driftReasonSchema>;

export const issueDriftSchema = z.looseObject({
  "issue_url": z.string(),
  "reason": driftReasonSchema,
  "observed_at": z.string(),
});
export type IssueDrift = z.infer<typeof issueDriftSchema>;

export const stageSchema = z.enum(["armed", "observed", "passed", "repair", "expired"]);
export type Stage = z.infer<typeof stageSchema>;

export const probeSchema = z.enum(["main_ci", "health_detail", "fail_closed_warn_rate", "relay_round_trip", "human"]);
export type Probe = z.infer<typeof probeSchema>;

export const verdictSchema = z.enum(["passed", "failed"]);
export type Verdict = z.infer<typeof verdictSchema>;

export const checkReceiptSchema = z.looseObject({
  "verdict": verdictSchema,
  "evidence_ref": z.string(),
});
export type CheckReceipt = z.infer<typeof checkReceiptSchema>;

export const checkSchema = z.looseObject({
  "probe": probeSchema,
  "due_h": z.number(),
  "deadline": z.string().nullable(),
  "receipt": checkReceiptSchema.nullable(),
});
export type Check = z.infer<typeof checkSchema>;

export const hostRolloutSchema = z.looseObject({
  "previous_boot": z.string(),
  "boot": z.string(),
  "binary_digest": z.string(),
  "checks": z.partialRecord(probeSchema, checkReceiptSchema),
});
export type HostRollout = z.infer<typeof hostRolloutSchema>;

export const rolloutSchema = z.looseObject({
  "rollout_id": z.string(),
  "release_sha": z.string(),
  "deploy_target": z.string(),
  "started_at": z.string(),
  "hosts": z.record(z.string(), hostRolloutSchema),
});
export type Rollout = z.infer<typeof rolloutSchema>;

export const hostEvidenceSchema = z.looseObject({
  "boot": z.string(),
  "boot_started_at_ms": z.number(),
  "binary_digest": z.string(),
});
export type HostEvidence = z.infer<typeof hostEvidenceSchema>;

export const observationSchema = z.looseObject({
  "rollout": rolloutSchema,
  "verified_at": z.string(),
  "hosts": z.record(z.string(), hostEvidenceSchema),
});
export type Observation = z.infer<typeof observationSchema>;

export const claimSchema = z.looseObject({
  "id": z.string(),
  "expires_at": z.string(),
});
export type Claim = z.infer<typeof claimSchema>;

export const verificationSchema = z.looseObject({
  "attempt_id": z.string(),
  "stage": stageSchema,
  "merge_sha": z.string(),
  "deploy_target": z.string(),
  "targets": z.array(z.string()),
  "armed_at": z.string(),
  "deployment_deadline": z.string(),
  "checks": z.array(checkSchema),
  "observation": observationSchema.nullable(),
  "claim": claimSchema.nullable(),
  "last_claimed_at": z.string().nullable(),
});
export type Verification = z.infer<typeof verificationSchema>;

export const nodeSchema = z.looseObject({
  ...nodeInputSchema.shape,
  "updated_at": z.string(),
  "phase_entered_at": z.string().nullable(),
  "attempts": z.number().nullable(),
  "auto_closed_from": autoClosedFromSchema.optional(),
  "issue_drift": issueDriftSchema.optional(),
  "deploy_verification": verificationSchema.optional(),
});
export type Node = z.infer<typeof nodeSchema>;

export const campaignSchema = z.looseObject({
  "id": z.string(),
  "title": z.string(),
  "description": z.string(),
  "status": campaignStatusSchema,
  "round": z.number(),
  "revision": z.number(),
  "auto_queue": z.boolean(),
  "nodes": z.array(nodeSchema),
  "created_at": z.string(),
  "updated_at": z.string(),
});
export type Campaign = z.infer<typeof campaignSchema>;

export const nodeLiveStatusSchema = z.looseObject({
  "card_id": z.string(),
  "card_status": z.string(),
  "dispatch_id": z.string().nullable(),
  "dispatch_type": z.string().nullable(),
  "dispatch_status": z.string().nullable(),
  "session_status": z.string().nullable(),
  "session_seen_at": z.string().nullable(),
  "running": z.boolean(),
  "working_dispatch_id": z.string().nullable(),
  "working_dispatch_type": z.string().nullable(),
  "working_session_id": z.string().nullable(),
  "working_session_status": z.string().nullable(),
  "working_session_seen_at": z.string().nullable(),
  "queue_status": z.string().nullable(),
});
export type NodeLiveStatus = z.infer<typeof nodeLiveStatusSchema>;

export const driftEntrySchema = z.looseObject({
  "node_id": z.string(),
  "issue_url": z.string(),
  "node_status": nodeStatusSchema,
  "reason": driftReasonSchema,
  "observed_at": z.string(),
});
export type DriftEntry = z.infer<typeof driftEntrySchema>;

export const staleReasonSchema = z.enum(["wait_satisfied", "overdue", "blocked_without_wait"]);
export type StaleReason = z.infer<typeof staleReasonSchema>;

export const staleNodeSchema = z.looseObject({
  "node_id": z.string(),
  "issue_url": z.string().nullable(),
  "status": nodeStatusSchema,
  "phase": nodePhaseSchema.nullable(),
  "due_at": z.string().nullable(),
  "wait": nodeWaitSchema.nullable(),
  "reasons": z.array(staleReasonSchema),
});
export type StaleNode = z.infer<typeof staleNodeSchema>;

export const openIssueWithoutNodeSchema = z.looseObject({
  "repo": z.string(),
  "number": z.number(),
  "url": z.string(),
  "title": z.string(),
  "observed_at": z.string(),
  "finished_nodes": z.array(z.string()),
});
export type OpenIssueWithoutNode = z.infer<typeof openIssueWithoutNodeSchema>;

export const campaignStaleResponseSchema = z.looseObject({
  "nodes": z.record(z.string(), z.array(staleNodeSchema)),
  "open_issues_without_node": z.array(openIssueWithoutNodeSchema),
  "open_issues_refreshed_at": z.record(z.string(), z.string()),
});
export type CampaignStaleResponse = z.infer<typeof campaignStaleResponseSchema>;

export const campaignListResponseSchema = z.looseObject({
  "campaigns": z.array(campaignSchema),
  "live": z.record(z.string(), z.record(z.string(), nodeLiveStatusSchema)),
  "issue_drift": z.record(z.string(), z.array(driftEntrySchema)),
  "stale": campaignStaleResponseSchema,
  "limit": z.number(),
  "offset": z.number(),
});
export type CampaignListResponse = z.infer<typeof campaignListResponseSchema>;

export const campaignDigestListResponseSchema = z.looseObject({
  "campaigns": z.array(z.json()),
  "limit": z.number(),
  "offset": z.number(),
});
export type CampaignDigestListResponse = z.infer<typeof campaignDigestListResponseSchema>;

export const rankSchema = z.looseObject({
  "priority": slotSchema.nullable(),
  "roi": z.number().nullable(),
  "newly_unblocked": z.number(),
});
export type Rank = z.infer<typeof rankSchema>;

export const launchEntrySchema = z.looseObject({
  "node_id": z.string(),
  ...rankSchema.shape,
});
export type LaunchEntry = z.infer<typeof launchEntrySchema>;

export const stallEntrySchema = z.looseObject({
  ...staleNodeSchema.shape,
  ...rankSchema.shape,
});
export type StallEntry = z.infer<typeof stallEntrySchema>;

export const campaignDetailResponseSchema = z.looseObject({
  "campaign": campaignSchema,
  "live": z.record(z.string(), nodeLiveStatusSchema),
  "issue_drift": z.array(driftEntrySchema),
  "stale": z.array(staleNodeSchema),
  "launch_order": z.array(launchEntrySchema),
  "priority_stall": z.array(stallEntrySchema),
});
export type CampaignDetailResponse = z.infer<typeof campaignDetailResponseSchema>;

export const healthStatusSchema = z.enum(["healthy", "degraded", "unhealthy"]);
export type HealthStatus = z.infer<typeof healthStatusSchema>;

export const campaignSummaryNodeSchema = nodeSchema.partial({ "details": true, "evidence": true, "evidence_records": true, "findings": true });
export const campaignSummarySchema = campaignSchema.extend({
  nodes: z.array(campaignSummaryNodeSchema),
  nodes_partial: z.literal(true),
});
export const campaignSummaryListResponseSchema = campaignListResponseSchema.extend({
  campaigns: z.array(campaignSummarySchema),
});

export const dashboardHealthProviderSchema = z.looseObject({
  "name": z.string(),
  "connected": z.boolean(),
  "active_turns": z.number(),
  "queue_depth": z.number(),
  "sessions": z.number(),
  "restart_pending": z.boolean(),
  "last_turn_at": z.string().nullable(),
});
export const dashboardHealthDetailSchema = z.looseObject({
  "status": healthStatusSchema,
  "version": z.string(),
  "deferred_hooks": z.number(),
  "queue_depth": z.number(),
  "watcher_count": z.number(),
  "recovery_duration": z.number(),
  "degraded_reasons": z.array(z.string()),
  "uptime_secs": z.number().optional(),
  "global_active": z.number().optional(),
  "global_finalizing": z.number().optional(),
  "db": z.boolean(),
  "dashboard": z.boolean(),
  "startup_degraded_reasons": z.array(z.json()),
  "providers": z.array(dashboardHealthProviderSchema).optional(),
});
