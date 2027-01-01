import { lazy, Suspense, useCallback, useEffect, useRef } from "react";
import { Plus } from "lucide-react";
import { useLocation, useNavigate, useSearchParams } from "react-router";
import type { Agent, DispatchedSession } from "../types";
import type { UiLanguage } from "../i18n";
import { PageFrame } from "../app/PageFrame";
import { useWorkspace } from "../contexts/WorkspaceContext";
import { Button } from "../kit/free/button-clean";
import { IconButton } from "../kit/free/icon-button-clean";
import { useIsMobile } from "./common/overlay/useBreakpoint";
import AgentsTab from "./agent-manager/AgentsTab";
import { lazyAgentOverlay } from "./agent-manager/AgentOverlay";
import { AGENTS_NAV_PANEL_ID, AgentsNavTabs, type AgentsNavTab } from "./agent-manager/AgentsNavTabs";
import { isStandIn } from "./agent-manager/agent-list-controls";
import {
  useAgentManagerController,
} from "./agent-manager/useAgentManagerController";

const SkillCatalogView = lazy(() => import("./SkillCatalogView"));
const AgentFormModal = lazyAgentOverlay(() => import("./agent-manager/AgentFormModal"));
const AgentSetupWizard = lazyAgentOverlay(() => import("./agent-manager/AgentSetupWizard"));

interface AgentManagerViewProps {
  agents: Agent[];
  language: UiLanguage;
  onAgentsChange: () => void;
  sessions?: DispatchedSession[];
  autoOpenCreate?: boolean;
  onAutoOpenConsumed?: () => void;
}

export default function AgentManagerView({
  agents,
  language,
  onAgentsChange,
  sessions,
  autoOpenCreate = false,
  onAutoOpenConsumed,
}: AgentManagerViewProps) {
  const { sessions: workspaceSessions, sessionsFailed, refreshSessions } = useWorkspace();
  const {
    entries,
    form,
    agentModal,
    handleDeleteAgent,
    handleSaveAgent,
    isKo,
    locale,
    openCreateAgent,
    openDuplicateAgent,
    openEditAgent,
    saving,
    search,
    setAgentModal,
    setSearch,
    setSortMode,
    setStatusFilter,
    setupWizard,
    setSetupWizard,
    sortMode,
    sortedEntries,
    statusFilter,
    tr,
  } = useAgentManagerController({
    agents,
    language,
    onAgentsChange,
    sessions: workspaceSessions,
    sessionsFailed,
  });
  const isMobile = useIsMobile();
  const navigate = useNavigate();
  const location = useLocation();
  const [searchParams, setSearchParams] = useSearchParams();
  const tab = searchParams.get("tab") === "skills" ? "skills" : "agents";
  const selectedAgentId = searchParams.get("agent");
  const turnId = searchParams.get("turn");
  const before = searchParams.get("at");
  const openedHere = (location.state as { agentOpened?: boolean } | null)?.agentOpened === true;
  const closing = useRef(false);
  useEffect(() => {
    closing.current = false;
  }, [location.key]);

  const changeTab = (next: AgentsNavTab) => {
    if (next === "prompts") return false;
    const params = new URLSearchParams(searchParams);
    if (next === "agents") params.delete("tab");
    else params.set("tab", next);
    setSearchParams(params, { replace: true, state: location.state });
    return true;
  };

  const selectAgent = useCallback((agentId: string | null) => {
    if (!agentId && openedHere) {
      if (!closing.current) navigate(-1);
      closing.current = true;
      return;
    }
    const params = new URLSearchParams(searchParams);
    if (agentId) params.set("agent", agentId);
    else params.delete("agent");
    params.delete("turn");
    params.delete("at");
    setSearchParams(params, agentId && !selectedAgentId ? { state: { agentOpened: true } } : { replace: true, state: location.state });
  }, [location.state, navigate, openedHere, searchParams, selectedAgentId, setSearchParams]);

  useEffect(() => {
    if (!autoOpenCreate) return;
    if (!setupWizard.open) {
      openCreateAgent();
    }
    onAutoOpenConsumed?.();
  }, [autoOpenCreate]);

  const leaveSpot = () => {
    if (!turnId) return;
    const params = new URLSearchParams(searchParams);
    params.delete("turn");
    params.delete("at");
    setSearchParams(params, { replace: true, state: location.state });
  };

  const openAgentFromSkills = (agentId: string) => {
    const params = new URLSearchParams(searchParams);
    params.delete("tab");
    params.set("agent", agentId);
    setSearchParams(params, { state: { agentOpened: true } });
  };

  const realEntries = entries.filter((entry) => !isStandIn(entry.agent));
  const unlinkedSessions = sessions?.filter((session) => session.status !== "aborted");
  const header = (
    <div data-testid="agents-tab-bar" className="flex min-w-0 items-center gap-2">
      {isMobile ? null : <Button size="lg" icon={<Plus size={15} aria-hidden />} onClick={openCreateAgent}>{tr("에이전트 추가", "Add agent")}</Button>}
      <AgentsNavTabs value={tab} onChange={changeTab} tr={tr} />
      {isMobile ? <IconButton variant="primary" icon={<Plus size={18} />} label={tr("에이전트 추가", "Add agent")} onClick={openCreateAgent} /> : null}
    </div>
  );

  return (
    <PageFrame
      testId="agents-page"
      title={tr("에이전트", "Agents")}
      actions={header}
    >
      {tab === "agents" ? (
        <div id={AGENTS_NAV_PANEL_ID} role="tabpanel" aria-label={tr("에이전트", "Agents")}>
          <AgentsTab
            tr={tr}
            locale={locale}
            isKo={isKo}
            entries={entries}
            sortedEntries={sortedEntries}
            search={search}
            setSearch={setSearch}
            statusFilter={statusFilter}
            setStatusFilter={setStatusFilter}
            sortMode={sortMode}
            setSortMode={setSortMode}
            selectedAgentId={selectedAgentId}
            spot={turnId && before ? { turnId, before, visit: location.key } : null}
            onSpotLeft={leaveSpot}
            onSelectAgent={selectAgent}
            unlinkedSessions={unlinkedSessions}
            onCreateAgent={openCreateAgent}
            onEditAgent={openEditAgent}
            onDuplicateAgent={openDuplicateAgent}
            onDeleteAgent={handleDeleteAgent}
            onAgentUpdated={onAgentsChange}
            onSessionsChange={refreshSessions}
            saving={saving}
          />
        </div>
      ) : (
        <div id={AGENTS_NAV_PANEL_ID} role="tabpanel" aria-label={tr("스킬", "Skills")}>
          <Suspense fallback={null}>
            <SkillCatalogView tr={tr} locale={locale} roster={realEntries} onOpenAgent={openAgentFromSkills} />
          </Suspense>
        </div>
      )}

      {agentModal.open && (
        <AgentFormModal
          isKo={isKo}
          locale={locale}
          tr={tr}
          form={form}
          isEdit={!!agentModal.editAgent}
          agentId={agentModal.editAgent?.id}
          saving={saving}
          pending={agentModal.pending}
          onRetry={() => openEditAgent(agentModal.editAgent!)}
          onSave={handleSaveAgent}
          onClose={() => setAgentModal({ open: false, editAgent: null })}
        />
      )}

      {setupWizard.open && (
        <AgentSetupWizard
          open
          mode={setupWizard.mode}
          sourceAgent={setupWizard.sourceAgent}
          pending={setupWizard.pending}
          onRetry={() => openDuplicateAgent(setupWizard.sourceAgent!)}
          locale={locale}
          tr={tr}
          onClose={() => setSetupWizard({ open: false, mode: "create", sourceAgent: null })}
          onDone={() => {
            setSetupWizard({ open: false, mode: "create", sourceAgent: null });
            onAgentsChange();
          }}
        />
      )}
    </PageFrame>
  );
}
