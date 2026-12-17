import { z } from "zod";

export const campaignStatusSchema = z.enum(["planned", "active", "paused", "completed", "cancelled"]);

export const nodeStatusSchema = z.enum(["pending", "running", "blocked", "completed", "failed", "skipped"]);

export const nodePhaseSchema = z.enum(["design", "implement", "review", "repair", "landing_prep", "ci", "deploy_check"]);

export const evidenceRecordSchema = z.looseObject({
  "summary": z.string(),
  "command": z.string().nullable(),
  "result": z.string().nullable(),
  "head_sha": z.string().nullable(),
  "recorded_at": z.string().nullable(),
  "references": z.array(z.string()),
});

export const waitKindSchema = z.enum(["node", "issue", "deploy", "decision", "time", "human"]);

export const nodeWaitSchema = z.looseObject({
  "kind": waitKindSchema,
  "ref": z.string(),
});

export const checkKindSchema = z.enum(["ci", "log", "api", "e2e", "human"]);

export const deployCheckSchema = z.looseObject({
  "kind": checkKindSchema,
  "cmd": z.string(),
  "due_h": z.number(),
  "probe": z.string().optional(),
});

export const slotSchema = z.enum(["0", "0'", "1", "2"]);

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

export const driftReasonSchema = z.enum(["open_issue", "changed_after_auto_close"]);

export const issueDriftSchema = z.looseObject({
  "issue_url": z.string(),
  "reason": driftReasonSchema,
  "observed_at": z.string(),
});

export const stageSchema = z.enum(["armed", "observed", "passed", "repair", "expired"]);

export const probeSchema = z.enum(["main_ci", "health_detail", "fail_closed_warn_rate", "relay_round_trip", "human"]);

export const verdictSchema = z.enum(["passed", "failed"]);

export const checkReceiptSchema = z.looseObject({
  "verdict": verdictSchema,
  "evidence_ref": z.string(),
});

export const checkSchema = z.looseObject({
  "probe": probeSchema,
  "due_h": z.number(),
  "deadline": z.string().nullable(),
  "receipt": checkReceiptSchema.nullable(),
});

export const hostRolloutSchema = z.looseObject({
  "previous_boot": z.string(),
  "boot": z.string(),
  "binary_digest": z.string(),
  "checks": z.partialRecord(probeSchema, checkReceiptSchema),
});

export const rolloutSchema = z.looseObject({
  "rollout_id": z.string(),
  "release_sha": z.string(),
  "deploy_target": z.string(),
  "started_at": z.string(),
  "hosts": z.record(z.string(), hostRolloutSchema),
});

export const hostEvidenceSchema = z.looseObject({
  "boot": z.string(),
  "boot_started_at_ms": z.number(),
  "binary_digest": z.string(),
});

export const observationSchema = z.looseObject({
  "rollout": rolloutSchema,
  "verified_at": z.string(),
  "hosts": z.record(z.string(), hostEvidenceSchema),
});

export const claimSchema = z.looseObject({
  "id": z.string(),
  "expires_at": z.string(),
});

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

export const nodeSchema = z.looseObject({
  ...nodeInputSchema.shape,
  "updated_at": z.string(),
  "phase_entered_at": z.string().nullable(),
  "attempts": z.number().nullable(),
  "auto_closed_from": autoClosedFromSchema.optional(),
  "issue_drift": issueDriftSchema.optional(),
  "deploy_verification": verificationSchema.optional(),
});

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

export const driftEntrySchema = z.looseObject({
  "node_id": z.string(),
  "issue_url": z.string(),
  "node_status": nodeStatusSchema,
  "reason": driftReasonSchema,
  "observed_at": z.string(),
});

export const staleReasonSchema = z.enum(["wait_satisfied", "overdue", "blocked_without_wait"]);

export const staleNodeSchema = z.looseObject({
  "node_id": z.string(),
  "issue_url": z.string().nullable(),
  "status": nodeStatusSchema,
  "phase": nodePhaseSchema.nullable(),
  "due_at": z.string().nullable(),
  "wait": nodeWaitSchema.nullable(),
  "reasons": z.array(staleReasonSchema),
});

export const openIssueWithoutNodeSchema = z.looseObject({
  "repo": z.string(),
  "number": z.number(),
  "url": z.string(),
  "title": z.string(),
  "observed_at": z.string(),
  "finished_nodes": z.array(z.string()),
});

export const campaignStaleResponseSchema = z.looseObject({
  "nodes": z.record(z.string(), z.array(staleNodeSchema)),
  "open_issues_without_node": z.array(openIssueWithoutNodeSchema),
  "open_issues_refreshed_at": z.record(z.string(), z.string()),
});

export const campaignListResponseSchema = z.looseObject({
  "campaigns": z.array(campaignSchema),
  "live": z.record(z.string(), z.record(z.string(), nodeLiveStatusSchema)),
  "issue_drift": z.record(z.string(), z.array(driftEntrySchema)),
  "stale": campaignStaleResponseSchema,
  "limit": z.number(),
  "offset": z.number(),
});

export const rankSchema = z.looseObject({
  "priority": slotSchema.nullable(),
  "roi": z.number().nullable(),
  "newly_unblocked": z.number(),
});

export const launchEntrySchema = z.looseObject({
  "node_id": z.string(),
  ...rankSchema.shape,
});

export const stallEntrySchema = z.looseObject({
  ...staleNodeSchema.shape,
  ...rankSchema.shape,
});

export const campaignDetailResponseSchema = z.looseObject({
  "campaign": campaignSchema,
  "live": z.record(z.string(), nodeLiveStatusSchema),
  "issue_drift": z.array(driftEntrySchema),
  "stale": z.array(staleNodeSchema),
  "launch_order": z.array(launchEntrySchema),
  "priority_stall": z.array(stallEntrySchema),
});

export const healthStatusSchema = z.enum(["healthy", "degraded", "unhealthy"]);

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
