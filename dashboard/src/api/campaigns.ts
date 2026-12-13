import { z } from "zod";
import { ApiRequestError, request } from "./httpClient";

const campaignStatusSchema = z.enum(["planned", "active", "paused", "completed", "cancelled"]);
const campaignNodeStatusSchema = z.enum(["pending", "running", "blocked", "completed", "failed", "skipped"]);
const idSchema = z
  .string()
  .min(1)
  .max(128)
  .regex(/^[A-Za-z0-9_.-]+$/);
const roundSchema = z.number().int().positive().max(4_294_967_295);
const prioritySlotSchema = z.enum(["0", "0'", "1", "2"]);
const roiSchema = z.number().int().min(0).max(100);
const timestampSchema = z.iso.datetime({ offset: true });
const nullableText = z.string().nullable().default(null);
const textList = z.array(z.string()).default([]);

// Preserve additive server fields because edits replace the complete aggregate.
export const campaignEvidenceSchema = z.looseObject({
  summary: z.string(),
  command: nullableText,
  result: nullableText,
  head_sha: nullableText,
  recorded_at: timestampSchema.nullable().default(null),
  references: textList,
});

export const campaignNodeSchema = z.looseObject({
  id: idSchema,
  title: z
    .string()
    .min(1)
    .max(512)
    .refine((value) => value.trim().length > 0),
  status: campaignNodeStatusSchema,
  stage: z
    .string()
    .max(128)
    .refine((value) => value === "" || value.trim().length > 0)
    .nullable()
    .default("")
    .transform((value) => value ?? ""),
  group: nullableText,
  round: roundSchema,
  assignee: nullableText,
  session_id: nullableText,
  provider: nullableText,
  dependencies: z.array(idSchema).default([]),
  issue_url: nullableText,
  pr_url: nullableText,
  head_sha: nullableText,
  evidence: textList,
  next_action: nullableText,
  blocker: nullableText,
  summary: nullableText,
  benefit: nullableText,
  post_merge_hold: nullableText,
  priority: prioritySlotSchema.nullable().optional(),
  roi: roiSchema.nullable().optional(),
  // Server-owned; PUT ignores them and keeps the stored values.
  auto_closed_from: z.looseObject({}).optional(),
  issue_drift: z.looseObject({ reason: z.string() }).optional(),
  updated_at: timestampSchema,
  details: z.string().default(""),
  acceptance: textList,
  findings: textList,
  evidence_records: z.array(campaignEvidenceSchema).default([]),
});

export const campaignSchema = z.looseObject({
  id: idSchema,
  title: z
    .string()
    .min(1)
    .max(512)
    .refine((value) => value.trim().length > 0),
  description: z.string().default(""),
  status: campaignStatusSchema,
  round: roundSchema,
  revision: z.number().int().positive(),
  auto_queue: z.boolean().default(false),
  nodes: z.array(campaignNodeSchema).max(1000).default([]),
  /** Set by the list's summary view: node details, evidence, evidence_records and findings were left out. */
  nodes_partial: z.boolean().optional(),
  created_at: timestampSchema,
  updated_at: timestampSchema,
});

// Read from the node's issue card on every request; never sent back on save.
export const campaignNodeLiveSchema = z.looseObject({
  card_id: z.string(),
  card_status: z.string(),
  dispatch_id: z.string().nullable().optional(),
  dispatch_type: nullableText,
  dispatch_status: nullableText,
  session_status: nullableText,
  session_seen_at: nullableText,
  working_dispatch_id: z.string().nullable().optional(),
  working_dispatch_type: z.string().nullable().optional(),
  working_session_id: z.string().nullable().optional(),
  working_session_status: z.string().nullable().optional(),
  working_session_seen_at: z.string().nullable().optional(),
  running: z.boolean().default(false),
  queue_status: nullableText,
});
const nodeLiveMapSchema = z.record(z.string(), campaignNodeLiveSchema);

const campaignListResponseSchema = z.looseObject({
  campaigns: z.array(campaignSchema),
  live: z.record(z.string(), nodeLiveMapSchema).default({}),
  limit: z.number().int().positive().max(500),
  offset: z.number().int().nonnegative(),
});
const campaignHandoffSchema = z.looseObject({
  queued: z.array(z.looseObject({ node_id: z.string(), card_id: z.string(), run_id: z.string() })).default([]),
  waiting: z.array(z.looseObject({ node_id: z.string(), reason: z.string(), detail: z.string().nullable().optional() })).default([]),
});
const launchOrderEntrySchema = z.looseObject({
  node_id: idSchema,
  priority: prioritySlotSchema.nullable(),
  roi: roiSchema.nullable(),
  newly_unblocked: z.number().int().nonnegative(),
});
const priorityStallEntrySchema = launchOrderEntrySchema.extend({
  priority: prioritySlotSchema,
  issue_url: nullableText,
  status: campaignNodeStatusSchema,
  phase: nullableText,
  due_at: timestampSchema.nullable(),
  wait: z.looseObject({
    kind: z.enum(["node", "issue", "deploy", "decision", "time", "human"]),
    ref: z.string(),
  }).nullable(),
  reasons: z.array(z.enum(["wait_satisfied", "overdue", "blocked_without_wait"])).min(1),
});
const campaignGetResponseSchema = z.looseObject({
  campaign: campaignSchema,
  live: nodeLiveMapSchema.default({}),
  launch_order: z.array(launchOrderEntrySchema).default([]),
  priority_stall: z.array(priorityStallEntrySchema).default([]),
});
const campaignSaveResponseSchema = z.looseObject({
  campaign: campaignSchema,
  handoff: campaignHandoffSchema.optional(),
  handoff_error: z.string().optional(),
});
const campaignDeleteResponseSchema = z.looseObject({
  deleted: z.string(),
  deleted_revisions: z.number().int().nonnegative(),
});

export type CampaignStatus = z.infer<typeof campaignStatusSchema>;
export type CampaignNodeStatus = z.infer<typeof campaignNodeStatusSchema>;
export type CampaignNode = z.infer<typeof campaignNodeSchema>;
export type Campaign = z.infer<typeof campaignSchema>;
export type CampaignNodeLive = z.infer<typeof campaignNodeLiveSchema>;
export type CampaignLaunchEntry = z.infer<typeof launchOrderEntrySchema>;
export type CampaignPriorityStall = z.infer<typeof priorityStallEntrySchema>;

export interface HomeCampaignNodeSummary {
  id: string;
  title: string;
  status: CampaignNodeStatus;
  stage: string;
  next_action: string | null;
  blocker: string | null;
  assignee: string | null;
  issue_url: string | null;
  updated_at: string;
}

export interface HomeLegacyCampaignSummary {
  id: string;
  title: string;
  status: CampaignStatus;
  auto_queue: boolean;
  nodes: HomeCampaignNodeSummary[];
  updated_at: string;
}

const homeCampaignNodeSummarySchema = z.looseObject({
  id: z.string().min(1),
  title: z.string().min(1),
  status: campaignNodeStatusSchema,
  stage: z.string().nullable().default("").transform((v) => v ?? ""),
  next_action: nullableText,
  blocker: nullableText,
  assignee: nullableText,
  issue_url: nullableText,
  updated_at: z.string(),
});

const homeCampaignSummarySchema = z.looseObject({
  id: z.string().min(1),
  title: z.string().min(1),
  status: campaignStatusSchema,
  auto_queue: z.boolean().default(false),
  nodes: z.array(homeCampaignNodeSummarySchema).default([]),
  updated_at: z.string(),
});

const homeCampaignListResponseSchema = z.looseObject({
  campaigns: z.array(homeCampaignSummarySchema),
});
const parsedListPages = new WeakSet<object>();
const campaignListParser = {
  parse(value: unknown) {
    const parsed = campaignListResponseSchema.parse(value);
    parsedListPages.add(parsed);
    return parsed;
  },
};
export type CampaignHandoff = z.infer<typeof campaignHandoffSchema>;
/** Campaign id, then node id. */
export type CampaignLive = Record<string, Record<string, CampaignNodeLive>>;

let readsStarted = 0;
/** Number of campaign reads started so far; a read numbered above it starts later. */
export function campaignReadMark(): number {
  return readsStarted;
}

// Reads never join a GET already in flight, so a read's number says when its data was fetched.
export async function getCampaigns(options: { view: "home" }): Promise<{
  campaigns: HomeLegacyCampaignSummary[];
  live: CampaignLive;
  read: number;
}>;
export async function getCampaigns(options?: { view?: "summary" }): Promise<{
  campaigns: Campaign[];
  live: CampaignLive;
  read: number;
}>;
export async function getCampaigns(options?: { view?: "summary" | "home" }): Promise<{
  campaigns: Campaign[] | HomeLegacyCampaignSummary[];
  live: CampaignLive;
  read: number;
}> {
  const read = ++readsStarted;
  if (options?.view === "home") {
    const campaigns = new Map<string, HomeLegacyCampaignSummary>();
    const limit = 100;
    for (let offset = 0; ; offset += limit) {
      const result = await request(
        `/api/campaigns?limit=${limit}&offset=${offset}&view=summary`,
        { suppressErrorToast: true },
        homeCampaignListResponseSchema,
      );
      for (const campaign of result.campaigns) campaigns.set(campaign.id, campaign);
      if (result.campaigns.length < limit) return { campaigns: Array.from(campaigns.values()), live: {}, read };
    }
  }
  const campaigns = new Map<string, Campaign>();
  const live: CampaignLive = {};
  const limit = 100;
  for (let offset = 0; ; offset += limit) {
    const raw = await request(`/api/campaigns?limit=${limit}&offset=${offset}&view=summary`, { suppressErrorToast: true, shareInflight: false }, campaignListParser);
    // Re-parse when a 304 ETag hit returned a payload cached by the lightweight home parser.
    const result = parsedListPages.has(raw) ? raw : campaignListParser.parse(raw);
    for (const campaign of result.campaigns) campaigns.set(campaign.id, campaign);
    Object.assign(live, result.live);
    if (result.campaigns.length < limit) return { campaigns: Array.from(campaigns.values()), live, read };
  }
}

export async function getCampaign(id: string): Promise<Campaign> {
  return (await getCampaignDetail(id)).campaign;
}

/** One campaign with its nodes' live card state; numbered like list reads (see campaignReadMark). */
export async function getCampaignDetail(id: string): Promise<{
  campaign: Campaign;
  live: Record<string, CampaignNodeLive>;
  launch_order?: CampaignLaunchEntry[];
  priority_stall?: CampaignPriorityStall[];
  read: number;
}> {
  const read = ++readsStarted;
  const result = await request(`/api/campaigns/${encodeURIComponent(id)}`, { suppressErrorToast: true, shareInflight: false }, campaignGetResponseSchema);
  return {
    campaign: result.campaign,
    live: result.live,
    launch_order: result.launch_order,
    priority_stall: result.priority_stall,
    read,
  };
}

/** A save that stopped before its PUT went out, so the server is unchanged. */
export class CampaignSaveNotSentError extends Error {
  constructor(cause: unknown) {
    super(`Not saved: could not read the campaign first (${cause instanceof Error ? cause.message : String(cause)})`);
    this.name = "CampaignSaveNotSentError";
  }
}

/** True when the save is known not to have happened: the server refused it, or it was never sent. */
export function isRejectedSave(error: unknown): boolean {
  return error instanceof CampaignSaveNotSentError || (error instanceof ApiRequestError && error.status < 500);
}

// A save replaces every node, so fields a summary copy left out come back from a full read first.
// A newer stored revision still fails the save on expected_revision.
async function withStoredNodeDetails(campaign: Campaign, nodes: CampaignNode[]): Promise<CampaignNode[]> {
  if (!campaign.nodes_partial) return nodes;
  const stored = new Map((await getCampaign(campaign.id)).nodes.map((node) => [node.id, node]));
  return nodes.map((node) => {
    const full = stored.get(node.id);
    return full ? { ...node, details: full.details, evidence: full.evidence, evidence_records: full.evidence_records, findings: full.findings } : node;
  });
}

// Omitting auto_queue keeps the stored value, so node edits never switch it.
async function saveCampaign(campaign: Campaign, patch: Partial<Pick<Campaign, "nodes" | "auto_queue">>, timeoutMs?: number) {
  const nodes = await withStoredNodeDetails(campaign, patch.nodes ?? campaign.nodes).catch((cause: unknown) => {
    throw new CampaignSaveNotSentError(cause);
  });
  return request(
    `/api/campaigns/${encodeURIComponent(campaign.id)}`,
    {
      method: "PUT",
      suppressErrorToast: true,
      timeoutMs,
      body: JSON.stringify({
        expected_revision: campaign.revision,
        title: campaign.title,
        description: campaign.description,
        status: campaign.status,
        round: campaign.round,
        ...patch,
        nodes,
      }),
    },
    campaignSaveResponseSchema,
  );
}

/** Replaces the node list in one write; `campaign` is the full copy whose revision the save expects. */
export async function saveCampaignNodes(campaign: Campaign, nodes: CampaignNode[]): Promise<Campaign> {
  return (await saveCampaign(campaign, { nodes })).campaign;
}

export async function updateCampaignNode(campaign: Campaign, updated: CampaignNode): Promise<Campaign> {
  const result = await saveCampaign(campaign, { nodes: campaign.nodes.map((node) => (node.id === updated.id ? updated : node)) });
  return result.campaign;
}

export async function addCampaignNode(campaign: Campaign, added: CampaignNode): Promise<Campaign> {
  const result = await saveCampaign(campaign, { nodes: [...campaign.nodes, added] });
  return result.campaign;
}

/** Turning it on also queues the tasks that are ready now, so the save waits longer than the default. */
export async function setCampaignAutoQueue(campaign: Campaign, enabled: boolean) {
  const result = await saveCampaign(campaign, { auto_queue: enabled }, 60_000);
  return { campaign: result.campaign, handoff: result.handoff ?? null, handoffError: result.handoff_error ?? null };
}

/** Deletes a non-active ledger campaign (`active` returns 409; linked Kanban cards stay untouched). */
export async function deleteCampaign(id: string): Promise<{ deleted: string; deleted_revisions: number }> {
  return request(
    `/api/campaigns/${encodeURIComponent(id)}`,
    { method: "DELETE", suppressErrorToast: true },
    campaignDeleteResponseSchema,
  );
}
