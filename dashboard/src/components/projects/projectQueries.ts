import { queryOptions, useQueries, useQuery, type QueryClient } from "@tanstack/react-query";
import {
  getPipeline, getPipelineRevision, getProject, getProjectItem, isMissing, listFinishedItems, listPipelineRevisions, listProjects, listStageItems, listUsers, listWaitingItems, listWorkspaces,
  type Pipeline, type Project, type ProjectItem, type ProjectItemDetail,
} from "../../api/projects";
import { FAILED_READ_RETRY_MS } from "../../lib/liveChanges";
import type { SourceState } from "../home/homeModel";

export const TODO_STAGE = "$todo";
export const DONE_STAGE = "$done";

export const PROJECTS_KEY = ["projects"] as const;
export const timelineKey = [...PROJECTS_KEY, "timeline"] as const;
export const WORKSPACES_KEY = ["workspaces"] as const;
export const USERS_KEY = ["users"] as const;
export const projectListKey = [...PROJECTS_KEY, "list"] as const;
export const projectKey = (id: string) => [...PROJECTS_KEY, "one", id] as const;
export const boardKey = (id: string) => [...PROJECTS_KEY, "items", id] as const;
export const itemKey = (id: string, item: string) => [...PROJECTS_KEY, "item", id, item] as const;
export const waitingKey = (id: string) => [...PROJECTS_KEY, "waiting", id] as const;
export const pipelineKey = (id: string) => [...PROJECTS_KEY, "pipeline", id] as const;

const MOVING_RECHECK_MS = 60_000;

type ReadState<T = unknown> = { state: { status: string; error: unknown; data?: T } };
const afterFailure = ({ state }: ReadState) => (state.status === "error" && !isMissing(state.error) ? FAILED_READ_RETRY_MS : false);
const isMoving = (item: ProjectItem) => item.status === "running" || Boolean(item.pending);
const LIVE = { staleTime: Number.POSITIVE_INFINITY, retry: false, refetchInterval: afterFailure } as const;
const whileMoving = <T,>(items: (data: T) => ProjectItem[]) => (query: ReadState<T>) =>
  afterFailure(query) || (query.state.data && items(query.state.data).some(isMoving) ? MOVING_RECHECK_MS : false);

export interface Board {
  items: ProjectItem[];
  finishedCursor: string | null;
  finishedPages: number;
}

export function olderProject(project: Project, known: Project) {
  return known.revision > project.revision || known.pipeline_revision > project.pipeline_revision
    || known.control_epoch > project.control_epoch || (known.controls?.event_seq ?? 0) > (project.controls?.event_seq ?? 0);
}

export const projectOptions = (id: string) => queryOptions({
  queryKey: projectKey(id),
  queryFn: async ({ client }) => {
    const project = await getProject(id);
    const known = client.getQueryData<Project>(projectKey(id));
    if (project.id !== id || (known && olderProject(project, known))) throw new Error("Stale project");
    return project;
  },
  ...LIVE,
});

export function currentItem(client: QueryClient, project: string, id: string, item: ProjectItemDetail) {
  const known = client.getQueryData<ProjectItemDetail>(itemKey(project, id));
  const card = client.getQueryData<Board>(boardKey(project))?.items.find(row => row.id === id);
  const task = client.getQueryData<Project>(projectKey(project))?.controls?.tasks.find(row => row.id === id);
  if (item.project_id !== project || item.id !== id || item.revision < Math.max(known?.revision ?? 0, card?.revision ?? 0, task?.revision ?? 0)) {
    throw new Error("Stale project item");
  }
  return item;
}

export const itemOptions = (project: string, id: string) => queryOptions({
  queryKey: itemKey(project, id),
  queryFn: async ({ client }) => currentItem(client, project, id, await getProjectItem(project, id)),
  staleTime: LIVE.staleTime, retry: LIVE.retry,
});

export function mergeItems(previous: readonly ProjectItem[], next: readonly ProjectItem[]): ProjectItem[] {
  const merged = new Map(previous.map((item) => [item.id, item]));
  for (const item of next) {
    const known = merged.get(item.id);
    if (!known || known.revision <= item.revision) merged.set(item.id, item);
  }
  return [...merged.values()];
}

async function finishedPages(id: string, pages: number, signal: AbortSignal) {
  let page = await listFinishedItems(id, DONE_STAGE, null, signal);
  const items = [...page.rows];
  let read = 1;
  while (page.next && read < pages) {
    page = await listFinishedItems(id, DONE_STAGE, page.next, signal);
    items.push(...page.rows);
    read += 1;
  }
  return { items, cursor: page.next, pages: read };
}

async function readBoard(client: QueryClient, id: string, signal: AbortSignal): Promise<Board> {
  const project = await client.fetchQuery({ ...projectOptions(id), staleTime: 0 });
  const stages = project.stage_counts.flatMap(({ board_stage, count }) => (count > 0 && board_stage !== DONE_STAGE ? [board_stage] : []));
  const shown = client.getQueryData<Board>(boardKey(id));
  const [finished, ...open] = await Promise.all([
    finishedPages(id, shown?.finishedPages ?? 1, signal),
    ...stages.map((stage) => listStageItems(id, stage, signal)),
  ]);
  const read = [...open.flat(), ...finished.items];
  const ids = new Set(read.map((item) => item.id));
  const moved = (client.getQueryData<Board>(boardKey(id))?.items ?? []).filter((item) => ids.has(item.id));
  return { items: mergeItems(moved, read), finishedCursor: finished.cursor, finishedPages: finished.pages };
}

export const boardOptions = (client: QueryClient, id: string) => queryOptions({
  queryKey: boardKey(id),
  queryFn: ({ signal }) => readBoard(client, id, signal),
  ...LIVE,
  refetchInterval: (query) => afterFailure(query) || (query.state.data?.items.some(isMoving) || client.getQueryData<Project>(projectKey(id))?.control === "stopping" ? MOVING_RECHECK_MS : false),
});

export async function readMoreFinished(client: QueryClient, id: string): Promise<void> {
  const cursor = client.getQueryData<Board>(boardKey(id))?.finishedCursor;
  if (!cursor) return;
  const page = await listFinishedItems(id, DONE_STAGE, cursor);
  client.setQueryData<Board>(boardKey(id), (board) => (board?.finishedCursor === cursor
    ? { items: mergeItems(board.items, page.rows), finishedCursor: page.next, finishedPages: board.finishedPages + 1 }
    : board));
}

const listOptions = queryOptions({ queryKey: projectListKey, queryFn: ({ signal }) => listProjects(signal), ...LIVE });

export const useProjects = () => useQuery(listOptions);
export const useWorkspaces = () => useQuery({ queryKey: WORKSPACES_KEY, queryFn: ({ signal }) => listWorkspaces(signal), ...LIVE });
export const useUsers = () => useQuery({ queryKey: USERS_KEY, queryFn: ({ signal }) => listUsers(signal), ...LIVE });
export const useProject = (id: string) => useQuery(projectOptions(id));
export const useProjectItem = (id: string, item: string) => useQuery({ ...itemOptions(id, item), refetchInterval: whileMoving<ProjectItemDetail>((read) => [read]) });
export const usePipeline = (id: string) => useQuery({
  queryKey: pipelineKey(id),
  queryFn: async ({ client, signal }) => {
    const pipeline = await getPipeline(id, signal);
    const known = client.getQueryData<Pipeline>(pipelineKey(id));
    const project = client.getQueryData<Project>(projectKey(id));
    if (pipeline.project_id !== id || pipeline.revision < Math.max(known?.revision ?? 0, project?.pipeline_revision ?? 0)) throw new Error("Stale pipeline");
    return pipeline;
  },
  ...LIVE,
});
export const usePipelineRevisions = (id: string) => useQuery({ queryKey: [...pipelineKey(id), "revisions"], queryFn: ({ signal }) => listPipelineRevisions(id, signal), ...LIVE });
export const usePipelineRevision = (id: string, revision: number) => useQuery({ queryKey: [...pipelineKey(id), "revisions", revision], queryFn: ({ signal }) => getPipelineRevision(id, revision, signal), ...LIVE });

export interface WaitingItem {
  project: Pick<Project, "id" | "name">;
  item: ProjectItem;
}

export function useWaitingItems(): { items: WaitingItem[]; state: SourceState } {
  const list = useProjects();
  const projects = (list.data ?? []).filter((project) => project.counts.waiting > 0);
  return useQueries({
    queries: projects.map((project) => ({ queryKey: waitingKey(project.id), queryFn: ({ signal }: { signal: AbortSignal }) => listWaitingItems(project.id, signal), ...LIVE })),
    combine: (reads) => ({
      items: reads.flatMap((read, index) => (read.data ?? []).map((item) => ({ project: projects[index], item }))),
      state: list.isError || reads.some((read) => read.isError) ? "failed" : list.data && reads.every((read) => read.data) ? "ok" : "loading",
    }),
  });
}

function patchList(client: QueryClient, id: string, project: Project | null) {
  client.setQueryData<Project[]>(projectListKey, (list) => list?.flatMap((known) => {
    if (known.id !== id) return [known];
    return project && project.status !== "archived" ? [project] : [];
  }));
}

export async function refreshProject(client: QueryClient, id: string): Promise<void> {
  await client.getQueryCache().find({ queryKey: projectKey(id) })?.promise?.catch(() => undefined);
  try {
    const project = await client.fetchQuery({ ...projectOptions(id), staleTime: 0 });
    if (project.status !== "archived" && !client.getQueryData<Project[]>(projectListKey)?.some((known) => known.id === id)) {
      await client.invalidateQueries({ queryKey: projectListKey });
      return;
    }
    patchList(client, id, project);
  } catch (error) {
    if (isMissing(error)) patchList(client, id, null);
    else await client.invalidateQueries({ queryKey: projectListKey, refetchType: "none" });
  }
}
