import { ExternalLink, GitPullRequest, Layers, LockKeyhole, ShieldCheck } from "lucide-react";
import { useMemo } from "react";
import type { Campaign } from "../../api/campaigns";
import { ApprovalCard, type ApprovalCardLabels, type ApprovalDetail } from "../../kit/pro/approval-card";
import { Button } from "../../kit/free/button-clean";
import { Cap, Chip, Num, StageTrack, Well, type TrackSegment } from "../common/KitPrimitives";
import { safeCampaignLink } from "./campaignModel";
import { GATE_LABELS, currentLedgerStageSegment, taskCounts, type OverviewTask, type PendingGate } from "./campaignOverviewModel";
import { formatCampaignTime, type Tr } from "./campaignPresentation";

export function waitedGateText(since: string | null | undefined, tr: Tr): string | null {
  if (!since || Number.isNaN(Date.parse(since))) return null;
  const minutes = Math.max(0, Math.floor((Date.now() - Date.parse(since)) / 60_000));
  return minutes < 60 ? tr(`${minutes}분째 기다려요`, `Waiting ${minutes} min`) : tr(`${Math.floor(minutes / 60)}시간째 기다려요`, `Waiting ${Math.floor(minutes / 60)} h`);
}

export function CampaignGateApprovalCard({
  taskId, taskTitle, taskNumber, gate, stageText, prUrl, onOpenTask, tr,
}: {
  taskId: string; taskTitle: string; taskNumber?: string | null; gate: PendingGate; stageText?: string | null;
  prUrl?: string | null; onOpenTask?: (id: string) => void; tr: Tr;
}) {
  const gateWord = tr(...GATE_LABELS[gate.gate]);
  const waitLabel = waitedGateText(gate.openedAt, tr);
  const details: ApprovalDetail[] = [];
  if (stageText) details.push({ label: tr("단계", "Stage"), value: stageText });
  if (gate.reviewRounds !== undefined || gate.repairCycles !== undefined) {
    details.push({ label: tr("리뷰 · 수리", "Reviews · repairs"), value: tr(`${gate.reviewRounds ?? 0}회 · ${gate.repairCycles ?? 0}회`, `${gate.reviewRounds ?? 0} · ${gate.repairCycles ?? 0}`) });
  }
  if (gate.evidenceNote) details.push({ label: tr("검증 · CI", "Checks · CI"), value: gate.evidenceNote });
  if (prUrl && safeCampaignLink(prUrl)) {
    const link = safeCampaignLink(prUrl)!;
    const prNo = new URL(link).pathname.match(/\/pull\/(\d+)/)?.[1];
    details.push({ label: "PR", value: <a href={link} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 underline min-[900px]:pointer-fine:!min-h-5 min-[900px]:pointer-fine:!py-0 pointer-coarse:!min-h-11">{prNo ? `#${prNo}` : tr("PR 열기", "Open PR")}<ExternalLink aria-hidden className="size-3" /></a> });
  }
  if (gate.openedAt) details.push({ label: tr("요청 시각", "Requested"), value: formatCampaignTime(gate.openedAt, tr) });

  const preview = onOpenTask ? <div className="grid min-w-0 gap-2">
    <div className="flex flex-wrap items-center gap-2">
      {onOpenTask && <Button variant="secondary" size="sm" data-task-id={taskId} className="max-[899px]:!min-h-11 pointer-coarse:!min-h-11" onClick={() => onOpenTask(taskId)}>{taskNumber ? `${taskNumber} · ` : ""}{tr("작업 상세 보기", "View task details")}</Button>}
    </div>
  </div> : undefined;

  const approvalLabels: Partial<ApprovalCardLabels> = {
    approve: tr("승인", "Approve"),
    deny: tr("거절", "Deny"),
    edit: tr("수정", "Edit"),
    always: tr("이 작업은 다음에도 허용", "Always allow this action"),
    busy: tr("처리 중", "Processing"),
    riskLow: tr("낮음", "Low"),
    riskMedium: tr("중간", "Medium"),
    riskHigh: tr("높음", "High"),
    riskSuffix: tr("위험", "risk"),
    expand: tr("잘린 내용 모두 보기", "Show full text"),
    collapse: tr("한 줄로 보기", "Collapse text"),
    timer: (clock) => tr(`${clock} 뒤 자동 거절`, `Auto-deny in ${clock}`),
    timerHint: (rem) =>
      tr(
        `남은 시간 ${rem}. 그 안에 결정하지 않으면 자동으로 거절됩니다. 카드 위에 포인터가 있거나 카드 안에 초점이 있거나 승인을 처리하는 동안에는 시간이 멈춥니다.`,
        `${rem} remaining before automatic denial. Timer pauses on hover, focus, or while processing.`,
      ),
    remaining: (s) =>
      s < 120
        ? tr(`${s}초`, `${s}s`)
        : s < 7200
          ? tr(`약 ${Math.round(s / 60)}분`, `~${Math.round(s / 60)}m`)
          : tr(`약 ${Math.round(s / 3600)}시간`, `~${Math.round(s / 3600)}h`),
    elapsed: (s) =>
      s < 60
        ? tr("방금", "Just now")
        : s < 3600
          ? tr(`${Math.floor(s / 60)}분 전`, `${Math.floor(s / 60)}m ago`)
          : s < 86400
            ? tr(`${Math.floor(s / 3600)}시간 전`, `${Math.floor(s / 3600)}h ago`)
            : tr(`${Math.floor(s / 86400)}일 전`, `${Math.floor(s / 86400)}d ago`),
    resultApproved: tr("승인됨", "Approved"),
    resultDenied: tr("거절됨", "Denied"),
    resultExpired: tr("시간 만료", "Expired"),
    alwaysResult: tr("계속 허용", "Always allowed"),
    announce: (res, alw, ttl) =>
      res === "approved"
        ? tr(`승인됨${alw ? " · 계속 허용" : ""}: ${ttl}`, `Approved${alw ? " · Always allowed" : ""}: ${ttl}`)
        : res === "expired"
          ? tr(`시간 만료로 자동 거절됨: ${ttl}`, `Auto-denied after timeout: ${ttl}`)
          : tr(`거절됨: ${ttl}`, `Denied: ${ttl}`),
  };

  return <div className="campaign-gate min-w-0 [&_.aui-approval-card-button]:max-[899px]:!min-h-11 [&_.aui-approval-card-button]:pointer-coarse:!min-h-11">
    <ApprovalCard
      title={`${tr(`${gateWord} 승인 대기`, `Waiting for ${GATE_LABELS[gate.gate][1].toLowerCase()} approval`)} · ${taskTitle}`}
      context={[taskNumber, waitLabel].filter(Boolean).join(" · ") || undefined}
      description={tr("원장에 기록된 승인 대기 작업이에요. 결정은 결정 포럼에서 확인하세요.", "This ledger task is awaiting approval. Check the decision forum for the outcome.")}
      risk={gate.gate === "landing" || gate.gate === "merge" || gate.gate === "deploy" ? "medium" : "low"}
      icon={gate.gate === "landing" ? <ShieldCheck /> : <LockKeyhole />}
      details={details} preview={preview} allowAlways={false} shortcuts={false}
      labels={approvalLabels}
    />
  </div>;
}

export interface BatchTrackerSummary {
  total: number; done: number; running: number; blocked: number; failed: number; pending: number; skipped: number;
  percent: number; piecesDone: number; piecesTotal: number; pieceTaskCount: number;
  landReadyIds: string[]; openPrCount: number; holdCount: number; batches: Array<{ code: string; taskId: string }>;
}

const PIECE_RE = /조각\s*[:：]?\s*(?:완료\s*)?(\d+)\s*\/\s*(\d+)|pieces?\s*[:：]?\s*(?:done\s*)?(\d+)\s*\/\s*(\d+)/gi;
const BATCH_CODE_RE = /\b(\d{4}[a-z])\b/g;
const LAND_READY_STAGE_RE = /\bLAND_READY\b|착지\s*대기|착지\s*승인\s*대기/i;
const REVIEW_PASSED_RE = /리뷰·검증\s*통과/i;

export function isLedgerLandReadyCandidate(node: { stage?: string | null; next_action?: string | null; summary?: string | null }): boolean {
  return (
    LAND_READY_STAGE_RE.test(currentLedgerStageSegment(node.stage)) ||
    LAND_READY_STAGE_RE.test(currentLedgerStageSegment(node.next_action)) ||
    REVIEW_PASSED_RE.test(currentLedgerStageSegment(node.stage)) ||
    REVIEW_PASSED_RE.test(node.summary ?? "")
  );
}

/** Parses structured batch/piece landing progress from ledger campaign nodes & description. */
export function buildBatchTracker(campaign: Campaign, tasks: Array<OverviewTask & { hold?: string | null }>): BatchTrackerSummary {
  const counts = taskCounts(tasks);
  const pending = tasks.filter((t) => t.status === "pending").length;
  const skipped = tasks.filter((t) => t.status === "skipped").length;
  const total = tasks.length;
  const percent = total > 0 ? Math.round((counts.done / total) * 100) : 0;
  let piecesDone = 0, piecesTotal = 0, pieceTaskCount = 0;
  const landReadyIds: string[] = [];
  const batchMap = new Map<string, string>();
  const scanPieces = (text: string): boolean => {
    let matched = false;
    for (const match of text.matchAll(PIECE_RE)) {
      const done = Number(match[1] ?? match[3]), all = Number(match[2] ?? match[4]);
      if (all > 0 && done <= all) { piecesDone += done; piecesTotal += all; matched = true; }
    }
    return matched;
  };
  scanPieces(campaign.description || "");
  for (const node of campaign.nodes) {
    const blob = [node.summary, node.stage, node.next_action].filter(Boolean).join(" \n ");
    if (scanPieces(blob)) pieceTaskCount += 1;
    const open = node.status !== "completed" && node.status !== "skipped";
    if (open && isLedgerLandReadyCandidate(node)) landReadyIds.push(node.id);
    if (open) for (const m of blob.matchAll(BATCH_CODE_RE)) if (!batchMap.has(m[1])) batchMap.set(m[1], node.id);
  }
  const openPrCount = tasks.filter((t) => t.status !== "completed" && t.status !== "skipped" && Boolean(t.prUrl)).length;
  const holdCount = tasks.filter((t) => Boolean(t.hold)).length;
  const batches = [...batchMap.entries()].sort((a, b) => b[0].localeCompare(a[0])).slice(0, 5).map(([code, taskId]) => ({ code, taskId }));
  return { total, done: counts.done, running: counts.running, blocked: counts.blocked, failed: counts.failed, pending, skipped, percent, piecesDone, piecesTotal, pieceTaskCount, landReadyIds, openPrCount, holdCount, batches };
}

/** Top header tracker bar for ledger campaigns: ratio bar + piece counts + LAND_READY / batch tags. */
export function CampaignBatchTracker({ campaign, tasks, onOpenTask, tr }: {
  campaign: Campaign; tasks: Array<OverviewTask & { hold?: string | null }>; onOpenTask: (id: string) => void; tr: Tr;
}) {
  const summary = useMemo(() => buildBatchTracker(campaign, tasks), [campaign, tasks]);
  const segments = useMemo((): TrackSegment[] => {
    if (summary.total === 0) return [];
    const BUCKETS = 20, out: TrackSegment[] = [];
    const push = (count: number, tone: TrackSegment) => {
      const slots = count > 0 ? Math.max(1, Math.round((count / summary.total) * BUCKETS)) : 0;
      for (let i = 0; i < slots && out.length < BUCKETS; i += 1) out.push(tone);
    };
    push(summary.done + summary.skipped, "done"); push(summary.running, "now"); push(summary.blocked, "wait"); push(summary.failed, "fail");
    while (out.length < BUCKETS) out.push("todo");
    return out;
  }, [summary]);
  if (summary.total === 0) return null;

  return <Well as="section" data-testid="campaign-batch-tracker" aria-label={tr("배치 착지 진행도", "Batch landing tracker")} className="grid min-w-0 gap-2 px-3.5 py-2.5">
    <div className="flex min-w-0 flex-wrap items-center justify-between gap-x-4 gap-y-1.5 text-xs">
      <span className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
        <strong className="inline-flex items-center gap-1.5 font-semibold text-[var(--fg)]"><Layers aria-hidden className="size-3.5 text-[var(--accent)]" /><Num>{tr(`완료 ${summary.done}/${summary.total} (${summary.percent}%)`, `${summary.done}/${summary.total} done (${summary.percent}%)`)}</Num></strong>
        <Cap><Num>{tr(`진행 ${summary.running}`, `${summary.running} running`)}</Num></Cap>
        <Cap><Num>{tr(`대기 ${summary.pending}`, `${summary.pending} waiting`)}</Num></Cap>
        {summary.skipped > 0 && <Cap><Num>{tr(`건너뜀 ${summary.skipped}`, `${summary.skipped} skipped`)}</Num></Cap>}
        {(summary.blocked > 0 || summary.failed > 0) && <span className="font-medium text-[var(--warn)]"><Num>{[summary.blocked > 0 && tr(`막힘 ${summary.blocked}`, `${summary.blocked} blocked`), summary.failed > 0 && tr(`실패 ${summary.failed}`, `${summary.failed} failed`)].filter(Boolean).join(" · ")}</Num></span>}
      </span>
      <span className="flex min-w-0 flex-wrap items-center gap-1.5">
        {summary.piecesTotal > 0 && <Chip tone="info" title={tr(`진행 중 작업 ${summary.pieceTaskCount}건의 조각 합계`, `Pieces summed across ${summary.pieceTaskCount} tasks`)}><Num>{tr(`조각 ${summary.piecesDone}/${summary.piecesTotal}`, `Pieces ${summary.piecesDone}/${summary.piecesTotal}`)}</Num></Chip>}
        {summary.landReadyIds.length > 0 && <button type="button" onClick={() => onOpenTask(summary.landReadyIds[0])} style={{ padding: "2px 9px", borderRadius: 999 }} className="!m-0 inline-flex cursor-pointer items-center gap-1 !border !border-[color-mix(in_srgb,var(--warn)_45%,var(--line))] !bg-[var(--warn-soft)] !text-xs font-medium !text-[var(--warn)] max-[899px]:!min-h-11 pointer-coarse:!min-h-11 pointer-coarse:!min-w-11 min-[900px]:pointer-fine:!min-h-6 min-[900px]:pointer-fine:!min-w-0"><ShieldCheck aria-hidden className="size-3" /><Num>{tr(`착지 후보 ${summary.landReadyIds.length}`, `${summary.landReadyIds.length} land-ready`)}</Num></button>}
        {summary.openPrCount > 0 && <Chip tone="neutral"><GitPullRequest aria-hidden className="size-3" /><Num>{tr(`열린 PR ${summary.openPrCount}`, `${summary.openPrCount} open PRs`)}</Num></Chip>}
        {summary.holdCount > 0 && <Chip tone="warn"><Num>{tr(`머지 후 보류 ${summary.holdCount}`, `${summary.holdCount} post-merge hold`)}</Num></Chip>}
        {summary.batches.map(({ code, taskId }) => <button key={code} type="button" onClick={() => onOpenTask(taskId)} title={tr(`배치 ${code} 작업 열기`, `Open batch ${code} task`)} style={{ padding: "2px 8px", borderRadius: 999 }} className="!m-0 inline-flex cursor-pointer items-center !border !border-[var(--line)] !bg-[var(--bg-2)] font-mono !text-[11px] !text-[var(--fg-dim)] hover:!border-[var(--accent)] hover:!text-[var(--fg)] max-[899px]:!min-h-11 pointer-coarse:!min-h-11 pointer-coarse:!min-w-11 min-[900px]:pointer-fine:!min-h-6 min-[900px]:pointer-fine:!min-w-0">{code}</button>)}
      </span>
    </div>
    <StageTrack segments={segments} />
  </Well>;
}
