import type { Project, ProjectItem, ProjectItemDetail, TaskState } from "../../api/projects";
import { formatRelativeTime } from "../../app/shellFormatting";
import { plainLine } from "../../lib/plainLine";
import { dayLabel, seoulDate, seoulTime } from "../../lib/seoulTime";
import type { DotTone } from "../common/KitPrimitives";
import { decisionPath } from "../decisions/decisionModel";
import { DONE_STAGE, TODO_STAGE } from "./projectQueries";

export type Tr = (ko: string, en: string) => string;
export type ProjectView = "board" | "list" | "timeline" | "pipeline";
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

export const isOpenProject = ({ counts }: Project) => counts.done < counts.total || counts.total === 0;

type StateLabel = { tone: DotTone; text: string };

export function projectState({ status, control, counts }: Project, tr: Tr): StateLabel {
  const running = status === "active" && control === "running";
  if (status === "archived") return { tone: "neutral", text: tr("보관됨", "Archived") };
  if (counts.total > 0 && counts.done === counts.total) return { tone: "ok", text: tr("끝남", "Done") };
  const text = control === "stopped" ? tr("멈춤", "Stopped")
    : control === "stopping" ? tr("멈추는 중", "Stopping")
    : running && counts.active ? tr("진행 중", "Running")
    : running && counts.waiting ? tr("확인 필요", "Needs attention")
    : running && counts.pending ? tr("기다림", "Waiting")
    : tr("시작 전", "To start");
  return { tone: counts.waiting ? "warn" : running && counts.active ? "info" : "neutral", text };
}

export const progressOf = ({ counts }: Project) => (counts.total ? counts.done / counts.total : 0);

export function countsLine({ counts }: Pick<Project, "counts">, tr: Tr): string {
  return [
    tr(`${counts.total}개 중 ${counts.done}개 끝남`, `${counts.done} of ${counts.total} done`),
    counts.waiting > 0 && tr(`확인 필요 ${counts.waiting}`, `${counts.waiting} need attention`),
    counts.active > 0 && tr(`진행 중 ${counts.active}`, `${counts.active} running`),
    counts.pending > 0 && tr(`기다림 ${counts.pending}`, `${counts.pending} waiting`),
    counts.todo > 0 && tr(`시작 전 ${counts.todo}`, `${counts.todo} to start`),
  ].filter(Boolean).join(" · ");
}

export const itemNumber = (item: Pick<ProjectItem, "issue">) => (item.issue ? `#${item.issue.number}` : null);
export const taskName = ({ number, title }: Pick<TaskState, "number" | "title">) => (number ? `#${number}` : plainLine(title));
export const cardName = (item: ProjectItem | undefined, id: string) => (item ? itemNumber(item) ?? plainLine(item.title) : plainLine(id));
export const isFinished = (item: Pick<ProjectItem, "board_stage">) => item.board_stage === DONE_STAGE;
export const personWait = ({ waiting }: Pick<ProjectItem, "waiting">) => (waiting?.reason === "agent_question" ? null : waiting);
export const needsAttention = (item: Pick<ProjectItem, "waiting">) => Boolean(personWait(item));
export function waitingLine(item: Pick<ProjectItem, "waiting" | "pending">) {
  const waiting = personWait(item);
  return waiting ? plainLine(waiting.text) : item.pending?.text;
}

export const waitingPath = (project: string, item: ProjectItem) =>
  item.waiting?.decision_request_id ? decisionPath(item.waiting.decision_request_id) : projectPath(project, item.id);

export function itemState(item: Pick<ProjectItem, "status" | "waiting" | "pending">, tr: Tr): StateLabel {
  const { status, pending } = item;
  const waiting = personWait(item);
  if (status === "done") return { tone: "ok", text: tr("끝남", "Done") };
  if (status === "cancelled") return { tone: "neutral", text: tr("취소됨", "Cancelled") };
  if (status === "failed") return { tone: "err", text: tr("실패", "Failed") };
  if (waiting) return { tone: "warn", text: waiting.decision_request_id ? tr("결정 대기", "Awaiting a decision") : tr("확인 필요", "Needs attention") };
  if (pending?.reason === "unknown") return { tone: "warn", text: tr("확인 불가", "Unknown") };
  if (pending?.reason === "stuck") return { tone: "warn", text: tr("진행 불가", "Cannot proceed") };
  if (pending) return { tone: "neutral", text: tr("기다림", "Waiting") };
  if (status === "draft") return { tone: "neutral", text: tr("준비 안 됨", "Not ready") };
  return { tone: "info", text: tr("진행 중", "Running") };
}

const UNSETTLED = ["reserved", "consumed", "started", "unknown", "needs_decision"];

function stepsOf(detail: ProjectItemDetail) {
  return [...new Set(detail.stages.map((stage) => stage.id))].map((id) => {
    const own = detail.stages.filter((stage) => stage.id === id);
    const states = own.map((stage) => String(stage.state));
    return {
      id,
      passed: states.every((state) => state === "passed" || state === "skipped"),
      running: states.some((state) => UNSETTLED.includes(state)),
      asked: states.includes("needs_decision"),
      attempt: Math.max(...own.map((stage) => stage.attempt)),
    };
  });
}

export function itemSteps({ project, item, detail, unread, isKo, tr }: {
  project: Project; item: ProjectItem; detail?: ProjectItemDetail; unread: string; isKo: boolean; tr: Tr;
}): { now: string; next: string } {
  const { status, pending, board_stage: column } = item;
  const waiting = personWait(item);
  const state = itemState(item, tr).text;
  const name = (id?: string | null) => project.board?.find((stage) => stage.id === id)?.name ?? id;
  const now = (...parts: Array<string | false | null | undefined>) => [state, ...parts].filter(Boolean).join(" · ");
  if (status === "done" || status === "cancelled") {
    return { now: now(formatRelativeTime(Date.parse(item.stage_entered_at), isKo)), next: tr("더 할 일이 없어요", "Nothing left to do") };
  }
  if (status === "failed") {
    return {
      now: now(column === TODO_STAGE ? tr("시작하기 전에 멈췄어요", "Stopped before it began") : tr(`${name(column)}에서 멈췄어요`, `Stopped at ${name(column)}`)),
      next: tr("다시 할지 취소할지 에이전트에게 알려 주세요", "Tell an agent whether to retry or cancel"),
    };
  }
  if (waiting && !waiting.decision_request_id) {
    const { at } = (waiting.condition ?? {}) as { at?: string };
    const when = at && [dayLabel(seoulDate(at), isKo), seoulTime(at)].join(" ");
    return {
      now: now(tr("보류했어요", "On hold")),
      next: when ? tr(`${when}부터 이어서 해요`, `Continues from ${when}`) : tr("조건이 풀리면 이어서 해요", "Continues once its condition is met"),
    };
  }
  if (status === "draft" && !waiting && !pending) {
    return {
      now: now(tr("아직 시작할 수 없어요", "Cannot start yet")),
      next: !detail ? tr("완료 기준과 우선순위가 있어야 시작해요", "Starts once it has criteria and a priority")
        : detail.acceptance.length ? tr("우선순위를 정하면 시작해요", "Starts once it has a priority")
        : tr("완료 기준을 적으면 시작해요", "Starts once it has criteria"),
    };
  }
  const steps = detail ? stepsOf(detail) : [];
  const ahead = steps.slice(Math.max(0, steps.findIndex((step) => step.id === column)));
  const current = (waiting && steps.find((step) => step.asked)) ?? steps.find((step) => step.id === pending?.stage)
    ?? ahead.find((step) => step.running) ?? ahead.find((step) => !step.passed);
  const after = ahead.find((step) => step !== current && !step.passed && !step.running);
  const place = current && tr(`${steps.length}단계 중 ${steps.indexOf(current) + 1}번째`, `stage ${steps.indexOf(current) + 1} of ${steps.length}`);
  const following = detail ? name(after?.id) ?? tr("끝남", "Done") : unread;
  if (waiting) return { now: now(name(current?.id), place), next: tr("답을 고르면 이어서 해요", "Continues once you answer") };
  if (pending) {
    const passing = pending.reason === "result" || pending.reason === "unknown";
    return { now: now(pending.text, column !== TODO_STAGE && place), next: passing ? following : name(current?.id) ?? following };
  }
  return { now: now(name(current?.id), place, current && current.attempt > 1 && tr(`${current.attempt}번째 시도`, `attempt ${current.attempt}`)), next: following };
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
};

export function stageState(stage: ProjectItemDetail["stages"][number], { status, waiting, pending }: ProjectItem, tr: Tr): StateLabel {
  const over = status === "done" || status === "cancelled";
  const state = String(stage.state);
  if (over && UNSETTLED.includes(state)) return { tone: "neutral", text: tr("멈추는 중", "Stopping") };
  const resting = state === "needs_decision" ? !waiting?.decision_request_id
    : pending?.stage === stage.id && (state === "consumed" || state === "started");
  const label = STAGE_LABELS[resting ? "reserved" : state] ?? (over ? STAGE_LABELS.stopped : ["neutral", "시작 전", "To start"]);
  return { tone: label[0], text: tr(label[1], label[2]) };
}

const FENCE = /^(`{3,}|~{3,})[^\n]*\n[\s\S]*?^\1[`~]*[ \t]*$/gm;

export function readableBody(body: string): string {
  const code: string[] = [];
  return body.replace(/\r\n/g, "\n")
    .replace(FENCE, (block) => `\uE000${code.push(block) - 1}\uE000`)
    .replace(/^<!--\s*(adk-[\w-]+):start\s*-->[\s\S]*?^<!--\s*\1:end\s*-->[ \t]*\n?/gm, "")
    .replace(/^<!--[\s\S]*?-->[ \t]*\n?/gm, "")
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

export function findItems(items: ProjectItem[], query: string): ProjectItem[] {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return items;
  return items.filter((item) => {
    const text = [item.id, itemNumber(item), item.title, plainLine(item.title), item.agent?.id, ...item.labels].filter(Boolean).join(" ").toLowerCase();
    return words.every((word) => text.includes(word));
  });
}
