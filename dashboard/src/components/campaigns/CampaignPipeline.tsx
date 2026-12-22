import { useMemo } from "react";
import type { Campaign } from "../../api/campaigns";
import { AgentStateMachine, type MachineEdge, type MachineState } from "../../kit/pro/agent-state-machine";
import { DEFAULT_PROCEDURE, DONE_STAGE, stageOf, UNRECORDED_STAGE, WAITING_STAGE } from "../projects/procedure";
import { ledgerRepairs, legacyTask, type OverviewTask } from "./campaignOverviewModel";
import type { Tr } from "./campaignPresentation";

const PLACES: Record<string, { column: number; row: number }> = {
  plan: { column: 0, row: 0 }, build: { column: 1, row: 0 }, review: { column: 2, row: 0 }, merge: { column: 3, row: 0 }, [DONE_STAGE]: { column: 4, row: 0 },
  [WAITING_STAGE]: { column: 0, row: 1 }, [UNRECORDED_STAGE]: { column: 1, row: 1 }, repair: { column: 2, row: 1 },
};
const WORK_STAGES = ["plan", "build", "review", "repair", "merge"];
const LATEST_FIRST = ["merge", "review", "repair", "build", "plan", UNRECORDED_STAGE, WAITING_STAGE];

const isHeld = (task: OverviewTask) => task.status === "failed" || task.status === "blocked" || (task.attention && !task.gate);

export default function CampaignPipeline({ campaign, tasks, tr }: { campaign?: Campaign; tasks?: OverviewTask[]; tr: Tr }) {
  const resolved = useMemo(
    () => tasks ?? (campaign ? campaign.nodes.map((node) => legacyTask(node)) : []),
    [tasks, campaign],
  );

  const { states, edges, current, diagnostics } = useMemo(() => {
    const byStage = new Map<string, OverviewTask[]>(Object.keys(PLACES).map((id) => [id, []]));
    for (const task of resolved) (byStage.get(stageOf(task)) ?? byStage.get(UNRECORDED_STAGE)!).push(task);
    const tasksIn = (id: string) => byStage.get(id) ?? [];
    const count = (id: string) => tasksIn(id).length;
    const title = (id: string) => tr(...DEFAULT_PROCEDURE.find((stage) => stage.id === id)!.label);

    const repairs = ledgerRepairs(resolved, tr);
    const busiest = [...WORK_STAGES].sort((a, b) => count(b) - count(a))[0];
    const diagnostics = [
      count(busiest) > 0 && tr(`지금 가장 많이 머무는 단계는 ${title(busiest)}(${count(busiest)}개)예요.`, `Most tasks sit in ${title(busiest)} (${count(busiest)}).`),
      repairs?.count ? tr(`수리는 지금까지 ${repairs.count}번 있었어요.`, `${repairs.count} repairs so far.`) : null,
    ].filter(Boolean).join(" ");

    const states: MachineState[] = DEFAULT_PROCEDURE
      .filter((stage) => count(stage.id) > 0 || (stage.id !== WAITING_STAGE && stage.id !== UNRECORDED_STAGE))
      .map((stage) => {
        const list = tasksIn(stage.id);
        const running = list.filter((task) => task.status === "running").length;
        const held = list.filter(isHeld).length;
        return {
          id: stage.id,
          title: title(stage.id),
          ...PLACES[stage.id],
          count: list.length,
          detail: list.length ? [
            tr(`작업 ${list.length}개`, `${list.length} tasks`),
            running > 0 && tr(`진행 ${running}`, `${running} running`),
            held > 0 && tr(`막힘 ${held}`, `${held} blocked`),
          ].filter(Boolean).join(" · ") : undefined,
          tone: stage.final ? "final" : list.some((task) => task.gate !== null) ? "waiting" : held > 0 ? "error" : "normal",
        };
      });

    const landed = resolved.filter((task) => task.status === "completed").length;
    const reviewed = landed + count("merge");
    const built = reviewed + count("review") + count("repair");
    const planned = built + count("build");
    const edges: MachineEdge[] = [
      { from: "plan", to: "build", label: tr("설계 통과", "planned"), count: planned },
      { from: "build", to: "review", label: tr("구현 완료", "built"), count: built },
      { from: "review", to: "merge", label: tr("리뷰 통과", "reviewed"), count: reviewed },
      { from: "merge", to: DONE_STAGE, label: tr("착지 완료", "landed"), count: landed },
      { from: "review", to: "repair", label: tr("수리", "repair"), count: repairs?.count ?? undefined },
      { from: "repair", to: "review", label: tr("재리뷰", "re-review"), count: count("repair") },
    ];

    const running = (id: string) => tasksIn(id).filter((task) => task.status === "running").length;
    const mostActive = [...LATEST_FIRST].sort((a, b) => running(b) - running(a))[0];
    const current = LATEST_FIRST.find((id) => tasksIn(id).some((task) => task.gate !== null))
      ?? (running(mostActive) > 0 ? mostActive : null)
      ?? LATEST_FIRST.find((id) => tasksIn(id).some(isHeld))
      ?? LATEST_FIRST.find((id) => count(id) > 0)
      ?? (count(DONE_STAGE) ? DONE_STAGE : "plan");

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
