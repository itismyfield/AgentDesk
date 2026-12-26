import { useEffect, useRef } from "react";
import { useQuery } from "@tanstack/react-query";
import { onApiError } from "./api/client";
import { WorkspaceProvider } from "./contexts/WorkspaceContext";
import { SettingsProvider } from "./contexts/SettingsContext";
import { useNotifications } from "./components/NotificationCenter";
import { useDashboardSocket } from "./app/useDashboardSocket";
import {
  dashboardBootstrapQueryKey,
  dashboardBootstrapSessionsQueryKey,
  dashboardBootstrapStatsQueryKey,
  fetchBootstrapSessions,
  fetchBootstrapStats,
  fetchDashboardBootstrap,
} from "./app/bootstrapQuery";
import AppShell from "./app/AppShell";
import { useI18n } from "./i18n";

export default function App() {
  const { notifications, pushNotification, updateNotification, dismissNotification } =
    useNotifications();
  const bootstrapQuery = useQuery({
    queryKey: dashboardBootstrapQueryKey,
    queryFn: fetchDashboardBootstrap,
  });
  const sessionsQuery = useQuery({
    queryKey: dashboardBootstrapSessionsQueryKey,
    queryFn: fetchBootstrapSessions,
  });
  const statsQuery = useQuery({
    queryKey: dashboardBootstrapStatsQueryKey,
    queryFn: fetchBootstrapStats,
  });
  const data = bootstrapQuery.data;
  const { t } = useI18n();
  const { t: bootT } = useI18n(data?.settings.language);
  const tRef = useRef(bootT);
  tRef.current = data ? t : bootT;

  useEffect(() => {
    const lastFired = new Map<string, number>();
    onApiError((url, error) => {
      // Throttle per endpoint (query stripped) so one outage can't flood toasts.
      const apiPath = url.replace(/^\/api\//, "");
      const throttleKey = url.replace(/\?.*$/, "");
      const now = Date.now();
      const last = lastFired.get(throttleKey) ?? 0;
      if (now - last < 3000) return;
      lastFired.set(throttleKey, now);
      const prefix = tRef.current({ ko: "API 오류", en: "API error", ja: "APIエラー", zh: "API 错误" });
      pushNotification(`${prefix}: ${apiPath} - ${error.message}`, "error");
    });
    return () => onApiError(null);
  }, [pushNotification]);

  const { wsConnected } = useDashboardSocket();

  if (!data) {
    return (
      <div className="flex h-screen items-center justify-center bg-[var(--bg)] text-[var(--fg-muted)]">
        <div role="status" data-testid="bootstrap-loading" className="text-center">
          {t({
            ko: "AgentDesk 대시보드 로딩 중...",
            en: "Loading AgentDesk Dashboard...",
          })}
        </div>
      </div>
    );
  }

  const resolvedSessions = data.sessions !== undefined ? data.sessions : sessionsQuery.data;
  const resolvedStats = data.stats !== undefined ? data.stats : (statsQuery.data ?? null);
  const initialStatsPending = data.stats === undefined && statsQuery.isPending;

  return (
    <WorkspaceProvider
      initialAgents={data.agents}
      initialSessions={resolvedSessions}
      pushNotification={pushNotification}
      language={data.settings.language}
    >
      <SettingsProvider
        initialSettings={data.settings}
        initialStats={resolvedStats}
        initialStatsPending={initialStatsPending}
      >
        <AppShell
          wsConnected={wsConnected}
          notifications={notifications}
          pushNotification={pushNotification}
          updateNotification={updateNotification}
          dismissNotification={dismissNotification}
        />
      </SettingsProvider>
    </WorkspaceProvider>
  );
}
