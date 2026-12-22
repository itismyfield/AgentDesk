import { useMemo } from "react";
import type { Campaign } from "../../api/campaigns";
import { AgentStateMachine, type MachineEdge, type MachineState } from "../../kit/pro/agent-state-machine";
import { ledgerRepairs, ledgerStageNames, legacyTask, type OverviewTask } from "./campaignOverviewModel";
import type { Tr } from "./campaignPresentation";

type StageBucket = "waiting" | "plan" | "build" | "review" | "repair" | "merge" | "done" | "blocked" | "unrecorded";

function isTaskHeld(task: OverviewTask): boolean {
  return task.status === "failed" || task.status === "blocked" || (task.attention && !task.gate);
}

function taskStageBucket(task: OverviewTask): StageBucket {
  if (task.status === "completed" || task.status === "skipped") return "done";
  if (isTaskHeld(task)) return "blocked";
  return task.ledger?.bucket ?? (task.status === "pending" ? "waiting" : "unrecorded");
}

export default function CampaignPipeline({ campaign, tasks, tr }: { campaign?: Campaign; tasks?: OverviewTask[]; tr: Tr }) {
  const resolved = useMemo(
    () => tasks ?? (campaign ? campaign.nodes.map((node) => legacyTask(node)) : []),
    [tasks, campaign],
  );

  const { states, edges, current, diagnostics } = useMemo(() => {
    const byBucket: Record<StageBucket, OverviewTask[]> = {
      waiting: [], plan: [], build: [], review: [], repair: [], merge: [], done: [], blocked: [], unrecorded: [],
    };
    for (const task of resolved) byBucket[taskStageBucket(task)].push(task);

    const stageTitles: Record<"plan" | "build" | "review" | "repair" | "merge", string> = {
      plan: tr("설계", "Design"),
      build: tr("구현", "Implement"),
      review: tr("리뷰", "Review"),
      repair: tr("수리", "Repair"),
      merge: ledgerStageNames(byBucket.merge, tr) || tr("착지·CI·배포", "Landing, CI & deploy"),
    };
    const repairs = ledgerRepairs(resolved, tr);
    const busiest = (["plan", "build", "review", "repair", "merge"] as const)
      .map((bucket) => ({ bucket, count: byBucket[bucket].length }))
      .sort((a, b) => b.count - a.count)[0];
    const diagnostics = [
      busiest.count > 0 && tr(`지금 가장 많이 머무는 단계는 ${stageTitles[busiest.bucket]}(${busiest.count}개)예요.`, `Most tasks sit in ${stageTitles[busiest.bucket]} (${busiest.count}).`),
      repairs?.count ? tr(`수리는 지금까지 ${repairs.count}번 있었어요.`, `${repairs.count} repairs so far.`) : null,
    ].filter(Boolean).join(" ");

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

    if (byBucket.waiting.length) {
      states.push({ id: "waiting", title: tr("대기", "Waiting"), column: 0, row: 1, count: byBucket.waiting.length, detail: detailFor("waiting"), tone: "normal" });
    }
    if (byBucket.unrecorded.length) {
      states.push({ id: "unrecorded", title: tr("단계 미기록", "Phase not recorded"), column: 1, row: 1,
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

    return { states, edges, current, diagnostics };
  }, [resolved, tr]);

  return (
    <div className="campaign-pipeline grid min-w-0 grid-cols-1 gap-3">
      {diagnostics ? <p className="m-0 !text-[13px] !leading-5 text-[var(--fg-dim)]">{diagnostics}</p> : null}
      <div className="min-w-0" data-testid="ledger-state-machine-view">
          <AgentStateMachine
            title={tr("단계 흐름", "Stage flow")}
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
            className="border-0! bg-transparent! p-0! shadow-none! [&_.aui-agent-state-machine-head]:flex-wrap [&_.aui-agent-state-machine-head_strong]:min-w-0 [&_.aui-agent-state-machine-head_strong]:truncate [&_.aui-agent-state-machine-head_em]:shrink-0 [&_.aui-agent-state-machine-head_em]:whitespace-nowrap"
          />
        </div>
      <p className="m-0 !text-xs text-[var(--fg-muted)]">
        {tr("지금은 모든 프로젝트가 이 절차를 함께 써요. 프로젝트마다 단계와 전이 조건을 바꾸는 기능은 서버에 연결되면 열려요.", "Every project shares this procedure for now. Editing stages and conditions per project opens once the server supports it.")}
      </p>
    </div>
  );
}
