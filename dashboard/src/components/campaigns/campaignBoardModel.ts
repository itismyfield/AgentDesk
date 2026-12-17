import type { CampaignNode, CampaignNodeLive, CampaignNodeStatus } from "../../api/campaigns";
import type { TaskView } from "./CampaignOverview";
import { legacyTask } from "./campaignOverviewModel";
import { LABELS } from "./campaignPresentation";

type Label = [string, string];
export interface BoardCard { task: TaskView; line: string | null; chip: CampaignNodeStatus }
export interface BoardColumn { key: string; label: Label; done: boolean; cards: BoardCard[] }

// A ledger keeps only a status per task; its free-text stage stays a sentence inside the card.
const LEDGER_COLUMNS: CampaignNodeStatus[] = ["pending", "running", "blocked", "failed", "completed", "skipped"];
// The ledger schema allows these two, but they get a column only when a task holds them.
const LEDGER_OPTIONAL = new Set<string>(["blocked", "failed"]);
const LEDGER_DONE = new Set<string>(["completed", "skipped"]);

const time = (task: TaskView) => Date.parse(task.updatedAt ?? "") || 0;
const rank = (task: TaskView) => task.gate ? 0 : task.status === "failed" ? 1 : task.attention ? 2 : task.status === "running" ? 3 : 4;
const byUrgency = (a: BoardCard, b: BoardCard) => rank(a.task) - rank(b.task) || time(b.task) - time(a.task);

/** Columns and chips read the ledger's own status (a running task with a blocker still says running); live work only adds its mark. */
export function legacyBoard(nodes: CampaignNode[], live?: Record<string, CampaignNodeLive>): BoardColumn[] {
  const tasks: TaskView[] = nodes.map((node) => ({ ...legacyTask(node), live: live?.[node.id] }));
  return LEDGER_COLUMNS.map((status) => ({
    key: status, label: LABELS[status], done: LEDGER_DONE.has(status),
    cards: tasks.filter((task) => task.status === status).map((task) => ({ task, line: task.stage || null, chip: task.status })).sort(byUrgency),
  })).filter((column) => column.cards.length > 0 || !LEDGER_OPTIONAL.has(column.key));
}
