import type { Campaign, CampaignNode, CampaignNodeLive, CampaignNodeStatus } from "../../api/campaigns";
import type { Agent } from "../../types";
import type { DotTone, TrackSegment } from "../common/KitPrimitives";
import { campaignProgress, campaignTaskNumber, campaignTaskTitle, ledgerPhase, liveIsWorking, repairLabel, safeCampaignLink } from "./campaignModel";
import { LABELS, type Tr } from "./campaignPresentation";
import { progressOf } from "../projects/progress";
import { nodeMarker, type MarkerTone } from "./StatusMarker";

type Label = [string, string];
type LedgerPhase = ReturnType<typeof ledgerPhase>;
export type CampaignBucket = "running" | "ready" | "done";
export const BUCKET_LABELS: Record<CampaignBucket, Label> = { running: ["진행", "Running"], ready: ["준비", "Ready"], done: ["끝남", "Done"] };

// Ledger statuses by list tab; the chip keeps the ledger's own word ("멈춤" for paused).
const LEDGER_BUCKETS: Record<Campaign["status"], CampaignBucket> = { active: "running", planned: "ready", paused: "ready", completed: "done", cancelled: "done" };
export const LEDGER_STATUS_LABELS: Record<Campaign["status"], Label> = {
  active: ["진행 중", "Running"], planned: ["계획됨", "Planned"], paused: ["멈춤", "Paused"], completed: ["끝남", "Done"], cancelled: ["취소됨", "Cancelled"],
};

export interface CampaignEntry {
  key: string; id: string; title: string; description: string;
  bucket: CampaignBucket; status: string; statusLabel: string; done: number; total: number; skipped: number; attention: string | null;
}
export const entryKey = (id: string) => `legacy:${id}`;

/** Counts with the campaign's live map, the same tasks its overview shows. */
export function legacyEntry(campaign: Campaign, live: Record<string, CampaignNodeLive> | undefined, tr: Tr): CampaignEntry {
  const { total } = campaignProgress(campaign.nodes);
  const tasks = campaign.nodes.map((node) => legacyTask(node, live?.[node.id]));
  const counts = taskCounts(tasks);
  return {
    key: entryKey(campaign.id), id: campaign.id, title: campaign.title, description: campaign.description,
    bucket: LEDGER_BUCKETS[campaign.status], status: campaign.status, statusLabel: tr(...LEDGER_STATUS_LABELS[campaign.status]),
    done: counts.done, total, skipped: counts.skipped, attention: attentionText(counts.blocked, counts.failed, tr),
  };
}

function attentionText(blocked: number, failed: number, tr: Tr): string | null {
  const parts = [failed && tr(`실패 ${failed}`, `${failed} failed`), blocked && tr(`막힘 ${blocked}`, `${blocked} blocked`)].filter(Boolean);
  return parts.length ? parts.join(" · ") : null;
}

const GATES = ["start", "implementation", "review", "landing", "merge", "deploy"] as const;
export const GATE_LABELS: Record<(typeof GATES)[number], Label> = {
  start: ["착수", "Start"], implementation: ["구현", "Implementation"], review: ["리뷰", "Review"], landing: ["착지", "Landing"], merge: ["머지", "Merge"], deploy: ["배포", "Deploy"],
};
export interface PendingGate {
  gate: (typeof GATES)[number];
  openedAt: string | null;
  reviewRounds?: number;
  repairCycles?: number;
  evidenceNote?: string | null;
}

const PLACEHOLDER_BLOCKERS = /^(none|없음|n\/a|-)$/i;
/** A blank or placeholder blocker ("none", "없음", "n/a", "-") means nothing blocks the task. */
export function cleanBlocker(text: string | null | undefined): string | null {
  const value = text?.trim();
  return value && !PLACEHOLDER_BLOCKERS.test(value) ? value : null;
}
// A pending task's blocker is a precondition, not a block; it shows only as the row's reason.
const needsSomeone = (status: CampaignNodeStatus, blocker: string | null) => status === "blocked" || status === "failed" || (status === "running" && !!blocker);

export interface OverviewTask {
  id: string; title: string; number: string | null; status: CampaignNodeStatus; marker: { tone: MarkerTone; ratio: number };
  ledger?: LedgerPhase; stage: string; step: Label | null; summary: string | null; benefit: string | null; blocker: string | null; group: string | null;
  updatedAt: string | null; session: string | null; agent: string | null; prUrl: string | null; attention: boolean; gate: PendingGate | null;
  progress: string | null; sessionNow: SessionNow | null;
}
export type TaskView = OverviewTask & { live?: CampaignNodeLive; hold?: string | null };
/** A session as a card's foot shows it: a dot, the state words and when it was last seen. */
export interface SessionNow { tone: DotTone; text: string; seenAt: string | null }

const LEDGER_HUMAN_APPROVAL_RE = /(?:착지|머지|배포|사용자|결정\s*포럼)\s*승인\s*대기|awaiting\s+(?:landing|human|user)\s+approval/i;

export function currentLedgerStageSegment(text: string | null | undefined): string {
  const parts = (text ?? "").trim().split(/\s*(?:→|->)\s*/).filter(Boolean);
  return parts.at(-1) ?? "";
}

export function isLedgerHumanApprovalPending(
  stage?: string | null,
  nextAction?: string | null,
  blocker?: string | null,
): boolean {
  return [stage, nextAction, blocker].some((field) => LEDGER_HUMAN_APPROVAL_RE.test(currentLedgerStageSegment(field)));
}

/** Live work makes an open node running. */
export function legacyTask(node: CampaignNode, live?: CampaignNodeLive): OverviewTask & { ledger: LedgerPhase } {
  const status = node.status !== "completed" && node.status !== "skipped" && liveIsWorking(live) ? "running" : node.status;
  const stageText = typeof node.stage === "string" ? node.stage : "";
  const blocker = cleanBlocker(node.blocker);
  const ledger = ledgerPhase(node);
  const title = campaignTaskTitle(node);
  const canAwaitApproval = status === "running" || status === "pending";
  const gate: PendingGate | null = canAwaitApproval && isLedgerHumanApprovalPending(stageText, node.next_action)
    ? { gate: "landing", openedAt: node.updated_at ?? null, evidenceNote: (node.evidence ?? []).at(-1) ?? (node.summary?.trim() || null) }
    : null;
  return {
    id: node.id ?? "", title, number: campaignTaskNumber(node), status, marker: nodeMarker(status, ledger.ratio),
    ledger, stage: stageText.trim(), step: ledger.phase == null ? null : ledger.label,
    summary: node.summary?.trim() && node.summary.trim() !== title ? node.summary.trim() : null, benefit: node.benefit?.trim() || null, blocker, group: node.group ?? null,
    updatedAt: node.updated_at ?? null, session: node.session_id ?? null, agent: node.assignee ?? null, prUrl: safeCampaignLink(node.pr_url) ?? null,
    attention: needsSomeone(status, blocker), gate, progress: null, sessionNow: null,
  };
}

export function ledgerRepairs(tasks: readonly OverviewTask[], tr: Tr) {
  const records = tasks.flatMap((task) => task.ledger ? [task.ledger] : []);
  if (!records.length) return null;
  const known = records.flatMap(({ attempts }) => attempts === null ? [] : [attempts]);
  const count = known.length ? known.reduce((sum, value) => sum + value, 0) : null;
  const missing = records.length - known.length;
  const label = tr(...repairLabel(count));
  const text = missing && count !== null ? tr(`${label} · 미기록 ${missing}개`, `${label} · ${missing} unrecorded`) : label;
  return { count, text };
}

export function ledgerStageNames(tasks: readonly OverviewTask[], tr: Tr) {
  return [...new Set(tasks.flatMap((task) => task.ledger ? [tr(...task.ledger.label)] : []))].join(" · ");
}

/** The assignee's agent by id, name or alias; no match means no icon. */
export function findAgent(roster: Agent[] | null, name: string | null): Agent | undefined {
  const key = name?.trim().toLowerCase();
  return key ? roster?.find((agent) => [agent.id, agent.name, agent.alias, agent.name_ko].some((value) => value?.toLowerCase() === key)) : undefined;
}

/** 작업 찾기: every task whose id, number, title, summary, stage, group, assignee or session holds the query. */
export function findTasks<T extends OverviewTask>(tasks: T[], query: string): T[] {
  const key = query.trim().toLocaleLowerCase();
  return key ? tasks.filter((task) => [task.id, task.number, task.title, task.summary, task.stage, task.group, task.agent, task.session].some((value) => value?.toLocaleLowerCase().includes(key))) : [];
}

export function taskCounts(tasks: OverviewTask[]) {
  const count = (test: (task: OverviewTask) => boolean) => tasks.filter(test).length;
  return {
    running: count((task) => task.status === "running"), approvals: count((task) => !!task.gate), failed: count((task) => task.status === "failed"),
    blocked: count((task) => task.attention && !task.gate && task.status !== "failed"), done: count((task) => task.status === "completed"),
    skipped: count((task) => task.status === "skipped"),
    withPr: count((task) => task.status === "running" && !!task.prUrl),
  };
}

/** Computes node counts with live card state and real blockers so relations views match the campaign header. */
export function effectiveRelationCounts(nodes: ReadonlyArray<CampaignNode>, live?: Record<string, CampaignNodeLive>) {
  const tasks = nodes.map((node) => legacyTask(node, live?.[node.id]));
  const counts = taskCounts(tasks);
  const total = nodes.length;
  return {
    total,
    percent: progressOf({ done: counts.done, total, skipped: counts.skipped }).percent,
    blockedIds: new Set(tasks.filter((task) => task.attention && !task.gate && task.status !== "failed").map((task) => task.id)),
    counts: {
      completed: counts.done,
      running: counts.running,
      blocked: counts.blocked,
      failed: counts.failed,
      pending: tasks.filter((task) => task.status === "pending").length,
      skipped: tasks.filter((task) => task.status === "skipped").length,
    },
  };
}
