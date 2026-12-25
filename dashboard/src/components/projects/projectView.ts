import type { Project, ProjectItem } from "../../api/projects";
import type { DotTone } from "../common/KitPrimitives";
import { decisionPath } from "../decisions/decisionModel";
import { DONE_STAGE } from "./projectQueries";

export type Tr = (ko: string, en: string) => string;
export type ProjectView = "board" | "list" | "pipeline";
export type BoardStage = NonNullable<Project["board"]>[number];

export const PROJECTS_PATH = "/projects";

export function projectPath(id: string, item?: string): string {
  return `${PROJECTS_PATH}?${new URLSearchParams({ id, ...(item && { item }) })}`;
}

export const isOpenProject = (project: Project) => project.counts.todo + project.counts.active > 0 || project.counts.total === 0;

export function projectTone(project: Pick<Project, "status" | "control" | "counts">): DotTone {
  if (project.counts.waiting > 0) return "warn";
  if (project.control !== "running" || project.status !== "active") return "neutral";
  return project.counts.active > 0 ? "info" : "ok";
}

export function projectStatusLabel({ status, control }: Pick<Project, "status" | "control">, tr: Tr): string {
  if (status === "archived") return tr("보관됨", "Archived");
  if (control === "stopped") return tr("멈춤", "Stopped");
  if (control === "stopping") return tr("멈추는 중", "Stopping");
  return status === "active" ? tr("진행 중", "Active") : tr("준비됨", "Planned");
}

export const progressOf = ({ counts }: Pick<Project, "counts">) => (counts.total ? counts.done / counts.total : 0);
export const percent = (ratio: number) => Math.floor(ratio * 100);

export function countsLine({ counts }: Pick<Project, "counts">, tr: Tr): string {
  return [
    tr(`진행 ${counts.active}`, `${counts.active} active`),
    tr(`시작 전 ${counts.todo}`, `${counts.todo} to start`),
    counts.waiting > 0 && tr(`확인 필요 ${counts.waiting}`, `${counts.waiting} need attention`),
    tr(`끝남 ${counts.done}`, `${counts.done} done`),
  ].filter(Boolean).join(" · ");
}

export const itemNumber = (item: Pick<ProjectItem, "id" | "issue">) => (item.issue ? `#${item.issue.number}` : item.id);
export const isFinished = (item: Pick<ProjectItem, "board_stage">) => item.board_stage === DONE_STAGE;
export const needsAttention = (item: Pick<ProjectItem, "waiting" | "status">) => Boolean(item.waiting) || item.status === "failed" || item.status === "needs_decision";

export const waitingPath = (project: string, item: ProjectItem) =>
  item.waiting?.decision_request_id ? decisionPath(item.waiting.decision_request_id) : projectPath(project, item.id);

export function itemState(item: ProjectItem, tr: Tr): { tone: DotTone; text: string } | null {
  if (item.waiting?.decision_request_id || item.status === "needs_decision") return { tone: "warn", text: tr("결정 대기", "Awaiting a decision") };
  if (item.waiting?.reason === "failed" || item.status === "failed") return { tone: "err", text: tr("실패", "Failed") };
  if (item.waiting) return { tone: "warn", text: item.waiting.reason === "blocked" ? tr("막힘", "Blocked") : tr("확인 필요", "Needs attention") };
  if (item.status === "cancelled") return { tone: "neutral", text: tr("취소됨", "Cancelled") };
  if (item.agent?.working) return { tone: "info", text: tr("작업 중", "Working") };
  if (item.status === "running") return { tone: "info", text: tr("진행 중", "Running") };
  return null;
}

export const newestStageFirst = (a: ProjectItem, b: ProjectItem) =>
  Number(needsAttention(b)) - Number(needsAttention(a)) || b.stage_entered_at.localeCompare(a.stage_entered_at);

export function findItems(items: ProjectItem[], query: string): ProjectItem[] {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return items;
  return items.filter((item) => {
    const text = [item.id, itemNumber(item), item.title, item.agent?.id, ...item.labels].filter(Boolean).join(" ").toLowerCase();
    return words.every((word) => text.includes(word));
  });
}
