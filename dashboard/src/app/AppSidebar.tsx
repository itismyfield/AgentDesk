import type { CSSProperties, Dispatch, SetStateAction } from "react";
import { Link } from "react-router";
import { useQuery } from "@tanstack/react-query";
import { PanelLeftClose, PanelLeftOpen, type LucideIcon } from "lucide-react";
import { getServerVersion } from "../api/settingsRuntime";
import type { AgentManagerTab } from "../components/agent-manager/useAgentManagerController";
import { Cap, ROW_HOVER_CLASS, StatusDot, cn } from "../components/common/KitPrimitives";
import { Separator } from "../kit/free/separator-clean";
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
        "mt-2 flex shrink-0 items-center rounded-[var(--r-sm)] border border-[var(--line-soft)] text-xs leading-4 text-[var(--fg-muted)]",
        collapsed ? "justify-center p-2.5" : "gap-2 p-2.5",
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

const EXPANDED_NAV_CLASS = `flex h-10 w-full items-center gap-2.5 rounded-[var(--r-sm)] px-2.5 text-sm leading-5 font-medium text-[var(--fg-dim)] ${ROW_HOVER_CLASS} aria-[current=page]:bg-[var(--bg-3)] aria-[current=page]:text-[var(--fg)] pointer-coarse:h-11`;
const COLLAPSED_NAV_CLASS = `relative flex h-10 w-full items-center justify-center rounded-[var(--r-sm)] px-0 text-[var(--fg-dim)] ${ROW_HOVER_CLASS} aria-[current=page]:bg-[var(--bg-3)] aria-[current=page]:text-[var(--fg)] pointer-coarse:h-11`;

const RAIL_SEPARATOR_STYLE = {
  "--ui-sepc-line": "var(--line-soft)",
  "--ui-sepc-weight": "1px",
  margin: "8px 4px",
  width: "calc(100% - 8px)",
} as CSSProperties;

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
  const version = useQuery({ queryKey: ["shell", "server-version"], queryFn: getServerVersion, staleTime: Infinity, retry: false }).data;
  const toggleLabel = collapsed
    ? tr("사이드바 펼치기", "Expand sidebar")
    : tr("사이드바 접기", "Collapse sidebar");

  return (
    <nav
      data-testid="app-sidebar-nav"
      data-collapsed={collapsed || undefined}
      aria-label={tr("주 메뉴", "Main menu")}
      className={cn(
        "flex shrink-0 flex-col gap-1 border-r border-[var(--line-soft)] bg-[var(--bg-1)] transition-[width] duration-150 motion-reduce:transition-none",
        collapsed ? "w-16 px-2 py-3" : "w-[232px] p-3",
      )}
    >
      <div
        className={cn(
          "flex shrink-0 items-center pb-3",
          collapsed ? "flex-col gap-2 pt-0.5" : "gap-2.5 px-2 pt-1.5 pb-3.5",
        )}
      >
        <span
          aria-hidden
          className="grid size-8 shrink-0 place-items-center rounded-[var(--r-sm)] bg-[var(--accent-soft)] text-xs leading-none font-bold text-[var(--accent-fg)]"
        >
          AD
        </span>
        {!collapsed ? (
          <div className="min-w-0 flex-1">
            <div className="truncate text-sm leading-5 font-semibold text-[var(--fg)]">AgentDesk</div>
            {version ? (
              <Cap className="block truncate">{version.startsWith("v") ? version : `v${version}`}</Cap>
            ) : null}
          </div>
        ) : null}
        {onToggleCollapsed ? (
          <button
            type="button"
            data-testid="app-sidebar-toggle"
            aria-expanded={!collapsed}
            aria-label={toggleLabel}
            title={toggleLabel}
            onClick={onToggleCollapsed}
            className={cn(
              "grid size-8 shrink-0 place-items-center rounded-[var(--r-sm)] border-0 bg-transparent text-[var(--fg-muted)] pointer-coarse:size-11",
              ROW_HOVER_CLASS,
              "hover:text-[var(--fg)]",
            )}
          >
            {collapsed ? <PanelLeftOpen size={16} aria-hidden /> : <PanelLeftClose size={16} aria-hidden />}
          </button>
        ) : null}
      </div>

      <div data-testid="app-sidebar-menu" className="-m-1 flex min-h-0 flex-1 flex-col gap-1 overflow-y-auto p-1">
        {sections.map((sectionId, index) => (
          <div key={sectionId} className="flex flex-col gap-1">
            {index > 0 ? <Separator style={RAIL_SEPARATOR_STYLE} /> : null}
            {routes
              .filter((route) => route.section === sectionId)
              .map((route) => {
                const Icon = iconForRoute(route.id);
                const label = isKo ? route.labelKo : route.labelEn;
                return (
                  <Link
                    key={route.id}
                    to={route.path}
                    onClick={() => {
                      if (route.id === "agents") setAgentsPageTab("agents");
                    }}
                    className={collapsed ? COLLAPSED_NAV_CLASS : EXPANDED_NAV_CLASS}
                    title={collapsed ? label : (isKo ? route.descriptionKo : route.descriptionEn)}
                    aria-current={currentRouteId === route.id ? "page" : undefined}
                    aria-label={collapsed ? label : undefined}
                  >
                    <Icon size={18} aria-hidden className="shrink-0" />
                    {!collapsed && (
                      <span className="min-w-0 flex-1 truncate">{label}</span>
                    )}
                  </Link>
                );
              })}
          </div>
        ))}
      </div>

      <SidebarConnectionStatus
        collapsed={collapsed}
        isKo={isKo}
        wsConnected={wsConnected}
        wsLastEventTs={wsLastEventTs}
      />
    </nav>
  );
}
