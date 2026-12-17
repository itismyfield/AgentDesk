import type { Campaign, CampaignNode, CampaignNodeLive, CampaignNodeStatus } from "../../api/campaigns";
import type { Agent } from "../../types";
import type { DotTone, TrackSegment } from "../common/KitPrimitives";
import { campaignProgress, campaignTaskNumber, campaignTaskTitle, ledgerPhase, liveIsWorking, repairLabel, safeCampaignLink } from "./campaignModel";
import { LABELS, type Tr } from "./campaignPresentation";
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
export interface SplitPart { key: string; label: Label; count: number; tone: TrackSegment | "skip" }

export interface CampaignEntry {
  key: string; id: string; title: string; description: string;
  bucket: CampaignBucket; status: string; statusLabel: string; done: number; total: number; attention: string | null;
  split: SplitPart[];
}
export const entryKey = (id: string) => `legacy:${id}`;

// A ledger's bar: finished work first, then what is moving, what needs someone and what waits.
const LEDGER_SPLIT: [CampaignNodeStatus, SplitPart["tone"]][] = [["completed", "done"], ["running", "now"], ["blocked", "wait"], ["failed", "fail"], ["pending", "todo"], ["skipped", "skip"]];

/** Counts with the campaign's live map, the same tasks its overview shows. */
export function legacyEntry(campaign: Campaign, live: Record<string, CampaignNodeLive> | undefined, tr: Tr): CampaignEntry {
  const { total } = campaignProgress(campaign.nodes);
  const tasks = campaign.nodes.map((node) => legacyTask(node, live?.[node.id]));
  const counts = taskCounts(tasks);
  return {
    key: entryKey(campaign.id), id: campaign.id, title: campaign.title, description: campaign.description,
    bucket: LEDGER_BUCKETS[campaign.status], status: campaign.status, statusLabel: tr(...LEDGER_STATUS_LABELS[campaign.status]),
    done: counts.done, total, attention: attentionText(counts.blocked, counts.failed, tr),
    split: LEDGER_SPLIT.map(([status, tone]) => ({ key: status, label: LABELS[status], count: tasks.filter((task) => task.status === status).length, tone })).filter((part) => part.count > 0),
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

export interface GroupProgressSummary {
  id: string;
  key: string;
  name: string;
  total: number;
  done: number;
  running: number;
  attention: number;
}

/** Summarizes task progress per group when at least one task carries an explicit group name. */
export function groupOverviewProgress(tasks: ReadonlyArray<OverviewTask>, ungroupedLabel: string): GroupProgressSummary[] {
  if (!tasks.some((task) => Boolean(task.group?.trim()))) return [];
  const buckets = new Map<string, OverviewTask[]>();
  for (const task of tasks) {
    const key = task.group?.trim() ?? "";
    const list = buckets.get(key) ?? [];
    list.push(task);
    buckets.set(key, list);
  }
  return Array.from(buckets, ([key, members]) => {
    const done = members.filter((t) => t.status === "completed" || t.status === "skipped").length;
    const running = members.filter((t) => t.status === "running").length;
    const attention = members.filter((t) => t.attention || Boolean(t.gate)).length;
    return {
      id: key || "__ungrouped__",
      key,
      name: key || ungroupedLabel,
      total: members.length,
      done,
      running,
      attention,
    };
  }).sort((a, b) => {
    const rank = (g: GroupProgressSummary) =>
      g.attention > 0 ? 0 : g.running > 0 ? 1 : g.done < g.total ? 2 : 3;
    const diff = rank(a) - rank(b);
    if (diff !== 0) return diff;
    if (a.key === "") return 1;
    if (b.key === "") return -1;
    return a.name.localeCompare(b.name);
  });
}

/** Computes node counts with live card state and real blockers so relations views match the campaign header. */
export function effectiveRelationCounts(nodes: ReadonlyArray<CampaignNode>, live?: Record<string, CampaignNodeLive>) {
  const tasks = nodes.map((node) => legacyTask(node, live?.[node.id]));
  const counts = taskCounts(tasks);
  const total = nodes.length;
  return {
    total,
    percent: total ? Math.floor((100 * counts.done) / total) : 0,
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

/** "진행 중 · 2개 진행, 1개 막힘": the campaign's status word, then what its tasks are doing now. */
export function statusSentence(statusLabel: string, tasks: OverviewTask[], tr: Tr): string {
  const { running, approvals, blocked, failed } = taskCounts(tasks);
  const parts = [
    running && tr(`${running}개 진행`, `${running} running`), approvals && tr(`${approvals}개 승인 대기`, `${approvals} awaiting approval`),
    blocked && tr(`${blocked}개 막힘`, `${blocked} blocked`), failed && tr(`${failed}개 실패`, `${failed} failed`),
  ].filter(Boolean);
  return `${statusLabel} · ${parts.length ? parts.join(", ") : tr("진행 중인 작업 없음", "nothing running")}`;
}

export interface RecentEntry { key: string; at: string; text: string; status: CampaignNodeStatus | null }
const time = (value: string) => Date.parse(value) || 0;

/** The ledger keeps no event log in the campaign read; each task's last write stands for its latest change. */
export function recentTaskChanges(tasks: OverviewTask[], tr: Tr, limit = 5): RecentEntry[] {
  return tasks.filter((task) => task.updatedAt).sort((a, b) => time(b.updatedAt!) - time(a.updatedAt!)).slice(0, limit)
    .map((task) => ({ key: task.id, at: task.updatedAt!, text: [task.title, task.ledger && tr(...task.ledger.caption), task.stage].filter(Boolean).join(" · "), status: task.status }));
}
