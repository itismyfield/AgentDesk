import { useCallback } from "react";
import { Navigate, Route, Routes, useLocation, useSearchParams } from "react-router";

import type { Agent, CompanySettings, DispatchedSession } from "../types";
import type { Notification } from "../components/NotificationCenter";
import type { AgentManagerTab } from "../components/agent-manager/useAgentManagerController";
import { APP_ROUTES, DEFAULT_ROUTE_PATH, DIAGNOSIS_PATH, LEGACY_ROUTE_REDIRECTS, legacyRedirectTarget } from "./routes";
import HomePageView from "../components/home/HomePageView";
import { lazyRoute } from "./staleChunkReload";

export interface AppShellRoutesContext {
  agents: Agent[];
  agentsPageTab: AgentManagerTab;
  agentsWithDispatched: Agent[];
  handleSettingsSave: (patch: Record<string, unknown>) => Promise<void>;
  isKo: boolean;
  isMobileViewport: boolean;
  navigateToRoute: (path: string, options?: { agentsTab?: AgentManagerTab }) => void;
  openDefaultAgentInfo: (agent: Agent) => void;
  pushNotification: (message: string, type?: Notification["type"]) => string;
  setAgentsPageTab: (tab: AgentManagerTab) => void;
  settings: CompanySettings;
  visibleDispatchedSessions: DispatchedSession[];
  wsConnected: boolean;
  refreshAgents: () => void;
}

const StatsPageView = lazyRoute(() => import("../components/StatsPageView"));
const RoutinesPageView = lazyRoute(() => import("../components/RoutinesPageView"));
const ProjectsPage = lazyRoute(() => import("../components/projects/ProjectsPage"));
const AgentManagerView = lazyRoute(() => import("../components/AgentManagerView"));
const SettingsView = lazyRoute(() => import("../components/SettingsView"));
const AuditPageView = lazyRoute(() => import("../components/audit/AuditPageView"));
const CalendarPage = lazyRoute(() => import("../components/calendar/CalendarPage"));
const DecisionsPage = lazyRoute(() => import("../components/decisions/DecisionsPage"));
const MyTasksPage = lazyRoute(() => import("../components/tasks/MyTasksPage"));
const ReplyDiagnosisPage = lazyRoute(() => import("../components/agent-manager/TurnTranscriptPanel").then((module) => ({ default: module.ReplyDiagnosisPage })));
const MembersPage = lazyRoute(() => import("../components/members/MembersPage"));

function LegacyRedirect({ to }: { to: string }) {
  const { search } = useLocation();
  return <Navigate replace to={legacyRedirectTarget(to, search)} />;
}

export default function AppShellRoutes({ ctx }: { ctx: AppShellRoutesContext }) {
  const {
    agents,
    agentsWithDispatched,
    handleSettingsSave,
    isKo,
    isMobileViewport,
    navigateToRoute,
    openDefaultAgentInfo,
    pushNotification,
    setAgentsPageTab,
    settings,
    visibleDispatchedSessions,
    refreshAgents,
    wsConnected,
  } = ctx;

  const [params, setParams] = useSearchParams();
  const consumeStart = useCallback(() => setParams((previous) => {
    const next = new URLSearchParams(previous);
    next.delete("start");
    return next;
  }, { replace: true }), [setParams]);

  const agentManager = (autoOpenCreate: boolean) => (
    <AgentManagerView
      agents={agents}
      language={settings.language}
      onAgentsChange={refreshAgents}
      sessions={visibleDispatchedSessions}
      onTabChange={setAgentsPageTab}
      autoOpenCreate={autoOpenCreate}
      onAutoOpenConsumed={autoOpenCreate ? () => navigateToRoute("/agents") : undefined}
    />
  );

  const homeView = (
    <HomePageView
      isKo={isKo}
      agents={agentsWithDispatched}
      onOpenAgent={openDefaultAgentInfo}
      onNotify={pushNotification}
    />
  );

  return (
    <Routes>
      <Route path="/" element={homeView} />
      <Route path="/home" element={homeView} />
      <Route path="/agents" element={agentManager(false)} />
      <Route path="/agents/new" element={agentManager(true)} />
      <Route path="/stats" element={<StatsPageView settings={settings} />} />
      <Route path="/routines" element={<RoutinesPageView autoOpenCreate={params.get("start") === "daily"} onAutoOpenConsumed={consumeStart} />} />
      <Route path={DIAGNOSIS_PATH} element={<ReplyDiagnosisPage isKo={isKo} />} />
      <Route path="/decisions" element={<DecisionsPage isKo={isKo} agents={agents} />} />
      <Route path="/my-tasks" element={<MyTasksPage isKo={isKo} wsConnected={wsConnected} />} />
      <Route path="/calendar" element={<CalendarPage isKo={isKo} isMobileViewport={isMobileViewport} wsConnected={wsConnected} />} />
      <Route path="/members" element={<MembersPage isKo={isKo} />} />
      <Route path="/projects" element={<ProjectsPage wsConnected={wsConnected} language={settings.language} />} />
      <Route path="/agents/prompts" element={<AuditPageView isKo={isKo} agents={agents} isMobileViewport={isMobileViewport} />} />
      <Route path="/settings" element={<SettingsView isKo={isKo} language={settings.language} theme={settings.theme} onSaveSettings={handleSettingsSave} onNotify={pushNotification} autoOpenMachine={params.get("start") === "machine" && params.get("category") === "system"} onAutoOpenConsumed={consumeStart} />} />
      {LEGACY_ROUTE_REDIRECTS.map((redirect) => (
        <Route key={redirect.path} path={redirect.path} element={<LegacyRedirect to={redirect.to} />} />
      ))}
      {APP_ROUTES.flatMap((route) =>
        (route.aliases ?? []).map((alias) => (
          <Route key={`${route.id}:${alias}`} path={alias} element={<Navigate replace to={route.path} />} />
        )),
      )}
      <Route path="*" element={<Navigate replace to={DEFAULT_ROUTE_PATH} />} />
    </Routes>
  );
}
