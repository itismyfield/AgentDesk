import type { Dispatch, SetStateAction } from "react";
import { Link, useLocation } from "react-router";
import { useQuery } from "@tanstack/react-query";
import { PanelLeftClose, PanelLeftOpen, type LucideIcon } from "lucide-react";
import { getServerVersion } from "../api/settingsRuntime";
import type { AgentManagerTab } from "../components/agent-manager/useAgentManagerController";
import { ROW_HOVER_CLASS, StatusDot, cn, type DotTone } from "../components/common/KitPrimitives";
import { WorkspaceSwitcher } from "../components/projects/WorkspaceSwitcher";
import { useProjectScope } from "../components/projects/workspaces";
import type { HomeLegacySummary } from "../components/home/homeModel";
import { campaignLocationQuery } from "../components/campaigns/relationsEditorModel";
import { useNow } from "../lib/useNow";
import type { AppRouteEntry, AppRouteId, AppSectionId } from "./routes";
import { formatRelativeTime } from "./shellFormatting";
import { useDashboardLastEventTs } from "./useDashboardSocket";

interface AppSidebarProps {
  collapsed?: boolean;
  onToggleCollapsed?: () => void;
  currentRouteId: AppRouteId | null;
  iconForRoute: (routeId: AppRouteId) => LucideIcon;
  isKo: boolean;
  routes: AppRouteEntry[];
  sections: AppSectionId[];
  setAgentsPageTab: Dispatch<SetStateAction<AgentManagerTab>>;
  wsConnected: boolean;
  wsLastEventTs?: number | null;
}

interface SidebarConnectionStatusProps {
  collapsed: boolean;
  isKo: boolean;
  wsConnected: boolean;
  wsLastEventTs?: number | null;
}

function SidebarConnectionStatus({
  collapsed,
  isKo,
  wsConnected,
  wsLastEventTs,
}: SidebarConnectionStatusProps) {
  const tr = (ko: string, en: string) => (isKo ? ko : en);
  const liveLastEventTs = useDashboardLastEventTs();
  const effectiveLastEventTs = wsLastEventTs === undefined ? liveLastEventTs : wsLastEventTs;
  useNow(5_000, wsConnected && effectiveLastEventTs != null);
  const lastEvent =
    wsConnected && effectiveLastEventTs != null
      ? formatRelativeTime(effectiveLastEventTs, isKo)
      : null;
  const statusText = wsConnected
    ? lastEvent
      ? tr(`실시간 연결 · 서버 ${lastEvent}`, `Live · server ${lastEvent}`)
      : tr("실시간 연결", "Live")
    : tr("연결 끊김", "Disconnected");

  return (
    <div
      data-testid="sidebar-connection-status"
      title={statusText}
      className={cn(
        "flex h-7 shrink-0 items-center text-[11px] leading-4 text-[var(--fg-faint)]",
        collapsed ? "justify-center" : "gap-2 px-2",
      )}
    >
      <StatusDot tone={wsConnected ? "ok" : "err"} />
      {collapsed ? (
        <span className="sr-only">{statusText}</span>
      ) : (
        <span className="min-w-0 truncate">{statusText}</span>
      )}
    </div>
  );
}

const ITEM_CLASS = "flex h-[30px] w-full items-center rounded-[var(--r-sm)] text-[13.5px] leading-5 text-[var(--fg-dim)] transition-colors hover:bg-[var(--bg-3)] hover:text-[var(--fg)] aria-[current=page]:bg-[var(--bg-2)] aria-[current=page]:font-medium aria-[current=page]:text-[var(--fg)] aria-[current=page]:shadow-[0_0_0_1px_var(--line-soft),var(--shadow-sm)] dark:aria-[current=page]:shadow-none pointer-coarse:h-11 [&>svg]:text-[var(--fg-faint)] hover:[&>svg]:text-[var(--fg-dim)] aria-[current=page]:[&>svg]:text-[var(--fg-dim)]";
const GROUP_LABEL_CLASS = "flex h-6 items-center px-2 text-[11px] leading-4 font-semibold tracking-[0.04em] text-[var(--fg-muted)]";
const SIDEBAR_PROJECTS = 6;

const SECTION_LABELS: Partial<Record<AppSectionId, [string, string]>> = {
  projects: ["프로젝트", "Projects"],
  operate: ["운영", "Operate"],
};

export function projectTone(project: Pick<HomeLegacySummary, "status" | "node_counts" | "pending_approvals">): DotTone {
  if (project.pending_approvals.length > 0 || (project.node_counts.failed ?? 0) > 0 || (project.node_counts.blocked ?? 0) > 0) return "warn";
  if (project.status === "active") return (project.node_counts.running ?? 0) > 0 ? "info" : "ok";
  return "neutral";
}

const openCount = (project: HomeLegacySummary) =>
  Math.max(0, project.node_total - (project.node_counts.completed ?? 0) - (project.node_counts.skipped ?? 0));

function SidebarProjects({ isKo }: { isKo: boolean }) {
  const scope = useProjectScope();
  const { pathname, search } = useLocation();
  if (!scope) return null;
  const open = scope.projects.filter((project) => project.status !== "completed" && project.status !== "cancelled");
  const selected = pathname.startsWith("/projects") ? new URLSearchParams(search).get("campaign") : null;
  if (scope.digest.failed && !scope.digest.data) {
    return <p className="m-0 px-2 py-1 text-xs leading-4 text-[var(--fg-muted)]">{isKo ? "목록을 불러오지 못했어요." : "Could not load the list."}</p>;
  }
  return (
    <>
      {open.slice(0, SIDEBAR_PROJECTS).map((project) => (
        <Link
          key={project.id}
          to={`/projects${campaignLocationQuery({ mode: "legacy", campaign: project.id, node: null })}`}
          title={project.title}
          aria-current={selected === project.id ? "page" : undefined}
          className={cn(ITEM_CLASS, "gap-2.5 px-2")}
        >
          <span aria-hidden className="grid size-4 shrink-0 place-items-center"><StatusDot tone={projectTone(project)} /></span>
          <span className="min-w-0 flex-1 truncate">{project.title}</span>
          <span className="shrink-0 text-[11px] text-[var(--fg-faint)] tabular-nums">{openCount(project)}</span>
        </Link>
      ))}
    </>
  );
}

export function AppSidebar({
  collapsed = false,
  onToggleCollapsed,
  currentRouteId,
  iconForRoute,
  isKo,
  routes,
  sections,
  setAgentsPageTab,
  wsConnected,
  wsLastEventTs,
}: AppSidebarProps) {
  const tr = (ko: string, en: string) => (isKo ? ko : en);
  const scope = useProjectScope();
  const { search } = useLocation();
  const version = useQuery({ queryKey: ["shell", "server-version"], queryFn: getServerVersion, staleTime: Infinity, retry: false }).data;
  const toggleLabel = collapsed ? tr("사이드바 펼치기", "Expand sidebar") : tr("사이드바 접기", "Collapse sidebar");
  const waiting = scope?.projects.reduce((sum, project) => sum + project.pending_approvals.length, 0) ?? 0;
  const projectOpen = currentRouteId === "projects" && !collapsed && Boolean(
    scope?.projects.some((project) => project.id === new URLSearchParams(search).get("campaign")),
  );

  return (
    <nav
      data-testid="app-sidebar-nav"
      data-collapsed={collapsed || undefined}
      aria-label={tr("주 메뉴", "Main menu")}
      className={cn(
        "flex shrink-0 flex-col border-r border-[var(--line-soft)] bg-[var(--bg-side)] transition-[width] duration-150 select-none motion-reduce:transition-none",
        collapsed ? "w-[52px]" : "w-[248px]",
      )}
    >
      <div className={cn("flex shrink-0 items-center px-2 pt-2 pb-1", collapsed && "flex-col gap-1")}>
        <WorkspaceSwitcher isKo={isKo} compact={collapsed} />
        {onToggleCollapsed ? (
          <button
            type="button"
            data-testid="app-sidebar-toggle"
            aria-expanded={!collapsed}
            aria-label={toggleLabel}
            title={toggleLabel}
            onClick={onToggleCollapsed}
            className={cn("grid size-7 shrink-0 place-items-center rounded-[var(--r-sm)] border-0 bg-transparent text-[var(--fg-faint)] pointer-coarse:size-11", ROW_HOVER_CLASS, "hover:text-[var(--fg)]")}
          >
            {collapsed ? <PanelLeftOpen size={15} aria-hidden /> : <PanelLeftClose size={15} aria-hidden />}
          </button>
        ) : null}
      </div>

      <div data-testid="app-sidebar-menu" className="flex min-h-0 flex-1 flex-col overflow-y-auto px-2 pt-1 pb-3 [scrollbar-width:none]">
        {sections.map((sectionId, index) => (
          <div
            key={sectionId}
            className={cn("flex flex-col gap-px", index > 0 && (collapsed ? "mt-2.5 border-t border-[var(--line-soft)] pt-2.5" : "mt-3.5"), sectionId === "system" && "mt-auto pt-3.5")}
          >
            {!collapsed && SECTION_LABELS[sectionId] ? <div className={GROUP_LABEL_CLASS}>{tr(...SECTION_LABELS[sectionId])}</div> : null}
            {routes.filter((route) => route.section === sectionId).map((route) => {
              const Icon = iconForRoute(route.id);
              const label = route.id === "projects" && !collapsed ? tr("전체 보기", "All projects") : isKo ? route.labelKo : route.labelEn;
              const count = route.id === "decisions" ? waiting : 0;
              return (
                <Link
                  key={route.id}
                  to={route.path}
                  onClick={() => {
                    if (route.id === "agents") setAgentsPageTab("agents");
                  }}
                  className={cn(ITEM_CLASS, collapsed ? "relative justify-center" : "gap-2.5 px-2")}
                  title={collapsed ? label : (isKo ? route.descriptionKo : route.descriptionEn)}
                  aria-current={currentRouteId === route.id && !(route.id === "projects" && projectOpen) ? "page" : undefined}
                  aria-label={collapsed ? label : undefined}
                >
                  <Icon size={16} strokeWidth={1.75} aria-hidden className="shrink-0" />
                  {collapsed ? null : <span className="min-w-0 flex-1 truncate">{label}</span>}
                  {count > 0 ? (
                    <span
                      className={cn("grid h-4 min-w-4 shrink-0 place-items-center rounded-full bg-[var(--accent)] px-1 text-[10.5px] leading-none font-semibold text-[var(--accent-ink)] tabular-nums", collapsed && "absolute top-0.5 right-0.5")}
                    >
                      {count > 99 ? "99+" : count}
                    </span>
                  ) : null}
                </Link>
              );
            })}
            {sectionId === "projects" && !collapsed ? <SidebarProjects isKo={isKo} /> : null}
          </div>
        ))}
      </div>

      <div className="shrink-0 border-t border-[var(--line-soft)] px-2 py-1.5">
        <SidebarConnectionStatus collapsed={collapsed} isKo={isKo} wsConnected={wsConnected} wsLastEventTs={wsLastEventTs} />
        {!collapsed && version ? (
          <span className="block truncate px-2 pb-1 text-[11px] leading-4 text-[var(--fg-faint)]">AgentDesk {version.startsWith("v") ? version : `v${version}`}</span>
        ) : null}
      </div>
    </nav>
  );
}
