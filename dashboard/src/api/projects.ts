import { z } from "zod";
import { ApiRequestError, request } from "./httpClient";
import type * as Wire from "./generated/dashboardResponses";

export type Workspace = Wire.ProjectWorkspace;
export type Project = Wire.ProjectCard;
export type ProjectItem = Wire.ProjectItemCard;
export type ProjectItemDetail = Wire.ProjectItemResponse["item"];
export type Pipeline = Wire.PipelineRevision;
export type SharedUse = Wire.PipelineUse;
export type DashboardUser = Wire.DashboardUser;

const QUIET = { suppressErrorToast: true } as const;
const PAGE = "200";
const DONE_PAGE = "50";
const at = (id: string) => `/api/projects/${encodeURIComponent(id)}`;

async function everyPage<T>(read: (cursor: string | null) => Promise<{ rows: T[]; next: string | null }>): Promise<T[]> {
  const rows: T[] = [];
  let cursor: string | null = null;
  do {
    const page = await read(cursor);
    rows.push(...page.rows);
    cursor = page.next;
  } while (cursor);
  return rows;
}

export const listWorkspaces = async (signal?: AbortSignal) =>
  (await request("/api/workspaces", { ...QUIET, signal }, "ProjectWorkspacesResponse")).workspaces;

const savedDirs = z.object({ worktree_dirs: z.record(z.string(), z.string()) });

export const saveWorktreeDir = (workspace: string, node: string, dir: string | null) =>
  request(`/api/workspaces/${encodeURIComponent(workspace)}`, { ...QUIET, method: "PATCH", body: JSON.stringify({ worktree_dirs: { [node]: dir } }) }, savedDirs);

export const listUsers = async (signal?: AbortSignal) =>
  (await request("/api/users", { ...QUIET, signal }, "UserListResponse")).users;

export const createUser = (body: Pick<DashboardUser, "name" | "color"> & { discord_user_id: string }) =>
  request("/api/users", { ...QUIET, method: "POST", body: JSON.stringify(body) }, "UserResponse");

export const updateUser = (id: string, expected_revision: number, change: Partial<Pick<DashboardUser, "name" | "color">>) =>
  request(`/api/users/${encodeURIComponent(id)}`, { ...QUIET, method: "PATCH", body: JSON.stringify({ ...change, expected_revision }) }, "UserResponse");

export const listProjects = (signal?: AbortSignal) => everyPage(async (cursor) => {
  const query = new URLSearchParams({ limit: PAGE, ...(cursor && { cursor }) });
  const page = await request(`/api/projects?${query}`, { ...QUIET, signal }, "ProjectListResponse");
  return { rows: page.projects, next: page.next_cursor };
});

export const getProject = async (id: string) =>
  (await request(at(id), { ...QUIET, shareInflight: false }, "ProjectResponse")).project;

async function itemPage(id: string, filter: Record<string, string>, cursor: string | null, signal?: AbortSignal) {
  const query = new URLSearchParams({ ...filter, ...(cursor && { cursor }) });
  const page = await request(`${at(id)}/items?${query}`, { ...QUIET, signal }, "ProjectItemListResponse");
  return { rows: page.items, next: page.next_cursor };
}

export const listStageItems = (id: string, stage: string, signal?: AbortSignal) =>
  everyPage((cursor) => itemPage(id, { board_stage: stage, limit: PAGE }, cursor, signal));

export const listFinishedItems = (id: string, stage: string, cursor: string | null, signal?: AbortSignal) =>
  itemPage(id, { board_stage: stage, limit: DONE_PAGE }, cursor, signal);

export const listWaitingItems = (id: string, signal?: AbortSignal) =>
  everyPage((cursor) => itemPage(id, { waiting: "true", limit: PAGE }, cursor, signal));

export const getProjectItem = async (id: string, item: string) =>
  (await request(`${at(id)}/items/${encodeURIComponent(item)}`, { ...QUIET, shareInflight: false }, "ProjectItemResponse")).item;

export type Choice = { value: string; label: string; description: string };
export type Metric = Choice & { boolean: boolean; unit: string; zero?: string };
export type Action = Choice & { measures?: Metric[]; failures?: Choice[]; outputs?: Record<string, string> };
export type Candidate = { provider: string; model?: string; level?: string; lane?: string; agent?: string; effort?: string; rework?: boolean };
export type Role = Choice & { models: (Choice & { provider: string; by: Candidate })[] };
export type PipelineOptions = {
  actions: Action[];
  roles: Role[];
  stages: Choice[];
  failures: Choice[];
  operators: Choice[];
  booleans: Choice[];
};

export const getDraftPipelineOptions = (workspaceId: string, definition: unknown, signal?: AbortSignal) =>
  request("/api/projects/pipeline/options", {
    ...QUIET, method: "POST", body: JSON.stringify({ workspace_id: workspaceId, definition }), signal, maxRetries: 0,
  }, { parse: (value: unknown) => {
    const options = value as PipelineOptions;
    if (!options || ![options.actions, options.roles, options.stages, options.failures, options.operators, options.booleans].every(Array.isArray)) {
      throw new Error("Invalid pipeline options");
    }
    return options;
  } });

export async function getPipeline(id: string, signal?: AbortSignal) {
  const { pipeline, options, updates } = await request(`${at(id)}/pipeline`, { ...QUIET, signal }, "PipelineResponse");
  return { ...pipeline, options: options as PipelineOptions | undefined, updates };
}

export const listPipelineRevisions = async (id: string, signal?: AbortSignal) =>
  (await request(`${at(id)}/pipeline/revisions`, { ...QUIET, signal }, "PipelineRevisionsResponse")).revisions;

export const getPipelineRevision = async (id: string, revision: number, signal?: AbortSignal) =>
  (await request(`${at(id)}/pipeline/revisions/${revision}`, { ...QUIET, signal }, "PipelineResponse")).pipeline;

export const savePipeline = (id: string, body: { definition: unknown; expected_revision: number; reason: string; dry_run?: boolean; detach?: string[] }) =>
  request(`${at(id)}/pipeline`, { ...QUIET, method: "PUT", body: JSON.stringify(body) }, "PipelineSaveResponse");

export const isMissing = (error: unknown) => error instanceof ApiRequestError && error.status === 404;

export type TaskState = Wire.ProjectTaskState;
export type ItemFields = Pick<ProjectItemDetail, "title" | "repo" | "issue_number" | "priority" | "acceptance" | "depends_on">;
export type ProjectChange =
  | { kind: "start" | "resume" | Wire.ProjectStopMode }
  | { kind: "cancel" | "reopen"; task: TaskState }
  | { kind: "create" | "edit"; id: string; revision?: number; fields: Partial<ItemFields> };

export function changeProject(p: Project, change: ProjectChange) {
  const url = at(p.id);
  const write = (body: object, method = "POST") => ({ ...QUIET, method, body: JSON.stringify(body), maxRetries: 0 });
  const expected = { expected_control_epoch: p.control_epoch, expected_pipeline_revision: p.pipeline_revision, expected_revision: p.revision };
  const reason = "Dashboard · " + change.kind;
  switch (change.kind) {
    case "start": return request(url, write({ status: "active", ...expected }, "PATCH"), "ProjectResponse");
    case "resume": return request(url + "/resume", write({ ...expected, reason }), "ProjectResponse");
    case "finish":
    case "immediate": return request(url + "/stop", write({ ...expected, reason, mode: change.kind }), "ProjectStopResponse");
    case "create": return request(url + "/items", write({ id: change.id, ...change.fields }), "ProjectItemResponse");
    case "edit": return request(url + "/items/" + encodeURIComponent(change.id), write({ expected_revision: change.revision, ...change.fields }, "PATCH"), "ProjectItemResponse");
    case "cancel":
    case "reopen": return request(url + "/items/" + encodeURIComponent(change.task.id) + "/actions", write({
      action: change.kind, reason, expected: { control_epoch: p.control_epoch, pipeline_revision: p.pipeline_revision, revision: change.task.revision },
    }), "ProjectItemActionResponse");
  }
}

export type TimelineItem = Wire.ProjectTimelineItem;
export async function projectTimeline(scope: { project: string } | { workspace: string }, from: number, to: number, signal: AbortSignal) {
  const params = new URLSearchParams({ ...scope, from: new Date(from).toISOString(), to: new Date(to).toISOString() });
  const result = await request(`/api/project-timeline?${params}`, { ...QUIET, signal }, "ProjectTimelineResponse");
  return result.items;
}
