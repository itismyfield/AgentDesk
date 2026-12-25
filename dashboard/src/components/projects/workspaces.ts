import { createContext, createElement, useCallback, useContext, useMemo, useState, type ReactNode } from "react";
import type { Project, Workspace } from "../../api/projects";
import { STORAGE_KEYS } from "../../lib/storageKeys";
import { readLocalStorageValue, writeLocalStorageValue } from "../../lib/useLocalStorage";
import { useProjects, useWorkspaces } from "./projectQueries";

const DEFAULT_WORKSPACE = "agentdesk";
const COLORS = ["#4b5bd6", "#1e8580", "#bc4270"];

export type WorkspaceEntry = Pick<Workspace, "id" | "name"> & { color: string };

interface ProjectScope {
  workspace: WorkspaceEntry;
  workspaces: WorkspaceEntry[];
  selectWorkspace: (id: string) => void;
  projects: Project[];
}

const isText = (value: unknown): value is string => typeof value === "string" && value !== "";
const ProjectScopeContext = createContext<ProjectScope | null>(null);

export function ProjectScopeProvider({ children }: { children: ReactNode }) {
  const [wanted, setWanted] = useState(() => readLocalStorageValue<string>(STORAGE_KEYS.dashboardWorkspace, DEFAULT_WORKSPACE, { validate: isText }));
  const selectWorkspace = useCallback((id: string) => {
    setWanted(id);
    writeLocalStorageValue(STORAGE_KEYS.dashboardWorkspace, id);
  }, []);
  const known = useWorkspaces().data;
  const projects = useProjects().data;
  const value = useMemo<ProjectScope>(() => {
    const workspaces = [...known ?? []].sort((a, b) => a.order - b.order).map(({ id, name }, index) => ({ id, name, color: COLORS[index % COLORS.length] }));
    const workspace = workspaces.find((entry) => entry.id === wanted) ?? workspaces[0] ?? { id: wanted, name: wanted, color: COLORS[0] };
    return { workspace, workspaces, selectWorkspace, projects: (projects ?? []).filter((project) => project.workspace_id === workspace.id) };
  }, [known, projects, wanted, selectWorkspace]);
  return createElement(ProjectScopeContext.Provider, { value }, children);
}

export const useProjectScope = () => useContext(ProjectScopeContext);
