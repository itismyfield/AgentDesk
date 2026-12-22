import { createContext, createElement, useCallback, useContext, useMemo, useState, type ReactNode } from "react";
import type { HomeCampaigns } from "../home/useHomeData";
import type { Loaded } from "../home/useHomeData";
import type { HomeLegacySummary } from "../home/homeModel";
import { readLocalStorageValue, writeLocalStorageValue } from "../../lib/useLocalStorage";
import { STORAGE_KEYS } from "../../lib/storageKeys";

export type WorkspaceId = "daily" | "cookingheart" | "agentdesk";

export interface WorkspaceEntry {
  id: WorkspaceId;
  label: [string, string];
  mark: string;
  color: string;
}

export const WORKSPACES: readonly WorkspaceEntry[] = [
  { id: "daily", label: ["일상", "Daily"], mark: "일", color: "#1e8580" },
  { id: "cookingheart", label: ["쿠킹하트", "CookingHeart"], mark: "쿠", color: "#bc4270" },
  { id: "agentdesk", label: ["AgentDesk", "AgentDesk"], mark: "A", color: "#4b5bd6" },
];

const DEFAULT_WORKSPACE: WorkspaceId = "agentdesk";
export const isWorkspaceId = (value: unknown): value is WorkspaceId => WORKSPACES.some((entry) => entry.id === value);

export interface ProjectLike {
  workspace?: unknown;
  nodes?: ReadonlyArray<{ issue_url?: string | null }>;
  running_nodes?: ReadonlyArray<{ issue_url?: string | null }>;
}

export function workspaceOf(project: ProjectLike): WorkspaceId {
  if (isWorkspaceId(project.workspace)) return project.workspace;
  const urls = [...(project.nodes ?? []), ...(project.running_nodes ?? [])];
  return urls.some((node) => /github\.com\/[^/]+\/CookingHeart\//i.test(node.issue_url ?? "")) ? "cookingheart" : DEFAULT_WORKSPACE;
}

interface ProjectScope {
  workspace: WorkspaceEntry;
  selectWorkspace: (id: WorkspaceId) => void;
  digest: Loaded<HomeCampaigns>;
  projects: HomeLegacySummary[];
}

const ProjectScopeContext = createContext<ProjectScope | null>(null);

export function ProjectScopeProvider({ digest, children }: { digest: Loaded<HomeCampaigns>; children: ReactNode }) {
  const [id, setId] = useState<WorkspaceId>(() =>
    readLocalStorageValue<WorkspaceId>(STORAGE_KEYS.dashboardWorkspace, DEFAULT_WORKSPACE, { validate: isWorkspaceId }));
  const selectWorkspace = useCallback((next: WorkspaceId) => {
    setId(next);
    writeLocalStorageValue(STORAGE_KEYS.dashboardWorkspace, next);
  }, []);
  const value = useMemo<ProjectScope>(() => ({
    workspace: WORKSPACES.find((entry) => entry.id === id) ?? WORKSPACES[2],
    selectWorkspace,
    digest,
    projects: (digest.data?.legacy ?? []).filter((project) => workspaceOf(project) === id),
  }), [digest, id, selectWorkspace]);
  return createElement(ProjectScopeContext.Provider, { value }, children);
}

export const useProjectScope = () => useContext(ProjectScopeContext);
