import { useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { getProjectItem, isMissing, type ProjectItem } from "../../api/projects";
import { onLiveSignal, paced, type LiveSignal, type Paced } from "../../lib/liveChanges";
import type { DashboardChangedPayload } from "../../types";
import { DECISIONS_KEY } from "../decisions/decisionModel";
import {
  DONE_STAGE, PROJECTS_KEY, TODO_STAGE, USERS_KEY, WORKSPACES_KEY, boardKey, itemKey, mergeItems, pipelineKey, projectListKey, refreshProject, waitingKey,
  type Board,
} from "./projectQueries";

const SUMMARY_GAP_MS = 2_000;
const SPREAD_MS = 1_000;

const spread = () => Math.random() * SPREAD_MS;

function hinted<K extends string>(change: DashboardChangedPayload, key: K): unknown {
  return change.hint && key in change.hint ? (change.hint as Record<K, unknown>)[key] : undefined;
}

export function createProjectLive(client: QueryClient): { handle: (signal: LiveSignal) => void; dispose: () => void } {
  const reads = new Map<string, Paced>();
  const items = new Map<string, "reading" | "again">();
  let disposed = false;

  const soon = (key: string, run: () => void, delay: number) => {
    if (!reads.has(key)) reads.set(key, paced(run, SUMMARY_GAP_MS));
    reads.get(key)!.request(delay);
  };
  const reread = (queryKey: readonly unknown[]) => void client.invalidateQueries({ queryKey });
  const boardQuery = (project: string) => client.getQueryCache().find<Board>({ queryKey: boardKey(project), exact: true });
  const patchBoard = (project: string, patch: (cards: ProjectItem[]) => ProjectItem[]) =>
    client.setQueryData<Board>(boardKey(project), (board) => board && { ...board, items: patch(board.items) });

  const summarize = (project: string, delay = 0) => soon(`project:${project}`, () => {
    void refreshProject(client, project);
    reread(waitingKey(project));
  }, delay);

  async function readItem(project: string, id: string): Promise<void> {
    const key = JSON.stringify([project, id]);
    if (items.has(key)) {
      items.set(key, "again");
      return;
    }
    try {
      do {
        items.set(key, "reading");
        const item = await getProjectItem(project, id).catch((error: unknown) => {
          if (isMissing(error)) return null;
          throw error;
        });
        await boardQuery(project)?.promise?.catch(() => undefined);
        if (disposed) return;
        patchBoard(project, (cards) => (item ? mergeItems(cards, [item]) : cards.filter((card) => card.id !== id)));
        if (item) client.setQueryData(itemKey(project, id), item);
        else reread(itemKey(project, id));
      } while (items.get(key) === "again");
    } catch {
      void client.invalidateQueries({ queryKey: boardKey(project), refetchType: "none" });
    } finally {
      items.delete(key);
    }
  }

  function itemChanged(change: DashboardChangedPayload) {
    const project = change.project_id;
    if (!project) return;
    summarize(project);
    const onBoard = boardQuery(project)?.isActive();
    const open = client.getQueryCache().find({ queryKey: itemKey(project, change.id), exact: true })?.isActive();
    if (!onBoard) reread(boardKey(project));
    if (!open) client.removeQueries({ queryKey: itemKey(project, change.id), exact: true });
    if (!onBoard && !open) return;
    const stage = hinted(change, "board_stage");
    if (typeof stage === "string") {
      patchBoard(project, (cards) => cards.map((card) => (card.id === change.id && change.revision === card.revision + 1
        ? { ...card, board_stage: stage, revision: change.revision }
        : card)));
    }
    void readItem(project, change.id);
  }

  function agentChanged(agent: string, working: unknown) {
    if (typeof working !== "boolean") return;
    client.setQueriesData<Board>({ queryKey: [...PROJECTS_KEY, "items"] }, (board) => board && {
      ...board,
      items: board.items.map((card) => (card.agent?.id === agent && card.agent.working !== working && card.board_stage !== TODO_STAGE && card.board_stage !== DONE_STAGE
        ? { ...card, agent: { ...card.agent, working } }
        : card)),
    });
  }

  function projectChanged(change: DashboardChangedPayload) {
    if (change.op !== "updated") {
      soon("projects", () => reread(projectListKey), spread());
      return;
    }
    summarize(change.id, spread());
    soon(`board:${change.id}`, () => {
      reread(boardKey(change.id));
      reread(pipelineKey(change.id));
    }, spread());
  }

  return {
    handle(signal) {
      if (signal.kind !== "changed") {
        soon("visible", () => [PROJECTS_KEY, WORKSPACES_KEY, USERS_KEY, DECISIONS_KEY].forEach(reread), signal.kind === "resync" ? spread() : 0);
        return;
      }
      const { change } = signal;
      switch (change.topic) {
        case "project_item": return itemChanged(change);
        case "project": return projectChanged(change);
        case "agent": return agentChanged(change.id, hinted(change, "working"));
        case "user": return soon("users", () => reread(USERS_KEY), spread());
        case "decision": return soon("decisions", () => reread(DECISIONS_KEY), spread());
      }
    },
    dispose() {
      disposed = true;
      for (const read of reads.values()) read.cancel();
    },
  };
}

export function useProjectLive() {
  const client = useQueryClient();
  useEffect(() => {
    const live = createProjectLive(client);
    const stop = onLiveSignal(live.handle);
    return () => { stop(); live.dispose(); };
  }, [client]);
}
