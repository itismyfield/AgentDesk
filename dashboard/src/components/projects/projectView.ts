import type { ProjectRunOutcome } from "../../api/generated/dashboardResponses";
import type { Project, ProjectItem, ProjectItemDetail, TaskState } from "../../api/projects";
import { plainLine } from "../../lib/plainLine";
import type { Agent } from "../../types";
import { dayLabel, seoulDate, seoulTime } from "../../lib/seoulTime";
import type { DotTone } from "../common/KitPrimitives";
import { decisionPath } from "../decisions/decisionModel";
import { DONE_STAGE, TODO_STAGE } from "./projectQueries";

export type Tr = (ko: string, en: string) => string;
export type ProjectView = "board" | "list" | "order" | "timeline" | "pipeline";
export type BoardStage = NonNullable<Project["board"]>[number];

export const PROJECTS_PATH = "/projects";

export function projectPath(id: string, item?: string): string {
  return `${PROJECTS_PATH}?${new URLSearchParams({ id, ...(item && { item }) })}`;
}

export function timelineSearch(params: URLSearchParams, place: { ws: string } | { id: string; focus?: string }) {
  const next = new URLSearchParams({ view: "timeline", ...place });
  for (const key of ["range", "end"]) {
    const value = params.get(key);
    if (value) next.set(key, value);
  }
  return next;
}

const unconfirmed = ({ counts, controls }: Project) => !!controls?.unknown && counts.done === counts.total;
export const isOpenProject = (project: Project) => !project.counts.total || project.counts.done < project.counts.total || unconfirmed(project);

type StateLabel = { tone: DotTone; text: string };

export function projectState(project: Project, tr: Tr): StateLabel {
  const { status, control, counts } = project;
  const running = status === "active" && control === "running";
  if (status === "archived") return { tone: "neutral", text: tr("보관됨", "Archived") };
  if (unconfirmed(project)) return { tone: "warn", text: tr("확인 불가", "Unknown") };
  if (!isOpenProject(project)) return { tone: "ok", text: tr("끝남", "Done") };
  const text = control === "stopped" ? tr("멈춤", "Stopped")
    : control === "stopping" ? tr("멈추는 중", "Stopping")
    : running && counts.active ? tr("진행 중", "Running")
    : running && counts.waiting ? tr("확인 필요", "Needs attention")
    : running && counts.pending ? tr("기다림", "Waiting")
    : tr("시작 전", "To start");
  return { tone: counts.waiting ? "warn" : running && counts.active ? "info" : "neutral", text };
}

export const progressOf = (project: Project) => (project.counts.total && !unconfirmed(project) ? project.counts.done / project.counts.total : 0);

export function countsLine(project: Project, tr: Tr, brief = false): string {
  const { counts } = project;
  return [
    !unconfirmed(project) && tr(`${counts.total}개 중 ${counts.done}개 끝남`, `${counts.done} of ${counts.total} done`),
    counts.waiting > 0 && tr(`확인 필요 ${counts.waiting}`, `${counts.waiting} need attention`),
    counts.active > 0 && tr(`진행 중 ${counts.active}`, `${counts.active} running`),
    counts.pending > 0 && tr(`기다림 ${counts.pending}`, `${counts.pending} waiting`),
    counts.todo > 0 && tr(`시작 전 ${counts.todo}`, `${counts.todo} to start`),
  ].filter(Boolean).slice(0, brief ? 1 : undefined).join(" · ");
}

export const itemNumber = (item: Pick<ProjectItem, "issue">) => (item.issue ? `#${item.issue.number}` : null);
export const taskName = ({ number, title }: Pick<TaskState, "number" | "title">) => (number ? `#${number}` : plainLine(title));
export const isFinished = (item: Pick<ProjectItem, "board_stage">) => item.board_stage === DONE_STAGE;
export const personWait = ({ waiting }: Pick<ProjectItem, "waiting">) => (waiting?.reason === "agent_question" ? null : waiting);
export const needsAttention = (item: Pick<ProjectItem, "waiting">) => Boolean(personWait(item));
const PENDING_TEXTS: Record<string, [ko: string, en: string]> = {
  seat: ["시작할 자리가 나기를 기다려요", "Waiting for a slot to start"],
  resource: ["자원을 쓰는 다른 일감이 끝나기를 기다려요", "Waiting for another item to release the resource"],
  agent_runs_full: ["시작할 자리가 나기를 기다려요", "Waiting for a slot to start"],
  node_strained: ["컴퓨터의 메모리에 여유가 나기를 기다려요", "Waiting for free memory on a computer"],
  provider_login: ["다시 로그인해야 해요.\n이 단계를 실행할 컴퓨터에서 AI 계정에 로그인해 주세요.", "Sign in again.\nSign in to the AI account on the computer that runs this stage."],
  provider_limited: ["AI 사용 한도가 풀리기를 기다려요", "Waiting for the AI usage limit to reset"],
  provider_paused: ["AI 서비스가 멈춰 있어요. 서비스의 일시 정지 설정을 확인해 주세요", "The AI service is paused. Check its pause setting"],
  judge_not_evaluated: ["판정자의 평가 기록이 부족해요. 현재 모델의 평가 표본을 확인하고 부족한 표본을 등록해 주세요", "The reviewer needs more evaluation records. Check the current model's samples and add the missing ones"],
  only_makers_left: ["작업자와 다른 판정자를 추가해 주세요", "Add a reviewer other than the one who did the work"],
  not_asked: ["평가 대상으로 지정한 에이전트를 기다려요", "Waiting for the agent chosen for evaluation"],
  no_candidate: ["맡을 에이전트가 없어요. 이 단계의 후보와 역할 설정을 확인해 주세요", "No agent can take this. Check the candidates and roles for this stage"],
  file_conflict: ["같은 파일을 고치는 일감이 끝나기를 기다려요", "Waiting for an item that edits the same files"],
  repeat_reason: ["배포한 고침이 같은 완료 기준을 못 채웠어요. 앞 고침이 왜 못 막았는지 일감 input의 repeat_reason에 적어 주세요", "The deployed fix missed the same criterion. Explain why in repeat_reason of the item input"],
  repeat_design: ["같은 완료 기준을 두 번 고쳐 배포했어요. 설계 단계를 다시 하고 다른 AI의 검토를 받아야 구현해요", "Two deployed fixes missed the same criterion. Redo the design and have another AI review it first"],
  judging: ["다른 판정이 끝나기를 기다려요", "Waiting for another verdict"],
  retry_after: ["오류가 나서 잠시 뒤 다시 해요", "Something went wrong. Retrying shortly"],
  needs: ["앞선 일감을 기다려요", "Waiting for earlier items"],
  budget: ["예산이 정해지기를 기다려요", "Waiting for a budget"],
  hold_condition: ["보류 조건이 풀리기를 기다려요", "Waiting for the hold condition to clear"],
  hold_impossible: ["보류 조건을 충족할 수 없어요. 조건을 바꾸거나 보류를 풀어 주세요", "The hold condition can't be met. Change it or release the hold"],
  workspace_missing: ["작업 공간 설정이 없어요. 프로젝트의 작업 공간을 다시 연결해 주세요", "The workspace is missing. Reconnect the project's workspace"],
  paused_build_nodes: ["빌드 컴퓨터를 멈춰 두었어요. 일시 정지 설정을 확인해 주세요", "The build computers are paused. Check the pause setting"],
  no_node: ["실행을 확인할 수 없어요. 작업 컴퓨터의 연결과 허용 목록, 자원과 봇 채널 연결을 확인해 주세요", "Can't confirm the run. Check the computer's connection, allow list, resources and bot channel"],
  repo_unmapped: ["저장소를 열 수 없어요. 저장소 연결과 경로를 확인해 주세요", "Can't open the repository. Check its connection and path"],
  stuck: ["이어서 할 일을 찾지 못했어요. 남은 단계의 시작 조건을 확인해 주세요", "Found nothing to do next. Check the start conditions of the remaining stages"],
  unposted: ["결정 요청이 세 번 이상 실패했어요. 담당자와 채널 연결을 확인하고 결정을 제출해 주세요", "The decision request failed three or more times. Check the assignee and channel, then submit the decision"],
  user_reply: ["사용자의 답변을 기다려요", "Waiting for your reply"],
  deploy: ["배포를 기다려요", "Waiting for deployment"],
  planned: ["프로젝트를 켜면 시작해요", "Starts when you turn on the project"],
  stopped: ["프로젝트를 다시 켜면 이어서 해요", "Continues when you turn the project back on"],
  review: ["담당 에이전트의 판단을 기다려요", "Waiting for the assigned agent's decision"],
  unknown: ["실행이 살아 있는지 확인하지 못했어요", "Couldn't confirm the run is still alive"],
  asking: ["이어서 할 차례를 기다려요", "Waiting for its turn to continue"],
};

export function pendingText({ reason, text }: NonNullable<ProjectItem["pending"]>, tr: Tr) {
  const fixed = PENDING_TEXTS[reason];
  return fixed?.[0] === text ? tr(...fixed) : text;
}

export function waitingLine(item: Pick<ProjectItem, "waiting" | "pending">, tr: Tr) {
  const waiting = personWait(item);
  return waiting ? plainLine(waiting.text) : item.pending && pendingText(item.pending, tr);
}

export function stageName(board: Project["board"], id: string, tr: Tr) {
  if (id === TODO_STAGE) return tr("시작 전", "To start");
  if (id === DONE_STAGE) return tr("끝남", "Done");
  return board?.find((stage) => stage.id === id)?.name ?? id;
}

export const waitingPath = (project: string, item: ProjectItem) =>
  item.waiting?.decision_request_id ? decisionPath(item.waiting.decision_request_id) : projectPath(project, item.id);

const PHASE_LABELS: Record<string, [DotTone, string, string]> = {
  making: ["info", "만드는 중", "Implementing"],
  designing: ["info", "설계 중", "Designing"],
  reviewing: ["info", "리뷰 중", "In review"],
  checking: ["info", "자동 검사 중", "Checking"],
  merging: ["info", "머지하는 중", "Merging"],
  landing: ["info", "PR 여는 중", "Opening PR"],
  deploy: ["neutral", "배포 기다림", "Awaiting deployment"],
  verifying: ["info", "배포 뒤 확인 중", "Verifying deployment"],
  closing: ["info", "이슈 닫는 중", "Closing issue"],
  seat: ["neutral", "자리 기다림", "Waiting for a slot"],
  resource: ["neutral", "자원 기다림", "Waiting for a resource"],
  file_conflict: ["neutral", "앞선 일감 기다림", "Waiting for another item"],
  repeat_reason: ["warn", "앞 고침이 못 막은 까닭 기다림", "Awaiting why the last fix failed"],
  repeat_design: ["warn", "새 설계 기다림", "Awaiting a new design"],
  repo_unmapped: ["neutral", "저장소 설정 기다림", "Waiting for repository configuration"],
  no_node: ["neutral", "컴퓨터 기다림", "Waiting for a computer"],
  node_strained: ["neutral", "컴퓨터 여유 기다림", "Waiting for computer capacity"],
  paused_build_nodes: ["neutral", "컴퓨터 재개 기다림", "Waiting for a computer"],
  budget: ["warn", "예산 확인 기다림", "Awaiting budget"],
  retry_after: ["neutral", "재시도 기다림", "Awaiting retry"],
  provider_limited: ["neutral", "사용 한도 회복 기다림", "Waiting for quota"],
  provider_paused: ["neutral", "서비스 재개 기다림", "Waiting for service"],
  judging: ["neutral", "판정 기다림", "Waiting for verdict"],
  needs: ["neutral", "앞선 일감 기다림", "Waiting for dependencies"],
  result: ["neutral", "시험 결과 기다림", "Waiting for test results"],
  user_reply: ["warn", "사용자 답변 기다림", "Waiting for your reply"],
  approval: ["warn", "확인 기다림", "Awaiting approval"],
  asking: ["warn", "확인 기다림", "Awaiting confirmation"],
  review: ["neutral", "담당자 확인 기다림", "Waiting for agent"],
  hold: ["warn", "보류 중", "On hold"],
  unknown: ["warn", "확인 불가", "Unknown"],
  stuck: ["warn", "진행 불가", "Cannot proceed"],
  planned: ["neutral", "시작 기다림", "Awaiting start"],
  stopped: ["neutral", "재개 기다림", "Awaiting restart"],
  draft: ["neutral", "준비 안 됨", "Not ready"],
  done: ["ok", "끝남", "Done"],
  cancelled: ["neutral", "취소됨", "Cancelled"],
  user_stopped: ["neutral", "사용자가 멈춤", "Stopped by user"],
  failed: ["err", "실패", "Failed"],
};

export function itemState({ phases, status }: Pick<ProjectItem, "phases" | "status">, tr: Tr): StateLabel {
  const labels = phases.map(({ kind, round, stage }): StateLabel => {
    if (status === "ready" && kind === "seat") return { tone: "neutral", text: tr("준비됨 · 배정 기다림", "Ready · awaiting assignment") };
    if (kind === "fixing") return { tone: "info", text: tr(`고치는 중 (${round}번째)`, `Fixing (round ${round})`) };
    if (kind === "running") return { tone: "info", text: tr(`${stage} 진행 중`, `Running ${stage}`) };
    const label = PHASE_LABELS[kind];
    return label ? { tone: label[0], text: tr(label[1], label[2]) } : { tone: "neutral", text: tr("차례 기다림", "Waiting") };
  });
  return { tone: labels[0].tone, text: [...new Set(labels.map(({ text }) => text))].join(" · ") };
}

const UNSETTLED = ["reserved", "consumed", "started", "unknown", "needs_decision"];

export function hasStoppedRun(detail?: Pick<ProjectItemDetail, "stages">): boolean {
  return Boolean(detail?.stages.some((stage) => String(stage.state) === "stopped"));
}

export function nextStep({ project, item, detail, unread, isKo, tr }: {
  project: Project; item: ProjectItem; detail?: ProjectItemDetail; unread: string; isKo: boolean; tr: Tr;
}): string {
  const { status, pending } = item;
  const waiting = personWait(item);
  if (status === "done" || status === "cancelled" || item.phases.some((phase) => phase.kind === "user_stopped")) return tr("더 할 일이 없어요", "Nothing left to do");
  if (pending?.reason === "unknown" || item.phases.some(phase => phase.kind === "unknown")) return tr("실행 상태를 확인해야 해요", "Check the run status");
  if (status === "failed") {
    const task = project.status !== "archived" ? project.controls?.tasks.find((entry) => entry.id === item.id) : undefined;
    if (!task) return tr("다시 할지 취소할지 에이전트에게 알려 주세요", "Tell an agent whether to retry or cancel");
    if (task.retryable) return tr("재시도 준비 뒤 프로젝트를 재개하거나 일감을 취소할 수 있어요", "Prepare a retry and resume the project, or cancel this item");
    if (hasStoppedRun(detail)) {
      return project.control === "running"
        ? tr("일감을 취소하거나 프로젝트를 멈춘 뒤 다시 시도할 수 있어요", "Cancel this item, or stop the project to retry")
        : tr("프로젝트가 멈춘 뒤 다시 시도하거나 취소할 수 있어요", "Wait for the project to stop, then retry or cancel");
    }
    return tr("일감을 취소하거나 에이전트에게 다음 조치를 맡겨 주세요", "Cancel this item or ask an agent what to do next");
  }
  if (waiting?.decision_request_id) return tr("답을 고르면 이어서 해요", "Continues once you answer");
  if (pending?.reason === "user_reply") return tr("답변을 받으면 이어서 해요", "Continues when you reply");
  if (waiting) {
    const condition = waiting.condition;
    if (condition && typeof condition === "object" && !Array.isArray(condition)
      && condition.kind === "issue_closed" && typeof condition.repo === "string" && typeof condition.issue_number === "number") {
      const issue = `${condition.repo}#${condition.issue_number}`;
      return tr(`${issue}가 닫히면 이어서 해요`, `Continues once ${issue} closes`);
    }
    const { at } = (condition ?? {}) as { at?: string };
    const when = at && [dayLabel(seoulDate(at), isKo), seoulTime(at)].join(" ");
    return when ? tr(`${when}부터 이어서 해요`, `Continues from ${when}`) : tr("조건이 풀리면 이어서 해요", "Continues once its condition is met");
  }
  if (status === "draft") {
    return !detail ? tr("완료 기준과 우선순위가 있어야 시작해요", "Starts once it has criteria and a priority")
      : detail.acceptance.length ? tr("우선순위를 정하면 시작해요", "Starts once it has a priority")
      : tr("완료 기준을 적으면 시작해요", "Starts once it has criteria");
  }
  const name = (id: string) => stageName(project.board, id, tr);
  if (pending && pending.reason !== "result") return name(pending.stage ?? item.board_stage);
  if (!detail) return unread;
  const active = new Set(item.phases.map((phase) => phase.stage));
  const next = detail.stages.find((stage) => !active.has(stage.id) && !["passed", "skipped"].includes(String(stage.state)));
  return next ? name(next.id) : tr("끝남", "Done");
}

const STAGE_LABELS: Record<string, [DotTone, string, string]> = {
  passed: ["ok", "통과", "Passed"],
  skipped: ["neutral", "건너뜀", "Skipped"],
  cancelled: ["neutral", "취소됨", "Cancelled"],
  reserved: ["neutral", "기다림", "Waiting"],
  consumed: ["info", "진행 중", "Running"],
  started: ["info", "진행 중", "Running"],
  unknown: ["warn", "확인 불가", "Unknown"],
  needs_decision: ["warn", "결정 대기", "Awaiting a decision"],
  rejected: ["warn", "돌려보냄", "Sent back"],
  failed: ["err", "통과 못 함", "Did not pass"],
  errored: ["err", "오류", "Error"],
  stopped: ["neutral", "멈춤", "Stopped"],
  superseded: ["neutral", "다른 실행으로 대체됨", "Superseded"],
  not_started: ["neutral", "시작하지 않음", "Did not start"],
  not_skipped: ["neutral", "건너뛰지 않음", "Not skipped"],
  granted: ["ok", "승인됨", "Approved"],
};

export function runOutcome(outcome: ProjectRunOutcome, tr: Tr) {
  const [, ko, en] = STAGE_LABELS[outcome] ?? STAGE_LABELS.unknown;
  return tr(ko, en);
}

export function stageState(stage: ProjectItemDetail["stages"][number], { status, phases }: ProjectItem, tr: Tr): StateLabel {
  const over = status === "done" || status === "cancelled";
  const state = String(stage.state);
  if (over && UNSETTLED.includes(state)) return { tone: "neutral", text: tr("멈추는 중", "Stopping") };
  const active = phases.find((phase) => phase.stage === stage.id);
  if (active && UNSETTLED.includes(state)) return itemState({ status, phases: [active] }, tr);
  if (state === "passed" && stage.attempt > 1) {
    const count = ["", "한", "두", "세", "네", "다섯", "여섯", "일곱", "여덟", "아홉", "열"][stage.attempt] ?? stage.attempt;
    return { tone: "ok", text: tr(`${count} 번 만에 통과`, `Passed after ${stage.attempt} attempts`) };
  }
  const label = STAGE_LABELS[state] ?? (over ? STAGE_LABELS.stopped : ["neutral", "시작 전", "To start"]);
  return { tone: label[0], text: tr(label[1], label[2]) };
}

const FENCE = /^(#{1,6}[ \t].*\n)?(`{3,}|~{3,})(.*)\n([\s\S]*?)^\2[`~]*[ \t]*$/gm;

export function readableBody(body: string): string {
  const code: string[] = [];
  return body.replace(/\r\n/g, "\n")
    .replace(FENCE, (block, heading, _fence, kind, text) => {
      if (!heading || kind !== "text") return `\uE000${code.push(block) - 1}\uE000`;
      return heading.includes("옮기기 전 본문") ? "" : heading + text;
    })
    .replace(/^<!--\s*(adk-[\w-]+):start\s*-->[\s\S]*?^<!--\s*\1:end\s*-->[ \t]*\n?/gm, "")
    .replace(/^<!--[\s\S]*?-->[ \t]*\n?/gm, "")
    .replace(/<details[^>]*>\s*<summary>.*?<\/summary>\s*<\/details>/gi, "")
    .replace(/[ \t]*<summary>(.*?)<\/summary>[ \t]*/gi, "\n## $1\n")
    .replace(/^[ \t]*<\/?details[^>]*>[ \t]*/gim, "\n")
    .replace(/\uE000(\d+)\uE000/g, (_, index) => code[Number(index)]).trim();
}

const ASKED = /^>[ \t]*\*\*내 부탁\*\*[ \t]*[\d-]*[ \t]*—[ \t]*(\S.*)/;

export function leadLine(body: string, title: string): string | null {
  const [first, ...rest] = readableBody(body).split("\n");
  const lead = (ASKED.exec(first)?.[1] ?? (rest.includes("## 왜 하나요") && /^[^\s#>|`~-]/.test(first) ? first : "")).trim();
  return lead && lead !== title.trim() ? plainLine(lead) : null;
}

export const newestStageFirst = (a: ProjectItem, b: ProjectItem) =>
  Number(needsAttention(b)) - Number(needsAttention(a)) || b.stage_entered_at.localeCompare(a.stage_entered_at);

export function findItems(items: ProjectItem[], query: string, agents?: ReadonlyArray<Pick<Agent, "id" | "name" | "name_ko">> | null): ProjectItem[] {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return items;
  const names = new Map(agents?.map((agent) => [agent.id, `${agent.name} ${agent.name_ko}`]));
  return items.filter((item) => {
    const text = [item.id, itemNumber(item), item.title, plainLine(item.title), item.agent?.id, names.get(item.agent?.id ?? ""), ...item.labels].filter(Boolean).join(" ").toLowerCase();
    return words.every((word) => text.includes(word));
  });
}
