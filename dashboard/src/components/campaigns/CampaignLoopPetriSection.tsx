import { useId, useMemo, useState, type CSSProperties } from "react";
import type { Campaign } from "../../api/campaigns";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import {
  AgentLoop,
  type AgentLoopLabels,
  type LoopBack,
  type LoopStep,
  type LoopStepStatus,
} from "../../kit/pro/agent-loop";
import {
  PetriNet,
  type PetriNetLabels,
  type PetriPlace,
  type PetriTransition,
} from "../../kit/pro/petri-net";
import { campaignStageStep } from "./campaignModel";
import { GATE_LABELS, ledgerRepairs, ledgerStageNames, type OverviewTask } from "./campaignOverviewModel";
import type { Tr } from "./campaignPresentation";

export type CampaignLoopPetriMode = "loop" | "petri";

export type CampaignTaskWithDeps = OverviewTask & {
  dependencies?: readonly string[];
  dependsOn?: readonly string[];
};

type CanonicalStage = "plan" | "build" | "review" | "repair" | "merge";

const STAGE_ORDER: readonly CanonicalStage[] = ["plan", "build", "review", "repair", "merge"];
const MAINLINE_STAGES: readonly CanonicalStage[] = ["plan", "build", "review", "merge"];
const MAX_PETRI_NODES = 12;

const TOUCH_SEGMENT_STYLE = {
  "--aui-seg-h": "44px",
} as CSSProperties;

function canonicalStageOf(task: OverviewTask): CanonicalStage | null {
  if (task.ledger) return task.ledger.bucket;
  const idx = campaignStageStep(task.stage).index;
  if (idx === 4) return "repair";
  if (idx >= 5) return "merge";
  if (idx === 3) return "review";
  if (idx === 2) return "build";
  return "plan";
}

function truncateText(value: string, max: number): string {
  const trimmed = value.trim();
  return trimmed.length > max ? `${trimmed.slice(0, max - 1)}…` : trimmed;
}

function taskShortTitle(task: OverviewTask, max = 26): string {
  const prefix = task.number ? `${task.number} ` : "";
  return truncateText(`${prefix}${task.title}`, max);
}

function taskReasonLine(task: OverviewTask): string {
  const head = taskShortTitle(task, 34);
  const detail = task.blocker ?? task.summary;
  return detail ? `${head} · ${truncateText(detail, 44)}` : head;
}

export function resolveCampaignDependencies(
  tasks: readonly CampaignTaskWithDeps[],
  campaign?: Campaign,
): Map<string, string[]> {
  const nodeDeps = new Map<string, readonly string[]>();
  if (campaign) {
    for (const node of campaign.nodes) {
      nodeDeps.set(node.id, node.dependencies);
    }
  }
  const knownIds = new Set(tasks.map((t) => t.id));
  const resolved = new Map<string, string[]>();
  for (const task of tasks) {
    const raw = task.dependencies ?? task.dependsOn ?? nodeDeps.get(task.id) ?? [];
    const dedup = Array.from(
      new Set(raw.filter((depId): depId is string => Boolean(depId) && depId !== task.id && knownIds.has(depId))),
    );
    resolved.set(task.id, dedup);
  }
  return resolved;
}

export interface CampaignLoopModel {
  steps: LoopStep[];
  loops: LoopBack[];
  reworkTotal: number | null;
  iteration: number;
  ledgerSummary?: string;
}

export function buildCampaignLoopModel(
  tasks: readonly CampaignTaskWithDeps[],
  campaign: Campaign | undefined,
  tr: Tr,
): CampaignLoopModel {
  if (tasks.length === 0) {
    return { steps: [], loops: [], reworkTotal: 0, iteration: 1 };
  }

  const repairs = ledgerRepairs(tasks, tr);
  const stageNames: Record<CanonicalStage, string> = {
    plan: repairs ? tr("설계", "Design") : tr("조사·설계", "Plan"),
    build: tr("구현", "Build"),
    review: tr("리뷰", "Review"),
    repair: tr("수리·재작업", "Repair"),
    merge: repairs ? tr("착지·CI·배포", "Landing, CI & deploy") : tr("머지·착지", "Merge"),
  };

  const openByStage: Record<CanonicalStage, CampaignTaskWithDeps[]> = {
    plan: [],
    build: [],
    review: [],
    repair: [],
    merge: [],
  };
  let landedCount = 0;
  const unrecorded: CampaignTaskWithDeps[] = [];

  for (const task of tasks) {
    if (task.status === "completed" || task.status === "skipped") {
      landedCount += 1;
      continue;
    }
    const stage = canonicalStageOf(task);
    if (stage) openByStage[stage].push(task);
    else unrecorded.push(task);
  }

  const findingsById = new Map<string, number>();
  if (!repairs && campaign) {
    for (const node of campaign.nodes) {
      if (node.findings.length > 0) findingsById.set(node.id, node.findings.length);
    }
  }

  let pastRepairCycles = repairs?.count ?? 0;
  for (const task of tasks) {
    if (task.ledger) continue;
    const cycles = task.gate?.repairCycles ?? 0;
    const findings = findingsById.get(task.id) ?? 0;
    if (cycles > 0) pastRepairCycles += cycles;
    else if (findings > 0 && (task.status === "completed" || canonicalStageOf(task) !== "repair")) {
      pastRepairCycles += 1;
    }
  }

  const passedBeyond = (stage: CanonicalStage): number => {
    const orderIdx = MAINLINE_STAGES.indexOf(stage);
    if (orderIdx < 0) return 0;
    let count = landedCount;
    for (let i = orderIdx + 1; i < MAINLINE_STAGES.length; i += 1) {
      count += openByStage[MAINLINE_STAGES[i]].length;
    }
    if (stage === "plan" || stage === "build") {
      count += openByStage.repair.length;
    }
    return count;
  };

  const isHeldTask = (t: OverviewTask) =>
    t.status === "failed" || t.status === "blocked" || (t.attention && !t.gate);
  const steps: LoopStep[] = STAGE_ORDER.map((stage) => {
    const here = openByStage[stage];
    const failedOrBlocked = here.filter(isHeldTask);
    const running = here.filter((t) => t.status === "running" && !isHeldTask(t));
    const gated = here.filter((t) => t.gate !== null);
    const passed = passedBeyond(stage);

    let status: LoopStepStatus = "queued";
    let progress: number | undefined;

    if (stage === "repair") {
      if (failedOrBlocked.length > 0) {
        status = "failed";
      } else if (running.length > 0) {
        status = "running";
        const avg = running.reduce((acc, t) => acc + t.marker.ratio, 0) / running.length;
        progress = Math.min(0.92, Math.max(0.2, avg || 0.5));
      } else if (here.length > 0) {
        status = "queued";
      } else if (pastRepairCycles > 0) {
        status = "done";
      } else {
        status = "queued";
      }
    } else if (failedOrBlocked.length > 0) {
      status = "failed";
    } else if (running.length > 0) {
      status = "running";
      const avg = running.reduce((acc, t) => acc + t.marker.ratio, 0) / running.length;
      progress = Math.min(0.92, Math.max(0.18, avg || 0.5));
    } else if (here.length > 0) {
      status = "queued";
    } else if (passed > 0) {
      status = "done";
    } else {
      status = "queued";
    }

    let summary: string;
    if (here.length > 0) {
      const parts = [tr(`작업 ${here.length}개`, `${here.length} tasks`)];
      if (running.length > 0) parts.push(tr(`실행 ${running.length}`, `${running.length} running`));
      if (failedOrBlocked.length > 0) parts.push(tr(`막힘·실패 ${failedOrBlocked.length}`, `${failedOrBlocked.length} held`));
      if (gated.length > 0) parts.push(tr(`게이트 ${gated.length}`, `${gated.length} gated`));
      summary = parts.join(" · ");
    } else if (stage === "repair") {
      summary = pastRepairCycles > 0
        ? tr(`해소된 수리 ${pastRepairCycles}회`, `${pastRepairCycles} resolved`)
        : tr("재작업 없음", "No rework");
    } else if (passed > 0) {
      summary = tr(`통과 ${passed}개`, `${passed} passed`);
    } else {
      summary = tr("대기 중", "Queued");
    }

    if (stage === "repair" && repairs) summary = here.length ? `${summary} · ${repairs.text}` : repairs.text;
    const activeOwner = here.find((t) => Boolean(t.agent))?.agent;

    return {
      id: stage,
      label: ledgerStageNames(here, tr) || stageNames[stage],
      runs: repairs ? (stage === "repair" ? repairs.count : null) : undefined,
      status,
      progress,
      summary,
      agent: activeOwner ? { id: activeOwner, name: activeOwner } : undefined,
    };
  });

  const loops: LoopBack[] = [];

  const repairReasons = openByStage.repair.map(taskReasonLine);
  const repairCount = repairs ? repairs.count ?? 0 : openByStage.repair.length + pastRepairCycles;
  if (repairCount > 0) {
    loops.push({
      id: "repair-to-build",
      from: "repair",
      to: "build",
      count: repairCount,
      label: tr("수리 → 구현 재작업", "Repair → Build"),
      reasons: repairReasons.slice(0, 5),
    });
  }

  if (repairs) {
    if (unrecorded.length) {
      const held = unrecorded.some(isHeldTask);
      steps.push({
        id: "unrecorded", label: ledgerStageNames(unrecorded, tr), runs: null,
        status: held ? "failed" : unrecorded.some((t) => t.status === "running") ? "running" : "queued",
        summary: tr(`작업 ${unrecorded.length}개`, `${unrecorded.length} tasks`),
      });
    }
    return { steps, loops, reworkTotal: repairs.count, iteration: campaign?.round ?? 1, ledgerSummary: repairs.text };
  }

  const reviewHeld = openByStage.review.filter((t) => t.status === "failed" || t.status === "blocked");
  const extraReviewRounds = tasks.reduce(
    (sum, t) => sum + Math.max(0, (t.gate?.reviewRounds ?? 1) - 1),
    0,
  );
  const reviewLoopCount = reviewHeld.length + extraReviewRounds;
  if (reviewLoopCount > 0 || loops.length === 0) {
    loops.push({
      id: "review-to-build",
      from: "review",
      to: "build",
      count: reviewLoopCount,
      label: tr("리뷰 → 구현 회귀", "Review → Build"),
      reasons: reviewHeld.map(taskReasonLine).slice(0, 5),
    });
  }

  const mergeHeld = openByStage.merge.filter((t) => t.status === "failed" || t.status === "blocked");
  if (mergeHeld.length > 0) {
    loops.push({
      id: "merge-to-build",
      from: "merge",
      to: "build",
      count: mergeHeld.length,
      label: tr("착지 보류 → 재구현", "Merge hold → Build"),
      reasons: mergeHeld.map(taskReasonLine).slice(0, 5),
    });
  }

  const earlyHeld = [...openByStage.build, ...openByStage.plan].filter(
    (t) => t.status === "failed" || t.status === "blocked",
  );
  if (earlyHeld.length > 0) {
    loops.push({
      id: "blocked-to-plan",
      from: "build",
      to: "plan",
      count: earlyHeld.length,
      label: tr("막힘·실패 → 설계 재점검", "Blocked → Re-plan"),
      reasons: earlyHeld.map(taskReasonLine).slice(0, 5),
    });
  }

  const reworkTotal = loops.reduce((sum, item) => sum + item.count, 0);
  const iteration = Math.max(campaign?.round ?? 1, 1 + reworkTotal);

  return { steps, loops, reworkTotal, iteration };
}

export interface CampaignPetriModel {
  places: PetriPlace[];
  transitions: PetriTransition[];
  clampedCount: number;
}

function selectPrimaryPetriTasks(
  tasks: readonly CampaignTaskWithDeps[],
  depsMap: Map<string, string[]>,
): CampaignTaskWithDeps[] {
  if (tasks.length <= MAX_PETRI_NODES) return [...tasks];

  const referencedCount = new Map<string, number>();
  for (const deps of depsMap.values()) {
    for (const depId of deps) {
      referencedCount.set(depId, (referencedCount.get(depId) ?? 0) + 1);
    }
  }

  const scoreOf = (task: CampaignTaskWithDeps): number => {
    let score = 0;
    if (task.gate !== null) score += 50;
    if (task.status === "running") score += 40;
    if (task.status === "blocked" || task.status === "failed") score += 35;
    if (task.status === "pending") score += 20;
    score += Math.min(18, (depsMap.get(task.id)?.length ?? 0) * 6);
    score += Math.min(18, (referencedCount.get(task.id) ?? 0) * 6);
    return score;
  };

  const byId = new Map(tasks.map((t) => [t.id, t]));
  const ranked = [...tasks].sort((a, b) => scoreOf(b) - scoreOf(a));
  const pickedIds = new Set<string>();

  for (const candidate of ranked) {
    if (pickedIds.size >= MAX_PETRI_NODES) break;
    pickedIds.add(candidate.id);
    if (candidate.status !== "completed" && candidate.status !== "skipped") {
      for (const depId of depsMap.get(candidate.id) ?? []) {
        if (pickedIds.size >= MAX_PETRI_NODES) break;
        if (byId.has(depId)) pickedIds.add(depId);
      }
    }
  }

  return tasks.filter((t) => pickedIds.has(t.id));
}

export function buildCampaignPetriModel(
  tasks: readonly CampaignTaskWithDeps[],
  campaign: Campaign | undefined,
  tr: Tr,
): CampaignPetriModel {
  if (tasks.length === 0) {
    return { places: [], transitions: [], clampedCount: 0 };
  }

  const fullDepsMap = resolveCampaignDependencies(tasks, campaign);
  const allById = new Map(tasks.map((t) => [t.id, t]));
  const selected = selectPrimaryPetriTasks(tasks, fullDepsMap);
  const selectedIds = new Set(selected.map((t) => t.id));
  const clampedCount = Math.max(0, tasks.length - selected.length);

  const isDone = (t: OverviewTask) => t.status === "completed" || t.status === "skipped";

  const localDeps = new Map<string, string[]>();
  const hasDependents = new Set<string>();
  for (const task of selected) {
    const deps = (fullDepsMap.get(task.id) ?? []).filter((id) => selectedIds.has(id));
    localDeps.set(task.id, deps);
    for (const depId of deps) hasDependents.add(depId);
  }

  const depthMemo = new Map<string, number>();
  const computeDepth = (id: string, visiting = new Set<string>()): number => {
    if (depthMemo.has(id)) return depthMemo.get(id)!;
    if (visiting.has(id)) return 0;
    visiting.add(id);
    const deps = localDeps.get(id) ?? [];
    let d = 0;
    for (const depId of deps) {
      d = Math.max(d, 1 + computeDepth(depId, visiting));
    }
    visiting.delete(id);
    depthMemo.set(id, d);
    return d;
  };
  for (const task of selected) computeDepth(task.id);

  const places: PetriPlace[] = [];
  const transitions: PetriTransition[] = [];
  const rowCounterByCol = new Map<number, number>();
  const nextRow = (col: number): number => {
    const curr = rowCounterByCol.get(col) ?? 0;
    rowCounterByCol.set(col, curr + 1);
    return curr;
  };

  const openTasks = selected.filter((t) => !isDone(t));

  if (openTasks.length === 0) {
    // Every selected task is complete: render terminal verification places with tokens: 1 so the net stays truthful.
    const maxDepth = Math.max(0, ...selected.map((t) => depthMemo.get(t.id) ?? 0));
    const sinks = selected.filter((t) => !hasDependents.has(t.id)).slice(0, 4);
    const roots = selected.filter((t) => (localDeps.get(t.id)?.length ?? 0) === 0 && !sinks.includes(t)).slice(0, 4);
    const inputPlaces: string[] = [];

    const sourceList = roots.length > 0 ? roots : sinks;
    for (const src of sourceList) {
      const pid = `place:${src.id}`;
      places.push({
        id: pid,
        label: `${taskShortTitle(src, 20)} · ${tr("선행 완료", "Done")}`,
        col: 0,
        row: nextRow(0),
        tokens: 1,
      });
      inputPlaces.push(pid);
    }

    const outId = "place:campaign-complete";
    places.push({
      id: outId,
      label: tr("캠페인 착지 완료", "Campaign landed"),
      col: Math.max(2, maxDepth > 0 ? 2 : 2),
      row: nextRow(2),
      tokens: 1,
      kind: "end",
    });

    transitions.push({
      id: "trans:campaign-landed",
      label: tr("최종 완료 확인", "Final completion check"),
      col: 1,
      row: nextRow(1),
      inputs: inputPlaces,
      outputs: [outId],
    });

    return { places, transitions, clampedCount };
  }

  const createdPlaces = new Set<string>();
  const orderedOpen = [...openTasks].sort(
    (a, b) => (depthMemo.get(a.id) ?? 0) - (depthMemo.get(b.id) ?? 0),
  );

  // Place completed predecessors right before the earliest open transition they feed so wires never leap across columns.
  const minConsumerCol = new Map<string, number>();
  for (const task of orderedOpen) {
    const transCol = (depthMemo.get(task.id) ?? 0) * 2 + 1;
    for (const depId of localDeps.get(task.id) ?? []) {
      const prev = minConsumerCol.get(depId);
      if (prev === undefined || transCol - 1 < prev) minConsumerCol.set(depId, transCol - 1);
    }
  }

  // 1) Open tasks first so root in-place -> transition -> out-place stay aligned horizontally on the same row.
  for (const task of orderedOpen) {
    const depth = depthMemo.get(task.id) ?? 0;
    const transCol = depth * 2 + 1;
    const outCol = depth * 2 + 2;
    const deps = localDeps.get(task.id) ?? [];
    const transRow = nextRow(transCol);

    let inputPlaceIds: string[];
    if (deps.length > 0) {
      for (const depId of deps) {
        const pid = `place:${depId}`;
        if (!createdPlaces.has(pid)) {
          const depTask = allById.get(depId);
          if (depTask && isDone(depTask)) {
            const pCol = Math.max(0, minConsumerCol.get(depId) ?? depth * 2);
            createdPlaces.add(pid);
            places.push({
              id: pid,
              label: taskShortTitle(depTask, 22),
              col: pCol,
              row: nextRow(pCol),
              tokens: 1,
              kind: hasDependents.has(depId) ? undefined : "end",
            });
          }
        }
      }
      inputPlaceIds = deps.map((depId) => `place:${depId}`);
    } else {
      const allDeps = fullDepsMap.get(task.id) ?? [];
      const externalBlocked = allDeps.some((depId) => {
        const ext = allById.get(depId);
        return ext ? !isDone(ext) : false;
      });
      const held = task.status === "blocked" || task.status === "failed" || (task.attention && !task.gate) || externalBlocked;
      const readyId = `in:${task.id}`;
      const inCol = depth * 2;
      const inRow = Math.max(nextRow(inCol), transRow);
      rowCounterByCol.set(inCol, inRow + 1);
      places.push({
        id: readyId,
        label: held
          ? `${task.number ?? task.id} · ${tr("보류", "Held")}`
          : `${task.number ?? task.id} · ${tr("준비", "Ready")}`,
        col: inCol,
        row: inRow,
        tokens: held ? 0 : 1,
      });
      createdPlaces.add(readyId);
      inputPlaceIds = [readyId];
    }

    const outId = `place:${task.id}`;
    if (!createdPlaces.has(outId)) {
      createdPlaces.add(outId);
      const outRow = Math.max(nextRow(outCol), transRow);
      rowCounterByCol.set(outCol, outRow + 1);
      places.push({
        id: outId,
        label: `${task.number ?? task.id} · ${tr("완료", "Done")}`,
        col: outCol,
        row: outRow,
        tokens: 0,
        kind: hasDependents.has(task.id) ? undefined : "end",
      });
    }

    const gateLabel = task.gate ? tr(...GATE_LABELS[task.gate.gate]) : null;
    transitions.push({
      id: `trans:${task.id}`,
      label: [taskShortTitle(task, gateLabel ? 20 : 24), gateLabel, task.ledger && tr(...task.ledger.caption)].filter(Boolean).join(" · "),
      col: transCol,
      row: transRow,
      inputs: inputPlaceIds,
      outputs: [outId],
      agent: task.agent ? { id: task.agent, name: task.agent } : undefined,
      person: gateLabel
        ? { name: tr(`${gateLabel} 승인 게이트`, `${gateLabel} approval gate`) }
        : undefined,
    });
  }

  // 2) Any remaining completed tasks in selected (e.g. standalone completed sinks).
  for (const task of selected) {
    if (!isDone(task)) continue;
    const pid = `place:${task.id}`;
    if (createdPlaces.has(pid)) continue;
    const pCol = Math.max(0, minConsumerCol.get(task.id) ?? (depthMemo.get(task.id) ?? 0) * 2);
    createdPlaces.add(pid);
    places.push({
      id: pid,
      label: taskShortTitle(task, 22),
      col: pCol,
      row: nextRow(pCol),
      tokens: 1,
      kind: hasDependents.has(task.id) ? undefined : "end",
    });
  }

  return { places, transitions, clampedCount };
}

function buildLoopLabels(tr: Tr): Partial<AgentLoopLabels> {
  return {
    title: tr("캠페인 재작업 루프", "Campaign rework loop"),
    emptyTitle: tr("등록된 파이프라인 단계가 없어요", "No pipeline stages"),
    emptyDescription: tr("작업이 시작되면 진행 상태와 재작업 루프가 표시돼요.", "Stage status and rework arcs appear once tasks run."),
    iterationPrefix: tr("회차", "Round"),
    reworkTotalSuffix: tr("회 회귀", "reworks"),
    statusQueued: tr("대기", "Queued"),
    statusRunning: tr("실행 중", "Running"),
    statusDone: tr("완료", "Done"),
    statusFailed: tr("막힘·실패", "Held / Failed"),
    backTo: "→",
    timesSuffix: tr("회", "x"),
    possiblePath: tr("예비 경로", " standby"),
    reasonsTitle: tr("재작업·보류 사유", "Rework & hold reasons"),
    noReasons: tr("기록된 상세 사유가 없어요.", "No detailed reasons recorded."),
    toolsTitle: tr("연결 도구", "Tools"),
    artifactsTitle: tr("단계 산출물", "Artifacts"),
    closeDetail: tr("상세 닫기", "Close detail"),
    stepTime: tr("소요 시간", "Elapsed"),
    stepTokens: tr("토큰", "Tokens"),
    stepModel: tr("모델", "Model"),
    stepRuns: tr("실행 횟수", "Runs"),
    kindScreenshot: tr("화면", "Screenshot"),
    kindLog: tr("로그", "Log"),
    statusPass: tr("통과", "Pass"),
    statusFail: tr("실패", "Fail"),
    reworkListTitle: tr("역방향 회귀 경로", "Backward rework arcs"),
  };
}

function buildPetriLabels(tr: Tr): Partial<PetriNetLabels> {
  return {
    defaultName: tr("병렬 합류 게이트 넷", "Parallel join & gate net"),
    empty: tr("표시할 선행 의존성·게이트 노드가 없어요.", "No dependency places or transitions to show."),
    pause: tr("일시정지", "Pause"),
    resume: tr("재생", "Resume"),
    reset: tr("초기화", "Reset"),
    fire: tr("전이 시뮬레이션", "Simulate fire"),
    approve: tr("전이 시뮬레이션", "Simulate fire"),
    close: tr("상세 닫기", "Close detail"),
    inputsHeading: tr("선행 입력 장소", "Required predecessor places"),
    outputsHeading: tr("생성 완료 장소", "Produced completion places"),
    tokensUnit: (count) => tr(`토큰 ${count}개`, `${count} token${count === 1 ? "" : "s"}`),
    inputsReady: (ready, total) => tr(`${ready}/${total} 충족`, `${ready}/${total} ready`),
    state: {
      waiting: tr("선행 대기", "Waiting"),
      ready: tr("착수 가능", "Ready"),
      approval: tr("승인 대기", "Awaiting gate"),
      working: tr("실행 중", "Working"),
      fired: tr("완료됨", "Completed"),
    },
  };
}

export default function CampaignLoopPetriSection({
  campaign,
  tasks,
  tr,
  defaultMode = "loop",
  forcedMode,
}: {
  campaign?: Campaign;
  tasks: readonly CampaignTaskWithDeps[];
  tr: Tr;
  defaultMode?: CampaignLoopPetriMode;
  forcedMode?: CampaignLoopPetriMode;
}) {
  const panelId = useId();
  const [innerMode, setMode] = useState<CampaignLoopPetriMode>(defaultMode);
  const mode = forcedMode ?? innerMode;

  const loopModel = useMemo(
    () => buildCampaignLoopModel(tasks, campaign, tr),
    [tasks, campaign, tr],
  );
  const petriModel = useMemo(
    () => buildCampaignPetriModel(tasks, campaign, tr),
    [tasks, campaign, tr],
  );
  const loopLabels = useMemo(() => buildLoopLabels(tr), [tr]);
  const petriLabels = useMemo(() => buildPetriLabels(tr), [tr]);

  if (tasks.length === 0) return null;

  return (
    <section
      data-testid="campaign-loop-petri-section"
      aria-label={tr("재작업 루프 및 병렬 합류 게이트", "Rework loop and parallel join gates")}
      className="grid min-w-0 grid-cols-1 gap-3"
    >
      {!forcedMode ? (
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
        <div className="min-w-0 max-w-full" style={TOUCH_SEGMENT_STYLE}>
          <SegmentedControl<CampaignLoopPetriMode>
            kind="tabs"
            size="lg"
            className="[&_button]:min-h-11"
            aria-label={tr("고급 흐름 보기 전환", "Switch advanced flow view")}
            value={mode}
            onChange={setMode}
            options={[
              {
                value: "loop",
                label: tr("재작업 루프", "Rework loop"),
                count: loopModel.reworkTotal ?? undefined,
                controls: `${panelId}-panel`,
              },
              {
                value: "petri",
                label: tr("합류 게이트", "Join gates"),
                count: petriModel.transitions.length,
                controls: `${panelId}-panel`,
              },
            ]}
          />
        </div>
        {mode === "petri" && petriModel.clampedCount > 0 && (
          <span
            data-testid="campaign-petri-clamp-note"
            className="text-xs text-[var(--fg-muted)]"
          >
            {tr(
              `주요 노드 ${MAX_PETRI_NODES}개 표시 · 외 ${petriModel.clampedCount}개 생략`,
              `Showing ${MAX_PETRI_NODES} key tasks · ${petriModel.clampedCount} omitted`,
            )}
          </span>
        )}
      </div>
      ) : (mode === "petri" && petriModel.clampedCount > 0 ? (
        <div className="flex justify-end">
          <span data-testid="campaign-petri-clamp-note" className="text-xs text-[var(--fg-muted)]">
            {tr(
              `주요 노드 ${MAX_PETRI_NODES}개 표시 · 외 ${petriModel.clampedCount}개 생략`,
              `Showing ${MAX_PETRI_NODES} key tasks · ${petriModel.clampedCount} omitted`,
            )}
          </span>
        </div>
      ) : null)}

      <div id={`${panelId}-panel`} role="tabpanel" className="min-w-0 overflow-x-auto">
        {mode === "loop" ? (
          <div data-testid="campaign-agent-loop-view" className="min-w-0">
            <AgentLoop
              title={campaign?.title ?? tr("캠페인 재작업 루프", "Campaign rework loop")}
              subtitle={loopModel.ledgerSummary
                ? tr(`전체 작업 ${tasks.length}개 · ${loopModel.ledgerSummary}`, `${tasks.length} tasks · ${loopModel.ledgerSummary}`)
                : tr(`전체 작업 ${tasks.length}개 · 회귀 ${loopModel.reworkTotal}건`, `${tasks.length} tasks · ${loopModel.reworkTotal} rework transitions`)}
              steps={loopModel.steps}
              loops={loopModel.loops}
              iteration={loopModel.iteration}
              labels={loopLabels}
            />
          </div>
        ) : (
          <div data-testid="campaign-petri-net-view" className="min-w-0">
            <PetriNet
              name={
                campaign?.title
                  ? `${campaign.title} · ${tr("합류 게이트", "Join gates")}`
                  : tr("병렬 합류 게이트 넷", "Parallel join & gate net")
              }
              places={petriModel.places}
              transitions={petriModel.transitions}
              loop={false}
              readOnly
              labels={petriLabels}
            />
          </div>
        )}
      </div>
    </section>
  );
}
