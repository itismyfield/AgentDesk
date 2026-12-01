import { useCallback, useMemo, useState, type Dispatch, type SetStateAction } from "react";
import type { Agent, DispatchedSession } from "../../types";
import type { UiLanguage } from "../../i18n";
import * as api from "../../api";
import type { DetailPending } from "./AgentOverlay";
import { BLANK } from "./constants";
import type { FormData } from "./types";
import {
  classifyRoster,
  filterAndSortAgents,
  isStandIn,
  type AgentSortMode,
  type AgentStatusFilter,
} from "./agent-list-controls";

export type { AgentSortMode };

const agentToForm = (agent: Agent | null): FormData => ({
  ...BLANK,
  name: agent?.name ?? "",
  name_ko: agent?.name_ko ?? "",
  name_ja: agent?.name_ja ?? "",
  name_zh: agent?.name_zh ?? "",
  cli_provider: agent?.cli_provider ?? "claude",
  avatar_emoji: agent?.avatar_emoji ?? "🤖",
  personality: agent?.personality ?? "",
  prompt_content: agent?.prompt_content ?? "",
  auto_commit: false,
});

/** Opens a dialog on `agent`, pending until its detail is read; the answer is dropped once the dialog has moved on. */
function openWithDetail<S extends { pending?: DetailPending }>(agent: Agent, opened: (agent: Agent) => S, set: Dispatch<SetStateAction<S>>) {
  const loading: S = { ...opened(agent), pending: "loading" };
  set(loading);
  api.getAgent(agent.id).then(
    (detail) => set((current) => (current === loading ? opened(detail) : current)),
    (error) => {
      console.error("Agent detail load failed:", error);
      set((current) => (current === loading ? { ...loading, pending: "failed" } : current));
    },
  );
}

export type AgentManagerTab = "agents" | "skills" | "dispatch";

interface UseAgentManagerControllerParams {
  agents: Agent[];
  language: UiLanguage;
  onAgentsChange: () => void;
  /** Every workspace session; states come from them as on home. */
  sessions: DispatchedSession[];
  sessionsFailed: boolean;
  /** Keeps the shell's tab in step; the page reads its tab from the URL. */
  onTabChange?: (tab: AgentManagerTab) => void;
}

export function useAgentManagerController({
  agents,
  language,
  onAgentsChange,
  sessions,
  sessionsFailed,
  onTabChange,
}: UseAgentManagerControllerParams) {
  const locale = language;
  const isKo = locale.startsWith("ko");
  const tr = useCallback(
    (ko: string, en: string) => (isKo ? ko : en),
    [isKo],
  );

  const [statusFilter, setStatusFilter] = useState<AgentStatusFilter>("all");
  const [sortMode, setSortMode] = useState<AgentSortMode>("status");
  const [search, setSearch] = useState("");
  const [includeTests, setIncludeTests] = useState(false);
  const [saving, setSaving] = useState(false);
  const [agentModal, setAgentModal] = useState<{
    open: boolean;
    editAgent: Agent | null;
    pending?: DetailPending;
  }>({ open: false, editAgent: null });
  const form = useMemo(() => agentToForm(agentModal.editAgent), [agentModal.editAgent]);
  const [setupWizard, setSetupWizard] = useState<{
    open: boolean;
    mode: "create" | "duplicate";
    sourceAgent: Agent | null;
    pending?: DetailPending;
  }>({ open: false, mode: "create", sourceAgent: null });

  const handleTabChange = useCallback((nextTab: AgentManagerTab) => {
    onTabChange?.(nextTab);
  }, [onTabChange]);

  const entries = useMemo(() => classifyRoster(agents, sessions, sessionsFailed), [agents, sessions, sessionsFailed]);
  const sortedEntries = useMemo(() => {
    const rows = entries.filter((entry) => !isStandIn(entry.agent));
    return filterAndSortAgents(rows, { statusFilter, search, includeTests }, sortMode);
  }, [entries, includeTests, search, sortMode, statusFilter]);

  const openCreateAgent = useCallback(() => {
    setSetupWizard({ open: true, mode: "create", sourceAgent: null });
  }, []);

  const openEditAgent = useCallback((agent: Agent) => {
    openWithDetail(agent, (editAgent) => ({ open: true, editAgent }), setAgentModal);
  }, []);

  const openDuplicateAgent = useCallback((agent: Agent) => {
    openWithDetail(agent, (sourceAgent) => ({ open: true, mode: "duplicate" as const, sourceAgent }), setSetupWizard);
  }, []);

  const handleSaveAgent = useCallback(async (values: FormData) => {
    setSaving(true);
    try {
      const payload: Record<string, unknown> = {
        name: values.name.trim(),
        name_ko: values.name_ko.trim() || values.name.trim(),
        name_ja: values.name_ja.trim() || undefined,
        name_zh: values.name_zh.trim() || undefined,
        cli_provider: values.cli_provider,
        avatar_emoji: values.avatar_emoji,
        personality: values.personality.trim() || null,
        ...(agentModal.editAgent && values.prompt_content === form.prompt_content ? {} : { prompt_content: values.prompt_content }),
        auto_commit: values.auto_commit,
      };

      if (agentModal.editAgent) {
        await api.updateAgent(agentModal.editAgent.id, payload);
      } else {
        await api.createAgent(payload);
      }

      setAgentModal({ open: false, editAgent: null });
      onAgentsChange();
    } catch (error) {
      console.error("Agent save failed:", error);
    } finally {
      setSaving(false);
    }
  }, [agentModal.editAgent, form.prompt_content, onAgentsChange]);

  const handleDeleteAgent = useCallback(async (id: string) => {
    setSaving(true);
    try {
      await api.deleteAgent(id);
      onAgentsChange();
    } catch (error) {
      console.error("Agent delete failed:", error);
    } finally {
      setSaving(false);
    }
  }, [onAgentsChange]);

  return {
    form,
    agentModal,
    handleDeleteAgent,
    handleSaveAgent,
    handleTabChange,
    isKo,
    locale,
    entries,
    includeTests,
    openCreateAgent,
    openEditAgent,
    openDuplicateAgent,
    saving,
    search,
    setAgentModal,
    setIncludeTests,
    setSearch,
    setSortMode,
    setStatusFilter,
    setupWizard,
    setSetupWizard,
    sortMode,
    sortedEntries,
    statusFilter,
    tr,
  };
}
