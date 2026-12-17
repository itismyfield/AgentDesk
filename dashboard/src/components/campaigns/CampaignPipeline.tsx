import { useMemo, useState } from "react";
import type { Campaign } from "../../api/campaigns";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { AgentMetroMap, type MetroLine, type MetroStation } from "../../kit/pro/agent-metro-map";
import { AgentStateMachine, type MachineEdge, type MachineState } from "../../kit/pro/agent-state-machine";
import { Chip, Num } from "../common/KitPrimitives";
import { ledgerRepairs, ledgerStageNames, legacyTask, type OverviewTask } from "./campaignOverviewModel";
import type { Tr } from "./campaignPresentation";
import CampaignLoopPetriSection from "./CampaignLoopPetriSection";

const METRO_COLORS = ["#0190fe", "#10b981", "#f59e0b", "#06b6d4", "#ec4899", "#3b82f6"];

type StageBucket = "plan" | "build" | "review" | "repair" | "merge" | "done" | "blocked" | "unrecorded";

function isTaskHeld(task: OverviewTask): boolean {
  return task.status === "failed" || task.status === "blocked" || (task.attention && !task.gate);
}

function taskStageBucket(task: OverviewTask): StageBucket {
  if (task.status === "completed" || task.status === "skipped") return "done";
  if (isTaskHeld(task)) return "blocked";
  return task.ledger?.bucket ?? "unrecorded";
}

function metroStationForTask(task: OverviewTask): string {
  if (isTaskHeld(task)) return "held";
  const bucket = task.ledger?.bucket;
  if (!bucket) return "unrecorded";
  if (task.ledger?.phase === "deploy_check") return "wsl";
  return { plan: "brief", build: "edit", review: "check", repair: "move", merge: "push" }[bucket];
}

/** Compact stage state-machine & active-task metro-map summary for ledger campaigns. */
type LedgerPipelineView = "state" | "metro" | "loop" | "petri";

export default function CampaignPipeline({ campaign, tasks, tr }: { campaign?: Campaign; tasks?: OverviewTask[]; tr: Tr }) {
  const [ledgerView, setLedgerView] = useState<LedgerPipelineView>("state");
  const resolved = useMemo(
    () => tasks ?? (campaign ? campaign.nodes.map((node) => legacyTask(node)) : []),
    [tasks, campaign],
  );

  const { states, edges, current, activeLines, stations, diagnostics } = useMemo(() => {
    const byBucket: Record<StageBucket, OverviewTask[]> = {
      plan: [], build: [], review: [], repair: [], merge: [], done: [], blocked: [], unrecorded: [],
    };
    for (const task of resolved) byBucket[taskStageBucket(task)].push(task);

    const stageTitles: Record<"plan" | "build" | "review" | "repair" | "merge", string> = {
      plan: tr("설계", "Design"),
      build: tr("구현", "Implement"),
      review: tr("리뷰", "Review"),
      repair: tr("수리", "Repair"),
      merge: ledgerStageNames(byBucket.merge, tr) || tr("착지·CI·배포", "Landing, CI & deploy"),
    };
    const activeTotal = resolved.filter((t) => t.status !== "completed" && t.status !== "skipped").length;
    const repairs = ledgerRepairs(resolved, tr);
    const reworkCount = byBucket.repair.length;
    const reworkShare = activeTotal > 0 ? Math.round((reworkCount / activeTotal) * 100) : 0;
    const blockedCount = byBucket.blocked.length;
    let bottleneck: { bucket: StageBucket; title: string; count: number; gated: number; score: number } | null = null;
    for (const b of ["plan", "build", "review", "repair", "merge"] as const) {
      const list = byBucket[b];
      if (!list.length) continue;
      const gatedCount = list.filter((t) => t.gate !== null).length;
      const score = list.length + gatedCount * 1.5;
      if (!bottleneck || score > bottleneck.score) {
        bottleneck = { bucket: b, title: stageTitles[b], count: list.length, gated: gatedCount, score };
      }
    }

    const detailFor = (bucket: StageBucket) => {
      const list = byBucket[bucket];
      if (!list.length) return undefined;
      const running = list.filter((t) => t.status === "running").length;
      return running > 0
        ? tr(`작업 ${list.length}개 · 진행 ${running}`, `${list.length} tasks · ${running} running`)
        : tr(`작업 ${list.length}개`, `${list.length} tasks`);
    };
    const waitingTone = (bucket: StageBucket) => byBucket[bucket].some((t) => t.gate !== null) ? ("waiting" as const) : ("normal" as const);

    const states: MachineState[] = [
      { id: "plan", title: stageTitles.plan, column: 0, row: 0, count: byBucket.plan.length, detail: detailFor("plan"), tone: waitingTone("plan") },
      { id: "build", title: stageTitles.build, column: 1, row: 0, count: byBucket.build.length, detail: detailFor("build"), tone: waitingTone("build") },
      { id: "review", title: stageTitles.review, column: 2, row: 0, count: byBucket.review.length, detail: detailFor("review"), tone: waitingTone("review") },
      { id: "merge", title: stageTitles.merge, column: 3, row: 0, count: byBucket.merge.length, detail: detailFor("merge"), tone: waitingTone("merge") },
      { id: "done", title: tr("완료", "Done"), column: 4, row: 0, count: byBucket.done.length, detail: detailFor("done"), tone: "final" },
      { id: "repair", title: stageTitles.repair, column: 2, row: 1, count: byBucket.repair.length, detail: detailFor("repair"), tone: waitingTone("repair") },
      { id: "blocked", title: tr("막힘·실패", "Blocked & Failed"), column: 3, row: 1, count: byBucket.blocked.length, detail: detailFor("blocked"), tone: byBucket.blocked.length > 0 ? "error" : "normal" },
    ];

    if (byBucket.unrecorded.length) {
      states.push({ id: "unrecorded", title: tr("단계 미기록", "Phase not recorded"), column: 0, row: 1,
        count: byBucket.unrecorded.length, detail: detailFor("unrecorded"), tone: waitingTone("unrecorded") });
    }

    const pastMerge = byBucket.done.length;
    const pastReview = pastMerge + byBucket.merge.length;
    const pastBuild = pastReview + byBucket.review.length + byBucket.repair.length;
    const pastPlan = pastBuild + byBucket.build.length;

    const edges: MachineEdge[] = [
      { from: "plan", to: "build", label: tr("설계 통과", "planned"), count: pastPlan },
      { from: "build", to: "review", label: tr("구현 완료", "built"), count: pastBuild },
      { from: "review", to: "merge", label: tr("리뷰 통과", "reviewed"), count: pastReview },
      { from: "merge", to: "done", label: tr("착지 완료", "landed"), count: pastMerge },
      { from: "review", to: "repair", label: tr("수리", "repair"), count: repairs?.count ?? undefined },
      { from: "repair", to: "review", label: tr("재리뷰", "re-review"), count: byBucket.repair.length },
      { from: "build", to: "blocked", label: tr("막힘·실패", "blocked"), count: byBucket.blocked.length },
    ];

    const gated = (["merge", "review", "repair", "build", "plan", "unrecorded"] as StageBucket[]).find((b) => byBucket[b].some((t) => t.gate !== null));
    const mostActive = (["merge", "review", "repair", "build", "plan", "unrecorded"] as StageBucket[])
      .map((b) => ({ b, r: byBucket[b].filter((t) => t.status === "running").length }))
      .sort((a, b) => b.r - a.r)[0];
    const current = gated
      ?? (mostActive && mostActive.r > 0 ? mostActive.b : null)
      ?? (byBucket.blocked.length > 0 ? "blocked" : null)
      ?? (["plan", "build", "review", "repair", "merge", "unrecorded"] as const).find((b) => byBucket[b].length)
      ?? (byBucket.done.length ? "done" : "plan");

    const runningTasks = resolved.filter((t) => t.status === "running" && !isTaskHeld(t));
    const byStation = new Map<string, OverviewTask[]>();
    for (const task of resolved) {
      if (task.status === "completed" || task.status === "skipped") continue;
      const stationId = metroStationForTask(task);
      byStation.set(stationId, [...(byStation.get(stationId) ?? []), task]);
    }
    const stationMeta = (id: string, ko: string, en: string, column: number, row: number): MetroStation => {
      const here = byStation.get(id) ?? [];
      const base = id === "push" ? ledgerStageNames(here, tr) || tr(ko, en) : tr(ko, en);
      return {
        id,
        name: here.length > 0 ? `${base} (${here.length})` : base,
        column,
        row,
        waiting: id === "held" ? here.length > 0 : here.some((t) => t.gate !== null),
        note: here.length > 0
          ? here.slice(0, 4).map((t) => [t.number ?? t.id, t.title, t.ledger && tr(...t.ledger.caption)].filter(Boolean).join(" · ")).join(" / ")
          : tr("머무는 작업 없음", "No tasks at this station"),
      };
    };
    const stations: MetroStation[] = [
      stationMeta("brief", "설계", "Design", 0, 1),
      stationMeta("edit", "구현", "Implement", 1, 0),
      stationMeta("check", "리뷰", "Review", 2, 0),
      stationMeta("push", "착지 준비·CI", "Landing prep & CI", 3, 0),
      stationMeta("move", "수리", "Repair", 1, 2),
      stationMeta("wsl", "배포 확인", "Deploy check", 2, 2),
      stationMeta("held", "막힘", "Held", 0, 3),
    ];

    if (byStation.has("unrecorded")) stations.push(stationMeta("unrecorded", "단계 미기록", "Phase not recorded", 2, 0));

    const activeLines: MetroLine[] = runningTasks.slice(0, 6).map((task, idx) => {
      const here = metroStationForTask(task);
      const lower = here === "move" || here === "wsl";
      const label = `${task.number ? `${task.number} ` : ""}${task.title}`;
      return {
        id: task.id,
        name: label.length > 22 ? `${label.slice(0, 21)}…` : label,
        stations: here === "unrecorded" ? [here] : lower ? ["brief", "edit", "move", "wsl", "push"] : ["brief", "edit", "check", "push"],
        here,
        status: "running",
        color: METRO_COLORS[idx % METRO_COLORS.length],
      };
    });
    if ((byStation.get("held")?.length ?? 0) > 0) {
      const heldCount = byStation.get("held")!.length;
      activeLines.push({
        id: "held-line",
        name: tr(`막힘·보류 ${heldCount}`, `${heldCount} held`),
        stations: ["brief", "held"],
        here: "held",
        status: "idle",
        color: "#e5a000",
      });
    }

    return { states, edges, current, activeLines, stations, diagnostics: { bottleneck, repairs, reworkCount, reworkShare, blockedCount, unrecorded: byBucket.unrecorded.length } };
  }, [resolved, tr]);

  return (
    <div className="campaign-pipeline grid min-w-0 grid-cols-1 gap-4 rounded-[var(--r-md)] border border-[var(--line-soft)] bg-[var(--bg-1)] p-3 sm:p-4">
      {resolved.length > 0 && (
        <div
          data-testid="ledger-bottleneck-strip"
          className="flex flex-wrap items-center gap-x-3 gap-y-1.5 rounded-[12px] border border-[var(--line-soft)] bg-[var(--bg-2)] px-3.5 py-2 text-xs [word-break:keep-all]"
        >
          {diagnostics.bottleneck ? (
            <Chip tone={diagnostics.bottleneck.gated > 0 || diagnostics.bottleneck.count >= 2 ? "warn" : "info"}>
              <Num>
                {diagnostics.bottleneck.gated > 0
                  ? tr(
                      `병목 · ${diagnostics.bottleneck.title} (${diagnostics.bottleneck.count}개 체류 · 승인 대기 ${diagnostics.bottleneck.gated})`,
                      `Bottleneck · ${diagnostics.bottleneck.title} (${diagnostics.bottleneck.count} queued · ${diagnostics.bottleneck.gated} awaiting approval)`,
                    )
                  : tr(
                      `병목 · ${diagnostics.bottleneck.title} (${diagnostics.bottleneck.count}개 체류)`,
                      `Bottleneck · ${diagnostics.bottleneck.title} (${diagnostics.bottleneck.count} queued)`,
                    )}
              </Num>
            </Chip>
          ) : diagnostics.unrecorded ? (
            <Chip tone="neutral">{tr(`단계 미기록 ${diagnostics.unrecorded}개`, `${diagnostics.unrecorded} without a recorded phase`)}</Chip>
          ) : (
            <Chip tone="ok">{tr("병목 없음 · 흐름 원활", "No bottleneck · Flow healthy")}</Chip>
          )}
          <Chip tone={diagnostics.reworkCount > 0 ? "warn" : "neutral"}>
            <Num>
              {tr(
                `수리 단계 작업 ${diagnostics.reworkCount}개 (${diagnostics.reworkShare}%)`,
                `Tasks in repair: ${diagnostics.reworkCount} (${diagnostics.reworkShare}%)`,
              )}
            </Num>
          </Chip>
          {diagnostics.repairs && <Chip tone="neutral">{diagnostics.repairs.text}</Chip>}
          {diagnostics.blockedCount > 0 && (
            <Chip tone="err">
              <Num>{tr(`막힘·실패 · ${diagnostics.blockedCount}건`, `Blocked / Failed · ${diagnostics.blockedCount}`)}</Num>
            </Chip>
          )}
        </div>
      )}
      {resolved.length > 0 && (
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
          <SegmentedControl<LedgerPipelineView>
            kind="tabs"
            variant="tray"
            size="sm"
            aria-label={tr("파이프라인 단계 보기 방식", "Pipeline stage view")}
            value={ledgerView === "metro" && activeLines.length === 0 ? "state" : ledgerView}
            onChange={setLedgerView}
            options={[
              { value: "state", label: tr("단계 흐름", "Stage flow") },
              ...(activeLines.length > 0
                ? [{ value: "metro" as const, label: tr("활성 노선", "Active map"), count: activeLines.length }]
                : []),
              { value: "loop", label: tr("재작업 루프", "Rework loop") },
              { value: "petri", label: tr("합류 게이트", "Join gates") },
            ]}
          />
        </div>
      )}
      {(resolved.length === 0 || ledgerView === "state" || (ledgerView === "metro" && activeLines.length === 0)) && (
        <div className="min-w-0" data-testid="ledger-state-machine-view">
          <AgentStateMachine
            title={campaign?.title ?? tr("캠페인 단계 현황", "Campaign stage summary")}
            agent={tr(`작업 ${resolved.length}개`, `${resolved.length} tasks`)}
            current={current}
            states={states}
            edges={edges}
            labels={{
              transitions: (n) => tr(`전환 ${n.toLocaleString()}회`, `${n} transitions`),
              waiting: tr("승인 대기", "Waiting for you"),
              notReached: tr("도달 전", "Not reached"),
              approve: tr("승인", "Approve"),
              reject: tr("거부", "Reject"),
            }}
            className="[&_.aui-agent-state-machine-head]:flex-wrap [&_.aui-agent-state-machine-head_strong]:min-w-0 [&_.aui-agent-state-machine-head_strong]:truncate [&_.aui-agent-state-machine-head_em]:shrink-0 [&_.aui-agent-state-machine-head_em]:whitespace-nowrap"
          />
        </div>
      )}
      {ledgerView === "metro" && activeLines.length > 0 && (
        <div className="min-w-0" data-testid="ledger-metro-map-view">
          <AgentMetroMap
            title={tr("활성 작업 위치 노선도", "Active task stage map")}
            lines={activeLines}
            stations={stations}
            className="[&_.aui-agent-metro-map-head]:flex-wrap [&_.aui-agent-metro-map-head_strong]:shrink-0 [&_.aui-agent-metro-map-head_strong]:whitespace-nowrap"
          />
        </div>
      )}
      {resolved.length > 0 && (ledgerView === "loop" || ledgerView === "petri") && (
        <CampaignLoopPetriSection campaign={campaign} tasks={resolved} tr={tr} forcedMode={ledgerView} />
      )}
    </div>
  );
}
